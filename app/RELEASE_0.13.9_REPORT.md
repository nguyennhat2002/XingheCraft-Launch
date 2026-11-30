# Xinghe Launcher 0.13.9 — Báo cáo phát hành

Ngày: 2026-12-01

## Trạng thái

**Bản vá 0.13.9 đã hoàn tất và được kiểm chứng local; chờ CI Build → Smoke → Publish xác nhận.**

- Bản public ổn định trước đó: `v0.13.7`
- Tag `v0.13.8` đã được push nhưng workflow thất bại trước Publish, nên **không có release 0.13.8**.
- Bản phát hành hiện tại là `0.13.9`, chứa toàn bộ tính năng 0.13.8 đã duyệt cùng bản sửa CI.
- Không di chuyển/xóa tag `v0.13.8`; không cài/gỡ MSI trên máy người dùng; không ghi đè clipboard.

## Vì sao có 0.13.9

Workflow `v0.13.8` thất bại tại bước build Rollback N-1 trong job Smoke. Builder đặt `CARGO_NET_OFFLINE` thành giá trị rỗng trên PowerShell 7, khiến `cargo fetch` báo:

```text
error in environment variable CARGO_NET_OFFLINE: provided string was not true or false
```

Bản sửa:

- Đặt rõ `CARGO_NET_OFFLINE=false` trước khi fetch dependency N-1.
- Khôi phục biến môi trường bằng thao tác remove/set an toàn.
- Tăng độ bền cleanup cho temp root sau build lớn.
- Giữ nguyên logic chọn N-1, rollback, MSI và publish.

Vì `v0.13.8` đã là tag public, bản sửa được phát hành như patch `0.13.9` thay vì di chuyển tag.

## Phạm vi 0.13.9

1. Rollback an toàn về đúng stable N-1; không fallback N-2; không tự rollback.
2. Kiểm tra URL canonical, kích thước và SHA-256 trước cache/cài đặt.
3. Diagnostics, rolling logs, redaction, snapshot và Copy diagnostics.
4. Tối ưu chạy nền: không repaint khi ẩn/rảnh; package đã sẵn sàng không bị coi là worker đang chạy.
5. Dual MSI Normal/Rollback, fixed UpgradeCode, ProductCode mới.
6. CI ba job Build → Smoke → Publish; smoke thật N-1 → Current → N-1; publish chỉ sau smoke.
7. Backfill Rollback 0.13.7 additive, không ghi đè MSI/asset cũ.
8. Signing không có trong workflow; cả hai MSI là unsigned.

`0.13.9` chọn N-1 là `v0.13.7` vì `v0.13.8` không có GitHub Release ổn định.

## Kiểm chứng local

| Hạng mục | Kết quả |
|---|---|
| `cargo fmt --check` | PASS |
| Clippy `-D warnings` | PASS |
| Test suite | **414 passed, 0 failed** (127 lib + 287 binary) |
| Task 10 harness | 34 pass, 17 run blocks, static 0 |
| N-1 Rollback builder đầy đủ | PASS, cleanup sạch |
| Normal MSI verify | PASS |
| Rollback MSI verify | PASS |
| Screenshot Settings zh-CN dark | PASS, header/footer 0.13.9 |
| `--smoke` cô lập | PASS 8/8 |

## Artifact local 0.13.9

| Artifact | SHA-256 |
|---|---|
| EXE `0.13.9` | `e5e4d1972dd00f18e8b78645e2b3ff2114ec4f9d7efebcb00b724477c41c8fe6` |
| `xinghe-launcher-windows-x64-0.13.9.msi` | `13baf6df5391dca77b14fe55a665e4926ad73da4a7689f1699ccfaa353435e70` |
| `xinghe-launcher-windows-x64-0.13.9-rollback.msi` | `9fa113a826c42ad006afb4214470f3b298c5eea234e12cdfc94f5d8e6f1e5c8b` |

- ProductCodes: `{EDD963AF-2D7D-43A4-A7F9-0F046C5A5BC3}` và
  `{35B42C35-1724-4DC7-B16C-1D56BB9AE1CE}`
- UpgradeCode cố định: `{CA57A217-82E7-4C05-BE41-A070B8FDD745}`
- Payload hai MSI khớp EXE `e5e4d197…`.
- MSI 0.13.7 trên release cũ không bị sửa.

Screenshot:
`.superpowers/sdd/2026-11-30-launcher-0138-upgrade-safety/task-12-native/screenshot-settings-dark-zh.png`

## Gate còn lại

1. CI Build → Smoke → Publish cho tag `v0.13.9`.
2. Xác nhận GitHub Release có đúng Normal, Rollback, `SHA256SUMS.txt` và digest hợp lệ.
3. Xác nhận backfill Rollback 0.13.7 additive.
4. Cài thử/upgrade trên máy thật và kiểm tra update từ 0.13.7.

L3 security review đã chạy sạch trước khi push bản 0.13.8; bản vá 0.13.9 sẽ qua gate L3 riêng trước khi push.
