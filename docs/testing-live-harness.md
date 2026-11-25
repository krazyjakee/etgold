# Live compatibility harness and pre-playtest coverage oracles

Issues #111 and #112. Everything here reads the user's ET / ET:Legacy install
(`ETGOLD_ET_DIR`, default `~/etlegacy`). Retail `.pk3` files are never copied into the repository.

## #111: live `etlded` matrix and differential physics

`crates/etgold-cgame/tests/live_etlded.rs` (helpers in `tests/live_support/mod.rs`). Each test
starts its own `etlded.x86_64` through `scripts/etlded/run_test_server.sh` on an ephemeral
loopback port, with a temporary homepath, `omnibot_enable 0` and 2 s limbo times. It then
connects the production `NetClient` + `CGameRuntime` and loads the real stock BSP clipmap from
the pk3s. The client answers `sv_pure` with real pak checksums, joins Allied Covert Ops
(Sten + Colt), spawns and plays scripted `UserCmd` trajectories:

| trajectory | covers |
| --- | --- |
| `run_sprint_turn`, `strafe_jump`, `crouch_walk_back`, `jump_land_lean` | ground / air movement, jump timing, crouch, lean, terrain and patches near the spawn |
| `weapon_fire_reload_switch`, `overheat` | `weaponstate`, `ammoclip`, reload, weapon switch, Sten overheat |
| `prone_legs_against_wall` | prone toggle, prone crawl into the nearest wall (found by traces) |
| `water_swim` | `setviewpos` into a water brush found in the BSP (devmap) |
| `ladder_climb` | `setviewpos` in front of a `SURF_LADDER` face found in the BSP (devmap) |

The oracle stores each prediction (keyed by `command_time`) and compares it with the
authoritative snapshot from `etlded` for that command. Every compared snapshot must have:

- origin error `< 0.01` units,
- identical `pm_flags`, `weapon`, `weaponstate`, `ammoclip[]` and `event_sequence`,
- `PredictionState::last_prediction_error < 0.01`.

Comparisons are skipped for 600 ms after a teleport, respawn or `map_restart`, and while the
player stands on a mover. Failures print per-scenario counts and the first mismatches. With
`--nocapture` the output also shows the server log tail and the log path.

| test | what |
| --- | --- |
| `live_matrix_{legacy,etmain}_pure1_fps{20,40}_fixed{0,1}` | handshake, spawn, gameplay, `map_restart`, map change to goldrush (new gamestate and clipmap), `reconnect`, `disconnect` (slot freed), plus the prediction and clock oracles |
| `live_matrix_legacy_pure0_fps20_fixed0`, `live_matrix_legacy_stopwatch_fps20` | `sv_pure 0` and `g_gametype 3` |
| `live_stock_map_{oasis,goldrush,fueldump,battery}` | full trajectory set on each stock map |
| `live_clock_sync_sv_fps_{20,40}` | #50: over 15 s, `cg_time` must fall inside `[snap.server_time, next_snap.server_time]` on at least 99% of frames |
| `live_netsim_loss_jitter_reorder` | UDP proxy built on `etgold_net::netsim::PacketSimulator`: 10% loss in each direction, 30 ms latency plus 0–60 ms jitter (reorders packets). Requires zero disconnects, zero Netchan / XOR / Huffman errors, and valid delta snapshots again afterwards |

The `etmain` cells need a 64-bit `etmain/qagame.mp.x86_64.so`. Stock 2.60b only ships an i386
module, so those cells skip with a banner unless `ETGOLD_REQUIRE_ETMAIN=1`.

### Gating

| env | effect |
| --- | --- |
| unset | every live test prints a `SKIP` banner and passes (normal `cargo test`, CI) |
| `ETGOLD_LIVE=1` | run when `etlded.x86_64` and `etmain/pak0.pk3` exist, otherwise skip |
| `ETGOLD_REQUIRE_LIVE=1` | run; missing prerequisites fail instead of skipping |
| `ETGOLD_ET_DIR`, `ETGOLD_ETLDED` | install / binary location |
| `ETGOLD_KEEP_HOMEPATH=1` | keep the server homepath for inspection |

The tests serialize on a shared lock, so the whole binary runs one server at a time.

```bash
# Full live run (about 20-30 minutes):
ETGOLD_REQUIRE_LIVE=1 cargo test -p etgold-cgame --test live_etlded -- --nocapture --test-threads=1
# One cell:
ETGOLD_REQUIRE_LIVE=1 cargo test -p etgold-cgame --test live_etlded live_matrix_legacy_pure1_fps40_fixed1 -- --nocapture
```

## #112: coverage oracles

### Strict `.dm_84` replay audit

