//! Index preserved Roblox game-data folders from an exported directory or
//! directly from an IPA without extracting native code.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use rbx_ipa::{
    build_export_plan, inspect_path, inspect_reader, AssetKind, DataExportPlan, EntryReport,
    InspectOptions, IpaReport, SafeRelPath,
};
use serde::{Deserialize, Serialize};
use zip::ZipArchive;

use crate::asset::ContentIndex;
use crate::place::{load_place_bytes, LoadedPlace, PlaceLoadOptions};
use crate::script::BytecodePolicy;
use crate::{PlaceError, PlaceLimits, Result};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleFile {
    pub relative_path: String,
    pub bytes: u64,
    pub kind: String,
    pub blake3: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleCatalog {
    pub root_label: String,
    pub files: usize,
    pub total_bytes: u64,
    pub by_kind: std::collections::BTreeMap<String, usize>,
    pub models_and_places: Vec<BundleFile>,
    pub meshes: Vec<BundleFile>,
    pub textures: Vec<BundleFile>,
    pub luau_sources: Vec<BundleFile>,
    pub localization: Vec<BundleFile>,
    pub fonts: Vec<BundleFile>,
    pub configs: Vec<BundleFile>,
}

#[derive(Debug)]
pub struct GameDataBundle {
    pub catalog: BundleCatalog,
    pub content_index: ContentIndex,
    storage: Storage,
}

#[derive(Debug)]
enum Storage {
    Directory(PathBuf),
    Ipa {
        path: PathBuf,
        app_prefix: Option<String>,
        entries: std::collections::BTreeMap<String, EntryReport>,
    },
    Memory(std::collections::BTreeMap<String, Vec<u8>>),
}

fn kind_tag(kind: &AssetKind) -> &'static str {
    match kind {
        AssetKind::ModelBinary | AssetKind::ModelXml => "model",
        AssetKind::Mesh => "mesh",
        AssetKind::TextureKtx | AssetKind::TextureDds => "compressed_texture",
        AssetKind::ImagePng | AssetKind::ImageJpeg => "image",
        AssetKind::LuauSource => "luau_source",
        AssetKind::LuauBytecodeLike => "luau_bytecode_like",
        AssetKind::LocalizationCsv | AssetKind::StringsTable => "localization",
        AssetKind::Font => "font",
        AssetKind::ConfigJson | AssetKind::CompressionDictionary => "config_json",
        AssetKind::ShaderPack => "shader_pack",
        _ => "other",
    }
}

fn normalize_framework_rel(raw: &str, app_prefix: Option<&str>) -> Option<String> {
    if let Some(prefix) = app_prefix {
        let rest = raw.strip_prefix(prefix)?.strip_prefix('/')?;
        let inner = rest.strip_prefix("Frameworks/RobloxLib.framework/")?;
        return Some(inner.to_owned());
    }
    if let Some(inner) = raw.strip_prefix("RobloxLib.framework/") {
        return Some(inner.to_owned());
    }
    Some(raw.trim_start_matches('/').to_owned())
}

fn add_entry(
    cat: &mut BundleCatalog,
    rel: String,
    size: u64,
    kind: AssetKind,
    hash: Option<String>,
) {
    let tag = kind_tag(&kind);
    *cat.by_kind.entry(tag.to_owned()).or_default() += 1;
    let file = BundleFile {
        relative_path: rel,
        bytes: size,
        kind: format!("{kind:?}"),
        blake3: hash,
    };
    cat.files += 1;
    cat.total_bytes = cat.total_bytes.saturating_add(size);
    match tag {
        "model" => cat.models_and_places.push(file),
        "mesh" => cat.meshes.push(file),
        "compressed_texture" => cat.textures.push(file),
        "luau_source" | "luau_bytecode_like" => cat.luau_sources.push(file),
        "localization" => cat.localization.push(file),
        "font" => cat.fonts.push(file),
        "config_json" => cat.configs.push(file),
        _ => {}
    }
}

