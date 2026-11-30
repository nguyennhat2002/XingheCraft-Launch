# Release and update testing

## Installed layout

The per-user MSI installs under:

```text
%LOCALAPPDATA%\Xinghe Launcher\xinghe-launcher.exe
```

It creates a Start menu shortcut. Normal and Rollback MSIs use the same fixed UpgradeCode, so a Normal major upgrade replaces the previous launcher while preserving user state. The Rollback variant permits a controlled downgrade to the exact previous version.

## Versioning

The launcher compares a GitHub release tag with the compiled package version.

- Cargo version in this implementation worktree: `0.13.16`
- Matching release tag: `v0.13.16`
- MSI ProductVersion: `0.13.16`

Keep these values aligned. The release workflow rejects a tag that does not exactly match `app\Cargo.toml`. This document describes the current `0.13.16` release metadata.

## Build both MSI variants

```powershell
$dist = Join-Path $PWD "dist"
powershell -ExecutionPolicy Bypass -File app\build-msi.ps1 -Variant Both -OutputDir $dist
powershell -ExecutionPolicy Bypass -File app\verify-msi.ps1 `
  -MsiPath (Join-Path $dist "xinghe-launcher-windows-x64-0.13.16.msi") `
  -ExpectedVersion 0.13.16 -Intent Normal
powershell -ExecutionPolicy Bypass -File app\verify-msi.ps1 `
  -MsiPath (Join-Path $dist "xinghe-launcher-windows-x64-0.13.16-rollback.msi") `
  -ExpectedVersion 0.13.16 -Intent Rollback
```

`build-msi.ps1` resolves relative `-OutputDir` values under `app\`; the commands above pass an absolute repository-root `dist` so every later verification step uses the same paths. It provisions pinned WiX Toolset 3.14.1, verifies the archive SHA-256, builds one release EXE, and links two explicit outputs:

```text
xinghe-launcher-windows-x64-<version>.msi
xinghe-launcher-windows-x64-<version>-rollback.msi
```

`verify-msi.ps1` reads MSI databases without modification and checks ProductVersion, the fixed UpgradeCode, distinct ProductCodes, downgrade policy, exact filenames, and the extracted EXE payload hash. Do not select an MSI by newest-file or `LastWriteTime` heuristics. Do not distribute symbol/debug MSI files.

## Release gate: Build -> real-process Smoke -> Publish

`.github/workflows/release.yml` has three dependent jobs:

1. **Build** (`contents: read`): validates the stable tag/version, runs formatting, Clippy and tests, installs pinned cargo-wix, builds and verifies both MSIs, writes `SHA256SUMS.txt`, and uploads an internal artifact containing exactly the two MSIs and the manifest.
2. **Smoke** (`contents: read`, `needs: build`): verifies the downloaded Current artifacts against the Build manifest, resolves N-1, verifies Previous assets against GitHub size and `sha256:` metadata, builds a missing N-1 Rollback, and runs the real-process upgrade/downgrade smoke. It always uploads the smoke logs (including any failure screenshot), and on success uploads the exact smoke-tested N-1 Rollback plus a JSON result.
3. **Publish** (`contents: write`, `needs: smoke`): validates both internal artifacts, additively backfills N-1 Rollback, creates Current as a draft containing Normal/Rollback/checksums in one command, resolves drafts through the paginated release list, verifies every digest, and only then publishes by release ID.

Build and Smoke cannot publish. Signing is not part of either job.

## Exact N-1 rule

N-1 is the highest stable semver strictly below the Current Cargo version. The workflow reads all GitHub releases with pagination; API/array order is not authoritative. It excludes drafts, prereleases, malformed tags, leading-zero versions, and prerelease/build-metadata tags, then compares parsed `System.Version` values.

For the `0.13.16` release, N-1 is `v0.13.15`, the first release published through the full gate. The `v0.13.8` through `v0.13.14` tags have no published release because their CI runs failed or were cancelled before a green Publish, so they are not stable release candidates. N-2 is never used as a fallback. The exact N-1 Normal asset is mandatory. If the exact N-1 Rollback asset is absent, the workflow creates a detached worktree at that exact tag and builds only its Rollback MSI. If an exact asset exists but its filename, positive size, canonical URL, or `sha256:` digest metadata is invalid, the run fails closed rather than downloading, rebuilding, or selecting another release.

Previous asset URLs must be exactly:

```text
https://github.com/nguyennhat2002/XingheCraft-Launch/releases/download/<tag>/<exact-name>
```

No query, fragment, userinfo, port, escaping, or path traversal is accepted.

## Build a missing previous-version Rollback

```powershell
powershell -ExecutionPolicy Bypass -File app\build-previous-rollback.ps1 `
  -Tag v0.13.7 `
  -OutputPath dist\xinghe-launcher-windows-x64-0.13.7-rollback.msi
