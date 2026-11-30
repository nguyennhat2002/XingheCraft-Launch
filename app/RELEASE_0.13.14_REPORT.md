# Xinghe Launcher 0.13.14 — Báo cáo phát hành

Ngày: 2026-12-01

## Trạng thái

**0.13.14 đã kiểm chứng local nhưng không được phát hành.**
Workflow của tag `v0.13.14` bị hủy trước khi Publish chạy, sau khi phát hiện ba lời gọi
`Assert-GithubAsset` dùng `-ExpectedSize [Int64]...` — PowerShell argument mode không nhận cast,
nên Publish sẽ lỗi ngay sau khi release đã public. Tag `v0.13.14` được giữ nguyên (không di chuyển);
bản thay thế là `0.13.15` với cast đã đặt trong ngoặc và regression tương ứng.

- Bản public ổn định gần nhất: `v0.13.7`.
- Các tag `v0.13.8` … `v0.13.13` đã push nhưng workflow thất bại trước Publish nên không có GitHub Release ổn định.
- N-1 của `0.13.14` là `v0.13.7`.
- Không tag nào bị di chuyển hoặc xóa; draft `v0.13.13` (release ID `463906899`) được giữ nguyên, không bị sửa.

## Nguyên nhân Publish 0.13.13 thất bại

`gh release create --draft` tạo draft gắn tag `v0.13.13`, nhưng Publish lại đọc release qua
`/repos/{owner}/{repo}/releases/tags/v0.13.13`. GitHub trả **404** cho endpoint tag khi release còn là draft,
dù draft tồn tại (release ID `463906899`, `draft: true`, chưa có asset). Vì vậy Build và real-process Smoke
đã PASS nhưng Publish dừng ở bước “Additively prepare manifests and publish”.

## Bản sửa Publish trong 0.13.14

1. Tra cứu release bằng danh sách phân trang `repos/$repository/releases?per_page=100`
   (`gh api --paginate --slurp`), khớp chính xác `tag_name`; danh sách bao gồm cả draft.
2. Nếu tag Current đã tồn tại ở bất kỳ trạng thái nào thì fail closed, không sửa release có sẵn.
3. Tạo Current draft kèm đủ ba asset trong một lệnh:
   `gh release create <tag> <Normal.msi> <Rollback.msi> SHA256SUMS.txt --verify-tag --draft`.
4. Kiểm tra lại qua danh sách: draft, không prerelease, đúng 3 asset, digest `sha256:` và kích thước khớp;
   có vòng chờ 30 × 3 giây cho digest lan truyền, sai lệch là fail cứng.
5. Publish bằng release ID: `gh api --method PATCH -F draft=false .../releases/<id>`.
6. Truy vấn lại và xác nhận release public, ổn định, đúng ba asset và digest.
7. Luồng backfill additive cho N-1 (upload Rollback còn thiếu, cập nhật `SHA256SUMS.txt` có kiểm soát)
   được giữ nguyên; MSI cũ không bao giờ bị ghi đè.

## Phạm vi 0.13.14

1. Toàn bộ thay đổi đã duyệt của 0.13.8 (update an toàn, diagnostics, background/tray, dual MSI, CI gate).
2. Sáu bản sửa CI trước đó (0.13.8–0.13.13).
3. Bản sửa Publish draft ở trên.

## Kiểm chứng local

| Hạng mục | Kết quả |
|---|---|
| `cargo fmt --check` | PASS |
| Clippy `-D warnings` | PASS |
| Test suite | **414 passed, 0 failed** (127 lib + 287 binary) |
| Task 10 harness | **36 pass**, static 0; gồm test hành vi tra draft qua danh sách phân trang |
| Normal/Rollback MSI verify | PASS (ProductVersion 0.13.14, UpgradeCode cố định) |
| Screenshot 1120×760 | PASS, frame 122 |
| `--smoke` cô lập | PASS 8/8 |
| Dữ liệu người dùng | Không bị chạm; mọi kiểm tra native dùng thư mục cách ly |

## Artifact local 0.13.14

| Artifact | SHA-256 |
|---|---|
| EXE `0.13.14` | `29d2e7c3d29346da99371c3dee42e5a70a539173f8d7ad89b2dfddea4bbb7628` |
| `xinghe-launcher-windows-x64-0.13.14.msi` | `be4c66c07a876d479c8c5a790a5c1eb86d7f270ded4e2b12d3d5b63655f73091` |
| `xinghe-launcher-windows-x64-0.13.14-rollback.msi` | `e131d39c879258f771b889c9e79eded1c1917faafdb20e8b7c84469d0a4cbc0f` |

- ProductCodes: `{1C003918-188F-49FB-8255-685EC6D27E01}` (Normal) và
  `{158721DB-7C1E-41E5-B739-34706D30B3D2}` (Rollback)
- UpgradeCode cố định: `{CA57A217-82E7-4C05-BE41-A070B8FDD745}`
- Payload hai MSI khớp EXE `3b7260e2…`.

Screenshot:
`.superpowers/sdd/2026-11-30-launcher-0138-upgrade-safety/task-17-shot-0.13.14.png`

## Gate còn lại

Không còn — bản này được thay bằng `0.13.15`. Xem `RELEASE_0.13.15_REPORT.md`.
