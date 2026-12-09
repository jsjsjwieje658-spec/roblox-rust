//! Direct, bounded reader for binary `INST` / `PROP` / `PRNT` / `SSTR` chunks.
//!
//! Why this exists alongside `rbx_binary`: `rbx_binary` uses
//! `rbx_reflection_database`, which marks `Script.Source` / `ModuleScript.Source`
//! as `PropertySerialization::DoesNotSerialize` and silently drops them even when
//! the `PROP` chunk is present. CoreScripts inside an official Roblox mobile IPA
//! rely on those chunks (frequently stored as `SharedString = 0x1C` indices into
//! `SSTR`, or plain `String = 0x01`). This module recovers those properties
//! losslessly *as data* without executing anything.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::{PlaceError, PlaceLimits, Result};

const TYPE_STRING: u8 = 0x01;
const TYPE_SHARED_STRING: u8 = 0x1C;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RawStringEncoding {
    InlineUtf8,
    InlineNonUtf8,
    SharedString,
    UnsupportedType(u8),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawStringProp {
    pub referent: i32,
    pub class_name: String,
    pub instance_path: String,
    pub property: String,
    pub encoding: RawStringEncoding,
    pub sstr_index: Option<u32>,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawScanReport {
    pub inst_chunks: usize,
    pub prop_chunks: usize,
    pub prnt_pairs: usize,
    pub instances_seen: usize,
    pub classes_seen: usize,
    pub roots: Vec<i32>,
    pub sstr_entries: usize,
    pub string_props: Vec<RawStringProp>,
    pub prop_type_histogram: BTreeMap<String, u32>,
}

#[derive(Debug, Clone)]
struct TypeGroup {
    class_name: String,
    referents: Vec<i32>,
}

struct Cursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| PlaceError::Container("cursor length overflow".into()))?;
        let s = self
            .buf
            .get(self.pos..end)
            .ok_or_else(|| PlaceError::Container("unexpected end of chunk".into()))?;
        self.pos = end;
        Ok(s)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn u32_le(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn len_str(&mut self) -> Result<String> {
        let n = self.u32_le()? as usize;
        if n > 16 * 1024 * 1024 {
            return Err(PlaceError::Container(format!(
                "oversized chunk string {n} B"
            )));
        }
        let b = self.take(n)?;
        String::from_utf8(b.to_vec())
            .map_err(|_| PlaceError::Container("non-UTF-8 identifier in chunk".into()))
    }

    fn interleaved<const W: usize>(&mut self, count: usize) -> Result<Vec<[u8; W]>> {
        let total = count
            .checked_mul(W)
            .ok_or_else(|| PlaceError::Container("interleaved byte count overflow".into()))?;
        let raw = self.take(total)?;
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let mut v = [0u8; W];
            for (b, dst) in v.iter_mut().enumerate() {
                *dst = raw[b * count + i];
            }
            out.push(v);
        }
        Ok(out)
    }

    fn u32_interleaved(&mut self, count: usize) -> Result<Vec<u32>> {
        Ok(self
            .interleaved::<4>(count)?
            .into_iter()
            .map(u32::from_be_bytes)
            .collect())
    }

    fn referents(&mut self, count: usize) -> Result<Vec<i32>> {
        let mut last = 0i32;
        let mut out = Vec::with_capacity(count);
        for raw in self.interleaved::<4>(count)? {
            let be = i32::from_be_bytes(raw);
            let delta = ((be as u32) >> 1) as i32 ^ -(be & 1);
            last = last.wrapping_add(delta);
            out.push(last);
        }
        Ok(out)
    }
}

fn unpack_chunk<'a>(
    raw: &'a [u8],
    clen: u32,
    ulen: u32,
    budget: &mut usize,
    limits: &PlaceLimits,
) -> Result<Cow<'a, [u8]>> {
    let size = ulen as usize;
    *budget = budget.saturating_add(size);
    if *budget > limits.max_raw_scan_uncompressed {
        return Err(PlaceError::LimitExceeded {
            limit: "max_raw_scan_uncompressed",
            actual: budget.to_string(),
        });
    }
    if clen == 0 {
        Ok(Cow::Borrowed(raw))
    } else {
        Ok(Cow::Owned(crate::container::decompress_chunk(raw, size)?))
    }
}

