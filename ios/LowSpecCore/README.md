# `ios/LowSpecCore` — lớp vỏ host Swift / Metal (khung tham khảo)

> **Trạng thái**: khung tích hợp tham khảo cho macOS + Xcode + thiết bị iOS arm64. **Chưa được biên dịch trong sandbox Linux** vì thiếu Xcode/iOS SDK/Simulator và chưa được đo trên thiết bị vật lý. Phần Rust bên dưới và header C ABI v1 **đã** được test trên host (Rust + chương trình C11 link thật với `librbx_tool.a`).

## Thành phần

- `../include/rbx_lowspec_core.h`: C ABI v1 duy nhất, nguồn chuẩn của hợp đồng buffer/handle.
- `module.modulemap`: expose module `RbxLowSpecC` cho Swift (`header "../include/rbx_lowspec_core.h"`).
- `RbxLowSpecCore.swift`:
  - `LowSpecEngine`: `tick(dtSeconds:pools:)`, `setQualityLevel(_:)`, `planTexture(headerPrefix:fileSize:)`; tự destroy handle trong `deinit`.
  - `LuauSandbox`: `run(name:source:)`, `stepTasks(dtSeconds:)`, `reset()`.
  - `RbxLowSpecCore.describeDevice(machine:)`, `maxHandles`, `liveHandles`.
  - Mọi hàm stateful gọi Rust **đúng một lần** rồi đọc qua `rbx_handle_last_json`, tránh lỗi chạy hai lần khi probe độ dài buffer.
- `LowSpecMetalTextureUploader.swift`:
  - Upload native KTX1 PVRTC2/4 & ETC1→ETC2 qua staging `MTLBuffer` + `MTLBlitCommandEncoder`, texture `.private`.
  - Kiểm trần pool texture (mặc định ~180 MiB) + LRU evict; PVRTC yêu cầu base vuông lũy thừa hai; ASTC yêu cầu `.apple2+`.
  - **Fail-closed**: route `transcode_to_pvrtc_or_astc` / `expand_uncompressed_capped` chỉ chạy khi host cung cấp `LowSpecTranscodedTextureProvider` (khuyến nghị transcode offline), không tự phình RGBA8.
- `LowSpecFrameLoop.swift`:
  - Đọc `hw.machine` bằng `uname`, khóa `preferredFramesPerSecond = 30` cho máy 2 GB, depth16, không MSAA.
  - Tìm dữ liệu tại `Bundle.main.resourceURL/GameData/RobloxLib.framework` giữ nguyên thư mục con.
  - Đổi `drawableSize` theo `render_scale_permille`, phản ứng memory warning & `ProcessInfo.thermalState` bằng trần chất lượng + giải phóng cache.
  - Hàm `renderFrame` hiện chỉ clear pass tối thiểu: nơi gắn renderer Metal tự viết của bạn.
- `Shaders/LowSpecSprite.metal`: shader unlit 1 texture fetch tự viết, độc lập với `shaders_metal_ios.pack` (`RBXS`).
- `Info-LowSpecHost.plist`: mẫu plist cho app sạch của bạn (không dùng lại bundle ID/chữ ký Roblox).

## Các bước build & tích hợp

1. Trên macOS: `./scripts/build_ios.sh` (xem chi tiết ở `docs/ios-build-and-profiling.md`).
2. Link `librbx_tool.a` + `-lc++` + `Metal` / `MetalKit` / `UIKit` / `Foundation`; thêm Import Path tới `ios/LowSpecCore` (hoặc bridging header).
3. Copy `RobloxLib.framework` đã xuất dưới dạng **folder reference xanh** vào `GameData/RobloxLib.framework` để không bị Xcode dẹt phẳng thư mục.
4. Bật **Metal API Validation** khi chạy Debug trên thiết bị thật; kiểm mip đuôi PVRTC, sRGB, footprint RAM, Jetsam, p95 frame time và thermal throttling trước khi chốt ngân sách.

## Ví dụ tối thiểu

```swift
let profile = try RbxLowSpecCore.describeDevice(machine: "iPhone8,4")
let engine = try LowSpecEngine(machine: "iPhone8,4")
var pools = RbxPoolCounters()
pools.textureBytes = 16 * 1024 * 1024
pools.instances = 1_500
let tick = try engine.tick(dtSeconds: 1.0 / 30.0, pools: pools)
print(profile.label, tick.frame.sim_time_ns, tick.quality_after.level)

let vm = try LuauSandbox()
let out = try vm.run(name: "boot", source: "return Vector3.new(1,2,3):Dot(Vector3.one)")
assert(out.ok && out.returned == "6")
```

## Giới hạn cần nhớ

- Mỗi instance wrapper nên dùng trên một luồng (ví dụ main/render thread); hãy tự đồng bộ nếu chia sẻ sang luồng khác.
- Uploader hiện xử lý KTX1 2D/cube LE không-array; texture array, 3D, DDS BCn và mesh v2/v4 cần bước chuyển đổi/bổ sung decoder trước.
- Không có DataModel binding Roblox đầy đủ; `LuauSandbox` chạy Luau thuần + tập con kiểu toán, không chạy được CoreScript phụ thuộc `game`/`Instance`/FastFlag đặc quyền.
