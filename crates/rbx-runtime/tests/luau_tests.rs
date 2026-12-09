#![cfg(feature = "luau")]

use rbx_runtime::{DeviceProfile, LuauBudget, LuauRuntime, RuntimeError};

#[test]
fn runs_roblox_luau_dialect_and_safe_stdlib() {
    let legacy = LuauBudget::for_device(&DeviceProfile::iphone_6s());
    assert_eq!(legacy.max_memory_bytes, 12 * 1024 * 1024);
    let mut vm = LuauRuntime::new(LuauBudget::default()).unwrap();
    let out = vm
        .run_chunk(
            "dialect",
            r#"
            type Pair = { x: number, y: number }
            local p: Pair = { x = 1, y = 2 }
            p.x += 4
            p.x //= 2
            local acc = 0
            for i = 1, 6 do
                if i % 2 == 0 then continue end
                acc += i
            end
            local buf = buffer.create(4)
            buffer.writeu32(buf, 0, 0x12345678)
            local frozen = table.freeze({ ok = true })
            local h, s, v = Color3.fromRGB(255, 128, 0):ToHSV()
            local roundtrip = Color3.fromHSV(h, s, v):ToHex()
            return p.x + acc + if buffer.readu32(buf, 0) == 0x12345678 then 10 else 0, roundtrip, frozen.ok
            "#,
        )
        .unwrap();
    assert!(out.ok, "error={:?}", out.error);
    assert_eq!(out.returned.as_deref(), Some("21, \"ff8000\", true"));
}

#[test]
fn vector3_color3_and_cframe_match_roblox_conventions() {
    let mut vm = LuauRuntime::new(LuauBudget::default()).unwrap();
    let out = vm
        .run_chunk(
            "math_types",
            r#"
            local a = Vector3.new(1, 2, 3)
            local b = Vector3.new(4, 5, 6)
            assert(a:Dot(b) == 32)
            local c = a:Cross(b)
            assert(c:FuzzyEq(Vector3.new(-3, 6, -3)))
            assert((a + b):FuzzyEq(Vector3.new(5, 7, 9)))
            assert((a * 2):FuzzyEq(Vector3.new(2, 4, 6)))
            assert(Color3.fromRGB(255, 0, 128):ToHex() == "ff0080")
            assert(math.clamp(12, 0, 10) == 10)
            assert(math.lerp(0, 10, 0.25) == 2.5)

            local cf = CFrame.new(10, 0, -2) * CFrame.Angles(0.2, 0.7, -0.3)
            local p = Vector3.new(3, -1, 4)
            local w = cf:PointToWorldSpace(p)
            assert(cf:PointToObjectSpace(w):FuzzyEq(p, 1e-4))
            local id = cf * cf:Inverse()
            assert(id.Position.Magnitude < 1e-4)
            assert(math.abs(id.RightVector.X - 1) < 1e-4)
            local look = CFrame.lookAt(Vector3.new(0, 0, 5), Vector3.zero)
            assert(look.LookVector:FuzzyEq(Vector3.new(0, 0, -1), 1e-5))
            local mid = CFrame.new(0, 0, 0):Lerp(CFrame.new(10, 4, -2), 0.5)
            assert(mid.Position:FuzzyEq(Vector3.new(5, 2, -1), 1e-5))
            return "ok"
            "#,
        )
        .unwrap();
    assert!(out.ok, "error={:?}", out.error);
    assert_eq!(out.returned.as_deref(), Some("\"ok\""));
}

#[test]
fn task_cancel_prevents_delayed_callback_and_schedule_is_deterministic() {
    let run = || {
        let mut vm = LuauRuntime::new(LuauBudget::default()).unwrap();
        let out = vm
            .run_chunk(
                "tasks",
                r#"
                local doomed = task.delay(0.01, function() print("cancelled") end)
                task.cancel(doomed)
                task.delay(0.02, function() print("kept") end)
                task.spawn(function(x) print("spawn:" .. x) end, 7)
                return true
                "#,
            )
            .unwrap();
        assert!(out.ok, "{:?}", out.error);
        let s1 = vm.step_tasks(1.0 / 30.0).unwrap();
        let s2 = vm.step_tasks(1.0 / 30.0).unwrap();
        (out, s1, s2)
    };
    let (out, s1, s2) = run();
    assert_eq!(out.logs[0].text, "spawn:7");
    assert_eq!(s1.logs[0].text, "kept");
    assert!(s2.logs.is_empty());
    assert_eq!(s2.waiting, 0);
    assert_eq!(run(), (out, s1, s2));
}

