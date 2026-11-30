# Xinghe Launcher 0.13.8 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Ship Xinghe Launcher 0.13.8 with bounded local diagnostics, verified rollback to exactly the immediately previous stable release, quiet background scheduling, and a real-process MSI upgrade/rollback gate before publishing.

**Architecture:** Add focused `diagnostics` and `scheduler` modules; extend the existing updater with explicit Upgrade/Rollback intent and exact Normal/Rollback MSI selectors; integrate diagnostics and wake-up deadlines into the existing eframe UI without restructuring unrelated code. Build two WiX variants with one fixed UpgradeCode, and split release CI into Build → real-process N-1/N/N-1 Smoke → Publish.

**Tech Stack:** Rust 2024, eframe 0.31.1, egui 0.31.1, winit 0.30.13, windows-sys 0.61.2, WiX 3.14.1, cargo-wix 0.3.9, GitHub Actions.

**Spec:** `docs/superpowers/specs/2026-11-30-launcher-0138-upgrade-safety-design.md`

## Global Constraints

- Target version is `0.13.8`; Cargo version, release tag and MSI ProductVersion must align.
- Production catalog remains empty; do not add simulated applications.
- GitHub remains the only distribution/update channel; no private server or alternate update channel.
- Rollback means exactly the highest published stable release below the running version; never N-2, never prerelease/nightly.
- Normal update selector must accept only `xinghe-launcher-windows-x64-<version>.msi`; rollback selector must accept only `xinghe-launcher-windows-x64-<version>-rollback.msi`.
- Every self-update asset requires a valid GitHub SHA-256 digest, safe repository/URL validation, expected size and verify-before-persist.
- Install command remains fixed `msiexec /i <verified-msi> /passive /norestart`; no remote command lines.
- Both MSI variants use UpgradeCode `CA57A217-82E7-4C05-BE41-A070B8FDD745` and a fresh ProductCode.
- 0.13.7 original MSI must not be replaced or deleted; its rollback asset is additive and its checksum manifest keeps the original line unchanged.
- Logs stay below the existing data directory, at most three 512 KiB files; diagnostics snapshots stay at most 128 KiB with three newest files retained.
- Logs/snapshots redact real user/data/install paths, URL query/fragment, headers, cookies, tokens, credentials and clipboard contents.
- Screenshot/smoke diagnostic modes remain isolated and must not write logs or diagnostics to real user data.
- Hidden/minimized windows still process events, autosave, discovery retry, updater completions, tray/IPC and 12-minute checks, but skip panel layout/paint.
- Tray Check must remain hidden; Open/Settings show and focus; Quit exits without unnecessary focus.
- Keep signing disabled; do not add certificates or signing secrets.
- Do not delete user applications, preferences, data directories or prior installations.
- UI redesign/animation/accessibility overhaul remains deferred to 0.13.9 after an approved image demo.
- Use TDD: every new behavior starts with a failing test; run fresh verification before claiming completion.
- Do not push, tag, publish or modify GitHub releases until the user explicitly authorizes that handoff.

---

### Task 1: Exact Normal/Rollback selection and version ordering

**Files:**
- Modify: `app/src/model.rs:181-197`
- Modify: `app/src/updater.rs:22-124,255-279,297-381`
- Test: inline `#[cfg(test)]` modules in `app/src/model.rs` and `app/src/updater.rs`

**Interfaces:**
- Produces: `pub fn compare_versions(left: &str, right: &str) -> Option<std::cmp::Ordering>` in `model`.
- Produces: `pub enum UpdateIntent { Upgrade, Rollback }`, `struct SelectedPackage { release: Release, asset: Asset }`, `fn select_self_update_asset`, `fn select_update`, and `fn select_previous_stable_rollback` in `updater`.
- Keeps: `is_newer`, `CacheIdentity`, `Release`, `Asset`, and generic catalog `backend::select_asset`.

- [ ] **Step 1: Write failing version-order tests**

```rust
#[test]
fn compare_versions_orders_stable_and_prerelease_versions() {
    use std::cmp::Ordering;
    assert_eq!(compare_versions("v1.10.0", "1.9.0"), Some(Ordering::Greater));
    assert_eq!(compare_versions("2.0.0-rc.1", "2.0.0"), Some(Ordering::Less));
    assert_eq!(compare_versions("garbage", "1.0.0"), None);
}
```

- [ ] **Step 2: Write failing exact-asset tests**

```rust
#[test]
fn normal_selector_rejects_rollback_asset_even_when_it_is_first() {
    let release = release_with_assets(vec![
        asset("xinghe-launcher-windows-x64-0.13.8-rollback.msi"),
        asset("xinghe-launcher-windows-x64-0.13.8.msi"),
    ]);
    let selected = select_update(&[release], REPO, "0.13.7").unwrap().unwrap();
    assert_eq!(selected.asset.name, "xinghe-launcher-windows-x64-0.13.8.msi");
}

#[test]
fn rollback_selector_rejects_normal_msi_and_never_falls_back_to_n2() {
    let n1 = release_with_assets(vec![asset("xinghe-launcher-windows-x64-0.13.7.msi")]);
    let n2 = release_with_assets(vec![asset("xinghe-launcher-windows-x64-0.13.6-rollback.msi")]);
    let error = select_previous_stable_rollback(&[n1, n2], REPO, "0.13.8").unwrap_err();
    assert!(error.contains("0.13.7"));
    assert!(!error.contains("0.13.6-rollback"));
}
```