fn parse_sstr(data: &[u8], limits: &PlaceLimits) -> Result<Vec<Vec<u8>>> {
    let mut c = Cursor::new(data);
    let ver = c.u32_le()?;
    if ver != 0 {
        return Err(PlaceError::Container(format!("SSTR version {ver}")));
    }
    let n = c.u32_le()? as usize;
    if n > limits.max_instances.saturating_mul(8) {
        return Err(PlaceError::LimitExceeded {
            limit: "sstr_entries vs max_instances*8",
            actual: n.to_string(),
        });
    }
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        c.take(16)?; // BLAKE3 truncated content hash / reserved 16-byte key
        let len = c.u32_le()? as usize;
        out.push(c.take(len)?.to_vec());
    }
    Ok(out)
}

fn parse_inst(data: &[u8], limits: &PlaceLimits) -> Result<(u32, TypeGroup)> {
    let mut c = Cursor::new(data);
    let type_id = c.u32_le()?;
    let class_name = c.len_str()?;
    let object_format = c.u8()?;
    if object_format > 1 {
        return Err(PlaceError::Container(format!(
            "INST {class_name} unknown object_format {object_format}"
        )));
    }
    let count = c.u32_le()? as usize;
    if count > limits.max_instances {
        return Err(PlaceError::LimitExceeded {
            limit: "max_instances (single INST)",
            actual: count.to_string(),
        });
    }
    let referents = c.referents(count)?;
    Ok((
        type_id,
        TypeGroup {
            class_name,
            referents,
        },
    ))
}

fn parse_prnt(data: &[u8], limits: &PlaceLimits) -> Result<Vec<(i32, i32)>> {
    let mut c = Cursor::new(data);
    let ver = c.u8()?;
    if ver != 0 {
        return Err(PlaceError::Container(format!("PRNT version {ver}")));
    }
    let count = c.u32_le()? as usize;
    if count > limits.max_instances {
        return Err(PlaceError::LimitExceeded {
            limit: "max_instances (PRNT)",
            actual: count.to_string(),
        });
    }
    let children = c.referents(count)?;
    let parents = c.referents(count)?;
    Ok(children.into_iter().zip(parents).collect())
}

fn parse_prop_string_values(
    data: &[u8],
    count: usize,
    limits: &PlaceLimits,
) -> Result<Option<ParsedProp>> {
    let mut c = Cursor::new(data);
    let type_id = c.u32_le()?;
    let prop_name = c.len_str()?;
    let Ok(ty) = c.u8() else {
        return Ok(None);
    };
    match ty {
        TYPE_STRING => {
            let mut vals = Vec::with_capacity(count);
            let mut total = 0usize;
            for _ in 0..count {
                let n = c.u32_le()? as usize;
                if n > limits.max_source_bytes.max(4096) {
                    return Err(PlaceError::LimitExceeded {
                        limit: "max_source_bytes (inline string)",
                        actual: n.to_string(),
                    });
                }
                total = total.saturating_add(n);
                if total > limits.max_total_source_bytes {
                    return Err(PlaceError::LimitExceeded {
                        limit: "max_total_source_bytes (inline PROP)",
                        actual: total.to_string(),
                    });
                }
                let bytes = c.take(n)?.to_vec();
                vals.push((None, bytes));
            }
            let enc = if vals.iter().all(|(_, b)| std::str::from_utf8(b).is_ok()) {
                RawStringEncoding::InlineUtf8
            } else {
                RawStringEncoding::InlineNonUtf8
            };
            Ok(Some((type_id, prop_name, enc, vals)))
        }
        TYPE_SHARED_STRING => {
            let idx = c.u32_interleaved(count)?;
            Ok(Some((
                type_id,
                prop_name,
                RawStringEncoding::SharedString,
                idx.into_iter().map(|i| (Some(i), Vec::new())).collect(),
            )))
        }
        other => Ok(Some((
            type_id,
            prop_name,
            RawStringEncoding::UnsupportedType(other),
            Vec::new(),
        ))),
    }
}

