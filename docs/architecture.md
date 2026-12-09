# Kiến trúc hệ thống

Tài liệu này mô tả ranh giới giữa **dữ liệu giải nén từ IPA Roblox iOS `2.748.1526`** và **mã Rust mới** trong workspace. Nguyên tắc xuyên suốt: dữ liệu gốc được giữ nguyên cây thư mục, không thực thi mã nhị phân gốc, không đánh đồng "đọc được dữ liệu" với "đã có engine Roblox".

## 1. Sơ đồ phân tầng

```text
MediaFire .7z (112,964,124 B)
   │  scripts/extract_7z_ipa.py (py7zr / 7z; chống traversal, symlink, cap 512 MiB, SHA-256)
   ▼
Roblox iOS 2.748.1526 .ipa (113,753,879 B — ZIP, 1,067 entries)
   │
   ├── crates/rbx-ipa  (#![forbid(unsafe_code)])
   │     • ZIP central-directory audit: SafeRelPath, symlink/FIFO/device, bomb ratio, caps
   │     • Info.plist + Mach-O thin/FAT (LC_BUILD_VERSION, LC_VERSION_MIN_IPHONEOS, cryptid)
   │     • Magic-first classify: DirectAsset / NeedsDecoder / EngineBound / NativeCode / Packaging
   │     • KTX1 & DDS header parser (kích thước GPU thật vs RGBA8 tương đương)
   │     • DataExportPlan + execute_export_plan: dry-run mặc định, CRC32 + BLAKE3 + size,
   │       canonical path, 0o644, sync_all; giữ nguyên đường dẫn tương đối gốc
   │
   ├── crates/rbx-place
   │     • GameDataBundle: đọc trực tiếp từ IPA hoặc thư mục RobloxLib.framework đã xuất
   │     • RBXM/RBXL v0 chunk scanner: raw / Zstd (28 b5 2f fd) / raw-LZ4 block; SSTR + PRNT
   │     • Raw PROP Source (0x01 String, 0x1C SharedString) — bù phần rbx_binary bỏ qua Source
   │     • DOM decode qua rbx_binary / rbx_xml bọc catch_unwind + PlaceLimits
   │     • ScriptInventory (phân biệt có Source / rỗng / bị lược Source), BytecodePolicy
   │     • ContentIndex: found / missing_local / requires_network / unsafe (không tải mạng ngầm)
   │     • plan_texture_upload: PVRTC / ETC1→ETC2 / ASTC / mip-drop / transcode BCn
   │     • LowSpecFitReport: heuristic tĩnh (KHÔNG phải FPS đo thật)
   │     • RoundtripReport: ghép cặp BFS theo phạm vi cha (xử lý anh em trùng tên),
   │       NaN & dung sai float/CFrame, Content↔ContentId, String↔BinaryString, Tags thứ tự
   │
   ├── crates/rbx-runtime
   │     • Pure core (no-default-features, check aarch64-apple-ios không cần SDK):
   │       DeviceProfile (hw.machine), QualitySettings 5 mức, MemoryBudget + MemoryGovernor,
   │       FixedStepClock số nguyên ns (clamp 250 ms, ≤4 substep), TaskScheduler theo generation
   │     • Feature `luau` (mlua 0.12 + Luau vendored C++): sandbox chỉ-đọc global,
   │       bỏ os/io/debug/package/require/dofile/loadfile, trần bộ nhớ + instruction mỗi resume,
   │       check_syntax (compile-only), TaskBridge coroutine do Rust điều phối,
   │       tập con Vector3 / Color3 / CFrame
   │
   └── crates/rbx-tool
         • CLI `rbx-tool`: devices / inspect-ipa / export-plan / export-data / audit-ipa /
           audit-place / luau-check / luau-run / simulate
         • C ABI v1 (`ffi.rs` + `ios/include/rbx_lowspec_core.h`) cho host Swift/ObjC
                │
                ▼
         ios/LowSpecCore/ (reference host scaffold — build trên macOS/Xcode)
           • RbxLowSpecCore.swift: RAII handle, Codable models, đọc cache không chạy lại tick
           • LowSpecMetalTextureUploader.swift: blit PVRTC/ETC2 native, từ chối phình RGBA8 ngầm
           • LowSpecFrameLoop.swift: MTKView 30 fps, thermal + memory warning → trần chất lượng
           • Shaders/LowSpecSprite.metal: shader Metal tự viết (KHÔNG dùng shaders_metal_ios.pack)
```

