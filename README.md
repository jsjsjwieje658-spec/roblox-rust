# Roblox iOS `2.748.1526` — Lõi Rust low-spec & bộ công cụ dữ liệu

Workspace Rust xoay quanh dữ liệu trích từ gói MediaFire / IPA **Roblox iOS `2.748.1526`**, giữ **nguyên cây thư mục dữ liệu gốc**, hướng tới thiết bị iOS arm64 cũ **2 GB RAM** (iPhone 6s / SE gen 1 — A9, iPad Air 2 — A8X, iPad mini 4 — A8).

> **Nói rõ phạm vi ngay từ đầu:** IPA chứa tài nguyên, model/place đã serialize và binary Mach-O đã biên dịch — **không phải mã nguồn engine Roblox**. Dự án này cung cấp các bộ phận Rust kiểm chứng được (kiểm tra/trích xuất IPA an toàn, đọc `.rbxl`/`.rbxm` + raw `Script.Source`, phân loại script/asset, lập kế hoạch texture GPU cho iOS, runtime tiết kiệm tài nguyên, sandbox Luau văn bản, CLI và C ABI v1 kèm lớp vỏ Swift/Metal tham khảo). Nó **không** phải bản thay thế hoàn chỉnh renderer, vật lý, giao thức server/replication, đăng nhập/IAP, anti-cheat, âm thanh/voice hay DataModel API của Roblox, và không thể hứa "tuyệt đối 0 lỗi" hay chạy mọi experience Roblox chỉ từ gói dữ liệu này. Build/ký `.ipa` và đo FPS/nhiệt thật cần **macOS + Xcode + thiết bị vật lý**. Xem [`docs/limitations-and-legal.md`](docs/limitations-and-legal.md).

## 1. Trạng thái kiểm chứng nhanh (2026-12-09)

Đã chạy xanh trên chính IPA `com.roblox.robloxmobile_v2.748.1526_und3fined.ipa`:

