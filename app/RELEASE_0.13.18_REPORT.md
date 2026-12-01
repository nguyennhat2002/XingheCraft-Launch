# Xinghe Launcher 0.13.18 — Báo cáo phát hành

Ngày: 2026-12-01

## Trạng thái

**Bản vá 0.13.18 (mục 3 — real app pipeline) đã hoàn tất và kiểm chứng local; chờ CI Build → Smoke → Publish.**

- Bản public trước đó: `v0.13.17`; N-1 của `0.13.18` là **`v0.13.17`**.
- Catalog vẫn rỗng (đúng chủ trương); pipeline đã sẵn sàng cho app thật đầu tiên.
- Signing vẫn hoãn; không thay đổi quy tắc N-1/rollback của launcher.

## Thay đổi

1. **Catalog động từ GitHub:** launcher đọc `catalog.json` ở root repo launcher trên nhánh `main`
   qua raw.githubusercontent (URL pin lúc build, người dùng không đổi được nguồn).
2. **Schema 1 + validate chặt:** `id`, `name`, `technical_name`, `repo`, `tagline`, `description`,
   `color` dạng `#RRGGBB`, `community`; giới hạn 256 KiB / 128 app; id duy nhất; repo đúng slug
   GitHub; sai bất kỳ mục nào → từ chối cả catalog, giữ bản cache cũ.
3. **Cache an toàn:** cache đã validate được nạp **trước khi load state** để không prune nhầm app
   đã cài; ghi cache nguyên tử (temp + rename). Offline/`--screenshot`/`--smoke` không gọi mạng.
4. **Fetch nền:** tự fetch khi khởi động và mỗi lần Check (kể cả định kỳ), có chống chạy trùng;
   thành công → cache + thay catalog trong bộ nhớ + chạy lại discovery; thất bại → dùng cache,
   ghi log `catalog_refresh_failed`, không làm gián đoạn UI.
5. **Model linh hoạt:** `CatalogApp` chuyển sang dữ liệu owned (`String`), catalog toàn cục dạng
   snapshot `Arc` sau `RwLock`; UI/backend lấy snapshot, hỗ trợ refresh không cần restart.
6. **Tài liệu pipeline:** `docs/app-pipeline.md` mô tả schema, hợp đồng release (tag `vX.Y.Z`,
   asset Windows x64 MSI/ZIP, bắt buộc GitHub SHA-256 digest, quy tắc đặt tên), quy trình thêm app
   đầu tiên và ranh giới tin cậy. README có mục "Adding applications".
7. **`catalog.json` rỗng** được thêm ở root để URL pipeline hoạt động ngay.

## Kiểm chứng local

| Hạng mục | Kết quả |
|---|---|
| `cargo fmt --check` | PASS |
| Clippy `-D warnings` | PASS |
| Test suite | **428 passed, 0 failed** (127 lib + 301 binary) |
| Test catalog mới | parse hợp lệ/rỗng, schema sai, id trùng/không hợp lệ, repo xấu, color sai, vượt giới hạn, cache round-trip/atomic, cache hỏng bị bỏ, URL pin đúng repo |
| Task 10 harness | 38 pass, static 0 |
| Normal/Rollback MSI verify | PASS (ProductVersion 0.13.18, UpgradeCode cố định) |
| Screenshot + `--smoke` cô lập | PASS 8/8; diagnostics không truy cập mạng/cache thật |
| Dữ liệu người dùng | Không bị chạm; kiểm tra native dùng thư mục cách ly |

## Artifact local 0.13.18

| Artifact | SHA-256 |
|---|---|
| EXE `0.13.18` (payload MSI) | `bd05c2c2fd67e83f7b84cb5cb8e300d2c6081af0096c7ba54527d9def4830484` |
| `xinghe-launcher-windows-x64-0.13.18.msi` | `d88a69adafde65afbd11be412219e06fb3598f0839f09c40cd535956d8f2adcc` |
| `xinghe-launcher-windows-x64-0.13.18-rollback.msi` | `9a78d47ffe79ea886e4ec172745f1dfbb81fb76fe8a55a83f6ed2b3ff14fcaac` |

- ProductCodes: `{026F2CE6-A6EA-42AA-958E-6D18DC6B0298}` (Normal) và
  `{3BEE65E2-8A7D-473D-BB48-B79E3DF5E722}` (Rollback)
- UpgradeCode cố định: `{CA57A217-82E7-4C05-BE41-A070B8FDD745}`
- Payload hai MSI khớp EXE `bd05c2c2…`.

Screenshot:
`.superpowers/sdd/2026-11-30-launcher-0138-upgrade-safety/task-22-main-0.13.18.png`

## Gate còn lại

1. CI Build → Smoke → Publish cho tag `v0.13.18`; kiểm tra log Smoke có `catalog_updated` (fetch
   `catalog.json` rỗng thành công) và cache được tạo trong thư mục dữ liệu cách ly.
2. Xác nhận GitHub Release `v0.13.18` public, đủ 3 asset, digest hợp lệ.
3. Xác nhận `v0.13.17` giữ nguyên và là N-1 của smoke.
4. Khi có app thật đầu tiên: làm theo `docs/app-pipeline.md`, thêm entry và kiểm tra
   install/update/open trên máy thật.

L3 security review chạy lại cho commit 0.13.18 trước push.
