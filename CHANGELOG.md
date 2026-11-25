# Changelog

All notable changes to **ETGold** are documented in this file.
Format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and Semantic Versioning.

## [0.1.0] — Pre-v1.0 Release Candidate

### Added
- **Seamless First-Run Onboarding:** Branded multi-step in-app setup with official Wolfenstein: Enemy Territory EULA acceptance, automatic SHA-256-verified download of `pak0.pk3`, `pak1.pk3`, and `pak2.pk3`, auto-detection of existing Steam/GOG/Flatpak/ET:Legacy/W:ET installs, `etkey` identity import, and initial player profile creation.
- **Protocol 84 Networking & Server Browser:** Full UDP OOB, netchan, Huffman codec, delta snapshot compression, master server browser with filters/favourites/compatibility badges, HTTP/UDP autodownload, and `sv_pure 1` validation.
- **Layered PK3 VFS & BSP / Model / Shader Pipeline:** IBSP v47 map parser, Bezier patches, lightgrid, `.md3`/`.mdm`/`.mdx` skeletal character models, `.weap` tables, and Q3 shader evaluation with hybrid PBR + BSP lightmap rendering.
- **Modern Graphics & Visual Presets:** Live **Ultra**, **Enhanced** (default), and **Classic / Competitive** visual presets, dynamic shadows and combat lights, `bevy_hanabi` GPU particles, weather, textured decals, RoQ cinematics (`etintro.roq`), and animated `et_clouds` backdrop.
- **Exact Movement Physics & Gameplay Parity:** Pure-Rust `bg_pmove` movement prediction, all 5 W:ET classes, Limbo Menu, Command Map, HUD, Compass, Scoreboard, Fireteams, Voting (`F1`/`F2`), `vsay` quick-chat, Debriefing, and `.dm_84` demo recording/playback.
- **Spatial Audio & Localization:** `bevy_seedling` spatial 3D audio, `.sps` ambient map speakers, UI/menu audio, and live `cl_lang` gettext `.po` localization.
- **Desktop Polish & Packaging:** ETGold brand icon set (SVG/PNG/ICO/ICNS), runtime window icon, Wayland `app_id`, dark startup backdrop, Windows installer & hidden console subsystem, styled notarized macOS DMG, Linux `.desktop` / AppStream / `et://` URI handler integration, CLI `--help`/`--version`, crash logs, and opt-in update check.
