# Báo cáo kiểm thử & cổng chất lượng

Ngày chạy: **2026-12-09** trên sandbox Linux x86_64 (Rust `1.100.1`, MSRV khai báo `1.88`; GCC/`cc` 14.2.0). Log đầy đủ lưu tại `reports/verify-all.log` và tóm tắt môi trường tại `reports/toolchain-and-gates.txt`.

> Yêu cầu "không bị lỗi chức năng nào" được tiếp cận bằng kiểm thử nghiêm ngặt + đối chiếu dữ liệu thật + fail-closed tại ranh giới chưa hỗ trợ. Không có bộ test nào chứng minh được tuyệt đối 0 lỗi cho mọi đầu vào, và phần engine độc quyền thiếu trong IPA không thể kiểm chứng tương thích từ gói dữ liệu này (xem `limitations-and-legal.md`).

## 1. Ma trận cổng đã chạy

| Cổng | Lệnh / công cụ | Kết quả đo thực tế |
|---|---|---|
| Định dạng | `cargo fmt --all -- --check` | **PASS** |
| Lint nghiêm ngặt | `cargo clippy -j 2 --workspace --all-targets -- -D warnings` | **PASS (0 warning)** |
| Unit + integration + property mặc định | `cargo test -j 2 --workspace` | **89 passed / 2 ignored / 0 failed** (~34 s kể cả clean build trên ext4; chạy lại nóng ~1–2 s) |
| Lõi thuần Rust không Luau | `cargo test -j 2 -p rbx-runtime --no-default-features` | **25 passed / 0 failed** |
| Header C/C++ độc lập | `cc -std=c11` & `c++ -std=c++17` `-Wall -Wextra -Wpedantic -Werror -fsyntax-only` | **PASS cả C11 & C++17** |
| Consumer C thật ↔ staticlib | `scripts/test_c_abi_host.sh`: `cargo rustc -p rbx-tool --lib --crate-type staticlib` + `cc ... scripts/ffi_smoke.c librbx_tool.a -lstdc++ ...` | **`ffi_smoke: ALL C ABI v1 checks passed`** |
| Bộ giải nén `.7z` an toàn | `python3 -m unittest discover -s scripts -p 'test_*.py'` | **3 test PASS** + chạy thật trên `archive.7z` → IPA SHA-256 khớp `9867fecf…` |
| Cross-check iOS thuần Rust | `RUSTFLAGS="" cargo check -p rbx-runtime --no-default-features --target aarch64-apple-ios` | **PASS (1,50 s)**, không cần Apple SDK |
| Tích hợp IPA thật | `RBX_TEST_IPA=... cargo test -p rbx-place --test place_tests real_ipa -- --ignored` | **PASS (4,40 s)** — 31 model, 2 XML, 50.755 instance, 44.781 script |
| Tích hợp cây thư mục đã xuất | `RBX_TEST_EXPORTED_DIR=.../RobloxLib.framework ... real_exported_tree -- --ignored` | **PASS (4,63 s)** — giữ đủ `content/`, `ExtraContent/`, `ios/`, `ssl/`; 31/31 model load từ đĩa; chặn `../Info.plist` |
| Audit IPA thật SE1 / 6s | `rbx-tool audit-ipa <ipa> --machine iPhone8,4 --max-compile 2000 --out-dir reports` | **PASS (~14,5 s)**, ghi đủ 5 file `reports/*.json` |
| Audit IPA thật iPad Air 2 | `rbx-tool audit-ipa <ipa> --machine iPad5,3 --max-compile 2000` | **PASS (~14 s)** → `reports/devices/audit-summary-ipad-air-2.json` |
| Chạy toàn bộ một lệnh | `scripts/verify_all.sh` (kèm `RBX_TEST_IPA` & `RBX_TEST_EXPORTED_DIR`) | **`verify_all: PASS` (exit 0) trong 43,3 s** |

### Vì sao `rbx-ipa` / `rbx-place` chưa `cargo check --target aarch64-apple-ios` trên Linux?

