# Scene Prototyping & Scripted Rendering (agent guide)

How to set up a 3D scene, render it to a PNG and compare renders, written for LLM agents and
humans doing render, lighting or VFX work. All tooling from epic
[#40](https://github.com/krazyjakee/etgold/issues/40) (`scripts/scene.sh`, `--scene`, deterministic
clock, synthetic entities, `--watch` / `--control`, and `dev-hot-reload`) is live below.

> **Maintenance rule:** anyone who changes a capture flag, a capture script, `ab_diff` or the
> scene tooling updates this file in the same change.

## TL;DR: render a scene with `scripts/scene.sh`

```bash
# Render a multi-view A/B scene + labelled contact sheet (auto display or xvfb, isolated homepath)
scripts/scene.sh scenes/examples/oasis_wall.toml --sheet

# Re-run to a second dir and diff against the first
scripts/scene.sh scenes/examples/determinism.toml --out /tmp/det_a
scripts/scene.sh scenes/examples/determinism.toml --out /tmp/det_b --compare /tmp/det_a

# Use a release build or an explicit binary, force xvfb headless mode, or attach --watch
scripts/scene.sh scenes/examples/entities.toml --release --headless --sheet
scripts/scene.sh scenes/examples/oasis_wall.toml --bin /mnt/Rusty/cargo-target/debug/etgold-client --watch
```

`scripts/scene.sh` is the primary entry point for scripted captures. It resolves `ETGOLD_ET_DIR`
(default `~/etlegacy`, checking `etmain/pak0.pk3`), respects `CARGO_TARGET_DIR` and
`cargo metadata`'s `target_directory`, prints the exact binary path and mtime before launching,
always creates an isolated temporary `fs_homepath` (and refuses to run against `~/.etgold`), picks
your active display or wraps with `xvfb-run -a -s "-screen 0 WxHx24"` (with a timing warning), and
enforces a process-group timeout with log-tail reporting on failure.

For a quick one-off still without a scene file, you can still invoke `etgold-client` directly:

```bash
BIN=/mnt/Rusty/cargo-target/debug/etgold-client   # the binary you just built (see "Which binary")
HOMEP=$(mktemp -d)                                 # NEVER the user's ~/.etgold
xvfb-run -a -s '-screen 0 1600x900x24' "$BIN" \
  --et-dir ~/etlegacy --map oasis --width 1600 --height 900 \
  --cam-pos "1234,-560,420" --cam-look "1300,-500,400" \
  --screenshot /tmp/shot.png \
  +set fs_homepath "$HOMEP" +set s_volume 0 +set cg_draw2D 0 +set cg_drawGun 0
```

## Hard rules

1. **Isolated homepath, always.** Pass `+set fs_homepath "$(mktemp -d)"` on every automated
   run. Never read or write the user's default `fs_homepath` (`~/.etgold`).
2. **Which binary.** Plain `cargo build` writes to the configured `target-dir` (on the main dev box
   `~/.cargo/config.toml` sets `/mnt/Rusty/cargo-target`), but `scripts/run_dev.sh` builds into
   `<repo>/target`. Check the path and mtime of the binary you capture with: a stale binary is
   the most common cause of "my change did nothing". `cargo metadata --format-version 1 | jq -r
   .target_directory` gives the real target dir.
3. **No debug code left in the tree.** Other sessions and the user's dev loop rebuild from the
   same checkout at any time. Put temporary shader or debug edits behind a cvar, or revert
   them before you finish.
