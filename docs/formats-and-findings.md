# Định dạng dữ liệu & phát hiện thực tế trên IPA `2.748.1526`

Mọi số liệu dưới đây trích từ `reports/*.json` sinh bởi `rbx-tool audit-ipa` trên chính file IPA đã tải.

## 1. Định danh gói đầu vào

| Thành phần | Giá trị |
|---|---|
| File `.7z` | `archive.7z`, 112.964.124 B |
| SHA-256 `.7z` | `70f8634ccf1c5e11d759e3646edb2ffaecf962afffc376ee1b6fb6880dec0b48` |
| File IPA | `com.roblox.robloxmobile_v2.748.1526_und3fined.ipa`, 113.753.879 B |
| SHA-256 IPA | `9867fecf5153c06dfd1f650fd481149f41120027e14afd332a861b4eb3572abd` |
| BLAKE3 IPA | `70afd3babd5fe63e262541a5b39284e90c5ad3f7d49aa2288ffd7619ebd88c29` |
| Bundle / version | `com.roblox.robloxmobile`, short & build `2.748.1526`, executable `Roblox` |
| Hỗ trợ tối thiểu gốc | `MinimumOSVersion = 14.0`, `DTSDKName = iphoneos26.2`, `UIRequiredDeviceCapabilities = [arm64]` |
| Dung lượng ZIP | 1.067 entry (858 file + 209 thư mục), 220.337.093 B giải nén; 0 traversal / symlink / encrypted |

Mục tiêu thiết bị cũ hợp lý cho bản viết lại arm64 là sàn iOS 14: **iPhone 6s (`iPhone8,1`) / SE gen 1 (`iPhone8,4`) — A9 2 GB**, **iPad Air 2 (`iPad5,3/4`) — A8X 2 GB**, **iPad mini 4 — A8 2 GB**. iPhone 6 (A8, 1 GB) dừng ở iOS 12 nên không thuộc sàn iOS 14 của gói này.

## 2. Phân bổ dung lượng theo loại tài nguyên

Theo `reports/ipa-inspect.json` (`by_kind`, tính trên 858 file):

| Loại | Số file | Byte giải nén | Ghi chú tái sử dụng |
|---|---:|---:|---|
| `EngineBinary` | 9 | 129.218.896 | `Roblox` 10,55 MB, `RobloxLib` 107,96 MB, `Persona2` ~7,66 MB... arm64 `cryptid=0`; **không tái dùng** |
| `ModelBinary` | 29 | 30.264.262 | Đọc DOM + raw `Source`; gói CoreScript lớn bị lược `Source` |
| `ShaderPack` | 1 | 17.996.450 | `shaders/shaders_metal_ios.pack` (`RBXS` Metal đã biên dịch theo ABI RobloxLib) |
| `Font` | 77 | 12.635.020 | TTF/OTF dùng trực tiếp về mặt kỹ thuật (kiểm tra giấy phép từng font) |
| `TextureKtx` | 38 | 5.971.396 | KTX1 LE: 25 PVRTC2 `0x8C03`, 1 PVRTC4 `0x8C02`, 12 ETC1 `0x8D64` |
| `TextureDds` | 28 | 5.700.493 | 14 DXT5, 2 DXT1, 1 DXT3, 4 DX10 `R8_UNORM`, 3 raw32, 3 raw8, 1 raw16 |
| `ImagePng` / `ImageJpeg` | 299 / 4 | 5.167.334 / 629.310 | Ảnh UI/2D chuẩn |
| `StringsTable` | 68 | 2.540.059 | `.strings` trong 17 `.lproj` (có `vi.lproj`) + framework |
| `LocalizationCsv` | 2 | 1.919.259 | `ExtraContent/translations` |
| `ConfigJson` | 107 | 602.968 | FFlag/patch/config JSON |
| `ConfigJs` | 2 | 777.771 | `content/configs/PerformanceConfigs/rofiler{,.tools}.js` (profiler UI của engine) |
| `CompressionDictionary` | 1 | 1.559.106 | `ios/shared_compression_dictionaries/06a11b…d3ff9.dict` |
| `Mesh` | 43 | 1.013.679 | 42 `version 2.00\n`, 1 `version 4.01\n` |
| `ModelXml` | 2 | 53.901 | `content/avatar/character.rbxm`, `characterR6NoFace.rbxm` |
| `LuauSource` | 2 | 68.551 | `content/avatar/scripts/humanoidAnimateR15.lua` (35.945 B) + `...DEPRECATED_20261026.lua` (32.606 B) |
| `AssetCatalog` | 3 | 2.935.343 | `Assets.car` (2,24 MB) + catalog framework |
| `CertificatePem` | 1 | 248.842 | `ssl/cacert.pem` |
| `Plist` | 11 | 18.969 | `Info.plist` app/framework (không tính `META-INF` repacker) |
| `NibOrStoryboard` / `MarkdownDoc` / `CodeSignature` / `Other` | 37 / 2 / 10 / 84 | 211.292 / 12.796 / ~633 KB / 159.985 | UIKit shell, chữ ký, App Intents `.lzfse`, checksum... |

