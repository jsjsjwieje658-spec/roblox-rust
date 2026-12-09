use proptest::prelude::*;
use rbx_runtime::{
    baseline_ceiling, ClockConfig, DeviceProfile, FixedStepClock, LowSpecRuntime, MemoryBudget,
    MemoryGovernor, MemorySample, PoolUsage, QualitySettings, RunPhase, SchedulerConfig,
    TaskScheduler,
};

proptest! {
    #![proptest_config(ProptestConfig::with_cases(250))]

    #[test]
    fn clock_invariants_for_arbitrary_nanoseconds(
        hz in 15u16..=120,
        max_ms in 20u32..=500,
        max_sub in 1u8..=8,
        dts in proptest::collection::vec(any::<u64>(), 1..64),
    ) {
        let cfg = ClockConfig { step_hz: hz, max_frame_ms: max_ms, max_substeps: max_sub };
        let mut c = FixedStepClock::new(cfg).unwrap();
        let mut prev_sim = 0u64;
        for dt in dts {
            let prev_acc = c.accumulator_ns();
            let s = c.advance_nanos(dt);
            let accepted = dt.min(cfg.max_frame_ns());
            prop_assert_eq!(prev_acc + accepted, u64::from(s.substeps) * s.step_ns + s.dropped_ns + c.accumulator_ns());
            prop_assert!(s.substeps <= max_sub);
            prop_assert!(c.accumulator_ns() < s.step_ns);
            prop_assert!(s.alpha_permille < 1_000);
            prop_assert!(s.sim_time_ns >= prev_sim);
            prev_sim = s.sim_time_ns;
        }
    }

    #[test]
    fn float_clock_never_panics_on_ieee754_edge_cases(dt in any::<f64>()) {
        let mut c = FixedStepClock::new(ClockConfig::for_fps(30)).unwrap();
        let s = c.advance_seconds(dt);
        prop_assert!(s.substeps <= 4);
        prop_assert!(s.alpha_permille < 1_000);
        prop_assert!(c.accumulator_ns() < c.config().step_ns());
    }

    #[test]
    fn quality_transitions_stay_ordered_and_within_device_caps(
        start in 0u8..5,
        steps in proptest::collection::vec(any::<bool>(), 0..20),
    ) {
        let dev = DeviceProfile::iphone_6s();
        let ceil = baseline_ceiling(dev.tier);
        let mut q = QualitySettings::at_level(rbx_runtime::QualityLevel::from_rank(start).min(ceil), &dev);
        for down in steps {
            let prev = q.level;
            if down {
                if let Some(n) = q.degrade(&dev) {
                    prop_assert!(n.level < prev);
                    q = n;
                } else {
                    prop_assert_eq!(prev.rank(), 0);
                }
            } else if let Some(n) = q.upgrade(&dev) {
                prop_assert!(n.level > prev);
                prop_assert!(n.level <= ceil);
                q = n;
            } else {
                prop_assert_eq!(prev, ceil);
            }
            prop_assert!(q.validate_against(&dev).is_ok());
        }
    }

    #[test]
    fn memory_governor_never_exceeds_critical_or_flaps(
        totals in proptest::collection::vec(0u64..(300 * 1024 * 1024), 1..80),
        tex_ratio in 0u16..=1_500,
    ) {
        let dev = DeviceProfile::iphone_6s();
        let b = MemoryBudget::for_device(&dev);
        let mut g = MemoryGovernor::default();
        let mut since_change = u32::MAX;
        for t in totals {
            let tex = b.texture_bytes * u64::from(tex_ratio) / 1_000;
            let pool_sum = tex.min(t);
            let d = g.update(MemorySample {
                pools: PoolUsage { texture_bytes: pool_sum, ..PoolUsage::default() },
                instances: 1_000,
                external_bytes: t.saturating_sub(pool_sum),
            }, &b);
            prop_assert!(d.usage_permille <= 1_000);
            if d.pressure < d.previous {
                // Recovery steps down at most one level after sustained healthy frames.
                prop_assert_eq!(d.pressure as u8 + 1, d.previous as u8);
                prop_assert!(since_change >= u32::from(b.min_good_windows));
                since_change = 0;
            } else if d.pressure > d.previous {
                since_change = 0;
            } else {
                since_change = since_change.saturating_add(1);
            }
        }
    }

    #[test]
    fn scheduler_cancel_and_reuse_never_revives_stale_ids(
        cancels in proptest::collection::vec((0usize..64, any::<bool>()), 1..64),
        delays in proptest::collection::vec(0u64..100, 1..32),
    ) {
        let mut s = TaskScheduler::new(SchedulerConfig { max_live_tasks: 256, default_drain_budget: 16 }).unwrap();
        let mut ids = Vec::new();
        for (i, d) in delays.into_iter().enumerate() {
            let id = match i % 3 {
                0 => s.delay(d).unwrap(),
                1 => s.defer().unwrap(),
                _ => s.spawn_in(RunPhase::Stepped).unwrap(),
            };
            ids.push(id);
        }
        for &(idx, cancel) in &cancels {
            let id = ids[idx % ids.len()];
            if cancel {
                let was = s.is_alive(id);
                prop_assert_eq!(s.cancel(id), was);
                prop_assert!(!s.is_alive(id));
            }
            let fresh = s.spawn_in(RunPhase::Heartbeat).unwrap();
            if fresh.slot == id.slot {
                prop_assert_ne!(fresh.generation, id.generation);
            }
        }
        s.advance_sim_time(200);
        s.compact();
        for phase in RunPhase::ALL {
            let r = s.drain(phase, 1_000);
            prop_assert!(!r.budget_exhausted);
            prop_assert!(r.ran.len() <= ids.len() + cancels.len());
        }
        prop_assert_eq!(s.live_count(), 0);
    }

    #[test]
    fn full_runtime_trace_is_deterministic(
        dts in proptest::collection::vec(any::<f64>(), 1..24),
    ) {
        let run = || {
            let mut rt = LowSpecRuntime::new(DeviceProfile::from_ios_machine("iPhone8,4")).unwrap();
            rt.scheduler_mut().defer().unwrap();
            rt.scheduler_mut().delay(20_000_000).unwrap();
            let mut out = Vec::new();
            for &dt in &dts {
                out.push(rt.tick(dt, MemorySample::default()));
            }
            out
        };
        prop_assert_eq!(run(), run());
    }
}
