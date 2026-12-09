//! Map parsed KTX1/DDS headers to concrete iOS Metal upload / transcode plans.
//!
//! Hardware facts used here:
//! - PVRTC (2bpp/4bpp) is natively supported by Metal on iOS devices (PowerVR A8/A8X/A9/A10
//!   and Apple GPUs on iOS).
//! - ETC1 blocks are bit-compatible with `MTLPixelFormat.etc2RGB8` on A8+ (`GPUFamily2+`).
//! - Desktop BC1/BC2/BC3/DX10 formats in Roblox DDS files are NOT supported by iOS GPUs;
//!   they must be transcoded offline to PVRTC/ASTC or expanded only under the device's
//!   uncompressed-RGBA dimension cap.

use rbx_ipa::{PixelFormat, TextureInfo};
use rbx_runtime::{DeviceProfile, QualitySettings};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuRoute {
    NativeCompressed,
    NativeEtc2FromEtc1,
    NativeUncompressed,
    TranscodeToPvrtcOrAstc,
    ExpandUncompressedCapped,
    RejectTooLargeUncompressed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextureUploadPlan {
    pub source_width: u32,
    pub source_height: u32,
    pub source_mips: u32,
    pub route: GpuRoute,
    pub metal_pixel_format: Option<String>,
    pub target_max_dim: u32,
    pub drop_top_mips: u8,
    pub first_source_mip: u32,
    pub estimated_gpu_bytes: Option<u64>,
    pub estimated_rgba8_bytes: Option<u64>,
    pub bytes_saved_vs_rgba8: Option<u64>,
    pub reason: String,
}

fn scaled_block_bytes(
    fmt: &PixelFormat,
    w: u32,
    h: u32,
    first_mip: u32,
    total_mips: u32,
    faces: u32,
) -> u64 {
    let mut sum = 0u64;
    for level in first_mip..total_mips.max(first_mip + 1) {
        let lw = (w >> level).max(1) as u64;
        let lh = (h >> level).max(1) as u64;
        let level_bytes = match fmt {
            PixelFormat::Pvrtc2Rgb | PixelFormat::Pvrtc2Rgba => {
                // IMG PVRTC2 minimum block span is 16x8 pixels => 16 bytes.
                let bw = (lw / 8).max(2);
                let bh = (lh / 4).max(2);
                bw * bh * 8
            }
            PixelFormat::Pvrtc4Rgb | PixelFormat::Pvrtc4Rgba => {
                let bw = (lw / 4).max(2);
                let bh = (lh / 4).max(2);
                bw * bh * 8
            }
            PixelFormat::Etc1Rgb8
            | PixelFormat::Etc2Rgb8 { .. }
            | PixelFormat::Etc2Rgba8Punchthrough { .. }
            | PixelFormat::Bc1 { .. }
            | PixelFormat::Bc4 => lw.div_ceil(4) * lh.div_ceil(4) * 8,
            PixelFormat::Etc2Rgba8 { .. }
            | PixelFormat::Bc2 { .. }
            | PixelFormat::Bc3 { .. }
            | PixelFormat::Bc5
            | PixelFormat::Bc7 { .. } => lw.div_ceil(4) * lh.div_ceil(4) * 16,
            PixelFormat::Astc {
                block_w, block_h, ..
            } => lw.div_ceil(u64::from(*block_w)) * lh.div_ceil(u64::from(*block_h)) * 16,
            PixelFormat::R8 => lw * lh,
            PixelFormat::Rg8 | PixelFormat::Rgb565OrR16 => lw * lh * 2,
            PixelFormat::Rgb8 => lw * lh * 3,
            PixelFormat::Rgba8 { .. } => lw * lh * 4,
            _ => lw * lh * 4,
        };
        sum = sum.saturating_add(level_bytes);
    }
    sum.saturating_mul(u64::from(faces.max(1)))
}

fn rgba8_mip_bytes(w: u32, h: u32, first_mip: u32, mips: u32, faces: u32) -> u64 {
    let mut sum = 0u64;
    for level in first_mip..mips.max(first_mip + 1) {
        let lw = (w >> level).max(1) as u64;
        let lh = (h >> level).max(1) as u64;
        sum = sum.saturating_add(lw * lh * 4);
    }
    sum.saturating_mul(u64::from(faces.max(1)))
}

pub fn plan_texture_upload(
    info: &TextureInfo,
    device: &DeviceProfile,
    quality: &QualitySettings,
) -> TextureUploadPlan {
    let compressed = !matches!(
        info.format,
        PixelFormat::R8
            | PixelFormat::Rg8
            | PixelFormat::Rgb8
            | PixelFormat::Rgb565OrR16
            | PixelFormat::Rgba8 { .. }
    );
    let policy = quality.texture_policy(info.width, info.height, compressed);
    let drop = u32::from(policy.drop_top_mips);
    // Dropping mips requires those mips to actually exist; otherwise the host must downsample.
    let has_mips = info.mip_levels > drop;
    let first_mip = if has_mips { drop } else { 0 };
    let effective_dim = if has_mips {
        (info.width.max(info.height) >> drop).max(1)
    } else {
        policy.target_max_dim
    };

    let (route, metal_fmt, reason) = match &info.format {
        PixelFormat::Pvrtc2Rgba if device.pvrtc_supported => (
            GpuRoute::NativeCompressed,
            Some("pvrtcRGBA_2BPP".to_owned()),
            "native PVRTC 2bpp upload (8x smaller than RGBA8)".to_owned(),
        ),
        PixelFormat::Pvrtc4Rgba if device.pvrtc_supported => (
            GpuRoute::NativeCompressed,
            Some("pvrtcRGBA_4BPP".to_owned()),
            "native PVRTC 4bpp upload (4x smaller than RGBA8)".to_owned(),
        ),
        PixelFormat::Pvrtc2Rgb if device.pvrtc_supported => (
            GpuRoute::NativeCompressed,
            Some("pvrtcRGBA_2BPP".to_owned()),
            "native PVRTC RGB 2bpp stored in RGBA-capable Metal PVRTC format".to_owned(),
        ),
        PixelFormat::Pvrtc4Rgb if device.pvrtc_supported => (
            GpuRoute::NativeCompressed,
            Some("pvrtcRGBA_4BPP".to_owned()),
            "native PVRTC RGB 4bpp stored in RGBA-capable Metal PVRTC format".to_owned(),
        ),
        PixelFormat::Etc1Rgb8 if device.etc1_supported => (
            GpuRoute::NativeEtc2FromEtc1,
            Some("etc2_rgb8".to_owned()),
            "ETC1 blocks are bit-compatible with Metal ETC2_RGB8 on Apple A8+ (GPUFamily2+)"
                .to_owned(),
        ),
        PixelFormat::Etc2Rgb8 { srgb } if device.etc1_supported => (
            GpuRoute::NativeCompressed,
            Some((if *srgb { "etc2_rgb8_srgb" } else { "etc2_rgb8" }).to_owned()),
            "native ETC2 RGB8".to_owned(),
        ),
        PixelFormat::Etc2Rgba8Punchthrough { srgb } if device.etc1_supported => (
            GpuRoute::NativeCompressed,
            Some(
                (if *srgb {
                    "etc2_rgb8a1_srgb"
                } else {
                    "etc2_rgb8a1"
                })
                .to_owned(),
            ),
            "native ETC2 punchthrough alpha".to_owned(),
        ),
        PixelFormat::Etc2Rgba8 { srgb } if device.etc1_supported => (
            GpuRoute::NativeCompressed,
            Some(
                (if *srgb {
                    "etc2_eac_rgba8_srgb"
                } else {
                    "etc2_eac_rgba8"
                })
                .to_owned(),
            ),
            "native EAC/ETC2 RGBA8".to_owned(),
        ),
        PixelFormat::Astc {
            block_w,
            block_h,
            srgb,
        } if device.astc_supported => (
            GpuRoute::NativeCompressed,
            Some(format!(
                "astc_{block_w}x{block_h}{}",
                if *srgb { "_srgb" } else { "_ldr" }
            )),
            "native ASTC LDR".to_owned(),
        ),
        PixelFormat::Bc1 { .. }
        | PixelFormat::Bc2 { .. }
        | PixelFormat::Bc3 { .. }
        | PixelFormat::Bc4
        | PixelFormat::Bc5
        | PixelFormat::Bc7 { .. }
            if !device.bc_supported =>
        {
            if policy.allow_rgba_expansion {
                (
                    GpuRoute::ExpandUncompressedCapped,
                    Some("rgba8Unorm".to_owned()),
                    format!(
                        "iOS GPU lacks BCn; mip-drop/downsample to <= {} px then expand to RGBA8 (offline PVRTC/ASTC transcode preferred)",
                        effective_dim
                    ),
                )
            } else {
                (
                    GpuRoute::TranscodeToPvrtcOrAstc,
                    (if device.astc_supported { Some("astc_4x4_ldr".to_owned()) } else { Some("pvrtcRGBA_4BPP".to_owned()) }),
                    format!(
                        "iOS GPU lacks BCn and {} px exceeds uncompressed RGBA cap {} px; offline transcode to PVRTC/ASTC required",
                        effective_dim, quality.max_uncompressed_rgba_dim
                    ),
                )
            }
        }
        PixelFormat::R8 => (
            GpuRoute::NativeUncompressed,
            Some("r8Unorm".to_owned()),
            "native single-channel 8-bit".to_owned(),
        ),
        PixelFormat::Rg8 => (
            GpuRoute::NativeUncompressed,
            Some("rg8Unorm".to_owned()),
            "native two-channel 8-bit".to_owned(),
        ),
        PixelFormat::Rgb8 | PixelFormat::Rgba8 { srgb: false } => {
            if effective_dim <= quality.max_uncompressed_rgba_dim
                || info.width.max(info.height) <= quality.max_uncompressed_rgba_dim
            {
                (
                    GpuRoute::NativeUncompressed,
                    Some("rgba8Unorm".to_owned()),
                    "uncompressed upload within device cap".to_owned(),
                )
            } else if has_mips {
                (
                    GpuRoute::ExpandUncompressedCapped,
                    Some("rgba8Unorm".to_owned()),
                    format!("use mip {first_mip} ({effective_dim} px) within uncompressed cap"),
                )
            } else {
                (
                    GpuRoute::RejectTooLargeUncompressed,
                    None,
                    format!(
                        "uncompressed {} px exceeds cap {} px without sufficient mip chain; CPU downsample required",
                        info.width.max(info.height),
                        quality.max_uncompressed_rgba_dim
                    ),
                )
            }
        }
        PixelFormat::Rgba8 { srgb: true } => (
            GpuRoute::NativeUncompressed,
            Some("rgba8Unorm_srgb".to_owned()),
            "native sRGB RGBA8 subject to target mip".to_owned(),
        ),
        PixelFormat::Rgb565OrR16 => (
            GpuRoute::NativeUncompressed,
            Some("r16Unorm".to_owned()),
            "verify channel semantics (R16 index/height vs RGB565) before upload".to_owned(),
        ),
        other => {
            if policy.allow_rgba_expansion {
                (
                    GpuRoute::ExpandUncompressedCapped,
                    Some("rgba8Unorm".to_owned()),
                    format!("fallback decode of {other:?} within RGBA cap"),
                )
            } else {
                (
                    GpuRoute::RejectTooLargeUncompressed,
                    None,
                    format!("format {other:?} needs explicit decoder/transcoder above RGBA cap"),
                )
            }
        }
    };

    let est_gpu = if route == GpuRoute::ExpandUncompressedCapped {
        Some(rgba8_mip_bytes(
            info.width,
            info.height,
            first_mip,
            info.mip_levels,
            info.faces,
        ))
    } else if has_mips {
        Some(scaled_block_bytes(
            &info.format,
            info.width,
            info.height,
            first_mip,
            info.mip_levels,
            info.faces,
        ))
    } else {
        info.gpu_bytes
    };
    let est_rgba = rgba8_mip_bytes(
        info.width,
        info.height,
        first_mip,
        info.mip_levels,
        info.faces,
    );
    let saved = est_gpu.map(|g| est_rgba.saturating_sub(g));

    TextureUploadPlan {
        source_width: info.width,
        source_height: info.height,
        source_mips: info.mip_levels,
        route,
        metal_pixel_format: metal_fmt,
        target_max_dim: effective_dim,
        drop_top_mips: if has_mips { policy.drop_top_mips } else { 0 },
        first_source_mip: first_mip,
        estimated_gpu_bytes: est_gpu,
        estimated_rgba8_bytes: Some(est_rgba),
        bytes_saved_vs_rgba8: saved,
        reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_ipa::TextureContainer;

    fn tex(fmt: PixelFormat, w: u32, h: u32, mips: u32) -> TextureInfo {
        TextureInfo {
            container: TextureContainer::Ktx1,
            width: w,
            height: h,
            depth: 1,
            mip_levels: mips,
            generate_mipmaps: false,
            faces: 1,
            array_layers: 1,
            format: fmt,
            gpu_bytes: None,
            rgba8_equivalent_bytes: None,
            expansion_ratio_permille: None,
        }
    }

    #[test]
    fn pvrtc_etc1_and_dxt_route_correctly_on_iphone_6s() {
        let dev = DeviceProfile::iphone_6s();
        let q = QualitySettings::for_device(&dev); // VeryLow: tex 512, RGBA cap 128

        let p = plan_texture_upload(&tex(PixelFormat::Pvrtc2Rgba, 256, 256, 9), &dev, &q);
        assert_eq!(p.route, GpuRoute::NativeCompressed);
        assert_eq!(p.drop_top_mips, 0);
        assert_eq!(p.metal_pixel_format.as_deref(), Some("pvrtcRGBA_2BPP"));
        assert_eq!(p.estimated_gpu_bytes, Some(21_952));
        assert!(p.bytes_saved_vs_rgba8.unwrap() > 300_000);

        let e = plan_texture_upload(&tex(PixelFormat::Etc1Rgb8, 1024, 1024, 11), &dev, &q);
        assert_eq!(e.route, GpuRoute::NativeEtc2FromEtc1);
        assert_eq!(e.drop_top_mips, 1);
        assert_eq!(e.first_source_mip, 1);
        assert_eq!(e.target_max_dim, 512);

        let dxt_small =
            plan_texture_upload(&tex(PixelFormat::Bc3 { srgb: false }, 64, 64, 7), &dev, &q);
        assert_eq!(dxt_small.route, GpuRoute::ExpandUncompressedCapped);

        let dxt_large = plan_texture_upload(
            &tex(PixelFormat::Bc3 { srgb: false }, 512, 512, 10),
            &dev,
            &q,
        );
        assert_eq!(dxt_large.route, GpuRoute::TranscodeToPvrtcOrAstc);
    }

    #[test]
    fn emitted_metal_format_names_match_objc_bridge_contract() {
        use rbx_runtime::QualityLevel;
        use std::collections::BTreeSet;

        const ASTC_FOOTPRINTS: [(u8, u8); 12] = [
            (4, 4),
            (5, 4),
            (5, 5),
            (6, 5),
            (6, 6),
            (8, 5),
            (8, 6),
            (8, 8),
            (10, 5),
            (10, 6),
            (10, 8),
            (10, 10),
        ];

        let mut expected: BTreeSet<String> = [
            "pvrtcRGBA_2BPP",
            "pvrtcRGBA_4BPP",
            "etc2_rgb8",
            "etc2_rgb8_srgb",
            "etc2_rgb8a1",
            "etc2_rgb8a1_srgb",
            "etc2_eac_rgba8",
            "etc2_eac_rgba8_srgb",
            "r8Unorm",
            "rg8Unorm",
            "r16Unorm",
            "rgba8Unorm",
            "rgba8Unorm_srgb",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        for (w, h) in ASTC_FOOTPRINTS {
            expected.insert(format!("astc_{w}x{h}_ldr"));
            expected.insert(format!("astc_{w}x{h}_srgb"));
        }

        let mut formats = vec![
            PixelFormat::Pvrtc4Rgb,
            PixelFormat::Pvrtc2Rgb,
            PixelFormat::Pvrtc4Rgba,
            PixelFormat::Pvrtc2Rgba,
            PixelFormat::Etc1Rgb8,
            PixelFormat::Bc4,
            PixelFormat::Bc5,
            PixelFormat::R8,
            PixelFormat::Rg8,
            PixelFormat::Rgb8,
            PixelFormat::Rgb565OrR16,
        ];
        for srgb in [false, true] {
            formats.extend([
                PixelFormat::Etc2Rgb8 { srgb },
                PixelFormat::Etc2Rgba8Punchthrough { srgb },
                PixelFormat::Etc2Rgba8 { srgb },
                PixelFormat::Bc1 { srgb },
                PixelFormat::Bc2 { srgb },
                PixelFormat::Bc3 { srgb },
                PixelFormat::Bc7 { srgb },
                PixelFormat::Rgba8 { srgb },
            ]);
            for (block_w, block_h) in ASTC_FOOTPRINTS {
                formats.push(PixelFormat::Astc {
                    block_w,
                    block_h,
                    srgb,
                });
            }
        }

        // Cover Legacy2Gb + Modern devices, every quality level, capped & transcode sizes,
        // with and without a mip chain.
        let devices = [
            DeviceProfile::iphone_6s(),
            DeviceProfile::ipad_air_2(),
            DeviceProfile::modern_ios(),
        ];
        let mut seen = BTreeSet::new();
        for dev in &devices {
            for level in QualityLevel::ALL {
                let q = QualitySettings::at_level(level, dev);
                for fmt in &formats {
                    for (dim, mips) in [(16u32, 1u32), (64, 7), (256, 9), (1024, 1), (1024, 11)] {
                        let p = plan_texture_upload(&tex(fmt.clone(), dim, dim, mips), dev, &q);
                        match p.metal_pixel_format {
                            Some(name) => {
                                assert_ne!(p.route, GpuRoute::RejectTooLargeUncompressed);
                                assert!(
                                    expected.contains(&name),
                                    "name {name:?} ({fmt:?}, {dim}px) missing from RbxMetalFormats.m"
                                );
                                seen.insert(name);
                            }
                            None => assert_eq!(p.route, GpuRoute::RejectTooLargeUncompressed),
                        }
                    }
                }
            }
        }
        assert_eq!(
            seen, expected,
            "every bridge-supported Rust format name must be exercised"
        );
    }
}
