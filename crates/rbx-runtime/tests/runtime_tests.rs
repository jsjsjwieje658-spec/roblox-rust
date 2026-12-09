use rbx_runtime::{
    ClockConfig, DeviceProfile, FixedStepClock, GovernorTuning, LowSpecRuntime, MemorySample,
    PoolUsage, Pressure, QualityLevel, RunPhase,
};

#[test]
fn legacy_device_defaults_are_conservative() {
    for dev in [
        DeviceProfile::iphone_6s(),
        DeviceProfile::iphone_7(),
        DeviceProfile::ipad_air_2(),
        DeviceProfile::ipad_mini_4(),
    ] {
        let rt = LowSpecRuntime::new(dev).unwrap();
        let q = rt.quality();
        assert!(q.target_fps <= 30);
        assert!(!q.shadows);
        assert!(!q.post_fx);
        assert!(q.max_texture_dim <= 512);
        assert!(rt.budget().managed_bytes <= 448 * 1024 * 1024);
    }
}

#[test]
fn zero_dt_runs_deferred_but_not_simulation_phases() {
    let mut rt = LowSpecRuntime::new(DeviceProfile::iphone_6s()).unwrap();
    let r = rt
        .scheduler_mut()
        .spawn_in(RunPhase::RenderStepped)
        .unwrap();
    let s = rt.scheduler_mut().spawn_in(RunPhase::Stepped).unwrap();
    let d = rt.scheduler_mut().defer().unwrap();
    let out = rt.tick(0.0, MemorySample::default());
    let ran: Vec<_> = out.ran_tasks.iter().map(|t| t.id).collect();
    assert_eq!(ran, vec![r, d]);
    assert!(rt.scheduler().is_alive(s));
}

#[test]
fn clock_identity_holds_across_mixed_frame_durations() {
    let cfg = ClockConfig {
        step_hz: 30,
        max_frame_ms: 200,
        max_substeps: 3,
    };
    let mut c = FixedStepClock::new(cfg).unwrap();
    let inputs = [
        0u64,
        1,
        16_666_667,
        33_333_334,
        500_000_000,
        1_000,
        99_999_999,
        u64::MAX,
        5,
    ];
    for dt in inputs {
        let prev_acc = c.accumulator_ns();
        let s = c.advance_nanos(dt);
        let accepted = dt.min(cfg.max_frame_ns());
        assert_eq!(
            prev_acc + accepted,
            u64::from(s.substeps) * s.step_ns + s.dropped_ns + c.accumulator_ns()
        );
        assert!(s.substeps <= 3);
        assert!(c.accumulator_ns() < s.step_ns);
        assert!(s.alpha_permille < 1_000);
    }
}

#[test]
fn recovery_restores_quality_only_toward_device_ceiling() {
    let mut rt = LowSpecRuntime::new(DeviceProfile::iphone_6s())
        .unwrap()
        .with_tuning(GovernorTuning {
            degrade_cooldown_frames: 1,
            warn_frames_before_drop: 2,
        })
        .unwrap();
    let mut budget = rt.budget().clone();
    budget.min_good_windows = 3;
    // Use public budget clone values to construct controlled pressure samples.
    let hi = MemorySample {
        pools: PoolUsage {
            texture_bytes: budget.managed_bytes,
            ..PoolUsage::default()
        },
        ..MemorySample::default()
    };
    let _ = rt.tick(1.0 / 30.0, hi);
    assert_eq!(rt.quality().level, QualityLevel::UltraLow);

    for _ in 0..400 {
        let _ = rt.tick(1.0 / 30.0, MemorySample::default());
    }
    assert_eq!(rt.quality().level, QualityLevel::VeryLow);
    assert_eq!(
        rt.quality().level,
        rbx_runtime::baseline_ceiling(rt.device().tier)
    );
    assert!(matches!(
        LowSpecRuntime::new(DeviceProfile::iphone_6s())
            .unwrap()
            .tick(f64::NAN, MemorySample::default())
            .memory
            .pressure,
        Pressure::Normal
    ));
}
