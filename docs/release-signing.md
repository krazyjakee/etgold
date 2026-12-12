# Release Signing, Notarization & Checksums

Ported from `daccord`'s fail-closed release signing architecture. Tagged macOS and Windows release builds **fail closed**: missing credentials or failed signing, notarization, or trust verification stop publication so unsigned binaries are never shipped.

Public releases are built by `.github/workflows/release.yml` on `v*` tag pushes and published to **GitHub Releases** at <https://github.com/krazyjakee/etgold/releases> with `gh release create` (tags containing `-`, e.g. `v1.0.0-rc1`, are published as pre-releases and are never offered by the in-app updater). The canonical repository URL is defined once in `crates/etgold-update` (`DEFAULT_REPOSITORY_URL`) and mirrored in `Cargo.toml`, `dist/windows/etgold.iss` and `dist/linux/com.cattrall.etgold.metainfo.xml`.

## Status at a Glance

| Artifact | Signing | Secrets Needed | Without Them (Tagged Release) |
| :--- | :--- | :--- | :--- |
| `etgold-macos-*.dmg` | Developer ID + hardened runtime, styled DMG, notarized (`notarytool`) + stapled | `DEVELOPER_ID_CERT_P12`, `CERT_P12_PASSWORD`, `ASC_KEY_ID`, `ASC_ISSUER_ID`, `ASC_KEY_P8_BASE64`, `APPLE_TEAM_ID` | macOS leg fails |
| `etgold-macos-*.zip` | `ETGold.app` (Developer ID signed, notarized, stapled) zipped with `ditto` for in-place in-app updates | Same as the DMG | macOS leg fails |
| `etgold-windows-x86_64-setup.exe` & `.zip` (`etgold.exe`) | Authenticode (SHA-256, RFC-3161 timestamped) | `SIMPLYSIGN_USER` + `SIMPLYSIGN_TOTP_SECRET` (Certum cloud), **or** `WINDOWS_CERT_PFX_BASE64` + `WINDOWS_CERT_PASSWORD` | Windows leg fails |
| `etgold-linux-*.tgz` | Covered by `SHA256SUMS.txt` + GPG (includes `install.sh`, `.desktop`, AppStream `metainfo.xml`, hicolor icons) | — | Always built |
| `etgold-linux-*.deb`, `etgold-linux-*.rpm` | Same client and desktop files as the tarballs, installed under `/usr` on x86_64 and aarch64. Covered by `SHA256SUMS.txt` and its optional GPG signature. | — | Always built |
| `etgold-ded-linux-*.tgz` | Dedicated server archives (`x86_64` & `aarch64`), covered by `SHA256SUMS.txt` + GPG | — | Always built |
| Mod & world `.pk3` packs (`ironvalley.pk3`, `zz_etgold_xmas_v3.pk3`) | Covered by `SHA256SUMS.txt` + GPG | — | Always built |
| GHCR server images (`ghcr.io/krazyjakee/etgold-server`) | Multi-tag container images (`:latest`, `:minimal`, `:<version>`) pushed on tagged releases | `GITHUB_TOKEN` (`packages: write`) | Built locally; push skipped without publish trigger |
| `SHA256SUMS.txt` | Always generated post-signing, verified with `sha256sum --check --strict`, and attached to the release; the in-app updater refuses any download it does not match | None | Always present |
| `checksums.asc` | Detached OpenPGP signature over `SHA256SUMS.txt` | `GPG_PRIVATE_KEY`, `GPG_PASSPHRASE` | Checksums ship unsigned |

## Windows — Authenticode, Embedded Resources & Inno Setup Installer

Implemented via `crates/etgold-client/build.rs`, `dist/windows/etgold.iss`, `dist/simplysign-login.ps1`, and `dist/sign-windows.ps1`:
- `etgold.exe` embeds `dist/icons/etgold.ico`, `VERSIONINFO` metadata, and `dist/windows/etgold.manifest` (Per-Monitor V2 DPI awareness), and builds with `windows_subsystem = "windows"` in release mode so launching from Explorer never opens a background console window.
- **Store mode (`WINDOWS_CERT_SHA1`)**: Used with Certum Open Source Code Signing in the Cloud (SimplySign Desktop `/autologin` mounts the cloud HSM key as a virtual smart card and exports its thumbprint to `$GITHUB_ENV`). Set repo variable `WINDOWS_TIMESTAMP_URL=http://time.certum.pl`.
- **PFX mode (`WINDOWS_CERT_PFX_BASE64` + `WINDOWS_CERT_PASSWORD`)**: For local rehearsal or exportable PKCS#12 certs.
- Both `etgold.exe` (inside the portable `.zip`) and `etgold-windows-x86_64-setup.exe` (Inno Setup installer with Start Menu shortcuts & `et://` URI handler) are Authenticode-signed with `-Required`.
- Tagged GitHub releases require `etgold-windows-x86_64-setup.exe` (Inno Setup installs update through it); the workflow installs Inno Setup with Chocolatey when the runner lacks it.
- Run `.github/workflows/windows-signing-smoke.yml` via `workflow_dispatch` to exercise Certum credentials without cutting a release tag.

## macOS — Developer ID, Styled DMG & Notarization