impl GameDataBundle {
    pub fn from_ipa_path(
        path: &Path,
        options: InspectOptions,
        limits: &rbx_ipa::InspectLimits,
    ) -> Result<(Self, IpaReport, DataExportPlan)> {
        let report = inspect_path(path, limits, options)?;
        let plan = build_export_plan(&report, &rbx_ipa::ExportPolicy::default())?;
        let mut cat = BundleCatalog {
            root_label: path.display().to_string(),
            ..BundleCatalog::default()
        };
        let mut index = ContentIndex::new();
        let mut entries = std::collections::BTreeMap::new();
        for e in &report.entries {
            if let Some(rel) =
                normalize_framework_rel(e.path.as_str(), report.app_bundle_path.as_deref())
            {
                if let Ok(safe) = SafeRelPath::parse(&rel) {
                    index.insert(&safe);
                }
                if plan.items.iter().any(|it| it.path == e.path) {
                    add_entry(&mut cat, rel, e.uncompressed_size, e.kind, e.blake3.clone());
                }
            }
            entries.insert(e.path.as_str().to_owned(), e.clone());
        }
        let bundle = Self {
            catalog: cat,
            content_index: index,
            storage: Storage::Ipa {
                path: path.to_path_buf(),
                app_prefix: report.app_bundle_path.clone(),
                entries,
            },
        };
        Ok((bundle, report, plan))
    }

    pub fn from_ipa_reader<R: Read + std::io::Seek>(
        reader: R,
        label: &str,
        options: InspectOptions,
        limits: &rbx_ipa::InspectLimits,
    ) -> Result<Self> {
        // Materialize selected entries into memory from a validated report + second pass.
        let mut reader = reader;
        let report = inspect_reader(&mut reader, label, limits, options)?;
        reader.rewind().map_err(PlaceError::Io)?;
        let mut zip = ZipArchive::new(reader).map_err(|e| PlaceError::Zip(e.to_string()))?;
        let mut cat = BundleCatalog {
            root_label: label.to_owned(),
            ..BundleCatalog::default()
        };
        let mut index = ContentIndex::new();
        let mut mem = std::collections::BTreeMap::new();
        for e in &report.entries {
            if !matches!(
                e.reuse,
                rbx_ipa::ReuseTier::DirectAsset
                    | rbx_ipa::ReuseTier::NeedsDecoder
                    | rbx_ipa::ReuseTier::EngineBound
            ) {
                continue;
            }
            let Some(rel) =
                normalize_framework_rel(e.path.as_str(), report.app_bundle_path.as_deref())
            else {
                continue;
            };
            if e.uncompressed_size > 32 * 1024 * 1024 {
                continue;
            }
            let f = zip
                .by_name(e.path.as_str())
                .map_err(|err| PlaceError::Zip(err.to_string()))?;
            let mut buf = Vec::with_capacity(e.uncompressed_size as usize);
            f.take(e.uncompressed_size + 1)
                .read_to_end(&mut buf)
                .map_err(PlaceError::Io)?;
            if buf.len() as u64 != e.uncompressed_size {
                return Err(PlaceError::Zip(format!(
                    "size mismatch for {}",
                    e.path.as_str()
                )));
            }
            if let Ok(safe) = SafeRelPath::parse(&rel) {
                index.insert(&safe);
            }
            add_entry(
                &mut cat,
                rel.clone(),
                e.uncompressed_size,
                e.kind,
                e.blake3.clone(),
            );
            mem.insert(rel, buf);
        }
        Ok(Self {
            catalog: cat,
            content_index: index,
            storage: Storage::Memory(mem),
        })
    }

    /// Index an already-exported data root (paths relative to `RobloxLib.framework/`).
    pub fn from_exported_dir(root: &Path) -> Result<Self> {
        let mut files = Vec::new();
        walk_dir(root, root, 0, &mut files)?;
        let mut cat = BundleCatalog {
            root_label: root.display().to_string(),
            ..BundleCatalog::default()
        };
        let mut index = ContentIndex::new();
        for (rel, size) in files {
            let safe = SafeRelPath::parse(&rel).map_err(PlaceError::Ipa)?;
            let kind = classify_exported_file(root, &rel);
            index.insert(&safe);
            add_entry(&mut cat, rel, size, kind, None);
        }
        Ok(Self {
            catalog: cat,
            content_index: index,
            storage: Storage::Directory(root.to_path_buf()),
        })
    }

