# Xinghe Launcher 0.13.8 — Báo cáo hoàn tất local

Ngày: 2026-12-01

## Trạng thái

**Hoàn tất và đã được review độc lập APPROVED trong worktree, nhưng CHƯA commit, push, tag hay phát hành.**

- Bản public mới nhất vẫn là `v0.13.7`.
- Ứng viên `0.13.8` nằm trong worktree:
  `D:\XINGHECRAFTLAUNCH\.worktrees\launcher-0138`
- Branch: `feat/launcher-0138-upgrade-safety`
- Baseline: `af4f2247c6b6ed5e1587b5d3c980f7c779f8c4e9` (mọi thay đổi đang uncommitted)
- Launcher người dùng đang chạy không bị tác động; không cài/gỡ MSI, không ghi đè clipboard.

## Phạm vi 0.13.8 đã hoàn tất

1. **Rollback an toàn về đúng bản ngay trước**
   - Chỉ chọn stable N-1 cao nhất thấp hơn bản đang chạy; không fallback N-2.
   - Tên asset chính xác: Normal và `-rollback.msi`.
   - Kiểm tra URL canonical, kích thước dương, SHA-256 trước cache, trước cài và giữ handle khi `msiexec` chạy.
   - Không tự rollback; chỉ rollback khi người dùng xác nhận.

2. **Diagnostics và log**
   - Ba file log rolling, mỗi file tối đa 512 KiB.
   - Redaction đường dẫn/URL/header/token/clipboard.
   - Snapshot tối đa 128 KiB, tối đa 200 dòng log tail.
   - Copy diagnostics và Open log folder trong Settings.

3. **Chạy nền/tray**
   - Ẩn hoặc minimize không còn repaint định kỳ khi rảnh.
   - Download/update đang chạy vẫn poll hợp lý; autosave, auto-check, discovery, tray/IPC vẫn hoạt động.
   - Bản cuối sửa thêm lỗi: package đã tải xong nhưng chờ restart không còn bị coi là “đang bận”, nên không poll 250 ms vô hạn khi ẩn.

4. **Đóng gói và CI**
   - Build ra đúng hai MSI: Normal và Rollback, cùng EXE, cùng payload.
   - Fixed UpgradeCode; ProductCode mới và khác nhau.
   - Normal chặn downgrade; Rollback cho phép downgrade đúng N-1.
   - Workflow ba job: Build → Smoke → Publish.
   - Smoke thật N-1 → Current → N-1 được định nghĩa cho CI; Publish chỉ chạy sau smoke.
   - Publish backfill Rollback 0.13.7 additive, không ghi đè MSI cũ; `SHA256SUMS.txt` chỉ được thay có kiểm soát.
   - Signing đã bỏ khỏi gate mới; cả hai MSI là unsigned.

5. **Version cuối**
   - `app/Cargo.toml`: `0.13.8`
   - `app/Cargo.lock`: `0.13.8`
   - `app/RELEASE.md`: tag/ProductVersion/example `0.13.8`
   - README: hướng dẫn dual-MSI, ba job CI, unsigned.

## Kiểm chứng cuối

| Hạng mục | Kết quả |
|---|---|
| `cargo fmt --check` | PASS |
| Clippy `-D warnings` | PASS |
| Test suite | **414 passed, 0 failed** (127 lib + 287 binary) |
| Task 10 workflow/fixture harness | 33 pass, 17 run blocks, static 0 |
| Screenshot Settings zh-CN dark | PASS, render đầy đủ, header/footer 0.13.8 |
| `--smoke` cô lập | PASS 8/8 kiểm tra |
| Normal MSI verify | PASS |
| Rollback MSI verify | PASS |
| Review độc lập từng task | PASS |
| Review độc lập toàn diff | PASS sau fix round; 0 Critical/Important/Minor mới |

## Artifact cuối

| Artifact | SHA-256 |
|---|---|
| EXE `0.13.8` | `ca0995dee2a8e66e54af5a29a129d02a6da9bea177834a8bafa8024f9c60eadd` |
| `xinghe-launcher-windows-x64-0.13.8.msi` | `89a86955c1ca5370b0c8d3e7f8f256ac71afa8c5baab8cdd298ad1368bae2b1f` |
| `xinghe-launcher-windows-x64-0.13.8-rollback.msi` | `d458cda37cc99d4182927bd38539223fee4ab3cb4480f35ffa3f1cd475c6885c` |

- ProductCodes: `{A190C881-7811-4646-BF43-EC4DA19531C6}` và
  `{91A069BE-229F-4659-BE32-5110A065F042}`
- UpgradeCode cố định: `{CA57A217-82E7-4C05-BE41-A070B8FDD745}`
- Payload cả hai MSI khớp EXE.
- MSI `0.13.7` cũ vẫn nguyên:
  `226196950db615a5610f0d6d5ba05f5f418577ae6b98bada577043f8b4332e2d` và
  `ecab2433587123d513ffb7dc4046fd38cf21003ce0a1c043e5fad82c567858b1`.

Artifact local nằm dưới `app\dist\`. Screenshot nằm trong workspace SDD:
`.superpowers\sdd\2026-11-30-launcher-0138-upgrade-safety\task-11-final-gate-native\screenshot-settings-dark-zh.png`.

## Các gate chưa chạy — cần duyệt riêng

Các mục sau **không được claim là đã pass**:

1. **L3 security review trước push/release** (bắt buộc theo spec §8.3).
2. Commit, push, tag và GitHub Release.
3. Real MSI install/upgrade/downgrade/reboot trên máy sạch.
4. Real CI smoke N-1 → Current → N-1 và GitHub publish.
5. Đo CPU/working-set, tray/reopen timing trên bản production đang chạy.
6. Real clipboard và click Settings native.

## Bước tiếp theo đề xuất

1. Bạn xem báo cáo và artifact local.
2. Chạy L3 security review khi bạn duyệt push.
3. Commit/push/tag `v0.13.8` khi được phép.
4. Theo dõi CI Build → Smoke → Publish.
5. Chỉ sau CI smoke pass mới coi release gate 0.13.8 là hoàn tất.

## Báo cáo kỹ thuật nội bộ

- `task-11-report.md` — kiểm chứng, artifact, gate và fix round.
- `final-review.md` — review toàn diff vòng 1.
- `final-fix-1-review.md` — re-review cuối APPROVED.
- `progress.md` — ledger đầy đủ các task/review.