Implemented via `dist/sign-macos.sh`, `dist/macos/Release.entitlements`, and `dist/macos/dmg-background.png`:
1. Builds `ETGold.app` with `ETGold.icns`, full `Info.plist` metadata (including `CFBundleURLTypes` for `et://`), `LICENSE`, `OFL.txt`, `THIRD_PARTY_LICENSES.md`, `CHANGELOG.md`, `QUICKSTART.md`, and `manual.html`, validating both `Info.plist` and `dist/macos/Release.entitlements` with `plutil -lint`.
2. Signs `ETGold.app` with `Developer ID Application`, `--options runtime`, and `--timestamp`, using only unrestricted Hardened Runtime entitlements (`com.apple.security.cs.allow-jit` and `com.apple.security.cs.disable-library-validation`)—never restricted/profile-backed entitlements such as `keychain-access-groups`, because direct-download bundles ship without `Contents/embedded.provisionprofile`.
3. Notarizes and staples `ETGold.app` itself, then zips it with `ditto -c -k --keepParent` (no resource forks, extended attributes or links) as `etgold-macos-<arch>.zip`, re-verifying the unzipped bundle (`codesign`, `stapler validate`, `spctl`, `TeamIdentifier`, and AMFI checks) — the archive the in-app updater swaps in place.
4. Wraps `ETGold.app` and `/Applications` in a styled `.dmg` with custom tactical background and volume icon, then signs the `.dmg`.
5. Submits the DMG to Apple's notary service via `xcrun notarytool submit --wait` using the App Store Connect API `.p8` key, then runs `xcrun stapler staple`.
6. Blocks release unless `codesign --verify --deep --strict`, `xcrun stapler validate`, `spctl`, `TeamIdentifier`, and `verify_app_amfi` (fail-closed audit rejecting restricted entitlements without `Contents/embedded.provisionprofile`, plus executing `Contents/MacOS/etgold --version` whenever the host can run the binary's architecture to exercise AMFI directly) all succeed.
7. Bootstrap certificates on a Mac with `scripts/bootstrap-signing.sh /path/to/AuthKey_XXXX.p8`.

## In-App Updates (`crates/etgold-update`)

ETGold updates itself from GitHub Releases (#171); see `crates/etgold-client/src/diagnostics.rs` and `crates/etgold-client/src/ui/update.rs` for the client side.

- **Opt-in**: `com_updatecheck 1` (Options → SYSTEM → Downloads → Updates, or the console) checks once after the configs load; the `update` console command and the Options **Check for Updates** button check on demand. `com_updatefeed` holds the repository URL (default `https://github.com/krazyjakee/etgold`; point it at a fork or local test server to rehearse; it is launch-only (`+set com_updatefeed <url>` on the command line, never archived or set from configs), and a non-default repository is only honoured when `ETGOLD_ALLOW_CUSTOM_UPDATE_FEED=1` is also set, so config text alone can never redirect self-updates). `com_updateavailable` (read-only) mirrors the newest offered version. Set `ETGOLD_NO_UPDATE=1` to disable the automatic check and startup cleanup in automation.
- **Discovery** reads the `https://github.com/<owner>/<repo>/releases/latest` redirect without following it: no API token, no JSON and no 60 requests/hour REST limit. A `404` (private repository or nothing published) or a redirect that is not a `releases/tag/vX.Y.Z` page means "no release".
- **Verification**: `SHA256SUMS.txt` is fetched from `releases/download/vX.Y.Z/` and the asset must match it before anything is unpacked or saved. Downloads, unpacked bytes and entry counts are bounded; absolute paths, `..`, links and unexpected layouts are refused. On macOS the staged `ETGold.app` must pass `codesign --verify --deep --strict` before it replaces the installed bundle.
- **Planning** (before downloading): Cargo builds (`CACHEDIR.TAG` above the executable) never update themselves; `/usr`, `/opt`, `/nix`, `/snap`, `/app` and read-only folders get a release-page link instead; Linux portable folders and `~/.local/bin` (`dist/linux/install.sh`) swap the binary in place (the latter also refreshes installed `.desktop` / AppStream / icon files); Windows portable folders rename the running `etgold.exe` to `etgold.exe.old` and roll back on failure; Inno Setup installs (`unins000.exe` or `{autopf}\ETGold`) run the verified `etgold-windows-x86_64-setup.exe` with `/SP- /SILENT /SUPPRESSMSGBOXES /NORESTART /CLOSEAPPLICATIONS /CURRENTUSER|/ALLUSERS` and quit (the installer relaunches ETGold); macOS swaps the whole `ETGold.app` from `etgold-macos-<arch>.zip`.
- **Session safety**: update prompts and the update dialog appear on the main menu only; nothing is downloaded or applied while connecting to or playing on a server (a running download is cancelled). `fs_homepath` (configs, profiles, `.pk3` files) is never written.
- **Cleanup**: on the next launch, `etgold.exe.old`, staged `.new` files, `.etgold-update-*.app` / `.etgold-old-*.app` bundles and downloaded `etgold-update-*-setup.exe` installers are removed.

The asset names above are part of the updater's contract: renaming any of them breaks updates for installed clients.

## Verification Commands

```bash
# Checksums + GPG
gpg --verify checksums.asc SHA256SUMS.txt
sha256sum -c SHA256SUMS.txt

# macOS
codesign --verify --strict --verbose=2 etgold-macos-aarch64.dmg
ditto -x -k etgold-macos-aarch64.zip /tmp/etgold-zip && codesign --verify --deep --strict --verbose=2 /tmp/etgold-zip/ETGold.app
xcrun stapler validate etgold-macos-aarch64.dmg
spctl -a -t open --context context:primary-signature -v etgold-macos-aarch64.dmg
```
