# M1 — Durable MSI pending removal

**Ngày:** 2026-11-28  
**Phạm vi:** sửa finding M1 trong `CODE_REVIEW.md` và remediation review độc lập F1–F4; không chạy MSI thật và không thay đổi bản cài đặt hiện có.

## Vấn đề

Windows Installer trả `1641` hoặc `3010` khi thao tác đã được chấp nhận nhưng cần khởi động lại Windows. Code cũ coi đây là gỡ hoàn tất, xóa installed state và hiển thị “Application removed”, trong khi MSI có thể vẫn còn tới sau reboot.

## Thay đổi ban đầu

### Backend

- Thêm `MsiRemovalExit` và `msi_removal_exit()` để tách biến:
  - `0`: hoàn tất;
  - `1641`/`3010`: cần restart;
  - mã khác/process bị chấm dứt: lỗi, giữ đúng mã hoặc lý do.
- Thêm `RemovalOutcome`, `removal_event()` và `Event::MsiRemovalPending`.
- MSI cần restart không còn bị ánh xạ thành `Removed` hoặc `Error`.
- Portable vẫn đi qua đường quarantine/cleanup và phát `Event::Removed`.

### State

- Thêm `State.pending_msi_removals: BTreeSet<String>` với `serde(default)`.
- Marker được lưu cùng `state.json` và tồn tại qua load/save.
- Khi load, marker của ID đã rời catalog bị prune; installed files không bị xóa.
- Track/pin của chính launcher tiếp tục được giữ.

### UI

- `Event::MsiRemovalPending` giữ installed entry, ghi pending marker, lưu ngay và yêu cầu restart Windows.
- Chặn install/remove/launch/auto-update khi ID đang pending.
- Card, table, details và removal dialog hiển thị “Restart required”.
- `save_now()` trả kết quả để handler không che mất lỗi persistence.

## Remediation review F1–F4

### F1 — Confirmation không phụ thuộc executable discovery

- Pending MSI được xác nhận bằng product code trực tiếp trong registry, không dựa vào việc executable còn tồn tại.
- Kiểm tra cả `HKCU` và `HKLM`, ở cả hai registry view 64-bit và 32-bit.
- Root `Uninstall` không tồn tại là một view rỗng đã kiểm tra, không phải lỗi. Lỗi truy cập/đọc khác trả `Unknown` và xử lý fail-closed.
- Chỉ trả `Absent` khi mọi view đã được kiểm tra thành công, kể cả view rỗng, và product code vắng mặt ở tất cả.
- Discovery mang thêm `complete` và `confirmed_removed`; lỗi mở root, enum key hoặc đọc value không còn bị bỏ qua.
- Pending installed entry được giữ trong kết quả discovery ngay cả khi executable đã biến mất.
- Khi load state, pending marker chỉ bị prune theo catalog; marker hợp lệ không bị xóa bởi migration.

### F2 — Mọi đường mở ứng dụng dùng chung guard

- Thêm `open_installed()` kiểm tra pending trước khi launch.
- `primary()` và menu “More → Open” dùng cùng guard; menu Open bị disable khi pending.
- “Open install folder” vẫn tách riêng và Remove bị disable khi pending.

### F3 — Test roundtrip đi qua production load/prune

- Thêm `State::load_with_catalog()` và `prune_removed_apps_with()` để test chạy đúng đường `State::load` với catalog được inject.
- Regression `m1_state_load_preserves_valid_pending_msi_removals_and_prunes_unknown_ids` xác nhận marker hợp lệ và installed entry còn sống sau load; marker của ID ngoài catalog bị prune.

### F4 — Regression đi qua worker/event/persistence thật

- Production `spawn_remove()` và test dùng chung `spawn_remove_inner()`.
- Test inject quyết định known-app và exit code của MSI; không chạy `msiexec` thật.
- Worker thật vẫn giữ `PACKAGE_MUTATION`, validate product code, phân loại exit, tạo event và gửi qua channel thật.
- UI test gửi event qua channel của `Launcher` và gọi `Launcher::events()`; save thành công/thất bại và state transition được kiểm tra, không chỉ gọi helper thuần.
- Discovery test đi qua `spawn_discover_inner()` dùng chung với production `spawn_discover()` và event channel thật.
- Event `Discovered` được dựng tại một chỗ duy nhất bởi `discovered_event()`; test-only wrapper không còn sao chép mapping bốn field.

