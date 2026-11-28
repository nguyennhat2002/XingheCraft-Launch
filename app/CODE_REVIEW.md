# Báo cáo review Xinghe Launcher

> **Lưu ý phiên bản:** Báo cáo này phản ánh snapshot trước khi xóa app mô phỏng. Từ 2026-11-28, catalog đã được đưa về rỗng và các dấu vết runtime ArtCraft đã được loại bỏ; các finding khác chưa được sửa. Xem `PLAN.md` để biết trạng thái hiện tại.

- **Ngày review:** 2026-11-28
- **Phiên bản:** `xinghe-launcher 0.13.0`
- **Phạm vi:** toàn bộ source hiện tại trong `app/src`, cấu hình dependency, tài liệu thiết kế và các script phụ trợ.
- **Hình thức:** review chỉ đọc; không sửa mã nguồn.
- **Mục tiêu:** xác định lỗi chức năng, rủi ro an ninh, vấn đề đồng bộ và độ bền trước khi phát hành.

## Tóm tắt điều hành

Kiến trúc tổng thể khá tốt: state được lưu atomic, package mutation có worker nền và mutex, URL/path/symlink có kiểm tra, portable có staging và cơ chế phục hồi cơ bản, bộ test hiện có cũng bao quát nhiều trường hợp quan trọng.

Tuy nhiên, bản hiện tại **chưa nên xem là release-ready**. Có **5 vấn đề mức cao** cần xử lý trước:

1. Self-update có thể khiến launcher đóng hẳn sau khi cài xong.
2. `--screenshot`/`--smoke` có thể kích hoạt cài đặt thật.
3. Giới hạn giải nén ZIP có thể bị vượt qua.
4. Cập nhật/gỡ portable có thể xóa file không thuộc bản cài đặt.
5. Kết quả bất đồng bộ cũ có thể ghi đè trạng thái mới.

Không phát hiện lỗi mức Critical, nhưng các lỗi mức cao có thể gây mất dữ liệu, đóng ứng dụng hoặc cài nhầm phiên bản.

## Bảng ưu tiên

| ID | Mức độ | Vấn đề | Vị trí chính |
| --- | --- | --- | --- |
| H1 | Cao | Self-update race mutex, block UI và xử lý sai mã reboot MSI | `src/updater.rs`, `src/ui.rs`, `src/desktop.rs` |
| H2 | Cao | Diagnostic mode có thể cài đặt thật và tranh ghi state | `src/main.rs`, `src/ui.rs` |
| H3 | Cao | Giới hạn giải nén ZIP không giới hạn byte thực tế | `src/backend.rs` |
| H4 | Cao | Portable update/uninstall xóa file không được quản lý | `src/backend.rs` |
| H5 | Cao | Kết quả async cũ ghi đè trạng thái mới | `src/ui.rs` |
| M1 | Trung bình | Gỡ MSI báo thành công dù cần reboot | `src/backend.rs`, `src/ui.rs` |
| M2 | Trung bình | Download có thể lặp vô hạn với response `200` ngắn | `src/backend.rs` |
| M3 | Trung bình | Hash không bắt buộc và redirect chưa bị giới hạn origin | `src/backend.rs` |
| M4 | Trung bình | “Only when I ask” vẫn check mạng lúc khởi động | `src/ui.rs` |
| M5 | Trung bình | Self-update báo nhầm phiên bản và tải trùng lặp | `src/updater.rs`, `src/ui.rs` |

## Chi tiết vấn đề

### H1 — Self-update có thể khiến launcher đóng hẳn sau khi cài xong

**Mức độ:** Cao  
**Loại:** Correctness / concurrency / UI responsiveness

**Bằng chứng:**

