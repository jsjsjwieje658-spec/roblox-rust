//! Read-only KTX1 and DDS header inspection with checked GPU-memory estimation.
//!
//! Why this matters on older iPhones/iPads (2 GB RAM): uploading a compressed
//! PVRTC/ETC texture directly costs ~0.25–1 byte/pixel, whereas expanding it to
//! RGBA8 on upload costs 4 bytes/pixel (4x–16x more memory, ~5.3x with mips).

use serde::{Deserialize, Serialize};

use crate::{IpaError, Result};

const KTX1_MAGIC: &[u8; 12] = b"\xabKTX 11\xbb\r\n\x1a\n";
const MAX_DIMENSION: u32 = 32_768;
const MAX_DEPTH: u32 = 2_048;
const MAX_LAYERS: u32 = 2_048;
const MAX_MIPS: u32 = 16;

const ASTC_BLOCKS: [(u8, u8); 14] = [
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
    (12, 10),
    (12, 12),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextureContainer {
    Ktx1,
    Dds,
    DdsDx10,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PixelFormat {
    Pvrtc4Rgb,
    Pvrtc2Rgb,
    Pvrtc4Rgba,
    Pvrtc2Rgba,
    Etc1Rgb8,
    Etc2Rgb8 {
        srgb: bool,
    },
    Etc2Rgba8Punchthrough {
        srgb: bool,
    },
    Etc2Rgba8 {
        srgb: bool,
    },
    Astc {
        block_w: u8,
        block_h: u8,
        srgb: bool,
    },
    Bc1 {
        srgb: bool,
    },
    Bc2 {
        srgb: bool,
    },
    Bc3 {
        srgb: bool,
    },
    Bc4,
    Bc5,
    Bc7 {
        srgb: bool,
    },
    R8,
    Rg8,
    Rgb8,
    Rgb565OrR16,
    Rgba8 {
        srgb: bool,
    },
    Bgra8 {
        srgb: bool,
    },
    Rgba16Float,
    Rgba32Float,
    Uncompressed {
        bits_per_pixel: u16,
    },
    Unknown {
        code: String,
    },
}

impl PixelFormat {
    pub fn is_block_compressed(&self) -> bool {
        matches!(
            self,
            Self::Pvrtc4Rgb
                | Self::Pvrtc2Rgb
                | Self::Pvrtc4Rgba
                | Self::Pvrtc2Rgba
                | Self::Etc1Rgb8
                | Self::Etc2Rgb8 { .. }
                | Self::Etc2Rgba8Punchthrough { .. }
                | Self::Etc2Rgba8 { .. }
                | Self::Astc { .. }
                | Self::Bc1 { .. }
                | Self::Bc2 { .. }
                | Self::Bc3 { .. }
                | Self::Bc4
                | Self::Bc5
                | Self::Bc7 { .. }
        )
    }

    fn div_ceil(v: u32, d: u32) -> u64 {
        debug_assert!(d > 0);
        u64::from(v / d + u32::from(!v.is_multiple_of(d)))
    }

    fn blocks_4x4(w: u32, h: u32, block_bytes: u64) -> u64 {
        Self::div_ceil(w, 4) * Self::div_ceil(h, 4) * block_bytes
    }

    /// Bytes for one 2D face/layer at `(w, h, d)`. `None` when unknown/invalid.
    pub fn level_bytes(&self, w: u32, h: u32, d: u32) -> Option<u64> {
        let (w, h, d) = (w.max(1), h.max(1), d.max(1));
        let plane = match *self {
            // IMG PVRTC minimum tile footprint: 8x8 for 4bpp, 16x8 for 2bpp.
            Self::Pvrtc4Rgb | Self::Pvrtc4Rgba => u64::from(w.max(8)) * u64::from(h.max(8)) / 2,
            Self::Pvrtc2Rgb | Self::Pvrtc2Rgba => u64::from(w.max(16)) * u64::from(h.max(8)) / 4,
            Self::Etc1Rgb8 | Self::Etc2Rgb8 { .. } | Self::Etc2Rgba8Punchthrough { .. } => {
                Self::blocks_4x4(w, h, 8)
            }
            Self::Etc2Rgba8 { .. } => Self::blocks_4x4(w, h, 16),
            Self::Astc {
                block_w, block_h, ..
            } => {
                if block_w == 0 || block_h == 0 {
                    return None;
                }
                Self::div_ceil(w, u32::from(block_w))
                    .checked_mul(Self::div_ceil(h, u32::from(block_h)))?
                    .checked_mul(16)?
            }
            Self::Bc1 { .. } | Self::Bc4 => Self::blocks_4x4(w, h, 8),
            Self::Bc2 { .. } | Self::Bc3 { .. } | Self::Bc5 | Self::Bc7 { .. } => {
                Self::blocks_4x4(w, h, 16)
            }
            Self::R8 => u64::from(w) * u64::from(h),
            Self::Rg8 | Self::Rgb565OrR16 => u64::from(w) * u64::from(h) * 2,
            Self::Rgb8 => u64::from(w) * u64::from(h) * 3,
            Self::Rgba8 { .. } | Self::Bgra8 { .. } => u64::from(w) * u64::from(h) * 4,
            Self::Rgba16Float => u64::from(w) * u64::from(h) * 8,
            Self::Rgba32Float => u64::from(w) * u64::from(h) * 16,
            Self::Uncompressed { bits_per_pixel } => {
                if bits_per_pixel == 0 || bits_per_pixel > 128 || bits_per_pixel % 8 != 0 {
                    return None;
                }
                u64::from(w)
                    .checked_mul(u64::from(h))?
                    .checked_mul(u64::from(bits_per_pixel / 8))?
            }
            Self::Unknown { .. } => return None,
        };
        plane.checked_mul(u64::from(d))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextureInfo {
    pub container: TextureContainer,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub mip_levels: u32,
    pub generate_mipmaps: bool,
    pub faces: u32,
    pub array_layers: u32,
    pub format: PixelFormat,
    pub gpu_bytes: Option<u64>,
    pub rgba8_equivalent_bytes: Option<u64>,
    /// `rgba8_equivalent_bytes * 1000 / gpu_bytes`; e.g. `5333` = 5.33x.
    pub expansion_ratio_permille: Option<u64>,
}

pub fn sniff_texture(prefix: &[u8]) -> bool {
    prefix.starts_with(KTX1_MAGIC) || prefix.starts_with(b"DDS ")
}

pub fn parse_texture_header(prefix: &[u8], max_bytes: u64) -> Result<Option<TextureInfo>> {
    if prefix.starts_with(KTX1_MAGIC) {
        return parse_ktx1(prefix, max_bytes).map(Some);
    }
    if prefix.starts_with(b"DDS ") {
        return parse_dds(prefix, max_bytes).map(Some);
    }
    Ok(None)
}

#[derive(Debug, Clone, Copy)]
struct RawHeader {
    width: u32,
    height: u32,
    depth: u32,
    raw_mips: u32,
    faces: u32,
    array_layers: u32,
}

fn build_info(
    container: TextureContainer,
    hdr: RawHeader,
    format: PixelFormat,
    max_bytes: u64,
) -> Result<TextureInfo> {
    let RawHeader {
        width,
        height,
        depth,
        raw_mips,
        faces,
        array_layers,
    } = hdr;
    let bad = |r: &str| IpaError::malformed("texture", r);
    if width == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
        return Err(bad("invalid width/height"));
    }
    let height = height.max(1);
    let depth = depth.max(1);
    if depth > MAX_DEPTH {
        return Err(bad("depth exceeds cap"));
    }
    if !matches!(faces, 1 | 6) {
        return Err(bad("faces must be 1 or 6"));
    }
    let array_layers = array_layers.max(1);
    if array_layers > MAX_LAYERS {
        return Err(bad("array layers exceed cap"));
    }
    if raw_mips > MAX_MIPS {
        return Err(bad("mip count exceeds cap"));
    }
    let generate_mipmaps = raw_mips == 0;
    let mip_levels = raw_mips.max(1);
    let copies = u64::from(faces) * u64::from(array_layers);

    let mut gpu_sum = 0u64;
    let mut rgba_sum = 0u64;
    let mut gpu_known = format.level_bytes(1, 1, 1).is_some();
    for level in 0..mip_levels {
        let w = (width >> level).max(1);
        let h = (height >> level).max(1);
        let d = (depth >> level).max(1);
        match format.level_bytes(w, h, d) {
            Some(b) if gpu_known => {
                let total = b
                    .checked_mul(copies)
                    .ok_or_else(|| bad("GPU size overflow"))?;
                gpu_sum = gpu_sum
                    .checked_add(total)
                    .ok_or_else(|| bad("GPU size overflow"))?;
                if gpu_sum > max_bytes {
                    return Err(IpaError::LimitExceeded {
                        limit: "max_texture_bytes",
                        actual: gpu_sum.to_string(),
                        entry: "<texture>".into(),
                    });
                }
            }
            _ => gpu_known = false,
        }
        let rgba = u64::from(w)
            .checked_mul(u64::from(h))
            .and_then(|v| v.checked_mul(u64::from(d)))
            .and_then(|v| v.checked_mul(4))
            .and_then(|v| v.checked_mul(copies))
            .ok_or_else(|| bad("RGBA8 size overflow"))?;
        rgba_sum = rgba_sum
            .checked_add(rgba)
            .ok_or_else(|| bad("RGBA8 size overflow"))?;
        if rgba_sum > max_bytes {
            return Err(IpaError::LimitExceeded {
                limit: "max_texture_bytes (RGBA8 equivalent)",
                actual: rgba_sum.to_string(),
                entry: "<texture>".into(),
            });
        }
    }

    let gpu_bytes = gpu_known.then_some(gpu_sum);
    let expansion_ratio_permille = match (gpu_bytes, rgba_sum) {
        (Some(g), r) if g > 0 => Some((r.saturating_mul(1_000)) / g),
        _ => None,
    };
    Ok(TextureInfo {
        container,
        width,
        height,
        depth,
        mip_levels,
        generate_mipmaps,
        faces,
        array_layers,
        format,
        gpu_bytes,
        rgba8_equivalent_bytes: Some(rgba_sum),
        expansion_ratio_permille,
    })
}

fn parse_ktx1(b: &[u8], max_bytes: u64) -> Result<TextureInfo> {
    if b.len() < 64 {
        return Err(IpaError::malformed("KTX1", "truncated 64-byte header"));
    }
    let endian = u32::from_le_bytes(b[12..16].try_into().unwrap());
    let rd = |off: usize| -> u32 {
        let raw: [u8; 4] = b[off..off + 4].try_into().unwrap();
        match endian {
            0x0403_0201 => u32::from_le_bytes(raw),
            _ => u32::from_be_bytes(raw),
        }
    };
    if !matches!(endian, 0x0403_0201 | 0x0102_0304) {
        return Err(IpaError::malformed("KTX1", "invalid endianness marker"));
    }
    let gl_type = rd(16);
    let gl_type_size = rd(20);
    let gl_format = rd(24);
    let gl_internal = rd(28);
    let gl_base = rd(32);
    let (w, h, d, array, faces, mips, kv) =
        (rd(36), rd(40), rd(44), rd(48), rd(52), rd(56), rd(60));
    if kv > 16 * 1024 * 1024 {
        return Err(IpaError::malformed("KTX1", "key/value bytes exceed cap"));
    }

    let format = if gl_type == 0 && gl_format == 0 {
        match gl_internal {
            // IMG PVRTC constants: 0x8C02 is 4bpp RGBA, 0x8C03 is 2bpp RGBA.
            0x8C00 => PixelFormat::Pvrtc4Rgb,
            0x8C01 => PixelFormat::Pvrtc2Rgb,
            0x8C02 => PixelFormat::Pvrtc4Rgba,
            0x8C03 => PixelFormat::Pvrtc2Rgba,
            0x8D64 => PixelFormat::Etc1Rgb8,
            0x9274 => PixelFormat::Etc2Rgb8 { srgb: false },
            0x9275 => PixelFormat::Etc2Rgb8 { srgb: true },
            0x9276 => PixelFormat::Etc2Rgba8Punchthrough { srgb: false },
            0x9277 => PixelFormat::Etc2Rgba8Punchthrough { srgb: true },
            0x9278 => PixelFormat::Etc2Rgba8 { srgb: false },
            0x9279 => PixelFormat::Etc2Rgba8 { srgb: true },
            0x83F0 | 0x83F1 => PixelFormat::Bc1 { srgb: false },
            0x83F2 => PixelFormat::Bc2 { srgb: false },
            0x83F3 => PixelFormat::Bc3 { srgb: false },
            code @ (0x93B0..=0x93BD) => {
                let (bw, bh) = ASTC_BLOCKS[(code - 0x93B0) as usize];
                PixelFormat::Astc {
                    block_w: bw,
                    block_h: bh,
                    srgb: false,
                }
            }
            code @ (0x93D0..=0x93DC) => {
                let (bw, bh) = ASTC_BLOCKS[(code - 0x93D0) as usize];
                PixelFormat::Astc {
                    block_w: bw,
                    block_h: bh,
                    srgb: true,
                }
            }
            other => PixelFormat::Unknown {
                code: format!("glInternalFormat=0x{other:04x}"),
            },
        }
    } else {
        match gl_internal {
            0x8058 => PixelFormat::Rgba8 { srgb: false },
            0x8C43 => PixelFormat::Rgba8 { srgb: true },
            0x8229 => PixelFormat::R8,
            0x822B => PixelFormat::Rg8,
            0x881A => PixelFormat::Rgba16Float,
            0x8814 => PixelFormat::Rgba32Float,
            _ => {
                let layout = if gl_format != 0 { gl_format } else { gl_base };
                let channels = match layout {
                    0x1903 | 0x1906 | 0x1909 | 0x8229 => 1u16, // RED / ALPHA / LUMINANCE
                    0x8227 | 0x190A | 0x822B => 2,             // RG / LUMINANCE_ALPHA
                    0x1907 | 0x80E0 | 0x8051 => 3,             // RGB / BGR / RGB8
                    0x1908 | 0x80E1 | 0x8058 | 0x8C43 => 4,    // RGBA / BGRA
                    _ => 0,
                };
                let ts = u16::try_from(gl_type_size).unwrap_or(u16::MAX);
                if channels > 0 && (1..=16).contains(&ts) {
                    let bpp = channels.saturating_mul(ts).saturating_mul(8);
                    match (channels, ts) {
                        (1, 1) => PixelFormat::R8,
                        (2, 1) => PixelFormat::Rg8,
                        (3, 1) => PixelFormat::Rgb8,
                        (4, 1) => PixelFormat::Rgba8 { srgb: false },
                        (4, 2) => PixelFormat::Rgba16Float,
                        (4, 4) => PixelFormat::Rgba32Float,
                        _ => PixelFormat::Uncompressed {
                            bits_per_pixel: bpp,
                        },
                    }
                } else {
                    PixelFormat::Unknown {
                        code: format!(
                            "glType=0x{gl_type:04x},glFormat=0x{gl_format:04x},glInternal=0x{gl_internal:04x}"
                        ),
                    }
                }
            }
        }
    };
    build_info(
        TextureContainer::Ktx1,
        RawHeader {
            width: w,
            height: h,
            depth: d,
            raw_mips: mips,
            faces,
            array_layers: array,
        },
        format,
        max_bytes,
    )
}

fn dxgi_format(code: u32) -> PixelFormat {
    match code {
        2 => PixelFormat::Rgba32Float,
        10 => PixelFormat::Rgba16Float,
        28 => PixelFormat::Rgba8 { srgb: false },
        29 => PixelFormat::Rgba8 { srgb: true },
        49 => PixelFormat::Rg8,
        56 | 57 | 54 => PixelFormat::Rgb565OrR16,
        61 | 62 => PixelFormat::R8,
        71 => PixelFormat::Bc1 { srgb: false },
        72 => PixelFormat::Bc1 { srgb: true },
        74 => PixelFormat::Bc2 { srgb: false },
        75 => PixelFormat::Bc2 { srgb: true },
        77 => PixelFormat::Bc3 { srgb: false },
        78 => PixelFormat::Bc3 { srgb: true },
        80 | 81 => PixelFormat::Bc4,
        83 | 84 => PixelFormat::Bc5,
        87 => PixelFormat::Bgra8 { srgb: false },
        91 => PixelFormat::Bgra8 { srgb: true },
        98 => PixelFormat::Bc7 { srgb: false },
        99 => PixelFormat::Bc7 { srgb: true },
        other => PixelFormat::Unknown {
            code: format!("DXGI_FORMAT({other})"),
        },
    }
}

fn parse_dds(b: &[u8], max_bytes: u64) -> Result<TextureInfo> {
    let bad = |r: &str| IpaError::malformed("DDS", r);
    if b.len() < 128 {
        return Err(bad("truncated 128-byte header"));
    }
    let u32at = |off: usize| u32::from_le_bytes(b[off..off + 4].try_into().unwrap());
    if u32at(4) != 124 || u32at(76) != 32 {
        return Err(bad("invalid DDS_HEADER or DDS_PIXELFORMAT size"));
    }
    let height = u32at(12);
    let width = u32at(16);
    let raw_depth = u32at(24);
    let mips = u32at(28);
    let pf_flags = u32at(80);
    let bits = u32at(88);
    let caps2 = u32at(112);
    let faces = if caps2 & 0x200 != 0 { 6 } else { 1 };
    let depth = if caps2 & 0x0020_0000 != 0 {
        raw_depth
    } else {
        1
    };

    let mut container = TextureContainer::Dds;
    let mut array_layers = 1;
    let format = if pf_flags & 0x4 != 0 {
        match &b[84..88] {
            b"DXT1" => PixelFormat::Bc1 { srgb: false },
            b"DXT2" | b"DXT3" => PixelFormat::Bc2 { srgb: false },
            b"DXT4" | b"DXT5" => PixelFormat::Bc3 { srgb: false },
            b"BC4U" | b"ATI1" => PixelFormat::Bc4,
            b"BC5U" | b"ATI2" => PixelFormat::Bc5,
            b"DX10" => {
                if b.len() < 148 {
                    return Err(bad("truncated DDS_HEADER_DXT10"));
                }
                container = TextureContainer::DdsDx10;
                let dxgi = u32at(128);
                let misc = u32at(136);
                let array = u32at(140);
                if array == 0 {
                    return Err(bad("DX10 arraySize must be >= 1"));
                }
                array_layers = array;
                let dx10_faces = if misc & 0x4 != 0 { 6 } else { 1 };
                let fmt = dxgi_format(dxgi);
                return build_info(
                    container,
                    RawHeader {
                        width,
                        height,
                        depth,
                        raw_mips: mips,
                        faces: if faces == 6 { 6 } else { dx10_faces },
                        array_layers,
                    },
                    fmt,
                    max_bytes,
                );
            }
            other => PixelFormat::Unknown {
                code: format!("FourCC={:?}", String::from_utf8_lossy(other)),
            },
        }
    } else {
        match bits {
            8 => PixelFormat::R8,
            16 => PixelFormat::Rgb565OrR16,
            24 => PixelFormat::Rgb8,
            32 if u32at(100) == 0x0000_00ff && u32at(92) == 0xff00_0000 => {
                PixelFormat::Bgra8 { srgb: false }
            }
            32 => PixelFormat::Rgba8 { srgb: false },
            b if b <= 128 && b % 8 == 0 && b > 0 => PixelFormat::Uncompressed {
                bits_per_pixel: b as u16,
            },
            other => PixelFormat::Unknown {
                code: format!("RGB bit count {other}, pfFlags=0x{pf_flags:x}"),
            },
        }
    };
    let _ = array_layers;
    build_info(
        container,
        RawHeader {
            width,
            height,
            depth,
            raw_mips: mips,
            faces,
            array_layers: 1,
        },
        format,
        max_bytes,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn ktx1_bytes(w: u32, h: u32, mips: u32, internal: u32) -> Vec<u8> {
        let mut b = Vec::from(KTX1_MAGIC.as_slice());
        for v in [
            0x0403_0201,
            0,
            1,
            0,
            internal,
            0x1908,
            w,
            h,
            0,
            0,
            1,
            mips,
            0,
        ] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b
    }

    pub(crate) fn dds_bytes(w: u32, h: u32, mips: u32, fourcc: &[u8; 4]) -> Vec<u8> {
        let mut b = vec![0u8; 128];
        b[0..4].copy_from_slice(b"DDS ");
        b[4..8].copy_from_slice(&124u32.to_le_bytes());
        b[12..16].copy_from_slice(&h.to_le_bytes());
        b[16..20].copy_from_slice(&w.to_le_bytes());
        b[28..32].copy_from_slice(&mips.to_le_bytes());
        b[76..80].copy_from_slice(&32u32.to_le_bytes());
        b[80..84].copy_from_slice(&4u32.to_le_bytes());
        b[84..88].copy_from_slice(fourcc);
        b
    }

    #[test]
    fn pvrtc_matches_real_ipa_water_normal_budget() {
        // Real file ios/textures/water/normal_24.ktx is 256x256, 9 mips, 22,084 B on disk.
        let info = parse_ktx1(&ktx1_bytes(256, 256, 9, 0x8C03), 1 << 20).unwrap();
        assert_eq!(info.format, PixelFormat::Pvrtc2Rgba);
        let gpu = info.gpu_bytes.unwrap();
        // Base level = 16,384 B; IMG-padded chain = 21,952 B; RGBA8 with mips = 349,524 B.
        assert_eq!(gpu, 21_952);
        assert_eq!(info.rgba8_equivalent_bytes, Some(349_524));
        assert!(info.expansion_ratio_permille.unwrap() > 15_000);
    }

    #[test]
    fn etc1_and_astc_block_math() {
        let etc = parse_ktx1(&ktx1_bytes(1024, 1024, 11, 0x8D64), 1 << 30).unwrap();
        assert_eq!(etc.format, PixelFormat::Etc1Rgb8);
        assert_eq!(etc.gpu_bytes, Some(699_064));
        let astc = PixelFormat::Astc {
            block_w: 4,
            block_h: 4,
            srgb: false,
        };
        assert_eq!(astc.level_bytes(65, 33, 1), Some(17 * 9 * 16));
        let astc8 = PixelFormat::Astc {
            block_w: 8,
            block_h: 8,
            srgb: false,
        };
        assert_eq!(astc8.level_bytes(256, 256, 1), Some(32 * 32 * 16));
    }

    #[test]
    fn dds_formats_and_caps() {
        let dxt5 = parse_dds(&dds_bytes(128, 32, 8, b"DXT5"), 1 << 20).unwrap();
        assert_eq!(dxt5.format, PixelFormat::Bc3 { srgb: false });
        assert_eq!(
            dxt5.gpu_bytes,
            Some(4096 + 1024 + 256 + 64 + 32 + 16 + 16 + 16)
        );

        let mut dx10 = dds_bytes(256, 256, 9, b"DX10");
        dx10.resize(148, 0);
        dx10[128..132].copy_from_slice(&61u32.to_le_bytes()); // R8_UNORM
        dx10[140..144].copy_from_slice(&1u32.to_le_bytes());
        let r8 = parse_dds(&dx10, 1 << 20).unwrap();
        assert_eq!(r8.container, TextureContainer::DdsDx10);
        assert_eq!(r8.format, PixelFormat::R8);
        assert_eq!(
            r8.gpu_bytes,
            Some(65_536 + 16_384 + 4_096 + 1_024 + 256 + 64 + 16 + 4 + 1)
        );

        assert!(parse_dds(&dds_bytes(128, 128, 40, b"DXT1"), 1 << 20).is_err());
        assert!(parse_ktx1(&ktx1_bytes(16_384, 16_384, 15, 0x8C03), 1024).is_err());
        assert!(parse_dds(&dds_bytes(64, 64, 1, b"DX10"), 1 << 20).is_err());
    }
}
