# Xinghe Launcher design

Reconstruct the Windows 0.13.0 launcher's measured interface in Rust/eframe. Independently implement its rectangular catalog cards, table, sorting/search, details, release selection, settings, persistent preferences and real Windows package management. Use Xinghe branding, geometric icons and short original descriptions. Keep technical package IDs/repository URLs for interoperability; do not bundle original program code or proprietary artwork into the rebuilt executable.

Evidence: extracted MSI executable SHA-256 bfe0f981818c1deda8ce2670d7e3e80b64cb9c31859fa1e9998b1e5b4d57cc89; exact 0.13.0 window capture ev_f921782335ac80536350aed9229eaa8760e74abf855516343e45280c87d15d15; string and function evidence in analysis.cany. Public v0.13.0 historical reference commit ec205366ebe42635e155b9ab246f036052fef406 corroborates structure, but is not substituted for binary evidence. Ghidra decompilation requests are being awaited.

## Units
- `src/main.rs`: window, CLI flags, screenshot event and bounded exit.
- `src/ui.rs`: shell, catalog, details, dialogs and settings.
- `src/style.rs`: measured visual tokens, font setup, vector symbols and controls.
- `src/model.rs`: independent catalog entries, saved state and preferences.
- `src/backend.rs`: release/feed checks, installed detection, resumable verified downloads, Windows MSI/portable install, launch and uninstall.
- `src/desktop.rs`: tray integration and login option.

## Behavior
Native resizable borderless window at 1120 by 760 points, minimum 720 by 500. Header 48, footer 34, rectangular 34-point controls. Cards share hairline borders, at least 320 points wide and 314 high. Installed apps are grouped first. Display live discovered versions; never invent a successful install or release response. State is stored below the app's own data directory. Network and installation work runs away from the render thread. Download pause/cancel preserves useful partial data. Removal affects only the managed package, not documents. No arbitrary installer command lines from remote content.

## Validation
Unit/integration tests for semantic version order, selecting Windows x64 assets, checksum refusal, archive path confinement, real HTTP error and resumed-transfer handling. Run the actual desktop with `--screenshot` and inspect a nonblank image after 120 frames; exercise alternate views and settings with bounded runs. Run Craft Anything rebuild-check until its actionable failures are resolved; report any comparison it cannot perform.
