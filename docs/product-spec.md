# ETGold — Product Specification (Non-Technical)

## 1. Executive Summary

**ETGold** is a modern game client for **Wolfenstein: Enemy Territory (W:ET)** that lets players join and compete on real, existing Enemy Territory servers with **revitalized modern lighting, graphics, and visual effects**, alongside the stability and hardware support expected of a modern desktop game.

Players keep everything that makes Enemy Territory timeless—its six iconic stock maps, five distinct classes, objective-driven teamplay, tight movement, and community-hosted servers—while experiencing classic battlefields upgraded with crisp dynamic lighting and shadows, richer materials, realistic water and weather, and dramatic GPU-driven explosions and combat effects (plus an instant Classic/Competitive preset for purists).

---

## 2. Problem Statement

Wolfenstein: Enemy Territory is still played daily by a dedicated global community, largely kept alive by ET:Legacy. However, playing W:ET today presents friction for both returning veterans and newcomers:
- **Modern Display & OS Friction:** Crisp scaling on 4K/ultrawide monitors, Wayland on Linux, and native Apple Silicon macOS support remain awkward in legacy C/OpenGL clients.
- **Setup & Server Discovery:** Configuring custom downloads, navigating dated menus, and diagnosing why a server rejected a connection can feel opaque to new or returning players.
- **Long-Term Maintainability:** Maintaining a 25-year-old engine makes adding modern quality-of-life features (clean audio mixing, customizable modern HUDs, smooth streaming map downloads, reliable crash recovery) slow and error-prone.

ETGold solves this by offering a clean, modern client that speaks the exact language of existing Enemy Territory servers.

---

## 3. Target Audience & Personas

| Persona | Profile | Primary Needs |
| :--- | :--- | :--- |
| **Returning Veteran** | Played W:ET years ago; wants to hop into *Oasis* or *Gold Rush* on a weekend without spending an hour fixing resolution or config files. | Fast setup, familiar controls and `etconfig.cfg` feel, authentic strafe-jumping and gunplay, easy server browser. |
| **Active ET:Legacy Regular** | Plays regularly on public `etmain` and `legacy` servers; cares deeply about high FPS, input responsiveness, and competitive readability. | Locked high frame rate, zero rubberbanding, crisp player silhouettes, full class/HUD/limbo/fireteam support, reliable demo/console tools. |
| **Modern OS / Hardware Player** | Uses modern Linux (Wayland), Windows 11 with ultrawide/HiDPI monitors, or Apple Silicon macOS. | Native build, smooth borderless fullscreen, clean HiDPI text/HUD scaling, reliable spatial audio out of the box. |
| **Community Server Admin** | Runs an ET:Legacy server with custom map rotations. | Confidence that ETGold players respect pure server rules, download custom maps smoothly over HTTP without stalling the server, and behave identically to standard clients. |

---

## 4. Core Player Journeys

### Journey 1: First Launch & Game Data Setup
1. Player downloads and launches ETGold.
2. On first run, ETGold automatically checks standard Wolfenstein: Enemy Territory / ET:Legacy install paths on the system.
3. If data files (`pak0.pk3`, `pak1.pk3`, `pak2.pk3`) are found, ETGold validates them and opens straight to the main menu.
4. If not found, ETGold shows a clear, friendly setup wizard explaining how to select an existing W:ET/ET:Legacy folder (or where to obtain the free official game assets).

### Journey 2: Finding & Joining a Server
1. Player opens the **Server Browser** from the main menu.
2. ETGold queries the master server list and displays live servers with ping, player count (bots vs. humans separated where reported), map name, mod type (`etmain`, `legacy`, etc.), and compatibility badge.
3. Player filters by compatible servers, sorts by ping or population, and clicks **Join** (or enters an IP directly via **Direct Connect** or console `/connect`).
4. If the server uses custom maps or asset packs, ETGold displays a clean download progress bar (speed, ETA, file name) and automatically joins once ready.

### Journey 3: Playing a Full Match
1. Player lands in the **Limbo Menu** to choose Axis or Allies, pick a class (Soldier, Medic, Engineer, Field Ops, Covert Ops), select primary weapons, and choose a spawn point on the interactive **Command Map**.
2. Player spawns into the match with immediate, snappy movement, authentic weapon recoil/reloads, class abilities (medpacks, ammo packs, pliers/dynamite, artillery/airstrike, disguise/satchel), and clear objective updates.
3. During play, the HUD clearly presents health, stamina, ammo, charge bar, compass/minimap, kill feed, objective timers, and team chat/voice-chat (`vsay`) cues.
4. Player can check the **Scoreboard (`Tab`)**, call or vote in server polls (`F1`/`F2`), join a **Fireteam**, or tweak settings seamlessly without restarting the client.

### Journey 4: Customizing Controls & Config
1. Player opens **Settings** to configure mouse sensitivity, raw input, FOV, audio levels, crosshair style, HUD scale, and keybinds—with live preview.
2. Power users can press **`~`** at any time to open the classic drop-down console, inspect or change variables, or load familiar `.cfg` bindings.

