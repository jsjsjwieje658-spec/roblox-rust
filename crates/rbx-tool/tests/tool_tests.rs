use std::ffi::CString;
use std::io::Write;

use rbx_tool::cli::run_cli;
use rbx_tool::ffi::*;
use serde_json::Value;

/// Execute a stateful FFI call once (NULL probe caches result on handle), then verify
/// tiny-buffer and full-buffer reads through the idempotent `rbx_handle_last_json`.
fn fetch_handle_json(
    handle: u64,
    f: impl FnOnce(*mut u8, usize, *mut usize) -> RbxStatus,
) -> (RbxStatus, Value) {
    let mut need = 0usize;
    let st = f(std::ptr::null_mut(), 0, &mut need);
    assert_eq!(st, RbxStatus::Ok);
    assert!(need > 0);

    let mut tiny = vec![0xAAu8; 4];
    let mut need2 = 0usize;
    assert_eq!(
        unsafe { rbx_handle_last_json(handle, tiny.as_mut_ptr(), tiny.len(), &mut need2) },
        RbxStatus::BufferTooSmall
    );
    assert_eq!(need2, need);
    assert_eq!(tiny[0], 0);

    let mut buf = vec![0u8; need + 8];
    let mut got = 0usize;
    assert_eq!(
        unsafe { rbx_handle_last_json(handle, buf.as_mut_ptr(), buf.len(), &mut got) },
        RbxStatus::Ok
    );
    assert_eq!(
        got, need,
        "cached JSON must be identical without re-execution"
    );
    assert_eq!(buf[need], 0);
    (st, serde_json::from_slice(&buf[..need]).unwrap())
}

fn fetch_json(f: impl Fn(*mut u8, usize, *mut usize) -> RbxStatus) -> (RbxStatus, Value) {
    let mut need = 0usize;
    let probe = f(std::ptr::null_mut(), 0, &mut need);
    assert_eq!(probe, RbxStatus::Ok);
    assert!(need > 0);

    let mut tiny = vec![0xAAu8; 4];
    let mut need2 = 0usize;
    if need + 1 > tiny.len() {
        assert_eq!(
            f(tiny.as_mut_ptr(), tiny.len(), &mut need2),
            RbxStatus::BufferTooSmall
        );
        assert_eq!(need2, need);
        assert_eq!(tiny[0], 0);
    }

    let mut buf = vec![0u8; need + 8];
    let mut got = 0usize;
    let st = f(buf.as_mut_ptr(), buf.len(), &mut got);
    assert_eq!(st, RbxStatus::Ok);
    assert_eq!(got, need);
    assert_eq!(buf[need], 0);
    let text = std::str::from_utf8(&buf[..need]).unwrap();
    (st, serde_json::from_str(text).unwrap())
}

#[test]
fn ffi_struct_layout_matches_c_header() {
    assert_eq!(std::mem::size_of::<RbxPoolSample>(), 48);
    assert_eq!(std::mem::align_of::<RbxPoolSample>(), 8);
    assert_eq!(rbx_abi_version(), 1);
}

