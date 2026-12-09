use serde::{Deserialize, Serialize};

use crate::{Result, RuntimeError};

pub const NANOS_PER_SEC: u64 = 1_000_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClockConfig {
    pub step_hz: u16,
    pub max_frame_ms: u32,
    pub max_substeps: u8,
}

impl ClockConfig {
    pub fn for_fps(fps: u16) -> Self {
        Self {
            step_hz: fps.clamp(20, 60),
            max_frame_ms: 250,
            max_substeps: 4,
        }
    }

    pub fn step_ns(self) -> u64 {
        NANOS_PER_SEC / u64::from(self.step_hz.max(1))
    }

    pub fn max_frame_ns(self) -> u64 {
        u64::from(self.max_frame_ms) * 1_000_000
    }

    pub fn validate(self) -> Result<Self> {
        if !(15..=120).contains(&self.step_hz)
            || !(20..=2_000).contains(&self.max_frame_ms)
            || !(1..=16).contains(&self.max_substeps)
        {
            return Err(RuntimeError::InvalidClock(format!("{self:?}")));
        }
        Ok(self)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameStep {
    pub frame_index: u64,
    pub accepted_dt_ns: u64,
    pub substeps: u8,
    pub step_ns: u64,
    pub sim_dt_ns: u64,
    pub sim_time_ns: u64,
    pub alpha_permille: u16,
    pub clamped_ns: u64,
    pub dropped_ns: u64,
    pub invalid_input: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FixedStepClock {
    config: ClockConfig,
    accumulator_ns: u64,
    sim_time_ns: u64,
    frame_index: u64,
    dropped_ns_total: u64,
    clamped_ns_total: u64,
    invalid_inputs_total: u64,
}

impl FixedStepClock {
    pub fn new(config: ClockConfig) -> Result<Self> {
        let config = config.validate()?;
        Ok(Self {
            config,
            accumulator_ns: 0,
            sim_time_ns: 0,
            frame_index: 0,
            dropped_ns_total: 0,
            clamped_ns_total: 0,
            invalid_inputs_total: 0,
        })
    }

    pub fn config(&self) -> ClockConfig {
        self.config
    }

    pub fn sim_time_ns(&self) -> u64 {
        self.sim_time_ns
    }

    pub fn accumulator_ns(&self) -> u64 {
        self.accumulator_ns
    }

    pub fn dropped_ns_total(&self) -> u64 {
        self.dropped_ns_total
    }

    pub fn clamped_ns_total(&self) -> u64 {
        self.clamped_ns_total
    }

    pub fn invalid_inputs_total(&self) -> u64 {
        self.invalid_inputs_total
    }

    /// Float entry point for host frame callbacks. NaN/inf/negative inputs are
    /// rejected as zero-length frames rather than poisoning simulation time.
    pub fn advance_seconds(&mut self, dt_seconds: f64) -> FrameStep {
        if !dt_seconds.is_finite() || dt_seconds <= 0.0 {
            self.invalid_inputs_total += u64::from(
                dt_seconds.is_nan() || dt_seconds.is_sign_negative() || dt_seconds.is_infinite(),
            );
            return self.advance_nanos(0);
        }
        let max_ns = self.config.max_frame_ns();
        // Saturate before casting so huge finite values (e.g. 1e300) never wrap.
        let raw_ns = if dt_seconds >= (max_ns as f64 / NANOS_PER_SEC as f64) {
            max_ns
        } else {
            (dt_seconds * NANOS_PER_SEC as f64).round() as u64
        };
        let mut step = self.advance_nanos(raw_ns);
        if dt_seconds > (max_ns as f64 / NANOS_PER_SEC as f64) {
            let excess_secs = dt_seconds - (max_ns as f64 / NANOS_PER_SEC as f64);
            let extra = if excess_secs >= u64::MAX as f64 / NANOS_PER_SEC as f64 {
                u64::MAX.saturating_sub(step.clamped_ns)
            } else {
                (excess_secs * NANOS_PER_SEC as f64) as u64
            };
            step.clamped_ns = step.clamped_ns.saturating_add(extra);
            self.clamped_ns_total = self.clamped_ns_total.saturating_add(extra);
        }
        step
    }

    /// Exact integer step. Conservation identity:
    /// `prev_acc + accepted == substeps*step_ns + dropped_ns + new_acc`.
    pub fn advance_nanos(&mut self, raw_dt_ns: u64) -> FrameStep {
        let max_ns = self.config.max_frame_ns();
        let accepted = raw_dt_ns.min(max_ns);
        let clamped = raw_dt_ns - accepted;
        let step_ns = self.config.step_ns();
        let prev_acc = self.accumulator_ns;
        // prev_acc < step_ns and accepted <= max_frame_ms (<= 2s), so this cannot overflow u64.
        let mut acc = prev_acc.saturating_add(accepted);
        let wanted = acc / step_ns;
        let max_steps = u64::from(self.config.max_substeps);
        let run_steps = wanted.min(max_steps);
        acc -= run_steps * step_ns;
        let dropped = if acc >= step_ns {
            let d = (acc / step_ns) * step_ns;
            acc %= step_ns;
            d
        } else {
            0
        };
        let sim_dt = run_steps * step_ns;
        self.accumulator_ns = acc;
        self.sim_time_ns = self.sim_time_ns.saturating_add(sim_dt);
        self.frame_index = self.frame_index.saturating_add(1);
        self.dropped_ns_total = self.dropped_ns_total.saturating_add(dropped);
        self.clamped_ns_total = self.clamped_ns_total.saturating_add(clamped);

        debug_assert_eq!(
            prev_acc + accepted,
            run_steps * step_ns + dropped + acc,
            "clock conservation violated"
        );

        FrameStep {
            frame_index: self.frame_index,
            accepted_dt_ns: accepted,
            substeps: run_steps as u8,
            step_ns,
            sim_dt_ns: sim_dt,
            sim_time_ns: self.sim_time_ns,
            alpha_permille: ((acc.saturating_mul(1_000)) / step_ns).min(999) as u16,
            clamped_ns: clamped,
            dropped_ns: dropped,
            invalid_input: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thirty_hz_steps_and_stall_protection() {
        let mut c = FixedStepClock::new(ClockConfig::for_fps(30)).unwrap();
        let step_ns = c.config().step_ns();
        let a = c.advance_nanos(step_ns);
        assert_eq!(a.substeps, 1);
        assert_eq!(a.alpha_permille, 0);
        let half = c.advance_nanos(step_ns / 2);
        assert_eq!(half.substeps, 0);
        assert_eq!(half.alpha_permille, 499);
        let b = c.advance_nanos(step_ns - step_ns / 2);
        assert_eq!(b.substeps, 1);

        // 10 second debugger/OS stall is clamped to 250 ms and substeps capped at 4.
        let stall = c.advance_seconds(10.0);
        assert!(stall.substeps <= 4);
        assert!(stall.clamped_ns >= 9_750_000_000);
        assert!(stall.alpha_permille < 1_000);
        assert!(c.accumulator_ns() < step_ns);
    }

    #[test]
    fn invalid_float_inputs_do_not_poison_clock() {
        let mut c = FixedStepClock::new(ClockConfig::for_fps(30)).unwrap();
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0, -0.5] {
            let s = c.advance_seconds(bad);
            assert_eq!(s.substeps, 0);
            assert_eq!(s.sim_time_ns, 0);
        }
        assert_eq!(c.invalid_inputs_total(), 5);
        let huge = c.advance_seconds(1e300);
        assert!(huge.substeps <= 4);
        assert!(c.sim_time_ns() < NANOS_PER_SEC);
    }
}
