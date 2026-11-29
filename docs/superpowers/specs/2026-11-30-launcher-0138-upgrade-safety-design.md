# Xinghe Launcher 0.13.8 — Update Safety, Diagnostics và Background Scheduling

- Ngày: 2026-11-30
- Phiên bản mục tiêu: 0.13.8
- Trạng thái: Thiết kế đã được duyệt; spec chờ người dùng review trước khi lập kế hoạch triển khai.
- Phạm vi: Mục 1 (update an toàn + chẩn đoán) và mục 2 (tối ưu chạy nền).
- Hoãn lại: Mục 5 (UI/UX nâng cao) dành cho 0.13.9 sau demo được duyệt; mục 3 (real app pipeline) và mục 4 (code signing) chưa triển khai.

## 1. Mục tiêu

1. Có log cục bộ giới hạn và nút **Copy diagnostics** để chẩn đoán lỗi update/chạy nền.
2. Cho phép rollback về đúng một phiên bản stable ngay trước, có xác nhận và xác minh gói cài.
3. Chặn publish nếu luồng N-1 → N hoặc N → N-1 rollback chưa được kiểm thử bằng process thật.
4. Loại bỏ repaint 1 Hz khi launcher ẩn/minimized nhưng vẫn giữ autosave, discovery retry, update check, tray và IPC hoạt động.
5. Giữ nguyên catalog trống, kênh phân phối GitHub, chữ ký số tắt và không xóa bản cài đặt cũ.

## 2. Quyết định kiến trúc

### 2.1 Hai MSI Normal và Rollback

Mỗi release từ 0.13.8 sẽ có đúng hai MSI được phát hành:

- `xinghe-launcher-windows-x64-<version>.msi`: gói update thường, tiếp tục chặn downgrade.
- `xinghe-launcher-windows-x64-<version>-rollback.msi`: cùng source và version, được build với `AllowDowngrades="yes"`, không dùng `DowngradeErrorMessage`, và có `ProductCode` mới.

Hai gói dùng cùng `UpgradeCode`, cùng binary và tài nguyên ứng dụng; khác biệt nằm ở authoring MSI cho phép downgrade. Cả hai phải có GitHub SHA-256 digest và được liệt kê trong `SHA256SUMS.txt`.

MSI Normal giữ hành vi an toàn hiện tại. Rollback MSI chỉ được chọn bởi luồng rollback đã xác nhận. Updater phải chọn asset theo tên chính xác, không dùng selector “MSI đầu tiên”, để rollback asset không thể được cài nhầm như update thường.

Lý do cần hai gói: MSI 0.13.8 không thể quyết định cách MSI 0.13.7 cũ chấp nhận downgrade. Muốn rollback bằng MSI 0.13.7 thì chính MSI 0.13.7 phải được build lại với authoring cho phép downgrade.

### 2.2 Bổ sung rollback asset cho 0.13.7

Khi triển khai 0.13.8, workflow sẽ build rollback MSI 0.13.7 từ đúng tag `v0.13.7` trong worktree tạm. Asset này được thêm vào release 0.13.7 sau khi smoke pass.

MSI 0.13.7 gốc không bị thay thế, xóa hoặc sửa digest. Không có thao tác gỡ cài đặt trên máy người dùng.

### 2.3 Các phương án đã loại

- **Một MSI cho phép mọi downgrade:** đơn giản hơn nhưng làm yếu guard cho cả cài thủ công; vẫn cần build lại 0.13.7.
- **Gỡ bản hiện tại rồi cài N-1 bằng helper:** không atomic và có thể để máy không còn launcher nếu bước cài thất bại.
- **Chỉ thêm `AllowDowngrades` vào MSI hiện tại:** không có tác dụng với MSI N-1 cũ đang được dùng để rollback.

## 3. Kiến trúc module

Thêm hai module nhỏ trong binary:

- `src/diagnostics.rs`: rolling log, snapshot diagnostics, che dữ liệu nhạy cảm và panic hook.
- `src/scheduler.rs`: chính sách repaint/wake-up thuần, không phụ thuộc UI.

Mở rộng các module hiện có:

