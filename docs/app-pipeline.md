# Real app pipeline

The launcher reads its application catalog from the `catalog.json` file at the repository root on the `main` branch:

```text
https://raw.githubusercontent.com/nguyennhat2002/XingheCraft-Launch/main/catalog.json
```

The URL is pinned at build time. The launcher does not accept a user-configured catalog source.
Nothing is installed automatically: a catalog entry only adds the app to the launcher, and the user chooses Install/Open/Update.

## Catalog schema (schema 1)

```json
{
  "schema": 1,
  "apps": [
    {
      "id": "my-app",
      "name": "My App",
      "technical_name": "MyApp",
      "repo": "owner/my-app",
      "tagline": "One line shown on the card",
      "description": "Longer description shown on the details page.",
      "color": "#3388FF",
      "community": false
    }
  ]
}
```

| Field | Rules |
|---|---|
| `id` | 1–64 chars, lowercase ASCII letters/digits/hyphen, starts alphanumeric, unique. |
| `name` | 1–80 chars, trimmed, no control characters. |
| `technical_name` | 1–80 chars; also used as the portable install folder name. |
| `repo` | GitHub `owner/repository`, ASCII alphanumerics plus `.` `_` `-`. Public repository. |
| `tagline` | 1–160 chars. |
| `description` | 1–2000 chars. |
| `color` | `#RRGGBB`, used for the generated app tile. |
| `community` | Optional boolean, default `false`. |

Limits: catalog file ≤ 256 KiB and ≤ 128 apps. Any invalid entry rejects the whole catalog;
the launcher then keeps its previously cached catalog instead of partially applying a bad file.

## App release contract

Each app lives in its own public GitHub repository and publishes normal GitHub Releases.

- Tags: `vMAJOR.MINOR.PATCH`. Stable releases are used by default. Per-app tracks
  (`stable`, `nightly`, `pinned`) are handled inside the launcher.
- Assets: one Windows x64 package per release, either
  - a per-user MSI (`*.msi`), or
  - a portable ZIP (`*.zip`) containing the main executable.
- Asset names must contain `x64`, `x86_64` or `amd64`, plus `windows`, `win-`, `win64` or
  `pc-windows` for ZIP files. Never ship symbol/debug packages, ARM/x86/32-bit builds or
  other operating systems in the same release.
- Every asset must expose a GitHub `sha256:` digest. The launcher refuses to download or
  install a package without one, and verifies the downloaded bytes before launching an installer.
- MSI packages should be per-user, use a fixed UpgradeCode for the app, and a fresh ProductCode
  per build so the launcher can detect and upgrade the installed copy.
- Portable ZIP packages are extracted into a launcher-managed folder named after
  `technical_name`; updates swap that folder with recovery on interruption.
- On a first install the launcher uses the format selected in Settings and falls back to the
  other supported format when the release ships only one. Updates stay in the format of the
  installed copy; a release that drops that format fails closed instead of migrating silently.

## Adding the first app

1. Build the Windows x64 MSI or portable ZIP for the app.
2. Create a GitHub Release in the app repository with a `vX.Y.Z` tag and upload the package.
3. Add an entry to `catalog.json` here and commit it to `main`.
4. Restart the launcher, or run Check for updates, to fetch the new catalog.

The launcher fetches the catalog in the background at startup and on update checks, caches a
validated copy under its data directory, and falls back to that cache when offline or when
the fetch fails. Diagnostic invocations (`--screenshot`, `--smoke`) never touch the network
or the real catalog cache.

## Trust boundaries

- The catalog cannot point at arbitrary download URLs; entries only name a GitHub repository.
  Release asset URLs are rebuilt and validated against the canonical
  `https://github.com/<repo>/releases/download/...` form, and each install requires the
  GitHub-provided SHA-256 digest.
- Catalog updates are additive to the app list; removing an entry does not uninstall the app.
  Installed records for delisted apps are dropped on the next state load.
- Signing is intentionally not part of this pipeline.