## 2. Cây thư mục dữ liệu được bảo toàn

`rbx-tool export-data` giữ đúng đường dẫn tương đối trong IPA. Với `--include-shaders`, bản xuất tại `extracted-data/` gồm **711 file / 84.830.111 B**:

```text
extracted-data/Payload/Roblox.app/
├── Info.plist
└── Frameworks/RobloxLib.framework/        <-- data_root cho GameDataBundle::from_exported_dir
    ├── Info.plist
    ├── content/                           # fonts, textures, sky, configs, avatar, models, guac...
    ├── ExtraContent/
    │   ├── models/                        # InExperience, UniversalApp, CrossExpVoiceDataModelPatch...
    │   ├── places/                        # Mobile.rbxl, Maquettes.rbxl, AbuseReportingTest.rbxl
    │   ├── LuaPackages/, textures/, translations/
    ├── ios/                               # textures, terrain, FastFlag compression dictionary
    ├── ssl/                               # cacert.pem
    └── shaders/shaders_metal_ios.pack     # giữ đúng vị trí khi --include-shaders; tag engine_bound
```

Bị loại khỏi export dữ liệu:
- **9 file Mach-O (`NativeCode`, 129.218.896 B)**: `Roblox`, `RobloxLib`, `Persona2`, Backtrace... Không bao giờ được coi là dữ liệu Rust hay nạp vào runtime mới.
- **10 file `Packaging`**: `_CodeSignature/*`, `embedded.mobileprovision` (nếu có), và `META-INF/com.apple.ZipMetadata.plist` của trình đóng gói lại.
- Mặc định còn giữ ngoài export: `shaders_metal_ios.pack` (`EngineBound`, chỉ thêm khi `--include-shaders`), nib/storyboard/`.car`/tài liệu/JS profiler của app gốc (`--include-app-ui`), và tài nguyên chưa phân loại (`Unclassified`, chủ yếu App Intents `.lzfse` của iOS, Persona2, HTML trợ giúp).

Trong bản IPA đầu vào có **209 entry thư mục zero-byte** bị công cụ repack gắn UNIX mode `S_IFREG|0755`. `rbx-ipa` chỉ chấp nhận `S_IFREG` khi entry có tên kết thúc `/` (thư mục) và phát cảnh báo tường minh; symlink, FIFO, socket, device vẫn bị từ chối.

## 3. Ngân sách & vòng đời runtime cho máy 2 GB (A8X / A9)

- **DeviceProfile**: `iPhone8,1` (6s) / `iPhone8,4` (SE1) → `iphone_6s`; `iPad5,3`/`iPad5,4` → `ipad_air_2`; tầng `legacy2_gb`, 2 nhân CPU, mục tiêu 30 fps, hệ số suy giảm nhiệt giả định 750‰ (A9) / 800‰ (A8X).
- **MemoryBudget (Legacy2Gb)**: tổng ngân sách pool quản lý **448 MiB** (469.762.048 B) — KHÔNG phải trần Jetsam toàn tiến trình:
  - Texture 40% = 187.904.819 B (~179,2 MiB)
  - Mesh 25% = 117.440.512 B (112 MiB)
  - Script 20% = 93.952.409 B (~89,6 MiB)
  - Instance pool 15% = 70.464.307 B (~67,2 MiB)
  - Ngưỡng áp lực: cảnh báo 700‰, tới hạn 880‰, phục hồi 550‰; hysteresis `warn_frames_before_drop = 30`, `degrade_cooldown_frames = 15`, `min_good_windows = 45`.
