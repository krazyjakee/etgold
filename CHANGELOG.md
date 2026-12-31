# Changelog

All notable changes to **ETGold** are documented in this file.
Format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and Semantic Versioning.

## [0.3.9]

### Added

- Choose “Match monitor” in Display settings or set `r_maxfps -1` to cap gameplay at the active monitor’s refresh rate, including fractional rates. VSync takes precedence when enabled (#277).

### Changed

- On Norddal, the bridge demolition objective ends once the last coach clears the west bridgehead. Allied players and bots must then keep the train out of the tunnel until time runs out. Hosts should update `norddal.pk3` on the server and download mirror (#264).
- Friendly markers now stand out on the command map and compass. Spectators still see faction colors (#264).

### Fixed

- Restored walking and running animations in Native matches, including on clients using stock assets with Legacy animation IDs (#273).
- The Bazooka now uses the Panzerfaust model in first person when the Bazooka model is missing (#273).
- Kick votes now target the selected player by slot, so duplicate, colored or numeric names no longer confuse the vote (#81).

## [0.3.8]

### Changed

- Smoothed vehicle steering and made the driver’s view follow turns while preserving free look and independent turret aim (#206).
- Staged Norddal’s bridge demolition and downhill avalanche effects. Dublon Island’s tunnels now collapse in sections with impact dust and debris sounds (#56, #228).

### Fixed

- Regraded the south causeway shoulders on Dublon Island, aligned the gatehouse guns with their firing slits, and moved both large boat drivers to the stern wheels (#228).
- Helped bots leave Norddal’s spawn shelters and limited the work they spend searching for detours (#227).
- Separated passenger weapon controls and cleared lingering zoom when boarding a vehicle (#288).
- Restored running animations for other grounded Native players and used matching item models when held weapon models are missing (#273, #275).
- Restored vote previews for maps that are inactive or haven’t been downloaded yet (#193).
- Hid the macOS system pointer while the game captures the mouse (#289).

## [0.3.7]

### Added

- Added hull-fitted hydrodynamic boat wakes and spray VFX on watercraft, with fuller crests on Enhanced and Ultra settings (#228, #284).
- Placed a blasting plunger on the Norddal avalanche lookout desk (#279, #283).
- Added live map loading progress reporting as scenery models and textures stream in (#278, #284).

### Changed

- Reduced client input latency by pacing frames after render extraction and lowering macOS swapchain queue depth (#277).
- Accelerated large-map loading and repeat loads by preparing terrain and scenery off-thread, persisting embedded model/terrain textures and prop impostors to disk cache, and releasing the macOS loading screen once visible Metal pipelines settle (#276, #278, #284).
- Broad performance pass across rendering, UI, physics, navigation, and servers: zero-egui gameplay HUD path, cached weapon rigs and selected vehicle LODs, pooled combat VFX, in-place GPU texture updates, faster terrain/OBB collisions, precomputed PVS, and lazy line-of-sight checks (#276, #284).
- Versioned future HD texture pack download URLs by digest while keeping the existing pack link intact, and clarified error messages when a download size does not match.

### Fixed

- Reserved snapshot bandwidth for unacknowledged entity updates to eliminate movement jitter and rubber-banding at higher ping on large maps (#272).
- Kept distant running players animated on lower quality tiers and fell back to matching held weapon assets when a variant model is missing (#273, #275, #283).
- Improved bot objective play: Allied bots now press the Norddal train along the rails, and bots keep forest detours while prioritizing dropped objective recovery (#274, #280, #283).
- Carried mounted guns cleanly through Norddal’s train exit runout and cleared overview fog during the exit cutscene (#281, #283).

## [0.3.6]

### Fixed

- On hosted Native matches, engineers on either team can build contested objectives such as Railgun’s Depot Yard MG nest and command post. Once one team starts building, the other must wait for construction to decay or the finished structure to be destroyed (#227).
- Construction flags, supplies, collision and mounted guns now follow the same build and destruction state. The server sends flags and their supports on the same update schedule, including for distant players (#227).

## [0.3.5]

### Changed

- The server browser reuses sort keys for live and cached entries. Native servers now find the two nearest available bots for an objective in a single pass (#269).
- The modkit reuses package indexes when loading terrain and shares collision code between map compilation paths (#269).

### Fixed

- Native objective matches now respect the time limit set in the map’s arena file (#193).

## [0.3.4]

### Changed

- On Native servers, bots answering “Cover Me” or “Follow Me” now follow the player as they move. Fireteams spread out when their leader stops and hold their positions while the leader looks around (#158).
- The modkit now writes world packs as `<name>.pk3`. Server admins should move older versioned copies of those maps out of the game directory. Classic mod packs keep their version suffix (#140).

### Fixed

- Bot engineers keep approaching a damaged vehicle until they can reach its hull for repairs (#158).
- Giving a fireteam the “Follow Me” order no longer recruits an extra bot from outside the fireteam (#158).

## [0.3.3]

### Added

- Team HQ now calls out objectives on Native maps and highlights them on the minimap. World packs can define scenarios and HQ announcements (#57, #191).

### Changed

- Rebuilt Dublon Island’s harbour and boats, improved routes across the island and cleared first-person driver views in boats and enclosed cabs (#228).
- Reduced work per frame in rendering and audio, streamlined server snapshots and limited how much pathfinding bots do at once (#139, #227).
- Offline play now defaults to `g_fixedphysics 0`. ETJump movement follows the 3.7.1 rules for rapid jumps and standing up from prone.

### Fixed

- Restored Legacy hit sounds and stopped sustained vehicle sounds from feeding back through reverb (#125, #191).
- Kept fixed props such as the Oasis pump bases visible during construction and destruction in hosted Classic matches.
- Kept the loading screen opaque until the map is ready and allowed players to quit at every step of first-run setup (#320).

## [0.3.2]

### Added

- **Norddal:** Added the winter Ofoten Line railway `.egw` map and train escort / telegraph scenario, including articulated steam locomotive and coaches, ice cave, avalanche/blizzard event, ambient valley audio, and HQ radio briefings (#264).
- **Large-Map HUD & Levelshots:** Unified large maps on Iron Valley’s capture bar, objective badges, compass guidance, and classic framed black-and-white levelshots, with TrenchBroom overrides for labels, priority, and badge visibility (#165, #228, #264).
- **Preemptive VRAM Check & Graceful GPU Error Shutdown:** Added discrete-GPU free-VRAM probing at startup (warning when VRAM is tight and exiting cleanly with a dialog when critically low) and a custom `RenderErrorHandler` that writes a crash report, preserves `profile.pid` for Safe Mode, drains `ExtractSchedule` cleanly, and displays a native error dialog on `OutOfMemory` / `DeviceLost` errors.
- **HUD & Server Gameplay:** Added live vote tally panel with input hints, friendly vehicle crew names at the crosshair and seat roster, centered zoomable/pannable held command map with medic markers (#186), and per-team class/weapon caps on 128-slot worlds (#51).

### Changed

- Norddal announces the current team objective on spawn and when it changes. A light wind crosses the valley, and the frozen river is slippery.
- Norddal’s avalanche rolls down the slope with a radio warning, nearby cracking ice and a quieter rumble in the distance. Snow and fog build and clear gradually, and the blizzard lasts five minutes with the night sky fading into snow at the horizon.
- Usable objects share a hand prompt. On Norddal, Allies can send orders from the northern hut and connect the lower bridge office in either order, run the dispatch to beat the signal, or reverse an unguarded train; Axis can cut the link at the office.
- Norddal squads capture the ticket hall faster together. West fort and the east bridgehead let reinforcements join the office fight, and Allies can leave a lit south camp until Axis contest it.
- Dublon Island’s comms tunnel starts dry (the sluice now floods only the generator hall), demolition targets are marked with distinct wrecks, and Iron Valley and Dublon Town feature distinct homes, storefronts, and interior/roadside set dressing (#228).
- Included Dublon Island (`dublonisland_v1.pk3`) alongside Iron Valley and Norddal in release mod-pack builds.

### Fixed

- Raised the first-person driver views on Dublon Island to clear the gunboat wheelhouse, troop launch ramp, Amtrac hatch and dinghy’s bow passenger.
- Norddal bots follow doorways around ticket counters and take the stairs to the lower bridge office; bots recover from stalled EGW approaches, stop pitch bobbing/stale aim snaps, request health/ammo once per shortage, and route medics around walls before reviving (#227, #264).
- Engineer bots complete dynamite actions reliably and no longer oscillate at the edge of the blast radius when defusing (#202, #222, #228).
- Norddal’s train carries resting packs, grenades, dynamite, and wounded riders with their coach, smooths distant/mounted views without stalling on mounted seats, and moves badges/compass markers smoothly with the middle coach (#264).
- Surface micro-detail follows moving models through turns, first-person movement/animation resets cleanly on respawn, leaning rifles stay clear of walls (#260), airstrike marker smoke stays contained at solid walls (#259), and shoreline rock foam is softened (#196).
- Footsteps and nearby sounds reverberate again in caves and bunkers, including on low-end systems (#125).
- Players can stand on both broken halves of Dublon Island’s Kuchua Causeway and its side walls, Dublon spawn exits and later forward-flag command-map slots work reliably, and Norddal shows capture progress, contested zones, avalanche warnings, and local prompts even with the compass hidden (#228, #264).

## [0.3.1]

### Added

- Start a listen server from the client's Host Game menu.
- Install the Linux client from Debian or RPM packages (#56).

### Changed

- The client defaults to fullscreen. Menus switch controls with the active input device, and you can scroll the scoreboard while holding Tab.
- Bots follow map scripts and waypoint routes, move more smoothly, and recover from obstacles on Iron Valley and Dublon Island (#227, #228).
- Reduced terrain and foliage rendering work on Iron Valley and improved texture streaming (#139).

### Fixed

- Repaired Dublon Island tunnels, bridges, and terrain, and improved the ocean horizon (#228).
- Preserved distant uniform colours in haze (#12) and fixed lamp flares showing through smoke.
- Fixed reliable command desynchronisation, characters remaining upright after death, and binocular view getting stuck when switching weapons.

## [0.3.0]

### Added

- **Built-In Bot AI with Classic Omni-Bot Parity (`etgold-nav`):** Enabled ETGold's native `BotRuntime` on Classic `qagame` maps with `bot_engine` (`auto | native | omnibot`) arbitration, a mod-agnostic `qagame` World Observer and trigger bus, Bevy-free IBSP v47 navmesh baking (`etgold-nav`) with `navcache` auto-baking, Omni-Bot `.way` / `_goals.gm` loading and `etgold-modkit import-omnibot`, full MapGoal taxonomy/roles/weighted `ROUTE` flanking, 1:1 five-class skill and world-traversal parity, 0–6 difficulty & 0–4 moveskill curves, multi-stage `.script` / `.bot.toml` v2 / sandboxed `.gm` progression, full Omni-Bot console/RCON authoring commands, and a live 3D bot debug & authoring overlay (`bdbg`).
- **Community Mod Compatibility:** Added support for **ETJump**, **No Quarter**, **ETPro**, **Jaymod**, **silEnT**, and **N!tmod** with version-aware `GameDialect` / `WireLayout` numbering, server commands and configstrings, mod `.weap` rigs/sounds and item tables, `PERS_HITS` hit confirmation, per-mod GUID persistence, intermission mapvote UI, `compat_report` diagnostics, PunkBuster connection gating/OOB routing, and the `etgold-bridge32` worker crate.
- **Speed-of-Sound Distant Audio & EGW World Upgrades:** Added BSP line-of-sight-gated speed-of-sound delayed distant combat/world audio on Classic and Native servers, `SkyOceanMaterial` horizon shading, isolated live-server `.egwsky` 3D skybox vistas, recapturable forward capture flags, `road_mask` navmesh tagging, brush ladders, and watercraft buoyancy settling.
- **Complete Client UI Localization (`i18n`):** Added plural-form helpers, wired all remaining menus, HUD, overlays, limbo, scoreboard, settings, and prompts to `i18n`, and synchronized `de`, `es`, `fr`, and `pl` catalogs across all 1,102 active keys.

### Changed

- **Modernized W:ET Menus & Options:** Refreshed the UI with authentic W:ET styling (sage-olive CTAs, crimson danger buttons, player identity card, Quick Rejoin strip, slim 2-row server browser toolbar with unified Server Inspector, consolidated 6-section Options with live search and Quake color swatches, unified HD/PBR pack UI, and redesigned in-game Esc menu).
- **Downloads & Diagnostics:** Batched FastDL map downloads and surfaced detected mod/version info in Server Info plus `dm84_audit` wire-profile auto-detection.

### Fixed

- **Mod Wire Tables, Weapons & Smoke Grenades:** Restored W:ET smoke grenade size, occlusion, and timing parity (#212); fixed Jaymod 2.2.0 wire tables, pre-2.81 ET:Legacy bullet events, ETJump custom events, and No Quarter model/sound index offsets, weapon fire delays, hitsound fallbacks, and Limbo weapon previews.

## [0.2.3]

### Security

- **Community `.pk3`, Map & Server Hardening:** Locked `etgold-ded` `qagame` extraction to official `etmain`/`legacy` archives, blocked map-script cvar takeover and unsafe file writes, restricted `exec` to local/stock `.cfg` files, hardened `systeminfo`/`sv_cvar`/ffmpeg/update-feed/download-path validation, and added ZIP64 bomb guards plus strict memory/recursion budgets across BSP, EGW collision grids, shaders, models, and audio loaders.

### Added

- **Iron Valley Interiors & Foliage:** Added story-driven interior dressing across enterable buildings with 42 newly authored props, upgraded tree/bush/hedgerow foliage geometry with double-sided canopy shading, added sweeping SpotLights to volumetric lighthouse beams, and gave barn straw bales an original straw texture.
- **WebP / BCn HD Assets & VFX:** Added WebP texture loading with full BCn PBR/streaming compression and 2K hero vehicle/prop atlases, data-driven multi-layer explosion profiles with sorted volumetric fire/smoke, W:ET-accurate flamethrower pilot/stream/audio, bloody stump gibs, and thermal shimmer.
- **Gameplay & Demos:** Enabled driving enemy vehicles, extended artillery range on large worlds, and added Native 128-player (`.egw`) demo support in `DemoReader` and `DemoPlayback`.

### Changed

- **128-Player Server & Client Performance:** Optimized 128-player server ticks, flat-CSR spatial grids, early-exit opaque LOS rays, delta encoding, and parallel snapshot TX; defaulted `sv_maxRate` to `0` (unlimited); and sped up client startup, map loading, Low-tier SDR rendering, and workspace builds.
- **Rendering & Lighting:** Refined EGW terrain shading, GLB ORM reflectance, stock-shader impostor albedo baking, low-angle sun shadow softness, interior lamp pool falloff, and bunker AO.

### Fixed

- **Bots, Audio & Networking:** Overhauled bot vehicle pathing, bridge routing, water avoidance, and bailout logic; prevented Freeverb feedback howling in enclosed areas; matched ET:Legacy `SVC_Info` keys with default `sv_master2`; and fixed `SVF_SINGLECLIENT` bits.
- **VFX, UI & World Polish:** Fixed z-fighting/clipping in Iron Valley props and interiors, anchored first-person tracers to the live viewmodel muzzle, calibrated Covert Ops/airstrike marker smoke, respected `cg_draw2D 0` in spectator HUD, suppressed startup intro during `+democlip`, and restored quick-chat fallback outside fireteams.

## [0.2.2]

### Added

- **Dedicated Server XP Save & Bot Parity:** Added built-in XP save with 24-hour disconnect expiry in `etgold-ded`, unified Classic and Native bot config/commands/serverinfo parity, implemented Omni-Bot syscalls, preserved `map_restart` baselines, and bundled Iron Valley in server Docker images.
- **VFX & Assets:** Added realistic gunfire water splashes and underwater explosions, a zero-mean mipmapped detail atlas with 1K procedural PBR and color-locked HD/PBR pipeline, palette-matched CC0 1.0 PBR textures across maps with upgraded Iron Valley buildings, and the Forma-authored `field_generator` prop placed across Iron Valley.

### Changed

- **macOS Metal, Low-End & VFX Performance:** Implemented physical 3D render scaling (`r_scale`), cut Metal Mid-tier draw-call and pass overhead (4096u opaque world cells, skipping unrequested early-Z `DepthPrepass` and night `AutoExposure` histogram compute passes), eliminated Classic mode-switch stalls, reduced low-end frame cost on large `.egw` worlds and in Classic, and vectorized `SnowDriftModifier` GPU particle updates.

### Fixed

- **Networking & Prediction:** Prevented false "Connection Interrupted" warnings and antiwarp clock lag, froze gameplay cleanly while connection-interrupted with automatic timeout to the main menu, and preserved sub-tick local player interpolation under `pmove_fixed 1`.
- **Rendering, Startup & Vehicles:** Recomputed camera target extents on `r_scale` transitions to prevent depth/color attachment mismatches, preserved first-run hardware auto-configuration after the onboarding wizard, staggered front-end pipeline warmup and deferred it during the setup wizard, aligned mounted tank MG tracers and Churchill barrel muzzle, and fixed mipmapped detail atlas construction and Linux meminfo gating.

## [0.2.1]

### Added

- Published `etgold-ded` dedicated server release archives (binary compiled on Ubuntu 24.04 for glibc compatibility inside `etlegacy/server:v2.86.2` and `debian:trixie-slim`) and GHCR container images (`etgold-server:latest` defaults to the ET:Legacy-expanded image).

### Changed

- Renamed the Iron Valley showcase map stem from `iron_valley` to `ironvalley`.

### Fixed

- **macOS launch crash (AMFI Code=-413):** Removed the restricted `keychain-access-groups` entitlement (and unused App Sandbox `com.apple.security.network.client` key) from `dist/macos/Release.entitlements` so direct-download signed `ETGold.app` bundles launch cleanly without a provisioning profile, and added a fail-closed AMFI verification + `--version` launch smoke check to `dist/sign-macos.sh`.
- Supported `EXEC_INSERT` config ordering and raised the command queue cap in `etgold-server` and `etgold-cgame`.

## [0.2.0]

### Added

- **ETGold Dedicated Server (`etgold-ded`) & Native Mode:** Pure-Rust Protocol 84 dedicated server supporting classic W:ET / ET:Legacy clients and ETGold Native mode (up to 128 players, LOS carry-forward interest management, sparse antilag, server-side cheat detection, demo clips, admin tools, player fingerprinting, RCON/CLI ops, and ETGold capability handshake with server browser badges).
- **Native Gameplay & Autonomous Bot AI:** Territory, Frontline, and Conquest modes, declarative objective chaining, carryables, doors, explosives, triggers, MG42 emplacements, cabinets, weapon drops/swaps, shove (`+activate`), XP/rank/stats progression, full fireteam management with rally/forward spawns, post-match map voting, and standalone Native Bot AI (`ENAV1` tiled navmesh baker, all 5 W:ET classes, squad/fireteam coordination, multi-crew vehicle AI, and strategic objective director).
- **ETGold Worlds (`.egw`), Drivable Vehicles & Iron Valley:** New `.egw` large-world format (heightfield terrain, CDLOD/HLOD streaming, chunked GPU grass, scaled 3D skybox vistas, water surfaces, lighting probes, inline brush models, and TrenchBroom `ETGold.fgd`), data-driven multi-crew drivable vehicles (`.vehicle.toml` weapons, suspension physics, watercraft/amphibious physics, seated riders, layered engine audio, and dramatic wrecks), and the **Iron Valley** 128-player showcase world with 17 strongpoints and Blender-authored props and vehicles.
- **QUIC Map Downloads (`etgold-quicdl`):** Congestion-controlled, encrypted, resumable pak downloads between ETGold clients and `etgold-ded` on the game's UDP port (`sv_quicDownload`, `cl_quicDownload`, default on), verified against server pak checksums with automatic fallback to other download methods.
- **Mod Kit & Server Mod Content:** `etgold-modkit` pack and world builder (GLB-to-MD3, textures, shaders, `.etgfx`, `.egw`, versioned `.pk3`), `.etgfx` server particle effects/event bindings/weather overrides (`cg_modEffects`), optional GLB static-prop overrides beside MD3s, `r_showMissingModels` "ERROR" billboard markers, and the first server mod pack `mods/xmas` (`zz_etgold_xmas`, visible to ET:Legacy clients too).
- **Lighting, VFX & Audio Upgrades:** Load-time BSP deluxemaps for directional diffuse and GGX specular, HDR Sky IBL with interior probes, night-lighting realism, distance-based HD texture mip streaming with Toksvig AA and triplanar close-up micro-detail, volumetric Battery lighthouse beams, shoreline swash/breaker foam, realistic sun disc/shafts, foliage wind sway, Unity Labs CC0 flipbook smoke/explosions/flames, directional gibs, ragdoll wounded throws, realistic snowfall and water splashes, distant gunfire/explosion/engine audio, nearby 3D voice chat, environmental reverb, and subtle SFX pitch variation.
- **UI & Controls:** Radial quick-message wheel, Modern / Classic control schemes in the first-run wizard, modern crosshair presets with live preview, ET:Legacy skill rating (`sra`/`sr`/`imsr`), one-click map voting, territory HUD/Limbo/scoreboard/debriefing integration, and passive hardware capability detection with a 2012 minimum-spec GPU gate.

### Changed

- Simplified graphics presets to **ET Gold**, **Classic**, and **Custom** with automatic hardware tuning, and allowed the HD texture pack to load on pure servers.
- Held the loading screen until map chunks settle before fading in, and matched original W:ET / ET:Legacy player gib behavior and angled incoming artillery.
- Models always try `.md3` before `.mdc`, matching ET:Legacy, so a pk3's `.md3` overrides a stock `.mdc`.
- `etgold-ded` UDP map downloads now keep up to 48 blocks in flight (~1 MiB/s per client at low ping instead of ~20 KiB/s), capped by `sv_dlRate` (KB/s shared across downloaders, default `10240`, `0` = unlimited).

### Fixed

- Iron Valley props no longer hide enemies or catch bullets in midair: open/see-through props use movement-only `col_clip_*` hulls with thin solid hulls on visible geometry, `common/clip` compiles as `CONTENTS_PLAYERCLIP`, and the prop validator rejects solid hulls that are more than 35% air.
- Stabilized downed `VIEWLOCK_MEDIC` camera and lock hysteresis (#178), eliminated spectator vehicle camera jitter and viewmodel mouse sway, enabled spectator noclip, and hid followed driver weapons.
- Fixed shadowed character/vehicle washout and grazing sun specular/fog, 1-frame EGW grass chunk origin flash, rain ripple tile artifacts, clampmap mip bleed, BSP forward-Z fog, night lamp scattering, and Oasis underwater view.
- Fixed legacy Windows-1252 text decoding, stale entity event replay on snapshot re-entry, `.egw` map rotation detection, scoped hitscan, smoke grenades, vehicle passenger/horn/cabinet/water edge cases, and Native bot/Omni-Bot slot isolation on Classic maps.

### Removed

- The built-in client Christmas mode (`cg_seasonal`, the `etgold_season` server key, and embedded Santa hat and props). Servers install `zz_etgold_xmas` instead.

## [0.1.5]

### Added

- Submerged underwater visual effects, refractive water rendering, and muffled underwater audio.
- Upgraded crosshairs with HD VFS reconstruction, GPU SDF rendering, and diagonal hitmarkers, plus GPU SDF scope/binocular optics and fixed filter-blend masks.
- Smooth crouch, prone, and sub-tick stair/slope viewheight transitions.
- Quarantined server autodownloads under `<fs_homepath>/<mod>/dlcache/` (ET:Legacy 2.77+ parity), per-map `.pk3` scoping, and base menu/audio/font/locale/intro isolation from game mods.

### Changed

- Switched optional HD textures (`z_etgold_hd_v1.pk3`) and the default community map mirror (`cl_mirrorURLs`) to `mirror.etgold.app`, and moved the HD Textures panel to the bottom of Graphics settings.
- Replaced global mission indicators with enhanced minimap objective guidance, toned down rain streaks and splashes, and refined options panel, titlebar, and controller tab styling.
- Moved upstream repository and release publishing to GitHub.

### Removed

- Removed the built-in IRC client and main-menu IRC button.

### Fixed

- Attenuated additive fog toward black, handled additive-base blend overlays, disabled procedural caustics, and gated `DISTANCE_FOG` shader imports.
- Dispatched authoritative server-only player events, routed `EV_BULLET` and `EV_PLAYER_HIT` hit sounds, smoothed mounted tank/vehicle rider camera motion, oriented landmines upright, and widened trajectory/snapshot timestamp deltas to `i64`.
- Fixed stale server browser row caching, cross-mod recent server persistence, map vote row highlighting and layout, fixed-grid Join Match card widths (#377), fireteam overhead indicator zoom alignment, and Quake color code parsing in mod list entries.

## [0.1.4]

### Added

- CRT monitor post-process shader option in Visual Lab.
- `path` console command to inspect active VFS search paths and layer order.

### Changed

- Redesigned the intermission debriefing screen to match the original W:ET / ET:Legacy 4-panel layout (Scoreboard, Awards, Stats, Map Vote) with levelshots, map history bars, and fixed footer.
- Centered and simplified the wounded reinforce HUD prompt.
- Significantly improved rendering performance with bindless `Q3EnhancedMaterial`, coalesced static world and gamemodel batches, merged inline shadow casters, reduced lightgrid churn, tuned SSAO normal prepass, and frame-phase telemetry.

### Fixed

- Enforced VFS layer precedence for Splatterladder HD textures and preserved shader-alias VFS decode keys for UI icons.
- Matched original W:ET VFX and audio for knife melee hits, `func_explosive` breakables, `ET_BEAM_2` beams, mortar effects, sparks, and lightweight events.
- Fixed long-uptime tick interpolation precision, fog-cleared skies, and `polygonOffset` depth bias.
- Fixed Limbo/connection window bevels, centered modal sizing and backgrounds, `con_drawnotify` gating, and routing of live console notify lines to the bottom-middle HUD chat feed.

## [0.1.3]

### Added

- Guided team, class, and weapon join flow when entering live multiplayer matches.

### Changed

- Aligned main menus, dialogs, Limbo and Loading dossier screens, scoreboard, and backdrop styling with the original Wolfenstein: Enemy Territory / ET:Legacy look.

### Fixed

- Consolidated `.weap` script parsing and fixed weapon bank cycling, no-ammo switch sounds, rifle grenade and akimbo/landmine ammo handling, and deployed viewmodels.
- Fixed crosshair cover/names, cursor hints, reticles, mortar impact tracker, cabinet stock, capture flags, mover animations, mounted guns, and flamethrower audio/VFX.
- Fixed `TeamRestrictions` default limits, `SkyPortal` non-finite fog sanitization, `r_antialiasing` preset default alignment, and headless window message initialization.

## [0.1.2]

### Added

- Optional Splatterladder HD textures in first-run setup, with install, enable, disable, and remove controls under Graphics.
- Opt-in Visual Lab controls for variable refresh rate pacing, object motion vectors, and smoother sub-frame animation.

### Changed

- Improved combat particles, decals, dynamic lighting, and weather effects.
- Improved HUD scaling, input hints, command map and compass readability, and the loading screen.
- Reduced CPU and GPU work during gameplay and map loading.

### Fixed

- Restored cross-platform builds by correcting model tag rotation normalization.
- Corrected tank gun and spectator weapon rendering, model lighting, mine flags, and streetlamp coronas.
- Improved recent-server persistence, local weapon audio, and scroll-wheel jump handling.
- Hardened server cvar handling, packet and asset parsing, PK3 checksums, and updater downloads.

## [0.1.1]

Package builds stopped at a model rotation compile error before publication.

## [0.1.0] — Pre-v1.0 Release Candidate

### Added
- **First-Run Onboarding:** Multi-step in-app setup with official Wolfenstein: Enemy Territory EULA acceptance, automatic SHA-256-verified download of `pak0.pk3`, `pak1.pk3`, and `pak2.pk3`, auto-detection of existing Steam/GOG/Flatpak/ET:Legacy/W:ET installs, `etkey` identity import, and initial player profile creation.
- **Protocol 84 Networking & Server Browser:** Full UDP OOB, netchan, Huffman codec, delta snapshot compression, master server browser with filters/favourites/compatibility badges, HTTP/UDP autodownload, and `sv_pure 1` validation.
- **Layered PK3 VFS & BSP / Model / Shader Pipeline:** IBSP v47 map parser, Bezier patches, lightgrid, `.md3`/`.mdm`/`.mdx` skeletal character models, `.weap` tables, and Q3 shader evaluation with hybrid PBR + BSP lightmap rendering.
- **Graphics & Visual Presets:** Live **Ultra**, **Enhanced** (default), and **Classic / Competitive** visual presets, dynamic shadows and combat lights, `bevy_hanabi` GPU particles, weather, textured decals, RoQ cinematics (`etintro.roq`), and animated `et_clouds` backdrop.
- **Exact Movement Physics & Gameplay Parity:** Pure-Rust `bg_pmove` movement prediction, all 5 W:ET classes, Limbo Menu, Command Map, HUD, Compass, Scoreboard, Fireteams, Voting (`F1`/`F2`), `vsay` quick-chat, Debriefing, and `.dm_84` demo recording/playback.
- **Spatial Audio & Localization:** `bevy_seedling` spatial 3D audio, `.sps` ambient map speakers, UI/menu audio, and live `cl_lang` gettext `.po` localization.
- **Desktop Polish & Packaging:** ETGold brand icon set (SVG/PNG/ICO/ICNS), runtime window icon, Wayland `app_id`, dark startup backdrop, Windows installer & hidden console subsystem, styled notarized macOS DMG, Linux `.desktop` / AppStream / `et://` URI handler integration, CLI `--help`/`--version`, crash logs, and opt-in update check.
