# Xinghe Launcher 0.13.10 — Báo cáo phát hành

Ngày: 2026-12-01

## Trạng thái

**Bản vá 0.13.10 đã hoàn tất và kiểm chứng local; chờ CI Build → Smoke → Publish.**

- Bản public ổn định gần nhất: `v0.13.7`.
- Hai tag `v0.13.8` và `v0.13.9` đã push nhưng workflow thất bại trước Publish nên không có GitHub Release.
- `0.13.10` chứa toàn bộ thay đổi 0.13.8 đã duyệt cùng hai bản sửa CI.
- Không xóa/di chuyển tag cũ; không cài/gỡ MSI trên máy người dùng; không ghi đè clipboard.
- N-1 hiện là `v0.13.7` vì chưa có release 0.13.8/0.13.9.

## Hai lỗi CI đã sửa

1. **0.13.8:** job Smoke dừng ở bước build Rollback N-1. Builder xóa `CARGO_NET_OFFLINE` bằng null; trên PowerShell 7 biến thành chuỗi rỗng và Cargo từ chối. Đã đổi sang `CARGO_NET_OFFLINE=false` tường minh, khôi phục biến an toàn và tăng độ bền cleanup.
2. **0.13.9:** job Smoke dừng vì workflow truyền đường dẫn asset tương đối (`current-assets\...`) trong khi smoke yêu cầu absolute path. Đã đổi cả bốn đường dẫn sang `Join-Path $env:GITHUB_WORKSPACE ...` và thêm regression chạy chính step workflow với `-WhatIf`.

## Phạm vi

1. Rollback an toàn về đúng stable N-1; không fallback N-2; không tự rollback.
2. Kiểm tra canonical URL, kích thước và SHA-256 trước cache/cài đặt.
3. Diagnostics, rolling logs, redaction, snapshot, Copy diagnostics.
4. Background/tray không repaint khi ẩn rảnh; package đã tải xong không bị coi là worker.
5. Dual MSI Normal/Rollback, fixed UpgradeCode, ProductCode mới.
6. CI ba job Build → Smoke → Publish; real-process smoke N-1 → Current → N-1.
7. Backfill Rollback 0.13.7 additive; không ghi đè MSI/asset cũ.
8. Signing không có trong workflow; cả hai MSI unsigned.

## Kiểm chứng local

| Hạng mục | Kết quả |
|---|---|
| `cargo fmt --check` | PASS |
| Clippy `-D warnings` | PASS |
| Test suite | **414 passed, 0 failed** (127 lib + 287 binary) |
| Task 10 harness | 34 pass, 17 run blocks, static 0 |
| N-1 Rollback builder đầy đủ | PASS, cleanup sạch |
| Smoke workflow path `-WhatIf` | PASS, không tạo WorkDir |
| Normal/Rollback MSI verify | PASS |
| Screenshot Settings zh-CN dark | PASS, header/footer 0.13.10 |
| `--smoke` cô lập | PASS 8/8 |

## Artifact local 0.13.10

| Artifact | SHA-256 |
|---|---|
| EXE `0.13.10` | `53419db813b12d197b4237d38533c9114bce76d187742c1f52d33f1f19b50d1c` |
| `xinghe-launcher-windows-x64-0.13.10.msi` | `c185cb4700776d0e0ad19222f13f11a80380272f40938e9cc18c985dc875a0e5` |
| `xinghe-launcher-windows-x64-0.13.10-rollback.msi` | `54fa4074c6a5c5ed13ade8e8e130a4cb4874543c5ec270452ee64cfad1e319ee` |

- ProductCodes: `{2B0BB5CF-AE3B-4075-9A15-7A1B029C9462}` và
  `{C757F33B-C5D5-4EFD-BF56-F638A8C75B6C}`
- UpgradeCode cố định: `{CA57A217-82E7-4C05-BE41-A070B8FDD745}`
- Payload hai MSI khớp EXE `53419db8…`.
- Asset/MSI 0.13.7 trên GitHub không bị sửa.

Screenshot:
`.superpowers/sdd/2026-11-30-launcher-0138-upgrade-safety/task-13-native/screenshot-settings-dark-zh.png`

## Gate còn lại

1. CI Build → Smoke → Publish cho tag `v0.13.10`.
2. Xác nhận GitHub Release có đúng Normal, Rollback, `SHA256SUMS.txt`, digest hợp lệ.
3. Xác nhận backfill Rollback 0.13.7 additive.
4. Cài thử/upgrade thật và kiểm tra update 0.13.7 → 0.13.10.

L3 security review đã chạy sạch cho từng commit trước push; bản 0.13.10 sẽ qua gate L3 riêng trước khi tag.
