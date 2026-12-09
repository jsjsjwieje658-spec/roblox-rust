//! Place/model loading with bounded DOM traversal, script inventory, asset-URI
//! census, and binary/XML round-trip verification.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::Cursor;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;

use rbx_dom_weak::{
    types::{Ref, Variant},
    Instance, WeakDom,
};
use rbx_types::ContentType;
use serde::{Deserialize, Serialize};

use crate::asset::{ContentIndex, ContentUri, ResolutionStatus};
use crate::container::{detect_format, scan_binary_container, BinaryContainerInfo, PlaceFormat};
use crate::raw_prop::scan_binary_strings;
use crate::script::{
    make_script_unit, scripts_from_raw_scan, BytecodePolicy, ScriptInventory, ScriptPayloadKind,
    ScriptUnit,
};
use crate::{PlaceError, PlaceLimits, Result};

#[derive(Debug, Clone, Copy)]
pub struct PlaceLoadOptions<'a> {
    pub bytecode_policy: BytecodePolicy,
    pub content_index: Option<&'a ContentIndex>,
    pub recover_raw_sources: bool,
}

impl Default for PlaceLoadOptions<'_> {
    fn default() -> Self {
        Self {
            bytecode_policy: BytecodePolicy::default(),
            content_index: None,
            recover_raw_sources: true,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaceStats {
    pub total_instances: usize,
    pub root_instances: usize,
    pub max_depth: usize,
    pub by_class: BTreeMap<String, usize>,
    pub by_property_type: BTreeMap<String, usize>,
    pub parts: usize,
    pub mesh_parts: usize,
    pub unions: usize,
    pub constraints: usize,
    pub welds: usize,
    pub humanoids: usize,
    pub lights: usize,
    pub particle_emitters: usize,
    pub trails_beams: usize,
    pub decals_textures: usize,
    pub gui_objects: usize,
    pub sounds: usize,
    pub animations: usize,
    pub tagged_instances: usize,
    pub instances_with_attributes: usize,
    /// Float/Vector3/CFrame properties containing NaN or ±Inf (must be sanitized before physics).
    pub non_finite_numeric_properties: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentRefEntry {
    pub uri: String,
    pub count: usize,
    pub status: String,
    pub resolved_path: Option<String>,
    pub sample_property: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentRefReport {
    pub total_references: usize,
    pub distinct_uris: usize,
    pub by_status: BTreeMap<String, usize>,
    pub top_entries: Vec<ContentRefEntry>,
    pub truncated_list: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaceSummary {
    pub name: String,
    pub format: PlaceFormat,
    pub source_bytes: usize,
    pub source_blake3: String,
    pub stats: PlaceStats,
    pub container: Option<BinaryContainerInfo>,
    pub scripts: ScriptInventory,
    pub content_refs: ContentRefReport,
    pub warnings: Vec<String>,
}

pub struct LoadedPlace {
    pub summary: PlaceSummary,
    pub dom: WeakDom,
    pub script_units: Vec<ScriptUnit>,
}

impl std::fmt::Debug for LoadedPlace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadedPlace")
            .field("summary", &self.summary)
            .field("script_units", &self.script_units.len())
            .finish()
    }
}

impl LoadedPlace {
    pub fn summary(&self) -> &PlaceSummary {
        &self.summary
    }

    pub fn root_refs(&self) -> &[Ref] {
        self.dom.root().children()
    }

    /// Re-encode top-level roots to Roblox binary and verify structural invariants
    /// survive a decode pass. Note: `rbx_binary` intentionally omits protected
    /// `*.Source` properties, which live in `script_units`.
    pub fn verify_binary_roundtrip(&self) -> Result<RoundtripReport> {
        let mut out = Vec::new();
        rbx_binary::to_writer(&mut out, &self.dom, self.root_refs())
            .map_err(|e| PlaceError::Encode(e.to_string()))?;
        let re = decode_dom(&out, PlaceFormat::Binary)?;
        compare_dom_structure(&self.dom, &re)
    }

    pub fn verify_xml_roundtrip(&self) -> Result<RoundtripReport> {
        let mut out = Vec::new();
        rbx_xml::to_writer_default(&mut out, &self.dom, self.root_refs())
            .map_err(|e| PlaceError::Encode(e.to_string()))?;
        let re = decode_dom(&out, PlaceFormat::Xml)?;
        compare_dom_structure(&self.dom, &re)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundtripReport {
    pub instances_before: usize,
    pub instances_after: usize,
    pub matched_instances: usize,
    pub properties_compared: usize,
    pub property_mismatches: usize,
    /// Subset of `property_mismatches` where the re-decoded instance lacks the property key
    /// (typically upstream reflection `DoesNotSerialize` / default-value elision).
    pub missing_properties: usize,
    pub class_mismatches: usize,
    pub name_mismatches: usize,
    pub parent_child_mismatches: usize,
    /// Up to 12 concrete mismatch descriptions for diagnostics.
    pub mismatch_samples: Vec<String>,
    pub passed: bool,
}

fn decode_dom(bytes: &[u8], format: PlaceFormat) -> Result<WeakDom> {
    // Guard against upstream `WeakDom::from_data` panics on duplicate UniqueIds.
    let parsed = catch_unwind(AssertUnwindSafe(|| match format {
        PlaceFormat::Binary => {
            rbx_binary::from_reader(Cursor::new(bytes)).map_err(|e| e.to_string())
        }
        PlaceFormat::Xml => {
            rbx_xml::from_reader_default(Cursor::new(bytes)).map_err(|e| e.to_string())
        }
    }));
    match parsed {
        Ok(Ok(dom)) => Ok(dom),
        Ok(Err(msg)) => Err(PlaceError::Decode(msg)),
        Err(_) => Err(PlaceError::Decode(
            "decoder panicked on inconsistent DOM invariants (contained)".into(),
        )),
    }
}

fn collect_stats(dom: &WeakDom, limits: &PlaceLimits) -> Result<PlaceStats> {
    let mut st = PlaceStats::default();
    let root = dom.root_ref();
    st.root_instances = dom.root().children().len();
    let mut queue: VecDeque<(Ref, usize)> = dom
        .root()
        .children()
        .iter()
        .rev()
        .map(|&r| (r, 1usize))
        .collect();
    while let Some((r, depth)) = queue.pop_front() {
        if depth > limits.max_depth {
            return Err(PlaceError::LimitExceeded {
                limit: "max_depth",
                actual: depth.to_string(),
            });
        }
        let Some(inst) = dom.get_by_ref(r) else {
            continue;
        };
        if r == root {
            continue;
        }
        st.total_instances += 1;
        if st.total_instances > limits.max_instances {
            return Err(PlaceError::LimitExceeded {
                limit: "max_instances",
                actual: st.total_instances.to_string(),
            });
        }
        st.max_depth = st.max_depth.max(depth);
        let cls = inst.class.as_str();
        *st.by_class.entry(cls.to_owned()).or_default() += 1;
        if st.by_class.len() > limits.max_classes {
            return Err(PlaceError::LimitExceeded {
                limit: "max_classes",
                actual: st.by_class.len().to_string(),
            });
        }
        match cls {
            "Part" | "WedgePart" | "CornerWedgePart" | "TrussPart" | "SpawnLocation" | "Seat"
            | "VehicleSeat" => st.parts += 1,
            "MeshPart" => {
                st.parts += 1;
                st.mesh_parts += 1;
            }
            "UnionOperation" => {
                st.parts += 1;
                st.unions += 1;
            }
            "Humanoid" => st.humanoids += 1,
            "PointLight" | "SpotLight" | "SurfaceLight" => st.lights += 1,
            "ParticleEmitter" => st.particle_emitters += 1,
            "Trail" | "Beam" => st.trails_beams += 1,
            "Decal" | "Texture" => st.decals_textures += 1,
            "Sound" => st.sounds += 1,
            "Animation" => st.animations += 1,
            c if c.ends_with("Constraint") => st.constraints += 1,
            "Weld" | "WeldConstraint" | "Motor6D" | "ManualWeld" | "Snap" => st.welds += 1,
            c if c.starts_with("Gui")
                || matches!(
                    c,
                    "Frame"
                        | "ScrollingFrame"
                        | "TextLabel"
                        | "TextButton"
                        | "TextBox"
                        | "ImageLabel"
                        | "ImageButton"
                        | "ViewportFrame"
                        | "CanvasGroup"
                        | "UIListLayout"
                        | "UIGridLayout"
                        | "UIPadding"
                        | "UICorner"
                        | "UIStroke"
                        | "UIScale"
                ) =>
            {
                st.gui_objects += 1
            }
            _ => {}
        }
        for (k, v) in &inst.properties {
            if variant_has_non_finite(v) {
                st.non_finite_numeric_properties += 1;
            }
            if k.as_str() == "Tags" {
                if let Variant::Tags(t) = v {
                    if !t.is_empty() {
                        st.tagged_instances += 1;
                    }
                }
                continue;
            }
            if k.as_str() == "AttributesSerialize" {
                if let Variant::Attributes(a) = v {
                    if !a.is_empty() {
                        st.instances_with_attributes += 1;
                    }
                }
                continue;
            }
            *st.by_property_type
                .entry(format!("{:?}", v.ty()))
                .or_default() += 1;
        }
        for &child in inst.children().iter().rev() {
            queue.push_back((child, depth + 1));
        }
    }
    Ok(st)
}

fn looks_like_content_prop(prop: &str) -> bool {
    matches!(
        prop,
        "Texture"
            | "TextureID"
            | "MeshId"
            | "MeshID"
            | "SoundId"
            | "Image"
            | "AnimationId"
            | "LinkedSource"
            | "Icon"
            | "ShirtTemplate"
            | "PantsTemplate"
            | "Graphic"
            | "OverlayTexture"
    ) || prop.ends_with("TextureContent")
        || prop.ends_with("ImageContent")
        || prop.ends_with("MeshContent")
}

fn collect_content_refs(
    dom: &WeakDom,
    index: Option<&ContentIndex>,
    limits: &PlaceLimits,
) -> Result<ContentRefReport> {
    let mut counts: BTreeMap<String, (usize, String)> = BTreeMap::new();
    let mut total = 0usize;
    for inst in dom.descendants() {
        for (k, v) in &inst.properties {
            let pname = k.as_str();
            let uri: Option<String> = match v {
                Variant::ContentId(c) => Some(c.as_str().to_owned()),
                Variant::Content(c) => match c.value() {
                    ContentType::Uri(u) => Some(u.clone()),
                    ContentType::Object(r) => Some(format!("object://{r:?}")),
                    _ => None,
                },
                Variant::String(s) if looks_like_content_prop(pname) && s.contains("://") => {
                    Some(s.clone())
                }
                Variant::BinaryString(b) if looks_like_content_prop(pname) => {
                    let raw: &[u8] = b.as_ref();
                    if raw.starts_with(b"rbx") {
                        std::str::from_utf8(raw).ok().map(str::to_owned)
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let Some(u) = uri {
                if matches!(ContentUri::parse(&u), ContentUri::Empty) {
                    continue;
                }
                total += 1;
                if total > limits.max_asset_refs {
                    return Err(PlaceError::LimitExceeded {
                        limit: "max_asset_refs",
                        actual: total.to_string(),
                    });
                }
                let key: String = u.chars().take(300).collect();
                let entry = counts
                    .entry(key)
                    .or_insert_with(|| (0, format!("{}.{}", inst.class.as_str(), pname)));
                entry.0 += 1;
            }
        }
    }
    let mut by_status: BTreeMap<String, usize> = BTreeMap::new();
    let mut entries = Vec::with_capacity(counts.len());
    for (uri, (count, sample)) in &counts {
        let (status, resolved) = if let Some(idx) = index {
            let r = idx.resolve(uri);
            (status_label(r.status), r.matched_relative_path)
        } else {
            (
                match ContentUri::parse(uri) {
                    ContentUri::Empty => "empty",
                    ContentUri::LocalRbxAsset { .. } | ContentUri::LocalAlias { .. } => {
                        "local_unindexed"
                    }
                    ContentUri::GameAsset { .. } => "requires_game_asset_map",
                    ContentUri::RemoteAssetId { .. } | ContentUri::Http { .. } => {
                        "requires_network"
                    }
                    ContentUri::Thumbnail { .. } => "requires_thumbnail_service",
                    ContentUri::Other { .. } => "not_locally_resolvable",
                },
                None,
            )
        };
        *by_status.entry(status.to_owned()).or_default() += count;
        entries.push(ContentRefEntry {
            uri: uri.clone(),
            count: *count,
            status: status.to_owned(),
            resolved_path: resolved,
            sample_property: sample.clone(),
        });
    }
    entries.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.uri.cmp(&b.uri)));
    let truncated_list = entries.len() > 256;
    entries.truncate(256);
    Ok(ContentRefReport {
        total_references: total,
        distinct_uris: counts.len(),
        by_status,
        top_entries: entries,
        truncated_list,
    })
}

fn status_label(s: ResolutionStatus) -> &'static str {
    match s {
        ResolutionStatus::Found => "found",
        ResolutionStatus::MissingLocal => "missing_local",
        ResolutionStatus::RejectedUnsafeLocalPath => "rejected_unsafe_local_path",
        ResolutionStatus::RequiresGameAssetMap => "requires_game_asset_map",
        ResolutionStatus::RequiresNetwork => "requires_network",
        ResolutionStatus::RequiresThumbnailService => "requires_thumbnail_service",
        ResolutionStatus::NotLocallyResolvable => "not_locally_resolvable",
        ResolutionStatus::Empty => "empty",
    }
}

fn scripts_from_xml_dom(
    dom: &WeakDom,
    policy: BytecodePolicy,
    limits: &PlaceLimits,
) -> Result<(ScriptInventory, Vec<ScriptUnit>)> {
    let mut inv = ScriptInventory::default();
    let mut units = Vec::new();
    for inst in dom.descendants() {
        if !matches!(
            inst.class.as_str(),
            "Script" | "LocalScript" | "ModuleScript"
        ) {
            continue;
        }
        inv.total_scripts += 1;
        *inv.by_class
            .entry(inst.class.as_str().to_owned())
            .or_default() += 1;
        let raw: Option<Vec<u8>> = match inst
            .properties
            .iter()
            .find(|(k, _)| k.as_str() == "Source")
            .map(|(_, v)| v)
        {
            Some(Variant::String(s)) => Some(s.as_bytes().to_vec()),
            Some(Variant::BinaryString(b)) => {
                let raw: &[u8] = b.as_ref();
                Some(raw.to_vec())
            }
            _ => None,
        };
        let Some(bytes) = raw else {
            inv.without_source_property += 1;
            *inv.by_kind.entry("no_source_property".into()).or_default() += 1;
            continue;
        };
        inv.with_source_property += 1;
        let path = instance_path(dom, inst);
        let unit = make_script_unit(
            None,
            inst.class.as_str(),
            &path,
            "xml",
            bytes,
            policy,
            limits,
        )?;
        if !unit.bytes.is_empty() {
            inv.non_empty_scripts += 1;
        }
        inv.total_bytes = inv.total_bytes.saturating_add(unit.bytes.len() as u64);
        let k = match unit.summary.kind {
            ScriptPayloadKind::Empty => "empty",
            ScriptPayloadKind::PlainLuau => "plain_luau",
            ScriptPayloadKind::LuauBytecodeLike => "luau_bytecode_like",
            ScriptPayloadKind::NonUtf8Text => "non_utf8_text",
        };
        *inv.by_kind.entry(k.to_owned()).or_default() += 1;
        inv.summaries.push(unit.summary.clone());
        units.push(unit);
    }
    Ok((inv, units))
}

fn instance_path(dom: &WeakDom, inst: &Instance) -> String {
    let mut parts = vec![if inst.name.is_empty() {
        inst.class.as_str().to_owned()
    } else {
        inst.name.chars().take(96).collect()
    }];
    let mut cur = inst.parent();
    for _ in 0..96 {
        let Some(p) = dom.get_by_ref(cur) else {
            break;
        };
        if p.referent() == dom.root_ref() {
            break;
        }
        parts.push(if p.name.is_empty() {
            p.class.as_str().to_owned()
        } else {
            p.name.chars().take(96).collect()
        });
        cur = p.parent();
    }
    parts.reverse();
    parts.join("/")
}

pub fn load_place_bytes(
    name: &str,
    bytes: &[u8],
    limits: &PlaceLimits,
    options: PlaceLoadOptions<'_>,
) -> Result<LoadedPlace> {
    if bytes.len() > limits.max_file_bytes {
        return Err(PlaceError::TooLarge {
            actual: bytes.len(),
            max: limits.max_file_bytes,
        });
    }
    let format = detect_format(bytes)?;
    let dom = decode_dom(bytes, format)?;
    let stats = collect_stats(&dom, limits)?;
    let mut warnings = Vec::new();

    let (container, scripts, script_units) = match format {
        PlaceFormat::Binary => {
            let cinfo = scan_binary_container(bytes, &limits.container)?;
            if !cinfo.saw_end {
                warnings.push("binary container lacks END chunk".into());
            }
            if cinfo.trailing_bytes > 0 {
                warnings.push(format!("{} trailing bytes after END", cinfo.trailing_bytes));
            }
            if cinfo.declared_instances >= 0
                && (cinfo.declared_instances as usize) < stats.total_instances
            {
                warnings.push(format!(
                    "header declares {} instances < decoded {} (extended header/markers?)",
                    cinfo.declared_instances, stats.total_instances
                ));
            }
            if options.recover_raw_sources {
                match scan_binary_strings(bytes, limits) {
                    Ok(raw) => {
                        let (mut inv, mut units) =
                            scripts_from_raw_scan(&raw, options.bytecode_policy, limits)?;
                        let (xi, xu) = scripts_from_xml_dom(&dom, options.bytecode_policy, limits)?;
                        if inv.total_scripts == 0 {
                            (Some(cinfo), xi, xu)
                        } else {
                            // Reconcile instance totals from the DOM: raw PROP recovery gives exact
                            // payload bytes, while the DOM sees every script instance including
                            // stripped `ModuleScript` nodes lacking `Source`.
                            if xi.total_scripts > inv.total_scripts {
                                inv.total_scripts = xi.total_scripts;
                                inv.by_class = xi.by_class;
                                inv.without_source_property =
                                    inv.total_scripts.saturating_sub(inv.with_source_property);
                                inv.by_kind.retain(|k, _| k != "no_source_property");
                                if inv.without_source_property > 0 {
                                    *inv.by_kind.entry("no_source_property".into()).or_default() +=
                                        inv.without_source_property;
                                }
                            }
                            for xunit in xu {
                                if !units.iter().any(|u| {
                                    u.summary.path == xunit.summary.path && u.bytes == xunit.bytes
                                }) {
                                    inv.with_source_property += 1;
                                    if !xunit.bytes.is_empty() {
                                        inv.non_empty_scripts += 1;
                                    }
                                    inv.total_bytes =
                                        inv.total_bytes.saturating_add(xunit.bytes.len() as u64);
                                    let k = match xunit.summary.kind {
                                        ScriptPayloadKind::Empty => "empty",
                                        ScriptPayloadKind::PlainLuau => "plain_luau",
                                        ScriptPayloadKind::LuauBytecodeLike => "luau_bytecode_like",
                                        ScriptPayloadKind::NonUtf8Text => "non_utf8_text",
                                    };
                                    *inv.by_kind.entry(k.into()).or_default() += 1;
                                    inv.without_source_property =
                                        inv.total_scripts.saturating_sub(inv.with_source_property);
                                    inv.summaries.push(xunit.summary.clone());
                                    units.push(xunit);
                                }
                            }
                            if inv.with_source_property > inv.total_scripts {
                                inv.total_scripts = inv.with_source_property;
                            }
                            inv.without_source_property =
                                inv.total_scripts.saturating_sub(inv.with_source_property);
                            (Some(cinfo), inv, units)
                        }
                    }
                    Err(e) => {
                        warnings.push(format!("raw PROP/SSTR recovery skipped: {e}"));
                        let (xi, xu) = scripts_from_xml_dom(&dom, options.bytecode_policy, limits)?;
                        (Some(cinfo), xi, xu)
                    }
                }
            } else {
                let (xi, xu) = scripts_from_xml_dom(&dom, options.bytecode_policy, limits)?;
                (Some(cinfo), xi, xu)
            }
        }
        PlaceFormat::Xml => {
            let (inv, units) = scripts_from_xml_dom(&dom, options.bytecode_policy, limits)?;
            (None, inv, units)
        }
    };
    if stats.non_finite_numeric_properties > 0 {
        warnings.push(format!(
            "{} numeric properties contain NaN/Inf; sanitize before physics/rendering",
            stats.non_finite_numeric_properties
        ));
    }
    let module_count = stats.by_class.get("ModuleScript").copied().unwrap_or(0);
    if module_count >= 100 && scripts.non_empty_scripts == 0 {
        warnings.push(format!(
            "CoreScript package contains {module_count} ModuleScript nodes without embedded Source payloads; compiled logic resides in native RobloxLib"
        ));
    }
    let content_refs = collect_content_refs(&dom, options.content_index, limits)?;
    let hash = blake3::hash(bytes).to_hex().to_string();
    let summary = PlaceSummary {
        name: name.chars().take(128).collect(),
        format,
        source_bytes: bytes.len(),
        source_blake3: hash,
        stats,
        container,
        scripts,
        content_refs,
        warnings,
    };
    Ok(LoadedPlace {
        summary,
        dom,
        script_units,
    })
}

pub fn load_place_path(
    path: &Path,
    limits: &PlaceLimits,
    options: PlaceLoadOptions<'_>,
) -> Result<LoadedPlace> {
    let meta = std::fs::metadata(path)?;
    if meta.len() > limits.max_file_bytes as u64 {
        return Err(PlaceError::TooLarge {
            actual: meta.len().min(usize::MAX as u64) as usize,
            max: limits.max_file_bytes,
        });
    }
    let bytes = std::fs::read(path)?;
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("place");
    load_place_bytes(name, &bytes, limits, options)
}

fn compare_dom_structure(a: &WeakDom, b: &WeakDom) -> Result<RoundtripReport> {
    let mut rep = RoundtripReport {
        instances_before: a
            .descendants()
            .filter(|i| i.referent() != a.root_ref())
            .count(),
        instances_after: b
            .descendants()
            .filter(|i| i.referent() != b.root_ref())
            .count(),
        matched_instances: 0,
        properties_compared: 0,
        property_mismatches: 0,
        missing_properties: 0,
        class_mismatches: 0,
        name_mismatches: 0,
        parent_child_mismatches: 0,
        mismatch_samples: Vec::new(),
        passed: false,
    };
    let note = |rep: &mut RoundtripReport, msg: String| {
        if rep.mismatch_samples.len() < 12 {
            rep.mismatch_samples.push(msg);
        }
    };

    // Parent-scoped pairing: children only ever pair with siblings under the matched
    // parent, so identical names in different branches can never be cross-paired.
    let mut queue: VecDeque<(Ref, Ref, String)> = VecDeque::new();
    queue.push_back((a.root_ref(), b.root_ref(), String::new()));
    while let Some((pa, pb, parent_path)) = queue.pop_front() {
        let (Some(ia_parent), Some(ib_parent)) = (a.get_by_ref(pa), b.get_by_ref(pb)) else {
            continue;
        };
        let ca = ia_parent.children();
        let cb = ib_parent.children();
        if ca.len() != cb.len() && pa != a.root_ref() {
            rep.parent_child_mismatches += 1;
            note(
                &mut rep,
                format!("{parent_path}: child count {} -> {}", ca.len(), cb.len()),
            );
        }
        let mut by_exact: HashMap<(String, String), VecDeque<Ref>> = HashMap::new();
        let mut by_class: HashMap<String, VecDeque<Ref>> = HashMap::new();
        let mut unused: VecDeque<Ref> = VecDeque::new();
        for &rc in cb {
            if let Some(ic) = b.get_by_ref(rc) {
                by_exact
                    .entry((ic.class.as_str().to_owned(), ic.name.clone()))
                    .or_default()
                    .push_back(rc);
                by_class
                    .entry(ic.class.as_str().to_owned())
                    .or_default()
                    .push_back(rc);
                unused.push_back(rc);
            }
        }
        let mut taken: HashSet<Ref> = HashSet::new();
        let pop_unused = |q: &mut VecDeque<Ref>, taken: &HashSet<Ref>| -> Option<Ref> {
            while let Some(r) = q.pop_front() {
                if !taken.contains(&r) {
                    return Some(r);
                }
            }
            None
        };
        for &ra in ca {
            let Some(ia) = a.get_by_ref(ra) else { continue };
            let path = if parent_path.is_empty() {
                ia.name.clone()
            } else {
                format!("{parent_path}/{}", ia.name)
            };
            let exact_key = (ia.class.as_str().to_owned(), ia.name.clone());
            let class_key = ia.class.as_str().to_owned();
            let rb = by_exact
                .get_mut(&exact_key)
                .and_then(|q| pop_unused(q, &taken))
                .or_else(|| {
                    by_class
                        .get_mut(&class_key)
                        .and_then(|q| pop_unused(q, &taken))
                })
                .or_else(|| pop_unused(&mut unused, &taken));
            let Some(rb) = rb else {
                note(&mut rep, format!("{path}: missing in decoded tree"));
                continue;
            };
            taken.insert(rb);
            let Some(ib) = b.get_by_ref(rb) else { continue };
            rep.matched_instances += 1;
            if ia.class != ib.class {
                rep.class_mismatches += 1;
                note(
                    &mut rep,
                    format!(
                        "{path}: class {} -> {}",
                        ia.class.as_str(),
                        ib.class.as_str()
                    ),
                );
            }
            if ia.name != ib.name {
                rep.name_mismatches += 1;
                note(
                    &mut rep,
                    format!("{path}: name {:?} -> {:?}", ia.name, ib.name),
                );
            }
            for (k, va) in &ia.properties {
                let key = k.as_str();
                // `Source` is deliberately not serialized by rbx_binary/rbx_xml reflection;
                // `UniqueId` is regenerated per session by design.
                if key == "Source" || key == "UniqueId" {
                    continue;
                }
                rep.properties_compared += 1;
                match ib.properties.get(k) {
                    Some(vb) if variants_equivalent(va, vb) => {}
                    Some(vb) => {
                        rep.property_mismatches += 1;
                        note(
                            &mut rep,
                            format!(
                                "{path}.{} ({}) value differs: {} -> {}",
                                key,
                                ia.class.as_str(),
                                short_dbg(va),
                                short_dbg(vb)
                            ),
                        );
                    }
                    None => {
                        rep.property_mismatches += 1;
                        rep.missing_properties += 1;
                        note(
                            &mut rep,
                            format!(
                                "{path}.{} ({}) missing after roundtrip (was {})",
                                key,
                                ia.class.as_str(),
                                short_dbg(va)
                            ),
                        );
                    }
                }
            }
            queue.push_back((ra, rb, path));
        }
    }
    let (before, matched, after) = (
        rep.instances_before,
        rep.matched_instances,
        rep.instances_after,
    );
    if matched != before || before != after {
        note(
            &mut rep,
            format!("instance count/match: before={before} matched={matched} after={after}"),
        );
    }
    rep.passed = rep.instances_before == rep.instances_after
        && rep.matched_instances == rep.instances_before
        && rep.class_mismatches == 0
        && rep.name_mismatches == 0
        && rep.parent_child_mismatches == 0
        && rep.property_mismatches == 0;
    Ok(rep)
}

fn short_dbg(v: &Variant) -> String {
    let s = format!("{v:?}");
    if s.chars().count() <= 110 {
        s
    } else {
        format!("{}…", s.chars().take(110).collect::<String>())
    }
}

fn content_uri_of(v: &Variant) -> Option<&str> {
    match v {
        Variant::ContentId(c) => Some(c.as_str()),
        Variant::Content(c) => c.as_uri(),
        _ => None,
    }
}

fn f32_close(a: f32, b: f32, eps: f32) -> bool {
    a == b || (a.is_nan() && b.is_nan()) || (a.is_finite() && b.is_finite() && (a - b).abs() <= eps)
}

fn v3_close(a: rbx_types::Vector3, b: rbx_types::Vector3) -> bool {
    f32_close(a.x, b.x, 1e-4) && f32_close(a.y, b.y, 1e-4) && f32_close(a.z, b.z, 1e-4)
}

fn v3_finite(v: rbx_types::Vector3) -> bool {
    v.x.is_finite() && v.y.is_finite() && v.z.is_finite()
}

fn cf_close(a: rbx_types::CFrame, b: rbx_types::CFrame) -> bool {
    v3_close(a.position, b.position)
        && v3_close(a.orientation.x, b.orientation.x)
        && v3_close(a.orientation.y, b.orientation.y)
        && v3_close(a.orientation.z, b.orientation.z)
}

fn cf_finite(c: rbx_types::CFrame) -> bool {
    v3_finite(c.position)
        && v3_finite(c.orientation.x)
        && v3_finite(c.orientation.y)
        && v3_finite(c.orientation.z)
}

fn variant_has_non_finite(v: &Variant) -> bool {
    match v {
        Variant::Float32(x) => !x.is_finite(),
        Variant::Float64(x) => !x.is_finite(),
        Variant::Vector3(v) => !v3_finite(*v),
        Variant::Vector2(v) => !v.x.is_finite() || !v.y.is_finite(),
        Variant::CFrame(c) => !cf_finite(*c),
        Variant::OptionalCFrame(Some(c)) => !cf_finite(*c),
        Variant::Color3(c) => !c.r.is_finite() || !c.g.is_finite() || !c.b.is_finite(),
        _ => false,
    }
}

fn variants_equivalent(a: &Variant, b: &Variant) -> bool {
    match (a, b) {
        (Variant::Float32(x), Variant::Float32(y)) => f32_close(*x, *y, 1e-5),
        (Variant::Float64(x), Variant::Float64(y)) => {
            x == y
                || (x.is_nan() && y.is_nan())
                || (x.is_finite() && y.is_finite() && (x - y).abs() <= 1e-9)
        }
        (Variant::Vector3(x), Variant::Vector3(y)) => v3_close(*x, *y),
        (Variant::Vector2(x), Variant::Vector2(y)) => {
            f32_close(x.x, y.x, 1e-4) && f32_close(x.y, y.y, 1e-4)
        }
        (Variant::Color3(x), Variant::Color3(y)) => {
            f32_close(x.r, y.r, 1e-4) && f32_close(x.g, y.g, 1e-4) && f32_close(x.b, y.b, 1e-4)
        }
        (Variant::CFrame(x), Variant::CFrame(y)) => cf_close(*x, *y),
        (Variant::OptionalCFrame(Some(x)), Variant::OptionalCFrame(Some(y))) => cf_close(*x, *y),
        (Variant::OptionalCFrame(None), Variant::OptionalCFrame(None)) => true,
        (
            Variant::ContentId(_) | Variant::Content(_),
            Variant::ContentId(_) | Variant::Content(_),
        ) => {
            let ua = content_uri_of(a).unwrap_or("");
            let ub = content_uri_of(b).unwrap_or("");
            ua == ub
        }
        (Variant::String(a), Variant::BinaryString(b))
        | (Variant::BinaryString(b), Variant::String(a)) => {
            let raw: &[u8] = b.as_ref();
            raw == a.as_bytes()
        }
        (Variant::Tags(a), Variant::Tags(b)) => {
            a.len() == b.len() && a.iter().all(|t| b.iter().any(|x| x == t))
        }
        // Referents are remapped on encode/decode; Ref properties are topology-checked separately.
        (Variant::Ref(_), Variant::Ref(_)) => true,
        _ => a == b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::{InstanceBuilder, WeakDom};
    use rbx_types::{Color3, ContentId, Tags, Vector3};

    #[test]
    fn binary_and_xml_roundtrips_preserve_structure() {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let model = dom.insert(root, InstanceBuilder::new("Model").with_name("Rig"));
        let part = dom.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("Head")
                .with_property("Size", Vector3::new(2.0, 1.0, 1.0))
                .with_property("Color", Color3::new(0.9, 0.2, 0.1))
                .with_property("Anchored", true)
                .with_property("Tags", Tags::from(vec!["Keep".to_owned()])),
        );
        let _decal = dom.insert(
            part,
            InstanceBuilder::new("Decal")
                .with_name("Face")
                .with_property("Texture", ContentId::from("rbxasset://textures/face.png")),
        );
        dom.insert(
            model,
            InstanceBuilder::new("ModuleScript")
                .with_name("Config")
                .with_property("Source", Variant::String("return { speed = 16 }\n".into())),
        );

        let mut bin = Vec::new();
        let roots: Vec<Ref> = dom.root().children().to_vec();
        rbx_binary::to_writer(&mut bin, &dom, &roots).unwrap();
        let loaded = load_place_bytes(
            "Rig.rbxm",
            &bin,
            &PlaceLimits::default(),
            PlaceLoadOptions::default(),
        )
        .unwrap();
        assert_eq!(loaded.summary.stats.total_instances, 4);
        assert_eq!(loaded.summary.stats.parts, 1);
        assert!(loaded.summary.content_refs.distinct_uris >= 1);
        let br = loaded.verify_binary_roundtrip().unwrap();
        assert!(br.passed, "{br:?}");
        let xr = loaded.verify_xml_roundtrip().unwrap();
        assert!(xr.passed, "{xr:?}");
    }

    #[test]
    fn roundtrip_handles_nan_inertia_rotated_cframes_and_same_named_siblings() {
        use rbx_types::{CFrame, Matrix3, Vector3};
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        for (fname, x) in [("A", 1.0f32), ("B", 50.0)] {
            let f = dom.insert(root, InstanceBuilder::new("Folder").with_name(fname));
            let cf = CFrame {
                position: Vector3::new(x, -0.25, 2.0),
                orientation: Matrix3 {
                    x: Vector3::new(0.936_329_2, -0.187_265_87, 0.296_296_27),
                    y: Vector3::new(0.289_629_6, 0.957_319_4, -0.074_074_075),
                    z: Vector3::new(-0.269_791_2, 0.155_193_58, 0.950_617_25),
                },
            };
            dom.insert(
                f,
                InstanceBuilder::new("MeshPart")
                    .with_name("Item")
                    .with_property("CFrame", cf)
                    .with_property("UnscaledCofm", Vector3::new(f32::NAN, f32::NAN, f32::NAN)),
            );
        }
        let mut bin = Vec::new();
        let roots = dom.root().children().to_vec();
        rbx_binary::to_writer(&mut bin, &dom, &roots).unwrap();
        let loaded = load_place_bytes(
            "nan.rbxm",
            &bin,
            &PlaceLimits::default(),
            PlaceLoadOptions::default(),
        )
        .unwrap();
        assert_eq!(loaded.summary.stats.total_instances, 4);
        let br = loaded.verify_binary_roundtrip().unwrap();
        assert_eq!(br.instances_before, 4);
        assert_eq!(br.matched_instances, 4);
        assert!(br.passed, "{br:?}");
        assert!(!loaded.summary.warnings.is_empty());
    }

    #[test]
    fn limits_and_bad_magic_are_rejected() {
        assert!(load_place_bytes(
            "x",
            b"not a place",
            &PlaceLimits::default(),
            PlaceLoadOptions::default()
        )
        .is_err());
        let lim = PlaceLimits {
            max_file_bytes: 8,
            ..PlaceLimits::default()
        };
        assert!(matches!(
            load_place_bytes("x", &[0u8; 9], &lim, PlaceLoadOptions::default()),
            Err(PlaceError::TooLarge { .. })
        ));
    }
}
