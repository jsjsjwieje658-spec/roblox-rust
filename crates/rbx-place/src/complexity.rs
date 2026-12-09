//! Heuristic low-spec scene complexity checks aligned with `QualitySettings`.
//!
//! These are static budget heuristics, NOT measured FPS on a physical device.

use serde::{Deserialize, Serialize};

use rbx_runtime::{DeviceProfile, DeviceTier, QualityLevel, QualitySettings};

use crate::place::PlaceStats;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SceneComplexity {
    pub instances: u32,
    pub parts: u32,
    pub mesh_parts: u32,
    pub estimated_triangles: Option<u64>,
    pub dynamic_lights: u32,
    pub particle_emitters: u32,
    pub active_scripts: u32,
    pub module_scripts: u32,
    pub gui_objects: u32,
    pub constraints: u32,
    pub distinct_asset_uris: u32,
}

impl SceneComplexity {
    pub fn from_stats(
        stats: &PlaceStats,
        scripts: &crate::script::ScriptInventory,
        distinct_asset_uris: usize,
        estimated_triangles: Option<u64>,
    ) -> Self {
        let sum_classes = |names: &[&str]| -> u32 {
            names
                .iter()
                .filter_map(|n| stats.by_class.get(*n))
                .fold(0u32, |a, &b| a.saturating_add(b as u32))
        };
        let active = scripts
            .summaries
            .iter()
            .filter(|s| {
                matches!(s.class_name.as_str(), "Script" | "LocalScript")
                    && s.kind != crate::script::ScriptPayloadKind::Empty
                    && s.executable_under_policy
            })
            .count() as u32;
        let modules = scripts.by_class.get("ModuleScript").copied().unwrap_or(0) as u32;
        Self {
            instances: stats.total_instances.min(u32::MAX as usize) as u32,
            parts: sum_classes(&[
                "Part",
                "WedgePart",
                "CornerWedgePart",
                "TrussPart",
                "SpawnLocation",
                "Seat",
                "VehicleSeat",
                "Terrain",
            ]),
            mesh_parts: sum_classes(&[
                "MeshPart",
                "PartOperation",
                "UnionOperation",
                "NegateOperation",
            ]),
            estimated_triangles,
            dynamic_lights: stats.lights.min(u32::MAX as usize) as u32,
            particle_emitters: stats.particle_emitters.min(u32::MAX as usize) as u32,
            active_scripts: active,
            module_scripts: modules,
            gui_objects: stats.gui_objects.min(u32::MAX as usize) as u32,
            constraints: stats.constraints.min(u32::MAX as usize) as u32,
            distinct_asset_uris: distinct_asset_uris.min(u32::MAX as usize) as u32,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MetricStatus {
    WithinBudget,
    Tight,
    ExceedsBudget,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FitVerdict {
    Fits,
    Tight,
    ExceedsBudget,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetricCheck {
    pub metric: String,
    pub observed: Option<u64>,
    pub budget: u64,
    pub ratio_permille: Option<u32>,
    pub status: MetricStatus,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LowSpecFitReport {
    pub quality_level: QualityLevel,
    pub device_tier: DeviceTier,
    pub verdict: FitVerdict,
    pub checks: Vec<MetricCheck>,
    pub recommendations: Vec<String>,
    pub disclaimer: String,
}

#[derive(Debug, Clone, Copy)]
struct BudgetTable {
    instances: u64,
    parts: u64,
    triangles: u64,
    particle_emitters: u64,
    active_scripts: u64,
    gui_objects: u64,
    constraints: u64,
    distinct_assets: u64,
}

fn budget_table(q: &QualitySettings, tier: DeviceTier) -> BudgetTable {
    let legacy = tier == DeviceTier::Legacy2Gb;
    match q.level {
        QualityLevel::UltraLow => BudgetTable {
            instances: 15_000,
            parts: 1_500,
            triangles: 60_000,
            particle_emitters: 8,
            active_scripts: if legacy { 12 } else { 24 },
            gui_objects: 220,
            constraints: 300,
            distinct_assets: 180,
        },
        QualityLevel::VeryLow => BudgetTable {
            instances: 25_000,
            parts: 2_500,
            triangles: 120_000,
            particle_emitters: 16,
            active_scripts: if legacy { 24 } else { 48 },
            gui_objects: 350,
            constraints: 600,
            distinct_assets: 300,
        },
        QualityLevel::Low => BudgetTable {
            instances: 45_000,
            parts: 4_500,
            triangles: 240_000,
            particle_emitters: 32,
            active_scripts: 64,
            gui_objects: 600,
            constraints: 1_200,
            distinct_assets: 500,
        },
        QualityLevel::Medium => BudgetTable {
            instances: 80_000,
            parts: 8_000,
            triangles: 450_000,
            particle_emitters: 64,
            active_scripts: 128,
            gui_objects: 1_000,
            constraints: 2_500,
            distinct_assets: 900,
        },
        QualityLevel::High => BudgetTable {
            instances: 150_000,
            parts: 15_000,
            triangles: 900_000,
            particle_emitters: 128,
            active_scripts: 256,
            gui_objects: 2_000,
            constraints: 5_000,
            distinct_assets: 1_800,
        },
    }
}

fn check(
    metric: &str,
    observed: Option<u64>,
    budget: u64,
    tight_note: &str,
    exceed_note: &str,
) -> MetricCheck {
    let Some(obs) = observed else {
        return MetricCheck {
            metric: metric.to_owned(),
            observed: None,
            budget,
            ratio_permille: None,
            status: MetricStatus::Unknown,
            note: "no triangle count supplied; pass decoded mesh stats for a real estimate".into(),
        };
    };
    if budget == 0 {
        let status = if obs == 0 {
            MetricStatus::WithinBudget
        } else {
            MetricStatus::ExceedsBudget
        };
        return MetricCheck {
            metric: metric.to_owned(),
            observed: Some(obs),
            budget,
            ratio_permille: (obs > 0).then_some(u32::MAX),
            status,
            note: if obs == 0 {
                "disabled at this quality level and unused".into()
            } else {
                exceed_note.to_owned()
            },
        };
    }
    let ratio = ((obs.saturating_mul(1_000)) / budget).min(u128::from(u32::MAX) as u64) as u32;
    let (status, note) = if ratio > 1_000 {
        (MetricStatus::ExceedsBudget, exceed_note)
    } else if ratio >= 800 {
        (MetricStatus::Tight, tight_note)
    } else {
        (
            MetricStatus::WithinBudget,
            "within static low-spec heuristic budget",
        )
    };
    MetricCheck {
        metric: metric.to_owned(),
        observed: Some(obs),
        budget,
        ratio_permille: Some(ratio),
        status,
        note: note.to_owned(),
    }
}

pub fn evaluate_low_spec_fit(
    scene: &SceneComplexity,
    device: &DeviceProfile,
    quality: &QualitySettings,
) -> LowSpecFitReport {
    let b = budget_table(quality, device.tier);
    let checks = vec![
        check(
            "instances",
            Some(u64::from(scene.instances)),
            b.instances,
            "instance tree approaching streaming/GC pressure",
            "split world into streaming regions and pool instances",
        ),
        check(
            "parts",
            Some(u64::from(scene.parts.saturating_add(scene.mesh_parts))),
            b.parts,
            "draw-call count near heuristic cap; enable instancing",
            "merge static geometry / instance repeated meshes / cull by distance",
        ),
        check(
            "triangles",
            scene.estimated_triangles,
            b.triangles,
            "triangle load near cap; raise mesh LOD bias",
            "use lower-poly LODs; current quality mesh_lod_bias is already applied",
        ),
        check(
            "dynamic_lights",
            Some(u64::from(scene.dynamic_lights)),
            u64::from(quality.max_dynamic_lights),
            "prefer baked lighting over additional dynamic lights",
            "disable non-essential PointLight/SpotLight/SurfaceLight on this preset",
        ),
        check(
            "particle_emitters",
            Some(u64::from(scene.particle_emitters)),
            b.particle_emitters,
            "cap emitter rate/lifetime to stay under max_particles",
            "disable or replace distant ParticleEmitters with flipbook sprites",
        ),
        check(
            "active_scripts",
            Some(u64::from(scene.active_scripts)),
            b.active_scripts,
            "coalesce per-frame Luau work into central controllers",
            "too many active scripts for this tier; merge loops and use event-driven updates",
        ),
        check(
            "gui_objects",
            Some(u64::from(scene.gui_objects)),
            b.gui_objects,
            "avoid redundant nested Frames and rich-text relayouts",
            "simplify ScreenGui hierarchy and cache static labels",
        ),
        check(
            "constraints",
            Some(u64::from(scene.constraints)),
            b.constraints,
            "sleep inactive physics assemblies",
            "anchor static parts and simplify constraint networks",
        ),
        check(
            "distinct_asset_uris",
            Some(u64::from(scene.distinct_asset_uris)),
            b.distinct_assets,
            "use texture atlases and shared materials",
            "atlas UI textures and deduplicate materials to reduce memory churn",
        ),
    ];
    let mut verdict = FitVerdict::Fits;
    let mut recs = Vec::new();
    for c in &checks {
        match c.status {
            MetricStatus::ExceedsBudget => {
                verdict = FitVerdict::ExceedsBudget;
                recs.push(format!("{}: {}", c.metric, c.note));
            }
            MetricStatus::Tight if verdict == FitVerdict::Fits => {
                verdict = FitVerdict::Tight;
                recs.push(format!("{}: {}", c.metric, c.note));
            }
            _ => {}
        }
    }
    LowSpecFitReport {
        quality_level: quality.level,
        device_tier: device.tier,
        verdict,
        checks,
        recommendations: recs,
        disclaimer: "Static heuristic only; validate frame time, thermals, and Jetsam on real A8X/A9+ hardware."
            .into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdict_ordering_and_zero_budget_lights() {
        let dev = DeviceProfile::iphone_6s();
        let q = QualitySettings::for_device(&dev);
        let small = SceneComplexity {
            instances: 100,
            parts: 20,
            dynamic_lights: 0,
            particle_emitters: 2,
            estimated_triangles: Some(5_000),
            ..SceneComplexity::default()
        };
        assert_eq!(
            evaluate_low_spec_fit(&small, &dev, &q).verdict,
            FitVerdict::Fits
        );
        let mut heavy = small.clone();
        heavy.parts = 10_000;
        heavy.dynamic_lights = 4;
        let rep = evaluate_low_spec_fit(&heavy, &dev, &q);
        assert_eq!(rep.verdict, FitVerdict::ExceedsBudget);
        assert!(rep.recommendations.len() >= 2);
        let light = rep
            .checks
            .iter()
            .find(|c| c.metric == "dynamic_lights")
            .unwrap();
        assert_eq!(light.budget, 1);
        assert_eq!(light.status, MetricStatus::ExceedsBudget);
    }

    #[test]
    fn higher_quality_has_monotonic_budgets() {
        let dev = DeviceProfile::modern_ios();
        let mut prev_tri = 0;
        for lvl in QualityLevel::ALL {
            let q = QualitySettings::at_level(lvl, &dev);
            let b = budget_table(&q, dev.tier);
            assert!(b.triangles >= prev_tri);
            prev_tri = b.triangles;
        }
    }
}