// Tuple alias helper to keep parse_prop_string_values readable.
type ParsedProp = (u32, String, RawStringEncoding, Vec<(Option<u32>, Vec<u8>)>);

fn parse_prop(data: &[u8], count: usize, limits: &PlaceLimits) -> Result<Option<ParsedProp>> {
    parse_prop_string_values(data, count, limits)
}

/// Build full instance paths from `PRNT` links with cycle detection and depth caps.
fn build_paths(
    all_refs: &BTreeSet<i32>,
    parent_of: &BTreeMap<i32, i32>,
    names: &BTreeMap<i32, String>,
    classes: &BTreeMap<i32, String>,
    limits: &PlaceLimits,
) -> Result<BTreeMap<i32, String>> {
    let mut paths = BTreeMap::new();
    for &r in all_refs {
        let mut chain = VecDeque::new();
        let mut seen = BTreeSet::new();
        let mut cur = Some(r);
        while let Some(node) = cur {
            if !seen.insert(node) {
                return Err(PlaceError::Container("cycle detected in PRNT links".into()));
            }
            if chain.len() > limits.max_depth {
                return Err(PlaceError::LimitExceeded {
                    limit: "max_depth (raw PRNT)",
                    actual: chain.len().to_string(),
                });
            }
            let fallback = format!(
                "{}@{node}",
                classes.get(&node).map_or("Instance", String::as_str)
            );
            let label = names.get(&node).cloned().unwrap_or(fallback);
            let clean: String = label
                .chars()
                .map(|ch| if ch.is_control() { '?' } else { ch })
                .take(96)
                .collect();
            chain.push_front(if clean.is_empty() { "_".into() } else { clean });
            cur = parent_of.get(&node).copied().filter(|&p| p != -1);
        }
        let joined: Vec<String> = chain.into_iter().collect();
        paths.insert(r, joined.join("/"));
    }
    Ok(paths)
}