    pub fn read_file(&self, rel: &str, max_bytes: u64) -> Result<Vec<u8>> {
        match &self.storage {
            Storage::Memory(mem) => {
                let b = mem
                    .get(rel)
                    .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))?;
                if b.len() as u64 > max_bytes {
                    return Err(PlaceError::TooLarge {
                        actual: b.len(),
                        max: max_bytes as usize,
                    });
                }
                Ok(b.clone())
            }
            Storage::Directory(root) => {
                let safe = SafeRelPath::parse(rel).map_err(PlaceError::Ipa)?;
                let p = root.join(safe.as_str());
                let canon_root = std::fs::canonicalize(root)?;
                let canon = std::fs::canonicalize(&p)?;
                if !canon.starts_with(&canon_root) || !canon.is_file() {
                    return Err(std::io::Error::from(std::io::ErrorKind::NotFound).into());
                }
                let meta = std::fs::metadata(&canon)?;
                if meta.len() > max_bytes {
                    return Err(PlaceError::TooLarge {
                        actual: meta.len().min(usize::MAX as u64) as usize,
                        max: max_bytes as usize,
                    });
                }
                Ok(std::fs::read(canon)?)
            }
            Storage::Ipa {
                path,
                app_prefix,
                entries,
            } => {
                let full = if let Some(prefix) = app_prefix {
                    format!("{prefix}/Frameworks/RobloxLib.framework/{rel}")
                } else {
                    rel.to_owned()
                };
                let meta = entries
                    .get(&full)
                    .ok_or_else(|| PlaceError::Zip(format!("entry not indexed: {full}")))?;
                if meta.uncompressed_size > max_bytes {
                    return Err(PlaceError::TooLarge {
                        actual: meta.uncompressed_size.min(usize::MAX as u64) as usize,
                        max: max_bytes as usize,
                    });
                }
                let file = File::open(path)?;
                let mut zip = ZipArchive::new(file).map_err(|e| PlaceError::Zip(e.to_string()))?;
                let zf = zip
                    .by_name(&full)
                    .map_err(|e| PlaceError::Zip(e.to_string()))?;
                let mut out = Vec::with_capacity(meta.uncompressed_size as usize);
                zf.take(meta.uncompressed_size.saturating_add(1))
                    .read_to_end(&mut out)?;
                if out.len() as u64 != meta.uncompressed_size {
                    return Err(PlaceError::Zip(format!("size mismatch for {full}")));
                }
                if let Some(expected) = &meta.blake3 {
                    let got = blake3::hash(&out).to_hex().to_string();
                    if &got != expected {
                        return Err(PlaceError::Zip(format!("BLAKE3 mismatch for {full}")));
                    }
                }
                Ok(out)
            }
        }
    }

    pub fn load_model(
        &self,
        rel: &str,
        limits: &PlaceLimits,
        policy: BytecodePolicy,
    ) -> Result<LoadedPlace> {
        let bytes = self.read_file(rel, limits.max_file_bytes as u64)?;
        let options = PlaceLoadOptions {
            bytecode_policy: policy,
            content_index: Some(&self.content_index),
            recover_raw_sources: true,
        };
        let name = rel.rsplit('/').next().unwrap_or(rel);
        load_place_bytes(name, &bytes, limits, options)
    }
}

fn classify_exported_file(root: &Path, rel: &str) -> AssetKind {
    let lower = rel.to_ascii_lowercase();
    if lower.ends_with(".rbxl")
        || lower.ends_with(".rbxm")
        || lower.ends_with(".rbxlx")
        || lower.ends_with(".rbxmx")
    {
        if let Ok(mut f) = File::open(root.join(rel)) {
            let mut prefix = [0u8; 256];
            if let Ok(n) = f.read(&mut prefix) {
                let p = prefix[..n]
                    .strip_prefix(&[0xef, 0xbb, 0xbf])
                    .unwrap_or(&prefix[..n]);
                let trimmed = {
                    let mut i = 0;
                    while i < p.len() && p[i].is_ascii_whitespace() {
                        i += 1;
                    }
                    &p[i..]
                };
                if trimmed.starts_with(b"<roblox") || trimmed.starts_with(b"<?xml") {
                    return AssetKind::ModelXml;
                }
            }
        }
    }
    classify_by_ext(rel)
}

