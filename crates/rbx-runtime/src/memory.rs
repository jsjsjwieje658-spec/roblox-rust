use serde::{Deserialize, Serialize};

use crate::device::{DeviceProfile, DeviceTier};
use crate::{Result, RuntimeError};

const MIB: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PoolKind {
    Texture,
    Mesh,
    Script,
    Instance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pressure {
    Normal = 0,
    Warn = 1,
    Critical = 2,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryBudget {
    /// Total managed working-set budget for decoded pools (not whole-process jetsam limit).
    pub managed_bytes: u64,
    pub texture_bytes: u64,
    pub mesh_bytes: u64,
    pub script_bytes: u64,
    pub instance_pool_bytes: u64,
    pub warn_permille: u16,
    pub critical_permille: u16,
    pub recover_permille: u16,
    pub min_good_windows: u16,
    pub warn_instances: u32,
    pub critical_instances: u32,
    pub recover_instances: u32,
}

impl MemoryBudget {
    pub fn for_device(device: &DeviceProfile) -> Self {
        let managed_mb = match device.tier {
            // 2 GB iOS devices face jetsam well below physical RAM; keep decoded pools small.
            DeviceTier::Legacy2Gb => 448u64,
            DeviceTier::Low3Gb => 768,
            DeviceTier::Mid4Gb => 1_280,
            DeviceTier::Modern => (u64::from(device.ram_mb) * 40 / 100).clamp(1_536, 3_584),
        };
        Self::from_managed_bytes(managed_mb * MIB)
    }

    pub fn from_managed_bytes(managed_bytes: u64) -> Self {
        Self {
            managed_bytes,
            texture_bytes: managed_bytes * 40 / 100,
            mesh_bytes: managed_bytes * 25 / 100,
            script_bytes: managed_bytes * 20 / 100,
            instance_pool_bytes: managed_bytes * 15 / 100,
            warn_permille: 700,
            critical_permille: 880,
            recover_permille: 550,
            min_good_windows: 45,
            warn_instances: 40_000,
            critical_instances: 80_000,
            recover_instances: 30_000,
        }
    }

    pub fn pool_limit(&self, kind: PoolKind) -> u64 {
        match kind {
            PoolKind::Texture => self.texture_bytes,
            PoolKind::Mesh => self.mesh_bytes,
            PoolKind::Script => self.script_bytes,
            PoolKind::Instance => self.instance_pool_bytes,
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.managed_bytes < 16 * MIB {
            return Err(RuntimeError::InvalidBudget(
                "managed_bytes too small".into(),
            ));
        }
        if !(0 < self.recover_permille
            && self.recover_permille < self.warn_permille
            && self.warn_permille < self.critical_permille
            && self.critical_permille <= 1_000)
        {
            return Err(RuntimeError::InvalidBudget(
                "expected 0 < recover < warn < critical <= 1000".into(),
            ));
        }
        if self.min_good_windows == 0
            || !(self.recover_instances < self.warn_instances
                && self.warn_instances < self.critical_instances)
        {
            return Err(RuntimeError::InvalidBudget(
                "invalid instance watermarks or min_good_windows".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolUsage {
    pub texture_bytes: u64,
    pub mesh_bytes: u64,
    pub script_bytes: u64,
    pub instance_bytes: u64,
}

impl PoolUsage {
    pub fn total(self) -> u64 {
        self.texture_bytes
            .saturating_add(self.mesh_bytes)
            .saturating_add(self.script_bytes)
            .saturating_add(self.instance_bytes)
    }

    pub fn get(self, kind: PoolKind) -> u64 {
        match kind {
            PoolKind::Texture => self.texture_bytes,
            PoolKind::Mesh => self.mesh_bytes,
            PoolKind::Script => self.script_bytes,
            PoolKind::Instance => self.instance_bytes,
        }
    }

    pub fn saturating_add(self, other: Self) -> Self {
        Self {
            texture_bytes: self.texture_bytes.saturating_add(other.texture_bytes),
            mesh_bytes: self.mesh_bytes.saturating_add(other.mesh_bytes),
            script_bytes: self.script_bytes.saturating_add(other.script_bytes),
            instance_bytes: self.instance_bytes.saturating_add(other.instance_bytes),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySample {
    pub pools: PoolUsage,
    pub instances: u32,
    /// Untracked allocations (UI surfaces, framebuffers) counted against total budget only.
    pub external_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GovernorDecision {
    pub previous: Pressure,
    pub pressure: Pressure,
    pub escalated: bool,
    pub recovered_one_step: bool,
    pub total_bytes: u64,
    pub usage_permille: u16,
    pub over_warn_pools: Vec<PoolKind>,
    pub over_critical_pools: Vec<PoolKind>,
    pub good_streak: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryGovernor {
    state: Pressure,
    good_streak: u16,
}

impl Default for MemoryGovernor {
    fn default() -> Self {
        Self {
            state: Pressure::Normal,
            good_streak: 0,
        }
    }
}

impl MemoryGovernor {
    pub fn pressure(&self) -> Pressure {
        self.state
    }

    pub fn good_streak(&self) -> u16 {
        self.good_streak
    }

    fn permille(used: u64, limit: u64) -> u16 {
        if limit == 0 {
            return 1_000;
        }
        let num = used.saturating_mul(1_000) / limit;
        num.min(1_000) as u16
    }

    pub fn update(&mut self, sample: MemorySample, budget: &MemoryBudget) -> GovernorDecision {
        let previous = self.state;
        let total = sample.pools.total().saturating_add(sample.external_bytes);
        let usage = Self::permille(total, budget.managed_bytes);
        let mut over_warn = Vec::new();
        let mut over_critical = Vec::new();
        let mut pools_healthy = true;
        for kind in [
            PoolKind::Texture,
            PoolKind::Mesh,
            PoolKind::Script,
            PoolKind::Instance,
        ] {
            let used = sample.pools.get(kind);
            let limit = budget.pool_limit(kind);
            let p = Self::permille(used, limit);
            if p >= budget.warn_permille {
                over_warn.push(kind);
            }
            if p >= budget.critical_permille {
                over_critical.push(kind);
            }
            if p >= budget.recover_permille {
                pools_healthy = false;
            }
        }

        let demand = if usage >= budget.critical_permille
            || !over_critical.is_empty()
            || sample.instances >= budget.critical_instances
        {
            Pressure::Critical
        } else if usage >= budget.warn_permille
            || !over_warn.is_empty()
            || sample.instances >= budget.warn_instances
        {
            Pressure::Warn
        } else {
            Pressure::Normal
        };

        let healthy = demand == Pressure::Normal
            && usage < budget.recover_permille
            && pools_healthy
            && sample.instances <= budget.recover_instances;

        let mut recovered = false;
        if demand > self.state {
            // Escalate immediately; jetsam does not wait for hysteresis.
            self.state = demand;
            self.good_streak = 0;
        } else if healthy {
            self.good_streak = self.good_streak.saturating_add(1);
            if self.good_streak >= budget.min_good_windows && self.state > Pressure::Normal {
                self.state = match self.state {
                    Pressure::Critical => Pressure::Warn,
                    Pressure::Warn | Pressure::Normal => Pressure::Normal,
                };
                recovered = true;
                self.good_streak = 0;
            }
        } else {
            self.good_streak = 0;
        }

        GovernorDecision {
            previous,
            pressure: self.state,
            escalated: self.state > previous,
            recovered_one_step: recovered,
            total_bytes: total,
            usage_permille: usage,
            over_warn_pools: over_warn,
            over_critical_pools: over_critical,
            good_streak: self.good_streak,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_splits_cover_managed_bytes_and_validate() {
        let b = MemoryBudget::for_device(&DeviceProfile::iphone_6s());
        b.validate().unwrap();
        assert_eq!(b.managed_bytes, 448 * MIB);
        let sum = b.texture_bytes + b.mesh_bytes + b.script_bytes + b.instance_pool_bytes;
        assert!(sum <= b.managed_bytes && b.managed_bytes - sum < 4);
        let mut bad = b.clone();
        bad.recover_permille = 750;
        assert!(bad.validate().is_err());
    }

    #[test]
    fn escalates_immediately_and_recovers_without_flapping() {
        let b = MemoryBudget::from_managed_bytes(100 * MIB);
        let mut gov = MemoryGovernor::default();
        let spike = MemorySample {
            pools: PoolUsage {
                texture_bytes: 90 * MIB,
                ..PoolUsage::default()
            },
            instances: 100,
            external_bytes: 0,
        };
        let d = gov.update(spike, &b);
        assert_eq!(d.pressure, Pressure::Critical);
        assert!(d.escalated);
        assert!(d.over_critical_pools.contains(&PoolKind::Texture));

        // Between recover (55%) and warn (70%) total is below warn, but governor
        // must NOT immediately drop state (no ping-pong around a single threshold).
        // 24 MiB of a 40 MiB texture pool = 600 permille: above pool recover (550)
        // but below pool warn (700), so it holds Critical without re-escalating.
        let mid = MemorySample {
            pools: PoolUsage {
                texture_bytes: 24 * MIB,
                ..PoolUsage::default()
            },
            ..MemorySample::default()
        };
        for _ in 0..200 {
            assert_eq!(gov.update(mid, &b).pressure, Pressure::Critical);
        }
        let low = MemorySample {
            pools: PoolUsage {
                texture_bytes: 20 * MIB,
                ..PoolUsage::default()
            },
            ..MemorySample::default()
        };
        for i in 1..=b.min_good_windows {
            let d = gov.update(low, &b);
            if i < b.min_good_windows {
                assert_eq!(d.pressure, Pressure::Critical);
            } else {
                assert_eq!(d.pressure, Pressure::Warn);
                assert!(d.recovered_one_step);
            }
        }
        // One new spike resets recovery streak.
        let _ = gov.update(mid, &b);
        for i in 1..=b.min_good_windows {
            let d = gov.update(low, &b);
            assert_eq!(d.recovered_one_step, i == b.min_good_windows);
        }
        assert_eq!(gov.pressure(), Pressure::Normal);
    }

    #[test]
    fn u64_max_usage_never_overflows() {
        let b = MemoryBudget::for_device(&DeviceProfile::iphone_6s());
        let mut gov = MemoryGovernor::default();
        let d = gov.update(
            MemorySample {
                pools: PoolUsage {
                    texture_bytes: u64::MAX,
                    mesh_bytes: u64::MAX,
                    script_bytes: u64::MAX,
                    instance_bytes: u64::MAX,
                },
                instances: u32::MAX,
                external_bytes: u64::MAX,
            },
            &b,
        );
        assert_eq!(d.total_bytes, u64::MAX);
        assert_eq!(d.usage_permille, 1_000);
        assert_eq!(d.pressure, Pressure::Critical);
    }
}
