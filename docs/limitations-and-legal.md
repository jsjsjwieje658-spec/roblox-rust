# Giới hạn kỹ thuật, phạm vi chứng minh & lưu ý pháp lý / Điều khoản

## 1. Vì sao không thể cam kết "tương thích 100% Roblox" hay "tuyệt đối 0 lỗi" chỉ từ IPA này?

File `.7z` / `.ipa` chứa **tài nguyên + container model/place + binary Mach-O đã biên dịch**, **không phải mã nguồn engine Roblox**. Việc đọc được 31/31 model, 50.755 instance hay biên dịch cú pháp qua 21/21 đoạn Luau chứng minh các bộ phận liệt kê trong `test-report.md` hoạt động trên dữ liệu này; nó **không** tái tạo được các hệ thống đóng trong `Roblox` / `RobloxLib`:

| Hệ thống | Trong workspace hiện có | Còn thiếu để chạy như Roblox thật |
|---|---|---|
| Container & dữ liệu | Kiểm IPA/Mach-O/plist, phân loại magic-first, export kiểm CRC32+BLAKE3, đọc RBXM/RBXL raw/Zstd/LZ4, DOM + raw `Source`, KTX1/DDS header & kế hoạch upload | Bộ giải mã tam giác mesh v2/v4 đầy đủ, transcode BCn→ASTC/PVRTC thực thi (hiện là kế hoạch + hook host), decode `Assets.car`/nib nếu thật sự cần |
| Luau | VM Luau mã nguồn mở qua `mlua`, sandbox + trần mem/instruction, `check_syntax`, coroutine `task.*`, tập con `Vector3`/`Color3`/`CFrame` | Binding DataModel Roblox (`game`, `Workspace`, `Instance`, `Players`, `TweenService`, `CollectionService`, `UserInputService`, `HttpService`...), hành vi FastFlag, khả năng chạy CoreScript đặc quyền (các gói lớn còn bị lược `Source`) |
| Vòng lặp & ngân sách | Device profile, quality governor, memory pools + hysteresis, fixed-step clock, task scheduler, C ABI v1 + Swift reference wrapper | Tích hợp thật với renderer/physics/audio của bạn và hiệu chỉnh ngưỡng theo số đo trên phần cứng |
| Renderer | Kế hoạch texture PVRTC/ETC2/ASTC/RGBA8 + uploader Metal tham khảo + shader sprite MSL tối thiểu | Toàn bộ pipeline vật liệu/ánh sáng/shadow/particle/skeletal animation/post-FX/terrain/GUI tương thích; không thể dùng trực tiếp `shaders_metal_ios.pack` (`RBXS`) |
| Vật lý & nhân vật | Đếm part/constraint/light và cảnh báo NaN inertia | Solver va chạm/joint/ragdoll/humanoid/character controller & đồng bộ số học |
| Mạng & dịch vụ | `ContentIndex` ghi nhận 535 URI cần mạng, không tải ngầm | Giao thức client–server/replication độc quyền, xác thực tài khoản/session, matchmaking, teleport, presence, chat lọc nội dung, telemetry, an toàn trẻ vị thành niên, IAP/entitlements, anti-cheat/attestation |
| Âm thanh / voice / UIKit | Xuất một số asset UI/font/CSV | Audio engine + codec/voice, input/accessibility/safe-area/keyboard/background lifecycle hoàn chỉnh |

