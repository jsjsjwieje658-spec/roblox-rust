//! Minimal, dependency-free CLI over `rbx-ipa`, `rbx-place`, and `rbx-runtime`.

use std::path::{Path, PathBuf};

use rbx_ipa::{
    build_export_plan, execute_export_plan, ExportPolicy, InspectLimits, InspectOptions,
};
use rbx_place::{load_place_path, PlaceLimits, PlaceLoadOptions};
use rbx_runtime::{
    DeviceProfile, GovernorTuning, LowSpecRuntime, LuauBudget, LuauRuntime, MemoryBudget,
    MemorySample, PoolUsage, Pressure, QualityLevel, QualitySettings, RunPhase,
};
use serde::Serialize;
use serde_json::json;

use crate::audit::{audit_ipa, audit_place_file, write_audit_dir};

const HELP: &str = r#"rbx-tool — Roblox data audit & low-spec runtime toolkit

USAGE:
  rbx-tool devices
  rbx-tool inspect-ipa <file.ipa> [--out <report.json>] [--no-archive-hash]
  rbx-tool export-plan <file.ipa> [--out <plan.json>] [--exclude-models] [--include-shaders] [--include-app-ui]
  rbx-tool export-data <file.ipa> <dest-dir> [--dry-run] [--overwrite] [--exclude-models] [--include-shaders] [--include-app-ui] [--out <outcome.json>]
  rbx-tool audit-ipa <file.ipa> [--out-dir <dir>] [--machine <id>] [--max-compile <n>]
  rbx-tool audit-place <file.rbxl|rbxm> [--data-root <dir>] [--machine <id>] [--out <json>] [--no-roundtrip] [--max-compile <n>]
  rbx-tool luau-check <file.lua|luau>
  rbx-tool luau-run <file.lua|luau> [--machine <id>] [--steps <n>] [--dt <seconds>]
  rbx-tool simulate [--machine <id>] [--frames <n>] [--pressure normal|warn|critical] [--out <json>]

NOTES:
  * `export-data` defaults to DRY-RUN unless `--dry-run=false` is passed explicitly.
  * `audit-ipa` / `audit-place` never execute recovered scripts; Luau checks are compile-only.
  * `--include-shaders` keeps `shaders/shaders_metal_ios.pack` in its original folder for
    archival fidelity; it is tagged `engine_bound` and is NOT loadable by a custom renderer.
  * `--machine` accepts hw.machine IDs (e.g. iPhone8,1 / iPhone8,4 / iPad5,3) or preset ids
    (iphone_6s, iphone_7, iphone_8, ipad_air_2, ipad_mini_4, low_3gb, modern_ios).
"#;

pub fn help_text() -> &'static str {
    HELP
}

pub fn resolve_device(id: Option<&str>) -> Result<DeviceProfile, String> {
    match id.unwrap_or("iphone_6s").trim() {
        "iphone_6s" | "iphone6s" => Ok(DeviceProfile::iphone_6s()),
        "iphone_7" | "iphone7" => Ok(DeviceProfile::iphone_7()),
        "iphone_8" | "iphone8" => Ok(DeviceProfile::iphone_8()),
        "ipad_air_2" => Ok(DeviceProfile::ipad_air_2()),
        "ipad_mini_4" => Ok(DeviceProfile::ipad_mini_4()),
        "low_3gb" => Ok(DeviceProfile::low_3gb()),
        "modern_ios" | "modern" => Ok(DeviceProfile::modern_ios()),
        other if !other.is_empty() => Ok(DeviceProfile::from_ios_machine(other)),
        _ => Err("empty device id".into()),
    }
}

struct Flags {
    pos: Vec<String>,
    out: Option<PathBuf>,
    out_dir: Option<PathBuf>,
    data_root: Option<PathBuf>,
    machine: Option<String>,
    pressure: String,
    frames: usize,
    steps: usize,
    dt: f64,
    max_compile: usize,
    no_archive_hash: bool,
    exclude_models: bool,
    include_shaders: bool,
    include_app_ui: bool,
    no_roundtrip: bool,
    dry_run: bool,
    overwrite: bool,
}

