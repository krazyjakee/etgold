# AGENTS.md

## Project

ETGold is a Rust (edition 2024, MSRV 1.97.1) + Bevy 0.20 client and dedicated server for Wolfenstein: Enemy Territory (Protocol 84: ET 2.60b / ET:Legacy and ETGold Native). Never commit copyrighted game assets (`*.pk3`, `*.bsp`, `*.md3`, `*.mdm`, `*.mdx`, `*.dm_84`, `etkey`, `etconfig.cfg`).

## Source Control & Issues

- `origin` is GitHub (`https://github.com/krazyjakee/etgold.git`). Use `gh` for issues/PRs.
- Use conventional commits (`feat(net):`, `fix(render):`, etc.) referencing issue numbers (`#N`).

## Testing & Validation Policy

- **Do NOT run tests, `cargo clippy`, `cargo fmt --check`, or validation scripts locally unless explicitly requested.**
- Leave automated checks and test suites to CI (`.github/workflows/ci.yml`).
- When working in batches or closing out issues, do not run local test/validation loops—between releases, testing is manual by a human. Reserve full test suite runs for right before a release (or when explicitly requested).
- If a local run *is* explicitly requested, use an isolated temporary `fs_homepath` (never read/write the user's default `fs_homepath`).

## Map & Scene Capture Dev Loop

- Prefer a single running `etgold-client` instance for visual inspection and multi-state map captures rather than relaunching per shot: start once with `scripts/scene.sh <scene.toml> --control /tmp/etgold.sock` (uses an isolated temp `fs_homepath` and keeps `--watch` active), then drive it via `scripts/scene_ctl.py --sock /tmp/etgold.sock`.
- Use `state list` to discover inline brush targets (`targetname`/`scriptname`/`*N`) and escort scenario shots on the loaded map, `cam <x y z> <lx ly lz>` / `cam pos <x y z> <p y r>` / `cam cutscene <axis|allies> <secs>` to place the camera, `state <brush|train|avalanche|storm|fog|fire|countdown|span|pickup|winner|cutscene|weather|reset> ...` to toggle event objects live, and `shot <name>` to capture without map reloads.
- For repeatable multi-state batches/contact sheets in one pass, put `[state]` / `[shot.state]` (and `[[shot.state.brush]]`) in a `--scene` TOML file (see `scenes/examples/norddal_states.toml`) and run `scripts/scene.sh <scene.toml> --sheet`.

## Architecture & Hard Rules

- **Only `etgold-client*` crates (`etgold-client`, `etgold-client-lib`, `etgold-client-capture`) may depend on `bevy`.** All 13 domain crates (`etgold-cvar`, `etgold-vfs`, `etgold-bsp`, `etgold-models`, `etgold-shader`, `etgold-net`, `etgold-physics`, `etgold-cgame`, `etgold-update`, `etgold-mirror-pack`, `etgold-modkit`, `etgold-server`, `etgold-quicdl`) must remain Bevy-free.
- **Coordinate space:** Keep networking, BSP, physics, and cgame strictly in **id Tech 3 Z-up** (`glam::Vec3`). Convert to Bevy Y-up only at the render/audio boundary via `crates/etgold-client/src/render/coords.rs` (`(x, y, z) -> (x, z, -y)`).
- **Wire & physics fidelity:** `etgold-net` must stay bit-exact with ET:Legacy `msg.c`/`files.c` (Huffman, netfields, XOR scrambling, `sv_pure` checksums). `etgold-physics` is an exact `f32` `bg_pmove` port—never substitute a generic physics engine. Preserve the `ClientEngineApi` / `CGameModule` boundary in `crates/etgold-cgame/src/engine_api.rs`.
- **Client stack:** `etgold-client` uses `bevy_egui` (menus/windows/console), `bevy_ui` (HUD/backdrop overlays), `bevy_hanabi` (particles), and `bevy_seedling` (audio; Bevy default audio disabled).
- **Robustness & style:** Untrusted server/community assets and packets must never panic or OOM; degrade gracefully on missing assets. Log with `tracing` (no `println!`). Every `unsafe` block needs a `// SAFETY:` comment. Follow `rustfmt.toml` (`max_width = 100`).

## Releases

Tagged `v*` releases (matching workspace `Cargo.toml` version) publish via `.github/workflows/release.yml` with fail-closed macOS/Windows signing (`docs/release-signing.md`).
