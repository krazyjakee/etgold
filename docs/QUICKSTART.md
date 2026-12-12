# ETGold — Quick Start Guide

Welcome to **ETGold**, a desktop client and dedicated server (`etgold-ded`) for **Wolfenstein: Enemy Territory** built in Rust and Bevy.

---

## Compatibility & Limitations

ETGold supports vanilla `etmain`, ET:Legacy (`legacy`), 128-player ETGold Native Protocol 84 servers (`.egw` worlds such as Iron Valley, drivable vehicles, territory control, and built-in QUIC `.pk3` downloads), and native mod profiles for community mods (`etpro`, `jaymod`, `silent`, `nitmod` / `n!tmod`, `etjump`, `nq` / `noquarter`). PunkBuster itself is not run: `sv_punkbuster` / `cl_punkbuster` only provide connection gating and packet routing, so servers that enforce real PunkBuster may refuse ETGold. An experimental worker for 32-bit mod binaries (`etgold-bridge32`) is in progress but cannot run real mod binaries yet. Proprietary third-party binaries are never bundled.

---

## First Launch Setup

1. **Launch ETGold** from your Applications folder, Start Menu, or desktop launcher.
2. **Existing installation or automatic download:**
   - If you already have Wolfenstein: Enemy Territory or ET:Legacy installed (including via Steam, GOG, or Flatpak), ETGold detects it automatically—click **Use Detected Installation** to jump straight in.
   - Otherwise, review and accept the official id Software Wolfenstein: Enemy Territory license agreement (EULA), and ETGold will automatically download and SHA-256-verify the free official base game files (`pak0.pk3`, `pak1.pk3`, `pak2.pk3`).
3. **Create your profile:** Enter your player name (Quake color codes like `^1Red ^3Gold` are supported), optionally import an existing `etkey` to keep your server XP/GUID, and click **Enter ETGold**.

---

## Host a game

From the main menu, choose **Host Game**, select an installed map, and set the player limit, bot count, bot skill and time limit. Bots use player slots. A time limit of zero disables the round timer. Maps with territory regions also offer Territory, Frontline and Conquest.

| Access | Who can join |
| --- | --- |
| **Local** (default) | Only players on this computer and bots. The server listens on loopback. |
| **LAN** | Players on your local network. Look under **Play → Local** or connect directly to the host's LAN address and UDP port. |
| **Internet** | The server announces itself to the master server. Other players need a reachable UDP port (default `27960`). Your router may require port forwarding. |

LAN and Internet games support an optional join password. Guests need ETGold and the same map installed. The host runs ETGold Native rules for both BSP and EGW maps and does not distribute files or load external game modules. Classic mod scripts and rules may differ.

Choose **Start Game** to load the map and join automatically. Disconnecting or quitting the client ends the match for everyone. **Explore Map** remains available for offline exploration.

---

## Essential Controls

| Action | Default Key |
| :--- | :--- |
| Move / Sprint | `W` `A` `S` `D` / `Left Shift` |
| Jump / Crouch / Prone | `Space` / `C` or `Left Ctrl` / `X` |
| Lean Left / Right | `Q` / `E` |
| Fire / Alternate (Scope / Deploy) | `Mouse 1` / `Mouse 2` |
| Reload / Activate | `R` / `F` |
| Limbo Menu (Team / Class / Spawn) | `L` |
| Command Map | `M` or `G` (`G` in Classic) |
| Scoreboard | `Tab` |
| Voice Quick-Chat wheel (`vsay`): click a category, then a message | `V` |
| Vote Yes / No | `F1` / `F2` |
| Drop-Down Console | `` ` `` / `~` |
| Pause / Options Menu | `Esc` |

---

## Graphics Modes

Open **Options → SYSTEM → Graphics** at any time to switch live between:
- **ET Gold (Default):** Full modern visuals out of the box—HDR with TonyMcMapface tonemapping, dynamic shadows, FXAA, reflective water, full particle effects, and 8 static point lights. SSAO and bloom are opt-in toggles under **Options → SYSTEM → Graphics** (enabling either switches to **Custom**).
- **Classic:** Faithful original Wolfenstein: Enemy Territory look with flat lighting and no extra post-processing for maximum frame rates and distraction-free competitive clarity.
- **Custom:** Selected automatically whenever you adjust individual graphics settings (shadows, SSAO, bloom, anti-aliasing, water, or particles).

---

## Useful Launch & Console Commands

- Join a server via URI link: `et://server.example.org:27960`
- Command-line help & version: `etgold --help`, `etgold --version`
- Open your ETGold data/config folder from the in-game console (`~`): `/open_homepath`
- Check client & GPU info from the console: `/versionInfo`

---

## Troubleshooting

- **Crash logs:** Written automatically to your ETGold data folder (`<fs_game>/crash-*.log`, e.g. `etmain/` or `legacy/`). Launching after a crash offers Safe Mode.
- **Verify release integrity:** Compare downloaded archives against `SHA256SUMS.txt` and `checksums.asc` published with each release.
- **Legal notice:** ETGold is licensed under GNU GPL v3.0 or later (`LICENSE`). Official W:ET `.pk3` assets remain subject to the id Software EULA accepted on first run.
