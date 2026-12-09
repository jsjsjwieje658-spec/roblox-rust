//! Script inventory, encoding classification, and Luau execution policy.
//!
//! Policy note: Roblox's precompiled Luau bytecode is version-coupled and is not
//! treated as universally portable source. Plain UTF-8 Luau can be compiled by
//! the embedded open-source Luau compiler; bytecode-like payloads are surfaced
//! explicitly so hosts can reject, compile-probe, or accept them deliberately.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::raw_prop::{RawScanReport, RawStringEncoding};
use crate::{PlaceError, PlaceLimits, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptClass {
    Script,
    LocalScript,
    ModuleScript,
    Other,
}

impl ScriptClass {
    pub fn from_class(name: &str) -> Self {
        match name {
            "Script" => Self::Script,
            "LocalScript" => Self::LocalScript,
            "ModuleScript" => Self::ModuleScript,
            _ => Self::Other,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptPayloadKind {
    Empty,
    PlainLuau,
    /// First byte matches Luau bytecode version range (1..=6) and payload is not valid UTF-8 text.
    LuauBytecodeLike,
    NonUtf8Text,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BytecodePolicy {
    /// Default for a new engine: only accept plain UTF-8 Luau source for execution.
    #[default]
    RejectExecution,
    /// Allow compile-probing / metadata inspection, never automatic execution.
    InspectOnly,
    /// Explicit opt-in for controlled fixtures whose bytecode version matches the VM.
    AllowMatchedVm,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptSummary {
    pub referent: Option<i32>,
    pub class_name: String,
    pub path: String,
    pub encoding: String,
    pub kind: ScriptPayloadKind,
    pub bytes: usize,
    pub blake3: String,
    pub executable_under_policy: bool,
}

#[derive(Debug, Clone)]
pub struct ScriptUnit {
    pub summary: ScriptSummary,
    pub bytes: Vec<u8>,
}

impl ScriptUnit {
    pub fn source_text(&self) -> Option<&str> {
        (self.summary.kind == ScriptPayloadKind::PlainLuau)
            .then(|| std::str::from_utf8(&self.bytes).ok())
            .flatten()
    }

    pub fn summary(&self) -> &ScriptSummary {
        &self.summary
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptInventory {
    /// Total `Script` + `LocalScript` + `ModuleScript` instances in the container.
    pub total_scripts: usize,
    /// How many of those actually carry a `Source` property payload (even if empty).
    pub with_source_property: usize,
    /// Script instances in stripped packages without any `Source` property.
    pub without_source_property: usize,
    pub non_empty_scripts: usize,
    pub total_bytes: u64,
    pub by_class: BTreeMap<String, usize>,
    pub by_kind: BTreeMap<String, usize>,
    pub recovered_via_sstr: usize,
    pub summaries: Vec<ScriptSummary>,
}

pub fn classify_script_bytes(bytes: &[u8]) -> ScriptPayloadKind {
    if bytes.is_empty() {
        return ScriptPayloadKind::Empty;
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => {
            // Valid UTF-8 starting with 0x01..0x06 control byte is not normal Luau source,
            // but valid UTF-8 without NULs should still be treated as text if printable.
            if text.chars().any(|c| c == '\0') {
                let first = bytes[0];
                if (1..=6).contains(&first) {
                    ScriptPayloadKind::LuauBytecodeLike
                } else {
                    ScriptPayloadKind::NonUtf8Text
                }
            } else {
                ScriptPayloadKind::PlainLuau
            }
        }
        Err(_) => {
            if (1..=6).contains(&bytes[0]) {
                ScriptPayloadKind::LuauBytecodeLike
            } else {
                ScriptPayloadKind::NonUtf8Text
            }
        }
    }
}

fn kind_name(k: ScriptPayloadKind) -> &'static str {
    match k {
        ScriptPayloadKind::Empty => "empty",
        ScriptPayloadKind::PlainLuau => "plain_luau",
        ScriptPayloadKind::LuauBytecodeLike => "luau_bytecode_like",
        ScriptPayloadKind::NonUtf8Text => "non_utf8_text",
    }
}

fn executable(
    kind: ScriptPayloadKind,
    encoding: &RawStringEncoding,
    policy: BytecodePolicy,
) -> bool {
    match kind {
        ScriptPayloadKind::Empty | ScriptPayloadKind::PlainLuau => {
            // SharedString may also carry non-script data; plain UTF-8 is compilable either way.
            !matches!(encoding, RawStringEncoding::UnsupportedType(_))
        }
        ScriptPayloadKind::LuauBytecodeLike | ScriptPayloadKind::NonUtf8Text => {
            matches!(policy, BytecodePolicy::AllowMatchedVm)
                && kind == ScriptPayloadKind::LuauBytecodeLike
        }
    }
}

pub fn make_script_unit(
    referent: Option<i32>,
    class_name: &str,
    path: &str,
    encoding_label: &str,
    bytes: Vec<u8>,
    policy: BytecodePolicy,
    limits: &PlaceLimits,
) -> Result<ScriptUnit> {
    if bytes.len() > limits.max_source_bytes {
        return Err(PlaceError::LimitExceeded {
            limit: "max_source_bytes",
            actual: bytes.len().to_string(),
        });
    }
    let kind = classify_script_bytes(&bytes);
    let enc = match encoding_label {
        "shared_string" => RawStringEncoding::SharedString,
        "inline_non_utf8" => RawStringEncoding::InlineNonUtf8,
        _ => RawStringEncoding::InlineUtf8,
    };
    let ok_exec = executable(kind, &enc, policy);
    let hash = blake3::hash(&bytes).to_hex().to_string();
    Ok(ScriptUnit {
        summary: ScriptSummary {
            referent,
            class_name: class_name.to_owned(),
            path: path.to_owned(),
            encoding: encoding_label.to_owned(),
            kind,
            bytes: bytes.len(),
            blake3: hash,
            executable_under_policy: ok_exec,
        },
        bytes,
    })
}

pub fn scripts_from_raw_scan(
    scan: &RawScanReport,
    policy: BytecodePolicy,
    limits: &PlaceLimits,
) -> Result<(ScriptInventory, Vec<ScriptUnit>)> {
    let mut inv = ScriptInventory::default();
    // Count all script-class instances from raw INST groups, not only PROP entries.
    let mut class_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut seen_refs = std::collections::BTreeSet::new();
    for p in &scan.string_props {
        if p.property == "Name"
            && seen_refs.insert(p.referent)
            && ScriptClass::from_class(&p.class_name) != ScriptClass::Other
        {
            *class_counts.entry(p.class_name.clone()).or_default() += 1;
        }
    }
    for (cls, n) in class_counts {
        inv.total_scripts += n;
        *inv.by_class.entry(cls).or_default() += n;
    }
    let mut units = Vec::new();
    let mut total = 0u64;
    for p in &scan.string_props {
        if p.property != "Source" {
            continue;
        }
        let class = ScriptClass::from_class(&p.class_name);
        if class == ScriptClass::Other {
            continue;
        }
        let enc_label = match p.encoding {
            RawStringEncoding::SharedString => {
                inv.recovered_via_sstr += 1;
                "shared_string"
            }
            RawStringEncoding::InlineNonUtf8 => "inline_non_utf8",
            RawStringEncoding::InlineUtf8 => "inline",
            RawStringEncoding::UnsupportedType(t) => {
                inv.with_source_property += 1;
                *inv.by_kind
                    .entry(format!("unsupported_0x{t:02x}"))
                    .or_default() += 1;
                // Surface as a diagnostic summary entry with zero bytes.
                inv.summaries.push(ScriptSummary {
                    referent: Some(p.referent),
                    class_name: p.class_name.clone(),
                    path: p.instance_path.clone(),
                    encoding: format!("unsupported_0x{t:02x}"),
                    kind: ScriptPayloadKind::NonUtf8Text,
                    bytes: 0,
                    blake3: blake3::hash(&[]).to_hex().to_string(),
                    executable_under_policy: false,
                });
                continue;
            }
        };
        inv.with_source_property += 1;
        let unit = make_script_unit(
            Some(p.referent),
            &p.class_name,
            &p.instance_path,
            enc_label,
            p.bytes.clone(),
            policy,
            limits,
        )?;
        total = total.saturating_add(unit.bytes.len() as u64);
        if total > limits.max_total_source_bytes as u64 {
            return Err(PlaceError::LimitExceeded {
                limit: "max_total_source_bytes",
                actual: total.to_string(),
            });
        }
        if !unit.bytes.is_empty() {
            inv.non_empty_scripts += 1;
        }
        inv.total_bytes = total;
        // Ensure script instances found only in INST (no Name/Source PROP) are not undercounted.
        if inv.by_class.get(&p.class_name).copied().unwrap_or(0) == 0 {
            inv.total_scripts += 1;
            *inv.by_class.entry(p.class_name.clone()).or_default() += 1;
        }
        *inv.by_kind
            .entry(kind_name(unit.summary.kind).to_owned())
            .or_default() += 1;
        inv.summaries.push(unit.summary.clone());
        units.push(unit);
    }
    inv.without_source_property = inv.total_scripts.saturating_sub(inv.with_source_property);
    if inv.without_source_property > 0 {
        *inv.by_kind.entry("no_source_property".into()).or_default() += inv.without_source_property;
    }
    inv.summaries.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then_with(|| a.referent.cmp(&b.referent))
    });
    Ok((inv, units))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_text_bytecode_and_empty() {
        assert_eq!(classify_script_bytes(b""), ScriptPayloadKind::Empty);
        assert_eq!(
            classify_script_bytes(b"local x: number = 1\nreturn x"),
            ScriptPayloadKind::PlainLuau
        );
        assert_eq!(
            classify_script_bytes(b"\x04\x81\xff\x00"),
            ScriptPayloadKind::LuauBytecodeLike
        );
        assert_eq!(
            classify_script_bytes(b"\xff\xfe\x00"),
            ScriptPayloadKind::NonUtf8Text
        );
        assert_eq!(
            classify_script_bytes("print('xin chào')".as_bytes()),
            ScriptPayloadKind::PlainLuau
        );
    }

    #[test]
    fn bytecode_rejected_by_default_policy() {
        let lim = PlaceLimits::default();
        let u = make_script_unit(
            Some(1),
            "ModuleScript",
            "ReplicatedStorage/Boot",
            "shared_string",
            b"\x06\xff\x00".to_vec(),
            BytecodePolicy::default(),
            &lim,
        )
        .unwrap();
        assert!(!u.summary.executable_under_policy);
        assert!(u.source_text().is_none());
    }
}
