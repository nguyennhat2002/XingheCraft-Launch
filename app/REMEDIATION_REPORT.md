# Xinghe Launcher — Remediation Report

**Ngày:** 2026-11-28  
**Phiên bản crate:** `xinghe-launcher 0.13.0`  
**Phạm vi:** H1–H5, M1–M5 và các finding mức thấp trong `CODE_REVIEW.md`.

## Kết quả điều hành

Toàn bộ finding High/Medium trong review đã được sửa, có regression test và independent review.

| Nhóm | Trạng thái | Kết quả review độc lập |
| --- | --- | --- |
| H1 — Self-update an toàn | Đóng | PASS |
| H2 — Diagnostic isolation | Đóng | PASS |
| H3 — Giới hạn ZIP | Đóng | PASS |
| H4 — Portable update/uninstall | Đóng | PASS phase A/follow-up/B, cuối cùng 0 finding |
| H5 — Stale async results | Đóng | PASS cuối cùng 0 finding |
| M1 — Durable MSI pending removal | Đóng | PASS cuối cùng 0 finding |
| M2 — Bounded download | Đóng | PASS, 0 finding |
| M3 — Digest/redirect hardening | Đóng | PASS sau follow-up, 0 finding |
| M4 — Automatic-check behavior | Đóng | PASS sau follow-up, 0 finding |
| M5 — Self-update version/reentrancy/cache | Đóng | PASS sau follow-up, 0 finding |
| Low findings | Đóng | Scoped review trong phiên cuối |

Chi tiết M1 nằm ở `M1_FIX_REPORT.md`. Báo cáo này tổng hợp phần còn lại.

## Thay đổi chính

### Hồ sơ phát hành và cập nhật

- Catalog production cố ý rỗng; launcher là kênh phát hành cho ứng dụng tương lai, hiện chỉ dùng GitHub Releases.
- SHA-256 là bắt buộc trước khi thực thi package; sidecar digest chỉ được chấp nhận khi khớp chính xác tên package.
- Cache package gắn với digest; HTTP client từ chối plaintext và chỉ follow redirect HTTPS trên host GitHub/CDN được kiểm soát.
- Self-update chỉ nhận release SemVer mới hơn, dùng generation ID cho check/download/install, cache theo repo/tag/asset/digest, temp file riêng và promote sau khi verify.
- Self-update giữ process cũ khi cài/relaunch thất bại; exit `1641`/`3010` được báo là cần restart.

### MSI removal

- Exit `0` là hoàn tất; `1641`/`3010` là pending restart.
- Pending marker bền vững trong `state.json`; installed entry được giữ tới khi registry xác nhận product code vắng mặt.
- Registry view thiếu được coi là rỗng; lỗi truy cập thật fail-closed.
- Khi discovery chưa đầy đủ, UI giữ nguyên installed/pending state.
- Launch/remove/install/auto-update bị chặn khi pending; remove lặp bị chặn khi job đang chạy.

### Portable package

- Manifest v2 quản lý chính xác file/thư mục; file người dùng và dữ liệu không quản lý được giữ lại.
- Update dùng hai rename root → previous, staging → root; rollback khôi phục root cũ, lỗi kép giữ previous path và recovery khôi phục được.
- Uninstall quarantine root trước, chỉ xóa managed file/thư mục rỗng; file read-only hoặc bị khóa được giữ lại kèm cảnh báo.
- Không có `remove_dir_all` dưới `app/src`.

### Async/UI correctness

- Check results được generation-scope; settings đổi giữa lúc check sẽ queue generation mới nhất, kết quả cũ bị bỏ.
- Discovery chỉ được áp dụng khi installed revision chưa đổi; stale discovery kích hoạt retry sau khi job kết thúc.
- Auto-install sau discovery chạy đúng một lần với generation hiện tại.
- History lỗi không bị cache như dữ liệu rỗng; dialog có Refresh releases.
- Diagnostic mode không network, không package mutation, không persistence vào state thật.

## Kiểm chứng cuối

Chạy offline trên source hiện tại:

| Lệnh | Kết quả |
| --- | --- |
| `cargo test --locked` | **126 library + 79 binary passed**, 0 failed/ignored |
| `cargo fmt --all -- --check` | Pass |
| `cargo clippy --locked --all-targets --all-features -- -D warnings` | Pass |
| `xinghe-launcher --smoke` | Pass: diagnostic-isolation, empty-catalog, hidden, language, search, settings, table, theme |
| `xinghe-launcher --screenshot ... --offline` | Pass: 1280×800, frame 122; empty-state render kiểm tra trực quan |
| Tìm `remove_dir_all` dưới `app/src` | Không có |
| Diagnostic/offline/persistence tests | Pass |
| M1 registry/pending tests | Pass |
| H4/H5 transaction/async tests | Pass |
| M2/M3 transfer/checksum tests | Pass |
| Updater state-machine tests | Pass |

Các bài kiểm tra dùng fixture tempdir, loopback HTTP cục bộ, injected process/status seams hoặc event channel; không gọi mạng thật và không chạy MSI thật.

## Independent review

Các vòng review độc lập đã hoàn tất cho:

- H4 follow-up, H4 phase B và regression bổ sung;
- M1 cùng remediation F1–F4 và R1–R3;
- H5 qua nhiều vòng stale/check/retry;
- M2–M5 và follow-up M3/M4/M5;
- Low-priority pause/cancel và history retry.

Các báo cáo review chi tiết được lưu trong thư mục temp của phiên làm việc; kết quả cuối không còn finding Critical/High/Medium. Các vòng cuối của H4-B, H5 và M2–M5 kết thúc với `0 findings`.

## Giới hạn chưa thể xác minh trên máy

- Chưa chạy MSI installer/UAC/reboot thật.
- Chưa gọi GitHub API/CDN thật; redirect và transport được kiểm tra bằng policy + local fixture.
- Chưa chạy self-update end-to-end với restart process thật.
- Chưa render UI bằng tay trên mọi theme/kích thước; các state/event path được kiểm tra bằng test headless và fixture.

Các mục trên là kiểm chứng phát hành, không phải defect đã biết.

## Ràng buộc đã giữ

- Không xóa bản cài đặt cũ.
- Không thêm dependency.
- Không khôi phục catalog mô phỏng.
- Không dùng server riêng; GitHub là hạ tầng phát hành/update duy nhất.