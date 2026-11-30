# Xinghe Launcher 0.13.17 — Báo cáo phát hành

Ngày: 2026-12-01

## Trạng thái

**Bản vá 0.13.17 (mục 5 bản gọn) đã hoàn tất và kiểm chứng local; chờ CI Build → Smoke → Publish.**

- Bản public trước đó: `v0.13.16`; N-1 của `0.13.17` là **`v0.13.16`**.
- Không thêm intro/animation; đúng yêu cầu "nhẹ GPU".
- Không tag nào bị di chuyển hoặc xóa.

## Phạm vi: keyboard, focus, high-DPI, accessibility nhẹ

### Keyboard + focus
- Tab/Shift+Tab và phím mũi tên duyệt focus giữa các control (egui focus system); Enter/Space kích hoạt control đang focus (egui fake primary click cho `Sense::click`).
- Viền focus 2px màu accent, tương phản cả dark/light, cho: nút custom (primary/non-primary), icon button, card (version/GitHub/details), checkbox, ComboBox và nút Cancel/Confirm của dialog Rollback.
- Esc hoặc click nền đóng modal (Modal `should_close`); riêng Settings nay **lưu state** khi đóng bằng Esc/backdrop, và chỉ đóng nếu dialog chưa bị thay bằng dialog khác.
- Focus được trả về control đã mở dialog khi dialog đóng.
- Nút menu "…" có nhãn accessibility "More actions"; icon button và card đã có `WidgetInfo::labeled`; eframe bật feature `accesskit` nên screen reader nhận được tên/role.

### High-DPI
- Thêm test render Settings ở 1.25×, 1.5×, 2.0× (`pixels_per_point` + screen point tương ứng); xác nhận tiêu đề, footer và toàn bộ text nằm trong cửa sổ.
- Không cần sửa production code cho DPI; layout dùng point và ScrollArea co giãn đúng.

### Motion
- Không thêm animation/intro; giữ spinner/toast hiện có; chế độ ẩn vẫn không repaint.

## Kiểm chứng local

| Hạng mục | Kết quả |
|---|---|
| `cargo fmt --check` | PASS |
| Clippy `-D warnings` | PASS |
| Test suite | **422 passed, 0 failed** (127 lib + 295 binary) |
| Test mới | Tab focus + Enter/Space activation; focus ring accent; Esc đóng Settings và lưu; layout 1.25/1.5/2.0× |
| Task 10 harness | 38 pass, static 0 |
| Normal/Rollback MSI verify | PASS (ProductVersion 0.13.17, UpgradeCode cố định) |
| Screenshot main + Settings vi | PASS, footer `V0.13.17` |
| `--smoke` cô lập | PASS 8/8 |
| Dữ liệu người dùng | Không bị chạm; kiểm tra native dùng thư mục cách ly |

## Artifact local 0.13.17

| Artifact | SHA-256 |
|---|---|
| EXE `0.13.17` (payload MSI) | `d7f0ac521b95737860e09a4839b3ac45f810d25e68e1b74e95a9bd0ffc4464ff` |
| `xinghe-launcher-windows-x64-0.13.17.msi` | `1beec8723e6d1da71056b9ffa93e1b36b2716b4ddfe08bd0d183572e5a8b5c22` |
| `xinghe-launcher-windows-x64-0.13.17-rollback.msi` | `b4437ac099d4fd37742d4af90a39a5b40a610ff30373564a462067f1aae85db8` |

- ProductCodes: `{0EAC7BFC-E8D8-4B83-B7B1-650DC0AECD53}` (Normal) và
  `{C0B733E9-1188-400C-82E6-3DA32996EBB7}` (Rollback)
- UpgradeCode cố định: `{CA57A217-82E7-4C05-BE41-A070B8FDD745}`
- Payload hai MSI khớp EXE `d7f0ac52…`.

Screenshot:
`.superpowers/sdd/2026-11-30-launcher-0138-upgrade-safety/task-21-main-0.13.17.png`
`.superpowers/sdd/2026-11-30-launcher-0138-upgrade-safety/task-21-settings-vi-0.13.17.png`

## Gate còn lại

1. CI Build → Smoke → Publish cho tag `v0.13.17`.
2. Xác nhận GitHub Release `v0.13.17` public, đủ Normal, Rollback, `SHA256SUMS.txt`, digest hợp lệ.
3. Xác nhận `v0.13.16` giữ nguyên asset và là N-1 của smoke.

L3 security review chạy lại cho commit 0.13.17 trước push.