4. **xvfb is fine for images, not for timing.** Under xvfb the swapchain present is a CPU copy
   (about 14 ms at 640×360, 65 ms at 1080p), so FPS and GPU costs aren't meaningful there.
   Compare CPU spans only (see [Benchmarks](#benchmarks--profiling)).
5. **Coordinates are ET Z-up** everywhere on the CLI and in scripts (`x, y, z`, `+Z` up), the
   same units as `setviewpos` and BSP entity origins. Bevy Y-up appears only inside
   `crates/etgold-client/src/render/coords.rs` (`(x, y, z) -> (x, z, -y)`).
6. **Fixes must be general.** Don't special-case a map to make a capture look right.
7. No copyrighted assets in the repo (`*.pk3`, `*.bsp`, ...). Captures go to `/tmp` or `target/`.

## CLI reference for scripted captures

Most of these flags are **not** listed in `--help`. Source: `parse_launch_args_from` in
`crates/etgold-client/src/main.rs`; capture logic in `crates/etgold-client/src/capture.rs`.

| Flag | Meaning |
|---|---|
| `--et-dir <DIR>` | ET data dir (needs `etmain/pak0.pk3`; locally usually `~/etlegacy`). |
| `--map <NAME>` | Load the map offline (no server). Offline pmove player or free-cam; `misc_gamemodel`s, sky, fog, flares, map-script movers and weather all render. |
| `--preset etgold\|classic` | Visual preset. `classic` turns off all ET Gold enhancements; useful for bisecting. |
| `--width <PX>` / `--height <PX>` | Window size (min 320×240; smaller values are ignored). Forces windowed `r_mode -1`. |
| `--cam-pos "x,y,z"` | Camera eye position (comma-separated, exactly 3 floats, else ignored). Only applied during `--screenshot` / `--benchmark-frames` runs, every frame after offline pmove, so it holds still. |
| `--cam-look "x,y,z"` | Look-at target. Without it the camera faces ET `+X`, slightly down. |
| `--screenshot <PNG>` | Capture once ready, then exit 0. Creates parent dirs. |
| `--screenshot-frames <N>` | Minimum rendered frames after the map is ready (default 16). |
| `--screenshot-delay-secs <S>` | Minimum real seconds after ready (default 0). Use it for things that fade in. |
| `--screenshot-screen <NAME>` | Capture a UI screen with synthetic state: `wizard`, `main`, `browser`, `options`, `explore`, `limbo`, `hud`, `scoreboard`, `esc`, `debrief`. Writes `<png>.meta.json` automatically. |
| `--screenshot-meta <JSON>` | Write layout metadata JSON for any capture. |
| `--scene <FILE.toml>` | Batch render every `[[shot]]` × `[shot.variants]` from a TOML scene file in one launch (groups shots by map for one map load per map, writes PNGs + `manifest.json` + `manifest.tsv`, then exits). Implies `com_ignorecrash 1` and free-cam viewer mode. Invalid files fail before startup with exit code 2. |
| `--scene-out <DIR>` | Override the scene file's `out` directory (default: `target/scenes/<file-stem>` when neither `out` nor `--scene-out` is set). |
| `--watch` | Keep the client running after the initial `--scene` batch finishes, poll the scene file (and referenced `.cfg`/`.etgfx` files) every ~200 ms, re-render on edits (reloading the BSP only when the map or a load-time cvar changed), write `<out>/last.json`, and accept line commands on **stdin** with single-line JSON replies on **stdout**. Requires `--scene`. Implies `com_ignorecrash 1` and idle frame capping (~25 FPS). |
| `--control <PATH>` | Opt-in local Unix domain socket (`0o600`, Unix only, implies `--watch`) accepting the same line-based control commands and returning one JSON line per command. Never binds TCP/network ports and has no default path. Requires `--scene`. |
| `--time-ms <MS>` | Deterministic capture timestamp (`0..=86400000`). Alone, freezes presentation time at `<MS>` (`dt = 0`). Combined with `--fixed-step-ms`, sets `start_ms`. Overrides `[time]` in `--scene`. |
| `--fixed-step-ms <MS>` | Advance presentation time by exact `<MS>` per frame (`1..=1000`) after render pipelines settle. Overrides `[time]` in `--scene`. |
| `--seed <N>` | Deterministic unsigned 64-bit RNG seed for `bevy_hanabi` particles, atmosphere gusts, and procedural VFX. Overrides `[time] seed` in `--scene`. |
| `--options-tab <TAB>` | Options page to open (for example `visual_lab`) for UI captures. |
| `--update-dialog open\|download` | Scripted update dialog for UI captures. |
| `--preview-scripted-entities` / `--no-…` | Offline previews of server-scripted props (default on when offline). |
| `--benchmark-frames <N>` / `--benchmark-out <JSON>` | Frame-time benchmark, then exit; logs a `Benchmark phase breakdown`. |
| `--connect <ADDR>` / `+connect` | Live server. `--screenshot` then waits for the first active snapshot too. |
| `+<cmd> args…` | Console lines run at startup (`+set cvar value`, `+exec file.cfg`, `+devmap oasis`). |

When a capture is ready: the BSP is loaded (and the first live snapshot has arrived when
connecting), at least `--screenshot-frames` frames have rendered, render pipelines have been
idle for 8 frames, and the delay has passed. If pipelines never go idle, it captures anyway
after `max(1800, frames + 600)` frames and logs `render pipelines still compiling; capturing
screenshot anyway`. Screenshot and benchmark runs set `com_ignorecrash 1`, so a crash prompt never
blocks them. An unknown `--flag` before any `+cmd` exits with code 2.

### Cvars you'll usually want

- Clean world shots: `+set cg_draw2D 0 +set cg_drawGun 0 +set s_volume 0` (`cg_draw2D 0` also
  hides limbo and join overlays in capture mode).
- Bisect a lighting or material feature: `+set r_exp<Feature> 0`, or `--preset classic` for
  everything at once. Cvar list and meanings: `docs/visual-lab.md`.
- Find a viewpoint: walk or fly the map in a normal session (`--map oasis`) and run
  `scene_shot [name]` in the console to print and copy a ready-to-paste `[[shot]]` TOML block
  (ET Z-up `pos`, `look` 256 units ahead, and current horizontal `fov`), or use
  `ab_diff viewpoints` / `ab_diff surface-view` below to generate views from the BSP.

## Scene runner (`scripts/scene.sh`) & checked-in scenes

```text
scripts/scene.sh SCENE.toml [--out DIR] [--release|--debug|--bin PATH] [--headless|--display]
                 [--watch] [--sheet] [--compare OTHER_OUT_DIR] [--timeout SECS] [-- extra client args]
```

| Flag / Env | Meaning |
|---|---|
| `--out DIR` | Output directory (passed as `--scene-out DIR`; defaults to scene `out` or `target/scenes/<stem>`). |
| `--debug` / `--release` | Cargo profile to build/run (default `--debug`). Respects `CARGO_TARGET_DIR` and `cargo metadata` `target_directory`. |
| `--bin PATH` | Use an existing `etgold-client` binary instead of building; prints canonical path + mtime. |
| `--headless` / `--display` | Force `xvfb-run` or require a real `DISPLAY`/`WAYLAND_DISPLAY` (default: auto-detect real display, else `xvfb-run`). |
| `--watch` | Forward `--watch` to `etgold-client` (disables batch timeout unless `--timeout` is explicitly passed). |
| `--sheet` | Build `<out>/contact_sheet.png` via `ab_diff contact-sheet` from the rendered PNGs. |
| `--compare OTHER_OUT_DIR` | Build a paired manifest and run `ab_diff diff` into `<out>/compare/` (`report.tsv` + diff heatmap sheet). |
| `--timeout SECS` | Per-run process-group timeout in seconds (default `300` or `ETGOLD_SCENE_TIMEOUT`; `0` disables). |
| `ETGOLD_ET_DIR` | ET data dir containing `etmain/pak0.pk3` (default `~/etlegacy`). |
| `ETGOLD_KEEP_HOMEPATH=1` | Keep the isolated temporary `fs_homepath` on exit for inspection. |
| `ETGOLD_SCENE_SEED_HOME` | Optional staging directory copied into the isolated temp `fs_homepath` (e.g. procedural PBR sidecars). |

### Checked-in scenes (`scenes/`)

All checked-in scene files reference stock map names, coordinates, cvars, and synthetic entities only (zero copyrighted assets):

| File | Demonstrates / Covers |
|---|---|
| `scenes/examples/oasis_wall.toml` | Multi-camera poses (`look` + `angles`) and `[shot.variants]` A/B cvar pairs on `oasis`. |
| `scenes/examples/determinism.toml` | `[time]` fixed-step clock (`fixed_step_ms`, `start_ms`, `seed`) on animated `radar` rain and `battery` ocean views. |
| `scenes/examples/entities.toml` | Synthetic `[[entity]]` (`player`, `model`, `effect`, `dlight`) plus scene/per-shot `[weather]` overrides. |
| `scenes/visual_ab/classic_ab.toml` | Classic-preset parity stills across the 6 stock maps (migrated from `capture_classic_ab.sh`). |
| `scenes/visual_ab/visual_lab.toml` | Visual Lab still-view per-feature matrix (`00_off` vs each `r_exp*` feature across `oasis`, `goldrush`, `radar`, `battery`). |
| `scenes/visual_ab/visual_lab_live.toml` | Synthetic-entity Visual Lab dynamic/combat sign-off (lightgrid players, combat debris, flamethrower shadows/flicker, grenade blast, Covert Ops smoke, sky atmosphere — no `etlded`). |
| `scenes/visual_ab/vfx.toml` | Synthetic-entity combat VFX sign-off (wall & floor bullet marks, Covert Ops smoke, Axis/Allies smoke markers — no `etlded`). |
| `scenes/gallery/gallery.toml` | Website gallery 1920×1080 overlooks across the 6 stock maps (migrated from `scripts/gallery/viewpoints.tsv`). |

## Batch captures (`--scene`)

One launch loads each map once, renders every `[[shot]]` × `[shot.variants]`, writes PNGs plus
`manifest.json` and `manifest.tsv`, and exits.

```bash
HOMEP=$(mktemp -d)
xvfb-run -a -s '-screen 0 1280x720x24' "$BIN" \
  --et-dir ~/etlegacy --scene scenes/wall.toml --scene-out /tmp/wall_out \
  +set fs_homepath "$HOMEP"
cargo run -p etgold-client --example ab_diff -- diff /tmp/wall_out/manifest.tsv --out /tmp/wall_diff
```

### Scene file format (ET Z-up coordinates)

Unknown keys are rejected (`deny_unknown_fields`).

```toml
map = "oasis"                  # default map (required unless every [[shot]] sets its own map)
preset = "etgold"              # optional: etgold | classic (CLI --preset wins)
width = 1280                   # optional: 320..=7680 (CLI --width wins)
height = 720                   # optional: 240..=4320 (CLI --height wins)
out = "target/scenes/wall"     # optional output dir (CLI --scene-out wins; default target/scenes/<stem>)
cvars = { cg_draw2D = 0, cg_drawGun = 0, s_volume = 0 }   # applied once before load

[settle]
frames = 16                    # optional: 1..=600 (default 16); still waits for PipelinesIdle (8 frames)
delay_secs = 0.0               # optional: 0.0..=60.0 (default 0.0)

[time]                         # optional deterministic clock & VFX seed (CLI flags win)
frozen_ms = 12000              # pin every renderer/VFX time source here (dt = 0); mutually exclusive with fixed_step_ms
# fixed_step_ms = 16           # or advance exact ms/frame (1..=1000) after pipelines settle
# start_ms = 12000             # optional start timestamp for fixed_step_ms (0..=86400000; default 0)
seed = 7                       # optional u64 RNG seed for particles & procedural VFX

[[shot]]
name = "wall_sun"              # safe identifier (no '/', '\', or '..')
# map = "goldrush"             # optional per-shot map override; shots are grouped by map
pos = [1234, -560, 420]        # required ET Z-up eye position
look = [1300, -500, 400]       # optional ET Z-up look target (mutually exclusive with angles)
# angles = [0, 90, 0]          # optional ET [pitch, yaw, roll] degrees
fov = 90                       # optional horizontal 4:3 FOV (10..=170, matching cg_fov)
cvars = { r_expDirLightgrid = 1 }   # per-shot overrides (restored cleanly before the next shot)

  [shot.variants]              # optional: one PNG per variant from the same pose (sorted by name)
  off = { r_expSoftParticles = 0 }
  on  = { r_expSoftParticles = 1 }
```

### Output layout

- `<out>/<shot>.png` (for shots without variants) or `<out>/<shot>_<variant>.png` (with variants).
- `<out>/manifest.json`: scene metadata, resolution, `map_loads`, effective `time` settings
  (`mode`, `frozen_ms`, `fixed_step_ms`, `start_ms`, `seed`), and per-render entries (`shot`,
  `variant`, `map`, `file`, `pos`, `look`, `angles`, `fov`, `effective_cvars`, `frames`,
  `capture_secs`, `warnings`).
- `<out>/manifest.tsv`: tab-separated `label\tpath_a\tpath_b` ready for `ab_diff diff`. Shots with
  2 variants emit `<shot>\t<v0>\t<v1>` (e.g. `off` vs `on`); shots with 3+ variants pair the first
  variant against each subsequent variant (`<shot>__<v0>_vs_<vi>`); single-variant shots are
  emitted as `#` comments so `ab_diff diff` skips them cleanly.

### Cvar isolation & latched/reload handling

- Top-level `cvars` run once at startup before the first map load.
- Per-shot and per-variant `cvars` are snapshotted and restored between renders so there is zero
  bleed-through across shots or variants.
- Latched renderer cvars (`r_picmip`, `r_mapOverBrightBits`, `r_overBrightBits`, `r_textureMode`,
  `r_ext_max_anisotropy`, `r_textureAnisotropy`) and load-time Visual Lab / preset cvars
  (`r_expMultiScaleNormals`, `r_expPatchSubdivisions`, `r_expPbrSidecars`,
  `r_expWaterTessellation`, `r_expDeluxemaps`, `r_expPom`, `r_visualPreset`) trigger a clean map
  reload when changed mid-session.
- Unreloadable mid-session cvars (`ROM`, `INIT`, display/window `r_mode`/`r_custom*`/`r_fullscreen`,
  `fs_*`, `net_*`, `s_device`, or other `LATCH` cvars) fail fast with a non-zero exit instead of
  silently capturing stale state.

### Camera helper (`scene_shot [name]`)

In-game (free-cam, offline `/map`, live play, or demo playback), run `scene_shot` or
`scene_shot my_view` in the console. It prints a ready-to-paste `[[shot]]` TOML block in ET Z-up
coordinates (`pos`, `look` 256 units ahead, current `fov`) to the console and log, and copies it
to the clipboard.

### Limits

- Max scene file size: 1 MiB.
- Max shots: 256; max variants per shot: 32; max total renders: 512.
- Max cvars per scope: 128; max cvar value length: 1024 bytes.
- Resolution bounds: `320..=7680` × `240..=4320`.
- Time bounds: `frozen_ms` and `start_ms` in `0..=86400000` (24 h); `fixed_step_ms` in `1..=1000`;
  `frozen_ms` and `fixed_step_ms` are mutually exclusive; `start_ms` requires `fixed_step_ms`.
- Synthetic entity bounds (per active shot, top-level + per-shot combined): max `128` total
  `[[entity]]` entries, `63` `player`s, `64` `model`s, `64` `effect`s (max `32` triggers within
  any `1000 ms` window), `16` `dlight`s; path/name max `256` bytes (relative VFS paths, no `..`).
- `fs_homepath`, `fs_basepath`, `fs_game`, `fs_basegame`, and `fs_cdpath` are forbidden in scene
  files (pass isolated paths via CLI flags / `+set`).

## Deterministic captures & seeded VFX

Pass `[time]` in a `--scene` TOML file (or `--time-ms`, `--fixed-step-ms`, `--seed` on the CLI
with either `--screenshot` or `--scene`) to lock renderer animation phase and VFX randomness across
runs. When no capture time option or seed is set, normal play runs untouched on live Bevy clocks.

```bash
# Single reproducible still on an animated view (water, flame flicker, sky, movers)
xvfb-run -a -s '-screen 0 1280x720x24' "$BIN" \
  --et-dir ~/etlegacy --map oasis --width 1280 --height 720 \
  --cam-pos "1234,-560,420" --cam-look "1300,-500,400" \
  --time-ms 12000 --seed 7 --screenshot /tmp/shot_a.png \
  +set fs_homepath "$(mktemp -d)" +set s_volume 0 +set cg_draw2D 0 +set cg_drawGun 0

# Fixed-step capture (steps exact 16 ms/frame after render pipelines go idle)
xvfb-run -a -s '-screen 0 1280x720x24' "$BIN" \
  --et-dir ~/etlegacy --map radar --width 1280 --height 720 \
  --cam-pos "500,200,300" --cam-look "600,200,280" \
  --fixed-step-ms 16 --time-ms 12000 --seed 7 --screenshot-frames 30 \
  --screenshot /tmp/radar_f30.png \
  +set fs_homepath "$(mktemp -d)" +set s_volume 0 +set cg_draw2D 0 +set cg_drawGun 0
```

### How it works

- **Precedence:** CLI `--time-ms`, `--fixed-step-ms`, and `--seed` override `[time]` in `--scene`.
  `--time-ms <ms>` alone selects frozen mode; combined with `--fixed-step-ms <step>` it sets
  `start_ms` (or preserves the scene's `start_ms` if only `--fixed-step-ms` is passed).
- **Per-shot reset & warmup isolation:** In `--scene`, each shot/variant resets `PresentationClock`
  (bumping its reset epoch so stateful envelopes, flare fades, underwater wetness, atmosphere gusts,
  local VFX PRNGs, and Hanabi emitter spawners start identically). In `fixed_step_ms` mode, the
  clock stays paused at `start_ms` (`dt = 0`) during startup, map load, and render pipeline
  compilation; once pipelines have been idle for 8 frames, it resets and steps exact `settle.frames`
  (or `--screenshot-frames`) ticks before capture so cold vs warm shader caches produce the same
  frame index.
- **Reproducibility check (`ab_diff`):** Two consecutive runs of the same scene with `frozen_ms`
  (or `fixed_step_ms` + `seed`) produce MAE ≈ 0 on animated map views (water, `r_expLightFlicker`,
  sky, foliage, movers, weather/particles). For automated assertions, a threshold around
  `MAE <= 0.002` (~0.5 / 255) accommodates GPU floating-point / parallel compute noise.

### Covered time & RNG sources

All presentation time flows through `PresentationClock` (`crates/etgold-client/src/render/clock.rs`),
which synchronizes Bevy `Time`, `Time<Virtual>`, GPU `GlobalsUniform` (`globals.time` /
`globals.delta_time` / `q3_prepass_globals.time`), and `bevy_hanabi`'s `Time<EffectSimulation>` in
`First` after `TimeSystems`:

| Subsystem | Source(s) covered |
|---|---|
| GPU world shaders (`q3_enhanced.wgsl`) | `tcMod` (`scroll`, `scale`, `rotate`, `turb`, `stretch`), `rgbGen`/`alphaGen` waveforms, water ripples/caustics/foam, `remapShader` `timeOffset` (`globals.time`). |
| CPU Q3 materials (`render/material/sync.rs`, `render/shader_remap.rs`) | `animMap` frame selection, CPU `noise` waveforms, remap clock offsets. |
| CPU `deformVertexes` (`render/bsp_loader/deforms.rs`) | `wave`, `move`, `bulge`, and model deforms. |
| Sky & clouds (`q3_sky.wgsl`, `render/sky.rs`, `ui/menu_backdrop.rs`) | GPU cloud scroll/waves (`globals.time`), CPU sky `noise` waves and `animMap`, `et_clouds.wgsl`. |
| Water waves & underwater (`render/visual_lab/water_waves.rs`, `underwater.rs`) | CPU multi-octave water mesh waves (`r_expWaterWaves`), `UnderwaterLensRipple` time & plunge/wetness envelope (reset per shot). |
| Foliage sway (`q3_foliage_sway.wgsl`) | Main-pass and prepass/shadow-pass wind displacement (`globals.time` / `q3_prepass_globals.time`). |
| Lights & flares (`render/visual_lab/lights.rs`, `render/flares.rs`, `render/night.rs`) | `r_expLightFlicker` flame modulation, flare/corona fades (snapped to steady-state visibility when `frozen_ms` has `dt = 0`; reset per shot), night lamp budget timer, Bevy `AutoExposure` (`globals.delta_time`). |
| Map movers & fog (`bridge/world/brushes.rs`, `render/fog.rs`, `render/characters/animate.rs`) | Offline `map_script.rs` `setrotation` / `START_ON` `func_rotating` brush movers, `CS_FOGVARS` transitions, character animation & ragdoll seed. |
| GPU particles & VFX (`vfx/`, `bevy_hanabi`) | `Time<EffectSimulation>`, per-instance `ParticleEffect::prng_seed` (derived from `seed` + stable spatial/spawn keys; preserved across `soft_particles` upgrades), `EffectSpawner::reset` on shot boundary, `vfx/weather` + `vfx/weather/atmosphere.rs` (gust RNG seeded deterministically instead of heap pointer), `vfx/particles`, `vfx/entity_fx.rs`, `vfx/modfx.rs`, `vfx/smoke.rs`, `vfx/lights.rs`, `vfx/decals.rs`, `vfx/fragments.rs`, `bridge/net_loop.rs` VFX routing RNG. |

### Known exceptions & non-frozen clocks

- **Gameplay physics (`etgold-physics` `bg_pmove`) & `Time<Real>`:** Never altered by
  `PresentationClock`. Real wall-clock timing stays active for `--screenshot-delay-secs` /
  `[settle] delay_secs`, `--benchmark-frames`, network protocol / downloads, audio, and UI timers.
- **Live servers (`--connect` / `+connect`):** Server snapshots and `cg.time` remain server-driven;
  deterministic captures of animated entities without a live server use offline `--map` / `--scene`.
- **Rate-based Hanabi emitters in `frozen_ms` mode:** Because `frozen_ms` sets `dt = 0`, continuous
  rate emitters (`SpawnerSettings::rate`, e.g. rain, snow, fire, smoke) emit `0` particles and do
  not advance particle ages while frozen. Use `fixed_step_ms` + `seed` for reproducible particle
  simulation and frame series.
- **GPU compute thread scheduling (`bevy_hanabi`):** Even with identical `prng_seed` and `delta_time`,
  GPU particle init/update shaders allocate free-list slots via parallel `atomicAdd`, so particle
  draw order within a burst can exhibit sub-ULP / small pixel noise across runs or GPUs.
- **`bevy_hanabi::Random` CPU `Pcg32`:** Only sampled by `CpuValue::Uniform` spawner distributions;
  all ETGold spawners use constant `CpuValue::Single` values so it is never drawn.
- **Night `AutoExposure` in `frozen_ms` mode:** With `dt = 0`, Bevy's histogram auto-exposure holds
  its initial exposure rather than adapting over time; use `fixed_step_ms` to capture adapted frames.

## Synthetic scene entities (`[[entity]]` & `[weather]`)

Place players, held weapons, static/prop models, timed `.etgfx` or built-in combat effects, dynamic
point lights, and precipitation overrides directly in a `--scene <file.toml>` file — **no `etlded`
server or `.dm_84` demo needed**. All synthetic records are synthesized in `etgold-cgame` as exact
Protocol 84 configstrings (`CS_PLAYERS`, `CS_MODELS`, `CS_SKINS`, `CS_CHARACTERS`), `EntityState`s,
and `CGameRenderEvent` / `CGameShotEvent` / `CGameVfxEvent` / `CGameDecalEvent` / `CGameLightEvent`
streams and rendered through the exact same `bridge/world`, `render/characters`, `render/weapons`,
and `vfx/` code paths as live play.

Top-level `[[entity]]` entries appear in every shot; per-shot `[[shot.entity]]` entries append to
them for that shot only. Top-level `[weather]` sets a default weather override for the scene;
`[shot.weather]` overrides it for a single shot. All positions and directions are **ET Z-up**.
Unknown keys are rejected (`deny_unknown_fields`).

### `kind = "player"`

Spawns a third-person skeletal character (`ET_PLAYER` on client slots `1..=63`, keeping slot `0`
free for the offline camera) with a synthesized `CS_PLAYERS` configstring, accessories, and held
weapon.

| Key | Required | Default | Valid values / notes |
|---|---|---|---|
| `kind` | yes | — | `"player"` |
| `pos` | yes | — | `[x, y, z]` finite ET Z-up origin |
| `team` | no | `"allies"` | `"axis"` (`"red"`), `"allies"` (`"allied"`, `"blue"`), `"spectator"` (`"spec"`) |
| `class` | no | `"soldier"` | `"soldier"`, `"medic"`, `"engineer"` (`"eng"`), `"fieldops"` (`"fops"`, `"lieutenant"`), `"covertops"` (`"cvops"`, `"covops"`) |
| `weapon` | no | class/team primary | Weapon name (case-insensitive, `-`/`_` interchangeable, optional `wp_` prefix): `mp40`, `thompson`, `luger`, `colt`, `silenced_luger`, `silenced_colt`, `akimbo_luger`, `akimbo_colt`, `akimbo_silenced_luger`, `akimbo_silenced_colt`, `flamethrower`, `panzerfaust`, `mobile_mg42` (`mg42`), `mobile_mg42_set`, `mortar`, `mortar_set`, `kar98` (`k43`), `k43_scoped`, `garand`, `garand_scoped`, `sten`, `fg42`, `fg42_scoped`, `gpg40`, `m7`, `grenade_launcher` (`grenade`), `grenade_pineapple`, `dynamite`, `satchel`, `satchel_det`, `landmine`, `pliers`, `medkit`, `medsyring` (`syringe`), `ammo`, `adrenaline`, `smoke_grenade` (`smoke_bomb`), `smoke_marker`, `binoculars`, `knife`, `none` |
| `angles` | no | `[0, 0, 0]` | `[pitch, yaw, roll]` degrees in ET Z-up space |
| `legs` | no | stance idle | Animation clip name, movetype (`idle`, `idlecr`, `walk`, `run`, `back`, `prone`, ...), event alias (`firing`, `reload`, `death`), or numeric index `0..512` |
| `torso` | no | stance idle | Same resolution rules as `legs` |
| `firing` | no | `false` | Sets `EF_FIRING`; firearms emit muzzle flash + `flashModel` + muzzle dlight + brass via `CGameShotEvent`; `flamethrower` emits continuous flame stream + dynamic light via `vfx/entity_fx` |
| `rank` | no | `0` | `0..=10` (selects 3D military rank badge accessory) |
| `crouch` | no | `false` | Sets `EF_CROUCHING` (mutually exclusive with `prone`) |
| `prone` | no | `false` | Sets `EF_PRONE` (mutually exclusive with `crouch`) |
| `dead` | no | `false` | Sets `EF_DEAD` |
| `name` | no | `"SyntheticN"` | Display name placed in `CS_PLAYERS` (no `\`, `"`, `;`, or control chars) |
| `character` | no | stock `.char` | Optional custom VFS `.char` path (installed into `CS_CHARACTERS`) |

**Animation fallback:** `legs` and `torso` are resolved against the character's loaded `.char` /
`wolfanim.cfg` + `animscript` (`etgold-models`). An unknown clip name or out-of-range index logs a
warning, appends an entry to `manifest.json` `warnings`, and falls back cleanly to the character's
idle animation without failing the capture.

### `kind = "model"`

Spawns a static/prop model (`ET_GAMEMODEL` with synthesized `CS_MODELS` and optional `CS_SKINS`).
Missing models degrade gracefully to the red-and-black `ERROR` marker (#27) and record a warning in
`manifest.json`.

| Key | Required | Default | Valid values / notes |
|---|---|---|---|
| `kind` | yes | — | `"model"` |
| `model` | yes | — | Relative VFS path (`.md3`, `.mdc`, `.mds`, etc., max 256 bytes, no `..`) |
| `pos` | yes | — | `[x, y, z]` finite ET Z-up origin |
| `angles` | no | `[0, 0, 0]` | `[pitch, yaw, roll]` degrees |
| `scale` | no | `1.0` | Uniform scale multiplier (`0.01..=100.0`) |
| `skin` | no | none | Optional relative VFS `.skin` path (missing skins warn and use default shader) |

### `kind = "effect"`

Fires a loaded `.etgfx` effect block or a built-in W:ET combat effect/event once the scene clock
reaches `at_ms`. When a loaded `.etgfx` effect matches `etgfx` (case-insensitive) and
`cg_modEffects 1`, it takes precedence over built-in names. Unknown names log a warning, record
into `manifest.json` `warnings`, and skip cleanly without failing the scene.

| Key | Required | Default | Valid values / notes |
|---|---|---|---|
| `kind` | yes | — | `"effect"` |
| `etgfx` | yes | — | Loaded `.etgfx` effect block name or built-in name below (alias: `name`) |
| `pos` | yes | — | `[x, y, z]` finite ET Z-up origin |
| `at_ms` | no | `0` | Trigger timestamp in ms on `PresentationClock` (`0..=86400000`) |
| `dir` | no | `[0, 0, 1]` | Non-zero ET Z-up normal / emission direction (normalized automatically) |
| `scale` | no | `1.0` | Effect power / size multiplier (`0.05..=10.0`) |
| `radius` | no | effect default | Optional explicit radius in world units (`1.0..=512.0`, used by smoke & explosions) |

**Built-in effect names** (`-` and `_` interchangeable, case-insensitive):

- **Explosions** (fireball + embers + blast scorch decal + combat light): `explosion_grenade`
  (`grenade`, `explosion`), `explosion_landmine` (`landmine`), `explosion_rocket` (`panzerfaust`,
  `rocket`), `explosion_satchel` (`satchel`), `explosion_dynamite` (`dynamite`), `explosion_mortar`
  (`mortar`, `artillery`), `explosion_airstrike` (`airstrike`).
- **Tactical & ambient smoke:** `smoke_grenade` (`smoke_bomb`, `covert_smoke` — continuous
  occluding Covert Ops `ActiveSmokePlume`), `smoke_marker_axis` (`smoke_marker` — continuous red
  airstrike canister), `smoke_marker_allies` (continuous blue canister), `smoke_puff` (`smoke` —
  non-occluding grey puff).
- **Impacts, fire & combat FX:** `bullet_impact` (`bullet`, `impact` — BSP surface-traced sparks +
  bullet hole), `sparks` (`electric_sparks`), `debris` (`rubble`), `flame` (`flame_stream`,
  `fire`), `blood` (`blood_impact`), `gibs` (`gib`), `water_splash` (`splash`), `brass`
  (`shell_casing`), `health_pickup`, `ammo_pickup`.

> **Tip for explosions, flame, smoke, and weather:** Combine `[[entity]]` with `[time] fixed_step_ms
> = 16` + `seed = 7` and enough `[settle] frames` so particles and continuous plumes advance
> deterministically past `at_ms` before capture.

### `kind = "dlight"`

Injects a persistent dynamic point light through the live `CGameRenderEvent::ScriptedLight` path
(up to `16` per shot, matching `MAX_SCRIPTED_DLIGHTS`).

| Key | Required | Default | Valid values / notes |
|---|---|---|---|
| `kind` | yes | — | `"dlight"` |
| `pos` | yes | — | `[x, y, z]` finite ET Z-up origin |
| `color` | yes | — | `[r, g, b]` linear RGB (finite, clamped to `0.0..=1.0`) |
| `radius` | yes | — | Cutoff radius in Quake units (`1.0..=4096.0`) |
| `intensity` | no | `1.0` | Brightness multiplier (`0.01..=20.0`) |

### `[weather]`

Overrides the loaded map's BSP `atmosphere` and `.etgfx` atmosphere for the whole scene (`[weather]`)
or a single shot (`[shot.weather]`).

| Key | Required | Default | Valid values / notes |
|---|---|---|---|
| `kind` | yes | — | `"rain"`, `"snow"`, or `"none"` (`"off"`, `"clear"`) |
| `intensity` | no | `1.0` (`0.0` for `none`) | Precipitation density multiplier (`0.0..=2.0`) |

### Worked example (combat vignette without a server)

```toml
map = "oasis"
preset = "etgold"
width = 1280
height = 720
cvars = { cg_draw2D = 0, cg_drawGun = 0, s_volume = 0 }

[settle]
frames = 30

[time]
fixed_step_ms = 16
start_ms = 0
seed = 7

[weather]
kind = "rain"
intensity = 0.8

[[entity]]
kind = "player"
team = "axis"
class = "soldier"
weapon = "flamethrower"
pos = [1250, -520, 384]
angles = [0, 180, 0]
legs = "idle"
torso = "firing"
firing = true
rank = 4

[[entity]]
kind = "player"
team = "allies"
class = "medic"
weapon = "thompson"
pos = [1150, -500, 384]
angles = [0, 0, 0]
legs = "idlecr"
crouch = true
firing = true

[[entity]]
kind = "model"
model = "models/mapobjects/tanks_sd/jagdpanther.md3"
pos = [1320, -480, 384]
angles = [0, 90, 0]
scale = 1.0

[[entity]]
kind = "effect"
etgfx = "explosion_grenade"
pos = [1210, -540, 390]
at_ms = 240

[[entity]]
kind = "effect"
etgfx = "smoke_grenade"
pos = [1180, -450, 384]
at_ms = 0

[[entity]]
kind = "dlight"
pos = [1210, -540, 420]
color = [1.0, 0.6, 0.2]
radius = 320

[[shot]]
name = "courtyard_combat"
pos = [1040, -640, 450]
look = [1210, -510, 410]
fov = 90

  [shot.variants]
  off = { r_expSoftParticles = 0 }
  on  = { r_expSoftParticles = 1 }
```

## Watch mode & control channel (`--watch` / `--control`)

Keep a single ETGold process running across edits so you pay startup, VFS mount, BSP load, and
shader/pipeline warm-up **once** instead of on every capture.

```bash
HOMEP=$(mktemp -d)
CTRL_DIR=$(mktemp -d)
xvfb-run -a -s '-screen 0 1280x720x24' "$BIN" \
  --et-dir ~/etlegacy --scene /tmp/iter.toml --scene-out /tmp/iter_out \
  --watch --control "$CTRL_DIR/etgold.sock" \
  +set fs_homepath "$HOMEP"
```

### How hot-reload works

- **File polling (~200 ms):** Watches the active `--scene` `.toml` file plus any `.cfg` or `.etgfx`
  files referenced by startup `+exec`, scene cvars, or synthetic `[[entity]]` effects (using mtime +
  FNV-1a content hash so rapid same-length saves on coarse-timestamp filesystems are still caught).
- **Smart diffing (no needless BSP reloads):**
  - Editing only cameras (`pos`, `look`, `angles`, `fov`), live cvars, `[time]`, `[[entity]]`, or
    `[weather]` applies changes in place and re-captures **without reloading the BSP** (`map_reloaded: false`).
  - Changing the map or a load-time / latched renderer cvar triggers a clean BSP reload (`map_reloaded: true`).
- **Crash-safe on broken edits:** If a saved `.toml` file has a syntax, validation, or unsupported-cvar
  error, ETGold logs a warning, **keeps the last good scene on screen** (never panics or exits),
  and writes `<out>/last.json` with an incremented `generation`, `"ok": false`, and `"error"`.
- **Idle CPU cap:** While waiting for edits or control commands, `--watch` caps its idle loop (~25 FPS)
  so headless / `xvfb-run` sessions do not spin a CPU core at 100%.

### Completion marker (`<out>/last.json`)

After every completed batch, ad-hoc `shot`, or failed reload, ETGold atomically writes
`<out>/last.json` (via sibling temp file + rename) with a monotonically increasing `generation`:

```json
{
  "generation": 2,
  "ok": true,
  "map_reloaded": false,
  "files": [
    "/tmp/iter_out/wall_sun_off.png",
    "/tmp/iter_out/wall_sun_on.png"
  ],
  "error": null
}
```

On a broken scene edit, `generation` still increments and `"error"` holds the readable reason while
the previously rendered PNGs and live view remain intact:

```json
{
  "generation": 3,
  "ok": false,
  "map_reloaded": false,
  "files": [],
  "error": "TOML parse error: expected `=`"
}
```

### Control channel command reference

When `--watch` is active, ETGold reads newline-delimited commands in **strict FIFO order** from
**stdin** (replied on **stdout**; logs go to **stderr**) and optionally from the local Unix domain
socket passed to `--control <path>` (`0o600`, opt-in only, never TCP/network, unlinked on exit).
Reaching EOF on stdin stops reading stdin cleanly without terminating `--watch` unless `quit` was
sent, and all queued commands before `quit` finish in order before exit.

Every non-empty command is tokenized with the engine's `CmdArgs::tokenize` and returns **exactly one
JSON line**:

| Command | Behavior | JSON reply |
|---|---|---|
| `shot <name> [variant]` | Captures to `<out>/<name>[_<variant>].png` (using the matching shot/variant's cvars/entities if defined in the scene, or the current live view if ad-hoc or camera-overridden), waits for settle + PNG write, updates `last.json`. | `{"ok":true,"path":"<out>/<file>.png","generation":N}` |
| `cam <x> <y> <z> <lx> <ly> <lz> [fov]` | Moves the camera in **ET Z-up** coordinates (`pos`, `look`, optional horizontal 4:3 `fov` in `10..=170`). | `{"ok":true}` |
| `cam angles <pitch> <yaw> <roll> [fov]` | Rotates the camera in **ET Z-up** Euler degrees (`[pitch, yaw, roll]`, optional `fov`), keeping the current eye position. | `{"ok":true}` |
| `set <cvar> <value>` (or any console command) | Routes directly through the in-game `CommandRegistry` / `CvarStore` (`set`, `reset`, `toggle`, `exec`, `r_gamma`, `map`, `vid_restart`, ...). | `{"ok":true}` or `{"ok":true,"output":"..."}` or `{"ok":false,"error":"..."}` |
| `reload` | Immediately re-parses and re-renders the current scene file (skipping BSP reload if map/load-time cvars are unchanged). | `{"ok":true,"generation":N,"map_reloaded":false,"files":[...]}` |
| `scene <path>` | Switches to a new `.toml` scene file (reloading the BSP only if the map changed) and renders its shot queue. | `{"ok":true,"generation":N,"map_reloaded":true,"files":[...]}` |
| `quit` | Flushes the reply line and exits cleanly with status 0. | `{"ok":true}` |

Invalid arguments or console errors always return `{"ok":false,"error":"<message>"}` (plus
`"generation":N` when `last.json` was bumped).

### Piped stdin one-liner

```bash
HOMEP=$(mktemp -d)
printf 'cam 0 0 200 100 0 200\nshot test\nquit\n' | \
  xvfb-run -a -s '-screen 0 1280x720x24' "$BIN" \
    --et-dir ~/etlegacy --scene /tmp/iter.toml --scene-out /tmp/iter_out --watch \
    +set fs_homepath "$HOMEP"
# stdout:
# {"ok":true}
# {"ok":true,"path":"/tmp/iter_out/test.png","generation":2}
# {"ok":true}
```

### Agent iteration loop (edit → wait for `generation` → read PNG)

```bash
HOMEP=$(mktemp -d)
OUT=/tmp/iter_out
CTRL_DIR=$(mktemp -d)
SOCK="$CTRL_DIR/ctrl.sock"

# 1. Start the persistent watch session in the background
xvfb-run -a -s '-screen 0 1280x720x24' "$BIN" \
  --et-dir ~/etlegacy --scene /tmp/iter.toml --scene-out "$OUT" \
  --watch --control "$SOCK" \
  +set fs_homepath "$HOMEP" 2>/tmp/etgold_watch.log &
WATCH_PID=$!

# 2. Wait for initial generation 1
until [ -f "$OUT/last.json" ] && [ "$(jq -r .generation "$OUT/last.json")" -ge 1 ]; do
  sleep 0.2
done

# 3. Edit /tmp/iter.toml (camera, cvars, [time], [[entity]], [weather]), then wait for generation > PREV
PREV=$(jq -r .generation "$OUT/last.json")
# ... edit /tmp/iter.toml ...
until [ "$(jq -r .generation "$OUT/last.json")" -gt "$PREV" ]; do
  sleep 0.1
done
jq . "$OUT/last.json"       # check .ok == true and inspect .files[] (or .error on broken TOML)

# 4. Or drive ad-hoc camera / cvar tweaks directly over the local Unix socket
printf 'set r_expSoftParticles 0\ncam 1234 -560 420 1300 -500 400 90\nshot check_off\n' \
  | socat - UNIX-CONNECT:"$SOCK"

# 5. Shut down cleanly when done
printf 'quit\n' | socat - UNIX-CONNECT:"$SOCK"
wait "$WATCH_PID"
```

## Comparing renders: `ab_diff`

Headless helper, `crates/etgold-client/examples/ab_diff.rs`
(`cargo run -p etgold-client --example ab_diff -- <subcommand>`):

| Subcommand | Use |
|---|---|
| `viewpoints [--maps a,b] [--per-map N]` | TSV of good views (intermission camera + team spawns) from stock BSPs. |
| `surface-view --map M --match water --label L [--underwater]` | One view looking at the largest surface matching a shader name. |
| `diff MANIFEST --out DIR [--label-rows]` | Manifest rows `label  imgA  imgB` → `report.tsv` (MAE, RMSE, PSNR, luma ratio, flip checks) + contact sheet with a 4× diff heatmap. |
| `contact-sheet OUT.png LABEL=PATH…` | Grid of labelled images. |
| `assert-not-blank PNG` / `assert-diff A B [--min-mae]` | Quick pass or fail checks. |

For reproducible comparisons of animated content (water, flame flicker, sky scroll, movers,
particles), lock the clock and seed via `[time]` or `--time-ms` / `--fixed-step-ms` / `--seed` (see
[Deterministic captures & seeded VFX](#deterministic-captures--seeded-vfx)).

## Existing capture scripts

All need a display (or `xvfb-run`) and a GPU, are **manual (not CI)**, and use temp homepaths.
Read the header of each script for its env vars before running it.

| Script | Status / What it does | Needs a server |
|---|---|---|
| `scripts/scene.sh` | **Primary runner** for any `scenes/*.toml` (display/xvfb, isolated homepath, binary/mtime check, `--watch`, `--sheet`, `--compare`) | no |
| `scripts/visual_ab/capture_classic_ab.sh` | **Thin wrapper** over `scripts/scene.sh` + `scenes/visual_ab/classic_ab.toml` (plus optional `etl.x86_64` diff) | no |
| `scripts/visual_ab/capture_visual_lab.sh` | **Thin wrapper** over `scripts/scene.sh` + `scenes/visual_ab/visual_lab.toml` (stages CC0 PBR sidecars + runs `ab_diff diff`) | no |
| `scripts/visual_ab/capture_visual_lab_live.sh` | **Thin wrapper** over `scripts/scene.sh` + `scenes/visual_ab/visual_lab_live.toml` (superseded live `etlded` capture via synthetic entities) | no |
| `scripts/visual_ab/capture_vfx.sh` | **Thin wrapper** over `scripts/scene.sh` + `scenes/visual_ab/vfx.toml` (superseded live `etlded` capture via synthetic entities) | no |
| `scripts/gallery/capture_gallery.sh` | **Thin wrapper** over `scripts/scene.sh` + `scenes/gallery/gallery.toml` (plus optional `etl.x86_64` reference & WebP/`gallery.json` build) | no |
| `scripts/visual_ab/capture_ui_and_maps.sh` | UI screen captures (`--screenshot-screen`) + map stills | no |
| `scripts/e2e_playtest.sh` | True network end-to-end playtest against live `etlded` with screenshots | **yes** |
| `scripts/bench_32p.sh` | 32-player benchmark from a demo or live bots | demo or bots |

Known environment limits on the main dev box: the local `etlded` + Omni-Bot setup segfaults in
`ETInterface::AddBot` (live-bot modes don't work), there are no local `.dm_84` demos, and a client
left connecting to a dead server spins uncapped. Kill it; don't leave it running.

## Benchmarks & profiling

`--benchmark-frames 500 --map <map> --width 640 --height 360` under `xvfb-run`, with an
isolated homepath, gives CPU phase means. For per-system spans, build with
`--features bevy/trace_chrome` in a separate profile and set `TRACE_CHROME=<file>`. A traced
binary always writes a trace, so set `TRACE_CHROME=/dev/null` for screenshot runs. `perf` isn't
available on the main dev box (`perf_event_paranoid = 4`).

## Fast iteration builds

Two opt-in Cargo features on `etgold-client` shorten the **edit → see** loop for render work.
**Both are OFF by default and must never be enabled in release builds or CI.**

| Feature | What it does |
|---|---|
| `dev-hot-reload` | Polls `crates/etgold-client/assets/shaders/*.wgsl` (all 13 client shaders) every ~200 ms and updates `Assets<Shader>` under the same stable UUID handles without rebuilding or restarting. Also re-composes `q3_foliage_sway.wgsl` whenever either `q3_foliage_sway.wgsl` or `q3_enhanced.wgsl` changes. If an edit fails WESL/naga compilation, Bevy logs the error and ETGold automatically restores the last known good shader so rendering continues without panicking. Default/release builds keep all shaders embedded via `include_str!` with zero filesystem I/O. |
| `dev-fast-link` | Enables `bevy/dynamic_linking` (`libbevy_dylib`) so incremental edits to `etgold-client` skip statically re-linking Bevy. Dev builds only — do not combine with `--release`. |

### Commands

```bash
# Live WGSL/WESL shader hot reload (edits to crates/etgold-client/assets/shaders/*.wgsl apply live)
./scripts/run_dev.sh --hot-reload --map oasis

# Combine shader hot reload with dynamic Bevy linking for fast Rust + shader iteration
./scripts/run_dev.sh --hot-reload --fast-link --map oasis

# Equivalent direct Cargo commands (writes to Cargo's configured target-dir)
cargo build -p etgold-client --features dev-hot-reload
cargo build -p etgold-client --features dev-hot-reload,dev-fast-link
```

Override the watched shader directory (for example in a separate git worktree) with
`ETGOLD_SHADER_DIR=/path/to/assets/shaders`.

### Fast linkers (`mold` / `lld`)

On Linux, pairing a fast linker with `dev-fast-link` cuts link time significantly. Add one of
the following to `~/.cargo/config.toml` (never commit machine-local linker settings to the repo)
or pass `RUSTFLAGS` per command:

```toml
# ~/.cargo/config.toml (Linux x86_64)
[target.x86_64-unknown-linux-gnu]
linker = "clang"
rustflags = ["-C", "link-arg=-fuse-ld=mold"]   # or -fuse-ld=lld (matches CI)
```

### Measuring incremental rebuild time locally

Incremental rebuild times vary by machine, CPU, storage, and linker (`ld` vs `lld` vs `mold`).
To measure a one-line change in `render/` on your box before deciding whether to keep
`dev-fast-link` enabled in your local loop:

```bash
# Baseline incremental link (default static Bevy + your configured linker)
cargo build -p etgold-client
touch crates/etgold-client/src/render/sky.rs
time cargo build -p etgold-client

# Dynamic Bevy link (`dev-fast-link`, first build compiles libbevy_dylib once)
RUSTFLAGS="-C link-arg=-fuse-ld=mold" cargo build -p etgold-client --features dev-fast-link
touch crates/etgold-client/src/render/sky.rs
time RUSTFLAGS="-C link-arg=-fuse-ld=mold" cargo build -p etgold-client --features dev-fast-link
```

### Which binary each command produces

| How you built | Target directory | Binary path |
|---|---|---|
| `cargo build -p etgold-client [...]` | `$(cargo metadata --format-version 1 \| jq -r .target_directory)` (e.g. `/mnt/Rusty/cargo-target` on the main dev box) | `<target_directory>/debug/etgold-client` |
| `./scripts/run_dev.sh [...]` | `${CARGO_TARGET_DIR:-<repo>/target}` (printed as `==> Target dir:` / `==> Binary:` on launch and in `--dry-run`) | `<TARGET_DIR>/debug/etgold-client` (`release/etgold-client` with `--release`) |

Always verify the path and mtime of the binary before running scripted captures so you never
capture against a stale build.