### Tương thích trạng thái

- `State::save()` vẫn kiểm tra file hiện có bằng production `State::load()` trước khi ghi.
- Khi discovery chưa đầy đủ, UI không thay installed map, không xóa pending marker và không đánh dấu discovery hoàn tất.
- Khi discovery đầy đủ, UI chỉ xóa pending ID nằm trong `confirmed_removed`; pending chưa được xác nhận được merge lại và lưu bền vững.

## Remediation vòng 2 — R1–R3

### R1 Medium — thiếu root `Uninstall` bị coi là lỗi

- Thêm `registry_root()` để phân biệt: mở được, không tồn tại (`NotFound`) và lỗi thật.
- Root không tồn tại được coi là view rỗng đã kiểm tra. Chỉ lỗi truy cập/đọc khác mới làm discovery incomplete hoặc registration `Unknown`.
- `msi_registration_from_views()` chỉ trả `Absent` khi không có view nào báo present và không có view nào lỗi; trả `Present` nếu bất kỳ view nào thấy product code.
- Áp dụng cùng phân loại cho `msi_registration()` và vòng enumeration trong discovery.
- Regression: missing root là checked-empty; HKCU thiếu nhưng HKLM absent vẫn xác nhận pending; access-denied vẫn fail-closed; event discovery mang `complete` và `confirmed_removed`.

### R2 Low — mapping event discovery chưa dùng chung

- Thêm `discovered_event()` làm nơi duy nhất dựng `Event::Discovered`.
- Production `spawn_discover()` và test cùng đi qua `spawn_discover_inner()`; test inject registration và dùng channel/event thật.
- Test-only wrapper cũ sao chép mapping đã được xóa.

### R3 Low — thông báo incomplete hứa retry không tồn tại

- Thông báo đổi thành yêu cầu restart launcher để thử lại discovery, đúng với hành vi hiện tại.
- UI regression khóa nội dung “Restart Xinghe Launcher” trong trạng thái incomplete.

## TDD và kiểm chứng

Các lần chạy RED đã quan sát trước implementation:

```text
m1_discovery_keeps_pending_msi_without_executable_until_registration_absent
  assertion failed: !unknown.complete

m1_discovery_event_preserves_incomplete_confirmation
  assertion failed: !complete

m1_discovery_event_requires_complete_confirmed_absence
  assertion failed: expected "Restart Xinghe Launcher" in incomplete message

m1_registry_root_missing_is_a_checked_empty_view
  unresolved import/type MsiRegistrationView
```

Sau remediation, chạy offline trên source hiện tại:

| Lệnh | Kết quả |
| --- | --- |
| `cargo test --locked ... m1_ -- --nocapture` | 11 library + 5 binary passed |
| `cargo test --locked` | 119 library + 67 binary passed |
| `cargo fmt --check` | Pass |
| `cargo clippy --all-targets --all-features --locked -- -D warnings` | Pass |

## Giới hạn

Chưa chạy MSI thật, UAC, reboot thật hoặc UI end-to-end với MSI cần restart. Regression xác minh classifier, registry classification, worker/channel/event boundary, persistence và state reconciliation với process runner được inject. Việc xác nhận registry trên máy thật vẫn là hành vi cần thử khi phát hành.

## Review độc lập

Brief F1–F4: `C:\Users\Nhat\AppData\Local\Temp\xinghe-m1-review-brief.md`  
Báo cáo review ban đầu: `C:\Users\Nhat\AppData\Local\Temp\xinghe-m1-independent-review.md`  
Brief R1–R3: `C:\Users\Nhat\AppData\Local\Temp\xinghe-m1-r1-r3-review-brief.md`  
Báo cáo re-review F1–F4: `C:\Users\Nhat\AppData\Local\Temp\xinghe-m1-remediation-review.md`  
Focused diff hiện tại: `C:\Users\Nhat\AppData\Local\Temp\xinghe-m1-r1-r3.diff`  
Báo cáo re-review R1–R3: `C:\Users\Nhat\AppData\Local\Temp\xinghe-m1-r1-r3-review.md`  
Kết quả: **Accept — Critical 0, High 0, Medium 0, Low 0. M1 đã đóng.**