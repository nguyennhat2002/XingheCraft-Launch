# Xinghe Launcher 0.13.16 — Báo cáo phát hành

Ngày: 2026-12-01

## Trạng thái

**Bản vá 0.13.16 đã hoàn tất và kiểm chứng local; chờ CI Build → Smoke → Publish.**

- Bản public ổn định gần nhất trước bản này: `v0.13.15` (Publish xanh lần đầu).
- N-1 của `0.13.16` là **`v0.13.15`** — lần đầu Smoke kiểm tra rollback về một bản vừa phát hành qua gate đầy đủ.
- Không tag nào bị di chuyển hoặc xóa.

## Thay đổi

1. **Logo trong Settings:** header trước đây vẽ `Glyph::Star` chung chung; nay dùng đúng texture
   thương hiệu `xinghe-logo-blue` qua `style::paint_logo` (X–tàu vũ trụ xanh, nền trong suốt),
   cùng logo với header chính và icon ứng dụng. Có test chống tái phát: Settings phải vẽ mesh
   của texture `xinghe-logo-blue`.
2. **Tiếng Việt:** thêm `vi` / "Tiếng Việt" vào danh sách ngôn ngữ; cột dịch thứ 11 cho toàn bộ
   60 khóa hiện có; 18 khóa mới cho các chuỗi Settings/Diagnostics trước đây chỉ có tiếng Anh:
   Chẩn đoán, Sao chép chẩn đoán, Mở thư mục log, Mặc định hệ thống, mô tả thư mục cài đặt,
   ZIP di động, Bộ cài Windows (MSI), mô tả định dạng cập nhật, Cập nhật Xinghe Launcher,
   Kho GitHub, gợi ý/mô tả nguồn phát hành, chu kỳ kiểm tra 12 phút, "Quay về phiên bản",
   thông báo nhập kho phát hành, và ba trạng thái ghi log (Đang ghi log / Không ghi được log / Lỗi ghi log).
3. `diagnostics_status_text` nhận ngôn ngữ hiện hành; các nút/nhãn Settings đều đi qua `i18n::tr`.
4. Test mới: logo trong Settings, nhãn Settings tiếng Việt, danh sách ngôn ngữ + từ vựng cốt lõi,
   và test duyệt toàn bộ khóa × toàn bộ ngôn ngữ để bắt mảng dịch thiếu phần tử.

## Kiểm chứng local

| Hạng mục | Kết quả |
|---|---|
| `cargo fmt --check` | PASS |
| Clippy `-D warnings` | PASS |
| Test suite | **418 passed, 0 failed** (127 lib + 291 binary) |
| Task 10 harness | 38 pass, static 0 |
| Normal/Rollback MSI verify | PASS (ProductVersion 0.13.16, UpgradeCode cố định) |
| Screenshot Settings vi, dark + light | PASS, footer `V0.13.16`, logo đúng |
| `--smoke` cô lập | PASS 8/8 |
| Dữ liệu người dùng | Không bị chạm; kiểm tra native dùng thư mục cách ly |

## Artifact local 0.13.16

| Artifact | SHA-256 |
|---|---|
| EXE `0.13.16` (payload MSI) | `2d7a82b0efb7b1721fc9262752141f04281ae73757365a9f3a920f932c8349f7` |
| `xinghe-launcher-windows-x64-0.13.16.msi` | `c147a7ddcae95c2aa56085716c5946eef31ba2fc23bbd82d3d7f0fda2b46e633` |
| `xinghe-launcher-windows-x64-0.13.16-rollback.msi` | `f1ad9fbae6a9f4a2915b84d80ef4b44b4e3e3cb19b8c87869ec99117b757f878` |

- ProductCodes: `{E19BD310-C763-4C98-8B71-451CB148A534}` (Normal) và
  `{C208D30E-917A-4C41-BCD3-FED6F335A1DE}` (Rollback)
- UpgradeCode cố định: `{CA57A217-82E7-4C05-BE41-A070B8FDD745}`
- Payload hai MSI khớp EXE `2d7a82b0…`; EXE chứa chuỗi `0.13.16`.

Screenshot:
`.superpowers/sdd/2026-11-30-launcher-0138-upgrade-safety/task-19-vi-settings-dark-0.13.16.png`
`.superpowers/sdd/2026-11-30-launcher-0138-upgrade-safety/task-19-vi-settings-light-0.13.16.png`

## Gate còn lại

1. CI Build → Smoke → Publish cho tag `v0.13.16`.
2. Xác nhận GitHub Release `v0.13.16` public, đủ Normal, Rollback, `SHA256SUMS.txt`, digest hợp lệ.
3. Xác nhận rollout thật 0.13.15 → 0.13.16 và rollback về 0.13.15 trong app.

L3 security review chạy lại cho commit 0.13.16 trước push.