fn classify_by_ext(rel: &str) -> AssetKind {
    let lower = rel.to_ascii_lowercase();
    if lower.ends_with(".rbxl") || lower.ends_with(".rbxm") {
        AssetKind::ModelBinary
    } else if lower.ends_with(".mesh") {
        AssetKind::Mesh
    } else if lower.ends_with(".ktx") {
        AssetKind::TextureKtx
    } else if lower.ends_with(".dds") {
        AssetKind::TextureDds
    } else if lower.ends_with(".png") {
        AssetKind::ImagePng
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        AssetKind::ImageJpeg
    } else if lower.ends_with(".lua") || lower.ends_with(".luau") {
        AssetKind::LuauSource
    } else if lower.ends_with(".csv") {
        AssetKind::LocalizationCsv
    } else if lower.ends_with(".ttf") || lower.ends_with(".otf") || lower.ends_with(".ttc") {
        AssetKind::Font
    } else if lower.ends_with(".json") {
        AssetKind::ConfigJson
    } else {
        AssetKind::Plist
    }
}

fn walk_dir(root: &Path, cur: &Path, depth: usize, out: &mut Vec<(String, u64)>) -> Result<()> {
    if depth > 24 {
        return Err(PlaceError::LimitExceeded {
            limit: "bundle_dir_depth",
            actual: depth.to_string(),
        });
    }
    for entry in std::fs::read_dir(cur)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        let p = entry.path();
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            walk_dir(root, &p, depth + 1, out)?;
        } else if ft.is_file() {
            let rel = p
                .strip_prefix(root)
                .map_err(|_| PlaceError::Container("strip_prefix failed".into()))?
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, entry.metadata()?.len()));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    #[test]
    fn indexes_validated_ipa_and_loads_xml_model_without_native_code() {
        let xml = br#"<roblox version="4"><Item class="Folder" referent="R0"><Properties><string name="Name">RootFolder</string></Properties></Item></roblox>"#;
        let mut bytes = Vec::new();
        {
            let mut w = zip::ZipWriter::new(Cursor::new(&mut bytes));
            let opt =
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            w.start_file("Payload/Demo.app/Info.plist", opt).unwrap();
            w.write_all(b"<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>CFBundleExecutable</key><string>Demo</string></dict></plist>").unwrap();
            w.start_file(
                "Payload/Demo.app/Frameworks/RobloxLib.framework/ExtraContent/models/Test.rbxm",
                opt,
            )
            .unwrap();
            w.write_all(xml).unwrap();
            w.start_file(
                "Payload/Demo.app/Frameworks/RobloxLib.framework/content/textures/dot.png",
                opt,
            )
            .unwrap();
            w.write_all(b"\x89PNG\r\n\x1a\nfake").unwrap();
            w.start_file("Payload/Demo.app/Demo", opt).unwrap();
            // Thin arm64 Mach-O magic + minimal header so native code is detected.
            let mut macho = vec![0u8; 32];
            macho[0..4].copy_from_slice(&0xfeed_faccu32.to_le_bytes());
            macho[4..8].copy_from_slice(&0x0100_000cu32.to_le_bytes());
            macho[16..20].copy_from_slice(&2u32.to_le_bytes());
            w.write_all(&macho).unwrap();
            w.finish().unwrap();
        }
        let bundle = GameDataBundle::from_ipa_reader(
            Cursor::new(bytes),
            "synthetic.ipa",
            InspectOptions {
                hash_data_files: true,
                hash_archive: false,
                include_entries: true,
            },
            &rbx_ipa::InspectLimits::default(),
        )
        .unwrap();
        assert!(bundle.catalog.models_and_places.len() == 1);
        assert!(!bundle.catalog.by_kind.contains_key("other"));
        let loaded = bundle
            .load_model(
                "ExtraContent/models/Test.rbxm",
                &PlaceLimits::default(),
                BytecodePolicy::default(),
            )
            .unwrap();
        assert_eq!(loaded.summary.stats.total_instances, 1);
        assert_eq!(
            bundle
                .content_index
                .resolve("rbxasset://textures/dot.png")
                .status,
            crate::asset::ResolutionStatus::Found
        );
        assert!(bundle.read_file("../Demo", 1024).is_err());
    }

    use std::io::Cursor;
}
