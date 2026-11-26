# ETGold

**ETGold** is a Wolfenstein: Enemy Territory game client built in **Rust** and **Bevy**, designed to play on Protocol 84 (ET 2.60b & [ET:Legacy](https://www.etlegacy.com/)) servers with hybrid PBR + lightmap rendering, exact `bg_pmove` physics, and native desktop integration on Linux, Windows, and macOS.

---

## Highlights

- **First-Run Setup:** On first launch, ETGold detects existing W:ET / ET:Legacy / Steam / GOG / Flatpak installs automatically—or lets you review and accept the official id Software EULA and downloads & SHA-256-verifies `pak0.pk3`, `pak1.pk3`, and `pak2.pk3` right inside the app.
- **Server Compatibility:** Connects to existing ET:Legacy (`legacy`) and vanilla (`etmain`) servers over standard UDP Protocol 84 with exact `bg_pmove` physics, `sv_pure 1` checksum compliance, and HTTP/mirror/UDP custom map autodownloads.
- **Lighting, Graphics & Presets:** Hybrid PBR + BSP lightmap lighting, dynamic shadows and combat lights, `bevy_hanabi` GPU particles, weather, and textured decals—plus live switching between **Ultra**, **Enhanced** (default), and **Classic / Competitive** presets.
- **Native Desktop Integration:** Signed Windows installer & portable zip, Developer-ID-signed & Apple-notarized macOS `.dmg`, Linux `.desktop` launcher + `et://` URI protocol support, HiDPI UI, spatial 3D audio, and `.dm_84` demo recording & playback.

## Compatibility & Limitations

ETGold supports vanilla `etmain` and ET:Legacy (`legacy`) Protocol 84 servers. Closed-source native binary mods (`etpro`, `jaymod`, `silent`, `nitmod`) and PunkBuster are not supported.

---

## Getting Started

1. Download the signed package for your platform from the **Releases** page (and verify against `SHA256SUMS.txt` / `checksums.asc`):
   - **Windows:** Run `etgold-windows-x86_64-setup.exe` (or extract `etgold-windows-x86_64.zip`).
   - **macOS:** Open `etgold-macos-aarch64.dmg` (Apple Silicon) or `etgold-macos-x86_64.dmg` (Intel) and drag **ETGold** into **Applications**.
   - **Linux:** Extract `etgold-linux-<arch>.tgz` and run `./install.sh` (installs binary, `.desktop` entry, icons, and `et://` handler under `~/.local`).
2. Launch **ETGold** and follow the in-app first-run setup.

See [docs/QUICKSTART.md](docs/QUICKSTART.md) for controls, console commands, and troubleshooting.

---

## Building from Source

```bash
# Run locally in dev mode
./scripts/run_dev.sh

# Package a local native release archive
./scripts/package_release.sh
```

---

## Documentation

> **Self-Contained Offline HTML Field Manual:** Open [`docs/html/index.html`](docs/html/index.html) in any browser for the offline player Field Manual—100% self-contained with zero external network dependencies.

| Document | Purpose |
| :--- | :--- |
| [Quick Start Guide](docs/QUICKSTART.md) | Player installation, controls, presets, and troubleshooting |
| [Changelog](CHANGELOG.md) | Release history and feature summary |
| [Visual Lab](docs/visual-lab.md) | Opt-in experimental visual enhancements and `r_exp*` cvars |
| [Release Signing & Verification](docs/release-signing.md) | Fail-closed macOS notarization, Windows Authenticode, and GPG checksum verification |
| [Hosting a `.pk3` Mirror](docs/mirror-hosting.md) | `etgold-mirror-pack`, mirror index format, Caddy/nginx/R2/B2/S3 setup, and `cl_mirrorURLs` testing |
| [Contributing](CONTRIBUTING.md) & [Security](SECURITY.md) | Contributor guidelines and vulnerability reporting |

---

## Legal & Licensing

- **Code:** Licensed under the **GNU General Public License v3.0 or later** — see [LICENSE](LICENSE) and [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).
- **Game Assets:** ETGold **does not distribute any copyrighted Wolfenstein: Enemy Territory `.pk3` files**. Official W:ET 2.60b base archives are obtained by players only after accepting the official id Software Limited Use Software License Agreement.
