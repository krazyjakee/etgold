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
