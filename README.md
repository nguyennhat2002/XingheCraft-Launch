# XingheCraft-Launch

Windows application catalog and update launcher for Xinghe applications.

The production catalog is intentionally empty until the first applications are ready. The launcher itself is distributed as a per-user Windows MSI and updates from GitHub Releases in this repository.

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
powershell -ExecutionPolicy Bypass -File app\build-msi.ps1
```

The script downloads a pinned WiX Toolset 3.14.1 archive into `%LOCALAPPDATA%\XingheBuildTools` and writes the MSI under `app\target\wix\`.

## Release

1. Set `version` in `app\Cargo.toml`.
2. Commit and push.
3. Push an annotated tag `vX.Y.Z`.

```powershell
git tag -a v0.13.5 -m "Xinghe Launcher 0.13.5"
git push origin v0.13.5
```

The tag starts `.github/workflows/release.yml`, which runs formatting, Clippy, tests, builds the MSI, uploads `SHA256SUMS.txt`, and publishes the GitHub Release.

Signing is optional. Set repository variable `SIGN_RELEASES=true` and provide the `WINDOWS_CERTIFICATE_BASE64` / `WINDOWS_CERTIFICATE_PASSWORD` secrets to enable it. See [app/RELEASE.md](app/RELEASE.md) for signing setup, update testing, and asset requirements.