- `src/updater.rs`: update intent, selector Normal/Rollback, previous stable candidate và trạng thái dùng chung.
- `src/ui.rs`: Settings → Updates, dialog xác nhận rollback, Copy diagnostics, Open log folder và tích hợp scheduler.
- `src/desktop.rs`: hành vi tray khi ẩn và logging singleton/IPC/tray.
- `src/main.rs`: khởi tạo logger trước singleton trong chế độ ordinary.
- `app/wix/main.wxs`, `app/build-msi.ps1`: build variant Normal/Rollback.
- `.github/workflows/release.yml`: build, upgrade smoke và publish gate.
- `app/RELEASE.md`: mô tả hai asset, quy tắc N-1 và luồng kiểm thử.

Không tách hoặc refactor `ui.rs` ngoài những điểm cần thiết cho phạm vi này.

## 4. Update và rollback

### 4.1 Selector

Tách việc đọc release khỏi việc chọn release:

- `fetch_candidates` trả về danh sách release đã lọc draft/prerelease theo track.
- `select_update` chỉ chọn release mới hơn phiên bản đang chạy và có đúng Normal MSI hợp lệ.
- `select_previous_stable_rollback` chọn bản stable cao nhất có version thấp hơn phiên bản đang chạy.
- Selector rollback yêu cầu đúng `-rollback.msi`, URL hợp lệ và SHA-256 digest.
- Nếu N-1 thiếu asset hoặc digest, rollback không khả dụng; không nhảy sang N-2.
- Prerelease/nightly không bao giờ được chọn làm rollback.
- Track pinned/nightly không thay đổi quy tắc rollback stable.
- Candidate reader dành cho rollback phải phân trang GitHub API khi cần; không được giới hạn ở 30 release đầu tiên rồi kết luận sai rằng không có N-1 stable.

Ví dụ: khi chạy 0.13.8, ứng dụng chỉ được phép rollback về 0.13.7. Khi chạy 0.13.9 trong tương lai, ứng dụng chỉ được phép rollback về 0.13.8.

### 4.2 State machine

Thêm `UpdateIntent::{Upgrade, Rollback}` vào updater. Download, verify, install, generation và cancellation dùng chung cơ chế hiện có.

Trạng thái công khai cần phân biệt được:

- Đang kiểm tra có rollback candidate hay không.
- Intent đang chạy.
- Tag và asset name của intent.
- Phase/status hiện tại.
- Download path đã verify.

Cache identity hiện tại đã dùng repo, tag, URL, tên asset và digest nên tiếp tục tách cache Normal/Rollback mà không cần schema mới.

### 4.3 UI

Trong **Settings → Updates**:

- Hiển thị trạng thái update thường như hiện tại.
- Nếu có rollback candidate, hiển thị nút **Rollback to <tag>**.
- Nút mở dialog xác nhận, ghi rõ:
  - Chỉ rollback đúng N-1 stable.
  - Preferences, state và app người dùng được giữ.
  - Không tự động rollback.
  - Cần tải và xác minh MSI trước khi cài.
- Sau khi xác nhận, dùng chung banner/trạng thái updater với nhãn rollback.
- Không cho phép dismiss hoặc bắt đầu intent khác khi download/install đang chạy.

### 4.4 Data flow

1. Check định kỳ hoặc thủ công đọc release.
2. Updater cập nhật đồng thời update candidate và rollback candidate.
3. Người dùng chọn rollback và xác nhận.
4. Worker tải đúng rollback asset về temp file.
5. Verify size và SHA-256 trước khi persist vào cache.
6. Người dùng chọn restart/install.
7. Worker chạy lệnh `msiexec` cố định.
8. MSI thành công thì relaunch `--after-update`; MSI thất bại thì giữ process hiện tại.

Không nhận lệnh cài đặt tùy ý từ release metadata. Lệnh cài đặt vẫn là:

```text
msiexec /i <verified-msi> /passive /norestart
```

### 4.5 Lỗi và an toàn

- Thiếu digest, URL ngoài repo, sai kích thước hoặc sai SHA-256: fail closed, không cài.
- Normal selector không được chọn rollback asset, kể cả khi asset đó xuất hiện đầu tiên trong GitHub API.
- Rollback selector không được chọn Normal MSI.
- MSI trả mã lỗi: giữ phiên bản hiện tại, ghi log và cho phép retry.
- MSI trả 1641/3010: thông báo cần khởi động lại máy, không coi là đã relaunch thành công.
- State schema chỉ thay đổi additive nếu cần; bản rollback cũ vẫn đọc được state nhờ `serde(default)` và không dùng `deny_unknown_fields`.
- Không xóa app, preferences, thư mục dữ liệu hoặc bản cài đặt cũ.