- **Giải nén & bảo toàn cây thư mục**: `.7z` 112.964.124 B → IPA 113.753.879 B (SHA-256 khớp). Bản xuất tại `extracted-data/` giữ **711 file / 84.830.111 B** gồm `content/`, `ExtraContent/`, `ios/`, `ssl/`, `shaders/` (kèm `--include-shaders`); **710/710 file dữ liệu mặc định** (66.833.661 B) hoặc **711/711** khi kèm shader pack đều qua kiểm tra size + CRC32 + BLAKE3. Loại 9 file native Mach-O và 10 file packaging (`_CodeSignature`, `META-INF`).
- **Model/place**: **31/31** parse thành công (29 binary + 2 XML) — **50.755 instance**, **44.781 node script** (23 có `Source`: 19 Luau văn bản + 4 rỗng; 44.758 `ModuleScript` của ba gói CoreScript lớn không mang `Source`).
- **Luau (compile-only, không chạy trong audit)**: **19/19** script văn bản trong model + **2/2** file `.lua` độc lập = **21/21 pass, 0 fail**.
- **Roundtrip**: binary **31/31 PASS**, 50.755/50.755 instance khớp cây/lớp/tên, **388.751 thuộc tính** so sánh với **0 lệch giá trị / 0 thiếu**. XML **24 pass / 6 fail / 1 skip**: **0 lệch giá trị**, 6 fail do upstream `rbx_xml` lược **771 thuộc tính** rỗng/mặc định/mới (`Content(None)`, `StarterPlayer.GameSettings*`, ...).
- **Texture**: **66** KTX1/DDS parse được (55 nén block). Kế hoạch low-spec trên `iPhone8,4` & `iPad5,3`: 26 native PVRTC, 12 ETC1→ETC2, 10 native không nén, 10 giới hạn RGBA, 8 cần transcode ASTC/PVRTC → ước tính **4.234.857 B GPU** thay vì **31.217.736 B RGBA8** (tiết kiệm **26.982.879 B**).
- **Kiểm thử tự động**: `cargo test --workspace` → **90 passed / 2 ignored / 0 failed** (46 unit + 30 integration + **14 property test / 3.700 ca proptest**); 2 test env-gated trên **IPA thật** và **cây thư mục đã xuất** đều chạy riêng và **PASS**. Thêm `rbx-runtime --no-default-features` (**25 pass**), `clippy --workspace --all-targets -- -D warnings` (**0 warning**), `rustfmt`, **chương trình C11 thật link `librbx_tool.a`**, C11/C++17 header check và 3 test Python cho bộ giải nén `.7z`.
- **Hướng iOS & CI**: `cargo check -p rbx-runtime --no-default-features --target aarch64-apple-ios` **PASS** không cần SDK. Trên **GitHub Actions** ([run `48308534679`](https://github.com/jsjsjwieje658-spec/roblox-rust/actions/runs/48308534679), `macos-15` arm64 · Xcode 16.4 · iPhoneOS SDK 18.5 · Rust 1.100.1): `scripts/build_ios.sh` đã build **release `librbx_tool.a` cho `aarch64-apple-ios`** (`blake3`, `zstd-sys`, Luau C++ vendored), `llvm-nm` xác nhận **đủ 17 symbol C ABI v1**, **Apple `ld` link thật** probe dylib với `-lc++`, cầu nối ObjC `RbxMetalFormats.m` biên dịch `-Werror` + `test_metal_formats` chạy **PASS**, `swiftc -typecheck -target arm64-apple-ios14.0` cả 3 file Swift **0 warning**, và `metal`/`metallib` biên dịch `LowSpecSprite.metal` **PASS**. Ký `.ipa` và đo trên máy vật lý vẫn cần Mac + tài khoản ký + thiết bị thật.

Chi tiết đầy đủ: [`docs/test-report.md`](docs/test-report.md), [`docs/formats-and-findings.md`](docs/formats-and-findings.md) và log [`reports/verify-all.log`](reports/verify-all.log).

## 2. Bố cục thư mục

```text
roblox-rust/
├── .github/workflows/ci.yml   # CI: rust-ubuntu + ios-macos (macos-15: staticlib, Apple-ld link, ObjC/Swift/Metal)
├── Cargo.toml / rust-toolchain.toml / .cargo/config.toml
├── crates/
│   ├── rbx-ipa/        # ZIP audit, SafeRelPath, plist, Mach-O, classify, KTX1/DDS, export có kiểm băm
│   ├── rbx-place/      # RBXM v0 raw/Zstd/LZ4, raw Source/SSTR, DOM, ContentIndex, bundle, texture plan, fit, roundtrip
│   ├── rbx-runtime/    # DeviceProfile, QualitySettings, MemoryGovernor, FixedStepClock, TaskScheduler, LuauRuntime
│   └── rbx-tool/       # CLI `rbx-tool`, audit-ipa/audit-place, C ABI v1 (`ffi.rs`)
├── ios/
│   ├── include/rbx_lowspec_core.h
│   └── LowSpecCore/    # Swift wrapper, uploader, frame loop, RbxMetalFormats.{h,m}, MSL & plist mẫu (scaffold)
├── scripts/
│   ├── verify_all.sh          # chạy toàn bộ cổng kiểm thử một lệnh
│   ├── test_c_abi_host.sh     # C11/C++17 header + build librbx_tool.a host + link & chạy ffi_smoke.c
│   ├── ffi_smoke.c            # consumer C11 thật của C ABI v1
│   ├── ios_link_probe.c       # ép Apple ld resolve đủ 17 symbol C ABI v1 trên macOS CI
│   ├── test_metal_formats.m   # test ánh xạ tên format Rust → MTLPixelFormat trên macOS host
│   ├── extract_7z_ipa.py      # giải nén .7z → .ipa an toàn (py7zr / 7z) + kiểm SHA-256
│   ├── test_extract_7z_ipa.py # unit test chống traversal/symlink/quá cap
│   └── build_ios.sh           # build staticlib arm64 iOS (+ tùy chọn Simulator) trên macOS/Xcode
├── extracted-data/     # dữ liệu đã xuất giữ nguyên cây thư mục gốc (gitignored; không phân phối lại tùy ý)
├── reports/            # JSON audit thật: ipa-inspect, export-plan(s), place-audit, audit-summary, devices/, logs
└── docs/               # kiến trúc, định dạng & phát hiện, báo cáo test, build/profile iOS, giới hạn & pháp lý
```

## 3. Chuẩn bị toolchain & chạy test

Yêu cầu Rust **≥ 1.88** (đã kiểm với `1.100.1`). `rust-toolchain.toml` khai báo `stable` + `rustfmt`, `clippy`, `aarch64-apple-ios`.

```bash
# Kiểm nhanh toàn workspace + clippy
cargo fmt --all -- --check
cargo clippy -j 2 --workspace --all-targets -- -D warnings
cargo test -j 2 --workspace

# Lõi thuần Rust không phụ thuộc Luau C++
cargo test -j 2 -p rbx-runtime --no-default-features
RUSTFLAGS="" cargo check -p rbx-runtime --no-default-features --target aarch64-apple-ios
```

Chạy toàn bộ cổng bằng một lệnh (kèm dữ liệu thật nếu truyền biến môi trường):

```bash
RBX_TEST_IPA=/path/to/com.roblox.robloxmobile_v2.748.1526_und3fined.ipa \
RBX_TEST_EXPORTED_DIR="$PWD/extracted-data/Payload/Roblox.app/Frameworks/RobloxLib.framework" \
  ./scripts/verify_all.sh
```

> **Máy RAM nhỏ (~2 GiB, không swap)**: dùng `CARGO_JOBS=1 CARGO_INCREMENTAL=0`. Nếu `/tmp` là **tmpfs** (dung lượng `/tmp` chiếm thẳng RAM), đặt target lên **đĩa cục bộ** như `CARGO_TARGET_DIR=/var/tmp/rbx-target TMPDIR=/var/tmp` thay vì tmpfs hay mount mạng/FUSE. Không bật `staticlib`/`cdylib` cố định trong `[lib]` khi chạy test host.

## 4. Giải nén `.7z` → `.ipa` → cây dữ liệu gốc

```bash
# Cần `7z` hoặc `py7zr` (python3 -m pip install --user py7zr)
python3 scripts/extract_7z_ipa.py /path/to/archive.7z \
  --out-dir ./incoming \
  --ipa-sha256 9867fecf5153c06dfd1f650fd481149f41120027e14afd332a861b4eb3572abd

cargo build --release -p rbx-tool --bin rbx-tool
RBX=./target/release/rbx-tool
IPA=./incoming/com.roblox.robloxmobile_v2.748.1526_und3fined.ipa

# 1) Kiểm ZIP / plist / Mach-O / texture (chỉ đọc)
$RBX inspect-ipa "$IPA" --out reports/ipa-inspect.json

# 2) Audit tổng hợp: dry-run xác minh mọi file + 31 model + Luau compile-only + roundtrip + texture plan
$RBX audit-ipa "$IPA" --machine iPhone8,4 --max-compile 2000 --out-dir reports
$RBX audit-ipa "$IPA" --machine iPad5,3 --out-dir reports-air2

# 3) Xem kế hoạch trước khi ghi (mặc định export-data LUÔN là dry-run nếu không nói rõ --dry-run=false)
$RBX export-plan "$IPA" --include-shaders --out reports/export-preserved-tree-plan.json

# 4) Ghi giữ nguyên đường dẫn gốc, kiểm size + CRC32 + BLAKE3 từng file
$RBX export-data "$IPA" ./extracted-data \
  --dry-run=false --include-shaders --out reports/export-preserved-tree.json
```

Các cờ lọc có chủ đích:
- `--exclude-models`: bỏ toàn bộ `.rbxm`/`.rbxl`.
- `--include-shaders`: giữ `shaders/shaders_metal_ios.pack` ở đúng thư mục gốc để lưu trữ/đối chiếu, vẫn gắn nhãn `engine_bound` (renderer mới **không** nạp được shader ABI của `RobloxLib`).
- `--include-app-ui`: thêm nib/storyboard, `.car`, tài liệu và JS profiler gắn với app gốc (mặc định tắt).
- Native Mach-O, `_CodeSignature`, `META-INF/` và file chưa phân loại luôn bị giữ ngoài export dữ liệu.

## 5. Các lệnh CLI hữu ích khác

```bash
$RBX devices
$RBX audit-place ./extracted-data/Payload/Roblox.app/Frameworks/RobloxLib.framework/ExtraContent/places/Mobile.rbxl \
  --data-root ./extracted-data/Payload/Roblox.app/Frameworks/RobloxLib.framework \
  --machine iPhone8,4
$RBX luau-check ./extracted-data/Payload/Roblox.app/Frameworks/RobloxLib.framework/content/avatar/scripts/humanoidAnimateR15.lua
$RBX luau-run ./my_script.luau --machine iPhone8,4 --steps 4
$RBX simulate --machine iPhone8,4 --frames 900 --pressure warn --out reports/devices/simulate-se1-900-frames.json
```

`--machine` nhận cả `hw.machine` thật (`iPhone8,1`, `iPhone8,4`, `iPad5,3`, ...) lẫn preset (`iphone_6s`, `iphone_7`, `iphone_8`, `ipad_air_2`, `ipad_mini_4`, `low_3gb`, `modern_ios`).

## 6. Nhúng vào app iOS qua C ABI v1

- Header: [`ios/include/rbx_lowspec_core.h`](ios/include/rbx_lowspec_core.h); wrapper Swift: [`ios/LowSpecCore/RbxLowSpecCore.swift`](ios/LowSpecCore/RbxLowSpecCore.swift).
- **Pure query** dùng giao thức hai lần gọi thông thường `(NULL, 0, &need)` rồi cấp `need + 1`.
- **Stateful** (`rbx_engine_tick`, `rbx_luau_run_chunk`, `rbx_luau_step`) chỉ gọi **một lần** rồi đọc kết quả đã cache bằng `rbx_handle_last_json`; gọi lại hàm stateful chỉ để lấy buffer lớn hơn sẽ làm tiến thời gian mô phỏng hai lần. Wrapper Swift đã xử lý đúng quy tắc này.
- Handle là token `uint64_t` (không phải con trỏ), tối đa `rbx_max_handle_count() == 4096`, theo dõi rò rỉ bằng `rbx_live_handle_count()`; handle rác/sai loại/đã hủy trả `RBX_INVALID_HANDLE`.
- Trên macOS: `./scripts/build_ios.sh` → tích hợp Xcode + ký bằng Bundle ID/Team riêng → đo bằng Instruments / Metal System Trace trên máy thật. Hướng dẫn từng bước và checklist p95 frame time / Jetsam / nhiệt nằm ở [`docs/ios-build-and-profiling.md`](docs/ios-build-and-profiling.md) và [`ios/LowSpecCore/README.md`](ios/LowSpecCore/README.md).

## 7. Lộ trình thực tế nếu muốn đi tới game/app chạy được trên iOS cũ

1. **Đã có nền để dùng ngay**: pipeline kiểm & xuất dữ liệu an toàn, đọc container/DOM + raw `Source`, phân loại asset/script, ngân sách bộ nhớ/chất lượng/clock/scheduler, sandbox Luau văn bản, C ABI + khung Swift.
2. **Việc kỹ thuật tiếp theo thuộc về engine của bạn**: decoder mesh v2/v4 sang vertex/index + LOD; pipeline transcode offline BCn/DDS → ASTC/PVRTC; renderer Metal + vật liệu/animation/GUI dùng shader MSL tự viết; physics/character; binding Luau tối thiểu cho gameplay của bạn.
3. **Đo trên phần cứng thật trước khi tối ưu mù**: chốt ngân sách dựa trên p95/p99 frame time, `phys_footprint`/Jetsam và thermal state sau 20–30 phút trên SE1/6s & iPad Air 2, không chỉ dựa vào heuristic `LowSpecFitReport`.

## Tài liệu

- [Kiến trúc & hợp đồng ABI](docs/architecture.md)
- [Định dạng dữ liệu & phát hiện trên IPA 2.748.1526](docs/formats-and-findings.md)
- [Báo cáo kiểm thử & các lỗi thật đã sửa](docs/test-report.md)
- [Build, ký & đo hiệu năng iOS trên macOS/Xcode](docs/ios-build-and-profiling.md)
- [Giới hạn chứng minh, bản quyền & Điều khoản](docs/limitations-and-legal.md)
- [Lớp vỏ Swift/Metal `ios/LowSpecCore`](ios/LowSpecCore/README.md)