Ngoài ra:
- **771 thuộc tính bị `rbx_xml` lược** khi roundtrip XML là giới hạn reflection upstream đã được tách bạch (0 lệch giá trị còn lại; binary 31/31 không thiếu thuộc tính nào ngoài `Source`/`UniqueId` vốn không do serializer ghi).
- **44.758 `ModuleScript`** trong ba gói CoreScript lớn không mang `Source` trong model; không có cách hợp lệ nào suy ra mã nguồn đầy đủ của chúng chỉ từ container `.rbxm` này.
- **Không có số đo thiết bị thật**: chưa thể khẳng định FPS, độ trễ khung p95/p99, nhiệt hay Jetsam trên iPhone 6s / SE1 / iPad Air 2 cho tới khi build trên macOS/Xcode và profile trên máy vật lý.
- Các thư viện có thành phần C/C++ (`blake3` cc glue, `zstd-sys`, Luau C++ vendored) cần được biên dịch bằng Apple `clang`/SDK trên macOS; trên Linux chỉ phần lõi thuần Rust `rbx-runtime --no-default-features` được `cargo check` trực tiếp cho `aarch64-apple-ios`.
- Kiểm thử tự động giảm rủi ro hồi quy trong phạm vi đã đặc tả nhưng không loại trừ lỗi chưa biết trên đầu vào ngoài phổ test, thay đổi định dạng ở bản Roblox khác, hoặc lỗi tương tác phần cứng/driver.

## 2. Cách dùng an toàn cho các phần chưa hỗ trợ

- **Fail-closed thay vì âm thầm sai**: bytecode lạ bị từ chối thực thi mặc định (`BytecodePolicy::RejectExecution`); route texture cần transcode mà không có provider sẽ trả lỗi thay vì tự bung RGBA8 vượt ngân sách; URI mạng chỉ được gắn nhãn `requires_network`.
- **Không thực thi script thu hồi từ IPA trong `audit-ipa` / `audit-place`**: chỉ parse + `check_syntax`. `luau-run` / `rbx_luau_run_chunk` dành cho script văn bản bạn chủ động chạy trong sandbox không có `os`/`io`/`debug`/`require`, nhưng sandbox Luau không phải ranh giới bảo mật duy nhất nếu bạn tự thêm binding native nguy hiểm.
- **Làm sạch NaN/Inf**: kiểm `non_finite_numeric_properties` trước khi đưa transform/inertia vào physics hoặc Metal buffer.
- **Ưu tiên đọc trực tiếp từ bản gốc**: giữ `.7z`/`.ipa` read-only; mọi biến đổi (lọc asset, transcode BCn, downsample, giảm mip) ghi ra thư mục build riêng kèm manifest băm để truy vết.

## 3. Lưu ý bản quyền, nhãn hiệu & Điều khoản Roblox / Apple

Đây là lưu ý rủi ro chung, không phải tư vấn pháp lý:

- Mã Rust/Swift/C trong workspace là mã mới (khai báo giấy phép workspace `MIT OR Apache-2.0`), **không bao gồm quyền đối với tài nguyên Roblox**. `.gitignore` chủ động loại `*.ipa`, `*.7z` và `/extracted-data/` để tránh đưa tài sản độc quyền vào kho mã nguồn hay phát hành lại.
- Logo, nhãn hiệu Roblox, font bên thứ ba, âm thanh, mesh, texture, bản dịch, CoreScript và dữ liệu trong IPA thuộc chủ sở hữu tương ứng; **kiểm tra giấy phép từng loại tài sản** trước khi đóng gói hoặc phân phối công khai (đặc biệt 77 file font, `ExtraContent/models/Licenses.rbxm`, `ExtraContent/Licenses` và ảnh/mesh).
- Việc sửa đổi client, can thiệp giao thức/dịch vụ Roblox, tải asset trả phí trái phép, vượt xác thực/anti-cheat hoặc phát hành bản build giả mạo có thể vi phạm **Roblox Terms of Use / Community Standards**, quy định bản quyền và **App Store Review Guidelines**. Không dùng lại bundle ID `com.roblox.robloxmobile`, chứng chỉ ký gốc hoặc nhầm lẫn là ứng dụng chính thức.
- Nếu mục tiêu là game/app của bạn chạy nhanh trên iOS cũ bằng Rust, hướng an toàn nhất về mặt kỹ thuật lẫn pháp lý là: dùng lõi `rbx-runtime` + các bộ đọc/planner cho **dữ liệu bạn có quyền sử dụng**, tự viết shader/pipeline/gameplay và chỉ tích hợp dịch vụ mạng qua API chính thức được phép.