## 5. Logging và diagnostics

### 5.1 Rolling log

- Thư mục: `<data>/logs`.
- Tối đa ba file: `launcher.log`, `launcher.log.1`, `launcher.log.2`.
- Mỗi file tối đa 512 KiB; tổng dung lượng log tối đa khoảng 1,5 MiB.
- Timestamp UTC, level, component và message trên mỗi dòng.
- Ghi từ UI thread và worker thread qua mutex ngắn.
- Lỗi ghi log không được làm crash hoặc block launcher; trạng thái logger được expose để UI báo nếu logging không khả dụng.

Chế độ ordinary khởi tạo logger sau parse CLI và trước khi acquire singleton/IPC. Chế độ screenshot/smoke tiếp tục dùng temp data và không ghi log vào dữ liệu thật.

### 5.2 Sự kiện được ghi

- Khởi động process và phiên bản đang chạy.
- Acquire singleton, IPC discovery/activation, takeover legacy instance.
- Tray Show/Check/Settings/Quit.
- Background hide/show/minimize.
- Updater check, chọn release, tải, verify, install, relaunch.
- Exit code của MSI.
- Lỗi discovery, save state, clipboard và diagnostics.
- Panic hook ghi thông tin panic; hook dùng `try_lock` để không deadlock nếu panic xảy ra trong logger.

### 5.3 Che dữ liệu nhạy cảm

Log và snapshot phải che:

- `%USERPROFILE%`, `%LOCALAPPDATA%` và data directory thật.
- Đường dẫn cài đặt cục bộ.
- URL có query hoặc fragment.
- Header, cookie, token, credential và nội dung clipboard.

Không ghi toàn bộ `state.json`, release notes, environment variables hoặc nội dung clipboard. Message được che trước khi ghi; snapshot được che lại trước khi persist/copy.

### 5.4 Copy diagnostics

Snapshot gồm:

- App version, OS/build, architecture.
- Theme, language, automatic checks, track, close-to-tray.
- Updater intent/phase/status/tag nếu có.
- Thời gian check gần nhất.
- Số pending MSI removal.
- Tên file log và tối đa 200 dòng cuối, giới hạn snapshot khoảng 128 KiB.

Trong **Settings → Diagnostics**, UI có hai nút:

- **Copy diagnostics**: tạo snapshot, lưu bản cục bộ và copy nội dung vào clipboard.
- **Open log folder**: mở thư mục log bằng cơ chế open path hiện có.

Snapshot dùng tên `diagnostics-<UTC timestamp>.txt` trong `<data>/diagnostics` và chỉ giữ ba file mới nhất theo timestamp. Nếu lưu snapshot thất bại nhưng clipboard thành công, thông báo phải nói rõ đã copy nhưng không lưu được bản cục bộ; nếu clipboard thất bại thì báo lỗi và không tuyên bố thành công.

## 6. Background scheduling

### 6.1 Trạng thái cửa sổ

Thêm trạng thái `window_hidden` riêng. Không dùng lại field `hidden` hiện tại vì field đó là bộ lọc app ẩn trong catalog.

Trạng thái được cập nhật từ:

- Lệnh `Visible(false)`.
- Close-to-tray.
- `--background`.
- Viewport `visible`/`minimized`.
- Tray/IPC Show.

### 6.2 Chính sách wake-up

`src/scheduler.rs` cung cấp hàm thuần nhận:

- Cửa sổ có đang hiển thị hay không.
- Có updater/job đang chạy hay không.
- State có dirty hay không.
- Thời gian từ lần save/check gần nhất.
- Automatic checks có bật hay không.
- Có discovery retry cần chạy ngay hay không.

Kết quả là `Option<Duration>` hoặc yêu cầu repaint ngay.

Hành vi:

- Đang hiển thị: giữ 100 ms khi busy, 1 giây khi rảnh.
- Đang ẩn/minimized và rảnh: không có chu kỳ 1 giây.
- Đang ẩn nhưng dirty: wake đúng deadline autosave 750 ms.
- Đang ẩn nhưng có check/job: poll 250 ms.
- Đang ẩn và automatic checks bật: wake đúng lần check 12 phút tiếp theo.
- Khi có nhiều deadline, chọn deadline gần nhất; không cộng dồn timer.
- Không còn deadline: không yêu cầu repaint; event tray/IPC vẫn đánh thức.

Khi ẩn, `update()` vẫn xử lý event, updater completion, autosave, discovery retry, periodic check và viewport command, nhưng bỏ toàn bộ layout/paint panel.

### 6.3 Tray

- **Check for updates:** chạy nền, không mở/focus cửa sổ.
- **Open:** mở, unminimize và focus.
- **Settings:** mở và focus.
- **Quit:** thoát bình thường.
- Click trái tray icon: mở và focus.
- IPC Show/Quit giữ hành vi hiện tại.

### 6.4 Tiêu chí hiệu năng

Đo trên Windows bằng process thật:

- Ẩn nền, tắt auto-check: không có repaint định kỳ.
- Bật auto-check: check vẫn chạy đúng hạn khi ẩn.
- CPU trung bình dưới 0,1% trong 5 phút rảnh.
- Working set không tăng đều sau 30 phút.
- Mở lại từ tray trong khoảng 2 giây.
- Quit từ tray trong khoảng 5 giây.

Các ngưỡng CPU/RAM là kiểm thử cục bộ, không dùng làm hard gate CI vì runner có nhiễu. CI vẫn kiểm tra chức năng wake-up bằng unit test và process smoke.

## 7. CI và release gate

### 7.1 Cấu trúc workflow

Tách `.github/workflows/release.yml` thành:

1. **Build**
   - Chạy format, Clippy và test hiện có.
   - Build Normal MSI và Rollback MSI của bản hiện tại.
   - Ghi checksum cho cả hai.
   - Upload artifact nội bộ.
2. **Upgrade smoke**
   - Chỉ chạy sau Build.
   - Xác định N-1 stable từ tag/release.
   - Tải Normal MSI N-1 đã publish và Rollback MSI N-1.
   - Nếu N-1 chưa có Rollback MSI, build từ tag N-1 trong worktree tạm bằng rollback-only authoring.
   - Chạy kịch bản N-1 → N → N-1.
   - Upload log/artifact khi thất bại.
3. **Publish**
   - Chỉ chạy sau Upgrade smoke.
   - Publish release hiện tại với Normal MSI, Rollback MSI và `SHA256SUMS.txt`.
   - Với lần đầu 0.13.8, upload Rollback MSI 0.13.7 đã verify vào release 0.13.7 nếu asset chưa tồn tại; cập nhật `SHA256SUMS.txt` của 0.13.7 bằng cách giữ nguyên dòng checksum MSI gốc và thêm dòng checksum rollback.

Build/Smoke chỉ cần `contents: read`; Publish mới có `contents: write`.

### 7.2 Smoke process thật

Workflow chạy trên `windows-latest` với `XINGHE_DATA_DIR` tạm:

1. Cài N-1 Normal MSI.
2. Chạy N-1 ở background và chờ IPC window sẵn sàng.
3. Cài N Normal MSI trong khi process N-1 còn chạy.
4. Yêu cầu process cũ quit qua IPC, chờ process thoát.
5. Chạy N, xác minh ProductVersion, IPC, mở lại và quit.
6. Kiểm tra state sentinel vẫn còn.
7. Cài N-1 Rollback MSI trong khi N đang chạy.
8. Yêu cầu N quit, chờ process thoát.
9. Chạy N-1 rollback, xác minh ProductVersion, IPC và state sentinel.
10. Quit sạch.

Log MSI, log app và ảnh chụp lỗi được giữ làm artifact. Nếu runner không tạo được GUI process, job phải fail, không được im lặng bỏ qua smoke.

Không thêm test hook vào production path. Nếu cần helper CI, helper chỉ nằm trong workflow/script và không thay đổi hành vi ứng dụng.

## 8. Test plan

### 8.1 Unit test TDD