---

## 5. Product Feature Matrix by Release Milestone

### Milestone 1 — Map Viewer & Local Explorer (*"Walk the Map"*)
- Point ETGold at a local W:ET data folder and load any stock or custom map offline.
- **Upgraded v1.0 lighting foundation:** baked lightmaps enhanced with real-time directional sun shadows, atmospheric fog, upgraded reflective water, material surface depth, and smooth free-camera flythrough.
- Basic drop-down console to switch maps, toggle graphics presets (`Enhanced` vs. `Classic`), and inspect performance metrics.

### Milestone 2 — Live Spectator (*"Watch a Real Server"*)
- Live Server Browser + Direct Connect to real `etmain` and `ET:Legacy` servers.
- Automatic custom map/asset download with clear progress UI.
- Full spectator mode: watch live matches, see players move, doors/tanks animate, chat messages appear, and kill feeds stream in real time.

### Milestone 3 — Playable Core (*"Drop In & Move"*)
- Join teams, select classes via Limbo Menu, spawn into live matches.
- Full, authentic movement: running, sprinting, jumping, strafe-jumping, crouching, proning, leaning, ladders, and swimming with zero rubberbanding.
- Basic combat: firing weapons, switching weapon banks, reloading, taking damage, dying, and respawning.

### Milestone 4 — Full W:ET Gameplay Parity & Modern Effects (*"Play a Full Campaign"*)
- Complete class mechanics: Medic revive/medpacks, Engineer construct/defuse/dynamite/landmines, Field Ops ammo/airstrikes/artillery, Covert Ops disguise/satchel/scoped rifles, Soldier heavy weapons (MG42, Panzerfaust, Mortar, Flamethrower).
- Full animated character models and first-person weapon models with real-time dynamic shadows and surface specular response.
- **Modernized Combat & Environmental Effects:** Dynamic muzzle-flash and explosion lighting, glowing weapon tracers, GPU-driven sparks/embers/debris, soft depth-blended smoke & fireballs (artillery, airstrikes, flamethrower, burning tanks), persistent bullet/scorch decals, and atmospheric rain/snow weather.
- Full spatial 3D audio, announcer callouts, and `vsay` quick-chat menu (`V`).
- Complete HUD: compass, command map, objective tracker, scoreboard, fireteam overlay, voting UI, and end-of-round awards/campaign summary.

### Milestone 5 — Polish, Graphics Presets & Ecosystem (*"v1.0 Release"*)
- Settings UI with live graphics presets (**Ultra**, **Enhanced [Default]**, and **Competitive / Classic**), fine-grained lighting/shadow/post-processing toggles, `etconfig.cfg` import support, crosshair/HUD customization, and favorite servers list.
- Clear compatibility indicators for non-standard server mods.
- Packaged native builds for Linux, Windows, and macOS (Apple Silicon & Intel).
- Optional future track (post-v1.0): Investigate native mod compatibility bridge for legacy binary mods (e.g., Jaymod, Silent, ETPro) on supported platforms.

---

## 6. Experience & Quality Standards

- **Instant Clarity:** Every screen—especially the server browser, limbo menu, and connection error dialogs—must be legible on both 1080p and 4K displays without squinting or manual font hacks.
- **Unmistakable Audio Cues:** Footsteps, distant gunshots, dynamite ticks ("*Dynamite planted!*"), revive syringes, and airstrike sirens must be spatially accurate and immediately distinguishable.
- **Zero-Surprise Error Handling:** If a server is full, uses an unsupported closed-source mod, or has a broken download URL, ETGold explains *why* in plain language and suggests next steps (e.g., *"This server runs the 'etpro' mod, which is not yet supported by ETGold. Filter by 'Compatible' in the server browser to see playable servers."*).
- **Competitive Fairness:** ETGold enforces server-side cheat restrictions (`sv_cheats 0`) and pure-server file validation (`sv_pure 1`) identically to official clients so server communities can welcome ETGold players with full trust.

---

## 7. Success Criteria

ETGold reaches **v1.0 readiness** when:
1. A player can join a populated public **ET:Legacy (`legacy` or `etmain`)** server and play a complete 3-map campaign (e.g., *Oasis* → *Seawall Battery* → *Gold Rush*) from start to finish without crashes, disconnects, or missing gameplay mechanics.
2. Classic maps look unmistakably revitalized out of the box—with dynamic lighting, soft explosions/smoke, upgraded water/weather, and crisp surface depth—while preserving clear enemy silhouettes and offering an instant Classic/Competitive preset.
3. Experienced W:ET players confirm movement, strafe-jumping, leaning, and weapon responsiveness feel indistinguishable from a tuned ET:Legacy client.
4. Frame rates stay smoothly locked (**≥ 144 FPS** on Enhanced default; **≥ 250 FPS** on Competitive/Classic preset on mid-range hardware) with zero noticeable hitches during heavy artillery barrages or map transitions.
5. Setup takes under 2 minutes for anyone who already has W:ET or ET:Legacy installed.