- **QualitySettings** cho `legacy2_gb` khởi đầu ở `very_low`: `render_scale_permille = 700`, `max_texture_dim = 512`, `max_uncompressed_rgba_dim = 128`, tắt shadow & post-FX, ≤1 đèn động, ≤96 particle, tầm nhìn 384 studs, `mesh_lod_bias = 2`, `task_drain_budget = 96`. Khi áp lực tới hạn kéo dài sẽ hạ xuống `ultra_low` (render scale 550‰, texture ≤256, RGBA ≤64, 0 đèn động, ≤48 particle, tầm nhìn 256).
- **FixedStepClock**: dùng số nguyên `u64` nano-giây, clamp delta tối đa 250 ms, tối đa 4 substep/khung, trả `alpha_permille` cho nội suy render, đếm rõ `clamped_ns`/`dropped_ns` thay vì "spiral of death".
- **TaskScheduler**: handle `(slot, generation)` chống use-after-recycle khi slot được tái sử dụng; hàng đợi theo pha (`render_stepped`, `stepped`, `heartbeat`, `deferred`) và hàng đợi hẹn giờ `BTreeMap` với ngân sách drain mỗi substep.

## 4. Hợp đồng C ABI v1

Header chuẩn: `ios/include/rbx_lowspec_core.h` (biên dịch sạch C11 & C++17 với `-Wall -Wextra -Wpedantic -Werror`).

- **Handle**: `uint64_t` lẻ, khác 0, **không phải con tr**. Handle không tồn tại, sai loại (ví dụ đưa engine handle vào hàm Luau) hoặc đã destroy đều trả `RBX_INVALID_HANDLE (3)`.
- **Trần bảng handle**: `rbx_max_handle_count() == 4096`; khi đầy, hàm tạo trả `RBX_LIMIT_EXCEEDED (4)` và ghi lỗi toàn cục. `rbx_live_handle_count()` phục vụ kiểm tra rò rỉ handle phía host.
- **Panic**: mọi entry point bọc `catch_unwind`; lỗi Rust không unwind qua biên C.
- **`rbx_pool_sample_t`**: `repr(C)` 48 byte, align 8 (`texture_bytes`, `mesh_bytes`, `script_bytes`, `instance_bytes`, `instances: u32`, `_reserved: u32`, `external_bytes`).
- **Hai loại hàm trả JSON/UTF-8**:
  1. **Pure query** (`rbx_describe_device`, `rbx_texture_plan`, `rbx_handle_last_json`, `rbx_*last_error`): gọi `(NULL, 0, &need)` lấy độ dài (không tính NUL), cấp phát `need + 1`, gọi lại lần hai. Nếu `cap < need + 1` trả `RBX_BUFFER_TOO_SMALL` và ghi `out[0] = '\0'` khi `cap > 0`.
  2. **Stateful** (`rbx_engine_tick`, `rbx_luau_run_chunk`, `rbx_luau_step`): mỗi lần gọi **chỉ thực thi đúng một lần**, cache JSON (≤1 MiB) trên handle rồi mới copy ra buffer. Host gọi stateful với `(NULL, 0, &need)` rồi đọc bằng `rbx_handle_last_json` (idempotent) — tuyệt đối không gọi lại stateful chỉ để lấy buffer lớn hơn, nếu không đồng hồ mô phỏng sẽ nhảy hai lần. `rbx_luau_reset` xóa cache.
- **Lỗi script Luau**: trả `RBX_OK` ở tầng transport với `ChunkOutcome.ok == false` và thông điệp trong `error`; lỗi giới hạn VM/transport trả mã `RbxStatus` tương ứng kèm `rbx_last_error`.

## 5. Ranh giới an toàn

- Không có đường dẫn mạng ngầm: `ContentIndex` chỉ phân loại URI (`rbxassetid://`, `http(s)://` → `requires_network`), không tự tải.
- Mọi đọc file từ thư mục xuất đều qua `SafeRelPath` + `canonicalize` và kiểm tra nằm trong `canon_root`, kèm trần byte trước khi đọc.
- `WeakDom::from_data` có thể panic trên dữ liệu lạ → bọc `catch_unwind` và chuyển thành `PlaceError`.
- `rbx_binary 3.0.1` không serialize `*.Source` (`DoesNotSerialize`), nên roundtrip so cấu trúc DOM bỏ qua `Source`/`UniqueId`, còn `Source` được kiểm riêng qua bộ đọc raw `PROP`/`SSTR` không thực thi mã.
- Thuộc tính số chứa NaN/±Inf (thật sự tồn tại trong `Ring.rbxm`: inertia NaN) được đếm trong `non_finite_numeric_properties` và cảnh báo phải làm sạch trước physics/render; bộ so sánh roundtrip coi NaN↔NaN là bảo toàn bit-semantics chứ không che giấu cảnh báo.