`rbx-runtime --no-default-features` thuần Rust nên check iOS thành công không cần SDK. Với `rbx-ipa` và `rbx-place`, build script của `blake3 v1.8.9` gọi `cc-rs` cho phần SIMD C; `rbx-place` còn có `zstd-sys`, và `rbx-tool` biên dịch Luau C++ vendored qua `mlua`. Trên Linux không có Apple toolchain nên `cc-rs` dừng tường minh tại `ToolNotFound: "clang"` / `"xcrun"` (`SDKROOT = None`). `scripts/build_ios.sh` truyền `clang`/`ar` từ `xcrun --sdk iphoneos`, `-isysroot` và `-miphoneos-version-min` cho đúng từng target trên macOS.

## 2. Phân rã 89 test mặc định + 2 test dữ liệu thật

| Crate | Unit (`src/`) | Integration (`tests/`) | Property (`proptest`) | Tổng mặc định | Env-gated (`#[ignore]`, đã chạy riêng & PASS) |
|---|---:|---:|---:|---:|---:|
| `rbx-ipa` | 11 | 8 (`ipa_tests`) | 4 × 300 ca = 1.200 ca | 23 | — |
| `rbx-place` | 14 | 3 (`place_tests`) | 4 × 250 ca = 1.000 ca | 21 | `real_ipa`, `real_exported_tree` |
| `rbx-runtime` | 17 | 8 (`luau_tests`) + 4 (`runtime_tests`) | 6 × 250 ca = 1.500 ca | 35 | — |
| `rbx-tool` | 3 (gồm trần bảng handle) | 7 (`tool_tests`) | — | 10 | — |
| **Tổng** | **45** | **30** | **14 property / 3.700 ca sinh ngẫu nhiên có seed** | **89** | **2** |

Ngoài ra còn **1 chương trình C11** (`scripts/ffi_smoke.c`) kiểm tra trực tiếp qua linker C và **3 test Python** cho `extract_7z_ipa.py`.

## 3. Các nhóm hành vi chức năng được phủ

