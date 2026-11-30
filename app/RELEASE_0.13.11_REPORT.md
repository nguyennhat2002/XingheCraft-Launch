# Xinghe Launcher 0.13.11 — Báo cáo phát hành

Ngày: 2026-12-01

## Trạng thái

**Bản vá 0.13.11 đã hoàn tất và kiểm chứng local; chờ CI Build → Smoke → Publish.**

- Bản public ổn định gần nhất: `v0.13.7`.
- Các tag `v0.13.8`, `v0.13.9`, `v0.13.10` đã push nhưng workflow thất bại trước Publish, nên không có GitHub Release.
- `0.13.11` chứa toàn bộ thay đổi 0.13.8 đã duyệt cùng ba bản sửa CI.
- N-1 là `v0.13.7` vì chưa có release 0.13.8/0.13.9/0.13.10.

## Ba lỗi CI đã sửa

1. **0.13.8:** Builder để `CARGO_NET_OFFLINE` thành chuỗi rỗng trên PowerShell 7, làm `cargo fetch` lỗi 101. Đã đặt rõ `CARGO_NET_OFFLINE=false`, khôi phục biến an toàn và tăng độ bền cleanup.
2. **0.13.9:** Workflow truyền đường dẫn MSI tương đối cho smoke, trong khi smoke yêu cầu absolute path. Đã dùng `$env:GITHUB_WORKSPACE` cho cả bốn asset và thêm regression chạy step workflow với `-WhatIf`.
3. **0.13.10:** App thoát mã 1 trên runner vì `egui_glow requires opengl 2.0+` (runner không có GPU/OpenGL). CI Smoke nay tải Mesa3D software OpenGL bản pin `26.3.1` với SHA-256 cố định, giải nén `opengl32.dll` + `libgallium_wgl.dll` bằng Windows tar, copy app-local sau mỗi lần cài MSI, tạo `.local`, và chạy với `GALLIUM_DRIVER=llvmpipe`. Đã xác nhận app load đúng DLL Mesa app-local.

## Phạm vi 0.13.11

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
| Task 10 harness | 35 pass, 17 run blocks, static 0 |
| Mesa app-local | PASS, load đúng `opengl32.dll` và `libgallium_wgl.dll` từ thư mục app |
| Smoke workflow `-WhatIf` | PASS, không tạo WorkDir |
| Normal/Rollback MSI verify | PASS |
| Screenshot Settings zh-CN dark | PASS, header/footer 0.13.11 |
| `--smoke` cô lập | PASS 8/8 |

## Artifact local 0.13.11

| Artifact | SHA-256 |
|---|---|
| EXE `0.13.11` | `a34bc5e3bb717492ced8cb6f0e5cf30fbb159e0a435d536c23ecf4eb6897e6b0` |
| `xinghe-launcher-windows-x64-0.13.11.msi` | `2d24588bb71079b97717dd51af86bf3e4bcc191caa305344941f83592f8d3b78` |
| `xinghe-launcher-windows-x64-0.13.11-rollback.msi` | `f3a407614c5153dcf58504ad78ad4e891bb47901deeba4efc2e6030060b3674b` |

- ProductCodes: `{9B4AE067-3A2F-4692-BCF2-9E92A1BB5370}` và
  `{2715190E-18EC-48DC-9702-2A4E1943C69B}`
- UpgradeCode cố định: `{CA57A217-82E7-4C05-BE41-A070B8FDD745}`
- Payload hai MSI khớp EXE `a34bc5e3…`.
- Asset/MSI 0.13.7 trên GitHub không bị sửa.

Screenshot:
`.superpowers/sdd/2026-11-30-launcher-0138-upgrade-safety/task-14-native/screenshot-settings-dark-zh.png`

## Gate còn lại

1. CI Build → Smoke → Publish cho tag `v0.13.11`.
2. Xác nhận GitHub Release có đủ Normal, Rollback, `SHA256SUMS.txt` và digest hợp lệ.
3. Xác nhận backfill Rollback 0.13.7 additive.
4. Cài thử/upgrade thật và kiểm tra update 0.13.7 → 0.13.11.

L3 security review chạy lại cho từng commit trước push. Mesa chỉ dùng trong job Smoke trên runner không GPU; app phát hành cho người dùng không kèm Mesa và vẫn dùng OpenGL hệ thống.
