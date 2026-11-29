<div align="center">

<a href="https://github.com/krazyjakee/etgold/releases/latest">
  <img src="docs/assets/banner.jpg" alt="ETGold — Wolfenstein: Enemy Territory Client" width="100%" />
</a>

<br />

**A modern Wolfenstein: Enemy Territory client built in Rust and Bevy.**<br />
Play on Protocol 84 (ET 2.60b &amp; [ET:Legacy](https://www.etlegacy.com/)) servers with hybrid PBR + lightmap rendering, exact `bg_pmove` physics, and native desktop integration on Linux, Windows, and macOS.

<br />

[![CI](https://img.shields.io/github/actions/workflow/status/krazyjakee/etgold/ci.yml?branch=main&style=for-the-badge&logo=githubactions&logoColor=white&label=CI)](https://github.com/krazyjakee/etgold/actions/workflows/ci.yml)
[![Latest Release](https://img.shields.io/github/v/release/krazyjakee/etgold?style=for-the-badge&logo=github&logoColor=white&label=Release&color=d8ae48)](https://github.com/krazyjakee/etgold/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/krazyjakee/etgold/total?style=for-the-badge&label=Downloads&color=8f6b1e)](https://github.com/krazyjakee/etgold/releases)
[![License](https://img.shields.io/github/license/krazyjakee/etgold?style=for-the-badge&color=b8221e)](LICENSE)

[![Rust 1.97.1+ (2024)](https://img.shields.io/badge/Rust-1.97.1%2B%20(2024)-dea584?style=for-the-badge&logo=rust&logoColor=131712)](Cargo.toml)
[![Bevy 0.20](https://img.shields.io/badge/Bevy-0.20-232326?style=for-the-badge&logo=bevy&logoColor=white)](https://bevyengine.org/)
[![Protocol 84](https://img.shields.io/badge/Protocol-84%20(ET%202.60b%20%2F%20ET%3ALegacy)-3a4536?style=for-the-badge)](#highlights)
[![Platforms](https://img.shields.io/badge/Platforms-Linux%20%7C%20Windows%20%7C%20macOS-252e22?style=for-the-badge)](#getting-started)

<p>
  <a href="#getting-started">Download</a> &nbsp;&middot;&nbsp;
  <a href="#highlights">Highlights</a> &nbsp;&middot;&nbsp;
  <a href="#visual-presets">Visual Presets</a> &nbsp;&middot;&nbsp;
  <a href="#architecture">Architecture</a> &nbsp;&middot;&nbsp;
  <a href="#building-from-source">Build from Source</a> &nbsp;&middot;&nbsp;
  <a href="#documentation">Documentation</a>
</p>

</div>

---

## Highlights

| | |
| :--- | :--- |
| **Zero-Friction First-Run Setup**<br />Automatically detects existing W:ET, ET:Legacy, Steam, GOG, and Flatpak installs—or guides you through accepting the official id Software EULA and downloads &amp; SHA-256-verifies `pak0.pk3`, `pak1.pk3`, and `pak2.pk3` right inside the app, with optional Splatterladder HD textures and `etkey` import. | **Protocol 84 &amp; Physics Fidelity**<br />Connects to existing vanilla `etmain` and [ET:Legacy](https://www.etlegacy.com/) (`legacy`) servers over standard UDP Protocol 84 with bit-exact Huffman/delta netcode, exact `f32` `bg_pmove` movement physics, `sv_pure 1` checksum compliance, HTTP/mirror/UDP autodownloads, and `.dm_84` demo recording &amp; playback. |
| **Hybrid PBR + Lightmap Renderer**<br />Combines authentic BSP lightmaps with modern PBR materials, dynamic shadows, combat lights, `bevy_hanabi` GPU particles, weather, textured decals, and opt-in [Visual Lab](docs/visual-lab.md) shaders (including CRT mode)—with live preset switching. | **Native Desktop Polish**<br />Authenticode-signed Windows installer &amp; portable zip, Developer-ID-signed &amp; Apple-notarized macOS `.dmg`, Linux `.desktop` / AppStream / `et://` URI handler integration, `bevy_seedling` spatial 3D audio, HiDPI UI, gettext localization (`en`/`de`/`es`/`fr`/`pl`), and SHA-256-verified in-app updates. |

> [!NOTE]
> **Compatibility & Limitations:** ETGold supports vanilla `etmain` and ET:Legacy (`legacy`) Protocol 84 servers. Closed-source native binary mods (`etpro`, `jaymod`, `silent`, `nitmod`) and PunkBuster are not supported.

---

## Getting Started

Download the signed package for your platform from the **[Latest Release](https://github.com/krazyjakee/etgold/releases/latest)** page, then launch **ETGold** to complete the in-app first-run setup.

| Platform | Architecture | Package | Trust &amp; Install |
| :--- | :--- | :--- | :--- |
| **Windows** | `x86_64` | `etgold-windows-x86_64-setup.exe`<br />`etgold-windows-x86_64.zip` | Authenticode-signed Inno Setup installer or portable archive |
| **macOS** | Apple Silicon (`aarch64`)<br />Intel (`x86_64`) | `etgold-macos-aarch64.dmg`<br />`etgold-macos-x86_64.dmg` | Developer-ID signed &amp; Apple notarized — drag **ETGold** into **Applications** |
| **Linux** | `x86_64`<br />`aarch64` | `etgold-linux-x86_64.tgz`<br />`etgold-linux-aarch64.tgz` | Extract and run `./install.sh` (installs binary, `.desktop`, icons, and `et://` handler under `~/.local`) |

**Verify download integrity** using `SHA256SUMS.txt` (and `checksums.asc` when present) published with every release:

```bash
sha256sum --check --ignore-missing SHA256SUMS.txt
gpg --verify checksums.asc SHA256SUMS.txt
```

<details>
<summary><strong>Essential Controls &amp; Launch Commands</strong></summary>

| Action | Default Key |
| :--- | :--- |
| Move / Sprint | `W` `A` `S` `D` / `Left Shift` |
| Jump / Crouch / Prone | `Space` / `C` or `Left Ctrl` / `X` |
| Lean Left / Right | `Q` / `E` |
| Fire / Alternate (Scope / Deploy) | `Mouse 1` / `Mouse 2` |
| Reload / Activate | `R` / `F` |
| Limbo Menu / Command Map / Scoreboard | `L` / `G` / `Tab` |
| Voice Quick-Chat (`vsay`) / Vote Yes / Vote No | `V` / `F1` / `F2` |
| Drop-Down Console / Pause Menu | `` ` `` or `~` / `Esc` |

- Join a server via URI link: `et://server.example.org:27960`
- Command-line flags: `etgold --help`, `etgold --version`
- In-game console utilities: `/open_homepath`, `/versionInfo`, `/path`

See [docs/QUICKSTART.md](docs/QUICKSTART.md) for the complete player guide and troubleshooting.

</details>

---

## Visual Presets

Switch live at any time under **Options &rarr; SYSTEM &rarr; Graphics**, and optionally toggle Splatterladder HD textures or experimental [Visual Lab](docs/visual-lab.md) effects:

| Preset | Profile | Visual Features |
| :--- | :--- | :--- |
| **Enhanced** *(Default)* | Balanced modern look | Hybrid PBR + BSP lightmaps, real-time dynamic shadows, combat lights, bloom, reflective water, and GPU particles |
| **Ultra** | Maximum visual fidelity | Higher-detail shadows (tighter cascade reach), SSAO, bloom, reflective water, and full particle density |
| **Classic / Competitive** | Pure high-FPS clarity | Authentic, distraction-free competitive readability matching classic Wolfenstein: Enemy Territory |

---

## Architecture

ETGold enforces a strict CI-verified architectural boundary: **`etgold-client` is the only crate that depends on Bevy.** All 10 domain crates are pure Rust in id Tech 3 Z-up space (`glam::Vec3`), converting to Bevy Y-up strictly at the render and audio boundary (`crates/etgold-client/src/render/coords.rs`).

<div align="center">
  <img src="docs/assets/architecture.svg" alt="ETGold Workspace Architecture Diagram" width="100%" />
</div>

<details>
<summary><strong>Workspace Crate Reference (11 Crates)</strong></summary>

| Crate | Layer | Responsibility |
| :--- | :--- | :--- |
| [`etgold-client`](crates/etgold-client) | Bevy 0.20 App | Hybrid PBR renderer, `bevy_egui` / `bevy_ui` HUD &amp; menus, `bevy_hanabi` particles, `bevy_seedling` 3D audio, onboarding &amp; desktop shell |
| [`etgold-cvar`](crates/etgold-cvar) | Pure Rust | Quake 3 / W:ET cvar registry, InfoString, color codes, and `.cfg` parser |
| [`etgold-vfs`](crates/etgold-vfs) | Pure Rust | Layered PK3 virtual filesystem, `sv_pure` checksums, and safe HTTP/mirror autodownload |
| [`etgold-bsp`](crates/etgold-bsp) | Pure Rust | IBSP v47 map parser, Bezier patches, lightmaps, lightgrid, and PVS |
| [`etgold-models`](crates/etgold-models) | Pure Rust | MD3, MDC, MDM, MDX, and MDS character, weapon, skin, and skeletal animation parsers |
| [`etgold-shader`](crates/etgold-shader) | Pure Rust | Quake 3 / W:ET `.shader` parser, IR, waveform evaluator, and PBR material mapping |
| [`etgold-net`](crates/etgold-net) | Pure Rust | Protocol 84 UDP OOB, netchan, Huffman codec, delta snapshots, and `.dm_84` demos |
| [`etgold-physics`](crates/etgold-physics) | Pure Rust | IBSP clipmap collision tracing and exact `f32` W:ET `bg_pmove` movement physics |
| [`etgold-cgame`](crates/etgold-cgame) | Pure Rust | Client game simulation (`etmain` &amp; `legacy`), weapons, HUD state, and `ClientEngineApi` |
| [`etgold-update`](crates/etgold-update) | Pure Rust | Bevy-free, SHA-256-verified in-app updater for GitHub Releases |
| [`etgold-mirror-pack`](crates/etgold-mirror-pack) | Pure Rust | CLI tool for building content-addressed `.pk3` community mirrors (`<sha256>.pk3` + `index.tsv.gz`) |

</details>

---

## Building from Source

**Prerequisites:** Rust `1.97.1+` (edition 2024). On Debian/Ubuntu Linux, also install the audio and windowing dev headers:

```bash
sudo apt-get install -y lld pkg-config libasound2-dev libudev-dev libx11-dev libwayland-dev libxkbcommon-dev
```

Build and launch locally:

```bash
# Run locally in dev mode (auto-detects existing installs if present)
./scripts/run_dev.sh

# Package a local native release archive
./scripts/package_release.sh
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for architecture guidelines and development workflow.

---

## Documentation

> [!TIP]
> **Self-Contained Offline HTML Field Manual:** Open [`docs/html/index.html`](docs/html/index.html) in any browser for the complete offline player Field Manual—100% self-contained with zero external network dependencies.

| Document | Purpose |
| :--- | :--- |
| [Quick Start Guide](docs/QUICKSTART.md) | Player installation, controls, presets, and troubleshooting |
| [Changelog](CHANGELOG.md) | Release history and feature summary |
| [Visual Lab](docs/visual-lab.md) | Opt-in experimental visual enhancements and `r_exp*` cvars |
| [Release Signing &amp; Verification](docs/release-signing.md) | Fail-closed macOS notarization, Windows Authenticode, and GPG checksum verification |
| [Hosting a `.pk3` Mirror](docs/mirror-hosting.md) | `etgold-mirror-pack`, mirror index format, Caddy/nginx/R2/B2/S3 setup, and `cl_mirrorURLs` testing |
| [Ray Tracing / Solari ADR](docs/adr-ray-tracing-solari.md) | Architecture decision record on Bevy Solari and ray tracing evaluation |
| [Contributing](CONTRIBUTING.md) &amp; [Security](SECURITY.md) | Contributor guidelines and vulnerability reporting |

---

## Legal & Licensing

- **Code:** Licensed under the **GNU General Public License v3.0 or later** — see [LICENSE](LICENSE) and [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).
- **Game Assets:** ETGold **does not distribute any copyrighted Wolfenstein: Enemy Territory `.pk3` files**. Official W:ET 2.60b base archives are obtained by players only after reviewing and accepting the official id Software Limited Use Software License Agreement.

---

<div align="center">
  <a href="https://github.com/krazyjakee/etgold">
    <img src="dist/icons/etgold.svg" alt="ETGold" width="44" />
  </a>
  <br />
  <sub>
    Built with Rust &amp; Bevy &nbsp;&middot;&nbsp;
    <a href="https://github.com/krazyjakee/etgold/releases">Releases</a> &nbsp;&middot;&nbsp;
    <a href="https://github.com/krazyjakee/etgold/issues">Report an Issue</a>
  </sub>
</div>