#[test]
fn device_description_and_engine_lifecycle_via_two_call_buffers() {
    let m = CString::new("iPhone8,4").unwrap();
    let (_, v) = fetch_json(|out, cap, req| unsafe {
        rbx_describe_device(m.as_ptr().cast(), out, cap, req)
    });
    assert_eq!(v["device"]["ram_mb"], 2048);
    assert_eq!(v["quality"]["target_fps"], 30);
    assert_eq!(v["quality"]["shadows"], false);

    assert_eq!(rbx_max_handle_count(), RBX_MAX_HANDLES);
    let before = rbx_live_handle_count();
    let mut h = 0u64;
    let cfg = br#"{"machine":"iPad5,3"}"#;
    assert_eq!(
        unsafe { rbx_engine_create(cfg.as_ptr(), cfg.len(), &mut h) },
        RbxStatus::Ok
    );
    assert_ne!(h, 0);
    assert_eq!(rbx_live_handle_count(), before + 1);

    let sample = RbxPoolSample {
        texture_bytes: 24 * 1024 * 1024,
        mesh_bytes: 16 * 1024 * 1024,
        script_bytes: 8 * 1024 * 1024,
        instance_bytes: 8 * 1024 * 1024,
        instances: 2_000,
        _reserved: 0,
        external_bytes: 16 * 1024 * 1024,
    };
    let (_, tick) = fetch_handle_json(h, |out, cap, req| unsafe {
        rbx_engine_tick(h, 1.0 / 30.0, sample, out, cap, req)
    });
    assert_eq!(tick["frame"]["substeps"], 1);
    assert_eq!(tick["quality_after"]["level"], "very_low");

    // Invalid dt sets per-handle error without poisoning later calls.
    let mut dummy = [0u8; 8];
    let mut req = 0usize;
    assert_eq!(
        unsafe { rbx_engine_tick(h, f64::NAN, sample, dummy.as_mut_ptr(), 8, &mut req) },
        RbxStatus::InvalidArgument
    );
    let (_, err) = fetch_string(|out, cap, req| unsafe { rbx_last_error(h, out, cap, req) });
    assert!(err.contains("dt_seconds"));

    // Host thermal/memory ceiling: set_quality caches the exact QualitySettings applied,
    // while an out-of-range rank leaves both state and cached JSON untouched.
    assert_eq!(rbx_engine_set_quality(h, 0), RbxStatus::Ok);
    let (_, q) = fetch_json(|out, cap, req| unsafe { rbx_handle_last_json(h, out, cap, req) });
    assert_eq!(q["level"], "ultra_low");
    assert_eq!(q["render_scale_permille"], 550);
    assert_eq!(q["max_texture_dim"], 256);
    assert_eq!(rbx_engine_set_quality(h, 9), RbxStatus::InvalidArgument);
    let (_, q_after_reject) =
        fetch_json(|out, cap, req| unsafe { rbx_handle_last_json(h, out, cap, req) });
    assert_eq!(q_after_reject, q);
    assert_eq!(rbx_engine_set_quality(h, 1), RbxStatus::Ok);
    let (_, q_restored) =
        fetch_json(|out, cap, req| unsafe { rbx_handle_last_json(h, out, cap, req) });
    assert_eq!(q_restored["level"], "very_low");

    // Wrong handle kind & double-destroy are rejected deterministically.
    assert_eq!(rbx_luau_destroy(h), RbxStatus::InvalidHandle);
    assert_eq!(rbx_engine_destroy(h), RbxStatus::Ok);
    assert_eq!(rbx_engine_destroy(h), RbxStatus::InvalidHandle);
    assert_eq!(rbx_live_handle_count(), before);
    assert_eq!(rbx_engine_set_quality(h, 0), RbxStatus::InvalidHandle);
}

fn fetch_string(f: impl Fn(*mut u8, usize, *mut usize) -> RbxStatus) -> (RbxStatus, String) {
    let mut need = 0usize;
    assert_eq!(f(std::ptr::null_mut(), 0, &mut need), RbxStatus::Ok);
    let mut buf = vec![0u8; need + 1];
    let mut got = 0;
    let st = f(buf.as_mut_ptr(), buf.len(), &mut got);
    (st, String::from_utf8(buf[..got].to_vec()).unwrap())
}

