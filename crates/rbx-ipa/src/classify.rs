use serde::{Deserialize, Serialize};

use crate::macho::{is_macho_magic, looks_like_executable_path};

pub const RBXM_BINARY_MAGIC: &[u8; 14] = b"<roblox!\x89\xff\r\n\x1a\n";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetKind {
    EngineBinary,
    ShaderPack,
    ModelBinary,
    ModelXml,
    Mesh,
    TextureKtx,
    TextureDds,
    ImagePng,
    ImageJpeg,
    AssetCatalog,
    Font,
    LuauSource,
    LuauBytecodeLike,
    LocalizationCsv,
    StringsTable,
    ConfigJson,
    ConfigJs,
    CompressionDictionary,
    CertificatePem,
    Plist,
    NibOrStoryboard,
    MarkdownDoc,
    CodeSignature,
    ProvisioningProfile,
    Other,
}

impl AssetKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::EngineBinary => "Mach-O binary/framework",
            Self::ShaderPack => "Roblox Metal shader pack (RBXS)",
            Self::ModelBinary => "Roblox binary model/place (.rbxm/.rbxl)",
            Self::ModelXml => "Roblox XML model (.rbxm/.rbxl)",
            Self::Mesh => "Roblox mesh (.mesh)",
            Self::TextureKtx => "KTX1 GPU texture (.ktx/.tex)",
            Self::TextureDds => "DDS texture (.dds)",
            Self::ImagePng => "PNG image",
            Self::ImageJpeg => "JPEG image",
            Self::AssetCatalog => "Compiled Apple asset catalog (.car)",
            Self::Font => "Font (.ttf/.otf)",
            Self::LuauSource => "Plaintext Luau source",
            Self::LuauBytecodeLike => "Bytecode-like Luau blob",
            Self::LocalizationCsv => "Localization CSV",
            Self::StringsTable => "Apple .strings table",
            Self::ConfigJson => "JSON config/metadata",
            Self::ConfigJs => "JavaScript config/tooling",
            Self::CompressionDictionary => "Shared compression dictionary",
            Self::CertificatePem => "PEM certificate bundle",
            Self::Plist => "Property list",
            Self::NibOrStoryboard => "Compiled UIKit nib/storyboard",
            Self::MarkdownDoc => "Bundled Markdown doc",
            Self::CodeSignature => "Apple code-signature record",
            Self::ProvisioningProfile => "Provisioning profile",
            Self::Other => "Other resource",
        }
    }
}

/// How an original app resource relates to a clean-room Rust implementation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReuseTier {
    /// Standard formats usable as-is (subject to licensing/rights): TTF/OTF, PNG/JPEG, CSV, PEM.
    DirectAsset,
    /// Documented/decodable containers that still need an engine or GPU upload path.
    NeedsDecoder,
    /// Decodable or inspectable, but bound to proprietary Roblox engine APIs/ABIs.
    EngineBound,
    /// Compiled native code: never reusable as Rust data and never executed here.
    NativeCode,
    /// Code-signing / packaging records; excluded from data export.
    Packaging,
    /// Unclassified resource; kept out of export unless explicitly recognized.
    Unclassified,
}

