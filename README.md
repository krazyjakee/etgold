<div align="center">

<a href="https://github.com/krazyjakee/etgold/releases/latest">
  <img src="docs/assets/banner.jpg" alt="ETGold — Wolfenstein: Enemy Territory Client" width="100%" />
</a>

<br />

**A modern client and dedicated server for Wolfenstein: Enemy Territory.**<br />
Play on vanilla `etmain`, [ET:Legacy](https://www.etlegacy.com/), and 128-player ETGold Native servers (`.egw` worlds like Iron Valley, drivable vehicles, territory control, and built-in QUIC `.pk3` downloads) with upgraded graphics, authentic movement and gunplay, and native installers for Windows, macOS, and Linux.

<br />

[![Latest Release](https://img.shields.io/github/v/release/krazyjakee/etgold?style=for-the-badge&logo=github&logoColor=white&label=Release&color=d8ae48)](https://github.com/krazyjakee/etgold/releases/latest)
[![CI](https://img.shields.io/github/actions/workflow/status/krazyjakee/etgold/ci.yml?branch=main&style=for-the-badge&logo=githubactions&logoColor=white&label=CI)](https://github.com/krazyjakee/etgold/actions/workflows/ci.yml)
[![Downloads](https://img.shields.io/github/downloads/krazyjakee/etgold/total?style=for-the-badge&label=Downloads&color=8f6b1e)](https://github.com/krazyjakee/etgold/releases)
[![Platforms](https://img.shields.io/badge/Platforms-Linux%20%7C%20Windows%20%7C%20macOS-252e22?style=for-the-badge)](#how-to-install)
[![Discord](https://img.shields.io/discord/1089846386566111322?style=for-the-badge&logo=discord&logoColor=white&label=Discord&color=5865F2)](https://discord.gg/3bRsXswsfv)
[![License](https://img.shields.io/github/license/krazyjakee/etgold?style=for-the-badge&color=b8221e)](LICENSE)

<p>
  <a href="#whats-different-from-the-original-game">What's Different</a> &nbsp;&middot;&nbsp;
  <a href="#how-to-install">How to Install</a> &nbsp;&middot;&nbsp;
  <a href="#graphics-modes">Graphics Modes</a> &nbsp;&middot;&nbsp;
  <a href="#guides--resources">Guides</a> &nbsp;&middot;&nbsp;
  <a href="#legal--licensing">Legal</a>
</p>

</div>

---

## What's Different from the Original Game

ETGold keeps the exact movement, gunplay, maps, classes, and server compatibility of **Wolfenstein: Enemy Territory**, while upgrading how the game looks, sounds, installs, and runs on modern computers.

| Area | Original W:ET (2003) | ETGold |
| :--- | :--- | :--- |
| **Visuals &amp; Lighting** | Static lighting, flat water, and basic particle effects | HDR lighting with TonyMcMapface tonemapping, real-time dynamic sun shadows, FXAA, reflective &amp; refractive water with underwater effects, rain &amp; snow weather, modern combat particles, crisp HD crosshairs &amp; scopes, optional HD textures, opt-in SSAO &amp; bloom, and experimental [Visual Lab](docs/visual-lab.md) effects (including CRT mode)—plus a **Classic** mode whenever you want the original look |
| **Gameplay &amp; Servers** | Classic multiplayer on `etmain` / ET:Legacy servers | Same authentic movement physics, weapons, classes, menus, and `.dm_84` demo recording/playback—connects to vanilla `etmain`, [ET:Legacy](https://www.etlegacy.com/), and 128-player ETGold Native servers (`.egw` worlds like Iron Valley, drivable vehicles, territory control, built-in QUIC pak downloads), alongside the `etgold-ded` dedicated server, `et://` join links, and safely isolated server downloads |
| **Installation &amp; Setup** | Manual file hunting and config setup | Guided first-run setup that detects existing W:ET, ET:Legacy, Steam, GOG, or Flatpak installs—or automatically downloads and verifies the free official base game files right inside the app, with optional `etkey` (XP/GUID) and `etconfig.cfg` import |
| **Modern Hardware &amp; OS** | Aging 32-bit binaries and legacy display quirks | Native builds for Windows, macOS (Apple Silicon &amp; Intel), and Linux (X11 &amp; Wayland), full widescreen &amp; HiDPI scaling, smooth crouch/prone/stair camera motion, native gamepad/controller support, modern 3D audio with per-category volume sliders, multi-language UI (`EN` / `DE` / `ES` / `FR` / `PL`), and built-in update checks |

> [!NOTE]
> **Server Compatibility:** ETGold supports vanilla `etmain`, ET:Legacy (`legacy`), 128-player ETGold Native servers (hosted with `etgold-ded`), and native mod profiles for community mods (`etpro`, `jaymod`, `silent`, `nitmod` / `n!tmod`, `etjump`, `nq` / `noquarter`), plus PunkBuster connection gating and packet routing (`cl_punkbuster` / `sv_punkbuster`); PunkBuster itself is not run, so servers that enforce it may refuse ETGold. An experimental out-of-process worker (`etgold-bridge32`) for user-supplied 32-bit binaries is in progress; it does not implement the engine trap table yet, so real mod binaries cannot run on it. Proprietary third-party mod and Even Balance PunkBuster binaries are never bundled.

---

## How to Install

### 1. Download for Your Platform

Choose your operating system and processor on the **[ETGold downloads page](https://etgold.app/#download)**.

| Platform | Package | How to Install |
| :--- | :--- | :--- |
| **Windows** (64-bit) | `etgold-windows-x86_64-setup.exe`<br />`etgold-windows-x86_64.zip` | Run the signed installer (recommended), or unzip the portable archive anywhere |
| **macOS** (Apple Silicon &amp; Intel) | `etgold-macos-aarch64.dmg` *(M1–M4)*<br />`etgold-macos-x86_64.dmg` *(Intel)* | Open the signed &amp; notarized `.dmg` and drag **ETGold** into **Applications** |
| **Linux** (`x86_64` &amp; `aarch64`) | `etgold-linux-<arch>.deb`<br />`etgold-linux-<arch>.rpm`<br />`etgold-linux-<arch>.tgz` | Install the .deb or .rpm with your package manager. For a per-user install, extract the .tgz and run `./install.sh`. |

Linux v0.3.0 requires glibc 2.43 or newer on x86_64 and 2.39 or newer on aarch64.
To upgrade a system install, download the new package and install it with the same package manager.

### 2. Complete First-Run Setup

1. **Launch ETGold** from your Start Menu, Applications folder, or desktop launcher.
2. **Use an existing install or download the base game:**
   - Already have W:ET or ET:Legacy installed (including via Steam, GOG, or Flatpak)? ETGold finds it automatically—click **Use Detected Installation** to jump right in.
   - Starting fresh? Review and accept the official id Software license agreement and ETGold will automatically download and verify the free base game files (`pak0.pk3`, `pak1.pk3`, `pak2.pk3`) for you.
3. **Create your profile:** Choose your player name (Quake color codes like `^1Red ^3Gold` are supported), optionally turn on the free HD texture pack or import an existing `etkey` / `etconfig.cfg` to keep your server XP and keybinds, and click **Enter ETGold**.

<details>
<summary><strong>Essential Controls &amp; Quick Tips</strong></summary>

| Action | Default Key |
| :--- | :--- |
| Move / Sprint | `W` `A` `S` `D` / `Left Shift` |
| Jump / Crouch / Prone | `Space` / `C` or `Left Ctrl` / `X` |
| Lean Left / Right | `Q` / `E` |
| Fire / Alternate (Scope / Deploy) | `Mouse 1` / `Mouse 2` |
| Reload / Activate | `R` / `F` |
| Limbo Menu / Command Map / Scoreboard | `L` / `M` or `G` *(G in Classic)* / `Tab` |
| Voice Quick-Chat (`vsay`) / Vote Yes / Vote No | `V` / `F1` / `F2` |
| Drop-Down Console / Pause Menu | `` ` `` or `~` / `Esc` |

- Join a server straight from a link: `et://server.example.org:27960`
- Open your ETGold settings/data folder from the in-game console (`~`): `/open_homepath`
- See [docs/QUICKSTART.md](docs/QUICKSTART.md) for the full player guide and troubleshooting.

</details>

<details>
<summary><strong>Verify Download Integrity (Optional)</strong></summary>

Every release includes `SHA256SUMS.txt` (and `checksums.asc` when signed):

```bash
sha256sum --check --ignore-missing SHA256SUMS.txt
gpg --verify checksums.asc SHA256SUMS.txt
```

</details>

---

## Controller support

ETGold switches prompts as you use a controller, keyboard or mouse. You can mix devices during play. In **Options → Controls → Controller**, choose **Auto (last used)** to follow the last controller you operated, or select one device. Existing profiles with a saved device number keep that selection. The console command `in_joystickNo -1` restores automatic selection.

| In menus | Control |
| --- | --- |
| Move focus or adjust a value | D-pad |
| Cycle through controls | Left and right shoulder buttons |
| Point or scroll | Left stick to point, right stick to scroll |
| Select or drag | Bottom face button, held to drag |
| Go back | Right face button |
| Type in a text field | D-pad to move, bottom face button to type, left face button to delete |
| Switch case and symbols or insert a space | Left shoulder to switch, right shoulder for space |
| Finish typing or send chat | Start / Options |

The pause menu includes chat, team chat, voice messages and responses to pending votes. Use the D-pad to page through the scoreboard or choose a quick message. Button labels follow the detected controller family unless you override the prompt style.

## Graphics Modes

Switch live at any time under **Options &rarr; SYSTEM &rarr; Graphics**, and optionally toggle the HD texture pack or experimental [Visual Lab](docs/visual-lab.md) effects:

| Mode | Best For | What You Get |
| :--- | :--- | :--- |
| **ET Gold** *(Default)* | Full modern visuals out of the box | HDR with TonyMcMapface tonemapping, dynamic shadows, FXAA, reflective water, full particle effects, and 8 static point lights (SSAO and bloom are opt-in toggles under **Options &rarr; SYSTEM &rarr; Graphics**, switching to **Custom**) |
| **Classic** | Pure competitive clarity &amp; older hardware | Faithful original Wolfenstein: Enemy Territory look with flat lighting and no extra post-processing for maximum frame rates |
| **Custom** | Tailoring visuals to your machine | Selected automatically whenever you adjust individual graphics sliders (shadows, SSAO, bloom, anti-aliasing, water, or particles) |

Under **Options → Video &amp; Graphics → Display → Frame Pacing**, the default **Auto** render cap
(`r_maxfps -2`) follows the active monitor. VSync handles pacing when enabled. Otherwise,
Auto falls back to 60 FPS if the display reports no refresh rate. With Visual Lab VRR enabled
above 60 Hz, Auto leaves 3 FPS of headroom. Physics and input commands keep their own rate
(`com_maxfps`, 125 by default).

Existing profiles keep their saved cap. If yours says **Unlimited** (`r_maxfps 0`), select
**Auto** to enable display-aware pacing. **Match monitor** (`r_maxfps -1`) follows the reported
rate without VRR headroom or a fallback. A positive value sets a fixed FPS cap.

---

## Guides &amp; Resources

> [!TIP]
> **Offline Field Manual:** Open [`docs/html/index.html`](docs/html/index.html) in any browser for the complete offline player manual—no internet connection needed.

- **[Quick Start Guide](docs/QUICKSTART.md)** — Installation, controls, graphics modes, and troubleshooting
- **[Dedicated Server Operations](docs/dedicated-server-operations.md)** — Running `etgold-ded`, Docker/GHCR images, QUIC downloads, bots, XP save, and 128-player Native servers
- **[Release blog](https://etgold.app/blog.html)** — Highlights from major and minor releases and notable patch roundups
- **[Changelog](CHANGELOG.md)** — What's new in each release
- **[Visual Lab](docs/visual-lab.md)** — Graduated `ET Gold` enhancements and opt-in experimental visual effects

<details>
<summary><strong>For Developers &amp; Building from Source</strong></summary>

ETGold is written in Rust (`1.97.1+`, edition 2024) using Bevy `0.20` for the client shell with Bevy-free domain crates (`etgold-net`, `etgold-physics`, `etgold-bsp`, `etgold-cgame`, etc.).

On Debian/Ubuntu Linux, install the audio and windowing dev libraries first:

```bash
sudo apt-get install -y lld pkg-config libasound2-dev libudev-dev libx11-dev libwayland-dev libxkbcommon-dev
```

Run locally or build a release package:

```bash
# Run locally in dev mode (auto-detects existing installs if present)
./scripts/run_dev.sh

# Package a local native release archive
./scripts/package_release.sh
```

Technical documentation:
- [Contributing Guide](CONTRIBUTING.md), [Code of Conduct](CODE_OF_CONDUCT.md) &amp; [Architecture Diagram](docs/assets/architecture.svg)
- [Dedicated Server Operations](docs/dedicated-server-operations.md)
- [World &amp; Mod Authoring (`etgold-modkit`)](docs/modding/world-authoring.md)
- [Server Particle Effects (`.etgfx`)](docs/modding/etgfx.md) &amp; [GLB Prop Overrides](docs/modding/glb-overrides.md)
- [Release Signing &amp; Verification](docs/release-signing.md)
- [Hosting a `.pk3` Mirror](docs/mirror-hosting.md)
- [Ray Tracing / Solari ADR](docs/adr-ray-tracing-solari.md)
- [Security Policy](SECURITY.md)

</details>

## Support ETGold

If you enjoy ETGold, you can [donate on Ko-fi](https://ko-fi.com/krazyjakee) to support development.

---

## Legal &amp; Licensing

- **Code:** Licensed under the **GNU General Public License v3.0 or later** — see [LICENSE](LICENSE) and [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).
- **Game Assets:** ETGold **does not distribute any copyrighted Wolfenstein: Enemy Territory `.pk3` files**. Official W:ET 2.60b base archives are obtained by players only after reviewing and accepting the official id Software Limited Use Software License Agreement.

---

<div align="center">
  <a href="https://github.com/krazyjakee/etgold">
    <img src="dist/icons/etgold.svg" alt="ETGold" width="44" />
  </a>
  <br />
  <sub>
    <a href="https://github.com/krazyjakee/etgold/releases">Releases</a> &nbsp;&middot;&nbsp;
    <a href="https://discord.gg/3bRsXswsfv">Discord</a> &nbsp;&middot;&nbsp;
    <a href="https://github.com/krazyjakee/etgold/discussions">Discussions</a> &nbsp;&middot;&nbsp;
    <a href="https://github.com/krazyjakee/etgold/issues">Report an Issue</a> &nbsp;&middot;&nbsp;
    <a href="CONTRIBUTING.md">Contribute</a> &nbsp;&middot;&nbsp;
    <a href="SECURITY.md">Security</a>
  </sub>
</div>