#[test]
fn ffi_null_and_garbage_inputs_return_status_not_ub() {
    let mut h = 0u64;
    assert_eq!(
        unsafe { rbx_engine_create(std::ptr::null(), 0, std::ptr::null_mut()) },
        RbxStatus::InvalidArgument
    );
    let bad = b"{not json";
    assert_eq!(
        unsafe { rbx_engine_create(bad.as_ptr(), bad.len(), &mut h) },
        RbxStatus::InvalidArgument
    );
    let too_big = vec![b' '; 70 * 1024];
    assert_eq!(
        unsafe { rbx_engine_create(too_big.as_ptr(), too_big.len(), &mut h) },
        RbxStatus::LimitExceeded
    );
    assert_eq!(
        unsafe {
            rbx_engine_tick(
                0xDEAD_BEEF,
                0.016,
                RbxPoolSample::default(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
            )
        },
        RbxStatus::InvalidHandle
    );
}

#[test]
fn luau_ffi_sandbox_budget_and_coroutine_isolation() {
    let mut h = 0u64;
    assert_eq!(
        unsafe { rbx_luau_create(std::ptr::null(), 0, &mut h) },
        RbxStatus::Ok
    );
    let name = CString::new("boot").unwrap();
    let src = br#"
        assert(os == nil and io == nil and require == nil)
        local v = Vector3.new(3, 4, 0)
        task.defer(function() print("deferred:" .. v.Magnitude) end)
        return v.X + v.Y
    "#;
    let (_, out) = fetch_handle_json(h, |out, cap, req| unsafe {
        rbx_luau_run_chunk(
            h,
            name.as_ptr().cast(),
            src.as_ptr(),
            src.len(),
            out,
            cap,
            req,
        )
    });
    assert_eq!(out["ok"], true);
    assert_eq!(out["returned"], "7");

    let (_, step) = fetch_handle_json(h, |out, cap, req| unsafe {
        rbx_luau_step(h, 1.0 / 30.0, out, cap, req)
    });
    assert_eq!(step["logs"][0]["text"], "deferred:5");
    assert_eq!(step["waiting"], 0);

    // Syntax error is contained in ChunkOutcome (not a crash).
    let bad = b"local = =";
    let (_, out2) = fetch_handle_json(h, |out, cap, req| unsafe {
        rbx_luau_run_chunk(h, std::ptr::null(), bad.as_ptr(), bad.len(), out, cap, req)
    });
    assert_eq!(out2["ok"], false);
    assert!(out2["error"].as_str().unwrap().len() > 3);

    // Non-UTF8 source is rejected as InvalidArgument before touching the VM.
    let non_utf8 = [0xffu8, 0xfe, 0x00];
    assert_eq!(
        unsafe {
            rbx_luau_run_chunk(
                h,
                std::ptr::null(),
                non_utf8.as_ptr(),
                non_utf8.len(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
            )
        },
        RbxStatus::InvalidArgument
    );
    assert_eq!(rbx_luau_reset(h), RbxStatus::Ok);
    assert_eq!(rbx_engine_destroy(h), RbxStatus::InvalidHandle);
    assert_eq!(rbx_luau_destroy(h), RbxStatus::Ok);
    assert_eq!(rbx_luau_destroy(h), RbxStatus::InvalidHandle);
}

#[test]
fn texture_plan_ffi_handles_ktx1_and_rejects_non_textures() {
    let mut h = 0u64;
    assert_eq!(
        unsafe { rbx_engine_create(std::ptr::null(), 0, &mut h) },
        RbxStatus::Ok
    );
    // Minimal KTX1 header: 64x64 RGBA8, 7 mips.
    let mut ktx = Vec::new();
    ktx.extend_from_slice(&[
        0xAB, b'K', b'T', b'X', b' ', b'1', b'1', 0xBB, b'\r', b'\n', 0x1A, b'\n',
    ]);
    ktx.extend_from_slice(&0x0403_0201u32.to_le_bytes());
    ktx.extend_from_slice(&0x1401u32.to_le_bytes()); // glType UNSIGNED_BYTE
    ktx.extend_from_slice(&1u32.to_le_bytes());
    ktx.extend_from_slice(&0x1908u32.to_le_bytes()); // glFormat RGBA
    ktx.extend_from_slice(&0x8058u32.to_le_bytes()); // glInternalFormat RGBA8
    ktx.extend_from_slice(&0x1908u32.to_le_bytes());
    ktx.extend_from_slice(&64u32.to_le_bytes());
    ktx.extend_from_slice(&64u32.to_le_bytes());
    ktx.extend_from_slice(&0u32.to_le_bytes());
    ktx.extend_from_slice(&1u32.to_le_bytes());
    ktx.extend_from_slice(&1u32.to_le_bytes());
    ktx.extend_from_slice(&7u32.to_le_bytes());
    ktx.extend_from_slice(&0u32.to_le_bytes());

    let (_, plan) = fetch_json(|out, cap, req| unsafe {
        rbx_texture_plan(h, ktx.as_ptr(), ktx.len(), 22_000, out, cap, req)
    });
    assert_eq!(plan["target_max_dim"], 64);
    assert_eq!(plan["metal_pixel_format"], "rgba8Unorm");

    assert_eq!(
        unsafe {
            rbx_texture_plan(
                h,
                b"PNG!".as_ptr(),
                4,
                100,
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
            )
        },
        RbxStatus::DecodeError
    );
    assert_eq!(rbx_engine_destroy(h), RbxStatus::Ok);
}

#[test]
fn cli_export_defaults_to_dry_run_and_luau_run_is_sandboxed() {
    let tmp = tempfile::tempdir().unwrap();
    let lua = tmp.path().join("ok.luau");
    std::fs::write(
        &lua,
        "task.defer(function() print('hi') end)\nreturn Vector3.new(1,2,3):Dot(Vector3.one)\n",
    )
    .unwrap();
    let out = run_cli([
        "luau-run".into(),
        lua.display().to_string(),
        "--steps".into(),
        "2".into(),
    ])
    .unwrap();
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["chunk"]["returned"], "6");
    assert_eq!(v["steps"][0]["logs"][0]["text"], "hi");

    // Build a tiny valid IPA and verify export-data without --dry-run=false writes nothing.
    let ipa = tmp.path().join("mini.ipa");
    let mut z = zip::ZipWriter::new(std::fs::File::create(&ipa).unwrap());
    let opt = zip::write::SimpleFileOptions::default();
    z.start_file("Payload/A.app/Info.plist", opt).unwrap();
    z.write_all(b"<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>CFBundleShortVersionString</key><string>1.0</string></dict></plist>").unwrap();
    z.start_file(
        "Payload/A.app/Frameworks/RobloxLib.framework/content/fonts/f.ttf",
        opt,
    )
    .unwrap();
    z.write_all(b"\x00\x01\x00\x00fake-font").unwrap();
    z.finish().unwrap();

    let dest = tmp.path().join("exported");
    let out = run_cli([
        "export-data".into(),
        ipa.display().to_string(),
        dest.display().to_string(),
    ])
    .unwrap();
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["dry_run"], true);
    assert!(v["files_verified"].as_u64().unwrap() >= 1);
    assert!(!dest.exists(), "dry run must not create destination");

    let out2 = run_cli([
        "export-data".into(),
        ipa.display().to_string(),
        dest.display().to_string(),
        "--dry-run=false".into(),
    ])
    .unwrap();
    let v2: Value = serde_json::from_str(&out2).unwrap();
    assert_eq!(v2["dry_run"], false);
    assert!(v2["files_written"].as_u64().unwrap() >= 1);
    assert!(dest
        .join("Payload/A.app/Frameworks/RobloxLib.framework/content/fonts/f.ttf")
        .is_file());
}

