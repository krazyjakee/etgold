# Changelog

All notable changes to **ETGold** are documented in this file.
Format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and Semantic Versioning.

## [Unreleased]

### Added

- Server mod content (#26): `.etgfx` shader-style scripts in a server pk3 add particle effects, event bindings (pickups, explosions, gibs, blood) with stock-effect suppression, and map weather overrides. ET:Legacy ignores them, and `cg_modEffects 0` turns them off.
- `etgold-modkit` and `mods/`: build mod packs (GLB to MD3, textures, shaders, versioned pk3) in CI. The first pack, `mods/xmas` (`zz_etgold_xmas`), is the Christmas theme as a server pk3 that ET:Legacy clients see too.
- A camera-facing "ERROR" marker on models that fail to load (`r_showMissingModels`).
- QUIC map downloads between ETGold clients and `etgold-ded` servers, on the game's UDP port (`etgold-quicdl`; `sv_quicDownload`, `cl_quicDownload`, default on). Downloads are congestion-controlled, encrypted, resumable and checked against the server's pak checksums, and run at link speed instead of a few hundred KB/s. If QUIC fails, the client falls back to the server's other download methods.

### Changed

- Models always try `.md3` before `.mdc`, matching ET:Legacy, so a pk3's `.md3` overrides a stock `.mdc`.
- `etgold-ded` UDP map downloads are much faster. The server used to send one 1 KiB block per frame (about 20 KiB/s at `sv_fps 20`). It now keeps up to 48 blocks in flight, as ET:Legacy does, which allows about 1 MiB/s per client at low ping. The new `sv_dlRate` cvar caps the total (KB/s shared by all downloaders, default `10240`, `0` = unlimited). Clients get no snapshots while a UDP download runs.

### Fixed

- Iron Valley props no longer hide enemies or catch bullets in midair. Collision hulls that wrapped see-through props in one solid box (tank traps, railings, ladders, lattice masts, X-braces, supply stands, chairs, tables, carts) now block only movement. Thin solid hulls on the visible beams, rails and legs stop shots and line of sight. Prop GLBs can mark movement-only hulls with `col_clip_*`, and `common/clip` brushes now compile as player clip (`CONTENTS_PLAYERCLIP`) instead of solid. The prop validator rejects solid hulls that are more than 35% air.

### Removed

- The built-in client Christmas mode (`cg_seasonal`, the `etgold_season` server key, embedded Santa hat and props). Servers install `zz_etgold_xmas` instead.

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
