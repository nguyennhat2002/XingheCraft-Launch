# Xinghe Launcher 0.13.19 — Báo cáo phát hành

Ngày: 2026-12-01

## Trạng thái

**Bản vá 0.13.19 đã hoàn tất và kiểm chứng local; chờ CI Build → Smoke → Publish.**

- Bản public trước đó: `v0.13.18`; N-1 của `0.13.19` là **`v0.13.18`**.
- Động lực: CutCraft 0.1.0 chỉ phát hành ZIP, trong khi setting mặc định là MSI. Bản này cho phép
  cài đặt lần đầu tự fallback MSI ↔ ZIP; bản cập nhật vẫn giữ đúng định dạng đã cài.

## Thay đổi

1. **Backend:** thêm `fallback_package_format` và `install_format(release, preferred, installed_kind)`:
   - Nếu app đã cài: chỉ dùng định dạng của bản đã cài; release không có định dạng đó → fail closed
     (không âm thầm chuyển định dạng, tránh bản cài trùng).
   - Nếu cài lần đầu: dùng định dạng trong Settings; nếu release chỉ có định dạng kia thì fallback.
   - Không có asset Windows x64 hợp lệ nào → vẫn báo lỗi như cũ.
2. **UI:** `install()` dùng `install_format` thay vì kiểm tra cứng `select_asset`; setting format
   được cập nhật theo định dạng thực tế trước khi spawn install.
3. **Tài liệu:** `docs/app-pipeline.md` ghi rõ quy tắc fallback cho cài mới và fail-closed cho update.
4. **Test:** thêm test chọn định dạng (ưu tiên bản đã cài; fallback ZIP khi preferred MSI; fallback
   MSI khi preferred portable; fail khi không có asset Windows nào).

## Kiểm chứng local

| Hạng mục | Kết quả |
|---|---|
| `cargo fmt --check` | PASS |
| Clippy `-D warnings` | PASS |
| Test suite | **430 passed, 0 failed** (128 lib + 302 binary) |
| Task 10 harness | 38 pass, static 0 |
| Normal/Rollback MSI verify | PASS (ProductVersion 0.13.19, UpgradeCode cố định) |
| Screenshot + `--smoke` cô lập | PASS 8/8 |
| CutCraft v0.1.0 | Release public, digest `sha256:2cc432f4…5b58a`, catalog live đã có entry |

## Artifact local 0.13.19

| Artifact | SHA-256 |
|---|---|
| EXE `0.13.19` (payload MSI) | `e2b6bb285029fe7349a544ef5e06b9c19c330ee4be84f0232593f052fdf04e16` |
| `xinghe-launcher-windows-x64-0.13.19.msi` | `8ad873a482656ae1ce4d8a5240bb38bffa0f77be96fe3ac62c3f78231fd39395` |
| `xinghe-launcher-windows-x64-0.13.19-rollback.msi` | `026669378bf76b09656a963f8de28f54058d8d5f8ff85355cb7290f388727419` |

- ProductCodes: `{DEE2C64E-CCAA-444C-B126-307D6590FE64}` (Normal) và
  `{59B2AFEB-2D2F-4705-B3E3-93D82B540166}` (Rollback)
- UpgradeCode cố định: `{CA57A217-82E7-4C05-BE41-A070B8FDD745}`
- Payload hai MSI khớp EXE `e2b6bb28…`.

Screenshot:
`.superpowers/sdd/2026-11-30-launcher-0138-upgrade-safety/task-23-main-0.13.19.png`

## Gate còn lại

1. CI Build → Smoke → Publish cho tag `v0.13.19`; xác nhận release public đủ 3 asset/digest.
2. Sau khi cập nhật launcher lên 0.13.19: CutCraft xuất hiện trong catalog; Install không cần đổi
   setting Portable ZIP nữa (fallback khi release chỉ có ZIP).
3. Khi CutCraft 0.1.0 được cài, kiểm tra Open và cập nhật lên bản CutCraft sau này giữ đúng ZIP.

L3 security review chạy lại cho commit 0.13.19 trước push.