Add cases for wrong version in filename, wrong tag segment, external repo URL, query/fragment, missing digest, zero size, current/future releases, prerelease flags and semver-prerelease tags.

- [ ] **Step 3: Run tests and verify the expected failures**

Run: `cargo test --locked --manifest-path app/Cargo.toml compare_versions_orders_stable_and_prerelease_versions`
Expected: FAIL because `compare_versions` is missing.

Run: `cargo test --locked --manifest-path app/Cargo.toml normal_selector_rejects_rollback_asset_even_when_it_is_first`
Expected: FAIL because `UpdateIntent` and exact selectors are missing.

- [ ] **Step 4: Implement version comparison and exact selectors**

```rust
pub fn compare_versions(left: &str, right: &str) -> Option<std::cmp::Ordering> {
    Some(version(left)?.cmp_precedence(&version(right)?))
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    compare_versions(latest, current) == Some(std::cmp::Ordering::Greater)
}
```

In `updater`, derive the expected filename from the parsed release version, compare it exactly and case-sensitively, then require a positive size, valid SHA-256, HTTPS GitHub release URL in the configured repo, exact tag path segment and exact URL basename. Sort valid Normal candidates by descending version. For rollback, choose the highest stable version below current first, then validate only that release's rollback asset; if invalid, return an error naming N-1 and never inspect N-2.

- [ ] **Step 5: Run selector and existing updater tests**

Run: `cargo test --locked --manifest-path app/Cargo.toml updater::tests`
Expected: PASS after updating existing fixtures to use exact versioned Normal asset names.

- [ ] **Step 6: Review task diff**

```bash
git diff --check
git diff -- app/src/model.rs app/src/updater.rs
```

Do not commit unless the user explicitly authorizes a source commit.

### Task 2: Paginated candidate fetching

**Files:**
- Modify: `app/src/updater.rs:228-236,297-381,495-564`
- Test: inline `updater::tests`

**Interfaces:**
- Consumes: `UpdateIntent`, `SelectedPackage`, exact selectors from Task 1.
- Produces: `struct FetchedCandidates { updates: Vec<Release>, stable: Vec<Release> }` and `fn fetch_candidates(repo: String, track: String, pinned: Option<String>) -> Result<FetchedCandidates, String>`.
- Changes: `CheckFetch` returns `Result<FetchedCandidates, String>`.

- [ ] **Step 1: Write failing pagination tests**

```rust
#[test]
fn rollback_candidate_can_be_found_after_the_first_page() {
    let pages = vec![
        (1, vec![release("v0.13.8", false)]),
        (2, vec![release("v0.13.7", false)]),
        (3, vec![]),
    ];
    let fetched = collect_pages(|page| Ok(pages.iter().find(|(n, _)| *n == page).unwrap().1.clone())).unwrap();
    let rollback = select_previous_stable_rollback(&fetched.stable, REPO, "0.13.8").unwrap().unwrap();
    assert_eq!(rollback.release.tag, "v0.13.7");
}
```

Add tests proving drafts are excluded, stable track excludes prereleases, nightly track uses prereleases, pinned uses the exact tag, and the stable rollback list is independent of pinned/nightly.

- [ ] **Step 2: Run the pagination test and verify it fails**

Run: `cargo test --locked --manifest-path app/Cargo.toml rollback_candidate_can_be_found_after_the_first_page`
Expected: FAIL because `FetchedCandidates` and `collect_pages` do not exist.

- [ ] **Step 3: Implement page collection and candidate projection**

Use `per_page=100`, request pages sequentially until an empty page, parse each release with the existing parser, exclude drafts, and project:
- `updates`: stable releases for stable track, prereleases for nightly track, or the exact pinned release.
- `stable`: every published non-prerelease release across all pages.

Keep network work in the existing updater worker. Preserve request generation and queued-check behavior.

- [ ] **Step 4: Run all updater tests**

Run: `cargo test --locked --manifest-path app/Cargo.toml updater::tests`
Expected: PASS.

- [ ] **Step 5: Review task diff**

```bash
git diff --check
git diff -- app/src/updater.rs
```

Do not commit unless the user explicitly authorizes a source commit.

### Task 3: Dual-candidate updater state machine and install hardening

**Files:**
- Modify: `app/src/updater.rs:185-236,405-724`
- Test: inline `updater::tests`

**Interfaces:**
- Consumes: `FetchedCandidates`, `SelectedPackage`, `UpdateIntent`.
- Produces: `struct PreparedPackage { selected: SelectedPackage, path: PathBuf }`.
- Produces getters: `rollback_tag()`, `intent()`, `intent_tag()`, `intent_asset_name()`, `verified_download_path()`, `is_checking_rollback()`, `is_busy()`, and `cancel_download()`.
- Produces test-only seam: `#[cfg(test)] pub(crate) fn set_test_candidates(update: Option<SelectedPackage>, rollback: Option<SelectedPackage>)` on `Updater`; it is compiled out of release builds.
- Changes: `prepare`/`prepare_with` and `can_prepare` accept `UpdateIntent`; `Completion::Downloaded` carries `PreparedPackage`.

- [ ] **Step 1: Write failing dual-candidate and overlap tests**

