use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read, Seek};
use std::path::Path;

use serde::{Deserialize, Serialize};
use zip::ZipArchive;

use crate::classify::{classify_entry, AssetKind, Classification, ReuseTier};
use crate::limits::InspectLimits;
use crate::macho::{is_macho_magic, parse_macho_header, MachoInfo};
use crate::path::SafeRelPath;
use crate::plist_info::{parse_info_plist, AppInfo};
use crate::texture::{parse_texture_header, sniff_texture, TextureInfo};
use crate::{IpaError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct InspectOptions {
    pub hash_data_files: bool,
    pub hash_archive: bool,
    pub include_entries: bool,
}

impl Default for InspectOptions {
    fn default() -> Self {
        Self {
            hash_data_files: true,
            hash_archive: true,
            include_entries: true,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rollup {
    pub files: usize,
    pub uncompressed_bytes: u64,
    pub compressed_bytes: u64,
    pub texture_gpu_bytes: u64,
    pub texture_rgba8_equivalent_bytes: u64,
}

impl Rollup {
    fn add(&mut self, size: u64, comp: u64, tex: Option<&TextureInfo>) {
        self.files += 1;
        self.uncompressed_bytes = self.uncompressed_bytes.saturating_add(size);
        self.compressed_bytes = self.compressed_bytes.saturating_add(comp);
        if let Some(t) = tex {
            self.texture_gpu_bytes = self
                .texture_gpu_bytes
                .saturating_add(t.gpu_bytes.unwrap_or(0));
            self.texture_rgba8_equivalent_bytes = self
                .texture_rgba8_equivalent_bytes
                .saturating_add(t.rgba8_equivalent_bytes.unwrap_or(0));
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryReport {
    pub path: SafeRelPath,
    pub uncompressed_size: u64,
    pub compressed_size: u64,
    pub compression: String,
    pub crc32: String,
    pub group: String,
    pub kind: AssetKind,
    pub reuse: ReuseTier,
    pub reason: String,
    pub format_detail: Option<String>,
    pub texture: Option<TextureInfo>,
    pub blake3: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachoFileReport {
    pub path: String,
    pub info: Option<MachoInfo>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextureTotals {
    pub parsed_textures: usize,
    pub block_compressed_textures: usize,
    pub gpu_bytes: u64,
    pub rgba8_equivalent_bytes: u64,
    pub bytes_saved_vs_rgba8: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observation {
    pub code: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpaReport {
    pub source: String,
    pub archive_bytes: u64,
    pub archive_blake3: Option<String>,
    pub app_bundle_path: Option<String>,
    pub app_info: Option<AppInfo>,
    pub zip_entries: usize,
    pub directory_entries: usize,
    pub file_count: usize,
    pub total_uncompressed: u64,
    pub total_compressed: u64,
    pub entries: Vec<EntryReport>,
    pub macho: Vec<MachoFileReport>,
    pub by_kind: BTreeMap<String, Rollup>,
    pub by_reuse: BTreeMap<String, Rollup>,
    pub by_group: BTreeMap<String, Rollup>,
    pub texture_totals: TextureTotals,
    pub observations: Vec<Observation>,
    pub warnings: Vec<String>,
}

#[derive(Debug)]
struct EntryMeta {
    index: usize,
    path: SafeRelPath,
    size: u64,
    compressed: u64,
    crc32: String,
    compression: String,
    is_dir: bool,
}

pub fn group_for(path: &SafeRelPath, app_prefix: Option<&str>) -> String {
    let raw = path.as_str();
    let Some(prefix) = app_prefix else {
        return format!(
            "<no-app>/{}",
            raw.split('/').take(2).collect::<Vec<_>>().join("/")
        );
    };
    let Some(rel) = raw.strip_prefix(prefix).and_then(|s| s.strip_prefix('/')) else {
        return format!("<outside-app>/{}", raw.split('/').next().unwrap_or(raw));
    };
    let parts: Vec<&str> = rel.split('/').collect();
    match parts.as_slice() {
        ["Frameworks", fw, rest @ ..] if *fw == "RobloxLib.framework" && !rest.is_empty() => {
            let take = rest.len().min(2);
            format!("RobloxLib.framework/{}", rest[..take].join("/"))
        }
        ["Frameworks", fw, ..] => format!("Frameworks/{fw}"),
        ["PlugIns", ext, ..] => format!("PlugIns/{ext}"),
        [single] => format!("{single} (file)"),
        [top, ..] => format!("{top}/"),
        [] => "<app-root>".into(),
    }
}

fn zip_err(entry: &str, e: zip::result::ZipError) -> IpaError {
    IpaError::Zip {
        entry: entry.to_owned(),
        message: e.to_string(),
    }
}

fn read_prefix<R: Read>(reader: R, cap: usize) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(cap.min(64 * 1024));
    reader.take(cap as u64).read_to_end(&mut out)?;
    Ok(out)
}

fn hash_entry<R: Read>(reader: R, expected: u64) -> std::io::Result<(String, u64)> {
    let mut limited = reader.take(expected);
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = limited.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((hasher.finalize().to_hex().to_string(), total))
}

fn preflight<R: Read + Seek>(
    zip: &mut ZipArchive<R>,
    limits: &InspectLimits,
    warnings: &mut Vec<String>,
) -> Result<Vec<EntryMeta>> {
    limits.validate()?;
    if zip.len() > limits.max_entries {
        return Err(IpaError::LimitExceeded {
            limit: "max_entries",
            actual: zip.len().to_string(),
            entry: "<archive>".into(),
        });
    }
    let mut seen_files = BTreeSet::new();
    let mut seen_dirs = BTreeSet::new();
    let mut total = 0u64;
    let mut metas = Vec::with_capacity(zip.len());
    let mut dir_reg_mode_count = 0usize;
    for index in 0..zip.len() {
        let f = zip
            .by_index(index)
            .map_err(|e| zip_err("<central-directory>", e))?;
        let raw = f.name().to_owned();
        let is_dir = f.is_dir();
        let path = if is_dir {
            SafeRelPath::parse_dir(&raw)?
        } else {
            SafeRelPath::parse(&raw)?
        };
        if f.encrypted() {
            return Err(IpaError::EncryptedEntry(raw));
        }
        if f.is_symlink() {
            return Err(IpaError::Symlink(raw));
        }
        if let Some(mode) = f.unix_mode() {
            let kind = mode & 0o170000;
            let ok = match kind {
                0 => true,
                0o040000 => is_dir,
                // Some third-party IPA repackers stamp `name/` directory entries as
                // S_IFREG|0755. Since the name ends in `/`, size is 0, and we never apply
                // archive modes to directories, accepting it as a directory is safe;
                // symlinks/FIFOs/devices/sockets remain strictly rejected above/below.
                0o100000 if is_dir => {
                    dir_reg_mode_count += 1;
                    true
                }
                0o100000 => !is_dir,
                _ => false,
            };
            if !ok {
                return Err(IpaError::UnsafePath {
                    path: raw,
                    reason: format!("unsupported unix file type mode 0o{mode:o}"),
                });
            }
        }
        if is_dir {
            seen_dirs.insert(path.clone());
            metas.push(EntryMeta {
                index,
                path,
                size: 0,
                compressed: 0,
                crc32: String::new(),
                compression: String::new(),
                is_dir: true,
            });
            continue;
        }
        if !seen_files.insert(path.clone()) || seen_dirs.contains(&path) {
            return Err(IpaError::DuplicateEntry(raw));
        }
        let size = f.size();
        let compressed = f.compressed_size();
        if size > limits.max_entry_uncompressed {
            return Err(IpaError::LimitExceeded {
                limit: "max_entry_uncompressed",
                actual: size.to_string(),
                entry: raw,
            });
        }
        total = total
            .checked_add(size)
            .ok_or_else(|| IpaError::LimitExceeded {
                limit: "max_total_uncompressed (overflow)",
                actual: "u64 overflow".into(),
                entry: raw.clone(),
            })?;
        if total > limits.max_total_uncompressed {
            return Err(IpaError::LimitExceeded {
                limit: "max_total_uncompressed",
                actual: total.to_string(),
                entry: raw,
            });
        }
        if size > 0 && compressed == 0 {
            return Err(IpaError::Zip {
                entry: raw,
                message: "non-empty entry declares zero compressed bytes".into(),
            });
        }
        if size >= limits.ratio_min_entry_bytes && compressed > 0 {
            let ratio = size / compressed.max(1);
            if ratio > limits.max_compression_ratio {
                if limits.reject_compression_bombs {
                    return Err(IpaError::CompressionBomb {
                        entry: raw,
                        ratio,
                        size,
                        compressed,
                    });
                }
                warnings.push(format!(
                    "high compression ratio {ratio}x on {path} ({size} -> {compressed} B)"
                ));
            }
        }
        metas.push(EntryMeta {
            index,
            path,
            size,
            compressed,
            crc32: format!("{:08x}", f.crc32()),
            compression: format!("{:?}", f.compression()),
            is_dir: false,
        });
    }
    if let Some(conflict) = seen_dirs.iter().find(|d| seen_files.contains(*d)) {
        return Err(IpaError::DuplicateEntry(format!(
            "{conflict} is both a directory and a regular file"
        )));
    }
    let file_names: BTreeSet<&str> = seen_files.iter().map(|p| p.as_str()).collect();
    for file in &seen_files {
        let mut rest = file.as_str();
        while let Some((parent, _)) = rest.rsplit_once('/') {
            if file_names.contains(parent) {
                return Err(IpaError::DuplicateEntry(format!(
                    "{parent} is both a regular file and an ancestor of {file}"
                )));
            }
            rest = parent;
        }
    }
    if dir_reg_mode_count > 0 {
        warnings.push(format!(
            "{dir_reg_mode_count} directory entries carry S_IFREG unix mode (repacker quirk); treated strictly as zero-byte directories"
        ));
    }
    Ok(metas)
}

fn find_plist(metas: &[EntryMeta]) -> Option<SafeRelPath> {
    metas
        .iter()
        .filter(|m| !m.is_dir)
        .map(|m| &m.path)
        .filter(|p| {
            let c: Vec<&str> = p.components().collect();
            c.len() == 3 && c[0] == "Payload" && c[1].ends_with(".app") && c[2] == "Info.plist"
        })
        .min()
        .cloned()
}

pub fn inspect_path(
    path: impl AsRef<Path>,
    limits: &InspectLimits,
    options: InspectOptions,
) -> Result<IpaReport> {
    let path = path.as_ref();
    let (archive_bytes, archive_blake3) = if options.hash_archive {
        let f = File::open(path).map_err(|e| IpaError::io(path, e))?;
        let meta = f.metadata().map_err(|e| IpaError::io(path, e))?;
        let mut reader = std::io::BufReader::new(f);
        let mut hasher = blake3::Hasher::new();
        let n = std::io::copy(&mut reader, &mut hasher).map_err(|e| IpaError::io(path, e))?;
        debug_assert_eq!(n, meta.len());
        (n, Some(hasher.finalize().to_hex().to_string()))
    } else {
        let meta = std::fs::metadata(path).map_err(|e| IpaError::io(path, e))?;
        (meta.len(), None)
    };
    let file = File::open(path).map_err(|e| IpaError::io(path, e))?;
    let label = path.display().to_string();
    let mut report = inspect_reader(file, label, limits, options)?;
    report.archive_bytes = archive_bytes;
    report.archive_blake3 = archive_blake3;
    Ok(report)
}

pub fn inspect_reader<R: Read + Seek>(
    reader: R,
    source: impl Into<String>,
    limits: &InspectLimits,
    options: InspectOptions,
) -> Result<IpaReport> {
    let mut warnings = Vec::new();
    let mut zip = ZipArchive::new(reader).map_err(|e| zip_err("<archive>", e))?;
    let metas = preflight(&mut zip, limits, &mut warnings)?;
    let plist_path = find_plist(&metas);
    if plist_path.is_none() {
        warnings.push("No Payload/<App>.app/Info.plist found at bundle root".into());
    }

    let mut app_info: Option<AppInfo> = None;
    let mut app_bundle_path: Option<String> = None;
    if let Some(pp) = &plist_path {
        let meta = metas.iter().find(|m| &m.path == pp).unwrap();
        if meta.size > limits.max_plist_bytes {
            return Err(IpaError::LimitExceeded {
                limit: "max_plist_bytes",
                actual: meta.size.to_string(),
                entry: pp.to_string(),
            });
        }
        let f = zip
            .by_index(meta.index)
            .map_err(|e| zip_err(pp.as_str(), e))?;
        let bytes = read_prefix(f, meta.size as usize).map_err(|e| IpaError::io(pp.as_str(), e))?;
        match parse_info_plist(&bytes) {
            Ok(info) => {
                app_bundle_path = pp.as_str().rsplit_once('/').map(|(dir, _)| dir.to_owned());
                app_info = Some(info);
            }
            Err(e) => warnings.push(format!("Info.plist parse failed: {e}")),
        }
    }

    let bundle_exec = app_info.as_ref().and_then(|a| a.executable.as_deref());
    let mut entries = Vec::new();
    let mut macho_reports = Vec::new();
    let mut by_kind: BTreeMap<String, Rollup> = BTreeMap::new();
    let mut by_reuse: BTreeMap<String, Rollup> = BTreeMap::new();
    let mut by_group: BTreeMap<String, Rollup> = BTreeMap::new();
    let mut texture_totals = TextureTotals::default();
    let mut observations = Vec::new();
    let mut total_uncompressed = 0u64;
    let mut total_compressed = 0u64;
    let mut file_count = 0usize;
    let mut seen_non_system: BTreeSet<String> = BTreeSet::new();
    let mut saw_decrypted = false;
    let mut saw_encrypted = false;
    let mut saw_truncated_cmds = false;

    for meta in metas.iter().filter(|m| !m.is_dir) {
        file_count += 1;
        total_uncompressed += meta.size;
        total_compressed += meta.compressed;
        let header_cap = limits.max_header_read.min(meta.size as usize);
        let prefix = {
            let f = zip
                .by_index(meta.index)
                .map_err(|e| zip_err(meta.path.as_str(), e))?;
            read_prefix(f, header_cap).map_err(|e| IpaError::io(meta.path.as_str(), e))?
        };
        let Classification {
            kind,
            reuse,
            reason,
            format_detail,
        } = classify_entry(meta.path.as_str(), &prefix, bundle_exec);

        let texture = if matches!(kind, AssetKind::TextureKtx | AssetKind::TextureDds)
            && sniff_texture(&prefix)
        {
            match parse_texture_header(&prefix, limits.max_texture_bytes) {
                Ok(info) => info,
                Err(e) => {
                    warnings.push(format!("{}: texture header warning: {e}", meta.path));
                    None
                }
            }
        } else {
            None
        };

        if let Some(t) = &texture {
            texture_totals.parsed_textures += 1;
            if t.format.is_block_compressed() {
                texture_totals.block_compressed_textures += 1;
            }
            texture_totals.gpu_bytes = texture_totals
                .gpu_bytes
                .saturating_add(t.gpu_bytes.unwrap_or(0));
            texture_totals.rgba8_equivalent_bytes = texture_totals
                .rgba8_equivalent_bytes
                .saturating_add(t.rgba8_equivalent_bytes.unwrap_or(0));
        }

        if kind == AssetKind::EngineBinary && is_macho_magic(&prefix) {
            let window = if meta.size > header_cap as u64 {
                let cap = limits.max_macho_read.min(meta.size as usize);
                let f = zip
                    .by_index(meta.index)
                    .map_err(|e| zip_err(meta.path.as_str(), e))?;
                read_prefix(f, cap).map_err(|e| IpaError::io(meta.path.as_str(), e))?
            } else {
                prefix.clone()
            };
            match parse_macho_header(&window, limits.max_macho_commands) {
                Ok(info) => {
                    for slice in &info.slices {
                        match slice.encryption {
                            crate::macho::EncryptionStatus::NotEncrypted => saw_decrypted = true,
                            crate::macho::EncryptionStatus::Encrypted => saw_encrypted = true,
                            crate::macho::EncryptionStatus::NotApplicable => {}
                        }
                        if slice.truncated_load_commands {
                            saw_truncated_cmds = true;
                        }
                        for dep in slice.non_system_dependencies() {
                            seen_non_system.insert(format!("{} -> {dep}", meta.path.file_name()));
                        }
                    }
                    for n in &info.notes {
                        warnings.push(format!("{}: {n}", meta.path));
                    }
                    macho_reports.push(MachoFileReport {
                        path: meta.path.to_string(),
                        info: Some(info),
                        error: None,
                    });
                }
                Err(e) => {
                    warnings.push(format!("{}: Mach-O parse warning: {e}", meta.path));
                    macho_reports.push(MachoFileReport {
                        path: meta.path.to_string(),
                        info: None,
                        error: Some(e.to_string()),
                    });
                }
            }
        }

        let blake3 = if options.hash_data_files && reuse.is_data_exportable() {
            let f = zip
                .by_index(meta.index)
                .map_err(|e| zip_err(meta.path.as_str(), e))?;
            let (hex, read) =
                hash_entry(f, meta.size).map_err(|e| IpaError::io(meta.path.as_str(), e))?;
            if read != meta.size {
                return Err(IpaError::PlanMismatch {
                    entry: meta.path.to_string(),
                    reason: format!("short read {read} != declared {}", meta.size),
                });
            }
            Some(hex)
        } else {
            None
        };

        let group = group_for(&meta.path, app_bundle_path.as_deref());
        let mut r = Rollup::default();
        r.add(meta.size, meta.compressed, texture.as_ref());
        by_kind.entry(format!("{:?}", kind)).or_default().add(
            meta.size,
            meta.compressed,
            texture.as_ref(),
        );
        by_reuse.entry(format!("{:?}", reuse)).or_default().add(
            meta.size,
            meta.compressed,
            texture.as_ref(),
        );
        by_group.entry(group.clone()).or_default().add(
            meta.size,
            meta.compressed,
            texture.as_ref(),
        );

        if options.include_entries {
            if let Some(app) = &app_bundle_path {
                if meta.path.starts_with_dir(app) {
                    let rel = &meta.path.as_str()[app.len() + 1..];
                    if matches!(rel, "README.md" | "ARCHITECTURE.md") {
                        observations.push(Observation {
                            code: "bundled_internal_doc".into(),
                            detail: format!(
                                "{} ({} B) — treat as untrusted documentation",
                                meta.path, meta.size
                            ),
                        });
                    }
                }
            }
            entries.push(EntryReport {
                path: meta.path.clone(),
                uncompressed_size: meta.size,
                compressed_size: meta.compressed,
                compression: meta.compression.clone(),
                crc32: meta.crc32.clone(),
                group,
                kind,
                reuse,
                reason,
                format_detail,
                texture,
                blake3,
            });
        }
    }
    let directory_entries = metas.iter().filter(|m| m.is_dir).count();
    texture_totals.bytes_saved_vs_rgba8 = texture_totals
        .rgba8_equivalent_bytes
        .saturating_sub(texture_totals.gpu_bytes);

    if let Some(info) = &app_info {
        if let Some(min_os) = &info.minimum_os_version {
            observations.push(Observation {
                code: "minimum_os".into(),
                detail: format!(
                    "MinimumOSVersion={min_os}; capabilities={:?}",
                    info.required_capabilities
                ),
            });
        }
        if info.required_capabilities.iter().any(|c| c == "arm64")
            && !info.required_capabilities.iter().any(|c| c == "armv7")
        {
            observations.push(Observation {
                code: "arm64_only".into(),
                detail: "Requires arm64; 32-bit iOS devices cannot run this build".into(),
            });
        }
    }
    if saw_decrypted {
        observations.push(Observation {
            code: "decrypted_macho".into(),
            detail: "At least one Mach-O slice has cryptid=0 (FairPlay DRM absent), typical of dumped/sideload IPAs; binary integrity against App Store original is NOT proven".into(),
        });
    }
    if saw_encrypted {
        observations.push(Observation {
            code: "fairplay_encrypted".into(),
            detail: "At least one Mach-O slice has cryptid>0; encrypted code is not decrypted or executed".into(),
        });
    }
    if saw_truncated_cmds {
        observations.push(Observation {
            code: "macho_header_window".into(),
            detail: "Some load commands lay beyond the read window; dependency list may be partial"
                .into(),
        });
    }
    for dep in seen_non_system {
        observations.push(Observation {
            code: "non_system_dependency".into(),
            detail: dep,
        });
    }

    Ok(IpaReport {
        source: source.into(),
        archive_bytes: 0,
        archive_blake3: None,
        app_bundle_path,
        app_info,
        zip_entries: metas.len(),
        directory_entries,
        file_count,
        total_uncompressed,
        total_compressed,
        entries,
        macho: macho_reports,
        by_kind,
        by_reuse,
        by_group,
        texture_totals,
        observations,
        warnings,
    })
}