```

The script requires an exact local `vMAJOR.MINOR.PATCH` tag and exact Rollback output basename. It provisions verified WiX, creates an invocation-owned detached worktree, applies only the Task 9 WiX preprocessor authoring to that worktree's `app/wix/main.wxs`, runs `cargo fetch --locked` before enabling Cargo offline mode, builds the N-1 EXE exactly once, links Rollback with `-dAllowDowngrades=yes`, verifies ProductVersion/UpgradeCode/rollback policy/payload, and copies the explicit output. It never rewrites N-1 Cargo source or version and removes only its own worktree/temp paths.

`cargo-wix 0.3.9` must already be installed. A pre-existing output path is not overwritten.

The pinned WiX archive is SHA-256 verified before extraction, but pre-existing extracted tools in `WixCache` are trusted by path. CI uses a fresh job-local cache; on a developer host, remove a suspect cache before a release build.

## Real-process smoke

Validate the smoke command without file access or machine changes:

```powershell
powershell -ExecutionPolicy Bypass -File app\smoke-upgrade.ps1 `
  -CurrentNormalMsi C:\ci\xinghe-launcher-windows-x64-0.13.16.msi `
  -CurrentRollbackMsi C:\ci\xinghe-launcher-windows-x64-0.13.16-rollback.msi `
  -PreviousNormalMsi C:\ci\xinghe-launcher-windows-x64-0.13.7.msi `
  -PreviousRollbackMsi C:\ci\xinghe-launcher-windows-x64-0.13.7-rollback.msi `
  -ExpectedCurrentVersion 0.13.16 -ExpectedPreviousVersion 0.13.7 `
  -WorkDir C:\ci\smoke -WhatIf
```

`-WhatIf` validates only mandatory parameters, exact stable versions, rooted paths, and case-sensitive filenames. It does not require the MSIs to exist and returns before hashing, MSI COM, WiX, process inspection/launch, screenshots, directory creation, or `msiexec`.

A real run is machine-changing and must be separately authorized on a clean Windows host with no existing `xinghe-launcher` process or `XingheLauncher.Ipc.013` window. It performs:

1. Create an isolated temporary `XINGHE_DATA_DIR` and seed `settings.dismissed_notices` with a unique sentinel.
2. Install N-1 Normal with `/passive /norestart /l*v`, start it with `--background --offline`, and wait for its own live PID and production IPC window.
3. Install Current Normal while N-1 runs, ask N-1 to quit with `--quit`, and wait on its process handle.
4. Start Current, verify MSI ProductVersion and installed EXE hash against the read-only `dark.exe` payload extraction, wait for IPC, prove that an ordinary second process reopens the original PID's visible main window, and verify the sentinel.
5. Install N-1 Rollback while Current runs, cleanly quit Current, start N-1 Rollback, and verify version/payload, IPC, visible GUI, sentinel, and clean quit.

Every install compares the installed EXE hash and ProductVersion to the selected MSI payload. The four Normal/Rollback MSI contracts must also have distinct ProductCodes. Only MSI exit codes `0`, `1641`, and `3010` are accepted. Reboot-required exits do not waive later assertions. Timeout, early exit, stale/wrong-PID IPC, missing GUI, wrong version/hash, lost sentinel, or a disallowed exit fails the gate. Every app launch uses the temporary data directory and ordinary production CLI; no singleton/persistence-bypassing test mode is used. Diagnostics are retained and uploaded for both success and failure, with a screenshot on failure.

Local parser/fixture and `-WhatIf` checks are not a real N-1/N/N-1 result. Do not claim the gate passed until the separately authorized CI smoke succeeds.

## Additive publish and backfill

For the first `0.13.16` release, Publish uploads the smoke-tested exact `0.13.7-rollback.msi` to `v0.13.7` only if it is absent. It never replaces the original `0.13.7` Normal MSI or any other existing MSI. An existing exact Rollback must have valid GitHub metadata and the same digest as the smoke-tested artifact.

Existing `SHA256SUMS.txt` lines are preserved byte-for-byte. The existing exact Normal line must match the GitHub asset digest, and only the missing exact Rollback line is appended. A missing, duplicate, conflicting, or malformed Normal/Rollback line fails closed. The manifest is replaced only when preserved-plus-appended content differs; this is the sole controlled clobber exception.

The Current release asset-name set must be exactly:

```text
xinghe-launcher-windows-x64-<version>.msi
xinghe-launcher-windows-x64-<version>-rollback.msi
SHA256SUMS.txt
```

The Current manifest contains both MSI hashes. Publish verifies GitHub `sha256:` digests and sizes before making the release public. Unexpected extra Current assets fail closed rather than being deleted. Reruns skip identical assets/manifests, reject conflicting Current MSI digests, and fail closed on an already-public Current release.

## Release requirements

- Tag format: exact no-leading-zero `vMAJOR.MINOR.PATCH`.
- Normal and Rollback filenames use the exact case-sensitive conventions above.
- GitHub asset size is positive and `digest` is a valid `sha256:` value.
- Both MSIs use the fixed UpgradeCode and fresh, distinct ProductCodes.
- Smoke succeeds before Publish starts.
- Current is public and stable only after all three assets and digests are verified.

Inspect published metadata when authorized:

```powershell
Invoke-RestMethod `
  -Headers @{ "User-Agent" = "Xinghe-Launcher" } `
  -Uri "https://api.github.com/repos/nguyennhat2002/XingheCraft-Launch/releases/latest" |
  Select-Object -ExpandProperty assets |
  Format-Table name, size, digest
```

If `digest` is empty or invalid, the launcher will not offer that asset.

## Code signing

Both Normal and Rollback MSI assets are **unsigned**. The release workflow has no optional signing path, certificate variables, secrets, or `signtool` step. Signing is deferred until a future separately approved signing change defines certificate provisioning, timestamping, verification, and digest ordering for both variants.