```rust
#[test]
fn normal_and_rollback_candidates_coexist_without_cross_selection() {
    let mut updater = test_updater();
    updater.apply(checked_completion_with(
        update_package("v0.13.8"),
        rollback_package("v0.13.7"),
    ));
    assert_eq!(updater.release_tag(), Some("v0.13.8"));
    assert_eq!(updater.rollback_tag(), Some("v0.13.7"));
    assert!(updater.can_prepare(UpdateIntent::Upgrade));
    assert!(updater.can_prepare(UpdateIntent::Rollback));
}

#[test]
fn prepared_rollback_blocks_normal_prepare_and_dismiss() {
    let mut updater = test_updater();
    updater.apply(checked_completion_with(update_package("v0.13.8"), rollback_package("v0.13.7")));
    updater.prepare_with(REPO, temp_dir(), UpdateIntent::Rollback, |_, _| Ok(())).unwrap();
    assert!(!updater.can_prepare(UpdateIntent::Upgrade));
    updater.dismiss();
    assert_eq!(updater.rollback_tag(), Some("v0.13.7"));
}
```

Add tests for stale completions, queued checks, download failure retry, cancellation, normal dismissal preserving rollback, and cache separation between same-version Normal/Rollback packages.

- [ ] **Step 2: Run tests and verify they fail**

Run: `cargo test --locked --manifest-path app/Cargo.toml normal_and_rollback_candidates_coexist_without_cross_selection`
Expected: FAIL because dual-candidate state does not exist.

- [ ] **Step 3: Implement dual-candidate state**

Store `update_candidate`, `rollback_candidate`, `rollback_checking`, active `intent`, `prepared`, and an optional shared `Arc<TransferControl>`. A check selects both candidates independently. Preparing clones the selected `SelectedPackage`, freezes its intent and asset, and reuses the existing worker/cache/download machinery. Dismiss clears only the Normal offer before download and never clears rollback. Reject a second intent while checking, downloading, installing or prepared.

- [ ] **Step 4: Write failing tamper tests**

```rust
#[test]
fn tampering_after_ready_prevents_installer_invocation() {
    let prepared = prepared_package_with_valid_file();
    std::fs::write(&prepared.path, b"tampered").unwrap();
    let installed = AtomicBool::new(false);
    let result = restart_with_prepared(prepared, |_| {
        installed.store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(0)
    }, || Ok(()));
    assert!(result.is_err());
    assert!(!installed.load(std::sync::atomic::Ordering::SeqCst));
}
```

- [ ] **Step 5: Run tamper test and verify it fails**

Run: `cargo test --locked --manifest-path app/Cargo.toml tampering_after_ready_prevents_installer_invocation`
Expected: FAIL because the current install path does not re-verify the cached MSI.

- [ ] **Step 6: Re-verify in the install worker**

Wrap the injected installer with `verify_installer(path, &prepared.asset)` before calling it. Keep `msiexec /i <path> /passive /norestart`, exit classification `0/1641/3010`, relaunch `--after-update`, and retry semantics. Verification failure clears the prepared package so a fresh download is required; MSI failure retains the verified package for install retry.

- [ ] **Step 7: Run updater tests and Clippy**

Run: `cargo test --locked --manifest-path app/Cargo.toml updater::tests`
Run: `cargo clippy --locked --manifest-path app/Cargo.toml --all-targets --all-features -- -D warnings`
Expected: PASS.

- [ ] **Step 8: Review task diff**

```bash
git diff --check
git diff -- app/src/updater.rs
```

Do not commit unless the user explicitly authorizes a source commit.

### Task 4: Rollback confirmation and intent-aware UI

**Files:**
- Modify: `app/src/ui.rs:28-35,709-947,995-1005,1189-1326,2224-2288,2525-2547`
- Test: inline `ui::tests`

**Interfaces:**
- Consumes: `UpdateIntent`, updater getters and intent-aware `prepare` from Task 3.
- Produces: `Dialog::Rollback(String)` and headless UI behavior for offering, confirming, cancelling and disabling rollback.

- [ ] **Step 1: Write failing UI tests**

```rust
#[test]
fn settings_shows_rollback_only_for_previous_stable_candidate() {
    let (mut launcher, ctx, _temp) = header_fixture("dark");
    launcher.self_update.set_test_candidates(
        Some(update_package("v0.13.8")),
        Some(rollback_package("v0.13.6")),
    );
    launcher.dialog = Some(Dialog::Settings);
    let output = ctx.run(header_input(Vec::new()), |ctx| launcher.dialogs(ctx));
    assert!(output.shapes.iter().any(|clipped| match &clipped.shape {
        Shape::Text(text) => text.galley.job.text == "Rollback to v0.13.6",
        _ => false,
    }));
}

#[test]
fn rollback_confirmation_can_be_cancelled_without_preparing() {
    let (mut launcher, ctx, _temp) = header_fixture("dark");
    launcher.dialog = Some(Dialog::Rollback("v0.13.6".into()));
    let output = ctx.run(header_input(Vec::new()), |ctx| launcher.dialogs(ctx));
    let cancel = rendered_text_center(&output, "Cancel");
    let _ = ctx.run(pointer_frame(cancel, true), |ctx| launcher.dialogs(ctx));
    let _ = ctx.run(pointer_frame(cancel, false), |ctx| launcher.dialogs(ctx));
    assert!(launcher.dialog.is_none());
    assert!(launcher.self_update.verified_download_path().is_none());
}
```

Do not add production test hooks; use `header_fixture`, `header_input`, `pointer_frame`, `rendered_text_center` and `set_test_candidates`. Add the `update_package`/`rollback_package` fixture helpers under `ui::tests` only. The running Cargo version remains `0.13.7` until Task 11, so the actual N-1 rollback fixture uses `v0.13.6`.

- [ ] **Step 2: Run UI tests and verify they fail**

