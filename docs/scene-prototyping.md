# Scene Prototyping & Scripted Rendering (agent guide)

How to set up a 3D scene, render it to a PNG and compare renders, written for LLM agents and
humans doing render, lighting or VFX work. It covers what **works today** and the **planned**
tooling tracked in epic [#40](https://github.com/krazyjakee/etgold/issues/40).

> **Maintenance rule:** anyone who changes a capture flag, a capture script, `ab_diff` or the
> scene tooling updates this file in the same change. When a planned item lands, move it from
> [Planned](#planned-tooling-epic-40) to the relevant "today" section with its real syntax.

## TL;DR: one still of a map view

```bash
BIN=/mnt/Rusty/cargo-target/debug/etgold-client   # the binary you just built (see "Which binary")
HOMEP=$(mktemp -d)                                 # NEVER the user's ~/.etgold
xvfb-run -a -s '-screen 0 1600x900x24' "$BIN" \
  --et-dir ~/etlegacy --map oasis --width 1600 --height 900 \
  --cam-pos "1234,-560,420" --cam-look "1300,-500,400" \
  --screenshot /tmp/shot.png \
  +set fs_homepath "$HOMEP" +set s_volume 0 +set cg_draw2D 0 +set cg_drawGun 0
```

The client loads the map offline (no server), holds the camera at the given pose, waits for
pipelines to settle, writes the PNG and exits. A debug build takes about 40 s per shot, almost
all of it startup and map load. Batch shots where you can (see the planned `--scene`, #41).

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
- Find a viewpoint: walk or fly the map in a normal session (`--map oasis`), or use
  `ab_diff viewpoints` / `ab_diff surface-view` below to generate one from the BSP.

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

**Animated content isn't reproducible yet:** each run starts at a different clock phase, so
flicker, particles, water and sky scroll differ between two captures of the same view. Compare
static content only, or many captures statistically, until #42 lands.

## Existing capture scripts

All need a display (or `xvfb-run`) and a GPU, are **manual (not CI)**, and use temp homepaths.
Read the header of each script for its env vars before running it.

| Script | What it does | Needs a server |
|---|---|---|
| `scripts/visual_ab/capture_classic_ab.sh` | ET Gold vs `etl.x86_64` from the same viewpoints TSV | no |
| `scripts/visual_ab/capture_ui_and_maps.sh` | UI screens + map stills | no |
| `scripts/visual_ab/capture_visual_lab.sh` | Per Visual Lab feature on/off stills, contact sheets, `summary.tsv` | no |
| `scripts/visual_ab/capture_visual_lab_live.sh` | Feature on/off with player models, fire, smoke, grenades, sky | **yes** (`etlded`, `devmap`) |
| `scripts/visual_ab/capture_vfx.sh` | Bullet holes, smoke grenade cloud | **yes** |
| `scripts/gallery/capture_gallery.sh` | Website gallery (`viewpoints.tsv`) | no |
| `scripts/e2e_playtest.sh` | Network end-to-end playtest with screenshots | **yes** |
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

## Planned tooling (epic #40)

Not implemented yet. **Don't use these flags until the issue is closed and this section is
updated.**

| Issue | Feature | What it changes for you |
|---|---|---|
| [#41](https://github.com/krazyjakee/etgold/issues/41) | `--scene file.toml` batch renderer + `scene_shot` camera command | One launch renders many shots × cvar variants and writes a manifest `ab_diff diff` can read. |
| [#42](https://github.com/krazyjakee/etgold/issues/42) | Deterministic capture clock + seeded VFX (`frozen_ms`, `fixed_step_ms`, `seed`) | One A/B pair is enough, even for animated content. |
| [#43](https://github.com/krazyjakee/etgold/issues/43) | Synthetic scene entities (players, models, `.etgfx` effects, dlights, weather) | Gameplay visuals without `etlded`. |
| [#44](https://github.com/krazyjakee/etgold/issues/44) | `--watch` session + stdin/socket control channel (JSON replies) | About a second per edit and render cycle, scriptable by agents. |
| [#46](https://github.com/krazyjakee/etgold/issues/46) | `scripts/scene.sh` wrapper; `visual_ab`/gallery migrated to `scenes/*.toml` | One correct entry point (homepath, binary, xvfb, sheets). |

Planned scene file shape (subject to the issues; final syntax goes here when #41 lands):

```toml
map = "oasis"
preset = "etgold"
cvars = { cg_draw2D = 0, cg_drawGun = 0, s_volume = 0 }
time = { frozen_ms = 12000, seed = 7 }            # #42

[[shot]]
name = "wall_sun"
pos  = [1234, -560, 420]                          # ET Z-up
look = [1300, -500, 400]
variants = { off = { r_expSoftParticles = 0 }, on = { r_expSoftParticles = 1 } }

[[entity]]                                        # #43
kind = "player"
team = "allies"
class = "soldier"
weapon = "flamethrower"
pos = [1200, -540, 380]
angles = [0, 135, 0]
firing = true
```
