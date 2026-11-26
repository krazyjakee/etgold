# Live compatibility harness and pre-playtest coverage oracles

Issues #111 and #112. Everything here reads the user's ET / ET:Legacy install
(`ETGOLD_ET_DIR`, default `~/etlegacy`). Retail `.pk3` files are never copied into the repository.

## #111: live `etlded` matrix and differential physics

`crates/etgold-cgame/tests/live_etlded.rs` (helpers in `tests/live_support/mod.rs`). Each test
starts its own `etlded.x86_64` through `scripts/etlded/run_test_server.sh` on an ephemeral
loopback port, with a temporary homepath, `omnibot_enable 0` and 2 s limbo times. It then
connects the production `NetClient` + `CGameRuntime` and loads the real stock BSP clipmap from
the pk3s. The client answers `sv_pure` with real pak checksums, joins Allied Covert Ops
(Sten + Colt), spawns and plays scripted `UserCmd` trajectories.

Each harness frame follows the client's `net_frame_system` order and uses the same Bevy-free
helpers from `etgold_net::pacing` (#249): `NetClient::set_cgame_time`, then
`create_new_usercmd` (`CL_CreateNewCommands`: one usercmd per frame once `cp` is queued, never
two per server millisecond, and unpredicted usercmds while primed with the clock stopped, #225),
then `send_packet_if_ready` (`CL_ReadyToSendPacket` + `CL_WritePacket`). The harness never
queues usercmds or packets on its own, so a primed client that the real client could not get
into the world fails here too. The scripted weapon goes out through
`GameProfile::weapon_to_wire`, and the BSP's spline paths are loaded as in
`finish_loading_system`. The scripted trajectories:

| trajectory | covers |
| --- | --- |
| `run_sprint_turn`, `strafe_jump`, `crouch_walk_back`, `jump_land_lean` | ground / air movement, jump timing, crouch, lean, terrain and patches near the spawn |
| `weapon_fire_reload_switch`, `overheat` | `weaponstate`, `ammoclip`, reload, weapon switch, Sten overheat |
| `prone_legs_against_wall` | prone toggle, prone crawl into the nearest wall (found by traces) |
| `water_swim` | `setviewpos` into a water brush found in the BSP (devmap) |
| `ladder_climb` | `setviewpos` in front of a `SURF_LADDER` face found in the BSP (devmap) |
| `ride_mover` | `setviewpos` near a brush mover from the BSP entities (goldrush: the `tank` script_mover), then onto its current top from the snapshot; prediction on the mover goes through `CG_AdjustPositionForMover` (`mover_compared`) |

The oracle stores each prediction (keyed by `command_time`) and compares it with the
authoritative snapshot from `etlded` for that command. Every compared snapshot must have:

- origin error `< 0.01` units,
- identical `pm_flags`, `weapon`, `weaponstate`, `ammoclip[]` and `event_sequence`,
- `PredictionState::last_prediction_error < 0.01`.

Comparisons are skipped for 600 ms after a teleport, respawn or `map_restart`, and when the
prediction clipped against another player or a moving non-ground entity. They are also skipped
(`skipped_cmd_backup`, and left out of `last_prediction_error`) when more than `CMD_BACKUP` (64)
usercmds follow the snapshot. This happens while a slow map load stalls the snapshots: the
commands right after the snapshot are overwritten, and every client, vanilla 2.60b
`cg_predict.c` included, only reports "exceeded PACKET_BACKUP on commands"
(`PredictionStats::exceeded_cmd_backup`) and predicts on from the oldest buffered command, one
command later every frame. After a `map_restart` the scripts send neutral movement and buttons
until the comparison resumes. Vanilla's spawn snapshot carries `gravity 0` / `speed 0`
(`ClientSpawn`'s `ClientThink` returns at `msec < 1` before setting them), so every client
predicts the first commands frozen. A jump the server runs meanwhile, for example after the
automatic warmup-end restart, sets its un-networked `pmext.jumpTime`, and the jump delay stays
out of step afterwards. Standing on a mover
is compared after aligning the mover timestamps (`mover_compared`, and `moving` when the mover's
trajectory was not stationary). `event_sequence` is compared in its 8 networked bits. Snapshots
are compared in the internal numbering (`normalize_snapshot`), so `etmain` servers use the same
oracle. Failures print per-scenario counts and the first mismatches.

Every session also keeps `DecodeStats`: each entity / playerstate event must decode in the
server's `EV_*` dialect (`event_profile`), and no chat line may keep the `\x19` name separator or
`[lon]` / `[lof]` markers (`assert_decoding`). With
`--nocapture` the output also shows the server log tail and the log path.

| test | what |
| --- | --- |
| `live_matrix_{legacy,etmain}_pure1_fps{20,40}_fixed{0,1}` | handshake, spawn, gameplay, `map_restart`, map change to goldrush (new gamestate and clipmap), `reconnect`, `disconnect` (slot freed), plus the prediction and clock oracles |
| `live_matrix_legacy_pure0_fps20_fixed0`, `live_matrix_legacy_stopwatch_fps20` | `sv_pure 0` and `g_gametype 3` |
| `live_stock_map_{oasis,goldrush,fueldump,battery}` | full trajectory set on each stock map |
| `live_clock_sync_sv_fps_{20,40}` | #50: over 15 s, `cg_time` must fall inside `[snap.server_time, next_snap.server_time]` on at least 99% of frames. Frames where the server is overdue are not counted (`server_overdue`): the newest snapshot arrived more than one snapshot interval plus one client frame ago, and every client extrapolates there. A fast client clock still fails, because it passes the newest snapshot before the next one is due |
| `live_netsim_loss_jitter_reorder` | UDP proxy built on `etgold_net::netsim::PacketSimulator`: 10% loss in each direction, 30 ms latency plus 0–60 ms jitter (reorders packets). Requires zero disconnects, zero Netchan / XOR / Huffman errors, and valid delta snapshots again afterwards |
| `live_mover_goldrush_tank_{legacy,etmain}` | #249: stand on goldrush's tank; requires `mover_compared > 0`. The tank is parked on its spline until an Engineer repairs it, so the mover does not move (`moving 0`) |
| `live_two_clients_events_chat_tinfo_{legacy,etmain}` | #249: a second scripted client on the same team (`g_teamForceBalance 0` via rcon) runs, jumps, fires, `say`s, `say_team`s, `vsay Medic`s and `/kill`s. The observer must see its `ET_PLAYER` entity, `EV_FIRE_WEAPON` and `EV_OBITUARY`, exactly one `MOD_SUICIDE` kill-feed entry, the chat lines from its slot without markers, the voice chat, and `tinfo` entries for both slots |
| `live_pure_server_120_synthetic_paks_{legacy,etmain}` | #249: 120 generated map paks (`m000.pk3`.., one placeholder `maps/<name>.bsp` each) in the server's temporary homepath. The gamestate's `sv_paks` lists them, the client mounts the same homepath, references one, and its `cp` must be accepted through spawn and gameplay. etlded 2.83 refuses to start a pure server with a long `sv_pakNames` ("Server is referencing too many packages"): about 70 extra paks with `zz_etgold_synth_000`-length names, 150 with four-character names |
| `live_netsim_reordered_gamestate_fragments_recover` | #186: the proxy (`FragmentOrder::ReverseFirst(1)`) delivers the first gamestate's netchan fragments back to front. The client must drop it without a corrupt message or protocol error and connect on the server's dropped-gamestate retransmission. `NetsimConfig::fragment_order` also offers `Jitter` (no fragment barrier), and `ServerSpec::allow_download` stops forcing `sv_allowDownload 0` for download tests |

### `etmain` cells: vanilla 2.60b `etded.exe` under wine

Stock 2.60b `etmain` only ships i386 / Windows game modules, which `etlded.x86_64` cannot load.
The `*_etmain` cells (`server_backend`) therefore use, in order:

1. `etlded.x86_64` when a 64-bit `etmain/qagame.mp.x86_64.so` exists,
2. the vanilla W:ET 2.60b `etded.exe` (stock `qagame_mp_x86.dll`) under wine, when
   `ETGOLD_VANILLA_ETDED_DIR` points at a W:ET install (`etded.exe`,
   `etmain/{pak0.pk3,qagame_mp_x86.dll}`) and `ETGOLD_WINE` (default `wine` on `PATH`) exists,
3. otherwise they skip with a banner, or fail with `ETGOLD_REQUIRE_ETMAIN=1`.

The install is never written to. Each server gets a temporary root holding a copy of
`etded.exe` and `qagame_mp_x86.dll` and symlinks to the `etmain/*.pk3`, because Windows `etded`
writes `etconsole.log`, `etconfig.cfg` and `etkey` next to the executable. It runs with
`fs_basepath` = `fs_homepath` = that root, `+set dedicated 1 +set net_ip 127.0.0.1 +set
net_port <free port> +set logfile 2` and no `DISPLAY`. wine uses its own prefix,
`$TMPDIR/etgold-wineprefix-$USER` (override with `ETGOLD_WINEPREFIX`), never `~/.wine`, and
`WINEDLLOVERRIDES=mscoree,mshtml,winemenubuilder.exe=d` (no Mono / Gecko prompts, no menu
entries). The first run initialises the prefix, so startup may take up to 3 minutes. The server
log is `<root>/etmain/etconsole.log`.

```bash
ETGOLD_VANILLA_ETDED_DIR="$HOME/.steam/debian-installation/steamapps/common/Wolfenstein Enemy Territory" \
ETGOLD_WINE=/usr/bin/wine ETGOLD_REQUIRE_LIVE=1 ETGOLD_REQUIRE_ETMAIN=1 \
    cargo test -p etgold-cgame --test live_etlded etmain -- --nocapture --test-threads=1
```

Against wine 9.0 and Steam's 2.60b `etded.exe` on 2026-11-26, these all worked: handshake,
`sv_pure` `cp`, spawn, `map_restart`, map change, `reconnect`, `disconnect`, the 120-pak pure
server (124 `sv_paks`), standing on the tank (45 mover snapshots, error 0) and chat / `vsay` /
`tinfo` decoding. Since the vanilla 2.60b event table (`EV_JUMP` and the shifted numbering from
24 on, #306) and the vanilla patch-plane clipmap (#261, also used for live play and demos of
servers without `cm_optimizePatchPlanes 0`), prediction is exact: the `live_matrix_etmain_*`
cells compare their snapshots with 0 `event_sequence` mismatches and origin error < 0.01
(typically <= 0.0005),
and `live_two_clients_*_etmain` decodes jumps, weapon fire and the actor's `/kill` obituary.
The `fps20_fixed0` predictor-error failures (0.03-47 units) came from the two client blind spots
described above (more than `CMD_BACKUP` commands during the wine map load, and a jump during
the frozen post-restart prediction). On `etmain` the client always replays from the snapshot,
like vanilla's `cg_predict.c`, which has no `cg_optimizePrediction` and never calls its
`CG_PredictionOk`. ET:Legacy's optimization keeps the client's own saved state whenever the
server's is within 0.1 units, so tiny float differences pile up until a step or edge turns them
into a 0.05-2.3 unit miss (seen about once in 10 runs in `run_sprint_turn` on oasis). The
`legacy` cells keep ET:Legacy's behaviour, so that rare miss can still show up there.
Snapshots that wine `etded` delivers late under host load no longer fail the clock check
(`server_overdue`, see `live_clock_sync_sv_fps_*`).

### Gating

| env | effect |
| --- | --- |
| unset | every live test prints a `SKIP` banner and passes (normal `cargo test`, CI) |
| `ETGOLD_LIVE=1` | run when `etlded.x86_64` and `etmain/pak0.pk3` exist, otherwise skip |
| `ETGOLD_REQUIRE_LIVE=1` | run; missing prerequisites fail instead of skipping |
| `ETGOLD_ET_DIR`, `ETGOLD_ETLDED` | install / binary location |
| `ETGOLD_KEEP_HOMEPATH=1` | keep the server homepath for inspection |
| `ETGOLD_VANILLA_ETDED_DIR`, `ETGOLD_WINE`, `ETGOLD_WINEPREFIX` | opt-in vanilla 2.60b backend for the `etmain` cells (see above) |
| `ETGOLD_REQUIRE_ETMAIN=1` | `etmain` cells fail instead of skipping without a backend |
| `ETGOLD_LIVE_MOVER_DEBUG=1` | print the mover candidates found in the BSP |

The tests serialize on a shared lock, so the whole binary runs one server at a time.

CI (`.gitea/workflows/ci.yml`): `cargo test --workspace` compiles the harness on every push
and PR. `live-smoke` (push to main, self-hosted) runs `live_matrix_legacy_pure1_fps20_fixed0`
with `ETGOLD_LIVE=1`. The nightly `live-and-audit` job runs the whole binary with
`ETGOLD_REQUIRE_LIVE=1` (wine cells skipped). It then runs the `etmain` cells in a separate
`continue-on-error` step, only when the runner variable `ETGOLD_VANILLA_ETDED_DIR` is set.

Omni-Bots are not used: bot behaviour is not deterministic, and `omnibot_path` writes logs and
`omni-bot.cfg` into the shared install's `user/` folder. The second scripted client covers
other players' entities, events, obituaries, chat, `vsay` and `tinfo` instead.

```bash
# Full live run (about 20-30 minutes):
ETGOLD_REQUIRE_LIVE=1 cargo test -p etgold-cgame --test live_etlded -- --nocapture --test-threads=1
# One cell:
ETGOLD_REQUIRE_LIVE=1 cargo test -p etgold-cgame --test live_etlded live_matrix_legacy_pure1_fps40_fixed1 -- --nocapture
```

## #186: protocol wire vectors and live download tests

- `crates/etgold-net/tests/wire_vectors.rs` pins byte-exact protocol 84 vectors (Huffman code
  table, compressed `connect`, client/server XOR scrambling, entity/playerstate/usercmd deltas,
  gamestate, snapshot and download messages) for both 2.60b and ET:Legacy profiles. They are
  derived from the ET:Legacy C source by `wire_vectors_derive.py` (a Python port; provenance is
  noted per vector). Regenerate with `python3 -I crates/etgold-net/tests/wire_vectors_derive.py`
  after a reference bump and diff the output against the pinned bytes.
- `crates/etgold-net/tests/live_download.rs` starts a real `etlded`, serves a test-generated
  `.pk3` over UDP and an HTTP redirect, and checks that `pak0` is refused. It uses the same gating
  as above:

```bash
ETGOLD_LIVE=1 cargo test -p etgold-net --test live_download --test protocol_integration -- --test-threads=1
```

- Fuzzing (`fuzz/`, nightly): `cargo +nightly fuzz build fuzz_net_packets`, then a short run over
  the seed corpus in `fuzz/corpus/fuzz_net_packets/` (see `fuzz/README.md`).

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
**manual step that needs a display and a GPU**. Per map it starts `etlded.x86_64` with
Omni-Bots and connects `etl.x86_64` with `cl_autorecord 1`; the client spectates and follows a
bot. After `ETGOLD_DEMO_MINUTES` the script cuts the server's `timelimit` (map scripts set their
own, 30 minutes on goldrush), so the recording also holds the intermission and the restart or
next map. Settings: `ETGOLD_DEMO_MAPS`, `ETGOLD_DEMO_MINUTES` (default 4), `ETGOLD_DEMO_BOTS`
(default 12), `ETGOLD_DEMO_PORT` (default 27975) and `ETGOLD_OMNIBOT_PATH`. Keep the demos out
of the repository: point `ETGOLD_AUDIT_DEMOS` at the output directory.

Known pitfalls, handled by the script:

- The ET:Legacy 2.83 qagame crashes in `ETInterface::AddBot` (`std::ostream`) when Omni-Bot adds
  a bot, unless the system `libstdc++.so.6` is preloaded (`ETGOLD_ETL_LD_PRELOAD`; `""` turns
  it off).
- An `etl.x86_64` listen server with bots stops sending snapshots about a minute into the
  match. Endless `wait` loops in the command buffer freeze the match in warmup, because they
  also hold back the game's and Omni-Bot's commands.
- `bot minbots/maxbots` are saved into the install's `omni-bot.cfg`. The script restores the
  file on exit.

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

## Suggested CI changes & v1.0 Player-Journey Verification Gates

- **Default CI (`.gitea/workflows/ci.yml`):** Runs `cargo test --workspace` (including all `crates/*/tests/` integration suites: `wiring_gate`, full-plugin headless Bevy App tests, `differential_physics`, `protocol_integration`, `server_browser`, `demo_playback`, `vfs_integration`, and synthetic `dm84_audit` self-tests). Live `etlded` and real-demo audits skip unless explicitly enabled.
- **Self-Hosted / Release Verification Runner (with `~/etlegacy` and display/GPU):**
  1. Live `etlded` matrix & mover-contact physics parity:
     `ETGOLD_REQUIRE_LIVE=1 cargo test -p etgold-cgame --test live_etlded -- --test-threads=1`
  2. Strict `.dm_84` replay audit (zero unknown opcodes/events/assets and zero dropped `EntityEvent` arms):
     `ETGOLD_REQUIRE_AUDIT=1 ETGOLD_AUDIT_DEMOS=target/reference-demos cargo test -p etgold-cgame --test dm84_audit`
  3. Automated UI & Visual Regression Screenshot Suite (all player screens at 1280×720, 1920×1080, 2560×1080 + stock map viewpoints + classic A/B diff):
     `scripts/visual_ab/capture_ui_and_maps.sh`
  4. E2E GUI client-to-`etlded` playtest, audio bus energy capture, and 32-player combat FPS benchmark (≥ 144 FPS Enhanced / ≥ 250 FPS Classic).
- **Mandatory `fs_homepath` Isolation:** Every automated test, visual capture script, and E2E harness **must** pass an isolated temporary `+set fs_homepath <tmpdir>` (or `ETGOLD_HOMEPATH`) and never read or write `$HOME/.etgold`.

### Player-Journey Coverage Map (v1.0 Definition of Done)

| Journey | Automated Gate(s) |
| :--- | :--- |
| 1. Cold First Launch (`etintro.roq`, `ETPlayer`, `et_clouds`, `menu_server.wav`, logo aspect) | Headless Bevy App test, UI screenshot suite, audio capture test |
| 2. Offline Map Exploration (VFS Map Picker, BSP/skybox/`.sps`, freecam/Esc) | Headless Bevy App test, Explore Map non-blank screenshot assertion, audio capture |
| 3. Server Discovery & Join (auto-refresh, HTTP download, `sv_pure 1`) | `live_etlded`, E2E GUI playtest, UI screenshot suite |
| 4. Full Match & 3-Map Campaign (combat, looping audio, VFX, decals, HUD, F1/F2 votes) | `live_etlded`, hardened `wiring_gate`, strict `dm84_audit`, E2E GUI playtest, `#36` sign-off |
| 5. Options, Profiles & Config Persistence (ET:Legacy chrome, live cvars, `vid_restart`, multi-profile) | Headless Bevy App test, hardened `wiring_gate` (0-reader cvar check), UI screenshot suite |
| 6. Demo Record/Playback & Visual Presets (`.dm_84`, presets, 32-player FPS benchmark) | Classic visual A/B diff, 32-player FPS benchmark, `dm84_audit` |
