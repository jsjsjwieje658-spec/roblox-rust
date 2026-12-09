use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use zip::ZipArchive;

use crate::classify::{AssetKind, ReuseTier};
use crate::inspect::IpaReport;
use crate::path::SafeRelPath;
use crate::{IpaError, Result};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExportPolicy {
    /// Include `.rbxm`/`.rbxl` models and places (decodable rigs/places as well as
    /// engine-bound CoreScript UI models) for *offline structural analysis* only.
    /// Named for historical compatibility; `false` excludes all model/place files.
    pub include_engine_bound_models: bool,
    /// Include `shaders_metal_ios.pack` (RBXS). Off by default because its
    /// shader ABI belongs to RobloxLib, not a new renderer.
    pub include_shader_pack: bool,
    /// Include UIKit nibs/.car/bundled docs/config JS. Off by default.
    pub include_engine_bound_app_ui: bool,
    pub max_total_bytes: u64,
    pub overwrite: bool,
}

impl Default for ExportPolicy {
    fn default() -> Self {
        Self {
            include_engine_bound_models: true,
            include_shader_pack: false,
            include_engine_bound_app_ui: false,
            max_total_bytes: 256 * 1024 * 1024,
            overwrite: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportItem {
    pub path: SafeRelPath,
    pub uncompressed_size: u64,
    pub crc32: String,
    pub blake3: Option<String>,
    pub kind: AssetKind,
    pub reuse: ReuseTier,
    pub note: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KindCount {
    pub files: usize,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataExportPlan {
    pub source: String,
    pub app_bundle_path: Option<String>,
    pub app_version: Option<String>,
    pub dry_run_by_default: bool,
    pub total_files: usize,
    pub total_bytes: u64,
    pub excluded_native_code_files: usize,
    pub excluded_packaging_files: usize,
    pub by_kind: BTreeMap<String, KindCount>,
    pub items: Vec<ExportItem>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportOutcome {
    pub dest_root: PathBuf,
    pub dry_run: bool,
    pub files_verified: usize,
    pub files_written: usize,
    pub bytes_written: u64,
}

fn should_include(kind: AssetKind, reuse: ReuseTier, policy: &ExportPolicy) -> bool {
    if matches!(kind, AssetKind::ModelBinary | AssetKind::ModelXml) {
        return policy.include_engine_bound_models;
    }
    match reuse {
        ReuseTier::DirectAsset | ReuseTier::NeedsDecoder => true,
        ReuseTier::EngineBound => match kind {
            AssetKind::ShaderPack => policy.include_shader_pack,
            AssetKind::LuauSource => policy.include_engine_bound_models,
            AssetKind::NibOrStoryboard
            | AssetKind::AssetCatalog
            | AssetKind::MarkdownDoc
            | AssetKind::ConfigJs => policy.include_engine_bound_app_ui,
            _ => false,
        },
        ReuseTier::NativeCode | ReuseTier::Packaging | ReuseTier::Unclassified => false,
    }
}

pub fn build_export_plan(report: &IpaReport, policy: &ExportPolicy) -> Result<DataExportPlan> {
    let mut items = Vec::new();
    let mut total = 0u64;
    let mut by_kind: BTreeMap<String, KindCount> = BTreeMap::new();
    let mut excluded_native = 0usize;
    let mut excluded_packaging = 0usize;
    let mut warnings = Vec::new();

    let mut sorted: Vec<_> = report.entries.iter().collect();
    sorted.sort_by(|a, b| a.path.cmp(&b.path));
    for e in sorted {
        if e.reuse == ReuseTier::NativeCode {
            excluded_native += 1;
        }
        if e.reuse == ReuseTier::Packaging {
            excluded_packaging += 1;
        }
        if !should_include(e.kind, e.reuse, policy) {
            continue;
        }
        total = total
            .checked_add(e.uncompressed_size)
            .ok_or_else(|| IpaError::LimitExceeded {
                limit: "export total overflow",
                actual: "u64 overflow".into(),
                entry: e.path.to_string(),
            })?;
        if total > policy.max_total_bytes {
            return Err(IpaError::LimitExceeded {
                limit: "ExportPolicy.max_total_bytes",
                actual: total.to_string(),
                entry: e.path.to_string(),
            });
        }
        if e.blake3.is_none() {
            warnings.push(format!(
                "{} has no BLAKE3 digest; CRC32+size will be checked",
                e.path
            ));
        }
        let kc = by_kind.entry(format!("{:?}", e.kind)).or_default();
        kc.files += 1;
        kc.bytes += e.uncompressed_size;
        items.push(ExportItem {
            path: e.path.clone(),
            uncompressed_size: e.uncompressed_size,
            crc32: e.crc32.clone(),
            blake3: e.blake3.clone(),
            kind: e.kind,
            reuse: e.reuse,
            note: e.reason.clone(),
        });
    }

    Ok(DataExportPlan {
        source: report.source.clone(),
        app_bundle_path: report.app_bundle_path.clone(),
        app_version: report
            .app_info
            .as_ref()
            .and_then(|a| a.short_version.clone()),
        dry_run_by_default: true,
        total_files: items.len(),
        total_bytes: total,
        excluded_native_code_files: excluded_native,
        excluded_packaging_files: excluded_packaging,
        by_kind,
        items,
        warnings,
    })
}

fn ensure_dir_chain(root: &Path, rel: &SafeRelPath) -> Result<PathBuf> {
    let comps: Vec<&str> = rel.components().collect();
    let mut cur = root.to_path_buf();
    for dir in &comps[..comps.len().saturating_sub(1)] {
        cur.push(dir);
        match fs::symlink_metadata(&cur) {
            Ok(md) => {
                let ft = md.file_type();
                if ft.is_symlink() || !ft.is_dir() {
                    return Err(IpaError::Destination {
                        path: cur,
                        reason: "existing ancestor is a symlink or non-directory".into(),
                    });
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&cur).map_err(|e| IpaError::io(&cur, e))?;
            }
            Err(e) => return Err(IpaError::io(&cur, e)),
        }
    }
    let target = rel.join_under(root);
    if !target.starts_with(root) {
        return Err(IpaError::Destination {
            path: target,
            reason: "resolved path escaped canonical destination root".into(),
        });
    }
    Ok(target)
}

pub fn execute_export_plan(
    ipa_path: impl AsRef<Path>,
    plan: &DataExportPlan,
    dest_root: impl AsRef<Path>,
    overwrite: bool,
    dry_run: bool,
) -> Result<ExportOutcome> {
    let ipa_path = ipa_path.as_ref();
    let file = File::open(ipa_path).map_err(|e| IpaError::io(ipa_path, e))?;
    let mut zip = ZipArchive::new(file).map_err(|e| IpaError::Zip {
        entry: "<archive>".into(),
        message: e.to_string(),
    })?;

    let mut outcome = ExportOutcome {
        dest_root: dest_root.as_ref().to_path_buf(),
        dry_run,
        ..ExportOutcome::default()
    };
    if plan
        .items
        .iter()
        .any(|i| i.reuse == ReuseTier::NativeCode || i.kind == AssetKind::EngineBinary)
    {
        return Err(IpaError::PlanMismatch {
            entry: "<plan>".into(),
            reason: "refusing to export native executables as game data".into(),
        });
    }

    let canon_root = if dry_run {
        None
    } else {
        let root = dest_root.as_ref();
        if let Ok(md) = fs::symlink_metadata(root) {
            if md.file_type().is_symlink() || !md.is_dir() {
                return Err(IpaError::Destination {
                    path: root.to_path_buf(),
                    reason: "destination root must be a real directory, not a symlink/file".into(),
                });
            }
        } else {
            fs::create_dir_all(root).map_err(|e| IpaError::io(root, e))?;
        }
        Some(root.canonicalize().map_err(|e| IpaError::io(root, e))?)
    };

    for item in &plan.items {
        let safe = SafeRelPath::parse(item.path.as_str())?;
        let idx = zip
            .index_for_name(item.path.as_str())
            .ok_or_else(|| IpaError::PlanMismatch {
                entry: item.path.to_string(),
                reason: "entry no longer present in IPA".into(),
            })?;
        let mut entry = zip.by_index(idx).map_err(|e| IpaError::Zip {
            entry: safe.to_string(),
            message: e.to_string(),
        })?;
        if entry.is_symlink() || entry.encrypted() {
            return Err(IpaError::PlanMismatch {
                entry: safe.to_string(),
                reason: "symlink/encrypted entry rejected at export time".into(),
            });
        }
        let crc = format!("{:08x}", entry.crc32());
        if entry.size() != item.uncompressed_size || crc != item.crc32 {
            return Err(IpaError::PlanMismatch {
                entry: safe.to_string(),
                reason: format!(
                    "size/CRC changed: got {}/{} expected {}/{}",
                    entry.size(),
                    crc,
                    item.uncompressed_size,
                    item.crc32
                ),
            });
        }

        let target = match &canon_root {
            None => None,
            Some(root) => {
                let t = ensure_dir_chain(root, &safe)?;
                if let Ok(md) = fs::symlink_metadata(&t) {
                    let ft = md.file_type();
                    if ft.is_symlink() || !ft.is_file() {
                        return Err(IpaError::Destination {
                            path: t,
                            reason: "refusing to overwrite symlink or non-regular file".into(),
                        });
                    }
                    if !overwrite {
                        return Err(IpaError::Destination {
                            path: t,
                            reason: "file exists (pass overwrite=true to replace regular files)"
                                .into(),
                        });
                    }
                }
                Some(t)
            }
        };

        let mut hasher = blake3::Hasher::new();
        let mut buf = [0u8; 64 * 1024];
        let mut copied = 0u64;
        let mut writer: Option<BufWriter<File>> = match &target {
            None => None,
            Some(t) => {
                let f = OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .open(t)
                    .map_err(|e| IpaError::io(t, e))?;
                Some(BufWriter::new(f))
            }
        };
        while copied < item.uncompressed_size {
            let want = (item.uncompressed_size - copied).min(buf.len() as u64) as usize;
            let n = entry
                .read(&mut buf[..want])
                .map_err(|e| IpaError::io(safe.as_str(), e))?;
            if n == 0 {
                return Err(IpaError::PlanMismatch {
                    entry: safe.to_string(),
                    reason: format!("unexpected EOF at {copied}/{}", item.uncompressed_size),
                });
            }
            hasher.update(&buf[..n]);
            if let Some(w) = writer.as_mut() {
                w.write_all(&buf[..n])
                    .map_err(|e| IpaError::io(safe.as_str(), e))?;
            }
            copied += n as u64;
        }
        // Force end-of-stream CRC verification inside `zip` and detect trailing data.
        let mut extra = [0u8; 1];
        let trailing = entry.read(&mut extra).map_err(|e| IpaError::Zip {
            entry: safe.to_string(),
            message: format!("CRC/stream verification failed: {e}"),
        })?;
        if trailing != 0 {
            return Err(IpaError::PlanMismatch {
                entry: safe.to_string(),
                reason: "entry yielded more bytes than declared".into(),
            });
        }
        let digest = hasher.finalize().to_hex().to_string();
        if let Some(expected) = &item.blake3 {
            if &digest != expected {
                return Err(IpaError::PlanMismatch {
                    entry: safe.to_string(),
                    reason: "BLAKE3 digest mismatch".into(),
                });
            }
        }
        if let (Some(mut w), Some(t)) = (writer.take(), target) {
            w.flush().map_err(|e| IpaError::io(&t, e))?;
            let f = w
                .into_inner()
                .map_err(|e| IpaError::io(&t, e.into_error()))?;
            f.sync_all().map_err(|e| IpaError::io(&t, e))?;
            // Never preserve executable permission bits from an archive.
            let mut perms = f.metadata().map_err(|e| IpaError::io(&t, e))?.permissions();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                perms.set_mode(0o644);
            }
            #[cfg(not(unix))]
            perms.set_readonly(false);
            fs::set_permissions(&t, perms).map_err(|e| IpaError::io(&t, e))?;
            outcome.files_written += 1;
            outcome.bytes_written += copied;
        }
        outcome.files_verified += 1;
    }
    Ok(outcome)
}