- `msiexec.exe` được chạy bằng `.status()` trực tiếp trên UI thread tại [`src/updater.rs:210`](src/updater.rs#L210). Windows Installer có thể kéo dài hoặc mở UAC, khiến giao diện không phản hồi.
- Process mới được spawn tại [`src/updater.rs:220`](src/updater.rs#L220) trước khi process cũ thoát.
- Process cũ vẫn giữ single-instance mutex tại [`src/desktop.rs:192`](src/desktop.rs#L192). Process mới thấy mutex đã tồn tại, cố focus cửa sổ cũ rồi thoát.
- Sau đó `restart()` trả về và UI gọi `quit(ctx)` tại [`src/ui.rs:2060`](src/ui.rs#L2060). Kết quả có thể là cả hai process đều đã đóng.
- `status.success()` chỉ nhận exit code 0. Các mã `1641` và `3010` thường biểu thị thao tác thành công nhưng cần khởi động lại, nhưng hiện bị báo lỗi.

**Ảnh hưởng:**

- Launcher biến mất sau khi cập nhật.
- UI bị đứng trong suốt quá trình cài MSI.
- Cập nhật thành công có thể bị báo thất bại nếu Windows yêu cầu reboot.

**Khuyến nghị:**

- Chạy Windows Installer ngoài UI thread.
- Chỉ restart sau khi process cũ đã nhả mutex; có thể dùng helper process chờ mutex hoặc cơ chế IPC.
- Xử lý `1641/3010` như trạng thái “restart required”, không phải lỗi cài đặt.

---

### H2 — `--screenshot`/`--smoke` có thể kích hoạt cài đặt thật

**Mức độ:** Cao  
**Loại:** Safety / persistence / multi-process

**Bằng chứng:**

- Screenshot và smoke bỏ qua single-instance tại [`src/main.rs:89`](src/main.rs#L89).
- UI vẫn khởi động discovery và check tại [`src/ui.rs:141`](src/ui.rs#L141) nếu không truyền `--offline`.
- Nếu state đã bật `auto_install`, `CheckFinished` gọi `update_all()` tại [`src/ui.rs:298`](src/ui.rs#L298).
- Diagnostic mode không tắt auto-install và vẫn autosave state.
- Hai process dùng chung data directory có thể ghi đè `state.json`.

**Điều kiện xảy ra:**

- State lưu sẵn có `auto_install = true`.
- Chế độ screenshot/smoke được chạy mà không có `--offline`.
- Có phiên bản launcher thường chạy đồng thời, làm tăng nguy cơ tranh state.

**Ảnh hưởng:**

- Chụp ảnh hoặc smoke test có thể cài/cập nhật ứng dụng thật.
- State người dùng có thể bị process chẩn đoán ghi đè.

**Khuyến nghị:**

- Diagnostic mode phải luôn ép `offline`.
- Cấm mọi install/remove/update trong screenshot và smoke.
- Dùng data directory riêng và bỏ qua autosave state thật.

---

### H3 — Giới hạn giải nén ZIP có thể bị vượt qua

**Mức độ:** Cao  
**Loại:** Security / resource exhaustion

**Bằng chứng:**

- Tổng kích thước chỉ được tính từ `entry.size()` tại [`src/backend.rs:751`](src/backend.rs#L751).
- `entry.size()` là giá trị khai báo trong central directory, không phải số byte giải nén thực tế.
- Dữ liệu giải nén được copy không giới hạn tại [`src/backend.rs:768`](src/backend.rs#L768).
- Đã kiểm tra source cục bộ của `zip 2.6.1`: reader kiểm tra CRC nhưng không tự giới hạn số byte giải nén theo `uncompressed_size`.

**Ảnh hưởng:**

- Một ZIP độc hại có thể giải nén vượt xa giới hạn 20 GiB và làm đầy ổ đĩa.
- Việc chặn path traversal/symlink hiện có không bảo vệ khỏi decompression bomb.

**Khuyến nghị:**

- Giới hạn số entry.
- Đếm byte giải nén thực tế theo từng entry và tổng archive.
- Dùng reader có giới hạn như `take(limit)` và dừng ngay khi vượt hạn mức.

---

### H4 — Cập nhật/gỡ portable có thể xóa file không được quản lý

**Mức độ:** Cao  
**Loại:** Data loss / durability

**Bằng chứng:**

- Marker chỉ chứa ID, owner và version tại [`src/backend.rs:864`](src/backend.rs#L864); không có manifest file.
- Cập nhật đổi tên toàn bộ root cũ thành backup, promote staging rồi xóa backup tại [`src/backend.rs:870`](src/backend.rs#L870).
- Gỡ portable gọi trực tiếp `remove_dir_all` tại [`src/backend.rs:1065`](src/backend.rs#L1065).

**Ảnh hưởng:**

- File cấu hình hoặc dữ liệu người dùng nằm trong package root nhưng không thuộc bản cài đặt có thể bị mất khi update/uninstall.
- `remove_dir_all` có thể xóa một phần rồi lỗi do file bị khóa/read-only, để lại bản cài đặt hỏng một phần.
- Rollback hiện chỉ xử lý lỗi rename promote; không bảo vệ quá trình xóa backup hoặc uninstall.

**Khuyến nghị:**

- Ghi manifest các file/thư mục do launcher quản lý.
- Giữ lại file lạ hoặc chặn thao tác nếu phát hiện file không được quản lý.
- Chuyển root sang quarantine trước khi xóa sau khi đã xác nhận thành công.

---

### H5 — Kết quả bất đồng bộ cũ có thể ghi đè trạng thái mới

**Mức độ:** Cao  
**Loại:** Concurrency / stale state

**Bằng chứng:**

- `check()` bỏ qua yêu cầu mới nếu `checking` đang true tại [`src/ui.rs:162`](src/ui.rs#L162). Settings thay đổi trong lúc check có thể không được áp dụng.
- `Event::Discovered` thay toàn bộ `state.installed` tại [`src/ui.rs:272`](src/ui.rs#L272), không kiểm tra snapshot có cũ hơn kết quả install/remove hay không.
- `CheckFinished` chỉ auto-install nếu discovery đã hoàn tất tại [`src/ui.rs:298`](src/ui.rs#L298). Nếu check hoàn tất trước discovery, auto-install bị bỏ qua đến lần check sau.

**Ảnh hưởng:**

- Discovery đến muộn có thể xóa kết quả vừa cài hoặc đưa lại ứng dụng vừa gỡ.
- Người dùng đổi stable/nightly/pinned giữa lúc check nhưng UI vẫn nhận kết quả của settings cũ.
- Auto-install có thể không chạy đúng một lần sau settings thay đổi.

**Khuyến nghị:**

- Gắn generation ID cho mọi request check/history/self-update.
- Gắn revision cho trạng thái installed và chỉ chấp nhận kết quả discovery còn hiệu lực.
- Khi settings thay đổi, đánh dấu kết quả cũ là stale hoặc xếp request mới.

---

### M1 — Gỡ MSI bị báo “đã gỡ” khi cần reboot

**Mức độ:** Trung bình  
**Loại:** Correctness / reporting

**Bằng chứng:**

- [`src/backend.rs:906`](src/backend.rs#L906) chấp nhận exit code `1641` và `3010` như thành công.
- UI xóa state và hiển thị “Application removed” tại [`src/ui.rs:359`](src/ui.rs#L359).

**Ảnh hưởng:**

- Thao tác gỡ có thể chưa hoàn tất cho tới reboot nhưng UI đã coi là hoàn thành.

**Khuyến nghị:**

- Trả về trạng thái riêng “restart required”.
- Không xóa installed state cho tới khi discovery xác nhận MSI đã biến mất, hoặc đánh dấu pending removal rõ ràng.

---

### M2 — Download có thể lặp vô hạn với response `200` ngắn

**Mức độ:** Trung bình  
**Loại:** Reliability / resource lock

**Bằng chứng:**

- Nếu server trả `200`, body ngắn hơn kích thước mong đợi nhưng khớp `Content-Length`, code tiếp tục vòng lặp tại [`src/backend.rs:713`](src/backend.rs#L713).
- Mỗi vòng cắt file và gửi request mới; không có tổng số lần retry hoặc no-progress budget cho trường hợp này.
- Package-mutation lock vẫn được giữ trong suốt thời gian lặp.

**Ảnh hưởng:**

- Một server/proxy lỗi có thể làm job treo vô hạn.
- Các install/remove khác bị chặn sau package-mutation lock.

**Khuyến nghị:**

- Giới hạn số lần retry và thời gian không tiến bộ.
- Dừng nếu server liên tục bỏ qua Range trong khi file chưa đủ kích thước.
- Không mở lại vòng lặp vô hạn chỉ vì response ngắn nhưng tự nhất quán.

---

### M3 — Hash không bắt buộc và redirect chưa bị giới hạn origin

**Mức độ:** Trung bình  
**Loại:** Security hardening

**Bằng chứng:**

- SHA-256 chỉ được kiểm tra khi metadata tồn tại tại [`src/backend.rs:588`](src/backend.rs#L588).
- Nếu không có hash trong metadata hoặc sidecar, installer vẫn được thực thi.
- Cache hiện dựa vào URL/kích thước; asset bị thay cùng URL và cùng size có thể dùng lại byte cũ nếu không có digest.
- `safe_url()` chỉ kiểm tra URL ban đầu tại [`src/backend.rs:102`](src/backend.rs#L102).
- Reqwest mặc định follow redirect và không bật HTTPS-only, nên URL cuối có thể chuyển sang origin khác hoặc từ HTTPS xuống HTTP.

**Lưu ý:**

- Tài liệu hiện tại nói hash được kiểm tra “when provided”, vì vậy đây là khuyến nghị fail-closed chứ không phải mâu thuẫn rõ ràng với yêu cầu hiện hữu.

**Khuyến nghị:**

- Bắt buộc digest trước khi thực thi installer/MSI.
- Cache theo digest, không chỉ theo URL và size.
- Bật HTTPS-only và redirect policy chỉ cho phép các host GitHub/CDN cần thiết.

---

### M4 — “Only when I ask” vẫn check mạng lúc khởi động

**Mức độ:** Trung bình  
**Loại:** Behavior mismatch

**Bằng chứng:**

- Startup luôn gọi `check()` khi không có `--offline` tại [`src/ui.rs:142`](src/ui.rs#L142).
- `automatic_checks` chỉ được xét trong vòng lặp định kỳ tại [`src/ui.rs:2076`](src/ui.rs#L2076).

**Ảnh hưởng:**

- Người dùng tắt automatic check vẫn bị ứng dụng gọi mạng ngay khi mở launcher.

**Khuyến nghị:**

- Startup cũng phải tôn trọng `automatic_checks`, hoặc tách rõ “check at startup” và “periodic checks” trong settings.

---

### M5 — Self-update báo nhầm phiên bản và tải trùng lặp

**Mức độ:** Trung bình  
**Loại:** Correctness / reentrancy / cache identity

**Bằng chứng:**

- Updater chọn release MSI tương thích đầu tiên nhưng không so sánh với `CARGO_PKG_VERSION`.
- UI coi `release.is_some()` là có update; release cùng phiên bản hoặc cũ hơn vẫn có thể hiện banner update.
- `prepare()` thay `download_rx` tại [`src/updater.rs:184`](src/updater.rs#L184) mà không hủy thread tải trước.
- Nhiều thread có thể ghi cùng `data/updates/<asset.name>`.
- Cache identity không gồm repository, tag hoặc digest.

**Khuyến nghị:**

- So sánh SemVer trước khi báo có update.
- Gắn generation ID cho check/download.
- Hủy hoặc chờ request cũ trước khi bắt đầu request mới.
- Cache theo repo/tag/asset/digest và ghi vào file tạm riêng trước khi promote.

## Vấn đề mức thấp

| Vấn đề | Vị trí | Khuyến nghị |
| --- | --- | --- |
| Pause/cancel hiển thị cho cả job không thể hủy như removal | `src/ui.rs` | Ẩn/disable control theo phase và cho backend tôn trọng cancellation |
| Hidden ID cũ có thể gây debug panic khi tính số lượng | [`src/ui.rs:674`](src/ui.rs#L674) | Dùng `saturating_sub` và normalize hidden IDs khi load |
| Lỗi tải history bị cache thành danh sách rỗng nên không retry | [`src/ui.rs:323`](src/ui.rs#L323) | Không cache failure như dữ liệu hợp lệ; thêm action retry |
| Lỗi `recover_portable` lúc startup bị âm thầm bỏ qua | [`src/backend.rs:479`](src/backend.rs#L479) | Báo lỗi recovery cho UI hoặc ghi diagnostic rõ ràng |
| Clippy báo 5 lỗi style | `src/backend.rs:588,659,951,1208,1228` | Sửa `collapsible_if`, `map_identity`, `field_reassign_with_default` |

## Điểm mạnh cần giữ lại

- **State bền vững:** `State::save` ghi temp file, sync, atomic replace và giữ lại bản JSON hỏng.
- **Kiểm tra ban đầu tốt:** URL GitHub bị giới hạn scheme/host/path; asset name có validation.
- **Chống path traversal:** ZIP reject đường dẫn tuyệt đối, backslash, colon, `..` và symlink.
- **MSI an toàn hơn:** dùng product GUID đã validate và argument cố định.
- **Portable có cơ chế phục hồi:** staging, ownership marker và rollback khi rename promote lỗi.
- **Kiến trúc worker rõ:** thao tác nặng chạy nền; package mutation được serialize.
- **Test có ý nghĩa:** 18 test bao quát SemVer, URL, hash, resume, cancellation, unsafe ZIP và portable recovery.

## Kết quả kiểm thử

| Kiểm tra | Kết quả |
| --- | --- |
| `cargo fmt --check` | Pass |
| `cargo test --locked` | Pass, 18/18 |
| `cargo test --release --lib --locked` | Pass, 18/18 |
| `cargo build --release --locked` | Pass |
| Offline UI smoke với data directory riêng | Pass, 8 nhóm kiểm tra |
| `cargo clippy --all-targets --locked -- -D warnings` | Fail, 5 lint style |

### Chưa được kiểm thử

- Cài/gỡ MSI thật và các tình huống UAC/elevation.
- Crash giữa chừng trong portable swap/uninstall.
- Race đa process khi hai launcher cùng chạy.
- Decompression bomb thực tế với ZIP độc hại.
- Dependency vulnerability audit vì `cargo-audit` chưa được cài đặt.

## Thứ tự sửa đề xuất

1. **H1:** sửa self-update restart, UI blocking và mã reboot MSI.
2. **H2:** cô lập hoàn toàn diagnostic mode khỏi network/package mutation/state thật.
3. **H3:** giới hạn byte giải nén thực tế và số entry ZIP.
4. **H4:** thêm manifest/quarantine cho portable update/uninstall.
5. **H5:** thêm generation/revision cho kết quả async.
6. Xử lý các mục M1–M5 trước release công khai.
7. Dọn các lint Clippy và vấn đề mức thấp.

## Kết luận

Dự án có nền tảng kỹ thuật tốt và nhiều cơ chế an toàn đã được nghĩ tới. Rủi ro chính hiện nằm ở **self-update, diagnostic mode, giới hạn tài nguyên giải nén, quản lý file portable và đồng bộ trạng thái async**. Sửa xong nhóm H1–H5 sẽ nâng đáng kể độ tin cậy và mức độ sẵn sàng phát hành.
