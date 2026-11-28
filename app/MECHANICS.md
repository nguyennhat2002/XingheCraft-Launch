# Original 0.13.0 mechanics evidence

## Identity and evidence rules

Authoritative binary SHA-256: `bfe0f981818c1deda8ce2670d7e3e80b64cb9c31859fa1e9998b1e5b4d57cc89`.
The pristine executable under `evidence/pristine/LocalApp/Programs/ArtCraft/Launcher/` was read, never launched in this pass. Only `checks/runtime/artcraft-launcher.exe` was launched; its hash was checked before every successful capture.

Historical source is **corroboration**, not proof of binary behavior: `storytold/craft-launcher` commit `ec205366ebe42635e155b9ab246f036052fef406`. Selected files and their SHA-256 hashes are retained under `evidence/original-source/`, with paths in `manifest.json`. These are investigation references, not reconstruction implementation.

**Excluded:** `evidence/update-settings.json`, ID `ev_0268296e2afdcc89c3662275a78feb85c3a5342bec263d618e5d663079eafed6`, is Ghidra output for hash `6f545bf9fd437f4a780fad93187396e31930f6095b8366d3b1d1fe377d48c3ca`, not the original. Address `0x14024d760` in that record establishes nothing about original update preferences. Newer captures and `newer-*` records are also not original authority.

## Runtime observations (high confidence, captured state only)

Capture metadata lives beside each PNG. `evidence/original-runtime-manifest.json` records final file hashes and identity checks. Local captures have file-based evidence identities, not invented Craft/REA IDs.

| Evidence | Observed state |
|---|---|
| `checks/original-start.png` / `ev_f921782335ac80536350aed9229eaa8760e74abf855516343e45280c87d15d15` | Previously verified exact original startup, 1120×760. |
| `checks/original-settings-offline.png` | Settings explicitly says **ArtCraft Launcher 0.13.0**. Approximate outer sheet x=60..1060, y=24..740; two columns, accent top rule, vertical body scrolling, fixed Quit/Done footer. |
| `checks/original-table.png` | App, Status, Version, Released, Author columns; actions and overflow at right. Header y=125..171; row pitch 68 pixels. Grid sort dropdown disappears in table view. Captured table order is not installed-first. |
| `checks/original-details.png` | App details sheet opens by clicking the first card title. Large app hero, previous/next/close, Open/overflow, Website/GitHub/Releases, feature cards, release metadata and notes. Body is scrollable. |
| `checks/original-narrow.png` | 720×500, two grid columns. Search and view switch remain in the first toolbar row; Sort wraps below. Footer stays at bottom; cards scroll vertically. |
| `checks/original-settings-narrow.png` | 720×500, sheet approximately x=32..688, y=24..480. Settings is a single column with scrolling body and persistent Quit/Done footer. |

Wide settings left column: Language, Updates, Appearance. Right: Default install folder, Installing on Windows, Running in the background, Community (partly below the fold).

Observed settings values: Auto language; Automatically check; automatic install unchecked; notifications checked; prereleases unchecked; Launcher version “Latest release”; Match system theme; Hide community unchecked; Installer (.msi); tray checked; login start unchecked. `C:\Program Files\ArtCraft` is the folder displayed on this machine, not a universal path guarantee.

Existing extracted portable `evidence/msi/.../ArtCraftLauncherData/data/app.ron` corroborates Grid, All, Suite, System, `language:"auto"`, `check_every:Hour`, `auto_update:false`, `notify:true`, `prereleases:false`, `close_to_tray:true`, `launcher_version:Stable`, empty preferred kinds and hidden lists. That file is saved runtime state, not proof that every field is an untouched default. Historical `Settings::default` separately agrees with these defaults. `Suite` is mapped to Name (A–Z) by the historical grid renderer, explaining the displayed grid sort.

### Capture conditions and limits