Run: `cargo test --locked --manifest-path app/Cargo.toml settings_shows_rollback_only_for_previous_stable_candidate`
Expected: FAIL because the rollback dialog/control does not exist.

- [ ] **Step 3: Implement confirmation and Settings control**

Add `Dialog::Rollback(String)`. In Settings → Xinghe Launcher updates, show **Rollback to `<tag>`** only when `rollback_tag()` is present and `can_prepare(UpdateIntent::Rollback)` is true. The dialog states N-1 only, preservation of preferences/state/user apps, no automatic rollback, and download/SHA-256 verification before install. Confirm calls `prepare(repo, data, UpdateIntent::Rollback)`; Cancel only closes the dialog.

- [ ] **Step 4: Make banner and shutdown intent-aware**

Use `intent()` to show `ROLLBACK`, “Download rollback”, “Restart to roll back”, and “Retry rollback”. Disable dismiss and other intents while busy or prepared. Call `self_update.cancel_download()` from `quit()` before cancelling catalog jobs.

- [ ] **Step 5: Run UI and updater tests**

Run: `cargo test --locked --manifest-path app/Cargo.toml ui::tests`
Run: `cargo test --locked --manifest-path app/Cargo.toml updater::tests`
Expected: PASS.

- [ ] **Step 6: Review task diff**

```bash
git diff --check
git diff -- app/src/ui.rs
```

Do not commit unless the user explicitly authorizes a source commit.

### Task 5: Pure background wake-up scheduler

**Files:**
- Create: `app/src/scheduler.rs`
- Modify: `app/src/main.rs:3-7`
- Test: inline `scheduler::tests`

**Interfaces:**
- Produces:

```rust
pub struct SchedulerInput {
    pub window_hidden: bool,
    pub busy: bool,
    pub dirty: bool,
    pub since_save: Duration,
    pub since_check: Duration,
    pub automatic_checks: bool,
    pub discovery_retry_ready: bool,
}

pub fn next_delay(input: SchedulerInput) -> Option<Duration>;
```

- [ ] **Step 1: Write failing scheduler tests**

```rust
#[test]
fn hidden_idle_window_has_no_periodic_repaint() {
    assert_eq!(next_delay(SchedulerInput {
        window_hidden: true,
        busy: false,
        dirty: false,
        since_save: Duration::from_secs(10),
        since_check: Duration::from_secs(10),
        automatic_checks: false,
        discovery_retry_ready: false,
    }), None);
}

#[test]
fn hidden_dirty_window_wakes_at_the_autosave_deadline() {
    assert_eq!(next_delay(SchedulerInput {
        window_hidden: true,
        busy: false,
        dirty: true,
        since_save: Duration::from_millis(500),
        since_check: Duration::from_secs(10),
        automatic_checks: false,
        discovery_retry_ready: false,
    }), Some(Duration::from_millis(250)));
}
```

Add tests for 250 ms hidden busy polling, 100 ms visible busy polling, 1 s visible idle, exact 12-minute check deadline, nearest-deadline selection, overdue deadlines returning zero, and ready discovery retry returning zero.

- [ ] **Step 2: Run tests and verify they fail**

Run: `cargo test --locked --manifest-path app/Cargo.toml scheduler::tests`
Expected: FAIL because `scheduler.rs` does not exist.

- [ ] **Step 3: Implement the pure scheduler**

```rust
const AUTOSAVE: Duration = Duration::from_millis(750);
const CHECK: Duration = Duration::from_secs(720);
const VISIBLE_IDLE: Duration = Duration::from_secs(1);
const VISIBLE_BUSY: Duration = Duration::from_millis(100);
const HIDDEN_BUSY: Duration = Duration::from_millis(250);

pub fn next_delay(input: SchedulerInput) -> Option<Duration> {
    if input.discovery_retry_ready {
        return Some(Duration::ZERO);
    }
    let mut deadlines = Vec::new();
    if input.dirty {
        deadlines.push(AUTOSAVE.saturating_sub(input.since_save));
    }
    if input.automatic_checks {
        deadlines.push(CHECK.saturating_sub(input.since_check));
    }
    if input.window_hidden {
        if input.busy {
            deadlines.push(HIDDEN_BUSY);
        }
        deadlines.into_iter().min()
    } else {
        let base = if input.busy { VISIBLE_BUSY } else { VISIBLE_IDLE };
        deadlines.push(base);
        deadlines.into_iter().min()
    }
}
```

- [ ] **Step 4: Run scheduler tests**

Run: `cargo test --locked --manifest-path app/Cargo.toml scheduler::tests`
Expected: PASS.

- [ ] **Step 5: Review task diff**

```bash
git diff --check
git diff -- app/src/main.rs app/src/scheduler.rs
```

Do not commit unless the user explicitly authorizes a source commit.

### Task 6: Visibility-aware rendering and tray behavior

**Files:**
- Modify: `app/src/ui.rs:244-291,949-1005,1083-1093,2224-2288,2893-2943`
- Modify: `app/src/desktop.rs:709-780`
- Test: inline `ui::tests` and `desktop::tests`

**Interfaces:**
- Consumes: `scheduler::next_delay` from Task 5.
- Produces: `Launcher.window_hidden: bool`, `show_window(ctx)`, `set_window_hidden(ctx, bool)`, `should_render(minimized: bool) -> bool`, and `autosave_if_due()`.
- Preserves: existing `Launcher.hidden` catalog filter, IPC Show/Quit, singleton handshake, smoke/screenshot timers.

