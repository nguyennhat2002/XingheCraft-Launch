# Xinghe Launcher 0.13.13 — Báo cáo phát hành

Ngày: 2026-12-01

## Trạng thái

**Bản vá 0.13.13 đã hoàn tất và kiểm chứng local; chờ CI Build → Smoke → Publish.**

- Bản public ổn định gần nhất: `v0.13.7`.
- Các tag `v0.13.8` … `v0.13.12` đã push nhưng workflow thất bại trước Publish nên không có GitHub Release.
- `0.13.13` chứa toàn bộ thay đổi 0.13.8 đã duyệt cùng năm bản sửa CI.
- N-1 là `v0.13.7` vì chưa có release 0.13.8–0.13.12.

## Năm lỗi CI đã sửa

1. **0.13.8:** `CARGO_NET_OFFLINE` bị đặt rỗng trên PowerShell 7. Đã đặt rõ `false`, khôi phục biến an toàn và tăng độ bền cleanup.
2. **0.13.9:** Workflow truyền đường dẫn MSI tương đối cho smoke. Đã dùng `$env:GITHUB_WORKSPACE` và thêm regression chạy step workflow với `-WhatIf`.
3. **0.13.10:** Runner không có OpenGL 2.0. Smoke dùng Mesa3D `26.3.1` software OpenGL bản pin SHA-256, app-local, `GALLIUM_DRIVER=llvmpipe`.
4. **0.13.11:** Copy đè `opengl32.dll` đang bị process cũ giữ. Deploy Mesa nay idempotent, bỏ qua DLL giống nguồn, có test khóa file.
5. **0.13.12:** Hai P/Invoke alias `IsWindowVisibleNative`/`IsWindowNative` thiếu `EntryPoint`, nên `IsWindowVisible`/`IsWindow` lỗi trên runner. Đã khai báo đúng entry point và thêm test gọi thực tế hai hàm Win32.

## Phạm vi 0.13.13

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
| Win32 `IsWindowVisible`/`IsWindow` | PASS trên user32 thực |
| Mesa redeploy với file bị khóa | PASS |
| Normal/Rollback MSI verify | PASS |
| Screenshot Settings zh-CN dark | PASS, header/footer 0.13.13 |
| `--smoke` cô lập | PASS 8/8 |

## Artifact local 0.13.13

| Artifact | SHA-256 |
|---|---|
| EXE `0.13.13` | `7562d10303801133c0121d8cdfad3f717900c8d0d88ceff92fb9e497955fc545` |
| `xinghe-launcher-windows-x64-0.13.13.msi` | `2ae6c48824d0bb46ad6edc15b1ee8dd0df35154abdfef6c746752dab1dc772e4` |
| `xinghe-launcher-windows-x64-0.13.13-rollback.msi` | `c025419fc9c1fd3ea94a1d9871ebc9319d18008cb873e941f7143ffa7a9c0c4a` |

- ProductCodes: `{5D003947-308B-465B-ACC4-5ABC8AED4BD9}` và
  `{25AA44AD-8178-4D10-8B63-81D55862379B}`
- UpgradeCode cố định: `{CA57A217-82E7-4C05-BE41-A070B8FDD745}`
- Payload hai MSI khớp EXE `7562d103…`.
- Asset/MSI 0.13.7 trên GitHub không bị sửa.

Screenshot:
`.superpowers/sdd/2026-11-30-launcher-0138-upgrade-safety/task-16-native/screenshot-settings-dark-zh.png`

## Gate còn lại

1. CI Build → Smoke → Publish cho tag `v0.13.13`.
2. Xác nhận GitHub Release đủ Normal, Rollback, `SHA256SUMS.txt`, digest hợp lệ.
3. Xác nhận backfill Rollback 0.13.7 additive.
4. Cài thử/upgrade thật và kiểm tra update 0.13.7 → 0.13.13.

L3 security review chạy lại cho commit 0.13.13 trước push. Mesa chỉ dùng trong job Smoke; app phát hành không kèm Mesa.
