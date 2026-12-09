//! Shared, side-effect-explicit audit pipelines used by both CLI and tests.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rbx_ipa::{
    build_export_plan, execute_export_plan, DataExportPlan, ExportOutcome, ExportPolicy,
    InspectLimits, InspectOptions, IpaReport, PixelFormat,
};
use rbx_place::{
    evaluate_low_spec_fit, load_place_bytes, plan_texture_upload, BytecodePolicy, ContentIndex,
    GameDataBundle, LoadedPlace, LowSpecFitReport, PlaceLimits, PlaceLoadOptions, PlaceSummary,
    SceneComplexity, ScriptPayloadKind, TextureUploadPlan,
};
use rbx_runtime::{DeviceProfile, LuauBudget, LuauRuntime, QualitySettings};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptCompileSample {
    pub path: String,
    pub error: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LuauCompileCensus {
    pub plain_luau_non_empty: usize,
    pub bytecode_like: usize,
    pub non_utf8_text: usize,
    pub empty: usize,
    pub checked: usize,
    pub compiled_ok: usize,
    pub compile_failed: usize,
    pub skipped_by_sample_cap: usize,
    pub note: String,
    pub error_samples: Vec<ScriptCompileSample>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaceAuditRecord {
    pub summary: PlaceSummary,
    pub low_spec_fit: LowSpecFitReport,
    pub luau_compile: Option<LuauCompileCensus>,
    pub binary_roundtrip: Option<rbx_place::RoundtripReport>,
    pub xml_roundtrip: Option<rbx_place::RoundtripReport>,
    pub roundtrip_skipped_reason: Option<String>,
}

pub fn audit_loaded_place(
    loaded: &LoadedPlace,
    device: &DeviceProfile,
    quality: &QualitySettings,
    max_compile_scripts: usize,
    run_roundtrip: bool,
) -> PlaceAuditRecord {
    let s = loaded.summary();
    let scene =
        SceneComplexity::from_stats(&s.stats, &s.scripts, s.content_refs.distinct_uris, None);
    let low_spec_fit = evaluate_low_spec_fit(&scene, device, quality);

    let mut census = LuauCompileCensus {
        note: "Compile-only syntax check in sandboxed open-source Luau; top-level code is never executed. Roblox engine globals/services are not required at compile time.".into(),
        ..LuauCompileCensus::default()
    };
    let mut vm: Option<LuauRuntime> = None;
    for unit in &loaded.script_units {
        match unit.summary.kind {
            ScriptPayloadKind::Empty => census.empty += 1,
            ScriptPayloadKind::LuauBytecodeLike => census.bytecode_like += 1,
            ScriptPayloadKind::NonUtf8Text => census.non_utf8_text += 1,
            ScriptPayloadKind::PlainLuau => {
                census.plain_luau_non_empty += 1;
                if census.checked >= max_compile_scripts {
                    census.skipped_by_sample_cap += 1;
                    continue;
                }
                let Some(src) = unit.source_text() else {
                    continue;
                };
                if vm.is_none() {
                    vm = LuauRuntime::new(LuauBudget::for_device(device)).ok();
                }
                if let Some(rt) = vm.as_ref() {
                    census.checked += 1;
                    match rt.check_syntax(&unit.summary.path, src.as_bytes()) {
                        Ok(_) => census.compiled_ok += 1,
                        Err(e) => {
                            census.compile_failed += 1;
                            if census.error_samples.len() < 12 {
                                census.error_samples.push(ScriptCompileSample {
                                    path: unit.summary.path.clone(),
                                    error: e.to_string(),
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    let (mut bin_ok, mut xml_ok, mut skipped) = (None, None, None);
    if run_roundtrip {
        if s.stats.total_instances <= 60_000 {
            bin_ok = loaded.verify_binary_roundtrip().ok();
        }
        if s.stats.total_instances <= 10_000 {
            xml_ok = loaded.verify_xml_roundtrip().ok();
        }
        let mut reasons = Vec::new();
        if bin_ok.is_none() {
            reasons.push(format!(
                "binary >60_000 instances ({})",
                s.stats.total_instances
            ));
        }
        if xml_ok.is_none() {
            reasons.push(format!(
                "xml >10_000 instances ({})",
                s.stats.total_instances
            ));
        }
        if !reasons.is_empty() {
            skipped = Some(reasons.join("; "));
        }
    } else {
        skipped = Some("roundtrip disabled by caller".into());
    }

    PlaceAuditRecord {
        summary: s.clone(),
        low_spec_fit,
        luau_compile: Some(census),
        binary_roundtrip: bin_ok,
        xml_roundtrip: xml_ok,
        roundtrip_skipped_reason: skipped,
    }
}

pub fn audit_place_file(
    path: &Path,
    data_root: Option<&Path>,
    device: &DeviceProfile,
    limits: &PlaceLimits,
    max_compile_scripts: usize,
    run_roundtrip: bool,
) -> anyhow_like::Result<PlaceAuditRecord> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    if bytes.len() > limits.max_file_bytes {
        return Err(format!(
            "{} is {} B > {} B cap",
            path.display(),
            bytes.len(),
            limits.max_file_bytes
        ));
    }
    let owned_index;
    let index_ref: Option<&ContentIndex> = if let Some(root) = data_root {
        let bundle = GameDataBundle::from_exported_dir(root).map_err(|e| e.to_string())?;
        owned_index = bundle.content_index;
        Some(&owned_index)
    } else {
        None
    };
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("place");
    let loaded = load_place_bytes(
        name,
        &bytes,
        limits,
        PlaceLoadOptions {
            bytecode_policy: BytecodePolicy::default(),
            content_index: index_ref,
            recover_raw_sources: true,
        },
    )
    .map_err(|e| e.to_string())?;
    let quality = QualitySettings::for_device(device);
    Ok(audit_loaded_place(
        &loaded,
        device,
        &quality,
        max_compile_scripts,
        run_roundtrip,
    ))
}

mod anyhow_like {
    pub type Result<T> = std::result::Result<T, String>;
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextureRouteRollup {
    pub textures_planned: usize,
    pub by_route: BTreeMap<String, usize>,
    pub estimated_gpu_bytes: u64,
    pub estimated_rgba8_bytes: u64,
    pub estimated_bytes_saved: u64,
    pub samples: Vec<(String, TextureUploadPlan)>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StandaloneLuauFileReport {
    pub path: String,
    pub bytes: usize,
    pub plain_utf8: bool,
    pub compiled: Option<bool>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StandaloneLuauAudit {
    pub files: usize,
    pub total_bytes: u64,
    pub compiled_ok: usize,
    pub compile_failed: usize,
    pub files_report: Vec<StandaloneLuauFileReport>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpaAuditSummary {
    pub ipa_path: String,
    pub ipa_bytes: u64,
    pub ipa_blake3: Option<String>,
    pub app_version: Option<String>,
    pub minimum_os_version: Option<String>,
    pub device_target: DeviceProfile,
    pub quality: QualitySettings,
    pub ipa_files: usize,
    pub ipa_uncompressed_bytes: u64,
    pub export_plan_files: usize,
    pub export_plan_bytes: u64,
    pub excluded_native_code_files: usize,
    pub dry_run_verified_files: usize,
    pub models_total: usize,
    pub models_ok: usize,
    pub model_failures: Vec<(String, String)>,
    pub total_instances: usize,
    pub total_scripts: usize,
    pub script_kinds: BTreeMap<String, usize>,
    pub luau_checked: usize,
    pub luau_compiled_ok: usize,
    pub luau_compile_failed: usize,
    pub binary_roundtrips_passed: usize,
    pub binary_roundtrips_failed: usize,
    pub xml_roundtrips_passed: usize,
    pub xml_roundtrips_failed: usize,
    /// Properties absent after re-encode/decode (upstream reflection `DoesNotSerialize` /
    /// default-empty elision such as `Content(None)` or newer `StarterPlayer.GameSettings*`).
    pub binary_roundtrip_missing_props: usize,
    pub xml_roundtrip_missing_props: usize,
    pub roundtrip_value_mismatches: usize,
    pub scripts_with_source: usize,
    pub scripts_without_source: usize,
    pub standalone_luau: StandaloneLuauAudit,
    pub content_refs_total: usize,
    pub content_refs_by_status: BTreeMap<String, usize>,
    pub ipa_texture_totals: rbx_ipa::TextureTotals,
    pub device_texture_plan: TextureRouteRollup,
    pub scope_limitations: Vec<String>,
}

pub struct IpaAuditOutput {
    pub summary: IpaAuditSummary,
    pub ipa_report: IpaReport,
    pub export_plan: DataExportPlan,
    pub dry_run_outcome: ExportOutcome,
    pub places: Vec<PlaceAuditRecord>,
}

pub fn audit_ipa(
    ipa_path: &Path,
    device: &DeviceProfile,
    max_compile_scripts_per_file: usize,
) -> Result<IpaAuditOutput, String> {
    let inspect_limits = InspectLimits::default();
    let ipa_report = rbx_ipa::inspect_path(ipa_path, &inspect_limits, InspectOptions::default())
        .map_err(|e| e.to_string())?;
    let export_plan =
        build_export_plan(&ipa_report, &ExportPolicy::default()).map_err(|e| e.to_string())?;
    // Dry-run verifies every planned entry's streamed size, CRC32, and BLAKE3 without writing files.
    let dry_run_outcome = execute_export_plan(
        ipa_path,
        &export_plan,
        std::env::temp_dir().join("rbx-dry-run-must-not-exist"),
        false,
        true,
    )
    .map_err(|e| e.to_string())?;

    let (bundle, _, _) = GameDataBundle::from_ipa_path(
        ipa_path,
        InspectOptions {
            hash_data_files: false,
            hash_archive: false,
            include_entries: true,
        },
        &inspect_limits,
    )
    .map_err(|e| e.to_string())?;

    let quality = QualitySettings::for_device(device);
    let place_limits = PlaceLimits {
        max_file_bytes: 32 * 1024 * 1024,
        ..PlaceLimits::default()
    };
    let mut places = Vec::new();
    let mut failures = Vec::new();
    let mut total_instances = 0usize;
    let mut total_scripts = 0usize;
    let mut script_kinds: BTreeMap<String, usize> = BTreeMap::new();
    let mut luau_checked = 0usize;
    let mut luau_ok = 0usize;
    let mut luau_fail = 0usize;
    let (mut br_ok, mut br_fail, mut xr_ok, mut xr_fail) = (0, 0, 0, 0);
    let (mut br_missing, mut xr_missing, mut val_mismatch) = (0usize, 0usize, 0usize);
    let (mut with_src, mut without_src, mut content_total) = (0usize, 0usize, 0usize);
    let mut content_status: BTreeMap<String, usize> = BTreeMap::new();

    let mut model_names: Vec<String> = bundle
        .catalog
        .models_and_places
        .iter()
        .map(|m| m.relative_path.clone())
        .collect();
    model_names.sort();
    let models_total = model_names.len();
    for rel in model_names {
        match bundle.load_model(&rel, &place_limits, BytecodePolicy::default()) {
            Ok(loaded) => {
                let rec = audit_loaded_place(
                    &loaded,
                    device,
                    &quality,
                    max_compile_scripts_per_file,
                    true,
                );
                total_instances += rec.summary.stats.total_instances;
                total_scripts += rec.summary.scripts.total_scripts;
                with_src += rec.summary.scripts.with_source_property;
                without_src += rec.summary.scripts.without_source_property;
                content_total += rec.summary.content_refs.total_references;
                for (k, v) in &rec.summary.content_refs.by_status {
                    *content_status.entry(k.clone()).or_default() += v;
                }
                for (k, v) in &rec.summary.scripts.by_kind {
                    *script_kinds.entry(k.clone()).or_default() += v;
                }
                if let Some(c) = &rec.luau_compile {
                    luau_checked += c.checked;
                    luau_ok += c.compiled_ok;
                    luau_fail += c.compile_failed;
                }
                if let Some(r) = &rec.binary_roundtrip {
                    br_missing += r.missing_properties;
                    val_mismatch += r.property_mismatches.saturating_sub(r.missing_properties);
                }
                if let Some(r) = &rec.xml_roundtrip {
                    xr_missing += r.missing_properties;
                    val_mismatch += r.property_mismatches.saturating_sub(r.missing_properties);
                }
                match rec.binary_roundtrip.as_ref().map(|r| r.passed) {
                    Some(true) => br_ok += 1,
                    Some(false) => br_fail += 1,
                    None => {}
                }
                match rec.xml_roundtrip.as_ref().map(|r| r.passed) {
                    Some(true) => xr_ok += 1,
                    Some(false) => xr_fail += 1,
                    None => {}
                }
                places.push(rec);
            }
            Err(e) => failures.push((rel, e.to_string())),
        }
    }

    // Plan every parsed IPA texture against the selected device's Metal capabilities.
    let mut tex_plan = TextureRouteRollup::default();
    for e in &ipa_report.entries {
        if let Some(info) = &e.texture {
            let plan = plan_texture_upload(info, device, &quality);
            let route = format!("{:?}", plan.route);
            *tex_plan.by_route.entry(route).or_default() += 1;
            tex_plan.textures_planned += 1;
            tex_plan.estimated_gpu_bytes = tex_plan
                .estimated_gpu_bytes
                .saturating_add(plan.estimated_gpu_bytes.unwrap_or(0));
            tex_plan.estimated_rgba8_bytes = tex_plan
                .estimated_rgba8_bytes
                .saturating_add(plan.estimated_rgba8_bytes.unwrap_or(0));
            tex_plan.estimated_bytes_saved = tex_plan
                .estimated_bytes_saved
                .saturating_add(plan.bytes_saved_vs_rgba8.unwrap_or(0));
            let is_interesting = matches!(
                info.format,
                PixelFormat::Pvrtc2Rgba
                    | PixelFormat::Etc1Rgb8
                    | PixelFormat::Bc3 { .. }
                    | PixelFormat::R8
            );
            if is_interesting && tex_plan.samples.len() < 8 {
                tex_plan.samples.push((e.path.as_str().to_owned(), plan));
            }
        }
    }

    // Compile-check standalone `.lua`/`.luau` files (e.g. content/avatar/humanoidAnimate*.lua).
    let mut standalone = StandaloneLuauAudit::default();
    if let Ok(vm) = LuauRuntime::new(LuauBudget::for_device(device)) {
        for f in &bundle.catalog.luau_sources {
            if let Ok(bytes) = bundle.read_file(&f.relative_path, 2 * 1024 * 1024) {
                standalone.files += 1;
                standalone.total_bytes = standalone.total_bytes.saturating_add(bytes.len() as u64);
                let utf8 = std::str::from_utf8(&bytes).is_ok();
                let res = vm.check_syntax(&f.relative_path, &bytes);
                let ok = res.as_ref().map(|r| r.compiled).ok();
                if ok == Some(true) {
                    standalone.compiled_ok += 1;
                } else {
                    standalone.compile_failed += 1;
                }
                standalone.files_report.push(StandaloneLuauFileReport {
                    path: f.relative_path.clone(),
                    bytes: bytes.len(),
                    plain_utf8: utf8,
                    compiled: ok,
                    error: res.err().map(|e| e.to_string()),
                });
            }
        }
    }

    let app_info = ipa_report.app_info.clone();
    let summary = IpaAuditSummary {
        ipa_path: ipa_path.display().to_string(),
        ipa_bytes: ipa_report.archive_bytes,
        ipa_blake3: ipa_report.archive_blake3.clone(),
        app_version: app_info.as_ref().map(|a| match (&a.short_version, &a.build_version) { (Some(v), Some(b)) => format!("{v} ({b})"), (Some(v), None) => v.clone(), (None, Some(b)) => b.clone(), (None, None) => String::new() }).filter(|s| !s.is_empty()),
        minimum_os_version: app_info.as_ref().and_then(|a| a.minimum_os_version.clone()),
        device_target: device.clone(),
        quality,
        ipa_files: ipa_report.file_count,
        ipa_uncompressed_bytes: ipa_report.total_uncompressed,
        export_plan_files: export_plan.total_files,
        export_plan_bytes: export_plan.total_bytes,
        excluded_native_code_files: export_plan.excluded_native_code_files,
        dry_run_verified_files: dry_run_outcome.files_verified,
        models_total,
        models_ok: places.len(),
        model_failures: failures,
        total_instances,
        total_scripts,
        script_kinds,
        luau_checked,
        luau_compiled_ok: luau_ok,
        luau_compile_failed: luau_fail,
        binary_roundtrips_passed: br_ok,
        binary_roundtrips_failed: br_fail,
        xml_roundtrips_passed: xr_ok,
        xml_roundtrips_failed: xr_fail,
        binary_roundtrip_missing_props: br_missing,
        xml_roundtrip_missing_props: xr_missing,
        roundtrip_value_mismatches: val_mismatch,
        scripts_with_source: with_src,
        scripts_without_source: without_src,
        standalone_luau: standalone,
        content_refs_total: content_total,
        content_refs_by_status: content_status,
        ipa_texture_totals: ipa_report.texture_totals.clone(),
        device_texture_plan: tex_plan,
        scope_limitations: vec![
            "Assets and serialized DOMs are not Roblox engine source code.".into(),
            "No renderer, physics solver, replication/RakNet server protocol, auth/IAP, anti-cheat, audio/voice, or UIKit shell parity is proven by this static audit.".into(),
            "Luau check is compile-only against open-source Luau syntax/bytecode compiler; Roblox CoreScripts depend on proprietary engine globals and FastFlags at runtime.".into(),
            "IPA linking/signing requires macOS + Xcode + Apple signing assets; older-device FPS/thermals require physical-device profiling.".into(),
        ],
    };
    Ok(IpaAuditOutput {
        summary,
        ipa_report,
        export_plan,
        dry_run_outcome,
        places,
    })
}

pub fn write_audit_dir(out: &IpaAuditOutput, dir: &Path) -> Result<Vec<PathBuf>, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let files: [(&str, &dyn erased_serde_like::SerializeDyn); 5] = [
        ("audit-summary.json", &out.summary),
        ("ipa-inspect.json", &out.ipa_report),
        ("export-plan.json", &out.export_plan),
        ("export-dry-run.json", &out.dry_run_outcome),
        ("place-audit.json", &out.places),
    ];
    let mut written = Vec::new();
    for (name, val) in files {
        let text = val.to_pretty_json()?;
        let p = dir.join(name);
        std::fs::write(&p, format!("{text}\n")).map_err(|e| e.to_string())?;
        written.push(p);
    }
    Ok(written)
}

// Tiny object-safe JSON writer without pulling erased-serde.
mod erased_serde_like {
    pub trait SerializeDyn {
        fn to_pretty_json(&self) -> Result<String, String>;
    }
    impl<T: serde::Serialize> SerializeDyn for T {
        fn to_pretty_json(&self) -> Result<String, String> {
            serde_json::to_string_pretty(self).map_err(|e| e.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compile_census_separates_plain_bytecode_and_errors() {
        use rbx_dom_weak::{types::Variant, InstanceBuilder, WeakDom};
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        for (name, src) in [
            ("Good", "local x: number = 1\nreturn x + 1"),
            ("Bad", "local = ="),
        ] {
            dom.insert(
                root,
                InstanceBuilder::new("ModuleScript")
                    .with_name(name)
                    .with_property("Source", Variant::String(src.into())),
            );
        }
        let mut bytes = Vec::new();
        let roots = dom.root().children().to_vec();
        rbx_binary::to_writer(&mut bytes, &dom, &roots).unwrap();
        let loaded = load_place_bytes(
            "c.rbxm",
            &bytes,
            &PlaceLimits::default(),
            PlaceLoadOptions::default(),
        )
        .unwrap();
        let dev = DeviceProfile::iphone_6s();
        let q = QualitySettings::for_device(&dev);
        let rec = audit_loaded_place(&loaded, &dev, &q, 10, true);
        let c = rec.luau_compile.unwrap();
        assert_eq!(c.checked, 2);
        assert_eq!(c.compiled_ok, 1);
        assert_eq!(c.compile_failed, 1);
        assert_eq!(rec.binary_roundtrip.as_ref().map(|r| r.passed), Some(true));
    }
}