`crates/etgold-cgame/examples/dm84_audit/` (the core is shared with `tests/dm84_audit.rs`).
The audit replays a demo through `DemoReader` and `CGameRuntime` in demo-playback mode, one
frame per snapshot, with the real BSP clipmap. It reports:

- **Unknowns** (fail with `--strict`):
  - unparseable messages or unknown `svc_*` opcodes (the reader truncates the demo there),
  - `EV_*`, `entityType_t`, `weapon_t` or configstring indices outside the reference tables,
  - cgame errors or panics,
  - shader / model / sound / skin / character / BSP lookups that do not resolve in the pk3s.
    Shader names count as found if a shader script defines them or a texture exists. md3 / mdc,
    wav / ogg and tga / jpg are interchangeable.
- **Coverage gaps** (also fail with `--strict-coverage`):
  - server-command heads with no quoted literal in `etgold-cgame` / `etgold-client` /
    `etgold-net` code,
  - `ET_*` entity types never referenced by name,
  - configstrings the cgame decodes as `Other`.

  This is a static source scan that ignores everything after a file's first `#[cfg(test)]`
  line.

```bash
cargo run -p etgold-cgame --example dm84_audit -- <demo.dm_84|dir>... --strict \
    [--strict-coverage] [--min-duration-ms 120000] [--allow-missing known_missing.txt] \
    [--et-dir ~/etlegacy] [--profile legacy|etmain]
ETGOLD_AUDIT_DEMOS=target/reference-demos ETGOLD_REQUIRE_AUDIT=1 \
    cargo test -p etgold-cgame --test dm84_audit -- --nocapture
```

The test binary always runs two synthetic self-tests of the oracle: a clean demo, and a demo
with a bad opcode, unknown event, entity type, weapon and CS index. It also needs at least
2 minutes of real demo time in total.

To record reference demos, run `scripts/record_reference_demos.sh [OUT_DIR]`. This is a
**manual step that needs a display and a GPU**. It runs `etl.x86_64` as a listen server with
Omni-Bots and `cl_autorecord 1`, and the player spectates by following bots. The round ends on
the timelimit and the next map loads inside the recording. Settings: `ETGOLD_DEMO_MAPS`,
`ETGOLD_DEMO_MINUTES` (default 4), `ETGOLD_DEMO_BOTS` (default 12) and `ETGOLD_OMNIBOT_PATH`.
Without a desktop, try `xvfb-run -s '-screen 0 1280x720x24'` with a software GL.

### Producer to consumer wiring gate

`crates/etgold-client/tests/wiring_gate.rs` scans source statically. The client is a Bevy binary
crate, so its types cannot be imported into a test. The gate fails when:

- a `CGameRenderEvent`, `CGameAudioEvent`, `VfxKind` or `DecalKind` variant is never named in
  client code. Names count as `Enum::Variant`, through a `use Enum as Alias` alias, or bare after
  a glob or list import.
- a `CGameOutput` field is never read (`.field`).
- a `#[derive(Message)]` client type has no `MessageReader<..>` / `Messages<..>` consumer.

Comments, string literals and `#[cfg(test)]` modules don't count. Put deliberate exceptions in
`ALLOW` with a reason. The same file checks that every command bound in the stock
`default.cfg` is a command the client knows (it skips without an ET install).

### Classic-preset visual A/B

`scripts/visual_ab/capture_classic_ab.sh [OUT_DIR] [VIEWPOINTS.tsv]` is **manual and needs a
GPU**. It generates canonical viewpoints from the stock BSPs: the intermission camera plus a
team spawn for oasis, goldrush, radar, fueldump and battery. For each viewpoint it captures:

- `etgold-client --preset classic --screenshot --cam-pos --cam-look`,
- `etl.x86_64` spectator `setviewpos <eye> <pitch> <yaw> 0 1` + `screenshotJPEG` at the same
  resolution and FOV.

It then runs `cargo run -p etgold-client --example ab_diff -- diff`, which writes
`report/report.tsv` and `report/contact_sheet.png`. The report has MAE, RMSE, PSNR and the
mean-luma ratio, plus mirrored-axis and upside-down detection (MAE against a flipped
reference). The contact sheet rows are etgold, etl and a 4x diff heatmap. Set
`ETGOLD_AB_MAX_MAE` to fail on a threshold.

## Suggested CI changes (not applied)

- Keep the default `cargo test --workspace`. The live and audit tests skip, but the synthetic
  audit self-tests and the wiring gate run.
- Add a manual or nightly job on a self-hosted runner that has `~/etlegacy`:
  `ETGOLD_REQUIRE_LIVE=1 cargo test -p etgold-cgame --test live_etlded -- --test-threads=1`.
  When recorded demos are available, also run
  `ETGOLD_REQUIRE_AUDIT=1 ETGOLD_AUDIT_DEMOS=... cargo test -p etgold-cgame --test dm84_audit`.
