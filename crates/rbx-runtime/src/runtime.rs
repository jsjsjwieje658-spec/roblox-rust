use serde::{Deserialize, Serialize};

use crate::clock::{ClockConfig, FixedStepClock, FrameStep};
use crate::device::DeviceProfile;
use crate::memory::{GovernorDecision, MemoryBudget, MemoryGovernor, MemorySample, Pressure};
use crate::quality::{baseline_ceiling, QualityLevel, QualitySettings};
use crate::scheduler::{RunPhase, SchedulerConfig, TaskId, TaskScheduler};
use crate::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GovernorTuning {
    /// Minimum frames between quality drops during sustained pressure.
    pub degrade_cooldown_frames: u16,
    /// Consecutive Warn frames before dropping one quality level.
    pub warn_frames_before_drop: u16,
}

impl Default for GovernorTuning {
    fn default() -> Self {
        Self {
            degrade_cooldown_frames: 15,
            warn_frames_before_drop: 30,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskRun {
    pub id: TaskId,
    pub phase: RunPhase,
    pub substep: u8,
    pub sim_time_ns: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QualityChange {
    pub from: QualityLevel,
    pub to: QualityLevel,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TickOutcome {
    pub frame: FrameStep,
    pub memory: GovernorDecision,
    pub quality_before: QualitySettings,
    pub quality_after: QualitySettings,
    pub quality_change: Option<QualityChange>,
    pub ran_tasks: Vec<TaskRun>,
    pub tasks_deferred_by_budget: usize,
    pub live_tasks: usize,
}

#[derive(Debug, Clone)]
pub struct LowSpecRuntime {
    device: DeviceProfile,
    quality: QualitySettings,
    budget: MemoryBudget,
    memory_governor: MemoryGovernor,
    tuning: GovernorTuning,
    clock: FixedStepClock,
    scheduler: TaskScheduler,
    warn_streak: u16,
    cooldown_remaining: u16,
}

impl LowSpecRuntime {
    pub fn new(device: DeviceProfile) -> Result<Self> {
        device.validate()?;
        let quality = QualitySettings::for_device(&device);
        quality.validate_against(&device)?;
        let budget = MemoryBudget::for_device(&device);
        budget.validate()?;
        let clock = FixedStepClock::new(ClockConfig::for_fps(quality.target_fps))?;
        Ok(Self {
            device,
            quality,
            budget,
            memory_governor: MemoryGovernor::default(),
            tuning: GovernorTuning::default(),
            clock,
            scheduler: TaskScheduler::new(SchedulerConfig::default())?,
            warn_streak: 0,
            cooldown_remaining: 0,
        })
    }

    pub fn with_tuning(mut self, tuning: GovernorTuning) -> Result<Self> {
        if tuning.degrade_cooldown_frames == 0 || tuning.warn_frames_before_drop == 0 {
            return Err(crate::RuntimeError::InvalidBudget(
                "GovernorTuning values must be >= 1".into(),
            ));
        }
        self.tuning = tuning;
        Ok(self)
    }

    pub fn device(&self) -> &DeviceProfile {
        &self.device
    }

    pub fn quality(&self) -> &QualitySettings {
        &self.quality
    }

    pub fn budget(&self) -> &MemoryBudget {
        &self.budget
    }

    pub fn clock(&self) -> &FixedStepClock {
        &self.clock
    }

    pub fn scheduler(&self) -> &TaskScheduler {
        &self.scheduler
    }

    pub fn scheduler_mut(&mut self) -> &mut TaskScheduler {
        &mut self.scheduler
    }

    pub fn set_quality_level(&mut self, level: QualityLevel) {
        self.quality = QualitySettings::at_level(level, &self.device);
        self.warn_streak = 0;
        self.cooldown_remaining = self.tuning.degrade_cooldown_frames;
    }

    fn update_quality(&mut self, decision: &GovernorDecision) -> Option<QualityChange> {
        if self.cooldown_remaining > 0 {
            self.cooldown_remaining -= 1;
        }
        let before = self.quality.level;
        match decision.pressure {
            Pressure::Critical => {
                self.warn_streak = 0;
                if self.cooldown_remaining == 0 {
                    if let Some(next) = self.quality.degrade(&self.device) {
                        self.quality = next;
                        self.cooldown_remaining = self.tuning.degrade_cooldown_frames;
                        return Some(QualityChange {
                            from: before,
                            to: self.quality.level,
                            reason: format!(
                                "critical memory pressure ({}‰ of managed budget; pools over critical: {:?})",
                                decision.usage_permille, decision.over_critical_pools
                            ),
                        });
                    }
                }
            }
            Pressure::Warn => {
                self.warn_streak = self.warn_streak.saturating_add(1);
                if self.warn_streak >= self.tuning.warn_frames_before_drop
                    && self.cooldown_remaining == 0
                {
                    if let Some(next) = self.quality.degrade(&self.device) {
                        self.quality = next;
                        self.warn_streak = 0;
                        self.cooldown_remaining = self.tuning.degrade_cooldown_frames;
                        return Some(QualityChange {
                            from: before,
                            to: self.quality.level,
                            reason: format!(
                                "sustained warning pressure for {} frames",
                                self.tuning.warn_frames_before_drop
                            ),
                        });
                    }
                }
            }
            Pressure::Normal => {
                self.warn_streak = 0;
                if decision.recovered_one_step && self.cooldown_remaining == 0 {
                    let ceiling = baseline_ceiling(self.device.tier);
                    if self.quality.level < ceiling {
                        if let Some(next) = self.quality.upgrade(&self.device) {
                            self.quality = next;
                            self.cooldown_remaining = self.tuning.degrade_cooldown_frames;
                            return Some(QualityChange {
                                from: before,
                                to: self.quality.level,
                                reason: "sustained healthy memory window; restoring one step toward device ceiling"
                                    .into(),
                            });
                        }
                    }
                }
            }
        }
        None
    }

    pub fn tick(&mut self, dt_seconds: f64, sample: MemorySample) -> TickOutcome {
        let quality_before = self.quality.clone();
        let frame = self.clock.advance_seconds(dt_seconds);
        let decision = self.memory_governor.update(sample, &self.budget);
        let change = self.update_quality(&decision);
        let per_phase_budget = self.quality.task_drain_budget;
        let mut ran_tasks = Vec::new();
        let mut deferred_by_budget = 0usize;

        // Phase order mirrors a frame: RenderStepped -> [Stepped -> Heartbeat]*N -> Deferred.
        let r = self
            .scheduler
            .drain(RunPhase::RenderStepped, per_phase_budget);
        deferred_by_budget += r.remaining;
        for id in r.ran {
            ran_tasks.push(TaskRun {
                id,
                phase: RunPhase::RenderStepped,
                substep: 0,
                sim_time_ns: self.scheduler.sim_time_ns(),
            });
        }

        for sub in 0..frame.substeps {
            let t = self.scheduler.sim_time_ns().saturating_add(frame.step_ns);
            self.scheduler.advance_sim_time(t);
            for phase in [RunPhase::Stepped, RunPhase::Heartbeat] {
                let d = self.scheduler.drain(phase, per_phase_budget);
                deferred_by_budget += d.remaining;
                for id in d.ran {
                    ran_tasks.push(TaskRun {
                        id,
                        phase,
                        substep: sub + 1,
                        sim_time_ns: self.scheduler.sim_time_ns(),
                    });
                }
            }
        }

        let def = self.scheduler.drain(RunPhase::Deferred, per_phase_budget);
        deferred_by_budget += def.remaining;
        for id in def.ran {
            ran_tasks.push(TaskRun {
                id,
                phase: RunPhase::Deferred,
                substep: frame.substeps,
                sim_time_ns: self.scheduler.sim_time_ns(),
            });
        }
        if decision.pressure != Pressure::Normal {
            // Reclaim cancelled queue entries under pressure so stale IDs never accumulate.
            self.scheduler.compact();
        }

        TickOutcome {
            frame,
            memory: decision,
            quality_before,
            quality_after: self.quality.clone(),
            quality_change: change,
            ran_tasks,
            tasks_deferred_by_budget: deferred_by_budget,
            live_tasks: self.scheduler.live_count(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::PoolUsage;

    #[test]
    fn end_to_end_tick_is_deterministic_and_phase_ordered() {
        let build = || {
            let mut rt = LowSpecRuntime::new(DeviceProfile::iphone_6s()).unwrap();
            let r = rt
                .scheduler_mut()
                .spawn_in(RunPhase::RenderStepped)
                .unwrap();
            let s = rt.scheduler_mut().spawn_in(RunPhase::Stepped).unwrap();
            let h = rt.scheduler_mut().spawn_in(RunPhase::Heartbeat).unwrap();
            let d = rt.scheduler_mut().defer().unwrap();
            (rt, [r, s, h, d])
        };
        let (mut a, ids_a) = build();
        let (mut b, ids_b) = build();
        assert_eq!(ids_a, ids_b);
        let out_a = a.tick(1.0 / 30.0, MemorySample::default());
        let out_b = b.tick(1.0 / 30.0, MemorySample::default());
        assert_eq!(out_a, out_b);
        let phases: Vec<_> = out_a.ran_tasks.iter().map(|t| t.phase).collect();
        assert_eq!(
            phases,
            vec![
                RunPhase::RenderStepped,
                RunPhase::Stepped,
                RunPhase::Heartbeat,
                RunPhase::Deferred
            ]
        );
    }

    #[test]
    fn sustained_critical_pressure_degrades_with_cooldown_not_all_at_once() {
        let mut rt = LowSpecRuntime::new(DeviceProfile::modern_ios())
            .unwrap()
            .with_tuning(GovernorTuning {
                degrade_cooldown_frames: 10,
                warn_frames_before_drop: 5,
            })
            .unwrap();
        let b = rt.budget();
        let sample = MemorySample {
            pools: PoolUsage {
                texture_bytes: b.managed_bytes,
                ..PoolUsage::default()
            },
            ..MemorySample::default()
        };
        let o1 = rt.tick(1.0 / 60.0, sample);
        assert_eq!(
            o1.quality_change.as_ref().map(|c| (c.from, c.to)),
            Some((QualityLevel::High, QualityLevel::Medium))
        );
        for _ in 0..9 {
            assert!(rt.tick(1.0 / 60.0, sample).quality_change.is_none());
        }
        let o2 = rt.tick(1.0 / 60.0, sample);
        assert_eq!(o2.quality_after.level, QualityLevel::Low);
        assert!(o2.quality_after.validate_against(rt.device()).is_ok());
    }
}