### `rbx-ipa`
- `SafeRelPath`: chống `..`, đường dẫn tuyệt đối, dấu `\`, ký tự điều khiển, NUL, segment rỗng.
- Kiểm tra cả central directory lẫn local header: phát hiện path bị vá lệch giữa hai vùng, symlink (`S_IFLNK`), FIFO, kích thước giải nén vượt cap, tổng dung lượng vượt cap, tỉ lệ nén bom, số entry vượt cap.
- Chấp nhận có cảnh báo quirk `S_IFREG|0755` trên 209 thư mục `name/` của IPA repack nhưng vẫn từ chối FIFO/device/symlink.
- Mach-O thin 32/64 LE/BE + FAT BE/LE, nhiều slice, arm64/arm64e, `LC_BUILD_VERSION` & `LC_VERSION_MIN_IPHONEOS`, `LC_ENCRYPTION_INFO(_64)`, `PIE`, load command cắt cụt.
- `Info.plist` XML & binary, `MinimumOSVersion`, device family iPhone/iPad, `UIRequiredDeviceCapabilities`.
- KTX1 & DDS (DXT1/3/5, DX10 BCn/R8/RG8, raw8/16/32, cubemap, array, mip chain): tổng byte GPU khớp công thức block, chống tràn số, cap kích thước.
- Export: dry-run không tạo thư mục; từ chối ghi đè khi không cho phép; kiểm CRC32 + BLAKE3 + size; `--exclude-models` loại cả model `NeedsDecoder` lẫn `EngineBound`; `--include-shaders` giữ `shaders/shaders_metal_ios.pack` với tag `engine_bound`; `META-INF/` xếp `Packaging`.

### `rbx-place`
- Chunk raw / Zstd / raw-LZ4, trần giải nén từng chunk & tổng ngân sách, `SSTR` cap, header/trailer hỏng.
- Khôi phục raw `Source` qua `PROP 0x01` & `SSTR 0x1C`, phân loại `empty` / `plain_luau` / `luau_bytecode_like` / `non_utf8_text`, `BytecodePolicy` mặc định từ chối thực thi bytecode.
- Đếm riêng `with_source_property` / `without_source_property` và cảnh báo gói CoreScript bị lược nguồn.
- `ContentIndex`: phân biệt cục bộ / thiếu / cần mạng / URI không an toàn.
- `GameDataBundle` từ IPA, thư mục xuất trên đĩa và bộ nhớ; chặn thoát thư mục gốc qua `canonicalize`.
- `plan_texture_upload`: PVRTC2/4 min-block (`(lw/8).max(2)`...), ETC1→ETC2 (kể cả sRGB), ASTC cho thiết bị hỗ trợ, fallback PVRTC khi không ASTC, BCn không được coi là native trên iOS, mip-drop & ước tính byte tiết kiệm.
- `LowSpecFitReport`: ngân sách tĩnh instance/part/light/particle/GUI/constraint/script/asset; luôn gắn disclaimer không phải FPS đo thật.
- `RoundtripReport`: anh em trùng tên dưới các cha khác nhau, NaN trong `Vector3` inertia, `CFrame` xoay (sai số lượng tử/ma trận), `Content`↔`ContentId`, `String`↔`BinaryString`, `Tags` đảo thứ tự, thống kê tách `missing_properties` khỏi lệch giá trị.

### `rbx-runtime`
- `DeviceProfile::from_ios_machine` cho các dòng iPhone/iPad cũ/mới và fallback bảo thủ khi gặp ID lạ; validate cấu hình.
- `QualitySettings`: bất biến thứ tự 5 mức (`ultra_low` < `very_low` < `low` < `medium` < `high`), trần theo `baseline_ceiling(tier)`, `texture_policy`.
- `MemoryBudget` + `MemoryGovernor`: chia pool không tràn, ngưỡng 550/700/880‰, hysteresis hạ/nâng chất lượng, `saturating_add`, tính `external_bytes` vào tổng nhưng không gán nhầm vào pool con.
- `FixedStepClock`: số nguyên ns, chống NaN/Inf/âm, clamp 250 ms, ≤4 substep, tính `alpha_permille`, bất biến bảo toàn thời gian (`accepted`, `sim`, `clamped`, `dropped`).
- `TaskScheduler`: cancel task bằng handle cũ sau khi slot tái dùng không hủy nhầm task mới; hẹn giờ theo `sim_time_ns`; giới hạn drain.
- `LuauRuntime` (feature `luau`): compile-only syntax check; chặn `os`/`io`/`debug`/`package`/`require`/`dofile`/`loadfile`; global read-only; vòng lặp vô hạn bị cắt bằng instruction ceiling; trần bộ nhớ; giới hạn số dòng/byte log (`logs_truncated`); `task.spawn/defer/delay/wait` resume qua cầu nối Rust với ngân sách mới mỗi lượt; `Vector3`/`Color3`/`CFrame` cơ bản; `reset` dọn coroutine & cache.

### `rbx-tool` & C ABI v1
- CLI end-to-end: `devices`, `inspect-ipa`, `export-plan`, `export-data` (mặc định dry-run, idempotent khi chạy lại vào cùng thư mục), `audit-ipa`, `audit-place`, `luau-check`, `luau-run`, `simulate`.
- FFI: layout 48 B của `RbxPoolSample`, probe NULL + buffer nhỏ + buffer đủ, stateful tick/run_chunk/step chỉ chạy một lần rồi đọc idempotent qua `rbx_handle_last_json` (đã xác minh `sim_time_ns` không đổi khi đọc lại cache từ C).
- Handle lẻ khác 0; handle `0`, handle rác, handle đã destroy, handle sai loại đều trả `RBX_INVALID_HANDLE`; `rbx_max_handle_count() == 4096`, `rbx_live_handle_count()` tăng/giảm đúng vòng đời; đầy bảng trả `RBX_LIMIT_EXCEEDED` và phục hồi sau khi destroy.
- Lỗi script Luau (`return os.time()`) trả transport `RBX_OK` với `"ok":false`; `reset` xóa cache JSON.

## 4. Lỗi thật đã phát hiện và sửa trong quá trình kiểm thử

1. **FFI `rbx_max_handle_count()` trả sai ngữ nghĩa & bảng handle không có trần**: test C thật phát hiện hàm trả `m.len()` (0 lúc khởi động) thay vì sức chứa tối đa. Đã sửa thành trần `4096`, thêm `rbx_live_handle_count()`, chặn cấp handle khi đầy bằng `RBX_LIMIT_EXCEEDED` và thêm test phục hồi sau destroy.
2. **Gọi probe hai lần làm chạy lặp tick/chunk**: sửa bằng cache `last_json` ≤1 MiB trên từng handle + `rbx_handle_last_json`.
3. **Repacker ZIP gắn `S_IFREG|0755` cho 209 thư mục**: kiểm tra chặt quá mức ban đầu làm audit IPA thật thất bại tại `META-INF/`; sửa chỉ nới cho `f.is_dir()` zero-byte kèm cảnh báo, vẫn từ chối loại file đặc biệt.
4. **Bộ so sánh roundtrip ban đầu báo fail giả**: do đếm cả root tổng hợp, ghép tên xuyên cha, NaN != NaN, sai số góc `CFrame`, `Content` vs `ContentId`, thứ tự `Tags`. Sau khi sửa bộ so sánh và tách `missing_properties`, kết quả thật là binary 31/31 pass, còn 6 fail XML đều là thuộc tính bị upstream `rbx_xml` lược (771 key), 0 lệch giá trị.
5. **Giả định RBXM chỉ dùng LZ4**: gói `ExtraContent` lớn thực tế dùng Zstd frame → thêm nhận diện `28 b5 2f fd`; và tách đúng `no_source_property` thay vì kết luận nhầm SSTR hỏng.
6. **Công thức texture**: sửa min-block PVRTC2, kiểu `u64` cho `div_ceil`, ánh xạ ETC1 sRGB → `etc2_rgb8_srgb`.

## 5. Kết quả đối chiếu dữ liệu thật (tóm tắt)

- Export mặc định: **710 file / 66.833.661 B**; dry-run xác minh **710/710**. Bản giữ cả shader pack tại `extracted-data/`: **711 file / 84.830.111 B**, ghi & xác minh **711/711** (`reports/export-preserved-tree.json`, manifest băm `reports/export-preserved-tree-plan.json`).
- Models: **31/31** parse thành công; **50.755 instance**; **44.781 script** (23 có `Source`, 44.758 không có `Source`).
- Luau compile-only: **19/19** trong model + **2/2** `.lua` độc lập = **21/21 pass**.
- Binary roundtrip: **31/31 pass**, 50.755 instance khớp, 388.751 thuộc tính so sánh, **0 lệch giá trị / 0 thiếu**.
- XML roundtrip: **24 pass / 6 fail / 1 skip (>10k)**, **771 thuộc tính bị `rbx_xml` lược**, **0 lệch giá trị**.
- `LowSpecFitReport` (heuristic tĩnh trên SE1): **28 `fits`**, **1 `tight`** (`Maquettes.rbxl`: 1 đèn động chạm ngân sách), **2 `exceeds_budget`** (`Mobile.rbxl`: 8 đèn động > 1 và 20 particle emitter > 16; `InExperience.rbxm`: 41.210 instance > 25.000 — thực chất là gói UI/CoreScript chứ không phải thế giới 3D).
- Mô phỏng 900 khung trên SE1 (`reports/devices/simulate-se1-900-frames.json`): khi tải tổng chạm 1000‰ ngân sách quản lý, governor hạ `very_low → ultra_low` tại `sim_time_ns = 33.333.333`; 900 khung ở 30 Hz cho `sim_time_ns = 29.999.999.700` (900 × 33.333.333 ns — làm tròn số nguyên ns xác định).

## 6. Những gì bộ test KHÔNG chứng minh được

- Chưa biên dịch/link/ký `.ipa` hoặc chạy Swift/Metal scaffold vì sandbox không có macOS, Xcode, iOS SDK, `codesign`, provisioning profile hay Simulator.
- Chưa có số FPS, p95/p99 frame time, mức tiêu thụ năng lượng, nhiệt độ bền (sustained thermal), footprint RAM thật hay Jetsam trên iPhone 6s / SE1 / iPad Air 2 vật lý.
- Chưa chứng minh tương thích hành vi với renderer, vật lý, replication/server protocol, đăng nhập/IAP, anti-cheat, âm thanh/voice hay DataModel API đầy đủ của Roblox — các hệ thống này không nằm trong dữ liệu IPA dưới dạng mã nguồn.
- `blake3`, `zstd-sys` và Luau C++ vendored chưa được biên dịch cho `aarch64-apple-ios` trong sandbox này; cần chạy `scripts/build_ios.sh` trên macOS/Xcode.