fn parse_flags(args: &[String]) -> Result<Flags, String> {
    let mut f = Flags {
        pos: Vec::new(),
        out: None,
        out_dir: None,
        data_root: None,
        machine: None,
        pressure: "normal".into(),
        frames: 120,
        steps: 4,
        dt: 1.0 / 30.0,
        max_compile: 512,
        no_archive_hash: false,
        exclude_models: false,
        include_shaders: false,
        include_app_ui: false,
        no_roundtrip: false,
        dry_run: true,
        overwrite: false,
    };
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let (key, inline_val) = a.split_once('=').map_or((a, None), |(k, v)| (k, Some(v)));
        let mut take_val = |k: &str| -> Result<String, String> {
            if let Some(v) = inline_val {
                return Ok(v.to_owned());
            }
            i += 1;
            args.get(i)
                .cloned()
                .ok_or_else(|| format!("missing value for {k}"))
        };
        match key {
            "--out" => f.out = Some(PathBuf::from(take_val(key)?)),
            "--out-dir" => f.out_dir = Some(PathBuf::from(take_val(key)?)),
            "--data-root" => f.data_root = Some(PathBuf::from(take_val(key)?)),
            "--machine" => f.machine = Some(take_val(key)?),
            "--pressure" => f.pressure = take_val(key)?,
            "--frames" => {
                f.frames = take_val(key)?
                    .parse()
                    .map_err(|_| "invalid --frames".to_string())?
            }
            "--steps" => {
                f.steps = take_val(key)?
                    .parse()
                    .map_err(|_| "invalid --steps".to_string())?
            }
            "--dt" => {
                f.dt = take_val(key)?
                    .parse()
                    .map_err(|_| "invalid --dt".to_string())?
            }
            "--max-compile" => {
                f.max_compile = take_val(key)?
                    .parse()
                    .map_err(|_| "invalid --max-compile".to_string())?
            }
            "--no-archive-hash" => f.no_archive_hash = true,
            "--exclude-models" => f.exclude_models = true,
            "--include-shaders" => f.include_shaders = true,
            "--include-app-ui" => f.include_app_ui = true,
            "--no-roundtrip" => f.no_roundtrip = true,
            "--overwrite" => f.overwrite = true,
            "--dry-run" => {
                f.dry_run = !matches!(inline_val, Some("false") | Some("0") | Some("no"));
            }
            other if other.starts_with("--") => return Err(format!("unknown flag {other}")),
            _ => f.pos.push(args[i].clone()),
        }
        i += 1;
    }
    Ok(f)
}

fn emit<T: Serialize>(value: &T, out: Option<&Path>) -> Result<String, String> {
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    if let Some(path) = out {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(path, format!("{text}\n")).map_err(|e| e.to_string())?;
        Ok(json!({ "written": path.display().to_string(), "bytes": text.len() + 1 }).to_string())
    } else {
        Ok(text)
    }
}

