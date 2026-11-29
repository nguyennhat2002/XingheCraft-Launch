# Báo cáo triển khai UI Galaxy

Ngày: 2026-11-29

Trạng thái: Đã hoàn tất source, kiểm thử, ảnh chụp và review độc lập; không còn finding.

## 1. Phạm vi đã thực hiện

- Chuyển giao diện từ hướng mộc mạc sang Galaxy/thiên hà với nền tinh vân tĩnh.
- Giữ nguyên information architecture, navigation, controls và các luồng cập nhật/cài đặt/gỡ cài đặt.
- Không thêm animation, realtime blur hay ứng dụng demo vào catalog production.
- Catalog production vẫn trống; các fixture dùng để chụp ảnh đã được gỡ khỏi source.
- Không đụng tới cơ chế giữ bản cài đặt cũ, chữ ký số, GitHub Release hay tag; MSI chỉ được cập nhật icon Apps & Features.

## 2. Thay đổi chính

### Hệ thống hình ảnh

- Palette Dark và Light theo hướng Galaxy, giữ nguyên ba nhóm font Inter, Archivo Display và Geist Mono.
- Nhúng hai nền PNG tĩnh 1792×1024, decode một lần và cache `TextureHandle` trong egui context.
- Vẽ nền toàn màn hình bằng UV crop kiểu cover, không méo ảnh.
- Chuyển banner, card, table, detail, settings, release history, dialog và toast sang surface bo góc Galaxy.
- Thêm orbital arc/filament mảnh và star node làm điểm nhận diện.
- Nút chính dùng gradient mesh; giữ nguyên kích thước và bố cục.

### Icon ứng dụng Windows

- Dùng chung logo X–tàu xanh dương trong suốt cho header, cửa sổ, tray, executable và MSI.
- Tạo ICO đa kích thước 16, 24, 32, 48, 64, 128 và 256 px; căn giữa logo ngang trên canvas vuông trong suốt.
- Nhúng ICO vào executable qua `app/build.rs` và `winresource`; Apps & Features dùng cùng icon qua `ARPPRODUCTICON` trong `app/wix/main.wxs`.
- Kiểm tra MSI thực tế: icon trích xuất khớp SHA-256 asset và executable trong MSI trùng byte-for-byte với bản release.

### Sửa lỗi theme

- Đặt `ThemePreference` trước khi tùy biến style.
- Reset và tùy biến đồng thời cả `Theme::Dark` và `Theme::Light`, tránh frame đầu bị đổi sang Light style mặc định khi Windows đang dùng System theme.
- Bỏ `desktop::system_dark` không còn cần thiết; `winreg` vẫn được giữ cho start-at-login.

### Khắc phục finding cuối

- Light HUD/faint chuyển từ `#647797` sang `#566980`.
- Nhãn phiên bản trên card dùng `readable_color`, bảo đảm alpha 255 và contrast tối thiểu 4,5:1 trên cả surface thường và surface hover.
- Nhãn Sort có nền `well` bo góc để không phụ thuộc độ sáng của nebula phía sau.
- Nút chính có viền focus/pressed 2 px dùng màu chữ nút; nhãn dài được cắt bằng ellipsis trên một dòng, còn tooltip giữ nguyên nội dung đầy đủ kể cả khi nút disabled.
- Nút chính tùy biến đồng bộ `interact_cursor` khi hover, giống `egui::Button` chuẩn.
- Badge thông báo dùng cặp `inverted`/`on_inverted`, bảo đảm contrast chữ ≥ 4,5:1 ở cả Dark và Light.

## 3. Kiểm chứng contrast

Phép đo dùng relative luminance WCAG trên màu thực tế và background PNG đã nhúng.

| Vùng chữ | Trước | Sau |
|---|---:|---:|
| Light header, `muted` trên overlay 0,90 | — | 5,206:1 |
| Light footer, `faint` trên overlay 0,92 | 3,829:1 | 4,753:1 |
| Dark header, `muted` trên overlay 0,90 | — | 7,166:1 |
| Dark footer, `faint` trên overlay 0,92 | — | 4,972:1 |
| Card version label | Có thể giảm alpha và contrast | ≥ 4,5:1, alpha 255 |
| Viền focus/pressed nút chính | Dark 1,35–1,99:1; Light 1,15–4,18:1 | ≥ 3,94:1 trên mọi đầu gradient |
| Badge thông báo | Dark 2,14:1; Light 4,10:1 | Dark 13,151:1; Light 14,317:1 |

Ba regression test đầu tiên đã được xác nhận RED trước khi sửa: contrast viền focus/pressed, contrast badge và giới hạn nhãn nút dài. Hai test hành vi Low tiếp theo cũng đã RED đúng: thiếu cursor hover theo cấu hình và thiếu tooltip đầy đủ trên nút disabled. Sau sửa, cả năm đều GREEN; test render kiểm tra màu thực tế, gradient thực tế, cursor và tooltip thực tế, không chỉ kiểm tra hằng số palette.

