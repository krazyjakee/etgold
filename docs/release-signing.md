# Release Signing, Notarization & Checksums

Ported from `daccord`'s fail-closed release signing architecture. Tagged macOS and Windows release builds **fail closed**: missing credentials or failed signing, notarization, or trust verification stop publication so unsigned binaries are never shipped.

## Status at a Glance

| Artifact | Signing | Secrets Needed | Without Them (Tagged Release) |
| :--- | :--- | :--- | :--- |
| `etgold-macos-*.dmg` | Developer ID + hardened runtime, notarized (`notarytool`) + stapled | `DEVELOPER_ID_CERT_P12`, `CERT_P12_PASSWORD`, `ASC_KEY_ID`, `ASC_ISSUER_ID`, `ASC_KEY_P8_BASE64`, `APPLE_TEAM_ID` | macOS leg fails |
| `etgold-windows-x86_64.zip` (`etgold.exe`) | Authenticode (SHA-256, RFC-3161 timestamped) | `SIMPLYSIGN_USER` + `SIMPLYSIGN_TOTP_SECRET` (Certum cloud), **or** `WINDOWS_CERT_PFX_BASE64` + `WINDOWS_CERT_PASSWORD` | Windows leg fails |
| `etgold-linux-*.tgz` | Covered by `SHA256SUMS.txt` + GPG | — | Always built |
| `SHA256SUMS.txt` | Always generated post-signing | None | Always present |
| `checksums.asc` | Detached OpenPGP signature over `SHA256SUMS.txt` | `GPG_PRIVATE_KEY`, `GPG_PASSPHRASE` | Checksums ship unsigned |

## Windows — Authenticode & Certum SimplySign

Implemented via `dist/simplysign-login.ps1` and `dist/sign-windows.ps1`:
- **Store mode (`WINDOWS_CERT_SHA1`)**: Used with Certum Open Source Code Signing in the Cloud (SimplySign Desktop `/autologin` mounts the cloud HSM key as a virtual smart card and exports its thumbprint to `$GITHUB_ENV`). Set repo variable `WINDOWS_TIMESTAMP_URL=http://time.certum.pl`.
- **PFX mode (`WINDOWS_CERT_PFX_BASE64` + `WINDOWS_CERT_PASSWORD`)**: For local rehearsal or exportable PKCS#12 certs.
- Run `.gitea/workflows/windows-signing-smoke.yml` via `workflow_dispatch` to exercise Certum credentials without cutting a release tag.

## macOS — Developer ID + Notarization

Implemented via `dist/sign-macos.sh` and `dist/macos/Release.entitlements`:
1. Builds `ETGold.app` and signs with `Developer ID Application`, `--options runtime`, and `--timestamp`.
2. Wraps the signed `.app` in a `.dmg` and signs the `.dmg`.
3. Submits to Apple's notary service via `xcrun notarytool submit --wait` using the App Store Connect API `.p8` key, then runs `xcrun stapler staple`.
4. Blocks release unless `codesign --verify --deep --strict`, `xcrun stapler validate`, `spctl`, and `TeamIdentifier` checks all succeed.
5. Bootstrap certificates on a Mac with `scripts/bootstrap-signing.sh /path/to/AuthKey_XXXX.p8`.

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