#[test]
fn cli_export_flags_control_shaders_models_and_dry_run_consistently() {
    let tmp = tempfile::tempdir().unwrap();
    let ipa = tmp.path().join("policy.ipa");
    let mut z = zip::ZipWriter::new(std::fs::File::create(&ipa).unwrap());
    let opt = zip::write::SimpleFileOptions::default();
    z.start_file("Payload/A.app/Info.plist", opt).unwrap();
    z.write_all(b"<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>CFBundleShortVersionString</key><string>1.0</string></dict></plist>").unwrap();
    z.start_file(
        "Payload/A.app/Frameworks/RobloxLib.framework/shaders/shaders_metal_ios.pack",
        opt,
    )
    .unwrap();
    z.write_all(b"RBXS\x00\x00\x00\x00opaque").unwrap();
    z.start_file(
        "Payload/A.app/Frameworks/RobloxLib.framework/ExtraContent/models/M.rbxm",
        opt,
    )
    .unwrap();
    z.write_all(b"<roblox!\x89\xff\r\n\x1a\n\x00\x00\x00\x00\x00\x00")
        .unwrap();
    z.finish().unwrap();

    let base: Value =
        serde_json::from_str(&run_cli(["export-plan".into(), ipa.display().to_string()]).unwrap())
            .unwrap();
    let kinds = |v: &Value| -> Vec<String> {
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|i| i["kind"].as_str().map(str::to_owned))
            .collect()
    };
    assert!(!kinds(&base).iter().any(|k| k == "shader_pack"));
    assert!(kinds(&base).iter().any(|k| k == "model_binary"));

    let with_shaders: Value = serde_json::from_str(
        &run_cli([
            "export-plan".into(),
            ipa.display().to_string(),
            "--include-shaders".into(),
            "--exclude-models".into(),
        ])
        .unwrap(),
    )
    .unwrap();
    assert!(kinds(&with_shaders).iter().any(|k| k == "shader_pack"));
    assert!(!kinds(&with_shaders).iter().any(|k| k == "model_binary"));
    let shader_item = with_shaders["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["kind"] == "shader_pack")
        .unwrap();
    assert_eq!(shader_item["reuse"], "engine_bound");

    let dest = tmp.path().join("out");
    let outcome: Value = serde_json::from_str(
        &run_cli([
            "export-data".into(),
            ipa.display().to_string(),
            dest.display().to_string(),
            "--dry-run=false".into(),
            "--include-shaders".into(),
            "--exclude-models".into(),
        ])
        .unwrap(),
    )
    .unwrap();
    assert_eq!(outcome["dry_run"], false);
    assert!(dest
        .join("Payload/A.app/Frameworks/RobloxLib.framework/shaders/shaders_metal_ios.pack")
        .is_file());
    assert!(!dest
        .join("Payload/A.app/Frameworks/RobloxLib.framework/ExtraContent/models/M.rbxm")
        .exists());
}