- Log xoay đúng ba file và giới hạn dung lượng.
- Snapshot bị giới hạn và không chứa dữ liệu nhạy cảm.
- Previous stable chọn đúng N-1.
- Không chọn prerelease, bản hiện tại hoặc bản mới hơn.
- Không nhảy sang N-2 khi N-1 thiếu rollback asset/digest.
- Normal selector bỏ qua rollback asset kể cả thứ tự asset.
- Rollback selector từ chối Normal MSI.
- Thiếu/sai digest và sai size fail closed.
- Upgrade/Rollback dùng chung generation/worker và không cho intent chồng lấn.
- Scheduler không đặt timer 1 giây khi ẩn rảnh.
- Scheduler wake đúng autosave, periodic check, discovery retry và busy polling.
- Minimized được xử lý như không render.
- Tray Check không mở cửa sổ; Show/Settings/Quit đúng hành vi.
- Dialog rollback và Copy diagnostics hoạt động trong headless egui test.

### 8.2 Integration/process test

- Giữ toàn bộ test singleton/IPC/legacy takeover hiện có.
- Chạy N-1 → N và N → N-1 bằng MSI thật trên máy Windows.
- Xác minh state sentinel, version, reopen và quit.
- Đo CPU/wake-up/working set khi ẩn.
- Kiểm tra Copy diagnostics bằng clipboard thật và snapshot đã che.

### 8.3 Release verification

- Tag khớp Cargo version 0.13.8.
- Normal và Rollback MSI đều có digest GitHub hợp lệ.
- `SHA256SUMS.txt` khớp cả hai asset.
- ProductVersion đúng 0.13.8.
- UpgradeCode cố định, ProductCode mới.
- Smoke pass trước publish.
- L3 security review trước push/release theo quy trình hiện tại.

## 9. Tiêu chí hoàn thành

1. Log rolling không vượt quá ba file 512 KiB.
2. Copy diagnostics tạo snapshot đã che, có log tail và thông báo lỗi rõ ràng.
3. UI chỉ rollback về N-1 stable và không tự động rollback.
4. Rollback dùng đúng asset `-rollback.msi`, verify SHA-256 trước khi cài.
5. Cài thất bại giữ phiên bản hiện tại; cài thành công relaunch bản N-1.
6. CI chặn publish nếu N-1 → N hoặc N → N-1 thất bại.
7. Khi ẩn rảnh không còn repaint 1 Hz; auto-check, autosave, tray và IPC vẫn hoạt động.
8. Tray Check không làm cửa sổ hiện lên.
9. Không thay đổi catalog, không bật signing, không xóa bản cài đặt cũ.
10. Mục 5 vẫn là công việc riêng của 0.13.9 sau demo được duyệt.

## 10. Rủi ro và cách giảm thiểu

- **Hai MSI làm tăng dung lượng release:** chỉ publish đúng hai asset, không kèm symbol/debug MSI.
- **Build lại source N-1 có thể lỗi với toolchain mới:** build trong worktree tạm, giữ log, fail workflow nếu không build được.
- **Rollback asset cũ chưa có:** bổ sung sau smoke, không sửa asset gốc.
- **GUI process trên CI không ổn định:** dùng runner Windows chuẩn, chờ IPC bằng điều kiện, không dùng sleep cố định, fail rõ ràng nếu không kiểm thử được.
- **Scheduler có thể làm treo timer:** viết hàm thuần, test mọi trạng thái, giữ event tray/IPC đánh thức.
- **Log lộ dữ liệu:** che hai lớp, test snapshot, không ghi header/credential/clipboard.
- **Rollback binary cũ không hiểu field mới:** chỉ dùng schema additive và giữ state ngoài thư mục cài đặt.

## 11. Ngoài phạm vi

- Animation, nebula motion, accessibility audit và keyboard/DPI overhaul thuộc 0.13.9.
- Real app pipeline và danh mục app thật thuộc mục 3.
- Code signing chứng thư thuộc mục 4.
- Portable replacement, server nội bộ hoặc kênh update khác GitHub.
- Refactor lớn UI hoặc thay đổi bố cục Galaxy.

## 12. Tham chiếu

- WiX v3 MajorUpgrade: https://docs.firegiant.com/wix3/xsd/wix/majorupgrade/
- WiX v3 upgrade authoring: https://docs.firegiant.com/wix3/tutorial/upgrades-and-modularization/checking-for-oldies/