pub fn run_cli<I, S>(args: I) -> Result<String, String>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let argv: Vec<String> = args.into_iter().map(Into::into).collect();
    let Some(cmd) = argv.first().map(String::as_str) else {
        return Ok(HELP.to_owned());
    };
    if matches!(cmd, "help" | "--help" | "-h") {
        return Ok(HELP.to_owned());
    }
    if cmd == "--version" || cmd == "version" {
        return Ok(format!("rbx-tool {}", env!("CARGO_PKG_VERSION")));
    }
    let f = parse_flags(&argv[1..])?;
    match cmd {
        "devices" => {
            let devs = [
                DeviceProfile::iphone_6s(),
                DeviceProfile::iphone_7(),
                DeviceProfile::iphone_8(),
                DeviceProfile::ipad_air_2(),
                DeviceProfile::ipad_mini_4(),
                DeviceProfile::low_3gb(),
                DeviceProfile::modern_ios(),
            ];
            let rows: Vec<_> = devs
                .iter()
                .map(|d| {
                    let q = QualitySettings::for_device(d);
                    let b = MemoryBudget::for_device(d);
                    let lb = LuauBudget::for_device(d);
                    json!({
                        "device": d,
                        "quality": q,
                        "memory_budget": b,
                        "luau_budget": lb,
                    })
                })
                .collect();
            emit(&rows, f.out.as_deref())
        }
        "inspect-ipa" => {
            let ipa = f.pos.first().ok_or("missing <file.ipa>")?;
            let opts = InspectOptions {
                hash_archive: !f.no_archive_hash,
                ..InspectOptions::default()
            };
            let rep = rbx_ipa::inspect_path(ipa, &InspectLimits::default(), opts)
                .map_err(|e| e.to_string())?;
            emit(&rep, f.out.as_deref())
        }
        "export-plan" => {
            let ipa = f.pos.first().ok_or("missing <file.ipa>")?;
            let rep = rbx_ipa::inspect_path(
                ipa,
                &InspectLimits::default(),
                InspectOptions {
                    hash_archive: false,
                    ..InspectOptions::default()
                },
            )
            .map_err(|e| e.to_string())?;
            let policy = ExportPolicy {
                include_engine_bound_models: !f.exclude_models,
                include_shader_pack: f.include_shaders,
                include_engine_bound_app_ui: f.include_app_ui,
                ..ExportPolicy::default()
            };
            let plan = build_export_plan(&rep, &policy).map_err(|e| e.to_string())?;
            emit(&plan, f.out.as_deref())
        }
        "export-data" => {
            if f.pos.len() < 2 {
                return Err("usage: export-data <file.ipa> <dest-dir> [--dry-run=false]".into());
            }
            let rep = rbx_ipa::inspect_path(
                &f.pos[0],
                &InspectLimits::default(),
                InspectOptions::default(),
            )
            .map_err(|e| e.to_string())?;
            let policy = ExportPolicy {
                include_engine_bound_models: !f.exclude_models,
                include_shader_pack: f.include_shaders,
                include_engine_bound_app_ui: f.include_app_ui,
                ..ExportPolicy::default()
            };
            let plan = build_export_plan(&rep, &policy).map_err(|e| e.to_string())?;
            let outcome = execute_export_plan(&f.pos[0], &plan, &f.pos[1], f.overwrite, f.dry_run)
                .map_err(|e| e.to_string())?;
            emit(&outcome, f.out.as_deref())
        }
        "audit-ipa" => {
            let ipa = f.pos.first().ok_or("missing <file.ipa>")?;
            let dev = resolve_device(f.machine.as_deref())?;
            let out = audit_ipa(Path::new(ipa), &dev, f.max_compile)?;
            if let Some(dir) = &f.out_dir {
                let files = write_audit_dir(&out, dir)?;
                let v = json!({
                    "summary": out.summary,
                    "written_files": files.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
                });
                emit(&v, f.out.as_deref())
            } else {
                // Avoid dumping multi-megabyte entry lists to stdout unless --out is given.
                let v = json!({
                    "summary": out.summary,
                    "place_summaries": out.places.iter().map(|p| json!({
                        "name": p.summary.name,
                        "instances": p.summary.stats.total_instances,
                        "scripts": p.summary.scripts.total_scripts,
                        "by_kind": p.summary.scripts.by_kind,
                        "luau_compile": p.luau_compile,
                        "binary_roundtrip": p.binary_roundtrip.as_ref().map(|r| r.passed),
                        "xml_roundtrip": p.xml_roundtrip.as_ref().map(|r| r.passed),
                        "fit": p.low_spec_fit.verdict,
                    })).collect::<Vec<_>>(),
                });
                emit(&v, f.out.as_deref())
            }
        }
        "audit-place" => {
            let p = f.pos.first().ok_or("missing <file.rbxl|rbxm>")?;
            let dev = resolve_device(f.machine.as_deref())?;
            let rec = audit_place_file(
                Path::new(p),
                f.data_root.as_deref(),
                &dev,
                &PlaceLimits::default(),
                f.max_compile,
                !f.no_roundtrip,
            )?;
            emit(&rec, f.out.as_deref())
        }
        "luau-check" => {
            let p = f.pos.first().ok_or("missing <file.lua>")?;
            let dev = resolve_device(f.machine.as_deref())?;
            let vm = LuauRuntime::new(LuauBudget::for_device(&dev)).map_err(|e| e.to_string())?;
            let src = std::fs::read(p).map_err(|e| e.to_string())?;
            match vm.check_syntax(p, &src) {
                Ok(rep) => emit(&rep, f.out.as_deref()),
                Err(e) => Err(format!("syntax check failed: {e}")),
            }
        }
        "luau-run" => {
            let p = f.pos.first().ok_or("missing <file.lua>")?;
            let dev = resolve_device(f.machine.as_deref())?;
            let mut vm =
                LuauRuntime::new(LuauBudget::for_device(&dev)).map_err(|e| e.to_string())?;
            let src = std::fs::read_to_string(p).map_err(|e| e.to_string())?;
            let outcome = vm.run_chunk(p, &src).map_err(|e| e.to_string())?;
            let mut steps = Vec::new();
            for _ in 0..f.steps.min(600) {
                steps.push(vm.step_tasks(f.dt).map_err(|e| e.to_string())?);
            }
            let v = json!({ "device": dev, "chunk": outcome, "steps": steps });
            emit(&v, f.out.as_deref())
        }
        "simulate" => {
            let dev = resolve_device(f.machine.as_deref())?;
            let mut rt = LowSpecRuntime::new(dev.clone()).map_err(|e| e.to_string())?;
            let budget = rt.budget().clone();
            let _ = rt.scheduler_mut().spawn_in(RunPhase::RenderStepped);
            let _ = rt.scheduler_mut().spawn_in(RunPhase::Heartbeat);
            let _ = rt.scheduler_mut().defer();
            let _ = rt.scheduler_mut().delay(50_000_000);
            let sample = match f.pressure.as_str() {
                "normal" => MemorySample {
                    pools: PoolUsage {
                        texture_bytes: budget.texture_bytes / 4,
                        mesh_bytes: budget.mesh_bytes / 3,
                        script_bytes: budget.script_bytes / 3,
                        instance_bytes: budget.instance_pool_bytes / 3,
                    },
                    instances: 4_000,
                    external_bytes: 32 * 1024 * 1024,
                },
                "warn" => MemorySample {
                    pools: PoolUsage {
                        texture_bytes: budget.texture_bytes * 750 / 1_000,
                        ..PoolUsage::default()
                    },
                    instances: 10_000,
                    external_bytes: budget.managed_bytes * 730 / 1_000,
                },
                "critical" => MemorySample {
                    pools: PoolUsage {
                        texture_bytes: budget.texture_bytes * 920 / 1_000,
                        ..PoolUsage::default()
                    },
                    instances: 20_000,
                    external_bytes: budget.managed_bytes * 900 / 1_000,
                },
                other => return Err(format!("unknown --pressure {other}")),
            };
            let mut frames = Vec::new();
            let mut changes = Vec::new();
            let fps = rt.quality().target_fps.max(1);
            for _ in 0..f.frames.min(10_000) {
                let out = rt.tick(1.0 / f64::from(fps), sample);
                if let Some(ch) = &out.quality_change {
                    changes.push(json!({
                        "sim_time_ns": out.frame.sim_time_ns,
                        "from": ch.from,
                        "to": ch.to,
                        "reason": ch.reason,
                    }));
                }
                if let Some(last) = frames.last_mut() {
                    let l: &mut serde_json::Value = last;
                    l["frame_index"] = json!(l["frame_index"].as_u64().unwrap_or(0) + 1);
                    l["final_quality"] = json!(out.quality_after.level);
                    l["pressure"] = json!(out.memory.pressure);
                } else {
                    frames.push(json!({
                        "frame_index": 0u64,
                        "final_quality": out.quality_after.level,
                        "pressure": out.memory.pressure,
                    }));
                }
            }
            let v = json!({
                "device": dev,
                "requested_pressure": f.pressure,
                "frames_run": f.frames.min(10_000),
                "tuning": GovernorTuning::default(),
                "quality_changes": changes,
                "final_quality": rt.quality(),
                "memory_budget": budget,
                "sim_time_ns": rt.clock().sim_time_ns(),
            });
            emit(&v, f.out.as_deref())
        }
        other => Err(format!("unknown command `{other}`\n\n{HELP}")),
    }
}

/// Convenience helper used by integration tests to build small places via CLI-compatible types.
pub fn load_place_quiet(path: &Path) -> Result<serde_json::Value, String> {
    let p = load_place_path(path, &PlaceLimits::default(), PlaceLoadOptions::default())
        .map_err(|e| e.to_string())?;
    serde_json::to_value(p.summary()).map_err(|e| e.to_string())
}

#[allow(dead_code)]
fn _assert_types(_: QualityLevel, _: Pressure) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_version_and_devices_work() {
        assert!(run_cli(["--help"]).unwrap().contains("audit-ipa"));
        assert!(run_cli(["devices"]).unwrap().contains("iphone_6s"));
        assert!(resolve_device(Some("iPhone8,4")).unwrap().ram_mb == 2048);
        assert!(
            run_cli(["simulate", "--frames", "40", "--pressure", "critical"])
                .unwrap()
                .contains("quality_changes")
        );
    }
}