All new runs were bounded (3-second startup, bounded click waits, close, then terminate after a 5-second wait). `--sandbox` redirected profile variables; the disposable copy used its existing portable data/cache. `CRAFT_UPDATE_DEV` was removed from the child environment, and HTTP(S)/ALL proxy variables pointed to `127.0.0.1:9`. The update prompt no longer appeared under this combined change. This is proxy-based avoidance, **not** a network firewall or proof every network path honors proxies. Cached contemporary release data and real detected installed applications remained visible. “Checking for updates…” is not a verified successful network response.

Window activation was unreliable. The final helper sets typed Win32 signatures, positions the target, sets actual client-to-screen cursor coordinates where possible, and posts mouse move/down/up to the target window. It does not send global mouse button events. Each result records requested/actual cursor and foreground HWND; PNG inspection, not click requests alone, establishes success. Some earlier files named `exact-settings.png` / `original-settings.png` show the update modal and are **failed settings captures**, not settings evidence.

No Install, Open, Remove, Update/restart or login-setting action was invoked. No installation, upgrade, downgrade, removal, release switching, or persistence-across-clean-exit behavior was tested.

## Measured and corroborated constants

At the captured scale, window 1120×760; header 48, footer 34, control height 34, card height 314, card strip 40, card padding 20 and icon 56 are visually consistent with historical `views.rs`/`theme.rs`. Historical minimum card width is 320. The 720×500 requested size is accepted at runtime; this alone does not prove it is the enforced minimum.

Historical settings requests a 1000×820 sheet constrained to available window size. Theme specifies sheet padding 24, column gap 32, settings two-column threshold **760 points of sheet width**, details two-column threshold 900, sheet heading 26, page heading 32. These thresholds are source-derived; only wide/narrow endpoints were exercised.

Historical grid sort choices: Name (A–Z), Name (Z–A), Recently updated, Frequently used. Installed apps are grouped first **in grid**, not established for table. Search/filter semantics beyond the displayed control were not exercised.

Historical `settings.rs:65–83`: only Automatically / Only when I ask are offered. Serialized `Hour`, `FourHours`, and `Day` all mean **720 seconds**, not their literal enum-name durations; Never returns no interval. This timing is source-derived, not a twelve-minute runtime measurement.

Historical `core/feed.rs`: endpoint `https://api.storyteller.ai/v1/craft_apps/release_info`; entry maximum age 86400 seconds, then GitHub fallback. Missing entries and feed failures also fall back. The documented/parser structure is `release_info.apps`; release entries carry repository, timestamp, tag, notes and assets. Feed download links are checked against the application's repository. Source limits notices to 20 and text to 4000. No live fallback or malformed-feed test was performed against the original.

Historical `core/catalog.rs`: 16 suite applications; launcher ID `artcraft-launcher`, repo `storytold/craft-launcher`. Preserve technical IDs for interoperability; captured live versions are not immutable catalog constants.

## Pristine decompilation

### Settings column, `0x14022a130`

File `evidence/settings-ghidra.json`; ID `ev_108c53eb8b48b4219a05bbd8a570a1a24d222d00d0647afdee6c411a5f5d2fce`; Ghidra **12.1.4**, exact original hash, 596 lines, read in full.

**Derived/high confidence:** language storage is compared and updated; a language-change path requests UI work/repaint through callees. The function constructs Language, then Updates, then Appearance panels. It passes launcher identifier `artcraft-launcher` (length 0x11) to a callee before Updates. A conditional branch contains the exact missing-font notice explaining that English remains until a suitable CJK font is installed and the app restarted. It commits the appearance choice at the end.

**Limits:** this is a settings-column function, not the complete modal or the update scheduling implementation. The Ghidra output does not name every callee or recover original Rust types; overlapping-global warning remains. Requesting version history and repaint are historical-source-correlated interpretations of callees, not independently traced backend execution. No claim that this decompile establishes 720 seconds or Windows installer option semantics.

### Single-instance startup, `0x1401799a0`

File `evidence/single-instance.json` and complete companion pseudocode; ID `ev_783ca8c36a818ad6a0f1268a2e24b661c31bc495cf1ed98c3b2517c035fd6390`; Ghidra 12.1.4, exact original hash.