---

## 8. v1.0 Definition of Done — Player-Journey Sign-Off Matrix

Unit tests on isolated domain structs are necessary but **not sufficient** to declare v1.0 readiness. Every user-facing feature and milestone (M5.1–M5.4, gating `#36` and `#45`) must pass the **6-Journey Player Sign-Off Matrix** using a clean, isolated temporary `fs_homepath`:

| # | Player Journey | End-to-End Acceptance Flow | Required Automated & Visual/Audio Evidence |
| :--- | :--- | :--- | :--- |
| **1** | **Cold First Launch** | Clean `fs_homepath` → `etintro.roq` cinematic (skippable, sets `com_introplayed 1`) → Data Wizard & initial Profile/Name onboarding (`ETPlayer`, never silent `"default"`) → Animated 5-stage `et_clouds` Main Menu + `menu_server.wav` at native pitch/tempo + un-squashed 2:1 / 1:1 logo. | Full-plugin headless Bevy App test (`etgold-client`), UI screenshot suite (1280×720, 1920×1080, 2560×1080) asserting aspect ratio & animated backdrop delta, audio energy capture on `Music` and `Ui` buses. |
| **2** | **Offline Map Exploration** | Main Menu → **Explore Map** VFS picker (with levelshots & preset selector) → Load stock/custom map → Full BSP geometry, skybox, lightmaps/shadows, `.sps` ambient speakers, immediate mouselook/WASD freecam, clean Esc menu cursor release. | Full-plugin headless test, automated screenshot asserting non-blank / non-ClearColor frame, audio energy capture on ambient `.sps` speakers. |
| **3** | **Server Discovery & Join** | Main Menu → **Play** (auto-refreshes master list) → Filter/Preview/Favourite → Direct Connect or Join → HTTP `.pk3` autodownload (`cl_wwwDownload`) → `sv_pure 1` checksum pass → Connecting screen with map levelshot. | Live `etlded` matrix (`sv_pure 1` & `0`), E2E GUI client-to-`etlded` smoke test, UI screenshot of Server Browser & Connecting screens. |
| **4** | **Full Match & 3-Map Campaign** | Limbo deploy → All 5 classes, weapons, viewmodels, skeletal characters with BSP lightgrid & Q3 shaders, spatial + looping (`loopSound` / `EV_ALERT_SPEAKER`) audio, GPU VFX & weather, textured decals, scaled HUD, Command Map, Scoreboard, Voting (`F1`/`F2` without preset hijack), Fireteams, `vsay`, Debriefing → Seamless 3-map campaign (*Oasis* → *Seawall Battery* → *Gold Rush*). | Live `etlded` differential physics (< 0.01 units incl. mover contacts), strict `.dm_84` replay audit (zero dropped `EntityEvent` arms), hardened `wiring_gate` (0-producer / 0-reader checks), E2E GUI playtest, final public campaign sign-off (`#36`). |
| **5** | **Options, Profiles & Config Persistence** | Every Options category (ET:Legacy chrome from Main Menu & Esc Menu) initializes from `CvarStore`, mutates live runtime behavior (`r_shadowQuality`, `r_ssao`, `r_bloomIntensity`, `r_antialiasing`, `r_waterQuality`, `r_particleQuality`, `r_scale`, `cg_autoswitch`, `cl_wwwDownload`, `vid_restart`, audio device/mute, invert-Y, HUD/crosshair), persists to `etconfig.cfg`, and survives restart; `etconfig.cfg` import; live multi-profile create/switch/rename/delete; crash recovery. | Full-plugin headless two-way sync & restart test, hardened `wiring_gate` cvar-reader check, UI screenshot suite. |
| **6** | **Demo Record/Playback & Visual Presets** | Record `.dm_84`, replay via Demo Browser (seek/pause/timescale/freecam), switch `Ultra` / `Enhanced` / `Classic` presets live, sustain ≥ 144 FPS (Enhanced) and ≥ 250 FPS (Classic) under 12–32 player combat load. | Classic-preset visual A/B diff against `etl.x86_64`, 32-player combat performance benchmark (p50/p95/p99 FPS), strict `.dm_84` audit. |

### Release Gating Policy

- **Issue Sign-Off Checklist (`.gitea/ISSUE_TEMPLATE/`):** No user-facing issue may be closed until it satisfies (a) full-plugin runtime or integration test coverage, (b) isolated clean-`fs_homepath` automated or manual visual/audio verification, and (c) hardened `wiring_gate` pass.
- **v1.0 Release Gate (`#36` & `#45`):** Final release packaging, signed Windows/macOS/Linux artifacts, and the 3-map public ET:Legacy campaign sign-off (`#36`) are explicitly gated on completion of M5.1–M5.4 (Journeys 1–6 verified end-to-end).