- [ ] **Step 1: Write failing visibility/tray tests**

```rust
#[test]
fn settings_event_shows_and_focuses_the_window() {
    let mut launcher = test_launcher();
    launcher.window_hidden = true;
    let ctx = Context::default();
    launcher.handle_desktop_event(&ctx, DesktopEvent::Settings);
    assert!(!launcher.window_hidden);
    assert_eq!(launcher.dialog, Some(Dialog::Settings));
}

#[test]
fn hidden_or_minimized_window_skips_rendering_but_keeps_autosave() {
    let mut launcher = test_launcher();
    launcher.window_hidden = true;
    assert!(!launcher.should_render(false));
    launcher.window_hidden = false;
    assert!(!launcher.should_render(true));
    launcher.dirty = true;
    launcher.saved = Instant::now() - Duration::from_millis(800);
    launcher.autosave_if_due();
    assert!(!launcher.dirty);
}
```

The implementation sends `ViewportCommand::Visible(true)`, `Minimized(false)` and `Focus` from `show_window`; existing Show tests continue to cover the viewport command path. Add a desktop test proving tray menu actions no longer issue generic `Visible(true)`/`Focus`; keep left-click Show behavior unchanged.

- [ ] **Step 2: Run tests and verify they fail**

Run: `cargo test --locked --manifest-path app/Cargo.toml settings_event_shows_and_focuses_the_window`
Expected: FAIL because `window_hidden` and centralized Settings show behavior do not exist.

- [ ] **Step 3: Implement visibility state and show helpers**

Add `window_hidden`, initialized from `options.background`. Update it whenever the app sends `Visible(false/true)`, on close-to-tray hide, TrayHint Done, Show, Settings, and background startup. Poll `ctx.input(|i| i.viewport().minimized).unwrap_or(false)` every update. Do not reuse `Launcher.hidden`.

- [ ] **Step 4: Suppress only rendering while hidden/minimized**

Keep event draining, updater completions, discovery retry, autosave, periodic checks, viewport commands and smoke/screenshot logic. Wrap only `paint_background`, header/footer, `CentralPanel`, dialogs and toast in `if !window_hidden && !minimized`.

- [ ] **Step 5: Replace the unconditional repaint block**

Build `SchedulerInput` from `window_hidden || minimized`, catalog/updater busy state, persistence-capable dirty state, `saved.elapsed()`, `checked.elapsed()`, automatic-check capability, and `discovery_retry_ready()`. Call `ctx.request_repaint_after(delay)` only when `next_delay` returns `Some`.

- [ ] **Step 6: Fix tray menu focus behavior**

Remove the unconditional viewport commands from the tray menu handler in `desktop.rs`. Let `handle_desktop_event` show/focus for Show and Settings only. Check stays background-only; Quit follows normal shutdown; left-click tray behavior remains unchanged.

- [ ] **Step 7: Run UI, desktop and scheduler tests**

Run: `cargo test --locked --manifest-path app/Cargo.toml ui::tests`
Run: `cargo test --locked --manifest-path app/Cargo.toml desktop::tests`
Run: `cargo test --locked --manifest-path app/Cargo.toml scheduler::tests`
Expected: PASS.

- [ ] **Step 8: Review task diff**

```bash
git diff --check
git diff -- app/src/ui.rs app/src/desktop.rs
```

Do not commit unless the user explicitly authorizes a source commit.

### Task 7: Bounded rolling log, redaction and diagnostics snapshots

**Files:**
- Create: `app/src/diagnostics.rs`
- Modify: `app/Cargo.toml:12-30`
- Modify: `app/Cargo.lock`
- Test: inline `diagnostics::tests`

**Interfaces:**
- Produces: `pub fn init(data_dir: &Path) -> Result<LoggerStatus, String>`, `pub fn status() -> LoggerStatus`, `pub fn redact(text: &str, data_dir: &Path) -> String`, `pub fn write_snapshot(data_dir: &Path, snapshot: &Snapshot) -> Result<PathBuf, String>`, and `pub fn export_snapshot(data_dir: &Path, snapshot: &Snapshot) -> ExportResult`.
- Produces: `pub struct Snapshot` with owned strings for app/OS/architecture, settings, updater intent/phase/status/tag, last check, pending MSI removals and log tail.
- Uses: `log = "0.4"` and `arboard = "3"`; `chrono` already provides UTC timestamps.

- [ ] **Step 1: Write failing rotation/redaction/snapshot tests**

```rust
#[test]
fn rolling_log_keeps_only_three_bounded_files() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = RollingLog::new(dir.path(), 512).unwrap();
    for i in 0..20 {
        log.append(&format!("line {i} {}", "x".repeat(80))).unwrap();
    }
    let files = log_files(dir.path());
    assert_eq!(files.len(), 3);
    for file in files {
        assert!(std::fs::metadata(file).unwrap().len() <= 512);
    }
}

#[test]
fn redaction_removes_real_paths_url_secrets_and_clipboard_like_values() {
    let data = Path::new("C:/Users/Alice/AppData/Local/Xinghe Launcher");
    let text = "path=C:/Users/Alice/AppData/Local/Xinghe Launcher/state.json https://api.github.com/x?token=secret Authorization: Bearer abc clipboard=hello";
    let redacted = redact(text, data);
    assert!(!redacted.contains("Alice"));
    assert!(!redacted.contains("secret"));
    assert!(!redacted.contains("Bearer abc"));
    assert!(!redacted.contains("clipboard=hello"));
}
```

