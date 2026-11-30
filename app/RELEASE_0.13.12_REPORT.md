# Xinghe Launcher 0.13.12 — Báo cáo phát hành

Ngày: 2026-12-01

## Trạng thái

**Bản vá 0.13.12 đã hoàn tất và kiểm chứng local; chờ CI Build → Smoke → Publish.**

- Bản public ổn định gần nhất: `v0.13.7`.
- Các tag `v0.13.8` … `v0.13.11` đã push nhưng workflow thất bại trước Publish nên không có GitHub Release.
- `0.13.12` chứa toàn bộ thay đổi 0.13.8 đã duyệt cùng bốn bản sửa CI.
- N-1 là `v0.13.7` vì chưa có release 0.13.8–0.13.11.

## Bốn lỗi CI đã sửa

1. **0.13.8:** `CARGO_NET_OFFLINE` bị đặt thành chuỗi rỗng trên PowerShell 7, làm `cargo fetch` lỗi 101. Đã đặt rõ `false`, khôi phục biến an toàn và tăng độ bền cleanup.
2. **0.13.9:** Workflow truyền đường dẫn MSI tương đối cho smoke. Đã dùng `$env:GITHUB_WORKSPACE` cho cả bốn asset và thêm regression chạy chính step workflow với `-WhatIf`.
3. **0.13.10:** App thoát vì runner không có OpenGL 2.0. CI Smoke nay dùng Mesa3D `26.3.1` software OpenGL bản pin SHA-256, copy app-local và chạy với `GALLIUM_DRIVER=llvmpipe`.
4. **0.13.11:** Lần cài Current trong khi N-1 đang chạy cố ghi đè `opengl32.dll` đang bị process cũ giữ. Deploy Mesa nay idempotent: nếu DLL đích giống nguồn thì không ghi đè; có regression khóa file.

## Phạm vi 0.13.12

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
| Mesa redeploy với file bị khóa | PASS, không ghi đè DLL giống nguồn |
| Mesa app-local smoke | PASS 8/8 |
| Normal/Rollback MSI verify | PASS |
| Screenshot Settings zh-CN dark | PASS, header/footer 0.13.12 |
| `--smoke` cô lập | PASS 8/8 |

## Artifact local 0.13.12

| Artifact | SHA-256 |
|---|---|
| EXE `0.13.12` | `f670a27bd7e00683b57cfd5c17690c4d6a828de03a6e1bb955cdccae440ff5cf` |
| `xinghe-launcher-windows-x64-0.13.12.msi` | `108eb9ab3f5eb9609afbd977a5365cb4a6ad2814019e3d1cf088f3cc700e8742` |
| `xinghe-launcher-windows-x64-0.13.12-rollback.msi` | `4a0f7670d66e7f0ca2cc7e5a5ddc62a144fc46beed80144fe3030e60cadb4eba` |

- ProductCodes: `{612BE440-BC14-4088-BAA9-D6DA9FC62FE5}` và
  `{86065066-B9F9-4FA2-8931-46282A40AA01}`
- UpgradeCode cố định: `{CA57A217-82E7-4C05-BE41-A070B8FDD745}`
- Payload hai MSI khớp EXE `f670a27b…`.
- Asset/MSI 0.13.7 trên GitHub không bị sửa.

Screenshot:
`.superpowers/sdd/2026-11-30-launcher-0138-upgrade-safety/task-15-native/screenshot-settings-dark-zh.png`

## Gate còn lại

1. CI Build → Smoke → Publish cho tag `v0.13.12`.
2. Xác nhận GitHub Release đủ Normal, Rollback, `SHA256SUMS.txt`, digest hợp lệ.
3. Xác nhận backfill Rollback 0.13.7 additive.
4. Cài thử/upgrade thật và kiểm tra update 0.13.7 → 0.13.12.

L3 security review chạy lại cho commit 0.13.12 trước push. Mesa chỉ dùng trong job Smoke trên runner không GPU; app phát hành không kèm Mesa.