**Derived/high confidence:** literal version `0.13.0`; Windows known-folder lookup; `ArtCraft Launcher` directory and `.instance-token` file; socket-based startup coordination; legacy show message beginning `artcraft-launcher:show`; explicit diagnostic that an older launcher cannot be asked to quit and startup proceeds anyway. A retry loop uses time comparisons and repeated socket setup. The sandbox contains the token file, corroborating file creation.

**Limits:** pseudocode warns type propagation did not settle and globals overlap. Socket address fields suggest loopback, but no exact port/protocol/security guarantee is asserted without resolving helper conventions. Authentication, token entropy, full handover/quit protocol, and multi-process behavior were not exercised.

### Windows install path, `0x1401a6ea0`

File `evidence/original-windows-install.json`, full text `original-windows-install-pseudo_code.txt`; ID `ev_091eef93250c621a7cc02801a86017d6be34a0cde52a4678983f4034a476b8e7`; Ghidra 12.1.4, exact original hash, 1284 lines, read in full. One focused request completed within a 60-second subprocess bound.

**Derived/high confidence:** shared-state locking/serialization, `WaitOnAddress(...,4,100)` waits, wakeups, a cancellation branch returning the nine-byte string `cancelled`, and distinct result/error paths. The code obtains `SystemRoot`, resolves `System32\WindowsPowerShell\v1.0\powershell.exe`, constructs `-NoProfile`, `-NonInteractive`, `-Command` arguments, and uses creation flag `0x08000000` (Windows `CREATE_NO_WINDOW`). Logging identifies `artcraft_launcher_native::install::windows` and a “going back … under one permission prompt” path. Failure text distinguishes inability to obtain Windows permission from failed installation/restoration. Therefore the address is specifically associated with a rollback/downgrade-style path; it is not adequate evidence for every ordinary install operation.

Literal locations were independently read from pristine PE file offsets in `evidence/original-install-literals.json`: `0x141098ac0` SystemRoot; `0x141098aca` PowerShell suffix; `0x141098e7c`/`e86`/`e95` argument fragments; `0x14109af09` going-back diagnostic; `0x14109af82` PowerShell-start failure; `0x14109a8a1` permission/restore errors. The file records bounded 180-byte previews, which can contain adjacent literals; these are not all individual null-terminated strings.

**Limits:** Ghidra reports unsettled type propagation, overlapping globals, and an unrecovered jump table at `0x1401a8730` treated as an indirect call. Complete command/script contents, MSI flags, accepted installer exit codes, rollback guarantees, download verification and ZIP behavior remain unresolved by this single function. No installation code was executed.

### Lower-confidence existing records

`toolbar.json`, `0x14025bc90`, ID `ev_9f71cfcf05d75ad36be91dd66127c12f65e12fd6e87633cd6b1222878f496ebf`; `catalog.json`, `0x1402b49c0`, ID `ev_435017c8f6306a0216cbd7e9e63ad0f31ede634db8e5e696aed001503e4ffc3e`; `settings.json`, `0x14022a130`, ID `ev_af904d09f6420cff97f8a497823b7b9b01bf985e2304388c50d27ef021d7370b`.

All three match the original hash but used the **built-in register-level lifter**, because the earlier deep-engine bridge was unavailable. Their explicit limits include assumed calling conventions, approximate flag-derived conditions, unstructured gotos and untranslated inline assembly. They identify relevant regions; they do not establish complete behavior. The later genuine settings Ghidra result supersedes the older settings lifter for interpreting that function. Feed `0x14012a960`, install `0x1401877f0`, footer `0x1402703c0` remain earlier address leads, not newly decompiled authority.

## Bounded completion

Answered: original identity; five requested runtime views (including narrow settings); settings left-column/fallback mechanics; single-instance evidence attribution; one Windows install-path decompile; visual constants and historical scheduling/feed corroboration. Partial: full backend semantics, exact responsive transition points, save/restore behavior. Unresolved: actual package transactions, update interval execution, complete single-instance protocol, successful offline network completion. No independent application implementation was added here.