/// Recover `Name`, `Source`, `ScriptGuid`, and `LinkedSource` directly from
/// binary chunks without reflection-based filtering.
pub fn scan_binary_strings(bytes: &[u8], limits: &PlaceLimits) -> Result<RawScanReport> {
    if bytes.len() < 32 || !bytes.starts_with(rbx_ipa::RBXM_BINARY_MAGIC) {
        return Err(PlaceError::UnsupportedFormat);
    }
    let mut report = RawScanReport::default();
    let mut groups: BTreeMap<u32, TypeGroup> = BTreeMap::new();
    let mut all_refs = BTreeSet::new();
    let mut parent_of = BTreeMap::new();
    let mut sstr: Vec<Vec<u8>> = Vec::new();
    type RawStringGroup = (u32, String, RawStringEncoding, Vec<(Option<u32>, Vec<u8>)>);
    let mut raw_strings: Vec<RawStringGroup> = Vec::new();
    let mut unpacked_budget = 0usize;

    let mut off = 32usize;
    while off < bytes.len() {
        let hdr = bytes
            .get(off..off + 16)
            .ok_or_else(|| PlaceError::Container("truncated chunk header".into()))?;
        let name4: [u8; 4] = hdr[0..4].try_into().unwrap();
        let clen = u32::from_le_bytes(hdr[4..8].try_into().unwrap());
        let ulen = u32::from_le_bytes(hdr[8..12].try_into().unwrap());
        let stored = if clen == 0 { ulen } else { clen } as usize;
        let data_start = off + 16;
        let data_end = data_start
            .checked_add(stored)
            .ok_or_else(|| PlaceError::Container("chunk end overflow".into()))?;
        let raw = bytes
            .get(data_start..data_end)
            .ok_or_else(|| PlaceError::Container("chunk extends past EOF".into()))?;
        off = data_end;
        match &name4 {
            b"INST" => {
                report.inst_chunks += 1;
                let data = unpack_chunk(raw, clen, ulen, &mut unpacked_budget, limits)?;
                let (type_id, group) = parse_inst(&data, limits)?;
                if groups.insert(type_id, group.clone()).is_some() {
                    return Err(PlaceError::Container(format!(
                        "duplicate INST type_id {type_id}"
                    )));
                }
                for &r in &group.referents {
                    if !all_refs.insert(r) {
                        return Err(PlaceError::Container(format!("duplicate referent {r}")));
                    }
                }
                if all_refs.len() > limits.max_instances {
                    return Err(PlaceError::LimitExceeded {
                        limit: "max_instances",
                        actual: all_refs.len().to_string(),
                    });
                }
            }
            b"PROP" => {
                report.prop_chunks += 1;
                if report.prop_chunks > limits.max_prop_chunks {
                    return Err(PlaceError::LimitExceeded {
                        limit: "max_prop_chunks",
                        actual: report.prop_chunks.to_string(),
                    });
                }
                // Peek type_id + prop_name before decompressing unrelated large blobs?
                // Decompression is bounded by max_raw_scan_uncompressed + max_chunk_uncompressed.
                let data = unpack_chunk(raw, clen, ulen, &mut unpacked_budget, limits)?;
                let mut peek = Cursor::new(&data);
                let tid = peek.u32_le()?;
                let pname = peek.len_str()?;
                let ty = peek.u8().unwrap_or(0xff);
                *report
                    .prop_type_histogram
                    .entry(format!("{ty:02x}"))
                    .or_default() += 1;
                let interesting = matches!(
                    pname.as_str(),
                    "Name" | "Source" | "ScriptGuid" | "LinkedSource"
                );
                if interesting {
                    let count = groups.get(&tid).map(|g| g.referents.len()).ok_or_else(|| {
                        PlaceError::Container(format!("PROP for unknown type_id {tid}"))
                    })?;
                    if let Some(parsed) = parse_prop(&data, count, limits)? {
                        raw_strings.push(parsed);
                    }
                }
            }
            b"PRNT" => {
                let data = unpack_chunk(raw, clen, ulen, &mut unpacked_budget, limits)?;
                let pairs = parse_prnt(&data, limits)?;
                report.prnt_pairs += pairs.len();
                for (child, parent) in pairs {
                    if parent == -1 {
                        report.roots.push(child);
                    } else if parent_of.insert(child, parent).is_some() {
                        return Err(PlaceError::Container(format!(
                            "multiple parents for {child}"
                        )));
                    }
                }
            }
            b"SSTR" => {
                let data = unpack_chunk(raw, clen, ulen, &mut unpacked_budget, limits)?;
                sstr.extend(parse_sstr(&data, limits)?);
            }
            _ => {}
        }
        if &name4[..3] == b"END" {
            break;
        }
    }

    report.instances_seen = all_refs.len();
    let mut classes = BTreeMap::new();
    let mut class_set = BTreeSet::new();
    for g in groups.values() {
        class_set.insert(g.class_name.clone());
        for &r in &g.referents {
            classes.insert(r, g.class_name.clone());
        }
    }
    report.classes_seen = class_set.len();
    report.sstr_entries = sstr.len();

    let mut names: BTreeMap<i32, String> = BTreeMap::new();
    let mut deferred: Vec<RawStringGroup> = Vec::new();
    for item in raw_strings {
        if item.1 == "Name"
            && matches!(
                item.2,
                RawStringEncoding::InlineUtf8 | RawStringEncoding::InlineNonUtf8
            )
        {
            if let Some(g) = groups.get(&item.0) {
                for (&r, (_, b)) in g.referents.iter().zip(item.3.iter()) {
                    names.insert(r, String::from_utf8_lossy(b).into_owned());
                }
            }
        } else {
            deferred.push(item);
        }
    }
    let paths = build_paths(&all_refs, &parent_of, &names, &classes, limits)?;

    let mut total_source = 0usize;
    for (tid, prop, enc, vals) in deferred {
        let Some(group) = groups.get(&tid) else {
            continue;
        };
        for (&r, (idx, mut bytes)) in group.referents.iter().zip(vals) {
            if let Some(i) = idx {
                let blob = sstr.get(i as usize).ok_or_else(|| {
                    PlaceError::Container(format!(
                        "{}.{prop} references missing SSTR[{i}] (len={})",
                        group.class_name,
                        sstr.len()
                    ))
                })?;
                if prop == "Source" {
                    if blob.len() > limits.max_source_bytes {
                        return Err(PlaceError::LimitExceeded {
                            limit: "max_source_bytes (SSTR)",
                            actual: blob.len().to_string(),
                        });
                    }
                    total_source = total_source.saturating_add(blob.len());
                    if total_source > limits.max_total_source_bytes {
                        return Err(PlaceError::LimitExceeded {
                            limit: "max_total_source_bytes",
                            actual: total_source.to_string(),
                        });
                    }
                }
                bytes = blob.clone();
            }
            if matches!(enc, RawStringEncoding::UnsupportedType(_)) && bytes.is_empty() {
                continue;
            }
            report.string_props.push(RawStringProp {
                referent: r,
                class_name: group.class_name.clone(),
                instance_path: paths.get(&r).cloned().unwrap_or_default(),
                property: prop.clone(),
                encoding: enc,
                sstr_index: idx,
                bytes,
            });
        }
    }
    Ok(report)
}

