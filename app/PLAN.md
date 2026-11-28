# Xinghe Launcher implementation plan

**Goal:** A working Windows launcher for publishing and updating the user's own future apps, using the measured original as a visual and interaction reference.
**Architecture:** Stateful egui frontend with independent catalog/persistence and background package-management work. Runtime evidence stays under app and is not compiled into the application.
**Stack:** Rust, eframe/egui, reqwest, serde, SHA-256, ZIP, Windows tray integration.
**Spec:** DESIGN.md.

- [x] Complete focused decompilation and document sourced constants and unresolved rules.
- [x] Implement and test release selection, persistence and package operations with explicit errors.
- [x] Draw the measured shell, cards/table, details and settings; connect all actions.
- [x] Build, run screenshot capture and test bounded UI interactions at both window sizes.
- [x] Attempt the host rebuild check; it is blocked because no registered Craft Anything `craft.json` project exists in the permitted app directory. Reconcile remaining gaps in `UNKNOWNS.md`.

Verification: `cargo fmt --all -- --check`, `cargo build --release --locked`, and `cargo test --locked` succeed (21 tests); offline `--smoke` passes empty-catalog, search, hidden-state, settings, table, theme, language and persistence checks. Real MSI execution/removal remains untested. Portable replacement has startup recovery for owned backups, but is not atomic across a crash. The API never fabricates installation success.

## Current catalog

The catalog is intentionally empty as of 2026-11-28. The 16 simulated apps and their runtime-specific discovery, release-feed and branding paths were removed. Add real `CatalogApp` entries in `src/model.rs` only when their repositories and release packages are ready; stale per-app state is pruned on load without deleting installed files, while the launcher's own self-update track and pin are preserved.