Add tests proving snapshots are at most 128 KiB, contain at most 200 log lines, retain only the three newest `diagnostics-*.txt` files, and never embed full state JSON or environment variables.

- [ ] **Step 2: Run tests and verify they fail**

Run: `cargo test --locked --manifest-path app/Cargo.toml diagnostics::tests`
Expected: FAIL because `diagnostics.rs` does not exist.

- [ ] **Step 3: Implement the logger**

Implement `log::Log` with a `OnceLock<Mutex<LogState>>`. `LogState` owns the current `File`, current byte length, log directory and last error. Cap each formatted line at 4 KiB. Before a write that would exceed 512 KiB, rotate `launcher.log` → `.1` → `.2`, removing the oldest `.2` first. If rotation or writing fails, retain the current file, store a redacted error in `LoggerStatus`, and never panic or block the UI.

`init` creates `<data>/logs`, opens `launcher.log`, installs the logger at `Info` level, and installs a panic hook that logs through `try_lock` before delegating to the previous hook. CLI diagnostic modes never call `init`.

- [ ] **Step 4: Implement snapshots and clipboard export**

Format a bounded text snapshot from `Snapshot`. Read only the last 128 KiB of `launcher.log`, then keep at most 200 complete lines. Redact the final text again before writing/copying. Write `<data>/diagnostics/diagnostics-<UTC>.txt` using `chrono::Utc::now().format("%Y%m%dT%H%M%SZ")` for a Windows-safe, sortable timestamp; if the path already exists, append a numeric suffix before `.txt`. Retain the three newest by filename, and use `arboard::Clipboard` for a feedback-capable `set_text`.

`ExportResult` reports `snapshot_path: Option<PathBuf>`, `copied: bool`, and `error: Option<String>`. Save failure does not prevent a clipboard attempt; clipboard failure is always reported as failure even if a snapshot file was saved.

- [ ] **Step 5: Run diagnostics tests and Clippy**

Run: `cargo test --locked --manifest-path app/Cargo.toml diagnostics::tests`
Run: `cargo clippy --locked --manifest-path app/Cargo.toml --all-targets --all-features -- -D warnings`
Expected: PASS.

- [ ] **Step 6: Review task diff**

```bash
git diff --check
git diff -- app/Cargo.toml app/Cargo.lock app/src/diagnostics.rs
```

Do not commit unless the user explicitly authorizes a source commit.

### Task 8: Logger integration and Settings diagnostics actions

**Files:**
- Modify: `app/src/main.rs:3-7,105-148`
- Modify: `app/src/ui.rs:407-409,2289-2548`
- Modify: `app/src/desktop.rs` lifecycle/tray/IPC points
- Modify: `app/src/updater.rs` check/download/install/relaunch points
- Test: inline `ui::tests`; process verification for log creation

**Interfaces:**
- Consumes: Task 7 `init`, `status`, `Snapshot`, `export_snapshot`.
- Produces: ordinary-mode logging before IPC/singleton, Settings → Diagnostics controls, centralized log calls, and `fn handle_diagnostics_export(&mut self, result: diagnostics::ExportResult)` for testable outcome messaging.

- [ ] **Step 1: Write failing UI tests for diagnostics actions**

```rust
#[test]
fn settings_exposes_copy_diagnostics_and_open_log_folder() {
    let launcher = test_launcher();
    let text = render_settings(&launcher);
    assert!(text.contains("Copy diagnostics"));
    assert!(text.contains("Open log folder"));
}

#[test]
fn clipboard_failure_is_reported_without_a_success_toast() {
    let mut launcher = test_launcher();
    launcher.handle_diagnostics_export(diagnostics::ExportResult {
        snapshot_path: None,
        copied: false,
        error: Some("clipboard unavailable".into()),
    });
    let (text, error, _) = launcher.toast.unwrap();
    assert!(error);
    assert!(text.contains("clipboard unavailable"));
}
```

`handle_diagnostics_export(ExportResult)` is production UI logic; the test injects only its result value. The Copy button calls `diagnostics::export_snapshot`.

- [ ] **Step 2: Run tests and verify they fail**

Run: `cargo test --locked --manifest-path app/Cargo.toml settings_exposes_copy_diagnostics_and_open_log_folder`
Expected: FAIL because the controls do not exist.

- [ ] **Step 3: Initialize logging in ordinary mode**

After successful CLI parse and only when `!options.diagnostic()`, call `diagnostics::init(&model::data_dir())` before `--quit` IPC and singleton acquisition. Log init failure without preventing launch; expose it through `diagnostics::status()` in Settings.

- [ ] **Step 4: Add structured lifecycle logging**

Use `log::info!/warn!/error!` for process start/version, singleton acquire/takeover, IPC Show/Quit, tray actions, background hide/show/minimize, updater check/selection/download/verify/install/relaunch/MSI exit, discovery retry, state-save failure and diagnostics export. The logger redacts every line. Do not log headers, cookies, tokens, full state, release notes, environment variables or clipboard contents.

- [ ] **Step 5: Add Settings → Diagnostics**

Add a section with logger status, **Copy diagnostics**, and **Open log folder**. Build `Snapshot` from current settings/updater state, call `export_snapshot`, and route outcomes through `message()`. If a snapshot saved but clipboard failed, say both facts. If clipboard succeeded but save failed, say both facts. Reuse `open_path()` for the log directory.

- [ ] **Step 6: Run tests and a real ordinary-mode log smoke**

