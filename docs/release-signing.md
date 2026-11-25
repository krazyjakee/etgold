# Release Signing, Notarization & Checksums

Ported from `daccord`'s fail-closed release signing architecture. Tagged macOS and Windows release builds **fail closed**: missing credentials or failed signing, notarization, or trust verification stop publication so unsigned binaries are never shipped.

## Status at a Glance

| Artifact | Signing | Secrets Needed | Without Them (Tagged Release) |
| :--- | :--- | :--- | :--- |
| `etgold-macos-*.dmg` | Developer ID + hardened runtime, styled DMG, notarized (`notarytool`) + stapled | `DEVELOPER_ID_CERT_P12`, `CERT_P12_PASSWORD`, `ASC_KEY_ID`, `ASC_ISSUER_ID`, `ASC_KEY_P8_BASE64`, `APPLE_TEAM_ID` | macOS leg fails |
| `etgold-windows-x86_64-setup.exe` & `.zip` (`etgold.exe`) | Authenticode (SHA-256, RFC-3161 timestamped) | `SIMPLYSIGN_USER` + `SIMPLYSIGN_TOTP_SECRET` (Certum cloud), **or** `WINDOWS_CERT_PFX_BASE64` + `WINDOWS_CERT_PASSWORD` | Windows leg fails |
| `etgold-linux-*.tgz` | Covered by `SHA256SUMS.txt` + GPG (includes `install.sh`, `.desktop`, AppStream `metainfo.xml`, hicolor icons) | — | Always built |
| `SHA256SUMS.txt` | Always generated post-signing & attached to Gitea Release | None | Always present |
| `checksums.asc` | Detached OpenPGP signature over `SHA256SUMS.txt` | `GPG_PRIVATE_KEY`, `GPG_PASSPHRASE` | Checksums ship unsigned |
| `etgold-update.txt` | Plaintext `version` / `url` feed for opt-in `com_updatecheck 1` | None | Always present |

## Windows — Authenticode, Embedded Resources & Inno Setup Installer

Implemented via `crates/etgold-client/build.rs`, `dist/windows/etgold.iss`, `dist/simplysign-login.ps1`, and `dist/sign-windows.ps1`:
- `etgold.exe` embeds `dist/icons/etgold.ico`, `VERSIONINFO` metadata, and `dist/windows/etgold.manifest` (Per-Monitor V2 DPI awareness), and builds with `windows_subsystem = "windows"` in release mode so launching from Explorer never opens a background console window.
- **Store mode (`WINDOWS_CERT_SHA1`)**: Used with Certum Open Source Code Signing in the Cloud (SimplySign Desktop `/autologin` mounts the cloud HSM key as a virtual smart card and exports its thumbprint to `$GITHUB_ENV`). Set repo variable `WINDOWS_TIMESTAMP_URL=http://time.certum.pl`.
- **PFX mode (`WINDOWS_CERT_PFX_BASE64` + `WINDOWS_CERT_PASSWORD`)**: For local rehearsal or exportable PKCS#12 certs.
- Both `etgold.exe` (inside the portable `.zip`) and `etgold-windows-x86_64-setup.exe` (Inno Setup installer with Start Menu shortcuts & `et://` URI handler) are Authenticode-signed with `-Required`.
- Run `.gitea/workflows/windows-signing-smoke.yml` via `workflow_dispatch` to exercise Certum credentials without cutting a release tag.

## macOS — Developer ID, Styled DMG & Notarization

Implemented via `dist/sign-macos.sh`, `dist/macos/Release.entitlements`, and `dist/macos/dmg-background.png`:
1. Builds `ETGold.app` with `ETGold.icns`, full `Info.plist` metadata (including `CFBundleURLTypes` for `et://`), `LICENSE`, `OFL.txt`, `THIRD_PARTY_LICENSES.md`, `CHANGELOG.md`, `QUICKSTART.md`, and `manual.html`, validated with `plutil -lint`.
2. Signs `ETGold.app` with `Developer ID Application`, `--options runtime`, and `--timestamp`.
3. Wraps `ETGold.app` and `/Applications` in a styled `.dmg` with custom tactical background and volume icon, then signs the `.dmg`.
4. Submits to Apple's notary service via `xcrun notarytool submit --wait` using the App Store Connect API `.p8` key, then runs `xcrun stapler staple`.
5. Blocks release unless `codesign --verify --deep --strict`, `xcrun stapler validate`, `spctl`, and `TeamIdentifier` checks all succeed.
6. Bootstrap certificates on a Mac with `scripts/bootstrap-signing.sh /path/to/AuthKey_XXXX.p8`.

## Verification Commands

```bash
# Checksums + GPG
gpg --verify checksums.asc SHA256SUMS.txt
sha256sum -c SHA256SUMS.txt

# macOS
codesign --verify --strict --verbose=2 etgold-macos-aarch64.dmg
xcrun stapler validate etgold-macos-aarch64.dmg
spctl -a -t open --context context:primary-signature -v etgold-macos-aarch64.dmg
```
