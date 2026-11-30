# Xinghe Launcher 0.13.15 — Báo cáo phát hành

Ngày: 2026-12-01

## Trạng thái

**Bản vá 0.13.15 đã hoàn tất và kiểm chứng local; chờ CI Build → Smoke → Publish.**

- Bản public ổn định gần nhất: `v0.13.7`.
- Các tag `v0.13.8` … `v0.13.14` đã push nhưng không có GitHub Release ổn định.
- `v0.13.14` bị hủy trước Publish (không có release) sau khi phát hiện lỗi cast; thay bằng `0.13.15`.
- N-1 của `0.13.15` là `v0.13.7`.
- Không tag nào bị di chuyển hoặc xóa; draft `v0.13.13` được giữ nguyên.

## Sự cố 0.13.14

Workflow `v0.13.14` đã chạy Build và Smoke, nhưng trước khi Publish tôi phát hiện ba lời gọi
`Assert-GithubAsset` dùng `-ExpectedSize [Int64]$expectedCurrentAssets[...].Size`. PowerShell
**argument mode không nhận cast**, nên lời gọi sẽ ném lỗi sau khi release đã được public — tức
0.13.14 sẽ public với job Publish đỏ. Run đã được hủy khi Publish còn đang chờ; xác nhận qua API:
cả ba job `cancelled`, release `v0.13.14` không tồn tại (404).

## Bản sửa trong 0.13.15

1. Đặt cast trong ngoặc: `-ExpectedSize ([Int64]$expectedCurrentAssets[...].Size)` cho cả ba asset.
2. Thêm static check trong Task 10 harness: không cho phép `-ExpectedSize [Int64]` (argument mode)
   và bắt buộc dạng ngoặc; RED trước, GREEN sau.
3. Thêm test hành vi gọi `Assert-GithubAsset` với hashtable size đã cast trong ngoặc, xác nhận
   nhận đúng và vẫn fail khi kích thước lệch.
4. Giữ nguyên bản sửa Publish của 0.13.14: tra draft qua danh sách phân trang, tạo draft kèm ba
   asset, xác minh digest có chờ lan truyền, publish bằng release ID, fail closed nếu tag đã tồn tại.

## Phạm vi 0.13.15

1. Toàn bộ thay đổi đã duyệt của 0.13.8 (update an toàn, diagnostics, background/tray, dual MSI, CI gate).
2. Các bản sửa CI 0.13.8–0.13.13.
3. Bản sửa Publish draft của 0.13.14.
4. Bản sửa cast argument-mode của 0.13.15.

## Kiểm chứng local

| Hạng mục | Kết quả |
|---|---|
| `cargo fmt --check` | PASS |
| Clippy `-D warnings` | PASS |
| Test suite | **414 passed, 0 failed** (127 lib + 287 binary) |
| Task 10 harness | **37 pass**, static 0; gồm test draft-list và test cast trong ngoặc |
| Normal/Rollback MSI verify | PASS (ProductVersion 0.13.15, UpgradeCode cố định) |
| Screenshot 1120×760 | PASS, frame 122 |
| `--smoke` cô lập | PASS 8/8 |
| Dữ liệu người dùng | Không bị chạm; mọi kiểm tra native dùng thư mục cách ly |

## Artifact local 0.13.15

| Artifact | SHA-256 |
|---|---|
| EXE `0.13.15` (payload MSI) | `d415023094ae0b608b845513c4fc31b059b8dcdb221d64dfd300af4e8bf791a7` |
| `xinghe-launcher-windows-x64-0.13.15.msi` | `1447564b0c1754d1ab1cbfabd04cecc299631adfb46f0d6cb1e2f47421b742e4` |
| `xinghe-launcher-windows-x64-0.13.15-rollback.msi` | `3ef86f49c926defac8cc8e32aa087a0b96932dbafa0f2b952a44eeeafb4ea382` |

- ProductCodes: `{FEB5C3C3-31C7-49CC-9CC7-EB989D10DEB3}` (Normal) và
  `{2155B1B5-AE7B-4F27-9F47-8E4C5C6D5881}` (Rollback)
- UpgradeCode cố định: `{CA57A217-82E7-4C05-BE41-A070B8FDD745}`
- Payload hai MSI khớp EXE `d4150230…`; EXE chứa chuỗi `0.13.15`, không chứa `0.13.14`.

Screenshot:
`.superpowers/sdd/2026-11-30-launcher-0138-upgrade-safety/task-18-shot-0.13.15.png`

## Gate còn lại

1. CI Build → Smoke → Publish cho tag `v0.13.15`.
2. Xác nhận GitHub Release `v0.13.15` public, đủ Normal, Rollback, `SHA256SUMS.txt`, digest và kích thước hợp lệ.
3. Xác nhận `v0.13.7` vẫn giữ Normal gốc và có Rollback + manifest additive.
4. Cài thử/upgrade thật và kiểm tra update 0.13.7 → 0.13.15.

L3 security review chạy lại cho commit 0.13.15 trước push.