Run: `cargo test --locked --manifest-path app/Cargo.toml ui::tests`
Run the release binary with a temporary `XINGHE_DATA_DIR`, open Settings, invoke Copy diagnostics, quit, then assert `logs/launcher.log` and `diagnostics/diagnostics-*.txt` exist and contain no raw test path.

- [ ] **Step 7: Review task diff**

```bash
git diff --check
git diff -- app/src/main.rs app/src/ui.rs app/src/desktop.rs app/src/updater.rs
```

Do not commit unless the user explicitly authorizes a source commit.

### Task 9: Dual-MSI build with WiX preprocessor authoring

**Files:**
- Modify: `app/wix/main.wxs:26-29`
- Modify: `app/build-msi.ps1:1-55`
- Create: `app/verify-msi.ps1`
- Test: actual local Normal/Rollback build and MSI database assertions

**Interfaces:**
- Consumes: WiX 3.14.1 and cargo-wix 0.3.9 already pinned by the project.
- Produces: explicit `xinghe-launcher-windows-x64-<version>.msi` and `xinghe-launcher-windows-x64-<version>-rollback.msi` paths; no “newest MSI” heuristic.

- [ ] **Step 1: Make downgrade authoring conditional**

```xml
<MajorUpgrade Schedule="afterInstallInitialize" MigrateFeatures="yes">
  <?ifdef AllowDowngrades ?>
    AllowDowngrades="yes"
  <?else ?>
    DowngradeErrorMessage="A newer version of [ProductName] is already installed. Setup will now exit."/>
  <?endif ?>
</MajorUpgrade>
```

Keep `Product Id="*"`, `Package Id="*"` and fixed UpgradeCode unchanged.

- [ ] **Step 2: Rewrite build-msi.ps1 around one EXE and two explicit outputs**

Add `[ValidateSet("Normal", "Rollback", "Both")] [string]$Variant = "Both"` and `[string]$OutputDir = "<project>/dist"`. Build once:

```powershell
cargo build --locked --release --manifest-path app\Cargo.toml `
  --target x86_64-pc-windows-msvc --bin xinghe-launcher