Đã xác minh trực tiếp implementation `Color32::gamma_multiply`: phép chuyển float sang `u8` saturates, không wrap và không biến alpha 255 thành 63. Phần cảnh báo wrap/alpha của review trước đó không đúng; chỉ có vấn đề contrast/opacity thật ở Light đã được sửa.

## 4. Kiểm thử tự động

Các lệnh đã chạy trên source cuối:

```text
cargo fmt --all --manifest-path app/Cargo.toml
cargo fmt --all --manifest-path app/Cargo.toml -- --check
cargo test --locked --manifest-path app/Cargo.toml
cargo clippy --locked --manifest-path app/Cargo.toml --all-targets -- -D warnings
cargo build --locked --manifest-path app/Cargo.toml
./app/target/debug/xinghe-launcher.exe --smoke
git -c safe.directory=D:/XINGHECRAFTLAUNCH diff --check
```

Kết quả:

- Library tests: 126 passed, 0 failed.
- Binary tests: 112 passed, 0 failed.
- Tổng: 238 passed, 0 failed.
- Doc-tests: 0.
- Clippy: pass với `-D warnings`.
- Build: pass.
- Smoke: pass toàn bộ `diagnostic-isolation`, `empty-catalog`, `hidden`, `language`, `search`, `settings`, `table`, `theme`.
- `git diff --check`: không có lỗi whitespace.

Regression test màu Light cũ đã được xác nhận RED trước khi khôi phục màu mới và chạy GREEN. Test focus/pressed hiện render nút thật và lấy hai đầu gradient từ `Shape::Mesh` thực tế ở cả Dark và Light, thay vì lặp lại màu từ production.

## 5. Kiểm tra giao diện

Đã chạy binary native và kiểm tra ảnh chụp:

- Catalog Dark 1120×760.
- Catalog Light 1120×760.
- Settings Dark 1120×760.
- Settings Light 1120×760.
- Catalog Dark ở kích thước tối thiểu 720×500.
- Grid/card và detail Dark/Light bằng fixture tạm, sau đó fixture đã được gỡ.

Ảnh production cuối:

- `vibe_images/xinghe-galaxy-final-catalog-dark.png`
- `vibe_images/xinghe-galaxy-final-catalog-light.png`
- `vibe_images/xinghe-galaxy-final-settings-dark.png`
- `vibe_images/xinghe-galaxy-final-settings-light.png`
- `vibe_images/xinghe-galaxy-final-catalog-min-dark.png`

Các ảnh fixture/debug tạm đã được xóa; chỉ giữ demo đã duyệt, ảnh production cuối và nền nguồn.

## 6. Review độc lập

- Lượt review cuối tập trung vào ba Low fix: tooltip disabled, hover cursor và test contrast focus/pressed trên gradient thực tế.
- Review icon Windows không tìm thấy lỗi Critical/Important; góp ý Low về việc chỉ kiểm tra khung 256 px đã được sửa bằng test decode và kiểm tra cả 7 khung.
- Không còn finding Critical, Important, Minor hay Low trong phạm vi được review.
- Xác nhận các call path install/update/remove không thay đổi; catalog production vẫn trống.
- Không có thay đổi signing, GitHub Release hay tag; packaging MSI chỉ thêm icon Apps & Features.
- Reviewer chỉ đọc source, không chỉnh sửa file hoặc chạy hành động phát hành.

## 7. Tài nguyên và trạng thái repository

Các asset production:

- `app/assets/images/galaxy-nebula-dark.png` — 1792×1024, khoảng 1,7 MB, SHA-256 `7e6c6bd1176ae2a14a083f4bd9da152952975c47e41af3ad19130c4ffe618661`.
- `app/assets/images/galaxy-nebula-light.png` — 1792×1024, khoảng 503 KB, SHA-256 `db22741f00f2b2aa523611e29dacb4534040fa8000df3adf3b9966231920f72e`.
- `app/assets/images/xinghe-logo-blue.png` — logo X–tàu xanh dương trong suốt, SHA-256 `34e7b93a049ddfbbea6c7f3865b575a26bb38563167d3bb97c9440535b615ef1`.
- `app/assets/images/xinghe-logo-blue.ico` — icon Windows 7 kích thước, SHA-256 `67886e569d072f5ef951b99a55d655dfe85856c9edb3ab21a2d22199ecbdbe8b`.

Bộ thay đổi dành cho commit:

- `app/src/style.rs`, `app/src/ui.rs`, `app/src/desktop.rs`
- `app/Cargo.toml`, `app/Cargo.lock`, `app/build.rs`, `app/wix/main.wxs`
- Báo cáo và ảnh minh họa đã duyệt trong `UI_GALAXY_REPORT.md` và `vibe_images/`

Không đưa build output, state người dùng, credential hay artifact tạm vào commit.