#[test]
fn task_order_and_wait_duration_observable_through_print() {
    let mut vm = LuauRuntime::new(LuauBudget::default()).unwrap();
    let out = vm
        .run_chunk(
            "order",
            r#"
            local order = {}
            local function snap(tag) print(tag .. "=" .. table.concat(order, ">")) end
            task.spawn(function()
                table.insert(order, "A1")
                local w = task.wait(0.05)
                table.insert(order, "A2:" .. tostring(math.round(w * 1000)))
                snap("final")
            end)
            task.defer(function() table.insert(order, "D") end)
            task.delay(0.04, function() table.insert(order, "T") end)
            task.spawn(function() task.wait(); table.insert(order, "N") end)
            table.insert(order, "S")
            snap("start")
            task.defer(function() snap("after_defer") end)
            return true
            "#,
        )
        .unwrap();
    assert!(out.ok);
    assert_eq!(out.logs[0].text, "start=A1>S");
    let s1 = vm.step_tasks(0.02).unwrap();
    assert_eq!(
        s1.logs.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(),
        vec!["after_defer=A1>S>N>D"]
    );
    // t = 0.04: delay(0.04) fires; wait(0.05) is still suspended.
    let s2 = vm.step_tasks(0.02).unwrap();
    assert!(s2.logs.is_empty());
    assert_eq!(s2.waiting, 1);
    // t = 0.06: wait(0.05) resumes and observes ~50-60 ms waited.
    let s3 = vm.step_tasks(0.02).unwrap();
    assert_eq!(s3.logs.len(), 1);
    assert!(
        s3.logs[0].text.starts_with("final=A1>S>N>D>T>A2:"),
        "{:?}",
        s3.logs
    );
    assert_eq!(s3.waiting, 0);
}

#[test]
fn runaway_loop_is_interrupted_and_vm_recovers() {
    let mut vm = LuauRuntime::new(LuauBudget {
        max_instructions_per_call: 20_000,
        ..LuauBudget::default()
    })
    .unwrap();
    let out = vm.run_chunk("spin", "while true do end").unwrap();
    assert!(!out.ok);
    assert!(
        out.error
            .as_deref()
            .unwrap_or("")
            .contains("instruction budget"),
        "{:?}",
        out.error
    );
    let ok = vm.run_chunk("after", "return 40 + 2").unwrap();
    assert!(ok.ok);
    assert_eq!(ok.returned.as_deref(), Some("42"));

    // Runaway deferred task is contained by coroutine.resume + interrupt.
    let spawn = vm
        .run_chunk(
            "badtask",
            "task.defer(function() while true do end end); task.defer(function() print('alive') end); return true",
        )
        .unwrap();
    assert!(spawn.ok);
    let step = vm.step_tasks(1.0 / 30.0).unwrap();
    assert!(step.error_count >= 1);
    assert!(step.logs.iter().any(|l| l.text == "alive"));
    let after = vm.run_chunk("still_ok", "return 7").unwrap();
    assert_eq!(after.returned.as_deref(), Some("7"));
}

#[test]
fn memory_limit_stops_large_allocation_without_killing_process() {
    let mut vm = LuauRuntime::new(LuauBudget {
        max_memory_bytes: 4 * 1024 * 1024,
        max_instructions_per_call: 2_000_000,
        ..LuauBudget::default()
    })
    .unwrap();
    let out = vm
        .run_chunk(
            "oom",
            "local t = {} for i = 1, 500_000 do t[i] = string.rep('x', 64) .. i end return #t",
        )
        .unwrap();
    assert!(!out.ok, "expected memory or instruction guard");
    let err = out.error.unwrap_or_default().to_ascii_lowercase();
    assert!(
        err.contains("memory") || err.contains("instruction"),
        "{err}"
    );
    vm.reset().unwrap();
    assert_eq!(
        vm.run_chunk("fresh", "return 1 + 1")
            .unwrap()
            .returned
            .as_deref(),
        Some("2")
    );
}

#[test]
fn sandbox_blocks_dangerous_globals_and_global_mutation() {
    let mut vm = LuauRuntime::new(LuauBudget::default()).unwrap();
    let out = vm
        .run_chunk(
            "sandbox2",
            r#"
            local present = {}
            for _, k in ipairs({ "os", "io", "debug", "package", "require", "ffi", "loadstring", "getgenv" }) do
                if _G[k] ~= nil then table.insert(present, k) end
            end
            assert(#present == 0, "unexpected globals: " .. table.concat(present, ","))
            local ok = pcall(function() _G.polluted = true end)
            return ok, math.floor(3.7), bit32.band(0xff, 0x0f)
            "#,
        )
        .unwrap();
    assert!(out.ok, "{:?}", out.error);
    assert_eq!(out.returned.as_deref(), Some("false, 3, 15"));
}

#[test]
fn log_cap_source_cap_and_syntax_check_do_not_execute() {
    let mut vm = LuauRuntime::new(LuauBudget {
        max_log_entries: 4,
        max_log_bytes: 64,
        max_source_bytes: 128,
        ..LuauBudget::default()
    })
    .unwrap();
    let out = vm
        .run_chunk(
            "logs",
            "for i = 1, 50 do print('line-' .. i) end return true",
        )
        .unwrap();
    assert!(out.ok);
    assert!(out.logs.len() <= 4);
    assert!(out.logs_truncated);

    assert!(matches!(
        vm.run_chunk("big", &" ".repeat(200)),
        Err(RuntimeError::LuauBudget(_))
    ));

    // Syntax check compiles but never executes top-level print/error.
    let rep = vm
        .check_syntax(
            "side_effect",
            b"print('MUST_NOT_RUN')\nlocal x: number = 'bad type is runtime ok'\n",
        )
        .unwrap();
    assert!(rep.compiled);
    let step = vm.step_tasks(0.0).unwrap();
    assert!(step.logs.is_empty());
    assert!(vm.check_syntax("broken", b"local = =").is_err());
    assert!(vm
        .check_syntax("bad_bytecode", b"\x06\xff\xff\xff")
        .is_err());
}