```

Before each `cargo wix` link, remove only stale `app/target/wix/*.wixobj`. Package with `--no-build`, explicit `--target-bin-dir`, explicit `--output`, and for Rollback only `--compiler-arg "-dAllowDowngrades=yes"`. Return the exact output paths; never select by LastWriteTime.

- [ ] **Step 3: Add verify-msi.ps1**

Query `ProductVersion`, `ProductCode` and `UpgradeCode` through read-only Windows Installer COM. Assert:
- ProductVersion equals Cargo version.
- UpgradeCode equals `{CA57A217-82E7-4C05-BE41-A070B8FDD745}`.
- Normal contains `NOT WIX_DOWNGRADE_DETECTED`; Rollback omits it.
- Normal and Rollback ProductCodes differ.
- Both filenames match the exact public convention.

Extract the payload with WiX `dark.exe` to a temp directory and assert both MSIs contain the same `xinghe-launcher.exe` SHA-256 as the compiled EXE. Clean only the temp extraction directory created by the script.

- [ ] **Step 4: Build and verify both variants**

Run from the worktree root:

```powershell
$ErrorActionPreference = "Stop"
$version = (cargo metadata --no-deps --format-version 1 --manifest-path app/Cargo.toml | ConvertFrom-Json).packages[0].version
$normal = "app/dist/xinghe-launcher-windows-x64-$version.msi"
$rollback = "app/dist/xinghe-launcher-windows-x64-$version-rollback.msi"
powershell -ExecutionPolicy Bypass -File app/build-msi.ps1 -Variant Both
powershell -ExecutionPolicy Bypass -File app/verify-msi.ps1 -MsiPath $normal -ExpectedVersion $version -Intent Normal
powershell -ExecutionPolicy Bypass -File app/verify-msi.ps1 -MsiPath $rollback -ExpectedVersion $version -Intent Rollback
```

Expected: both builds succeed and all identity/downgrade/payload assertions pass.

- [ ] **Step 5: Review task diff**

```bash
git diff --check
git diff -- app/wix/main.wxs app/build-msi.ps1 app/verify-msi.ps1
```

Do not commit unless the user explicitly authorizes a source commit.

### Task 10: Build → real-process smoke → publish workflow

**Files:**
- Modify: `.github/workflows/release.yml:1-126`
- Create: `app/smoke-upgrade.ps1`
- Create: `app/build-previous-rollback.ps1`
- Modify: `app/RELEASE.md:23-108`
- Test: PowerShell script parameter/validation tests and a real Windows N-1/N/N-1 run

**Interfaces:**
- Consumes: Task 9 explicit MSI outputs and verification.
- Produces: internal build artifacts, a smoke result artifact, and publish-only-after-smoke release behavior.

- [ ] **Step 1: Write failing script validation tests**

Use PowerShell parser checks plus small fixture tests for:
- Exact Normal/Rollback filename validation.
- N-1 selection choosing highest stable below current, not array order.
- Missing/invalid N-1 rollback never falling back to N-2.
- State sentinel preservation check.
- MSI exit acceptance limited to `0`, `1641`, `3010`.

Run: `powershell -ExecutionPolicy Bypass -File app/smoke-upgrade.ps1 -WhatIf`
Expected: initial script fails because it does not exist; after implementation, `-WhatIf` validates parameters without installing anything.

- [ ] **Step 2: Split release.yml into three jobs**

1. `build`: `contents: read`; tag/version check, fmt, Clippy, tests, cargo-wix install, `build-msi.ps1 -Variant Both`, checksums, `verify-msi.ps1`, artifact upload. Signing remains disabled.
2. `smoke`: `needs: build`, `contents: read`; download exact artifacts, resolve N-1, obtain/build its rollback MSI, run `smoke-upgrade.ps1`, upload logs/screenshots on failure.
3. `publish`: `needs: smoke`, `contents: write`; download verified artifacts, publish current Normal/Rollback/checksums, additively backfill N-1 rollback, preserve old checksum lines, verify GitHub `sha256:` digests.

No job may publish before smoke succeeds.

- [ ] **Step 3: Implement build-previous-rollback.ps1**

Accept `-Tag` and `-OutputPath`. Create a detached temporary worktree at the exact tag, apply only the WiX preprocessor authoring from Task 9 to that worktree's `wix/main.wxs`, build its EXE once, package Rollback with `-dAllowDowngrades=yes`, verify ProductVersion/UpgradeCode/payload, and copy the explicit rollback MSI to `OutputPath`. Never change N-1 Cargo source/version. Fail if the tag is missing or verification fails.

- [ ] **Step 4: Implement smoke-upgrade.ps1 without production hooks**

Parameters: `-CurrentNormalMsi`, `-CurrentRollbackMsi`, `-PreviousNormalMsi`, `-PreviousRollbackMsi`, `-ExpectedCurrentVersion`, `-ExpectedPreviousVersion`, `-WorkDir`.

The script must:
1. Create a temp `XINGHE_DATA_DIR` and seed `settings.dismissed_notices` with a unique sentinel.
2. Install N-1 Normal using `/passive /norestart /l*v`.
3. Start installed N-1 with `--background --offline`; wait conditionally for `FindWindowW("XingheLauncher.Ipc.013", null)` and process liveness.
4. Install Current Normal while N-1 runs; invoke installed N-1 `--quit`; wait on its process handle.
5. Start Current; verify EXE hash, ProductVersion, IPC readiness, sentinel, second-process activation/reopen, and clean `--quit`.
6. Install Previous Rollback while Current runs; quit Current; start Previous Rollback; verify version, IPC, sentinel and clean quit.
7. Fail on timeout, early exit, missing GUI, wrong version/hash, lost sentinel or disallowed MSI exit. Capture logs and a failure screenshot.

Use existing production CLI/IPC only; do not use `--smoke`, because it bypasses singleton and persistence.

- [ ] **Step 5: Implement additive publish/backfill**

For the first 0.13.8 release, upload verified `0.13.7-rollback.msi` to `v0.13.7` with no-clobber semantics. Read existing `SHA256SUMS.txt`, preserve every original line, append the rollback hash, and upload the updated manifest. Never replace the original 0.13.7 MSI. Current release gets exactly Normal, Rollback and `SHA256SUMS.txt` for both.

- [ ] **Step 6: Update RELEASE.md and run local smoke**

Document dual assets, exact N-1 rule, additive backfill, build commands, smoke gate and signing behavior for both MSIs. Run the real local N-1 → N → N-1 script when administrator privileges and the 0.13.7 assets are available; otherwise record the blocker and do not claim the gate passed.

- [ ] **Step 7: Review task diff**

```bash
git diff --check
git diff -- .github/workflows/release.yml app/smoke-upgrade.ps1 app/build-previous-rollback.ps1 app/RELEASE.md
```

Do not commit unless the user explicitly authorizes a source commit.

### Task 11: Version alignment, full verification and independent review

**Files:**
- Modify: `app/Cargo.toml:3`
- Modify: `app/Cargo.lock`
- Modify: `app/RELEASE.md:13-21`
- Verify: all files changed by Tasks 1–10

**Interfaces:**
- Consumes: all prior tasks.
- Produces: a locally verified 0.13.8 worktree, ready for user-authorized integration/handoff.

- [ ] **Step 1: Align version metadata**

Set Cargo version to `0.13.8`, update the lockfile through Cargo, and document Cargo/tag/MSI ProductVersion `0.13.8`.

- [ ] **Step 2: Run the complete quality gate**

```bash
cargo fmt --all --manifest-path app/Cargo.toml -- --check
cargo clippy --locked --manifest-path app/Cargo.toml --all-targets --all-features -- -D warnings
cargo test --locked --manifest-path app/Cargo.toml
```

Expected: zero formatting differences, zero Clippy warnings, zero test failures.

- [ ] **Step 3: Run native UI/background verification**

Run release `--screenshot` and `--smoke` with isolated data. Start ordinary `--background --offline`, verify no periodic repaint while idle, trigger a check/tray action, reopen, and quit. Record CPU/working-set observations and inspect screenshots for blank/regressed UI.

- [ ] **Step 4: Build and verify both MSIs, then run upgrade smoke**

Run Task 9 build/verify and Task 10 real-process N-1/N/N-1 smoke. Confirm ProductVersion, ProductCode uniqueness, fixed UpgradeCode, payload hashes, state sentinel, singleton/IPC, relaunch/reopen and clean shutdown.

- [ ] **Step 5: Dispatch independent review**

Review the complete diff against the spec and plan. Require findings for security, rollback selection, data preservation, logging privacy, scheduler liveness, MSI downgrade semantics and CI publish gating. Fix Critical/Important findings through TDD and rerun the full gate.

- [ ] **Step 6: Record final status**

Update task metadata with exact commands/results and any environment-limited checks. Do not push, tag, publish or modify GitHub releases without explicit user authorization.
