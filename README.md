# XingheCraft-Launch

Windows application catalog and update launcher for Xinghe applications.

The production catalog is intentionally empty until the first applications are ready. The launcher itself is distributed as a per-user Windows MSI and updates from GitHub Releases in this repository.

## Adding applications

Applications are listed in [`catalog.json`](catalog.json) on the `main` branch. The launcher fetches, validates and caches that file, so adding an app does **not** require rebuilding the launcher: publish a GitHub Release with a Windows x64 MSI or portable ZIP (with a GitHub SHA-256 digest), then add a catalog entry.

See [docs/app-pipeline.md](docs/app-pipeline.md) for the catalog schema, the app release contract and the step-by-step process for the first app.

## Build

```powershell
cargo build --locked --manifest-path app\Cargo.toml
cargo test --locked --manifest-path app\Cargo.toml
```

## MSI

Install the WiX frontend once:

```powershell
cargo install cargo-wix --version 0.3.9 --locked
```

Then build:

```powershell
powershell -ExecutionPolicy Bypass -File app\build-msi.ps1 -Variant Both
powershell -ExecutionPolicy Bypass -File app\verify-msi.ps1 `
  -MsiPath app\dist\xinghe-launcher-windows-x64-0.13.18.msi `
  -ExpectedVersion 0.13.18 -Intent Normal
powershell -ExecutionPolicy Bypass -File app\verify-msi.ps1 `
  -MsiPath app\dist\xinghe-launcher-windows-x64-0.13.18-rollback.msi `
  -ExpectedVersion 0.13.18 -Intent Rollback
```

The script provisions the pinned WiX Toolset 3.14.1 archive into `%LOCALAPPDATA%\XingheBuildTools` and writes the explicit Normal and Rollback MSIs under `app\dist\` by default. Relative `-OutputDir` values resolve under `app\`.

## Release

1. Set `version` in `app\Cargo.toml`.
2. Commit and push.
3. Push an annotated tag `vX.Y.Z`.

```powershell
git tag -a v0.13.18 -m "Xinghe Launcher 0.13.18"
git push origin v0.13.18
```

The tag starts the three-job `.github/workflows/release.yml`: **Build** runs formatting, Clippy and tests, builds/verifies both MSIs and writes `SHA256SUMS.txt`; **Smoke** resolves and verifies the exact previous stable release and runs the real-process N-1 → Current → N-1 gate; **Publish** additively backfills the exact N-1 Rollback asset and only makes the Current release public after all digest and asset assertions. N-2 is never used as a fallback.

Both Normal and Rollback MSI assets are **unsigned**; the workflow has no signing path or certificate secrets. See [app/RELEASE.md](app/RELEASE.md) for update/testing, backfill, and asset requirements.