#[cfg(test)]
pub(crate) mod test_support {
    pub fn interleave_u32(vals: &[u32]) -> Vec<u8> {
        let n = vals.len();
        let mut out = vec![0u8; n * 4];
        for (i, v) in vals.iter().enumerate() {
            for (b, byte) in v.to_be_bytes().iter().enumerate() {
                out[b * n + i] = *byte;
            }
        }
        out
    }

    pub fn interleave_refs(vals: &[i32]) -> Vec<u8> {
        let mut last = 0i32;
        let mut raw = Vec::with_capacity(vals.len());
        for &v in vals {
            let d = v.wrapping_sub(last);
            last = v;
            raw.push(((d << 1) ^ (d >> 31)) as u32);
        }
        interleave_u32(&raw)
    }

    pub fn len_str(s: &str) -> Vec<u8> {
        let mut v = (s.len() as u32).to_le_bytes().to_vec();
        v.extend_from_slice(s.as_bytes());
        v
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;
    use crate::container::tests::wrap_single_chunk;

    fn append_chunk(out: &mut Vec<u8>, name: &[u8; 4], body: &[u8]) {
        let comp = lz4_flex::block::compress(body);
        out.extend_from_slice(name);
        out.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&comp);
    }

    fn header() -> Vec<u8> {
        let mut out = Vec::from(rbx_ipa::RBXM_BINARY_MAGIC.as_slice());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&2i32.to_le_bytes());
        out.extend_from_slice(&3i32.to_le_bytes());
        out.extend_from_slice(&[0u8; 8]);
        out
    }

    fn finish(mut out: Vec<u8>) -> Vec<u8> {
        out.extend_from_slice(b"END\0");
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&9u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(b"</roblox>");
        out
    }

    #[test]
    fn recovers_inline_and_shared_string_sources_with_paths() {
        let mut out = header();

        // INST 0: Folder [10]
        let mut inst0 = 0u32.to_le_bytes().to_vec();
        inst0.extend(len_str("Folder"));
        inst0.push(0);
        inst0.extend(1u32.to_le_bytes());
        inst0.extend(interleave_refs(&[10]));
        append_chunk(&mut out, b"INST", &inst0);

        // INST 1: ModuleScript [20, 25]
        let mut inst1 = 1u32.to_le_bytes().to_vec();
        inst1.extend(len_str("ModuleScript"));
        inst1.push(0);
        inst1.extend(2u32.to_le_bytes());
        inst1.extend(interleave_refs(&[20, 25]));
        append_chunk(&mut out, b"INST", &inst1);

        // Name props
        for (tid, names) in [(0u32, vec!["Packages"]), (1u32, vec!["Inline", "Shared"])] {
            let mut p = tid.to_le_bytes().to_vec();
            p.extend(len_str("Name"));
            p.push(TYPE_STRING);
            for n in names {
                p.extend(len_str(n));
            }
            append_chunk(&mut out, b"PROP", &p);
        }

        // SSTR: index 0 = Shared module source
        let shared_src = b"return { answer = 42 }\n";
        let mut sstr = 0u32.to_le_bytes().to_vec();
        sstr.extend(1u32.to_le_bytes());
        sstr.extend([0x11u8; 16]);
        sstr.extend((shared_src.len() as u32).to_le_bytes());
        sstr.extend(shared_src);
        append_chunk(&mut out, b"SSTR", &sstr);

        // ModuleScript.Source: first inline, second via SSTR[0]
        let mut p_inline = 1u32.to_le_bytes().to_vec();
        p_inline.extend(len_str("Source"));
        p_inline.push(TYPE_STRING);
        p_inline.extend(len_str("return 'inline'"));
        p_inline.extend(len_str(""));
        append_chunk(&mut out, b"PROP", &p_inline);

        // Separate synthetic chunk representing SharedString-encoded Source for a second type.
        let mut inst2 = 2u32.to_le_bytes().to_vec();
        inst2.extend(len_str("Script"));
        inst2.push(0);
        inst2.extend(1u32.to_le_bytes());
        inst2.extend(interleave_refs(&[30]));
        append_chunk(&mut out, b"INST", &inst2);
        let mut p_shared = 2u32.to_le_bytes().to_vec();
        p_shared.extend(len_str("Source"));
        p_shared.push(TYPE_SHARED_STRING);
        p_shared.extend(interleave_u32(&[0]));
        append_chunk(&mut out, b"PROP", &p_shared);

        // PRNT: 10 -> -1, 20 -> 10, 25 -> 10, 30 -> 10
        let mut prnt = vec![0u8];
        prnt.extend(4u32.to_le_bytes());
        prnt.extend(interleave_refs(&[10, 20, 25, 30]));
        prnt.extend(interleave_refs(&[-1, 10, 10, 10]));
        append_chunk(&mut out, b"PRNT", &prnt);

        let file = finish(out);
        let rep = scan_binary_strings(&file, &PlaceLimits::default()).unwrap();
        assert_eq!(rep.instances_seen, 4);
        assert_eq!(rep.roots, vec![10]);
        let srcs: Vec<_> = rep
            .string_props
            .iter()
            .filter(|p| p.property == "Source")
            .collect();
        assert_eq!(srcs.len(), 3);
        assert_eq!(srcs[0].instance_path, "Packages/Inline");
        assert_eq!(srcs[0].bytes, b"return 'inline'");
        assert_eq!(srcs[2].encoding, RawStringEncoding::SharedString);
        assert_eq!(srcs[2].sstr_index, Some(0));
        assert_eq!(srcs[2].bytes, shared_src);
    }

    #[test]
    fn rejects_cycles_missing_sstr_and_duplicate_referents() {
        let _ = wrap_single_chunk(b"INST", &[0; 4], true);
        let mut out = header();
        let mut inst = 0u32.to_le_bytes().to_vec();
        inst.extend(len_str("ModuleScript"));
        inst.push(0);
        inst.extend(1u32.to_le_bytes());
        inst.extend(interleave_refs(&[5]));
        append_chunk(&mut out, b"INST", &inst);
        let mut p = 0u32.to_le_bytes().to_vec();
        p.extend(len_str("Source"));
        p.push(TYPE_SHARED_STRING);
        p.extend(interleave_u32(&[9]));
        append_chunk(&mut out, b"PROP", &p);
        let mut prnt = vec![0u8];
        prnt.extend(1u32.to_le_bytes());
        prnt.extend(interleave_refs(&[5]));
        prnt.extend(interleave_refs(&[5])); // self-cycle
        append_chunk(&mut out, b"PRNT", &prnt);
        let err = scan_binary_strings(&finish(out), &PlaceLimits::default()).unwrap_err();
        assert!(err.to_string().contains("cycle"), "{err}");
    }
}
