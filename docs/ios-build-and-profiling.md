# Build, ký & đo hiệu năng trên iOS thật (macOS + Xcode)

Phần Rust host, CLI, test Rust/C và audit IPA đã chạy trên Linux. **Khâu build `librbx_tool.a` release cho `aarch64-apple-ios`, link thử bằng Apple `ld` với `-lc++`, biên dịch cầu nối ObjC, typecheck Swift (target iOS 14.0) và biên dịch shader Metal** đã chạy **PASS** trên GitHub Actions `macos-15` (Xcode 16.4, iPhoneOS SDK 18.5 — [run `48308534679`](https://github.com/jsjsjwieje658-spec/roblox-rust/actions/runs/48308534679)). **Ký và cài `.ipa` vẫn bắt buộc cần macOS + Xcode + tài khoản ký Apple**, và việc kết luận "mượt trên máy cũ" bắt buộc cần thiết bị vật lý.

## 1. Yêu cầu môi trường trên macOS

- Xcode hiện hành kèm iOS SDK + Command Line Tools (`xcode-select --install`, `xcodebuild -license accept` nếu cần).
- `rustup` với toolchain `stable` (MSRV workspace `1.88`; đã kiểm chứng trên `1.100.1`) và target iOS:
  ```bash
  rustup target add aarch64-apple-ios
  # Nếu cần Simulator:
  rustup target add aarch64-apple-ios-sim x86_64-apple-ios
  ```
- Apple Developer Team (miễn phí cho cài thử cá nhân có hạn 7 ngày, hoặc trả phí cho TestFlight/phân phối) với **Bundle ID riêng của bạn** — không dùng lại `com.roblox.robloxmobile`, chứng chỉ hay `embedded.mobileprovision` của gói gốc.

## 2. Biên dịch thư viện tĩnh Rust cho iOS

```bash
# Thiết bị arm64 (iPhone 6s / SE1 / iPad Air 2 / mini 4 trở lên)
./scripts/build_ios.sh

# Kèm slice Simulator (arm64 + x86_64 gộp bằng lipo)
BUILD_SIMULATOR=1 ./scripts/build_ios.sh

# Tùy chọn nâng sàn deployment nếu Xcode mới yêu cầu (mặc định 14.0 theo IPA gốc)
IPHONEOS_DEPLOYMENT_TARGET=15.0 ./scripts/build_ios.sh
```

Script thực hiện:
1. Lấy SDK, `clang`, `ar` từ `xcrun --sdk iphoneos` (hoặc `iphonesimulator`).
2. Đặt `CC_<target>`, `CXX_<target>`, `AR_<target>`, `CFLAGS_<target>`, `CXXFLAGS_<target>` (`-std=c++17` cho Luau vendored) và `CARGO_TARGET_<TARGET>_LINKER`.
3. Truyền `-Cembed-bitcode=no` cùng `-arch arm64`, `-isysroot <SDK>`, `-miphoneos-version-min=<ver>` (hoặc `-mios-simulator-version-min` cho Simulator) qua `CARGO_ENCODED_RUSTFLAGS`.
4. Chạy:
   ```bash
   cargo rustc -p rbx-tool --lib --release \
     --target aarch64-apple-ios --crate-type staticlib
   ```
5. Xuất `ios/dist/device/lib/librbx_tool.a`, header `ios/dist/include/rbx_lowspec_core.h` và hướng dẫn `ios/dist/LINKING.txt`; kiểm kiến trúc bằng `lipo -info`.

> Vì sao không để sẵn `crate-type = ["rlib", "staticlib"]` trong `Cargo.toml`? Khi chạy `cargo test` trên host, Cargo sẽ lưu trữ toàn bộ dependency vào `.a` mỗi lần build (~90 MB và tốn RAM/đĩa không cần thiết). Tách `cargo rustc ... --crate-type staticlib` giữ test host nhanh, gọn.

## 3. Đóng gói dữ liệu giữ nguyên cây thư mục

Xuất dữ liệu trên Linux hoặc macOS bằng chính `rbx-tool` (mặc định dry-run; truyền `--dry-run=false` để ghi):

```bash
# 1) Kiểm toàn bộ IPA & sinh báo cáo (710 file dữ liệu, không gồm RBXS shader pack)
rbx-tool audit-ipa /path/to/com.roblox.robloxmobile_v2.748.1526_und3fined.ipa \
  --machine iPhone8,4 --max-compile 2000 --out-dir reports

# 2) Xuất giữ nguyên cây thư mục; thêm --include-shaders nếu muốn lưu trữ đủ cả shaders/ gốc
rbx-tool export-data /path/to/app.ipa ./extracted-data \
  --dry-run=false --include-shaders \
  --out reports/export-preserved-tree.json
```

Trong Xcode app target:
- Copy **thư mục** `extracted-data/Payload/Roblox.app/Frameworks/RobloxLib.framework` vào Resources dưới dạng **folder reference (thư mục xanh)** tại `GameData/RobloxLib.framework`, sao cho trong `.app` cuối cùng tồn tại:
  - `GameData/RobloxLib.framework/content/...`
  - `GameData/RobloxLib.framework/ExtraContent/...`
  - `GameData/RobloxLib.framework/ios/...`
  - `GameData/RobloxLib.framework/ssl/...`
- **Không** chuyển thành group vàng (Xcode sẽ dẹt phẳng tài nguyên vào gốc bundle) và **không** copy `Roblox`, `RobloxLib` Mach-O, `_CodeSignature`, `Assets.car`, nib/storyboard hay `shaders_metal_ios.pack` vào target chạy thật nếu bạn không dùng chúng (giữ `shaders/` chỉ phục vụ lưu trữ đối chiếu; runtime mới dùng `.metal` tự viết).
- Nếu muốn giảm dung lượng bản cài trên máy 2 GB, cân nhắc loại gói `InExperience`/`UniversalApp`/`CrossExpVoiceDataModelPatch` khỏi bundle runtime (chúng phụ thuộc CoreScript đặc quyền và đã bị lược `Source`), chỉ giữ tài nguyên mà game của bạn thực sự tham chiếu; `ContentIndex` sẽ báo rõ phần nào `missing_local` / `requires_network`.

## 4. Cấu hình Xcode target cho lớp vỏ Swift/Metal

1. Tạo iOS App target mới (Swift, UIKit/MetalKit), dùng `ios/LowSpecCore/Info-LowSpecHost.plist` làm mẫu tham khảo, đặt `IPHONEOS_DEPLOYMENT_TARGET` trùng với lúc build Rust.
2. **Link Binary With Libraries**: thêm `ios/dist/device/lib/librbx_tool.a` (hoặc xcframework/fat sim tương ứng).
3. **Other Linker Flags**: `-lc++` (Luau vendored là C++17; trên Apple dùng `libc++`), cùng `Metal`, `MetalKit`, `UIKit`, `Foundation`.
4. **Library Search Paths**: `$(PROJECT_DIR)/../ios/dist/device/lib` cho cấu hình thiết bị (và `simulator/lib` cho Simulator nếu build `BUILD_SIMULATOR=1`).
5. **Import Paths (Swift)**: trỏ tới thư mục chứa `module.modulemap` (`ios/LowSpecCore`) để `import RbxLowSpecC` và `import RbxLowSpecMetalBridge`. Nếu dùng Objective-C Bridging Header thay modulemap: `#include "rbx_lowspec_core.h"` và `#include "RbxMetalFormats.h"`.
6. Thêm **`RbxMetalFormats.m`** (Compile Sources — ánh xạ tên format của Rust sang hằng `MTLPixelFormat*` của SDK), `RbxLowSpecCore.swift`, `LowSpecMetalTextureUploader.swift`, `LowSpecFrameLoop.swift` và `Shaders/LowSpecSprite.metal` vào target (giữ `RbxMetalFormats.h` cùng thư mục `RbxMetalFormats.m` / trên Header Search Paths).
7. **Enable Bitcode = NO** (Apple đã loại bitcode ở các Xcode hiện đại; `scripts/build_ios.sh` đã truyền `-Cembed-bitcode=no` để object Rust không nhúng LLVM bitcode mới hơn Apple `nm`/`ld`), **Architectures = arm64** cho thiết bị, **Strip Style / Dead Code Stripping** mặc định của Xcode; nếu cần kiểm symbol trong `.a` thô trên macOS, dùng `llvm-nm --extern-only --defined-only` từ `rustup component add llvm-tools` (Apple `nm` cũ có thể báo `Unknown attribute kind (102)` trên section bitcode của `std`/`compiler_builtins` dựng sẵn trong rustup; CI kiểm cả bằng `llvm-nm` lẫn link thật `scripts/ios_link_probe.c` qua Apple `ld` với `-lc++`).
8. Chọn **Signing & Capabilities → Automatically manage signing** với Team & Bundle ID riêng; Product → Archive → **Distribute App → Development / Ad Hoc / TestFlight** sẽ tạo `.ipa` được ký mới hoàn toàn.

## 5. Checklist kiểm chứng trên thiết bị vật lý

Ma trận tối thiểu nên có:
- **iPhone SE gen 1 hoặc iPhone 6s (`iPhone8,4` / `iPhone8,1`)**: A9, 2 GB — mục tiêu chính.
- **iPad Air 2 (`iPad5,3`)**: A8X, 2 GB, màn hình 2048×1536 — kiểm áp lực fill-rate & đúng nhánh ASTC/PVRTC.
- Nếu có **iPad mini 4 (A8, 2 GB)**: kiểm nhánh GPU yếu hơn A8X; một máy hiện đại làm nhóm đối chứng hồi quy.

Các phép đo cần ghi lại (hiện **chưa có** trong sandbox):
1. **Thời gian khởi động & nạp dữ liệu**: cold/warm launch tới khung hình đầu tiên; thời gian index `RobloxLib.framework` và load từng `.rbxl`/`.rbxm` thực tế trên flash của máy.
2. **Frame time**: dùng **Xcode Metal System Trace / GPU counters + CADisplayLink timestamp**:
   - Mục tiêu gợi ý ở `very_low` 30 fps: trung vị ≤ 30 ms, **p95 ≤ 33,3 ms**, p99 có ngân sách rõ ràng; đếm tỉ lệ khung > 50 ms.
   - Theo dõi `clamped_ns` / `dropped_ns` trong `TickOutcome.frame` để biết khi nào fixed-step phải cắt bước.
3. **Bộ nhớ & Jetsam**: Instruments **Allocations + Memory Graph + os_log/Jetsam Event**:
   - Đối chiếu `RbxPoolCounters` với footprint thực (`task_vm` / `phys_footprint`), bộ nhớ `MTLBuffer`/`MTLTexture`, drawable + depth16.
   - Xác minh khi nhận `UIApplication.didReceiveMemoryWarningNotification` cache texture được giải phóng và trần chất lượng không vượt `very_low`.
4. **Nhiệt & pin**: chạy liên tục ≥ 20–30 phút ở độ sáng/nhiệt phòng cố định, ghi `ProcessInfo.thermalState` (`nominal → fair → serious → critical`), FPS sau suy giảm nhiệt và mức hao pin.
5. **Đúng định dạng GPU**: bật **Metal API Validation** trong scheme Debug:
   - Kiểm blit PVRTC vuông lũy thừa hai (đặc biệt mip đuôi), ETC1→ETC2 RGB8 / sRGB, căn hàng 256 B cho hàng texel không nén và bội số kích thước block (8/16 B) cho hàng block nén.
   - Kiểm không gian màu sRGB vs linear cho PNG/KTX/DDS sau transcode BCn→ASTC/PVRTC.
6. **Đóng gói thật**: Archive → Validate → cài qua Xcode/Configurator/TestFlight trên máy thật; kiểm crash-free launch, background/foreground, đổi orientation, mất/lấy lại `MTKView` drawable.

Chỉ sau khi các phép đo trên đạt ngưỡng bạn đặt ra mới nên tuyên bố mức FPS hay mức tiết kiệm RAM thực tế trên thiết bị cũ; mọi con số trong `reports/` hiện là kiểm chứng tĩnh + mô phỏng/ước tính byte GPU trên host.
