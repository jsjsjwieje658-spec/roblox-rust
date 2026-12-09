//! Bounded structural scanner for Roblox binary `.rbxm`/`.rbxl` containers.
//!
//! This inspects only chunk framing and (optionally) `SSTR` shared-string tables.
//! It never executes script payloads. Note that since 2026 Roblox also stores
//! `Tags` and `NetAssetRef` indices in `SSTR`, so byte-pattern counts are an
//! aggregate hint rather than a 1:1 script census.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use rbx_ipa::RBXM_BINARY_MAGIC;

use crate::{PlaceError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaceFormat {
    Binary,
    Xml,
}

pub fn detect_format(bytes: &[u8]) -> Result<PlaceFormat> {
    if bytes.starts_with(RBXM_BINARY_MAGIC) {
        return Ok(PlaceFormat::Binary);
    }
    let p = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    let window = &p[..p.len().min(512)];
    let mut i = 0;
    while i < window.len() && window[i].is_ascii_whitespace() {
        i += 1;
    }
    if window[i..].starts_with(b"<roblox") || window[i..].starts_with(b"<?xml") {
        return Ok(PlaceFormat::Xml);
    }
    Err(PlaceError::UnsupportedFormat)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContainerLimits {
    pub max_chunks: usize,
    pub max_declared_types: i32,
    pub max_declared_instances: i32,
    pub max_chunk_uncompressed: u32,
    pub inspect_sstr: bool,
    pub max_sstr_uncompressed: u32,
    pub max_sstr_entries: u32,
}

impl Default for ContainerLimits {
    fn default() -> Self {
        Self {
            max_chunks: 1_000_000,
            max_declared_types: 100_000,
            max_declared_instances: 2_000_000,
            max_chunk_uncompressed: 128 * 1024 * 1024,
            inspect_sstr: true,
            max_sstr_uncompressed: 64 * 1024 * 1024,
            max_sstr_entries: 1_000_000,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkSummary {
    pub name: String,
    pub compressed_len: u32,
    pub uncompressed_len: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SstrSummary {
    pub version: u32,
    pub entries: u32,
    pub total_payload_bytes: u64,
    pub empty: u32,
    pub utf8_text_like: u32,
    pub control_or_binary_like: u32,
    pub luau_bytecode_version_like: u32,
    /// Top first-byte values (hex `"00"`..`"ff"`), capped to 16 buckets.
    pub top_first_bytes: Vec<(String, u32)>,
    pub skipped_due_to_cap: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinaryContainerInfo {
    pub version: u16,
    pub declared_types: i32,
    pub declared_instances: i32,
    pub reserved_zero: bool,
    pub chunks: Vec<ChunkSummary>,
    pub chunk_counts: BTreeMap<String, u32>,
    pub sstr: Option<SstrSummary>,
    /// Compressed chunk codec census: `zstd`, `lz4`, or `raw` counts.
    pub chunk_codecs: BTreeMap<String, u32>,
    pub saw_end: bool,
    pub trailing_bytes: usize,
}

const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];

/// Roblox binary chunks are either raw (clen==0), raw-block LZ4, or Zstandard
/// frames (`28 b5 2f fd`, used by modern Roblox for CoreScript packages).
pub fn decompress_chunk(raw: &[u8], expected_len: usize) -> Result<Vec<u8>> {
    let out = if raw.starts_with(&ZSTD_MAGIC) {
        zstd::bulk::decompress(raw, expected_len)
            .map_err(|e| PlaceError::Container(format!("zstd: {e}")))?
    } else {
        lz4_flex::block::decompress(raw, expected_len)
            .map_err(|e| PlaceError::Container(format!("lz4: {e}")))?
    };
    if out.len() != expected_len {
        return Err(PlaceError::Container(format!(
            "decompressed {} B != declared {expected_len} B",
            out.len()
        )));
    }
    Ok(out)
}

fn u32_at(b: &[u8], off: usize) -> Result<u32> {
    let s = b
        .get(off..off + 4)
        .ok_or_else(|| PlaceError::Container("truncated u32".into()))?;
    Ok(u32::from_le_bytes(s.try_into().unwrap()))
}

fn scan_sstr(data: &[u8], limits: &ContainerLimits) -> Result<SstrSummary> {
    let version = u32_at(data, 0)?;
    if version != 0 {
        return Err(PlaceError::Container(format!(
            "unsupported SSTR version {version}"
        )));
    }
    let entries = u32_at(data, 4)?;
    if entries > limits.max_sstr_entries {
        return Err(PlaceError::LimitExceeded {
            limit: "max_sstr_entries",
            actual: entries.to_string(),
        });
    }
    let mut out = SstrSummary {
        version,
        entries,
        ..SstrSummary::default()
    };
    let mut hist = [0u32; 256];
    let mut off = 8usize;
    for _ in 0..entries {
        let after_hash = off
            .checked_add(16)
            .ok_or_else(|| PlaceError::Container("SSTR hash offset overflow".into()))?;
        let len = u32_at(data, after_hash)? as usize;
        let start = after_hash + 4;
        let end = start
            .checked_add(len)
            .ok_or_else(|| PlaceError::Container("SSTR entry length overflow".into()))?;
        let blob = data
            .get(start..end)
            .ok_or_else(|| PlaceError::Container("truncated SSTR blob".into()))?;
        off = end;
        out.total_payload_bytes = out.total_payload_bytes.saturating_add(len as u64);
        match blob.first().copied() {
            None => out.empty += 1,
            Some(first) => {
                hist[first as usize] += 1;
                let utf8_ok = std::str::from_utf8(blob).is_ok();
                if utf8_ok && first >= 0x09 {
                    out.utf8_text_like += 1;
                } else {
                    out.control_or_binary_like += 1;
                    if (1..=6).contains(&first) && !utf8_ok {
                        out.luau_bytecode_version_like += 1;
                    }
                }
            }
        }
    }
    let mut top: Vec<(String, u32)> = hist
        .iter()
        .enumerate()
        .filter(|(_, &c)| c > 0)
        .map(|(b, &c)| (format!("{b:02x}"), c))
        .collect();
    top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    top.truncate(16);
    out.top_first_bytes = top;
    Ok(out)
}

pub fn scan_binary_container(
    bytes: &[u8],
    limits: &ContainerLimits,
) -> Result<BinaryContainerInfo> {
    if bytes.len() < 32 {
        return Err(PlaceError::Container(
            "shorter than 32-byte binary header".into(),
        ));
    }
    if !bytes.starts_with(RBXM_BINARY_MAGIC) {
        return Err(PlaceError::Container("bad binary magic".into()));
    }
    let version = u16::from_le_bytes([bytes[14], bytes[15]]);
    if version != 0 {
        return Err(PlaceError::Container(format!(
            "unsupported header version {version}"
        )));
    }
    let declared_types = i32::from_le_bytes(bytes[16..20].try_into().unwrap());
    let declared_instances = i32::from_le_bytes(bytes[20..24].try_into().unwrap());
    if declared_types < 0 || declared_types > limits.max_declared_types {
        return Err(PlaceError::LimitExceeded {
            limit: "max_declared_types (or negative)",
            actual: declared_types.to_string(),
        });
    }
    if declared_instances < 0 || declared_instances > limits.max_declared_instances {
        return Err(PlaceError::LimitExceeded {
            limit: "max_declared_instances (or negative)",
            actual: declared_instances.to_string(),
        });
    }
    let reserved_zero = bytes[24..32].iter().all(|&b| b == 0);

    let mut info = BinaryContainerInfo {
        version,
        declared_types,
        declared_instances,
        reserved_zero,
        chunks: Vec::new(),
        chunk_counts: BTreeMap::new(),
        sstr: Some(SstrSummary::default()),
        chunk_codecs: BTreeMap::new(),
        saw_end: false,
        trailing_bytes: 0,
    };
    let mut sstr_total = SstrSummary::default();
    let mut sstr_seen = false;
    let mut off = 32usize;
    while off < bytes.len() {
        if info.chunks.len() >= limits.max_chunks {
            return Err(PlaceError::LimitExceeded {
                limit: "max_chunks",
                actual: info.chunks.len().to_string(),
            });
        }
        let hdr = bytes
            .get(off..off + 16)
            .ok_or_else(|| PlaceError::Container("trailing partial chunk header".into()))?;
        let raw_name: [u8; 4] = hdr[0..4].try_into().unwrap();
        let is_end = &raw_name[..3] == b"END";
        if !is_end && !raw_name.iter().all(|c| c.is_ascii_uppercase()) {
            return Err(PlaceError::Container(format!(
                "non-canonical chunk name {raw_name:02x?} at {off}"
            )));
        }
        let clen = u32::from_le_bytes(hdr[4..8].try_into().unwrap());
        let ulen = u32::from_le_bytes(hdr[8..12].try_into().unwrap());
        if ulen > limits.max_chunk_uncompressed {
            return Err(PlaceError::LimitExceeded {
                limit: "max_chunk_uncompressed",
                actual: ulen.to_string(),
            });
        }
        let stored = if clen == 0 { ulen } else { clen } as usize;
        let data_start = off + 16;
        let data_end = data_start
            .checked_add(stored)
            .ok_or_else(|| PlaceError::Container("chunk length overflow".into()))?;
        let raw = bytes.get(data_start..data_end).ok_or_else(|| {
            PlaceError::Container(format!(
                "chunk {:?} at {off} declares {stored} B past EOF",
                String::from_utf8_lossy(&raw_name)
            ))
        })?;
        let codec = if clen == 0 {
            "raw"
        } else if raw.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
            "zstd"
        } else {
            "lz4"
        };
        *info.chunk_codecs.entry(codec.to_owned()).or_default() += 1;
        let name = if is_end {
            "END".to_owned()
        } else {
            String::from_utf8(raw_name.to_vec()).unwrap()
        };
        *info.chunk_counts.entry(name.clone()).or_default() += 1;
        info.chunks.push(ChunkSummary {
            name: name.clone(),
            compressed_len: clen,
            uncompressed_len: ulen,
        });

        if name == "SSTR" && limits.inspect_sstr && !sstr_seen {
            if ulen > limits.max_sstr_uncompressed {
                sstr_total.skipped_due_to_cap = true;
            } else {
                let unpacked: std::borrow::Cow<'_, [u8]> = if clen == 0 {
                    std::borrow::Cow::Borrowed(raw)
                } else {
                    std::borrow::Cow::Owned(decompress_chunk(raw, ulen as usize).map_err(|e| {
                        PlaceError::Container(format!("SSTR decompress failed: {e}"))
                    })?)
                };
                let part = scan_sstr(&unpacked, limits)?;
                sstr_total.version = part.version;
                sstr_total.entries = sstr_total.entries.saturating_add(part.entries);
                sstr_total.total_payload_bytes = sstr_total
                    .total_payload_bytes
                    .saturating_add(part.total_payload_bytes);
                sstr_total.empty = sstr_total.empty.saturating_add(part.empty);
                sstr_total.utf8_text_like = sstr_total
                    .utf8_text_like
                    .saturating_add(part.utf8_text_like);
                sstr_total.control_or_binary_like = sstr_total
                    .control_or_binary_like
                    .saturating_add(part.control_or_binary_like);
                sstr_total.luau_bytecode_version_like = sstr_total
                    .luau_bytecode_version_like
                    .saturating_add(part.luau_bytecode_version_like);
                sstr_total.top_first_bytes = part.top_first_bytes;
                sstr_seen = true;
            }
        }

        off = data_end;
        if is_end {
            info.saw_end = true;
            info.trailing_bytes = bytes.len() - off;
            break;
        }
    }
    info.sstr = sstr_seen.then_some(sstr_total);
    Ok(info)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn wrap_single_chunk(
        name: &[u8; 4],
        uncompressed: &[u8],
        compress: bool,
    ) -> Vec<u8> {
        let mut out = Vec::from(RBXM_BINARY_MAGIC.as_slice());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&1i32.to_le_bytes());
        out.extend_from_slice(&2i32.to_le_bytes());
        out.extend_from_slice(&[0; 8]);
        let (clen, payload) = if compress {
            let c = lz4_flex::block::compress(uncompressed);
            (c.len() as u32, c)
        } else {
            (0, uncompressed.to_vec())
        };
        out.extend_from_slice(name);
        out.extend_from_slice(&clen.to_le_bytes());
        out.extend_from_slice(&(uncompressed.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&payload);
        out.extend_from_slice(b"END\0");
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&9u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(b"</roblox>");
        out
    }

    #[test]
    fn scans_sstr_lz4_and_raw_with_exact_counts() {
        let mut sstr = Vec::new();
        sstr.extend_from_slice(&0u32.to_le_bytes());
        sstr.extend_from_slice(&4u32.to_le_bytes());
        for blob in [
            &b""[..],
            b"local x: number = 1\n",
            b"\x04\xff\x80\x01",
            b"\x00",
        ] {
            sstr.extend_from_slice(&[0xabu8; 16]);
            sstr.extend_from_slice(&(blob.len() as u32).to_le_bytes());
            sstr.extend_from_slice(blob);
        }
        for compress in [false, true] {
            let file = wrap_single_chunk(b"SSTR", &sstr, compress);
            let info = scan_binary_container(&file, &ContainerLimits::default()).unwrap();
            assert_eq!(info.declared_instances, 2);
            assert!(info.saw_end && info.reserved_zero);
            assert_eq!(info.trailing_bytes, 0);
            let s = info.sstr.unwrap();
            assert_eq!(s.entries, 4);
            assert_eq!(s.empty, 1);
            assert_eq!(s.utf8_text_like, 1);
            assert_eq!(s.control_or_binary_like, 2);
            assert_eq!(s.luau_bytecode_version_like, 1);
            assert!(
                s.top_first_bytes.contains(&("04".to_owned(), 1)),
                "{:?}",
                s.top_first_bytes
            );
        }
    }

    #[test]
    fn rejects_bad_headers_lengths_and_sstr_versions() {
        let good = wrap_single_chunk(b"INST", &[0; 8], true);
        let inst_end = good.len() - 25;
        for n in [
            0,
            8,
            14,
            31,
            47,
            inst_end - 1,
            good.len() - 24,
            good.len() - 1,
        ] {
            if n < good.len() {
                assert!(
                    scan_binary_container(&good[..n], &ContainerLimits::default()).is_err(),
                    "cut at {n} unexpectedly succeeded"
                );
            }
        }
        // Cutting exactly between INST and END is structurally valid framing but lacks END.
        let no_end = scan_binary_container(&good[..inst_end], &ContainerLimits::default()).unwrap();
        assert!(!no_end.saw_end);
        let mut neg = good.clone();
        neg[20..24].copy_from_slice(&(-1i32).to_le_bytes());
        assert!(matches!(
            scan_binary_container(&neg, &ContainerLimits::default()),
            Err(PlaceError::LimitExceeded { .. })
        ));

        let mut bad_ver = Vec::new();
        bad_ver.extend_from_slice(&9u32.to_le_bytes());
        bad_ver.extend_from_slice(&0u32.to_le_bytes());
        let f = wrap_single_chunk(b"SSTR", &bad_ver, true);
        assert!(scan_binary_container(&f, &ContainerLimits::default()).is_err());

        let tiny = ContainerLimits {
            max_chunk_uncompressed: 4,
            ..ContainerLimits::default()
        };
        assert!(scan_binary_container(&good, &tiny).is_err());
    }
}
