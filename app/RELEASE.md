# Release and update testing

## Installed layout

The MSI installs per user under:

```text
%LOCALAPPDATA%\Xinghe Launcher\xinghe-launcher.exe
```

It creates a Start menu shortcut. A major upgrade replaces the previous launcher version while user applications and launcher state remain in place.

## Versioning

The launcher compares a GitHub release tag with the compiled package version.

- Cargo version: `0.13.2`
- Release tag: `v0.13.2`
- MSI ProductVersion: `0.13.2`

Keep these values aligned. The release workflow rejects a tag that does not match `app\Cargo.toml`.

## Build the MSI locally

```powershell
powershell -ExecutionPolicy Bypass -File app\build-msi.ps1
```

`build-msi.ps1` downloads WiX Toolset 3.14.1, verifies the pinned SHA-256, and runs `cargo wix`. The output is under `app\target\wix\`.

Only distribute one MSI from a release. Do not upload symbol or debug MSI files.

## Test the update flow

1. Build the current version, for example `0.13.1`.
2. Install that MSI.
3. Confirm the launcher uses `nguyennhat2002/XingheCraft-Launch` under **Settings → Xinghe Launcher updates**.
4. Bump `app\Cargo.toml` to `0.13.2`, commit, and push.
5. Create and push the tag:

```powershell
git tag -a v0.13.2 -m "Xinghe Launcher 0.13.2"
git push origin v0.13.2
```

6. Wait for the Release workflow to publish the release and MSI.
7. On the installed `0.13.1`, use **Check for updates**.
8. Verify the launcher installs `0.13.2`, relaunches, and then reports that it is up to date.

The stable track ignores releases marked as pre-release. Nightly builds require the GitHub release to be marked pre-release.

## Release requirements

- Tag format: `vMAJOR.MINOR.PATCH`.
- Release is published, not draft.
- Asset name contains `xinghe-launcher`, `x64`, and ends with `.msi`.
- GitHub API reports a SHA-256 digest for the MSI.
- The MSI uses the fixed UpgradeCode and a fresh ProductCode, so a newer version upgrades the previous installation.

The workflow publishes this asset name:

```text
xinghe-launcher-windows-x64-<version>.msi
```

Verify the GitHub digest:

```powershell
Invoke-RestMethod `
  -Headers @{ "User-Agent" = "Xinghe-Launcher" } `
  -Uri "https://api.github.com/repos/nguyennhat2002/XingheCraft-Launch/releases/latest" |
  Select-Object -ExpandProperty assets |
  Format-Table name, size, digest
```

If `digest` is empty, the launcher will not offer that release.

## Code signing

Signing is optional while no code-signing certificate is configured. Create a repository variable `SIGN_RELEASES` with value `true` to enable signing; when it is `true`, these secrets are required under **GitHub → Settings → Secrets and variables → Actions**:

- `WINDOWS_CERTIFICATE_BASE64`
- `WINDOWS_CERTIFICATE_PASSWORD`

Create the base64 value locally:

```powershell
[Convert]::ToBase64String(
  [IO.File]::ReadAllBytes("C:\path\to\codesign.pfx")
) | Set-Clipboard
```

When enabled, the workflow decodes the PFX into the runner temp directory, signs with `signtool`, verifies with `signtool verify /pa /all`, deletes the temporary PFX, and only then writes `SHA256SUMS.txt` and uploads the release. A release fails if the variable is `true` but the secrets are missing or verification fails.

When `SIGN_RELEASES` is unset or false, the release workflow publishes an unsigned MSI with a warning.

Sign a local build:

```powershell
$env:WINDOWS_CERTIFICATE_PASSWORD = "your-pfx-password"
powershell -ExecutionPolicy Bypass -File app\sign-msi.ps1 `
  -MsiPath app\target\wix\xinghe-launcher-0.13.2-x86_64.msi `
  -PfxPath C:\path\to\codesign.pfx
```

The default RFC 3161 timestamp server is `http://timestamp.digicert.com`. Change `-TimestampUrl` only if the certificate authority requires a different timestamp service.

A CA-issued OV/EV code-signing certificate is required for public publisher trust and to improve SmartScreen behavior. A self-signed certificate only validates on machines that explicitly trust that certificate.