## 3. Container RBXM / RBXL v0

Header 32 byte:
- 14 byte magic: `<roblox!\x89\xff\r\n\x1a\n`
- `u16` version = `0`
- `i32` số class (`types`), `i32` số instance, 8 byte dự trữ = `0`

Mỗi chunk gồm 16 byte header: `[4 byte tag][u32 compressed_len][u32 uncompressed_len][u32 reserved=0]` rồi payload:
- `compressed_len == 0`: payload thô dài `uncompressed_len`.
- Bắt đầu bằng `28 b5 2f fd`: **Zstd frame** (`zstd::bulk::decompress`).
- Còn lại: **LZ4 block thô** (`lz4_flex::block::decompress`), KHÔNG phải định dạng có size-prefix hay frame LZ4.

Kết thúc file là chunk `END\0` chứa `</roblox>`. Trong `InExperience.rbxm` có 39 chunk Zstd + 3 chunk thô; `UniversalApp` 30 Zstd + 3 thô; `CrossExpVoiceDataModelPatch` 22 Zstd + 3 thô; `Mobile.rbxl` dùng LZ4 block thô.

Các kiểu mã hóa bên trong chunk đã xử lý/kiểm chứng:
- Mảng `u32`/`i32` interleaved theo byte (big-endian sau khi transpose); `i32` dùng zigzag; referent lưu delta tích lũy.
- `INST` (tên class, cờ service...) và `PRNT` (version 0, cặp delta child/parent, `-1` là root container) cho phép dựng lại cây thô.
- `PROP` kiểu `0x01` (String/BinaryString): `<u32 len><bytes>` từng instance; `Name` thường nằm ở đây.
- `PROP` kiểu `0x1C` (SharedString): chỉ số `u32` BE interleaved trỏ vào bảng `SSTR` (version 0: mỗi entry gồm 16 byte hash + `<u32 len><bytes>`).

### Phát hiện quan trọng về `Script.Source`

`rbx_binary 3.0.1` bỏ qua thuộc tính `Source` khi decode (`DoesNotSerialize`), vì vậy chỉ dựa vào `WeakDom` sẽ tưởng rằng không có script nào có mã. Bộ quét raw `PROP`/`SSTR` trong `rbx-place` khôi phục payload mà **không thực thi**:

- Tổng cộng **44.781** node thuộc lớp script trong 31 model:
  - **44.758 `ModuleScript` không có thuộc tính `Source`**: `InExperience` (38.325), `UniversalApp` (4.797), `CrossExpVoiceDataModelPatch` (1.636). Đây là các gói CoreScript đã bị lược source/bytecode nhúng trong model; logic biên dịch nằm phía `RobloxLib` native. Trong bản `2.748.1526` này, bảng `SSTR` của các gói lớn chỉ có **1 entry rỗng**, nên `recovered_via_sstr = 0` — không phải lỗi giải mã.
  - **23 script có thuộc tính `Source`**: **19 `plain_luau`** (18 script trong các model `content/avatar` + 1 `Script` 388 B trong `Mobile.rbxl`) và **4 rỗng** (2 `LocalScript` trong `Maquettes.rbxl`, 2 `LocalScript` trong `Mobile.rbxl`).
  - Ngoài model còn **2 file `.lua` độc lập** ở `content/avatar/scripts/` (tổng 68.551 B).
- `audit-ipa` kiểm cú pháp (compile-only, không chạy) cả **19/19 script Luau trong model lẫn 2/2 file `.lua` độc lập = 21/21 pass, 0 fail** bằng trình biên dịch Luau mã nguồn mở qua `mlua`. Lưu ý: biên dịch qua cú pháp Luau không đồng nghĩa chạy được trong Roblox DataModel (thiếu engine globals, `game`, `Instance`, FastFlags đặc thù...).

### Độ trung thực roundtrip (sau khi tách lỗi bộ so sánh khỏi lỗi serializer)

Bộ so sánh `RoundtripReport` ghép cặp BFS **trong phạm vi từng node cha** (tránh nhầm khi hai nhánh khác nhau cùng có con tên `Script`/`Part`), bỏ qua `Source` và `UniqueId` (được sinh lại / không serialize bởi thư viện), chuẩn hóa `Content`↔`ContentId` theo URI, `String`↔`BinaryString` theo byte, `Tags` không phụ thuộc thứ tự, so `CFrame`/`Vector3` với dung sai `1e-4` (làm tròn quaternion/ma trận khi ghi lại) và NaN↔NaN:

- **Binary (`rbx_binary`)**: **31/31 PASS** — 50.755/50.755 instance (không tính root tổng hợp) khớp lớp/tên/quan hệ cha–con; **388.751 thuộc tính** so sánh: **0 lệch giá trị, 0 thiếu thuộc tính**. Riêng `InExperience` so 288.464 thuộc tính trên 41.210 instance.
- **XML (`rbx_xml`)**: **24 PASS / 6 FAIL / 1 bỏ qua** (`InExperience` vượt trần audit XML 10.000 instance). Trên 30 model chạy XML: 100.287 thuộc tính so sánh, **0 lệch giá trị, 0 lệch cây/lớp/tên**, nhưng **771 thuộc tính vắng mặt sau khi ghi lại bằng `rbx_xml`**:
  - 719 thuộc tính `Folder.ExplorerIconContent = Content(None)` trong `UniversalApp` (642), `CrossExpVoiceDataModelPatch` (70), `Licenses` (7) — giá trị rỗng bị reflection của `rbx_xml` lược bỏ.
  - 52 thuộc tính mặc định/mới hơn reflection DB của `rbx_xml`: `StarterPlayer.GameSettingsAssetID*` / `GameSettingsScaleRange*`, `Workspace.DecreaseMinimumPartDensityMode` / `EditorLiveScripting` / `CSGAsyncDynamicCollision`, `TextChatService.EnableProtectedChat` trong `AbuseReportingTest` (21), `Maquettes` (16), `Mobile` (15).
- Kết luận thực dụng: **ưu tiên container nhị phân `.rbxm`/`.rbxl`** khi cần bảo toàn tối đa thuộc tính; XML chỉ nên dùng cho trao đổi có chấp nhận rủi ro lược thuộc tính mặc định/mới ở upstream `rbx_xml`.

### Dữ liệu số bất thường & tham chiếu nội dung

- `ExtraContent/models/Ring.rbxm` có **4 thuộc tính `Vector3` chứa NaN** (`UnscaledCofm`, `UnscaledVolInertiaDiags`, `UnscaledVolInertiaOffDiags`). Loader đếm và cảnh báo; physics mới phải thay bằng giá trị hữu hạn hợp lệ trước khi giải động lực học.
- Tổng **573 tham chiếu `Content`** trong các model được audit: **535 cần mạng** (`rbxassetid://` / URL), **14 tìm thấy cục bộ**, **24 thiếu cục bộ**. Một client offline tự viết không thể hiển thị đầy đủ nếu thiếu lớp tải/cache asset hợp lệ.

## 4. Kế hoạch texture cho GPU Apple

- **Toàn bộ 66 KTX1/DDS** parse được (55 nén block): tổng dung lượng GPU native **11.659.677 B** so với tương đương RGBA8 (kèm mip) **70.729.752 B** → nén block sẵn có tiết kiệm **59.070.075 B**.
- GPU iOS (PowerVR / Apple GPU) **không hỗ trợ BCn/DXT**:
  - KTX1 PVRTC2/PVRTC4 (26 file) → upload native `pvrtcRGBA_2BPP` / `pvrtcRGBA_4BPP`.
  - KTX1 ETC1 (12 file) → layout block tương thích tập con ETC2 RGB8 → `etc2_rgb8` (hoặc `_srgb` theo không gian màu).
  - DDS BCn / raw lớn → phải **transcode offline sang ASTC/PVRTC** hoặc giới hạn kích thước trước khi bung RGBA8; không được upload DXT thẳng lên `MTLTexture`.
- Kế hoạch trên `iPhone8,4` (SE1) và `iPad5,3` (Air 2) ở preset `very_low`: `NativeCompressed` 26, `NativeEtc2FromEtc1` 12, `NativeUncompressed` 10, `ExpandUncompressedCapped` 10, `TranscodeToPvrtcOrAstc` 8. Ước tính GPU **4.234.857 B** thay vì **31.217.736 B** RGBA8 → tiết kiệm **26.982.879 B** (chưa tính chi phí transcode offline cho 8 file DDS lớn, ví dụ `explosion01_core_main.dds` 256² → `astc_4x4_ldr` 87.408 B thay vì 349.524 B RGBA8+mips).

## 5. Mesh, shader, FastFlag

- **43 `.mesh`**: 42 bản `version 2.00` (nhị phân có LOD/stream theo header v2) và 1 bản `version 4.01`. Workspace hiện nhận diện magic/version và đưa vào catalog/export; **chưa có bộ giải mã tam giác v2/v4 hoàn chỉnh**, nên `LowSpecFitReport` để `triangles = unknown` thay vì bịa số lượng tam giác.
- **`shaders_metal_ios.pack`**: magic `RBXS`, 17.996.450 B, chứa Metal shader đã biên dịch gắn với ABI uniform/pipeline của `RobloxLib`. Không có mã nguồn MSL tương ứng trong IPA; engine mới cần shader MSL tự viết (mẫu tối thiểu: `ios/LowSpecCore/Shaders/LowSpecSprite.metal`).
- **FastFlag dictionary** (`ios/shared_compression_dictionaries/...dict`) và `content/configs/*.json`, `ExtraContent/LuaPackages/*.json`: là dữ liệu cấu hình/từ điển nén của engine gốc; có thể đọc để tham khảo hành vi/cờ, nhưng không tự động bật tắt được tính năng nào trong engine Rust mới nếu chưa implement tính năng đó.
