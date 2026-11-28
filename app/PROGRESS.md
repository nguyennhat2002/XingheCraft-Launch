# Build checklist

- [x] Study the original app — exact MSI extracted, identified and decompiled
- [x] Confirm its screens and controls — five original views, settings Ghidra and Windows install-path evidence documented in MECHANICS.md
- [x] Rebuild the desktop experience — independent Rust/eframe app with real release and package management
- [x] Exercise the main actions — 21 backend/model tests and bounded UI smoke checks pass
- [x] Check the finished appearance — nonblank 120-frame screenshots inspected at 1120×760 and 720×500

TodoWrite is unavailable, so this is the persistent checklist. Craft Anything tools are available through the installed CLI and `tools/craft.py`; `rebuild-check` needs a registered `craft.json` project folder and cannot compare this unregistered Cargo project.

## 2026-11-28 — Remove simulated apps

- Removed all 16 simulated catalog entries while preserving the release/install/update infrastructure.
- Removed runtime-only ArtCraft discovery paths, release feed, aliases and external links.
- Added empty-catalog UI copy and stale-state cleanup without deleting installed files.
- Added stale-state/discovery regression tests and rewrote offline smoke for an empty catalog.
- Preserved the launcher's self-update track/pin during stale-state pruning and added a load/save regression test.

## Execution ledger — app/PLAN.md
All writes stay in app, an isolated new-project directory within this non-git workspace. No git worktree or commits apply. Evidence review and backend/UI implementation have separate file ownership.

| Tasks/interfaces | Review |
|---|---|
| Evidence → model/backend | Source constants separated from independently written implementation. |
| Model/backend → UI | Fixed API in tools/backend-brief.md; background events keep rendering responsive. |
| UI → desktop | Tray and screenshot paths use explicit lifecycle flags. |
| Build → comparison | Real screenshot after 120 frames, then host check; no placeholder screenshots. |
| Task 1 | Evidence identity must remain pristine 0.13.0; earlier updated runtime excluded. |
| Task 2 | Real package operations tested using local fixtures, not user's installed apps. |
| Task 3 | Neutral branding changes visible content, measured geometry preserved. |
| Task 4 | Bounded runs only; check both window sizes and alternate screens. |
| Task 5 | Report check limitations rather than assuming a visual score. |