impl ReuseTier {
    pub fn is_data_exportable(self) -> bool {
        matches!(
            self,
            Self::DirectAsset | Self::NeedsDecoder | Self::EngineBound
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Classification {
    pub kind: AssetKind,
    pub reuse: ReuseTier,
    pub reason: String,
    pub format_detail: Option<String>,
}

fn ext_lower(path: &str) -> String {
    path.rsplit('/')
        .next()
        .and_then(|n| n.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()))
        .unwrap_or_default()
}

fn starts_xml_roblox(prefix: &[u8]) -> bool {
    let p = prefix.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(prefix);
    let n = p.len().min(256);
    let s = &p[..n];
    let mut i = 0;
    while i < s.len() && s[i].is_ascii_whitespace() {
        i += 1;
    }
    s[i..].starts_with(b"<roblox") || s[i..].starts_with(b"<?xml")
}

fn classify_luau_bytes(prefix: &[u8]) -> (AssetKind, &'static str) {
    if prefix.is_empty() {
        return (AssetKind::LuauSource, "empty script treated as source");
    }
    let first = prefix[0];
    if first < 0x09 && std::str::from_utf8(prefix).is_err() {
        (
            AssetKind::LuauBytecodeLike,
            "leading Luau bytecode version byte with non-UTF-8 payload",
        )
    } else {
        (AssetKind::LuauSource, "UTF-8/printable script prefix")
    }
}

pub fn classify_entry(path: &str, prefix: &[u8], bundle_exec: Option<&str>) -> Classification {
    let ext = ext_lower(path);
    let lower = path.to_ascii_lowercase();
    let simple = |kind: AssetKind, reuse: ReuseTier, reason: &str| Classification {
        kind,
        reuse,
        reason: reason.to_owned(),
        format_detail: None,
    };
    let detailed =
        |kind: AssetKind, reuse: ReuseTier, reason: &str, detail: Option<String>| Classification {
            kind,
            reuse,
            reason: reason.to_owned(),
            format_detail: detail,
        };

    if lower.contains("/_codesignature/") || lower.ends_with("/codesignature/coderesources") {
        return simple(
            AssetKind::CodeSignature,
            ReuseTier::Packaging,
            "Apple signature record; invalidated on any rebuild",
        );
    }
    if lower.starts_with("meta-inf/") || lower.contains("/meta-inf/") {
        return simple(
            AssetKind::CodeSignature,
            ReuseTier::Packaging,
            "ZIP/repacker META-INF metadata; not Roblox game data",
        );
    }
    if ext == "mobileprovision" || lower.ends_with("/embedded.mobileprovision") {
        return simple(
            AssetKind::ProvisioningProfile,
            ReuseTier::Packaging,
            "Provisioning profile belongs to original signer",
        );
    }
    if is_macho_magic(prefix) {
        return simple(
            AssetKind::EngineBinary,
            ReuseTier::NativeCode,
            "Mach-O magic detected; native closed-source engine/app code",
        );
    }
    if looks_like_executable_path(path, bundle_exec) {
        return simple(
            AssetKind::EngineBinary,
            ReuseTier::NativeCode,
            "Executable/framework path without Mach-O magic in header window",
        );
    }
    if prefix.starts_with(b"RBXS") || (ext == "pack" && lower.contains("/shaders/")) {
        return detailed(
            AssetKind::ShaderPack,
            ReuseTier::EngineBound,
            "Precompiled/packed Metal variants coupled to RobloxLib uniform & vertex ABI",
            Some("RBXS".into()),
        );
    }
    if prefix.starts_with(RBXM_BINARY_MAGIC) {
        let core_ui = lower.contains("/extracontent/models/inexperience/")
            || lower.contains("/extracontent/models/universalapp/")
            || lower.contains("datamodelpatch");
        if core_ui {
            return simple(
                AssetKind::ModelBinary,
                ReuseTier::EngineBound,
                "Binary container is readable, but bundled CoreScripts/UI expect privileged Roblox engine APIs",
            );
        }
        return detailed(
            AssetKind::ModelBinary,
            ReuseTier::NeedsDecoder,
            "Roblox binary model/place container (LZ4 chunks, INST/PROP/PRNT/SSTR)",
            Some("binary-rbxm-v0".into()),
        );
    }
    if matches!(ext.as_str(), "rbxm" | "rbxl" | "rbxmx" | "rbxlx") && starts_xml_roblox(prefix) {
        return simple(
            AssetKind::ModelXml,
            ReuseTier::NeedsDecoder,
            "Roblox XML instance tree; requires property & API support",
        );
    }
    if ext == "mesh"
        || prefix.starts_with(b"version 1.")
        || prefix.starts_with(b"version 2.")
        || prefix.starts_with(b"version 3.")
        || prefix.starts_with(b"version 4.")
    {
        let ver = std::str::from_utf8(&prefix[..prefix.len().min(16)])
            .ok()
            .and_then(|s| s.lines().next())
            .map(str::to_owned);
        return detailed(
            AssetKind::Mesh,
            ReuseTier::NeedsDecoder,
            "Roblox mesh needs vertex/skinning/LOD decoder; v2/v4 are binary",
            ver,
        );
    }
    if prefix.starts_with(b"\xabKTX 11\xbb\r\n\x1a\n") || matches!(ext.as_str(), "ktx" | "tex") {
        return simple(
            AssetKind::TextureKtx,
            ReuseTier::NeedsDecoder,
            "KTX1 GPU texture; upload compressed (PVRTC/ETC/ASTC) instead of expanding to RGBA8",
        );
    }
    if prefix.starts_with(b"DDS ") || ext == "dds" {
        return simple(
            AssetKind::TextureDds,
            ReuseTier::NeedsDecoder,
            "DDS (DXT/BCn/DX10/raw); PowerVR Apple GPUs lack native BCn, so transcode offline or use raw R8/RGBA only when small",
        );
    }
    if prefix.starts_with(b"\x89PNG\r\n\x1a\n") || ext == "png" {
        return simple(AssetKind::ImagePng, ReuseTier::DirectAsset, "Standard PNG");
    }
    if prefix.starts_with(&[0xff, 0xd8, 0xff]) || matches!(ext.as_str(), "jpg" | "jpeg") {
        return simple(
            AssetKind::ImageJpeg,
            ReuseTier::DirectAsset,
            "Standard JPEG",
        );
    }
    if prefix.starts_with(b"OTTO")
        || prefix.starts_with(&[0, 1, 0, 0])
        || prefix.starts_with(b"true")
        || prefix.starts_with(b"ttcf")
        || matches!(ext.as_str(), "ttf" | "otf")
    {
        return simple(
            AssetKind::Font,
            ReuseTier::DirectAsset,
            "Standard sfnt TrueType/OpenType font (check font license before redistribution)",
        );
    }
    if lower.contains("shared_compression_dictionaries") || ext == "dict" {
        return simple(
            AssetKind::CompressionDictionary,
            ReuseTier::EngineBound,
            "Trained shared dictionary for Roblox transport/config payloads; not a general game-data store",
        );
    }
    if matches!(ext.as_str(), "lua" | "luau") {
        let (kind, why) = classify_luau_bytes(prefix);
        return simple(kind, ReuseTier::NeedsDecoder, why);
    }
    match ext.as_str() {
        "car" => simple(
            AssetKind::AssetCatalog,
            ReuseTier::EngineBound,
            "Compiled UIKit asset catalog",
        ),
        "csv" => simple(
            AssetKind::LocalizationCsv,
            ReuseTier::DirectAsset,
            "CSV localization table",
        ),
        "strings" => simple(
            AssetKind::StringsTable,
            ReuseTier::NeedsDecoder,
            "Apple strings table (plist or OpenStep)",
        ),
        "json" => simple(
            AssetKind::ConfigJson,
            ReuseTier::DirectAsset,
            "JSON metadata/config",
        ),
        "js" => simple(
            AssetKind::ConfigJs,
            ReuseTier::EngineBound,
            "Bundled JS profiler/tooling, not the 3D engine",
        ),
        "pem" | "cer" | "crt" => simple(
            AssetKind::CertificatePem,
            ReuseTier::DirectAsset,
            "PEM trust anchors",
        ),
        "plist" => simple(
            AssetKind::Plist,
            ReuseTier::NeedsDecoder,
            "Apple property list",
        ),
        "nib" | "storyboardc" => simple(
            AssetKind::NibOrStoryboard,
            ReuseTier::EngineBound,
            "Compiled UIKit archive referencing Roblox Objective-C/Swift classes",
        ),
        "md" => simple(
            AssetKind::MarkdownDoc,
            ReuseTier::EngineBound,
            "Bundled developer documentation; untrusted metadata only",
        ),
        _ => simple(
            AssetKind::Other,
            ReuseTier::Unclassified,
            "Unrecognized extension and magic",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magic_wins_over_misleading_extension() {
        let c = classify_entry("Payload/A.app/data.png", b"DDS |....", None);
        assert_eq!(c.kind, AssetKind::TextureDds);
        let c = classify_entry("Payload/A.app/x.txt", RBXM_BINARY_MAGIC, None);
        assert_eq!(c.kind, AssetKind::ModelBinary);
        let c = classify_entry("Payload/A.app/Other", b"\xcf\xfa\xed\xfe....", Some("A"));
        assert_eq!(c.kind, AssetKind::EngineBinary);
        assert_eq!(c.reuse, ReuseTier::NativeCode);
    }

    #[test]
    fn distinguishes_reusable_vs_engine_bound() {
        let font = classify_entry("Payload/A.app/f.ttf", &[0, 1, 0, 0, 0], None);
        assert_eq!(font.reuse, ReuseTier::DirectAsset);
        let sh = classify_entry(
            "Payload/A.app/F.framework/shaders/s.pack",
            b"RBXS\x0b\0\x01\0",
            None,
        );
        assert_eq!(
            (sh.kind, sh.reuse),
            (AssetKind::ShaderPack, ReuseTier::EngineBound)
        );
        let core = classify_entry(
            "Payload/A.app/F.framework/ExtraContent/models/InExperience/InExperience.rbxm",
            RBXM_BINARY_MAGIC,
            None,
        );
        assert_eq!(core.reuse, ReuseTier::EngineBound);
        let sig = classify_entry("Payload/A.app/_CodeSignature/CodeResources", b"{}", None);
        assert_eq!(sig.reuse, ReuseTier::Packaging);
        let meta = classify_entry("META-INF/com.apple.ZipMetadata.plist", b"bplist00", None);
        assert_eq!(meta.reuse, ReuseTier::Packaging);
        let bc = classify_entry("Payload/A.app/a.lua", b"\x04\xff\x80\x01", None);
        assert_eq!(bc.kind, AssetKind::LuauBytecodeLike);
        let src = classify_entry("Payload/A.app/a.lua", b"local x: number = 1\n", None);
        assert_eq!(src.kind, AssetKind::LuauSource);
    }
}
