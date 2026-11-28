# Remaining evidence gaps

## U1 — Xinghe's own update repository (medium, open)
The interactive question tool was unavailable in this non-interactive execution. A settings field and safe GitHub release checker are implemented, but the repository defaults blank. The launcher cannot check or self-update until configured.

## U2 — Original transaction details (medium, open)
Craft Anything unknown: `unk_e6052518dd6beac2`, revision 2. Five startup/settings/table/details/narrow captures and pristine Ghidra settings/Windows install-path decompilations are documented in `MECHANICS.md`. Package installation, MSI execution, rollback details and persistence across normal exit were not exercised on the original or against a user's applications. Historical source is corroboration only. Exact remaining probes are tracked in the Craft Anything unknown.

## U3 — Crash-resilient portable replacement (medium, open)
Portable install uses same-volume staging and rollback if the final rename fails. A process crash between renames can leave the normal root absent, but startup/install recovery now restores only a launcher-owned backup after validating its marker/path; this is not atomic replacement and real crash injection remains untested. See `tools/backend-report.md`.

## U4 — Craft Anything comparison project (blocked by host project registration)
`rebuild-check` was attempted, but the host CLI requires its own `craft.json` project folder. `project-list --projects-dir app` reports zero registered projects, and the permitted `app/` directory is a Cargo project, not a Craft Anything project. No fake Craft project was fabricated. Build/test/screenshot validation is recorded directly instead.

## Verified against current machine
- Live release API and GitHub fallbacks populated all 16 cached releases successfully during a bounded UI smoke run.
- Read-only Windows discovery found craft-anything, deckcraft, filmcraft, gridcraft and wordcraft. Their installed versions were not recoverable from those filesystem locations.
- MSI execution/elevation and user-app removal were not attempted.
