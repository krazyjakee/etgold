//! Live `etlded` compatibility & differential physics verification harness (issue #111).
//!
//! Every test spawns its own `etlded.x86_64` through `scripts/etlded/run_test_server.sh` on an
//! ephemeral loopback port, connects the production `NetClient` + `CGameRuntime` with the real
//! stock BSP clipmap, joins a team / class, spawns and drives scripted `UserCmd` trajectories.
//! Each server snapshot's playerstate is compared against the client's own earlier prediction for
//! the same `command_time` (origin `< 0.01` units, exact `pm_flags`, `weapon`, `weaponstate`,
//! `ammoclip`, `event_sequence`), and `predictor.last_prediction_error` must stay `< 0.01`.
//!
//! Skipped (loudly) unless `ETGOLD_LIVE=1`; `ETGOLD_REQUIRE_LIVE=1` turns missing prerequisites
//! into failures. Tests run serially (shared lock) to keep timing oracles stable. Server launch
//! variables are documented in `scripts/etlded/run_test_server.sh`.

#[allow(dead_code)]
mod live_support;

use std::time::Duration;

use live_support::{
    Backend, COVERT_STEN, EtldedServer, FragmentOrder, Input, LiveSession, Loadout, NetsimConfig,
    NetsimProxy, ServerSpec, SessionOptions, full_scenarios, join_pair, live_env, mover_scenarios,
    quick_scenarios, run_pair_for, run_pair_until, serial, server_backend, synthetic_pak_name,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(45);
const SPAWN_TIMEOUT: Duration = Duration::from_secs(45);

/// Handshake -> spawn -> gameplay -> `map_restart` -> map change -> `reconnect` -> `disconnect`
/// with the prediction and clock oracles on every gameplay leg.
fn lifecycle(test: &str, mut spec: ServerSpec) {
    let Some(env) = live_env(test) else { return };
    let Some(backend) = server_backend(&env, test, spec.mod_name) else {
        return;
    };
    spec.backend = backend;
    let _guard = serial();
    let mut server = EtldedServer::start(&env, &spec);
    let mut s = LiveSession::connect(
        &env,
        server.addr,
        SessionOptions::new(&format!("{test} [{}]", spec.label()), spec.sv_fps),
    );

    // 1. handshake (+ sv_pure cp) -> spawn -> scripted gameplay.
    s.wait_active(CONNECT_TIMEOUT);
    s.join_and_spawn(COVERT_STEN, SPAWN_TIMEOUT);
    s.run_scenarios(&quick_scenarios());

    // 2. map_restart keeps the connection and respawns everyone.
    let restarts = s.map_restarts;
    s.rcon(&server, "map_restart 0");
    s.run_until("map_restart", Duration::from_secs(20), |s| {
        s.map_restarts > restarts
    });
    s.join_and_spawn(COVERT_STEN, SPAWN_TIMEOUT);
    s.run_scenarios(&quick_scenarios()[..3]);

    // 3. Map change: new gamestate, new pure checksums, new real BSP clipmap.
    let next_map = if spec.map.eq_ignore_ascii_case("goldrush") {
        "oasis"
    } else {
        "goldrush"
    };
    let gamestates = s.gamestates;
    let map_cmd = if spec.devmap { "devmap" } else { "map" };
    s.rcon(&server, &format!("{map_cmd} {next_map}"));
    s.run_until("map change gamestate", Duration::from_secs(60), |s| {
        s.gamestates > gamestates && s.map.eq_ignore_ascii_case(next_map)
    });
    s.wait_active(CONNECT_TIMEOUT);
    s.join_and_spawn(COVERT_STEN, SPAWN_TIMEOUT);
    s.run_scenarios(&quick_scenarios()[..3]);

    // 4. reconnect: full challenge / connect / gamestate handshake on the same socket.
    let gamestates = s.gamestates;
    s.expect_disconnect = true;
    s.client.reconnect().expect("reconnect");
    s.run_until("reconnect gamestate", CONNECT_TIMEOUT, |s| {
        s.gamestates > gamestates
    });
    s.wait_active(CONNECT_TIMEOUT);
    s.expect_disconnect = false;
    s.join_and_spawn(COVERT_STEN, SPAWN_TIMEOUT);
    s.run_scenarios(&quick_scenarios()[..3]);

    // 5. Clean disconnect: the server must drop our slot.
    assert!(server.alive(), "etlded died during the session");
    s.assert_parity(60);
    s.assert_clock(500);
    s.assert_clean();
    s.assert_decoding();
    s.expect_disconnect = true;
    s.client.disconnect().expect("disconnect");
    s.run_for(1500);
    let name = s
        .client
        .config()
        .userinfo
        .get("name")
        .unwrap_or_default()
        .to_owned();
    let names = server.player_names();
    assert!(
        !names.iter().any(|n| n == &name),
        "server still lists {name} after disconnect: {names:?}"
    );
    assert!(server.alive(), "etlded died after disconnect");
}

macro_rules! matrix_cell {
    ($name:ident, $mod_name:literal, pure = $pure:literal, fps = $fps:literal, fixed = $fixed:literal, gametype = $gt:expr) => {
        #[test]
        fn $name() {
            let mut spec = ServerSpec::new($mod_name, "oasis");
            spec.sv_pure = $pure;
            spec.sv_fps = $fps;
            spec.pmove_fixed = $fixed;
            spec.gametype = $gt;
            lifecycle(stringify!($name), spec);
        }
    };
}

// Acceptance matrix: etmain + legacy, sv_pure 1, sv_fps 20/40, pmove_fixed 0/1. The `etmain`
// cells run the vanilla 2.60b `etded.exe` under wine when `ETGOLD_VANILLA_ETDED_DIR` is set
// (`server_backend`) and skip otherwise.
matrix_cell!(
    live_matrix_legacy_pure1_fps20_fixed0,
    "legacy",
    pure = 1,
    fps = 20,
    fixed = false,
    gametype = Some(2)
);
matrix_cell!(
    live_matrix_legacy_pure1_fps20_fixed1,
    "legacy",
    pure = 1,
    fps = 20,
    fixed = true,
    gametype = Some(2)
);
matrix_cell!(
    live_matrix_legacy_pure1_fps40_fixed0,
    "legacy",
    pure = 1,
    fps = 40,
    fixed = false,
    gametype = Some(2)
);
matrix_cell!(
    live_matrix_legacy_pure1_fps40_fixed1,
    "legacy",
    pure = 1,
    fps = 40,
    fixed = true,
    gametype = Some(2)
);
matrix_cell!(
    live_matrix_etmain_pure1_fps20_fixed0,
    "etmain",
    pure = 1,
    fps = 20,
    fixed = false,
    gametype = Some(2)
);
matrix_cell!(
    live_matrix_etmain_pure1_fps20_fixed1,
    "etmain",
    pure = 1,
    fps = 20,
    fixed = true,
    gametype = Some(2)
);
matrix_cell!(
    live_matrix_etmain_pure1_fps40_fixed0,
    "etmain",
    pure = 1,
    fps = 40,
    fixed = false,
    gametype = Some(2)
);
matrix_cell!(
    live_matrix_etmain_pure1_fps40_fixed1,
    "etmain",
    pure = 1,
    fps = 40,
    fixed = true,
    gametype = Some(2)
);
// sv_pure 0 and a gametype variant (stopwatch).
matrix_cell!(
    live_matrix_legacy_pure0_fps20_fixed0,
    "legacy",
    pure = 0,
    fps = 20,
    fixed = false,
    gametype = Some(2)
);
matrix_cell!(
    live_matrix_legacy_stopwatch_fps20,
    "legacy",
    pure = 1,
    fps = 20,
    fixed = false,
    gametype = Some(3)
);

/// Full trajectory set (incl. prone against a wall, overheat, BSP-discovered water and ladder
/// via `setviewpos`) on a real stock map.
fn stock_map(test: &str, map: &'static str) {
    let Some(env) = live_env(test) else { return };
    let _guard = serial();
    let spec = ServerSpec::new("legacy", map);
    let server = EtldedServer::start(&env, &spec);
    let mut s = LiveSession::connect(
        &env,
        server.addr,
        SessionOptions::new(&format!("{test} [{}]", spec.label()), spec.sv_fps),
    );
    s.wait_active(CONNECT_TIMEOUT);
    s.join_and_spawn(COVERT_STEN, SPAWN_TIMEOUT);
    s.run_scenarios(&full_scenarios());
    s.assert_parity(150);
    s.assert_clean();
    s.assert_decoding();
}

#[test]
fn live_stock_map_oasis() {
    stock_map("live_stock_map_oasis", "oasis");
}

#[test]
fn live_stock_map_goldrush() {
    stock_map("live_stock_map_goldrush", "goldrush");
}

#[test]
fn live_stock_map_fueldump() {
    stock_map("live_stock_map_fueldump", "fueldump");
}

#[test]
fn live_stock_map_battery() {
    stock_map("live_stock_map_battery", "battery");
}

/// #249: stand on and ride a brush mover (goldrush's tank) so `CG_AdjustPositionForMover`
/// prediction is compared against `G_RunMover` (`mover_compared > 0`).
fn mover(test: &str, mod_name: &'static str) {
    let Some(env) = live_env(test) else { return };
    let mut spec = ServerSpec::new(mod_name, "goldrush");
    let Some(backend) = server_backend(&env, test, mod_name) else {
        return;
    };
    spec.backend = backend;
    let _guard = serial();
    let server = EtldedServer::start(&env, &spec);
    let mut s = LiveSession::connect(
        &env,
        server.addr,
        SessionOptions::new(&format!("{test} [{}]", spec.label()), spec.sv_fps),
    );
    s.wait_active(CONNECT_TIMEOUT);
    s.join_and_spawn(COVERT_STEN, SPAWN_TIMEOUT);
    s.run_scenarios(&mover_scenarios());
    s.assert_parity(20);
    assert!(
        s.parity.mover_compared > 0,
        "[{test}] no snapshot compared while standing on a mover: {}",
        s.parity.summary()
    );
    s.assert_clean();
    s.assert_decoding();
}

#[test]
fn live_mover_goldrush_tank_legacy() {
    mover("live_mover_goldrush_tank_legacy", "legacy");
}

#[test]
fn live_mover_goldrush_tank_etmain() {
    mover("live_mover_goldrush_tank_etmain", "etmain");
}

/// Allied Medic with a Thompson and a Colt.
const MEDIC_THOMPSON: Loadout = Loadout {
    team: "b",
    class: 1,
    primary: 8,
    secondary: 7,
};

/// #249: a second scripted client on the same team. The observer must decode the actor's
/// player entity, its events (in the server's `EV_*` dialect), its obituary, `say` / `say_team`
/// chat without `\x19` / localisation markers, `vsay` and the `tinfo` team overlay.
fn two_clients(test: &str, mod_name: &'static str) {
    let Some(env) = live_env(test) else { return };
    let mut spec = ServerSpec::new(mod_name, "oasis");
    let Some(backend) = server_backend(&env, test, mod_name) else {
        return;
    };
    spec.backend = backend;
    let _guard = serial();
    let server = EtldedServer::start(&env, &spec);
    let label = spec.label();
    let mut opts_a = SessionOptions::new(&format!("{test} observer [{label}]"), spec.sv_fps);
    opts_a.compare = false;
    opts_a.player_name = Some("ETGoldObserver".to_owned());
    let mut opts_b = SessionOptions::new(&format!("{test} actor [{label}]"), spec.sv_fps);
    opts_b.compare = false;
    opts_b.player_name = Some("ETGoldActor".to_owned());
    let mut a = LiveSession::connect(&env, server.addr, opts_a);
    let mut b = LiveSession::connect(&env, server.addr, opts_b);
    run_pair_until(&mut a, &mut b, "both CA_ACTIVE", CONNECT_TIMEOUT, |a, b| {
        [a, b]
            .iter()
            .all(|s| s.client.state() == etgold_net::ConnectionState::Active && s.latest.is_some())
    });
    // ET:Legacy's `configs/defaultpublic.config` turns `g_teamForceBalance` back on at map
    // load, which would refuse the second Allied player.
    a.rcon(&server, "set g_teamForceBalance 0");
    run_pair_for(&mut a, &mut b, 300);
    join_pair(&mut a, COVERT_STEN, &mut b, MEDIC_THOMPSON, SPAWN_TIMEOUT);
    let b_num = b.client_num().expect("actor client slot");
    let a_num = a.client_num().expect("observer client slot");
    assert_ne!(a_num, b_num);

    // Movement, jumping and firing into the sky (no friendly fire on the observer).
    let start = std::time::Instant::now();
    while start.elapsed() < Duration::from_millis(3000) {
        let t = start.elapsed().as_millis() as i32;
        b.input = Input {
            forward: 127,
            up: if t % 900 < 100 { 127 } else { 0 },
            buttons: if (1500..2500).contains(&t) {
                etgold_net::buttons::BUTTON_ATTACK
            } else {
                0
            },
            pitch: -70.0,
            yaw: t as f32 * 0.05,
            ..Input::default()
        };
        a.frame();
        b.frame();
    }
    b.input = Input::default();
    b.command("say \"hello etgold ^1red\"");
    b.command("say_team \"team hello\"");
    b.command("vsay Medic");
    run_pair_until(
        &mut a,
        &mut b,
        "chat, team chat and vsay",
        Duration::from_secs(10),
        |a, _| {
            let d = &a.decode;
            d.chat
                .iter()
                .any(|(_, team, t)| !team && t.contains("hello etgold"))
                && d.chat
                    .iter()
                    .any(|(_, team, t)| *team && t.contains("team hello"))
                && d.voice
                    .iter()
                    .any(|(c, id)| *c == b_num && id.eq_ignore_ascii_case("medic"))
        },
    );
    // `/kill`: an obituary for the actor, seen by the observer.
    b.command("kill");
    run_pair_until(
        &mut a,
        &mut b,
        "the actor's obituary",
        Duration::from_secs(10),
        |a, _| {
            a.decode
                .obituaries
                .iter()
                .any(|&(_, victim, _)| victim == b_num)
        },
    );
    run_pair_until(
        &mut a,
        &mut b,
        "tinfo for both players",
        Duration::from_secs(10),
        |a, _| {
            let ti = &a.runtime.state.team_info;
            ti.contains_key(&a_num) && ti.contains_key(&b_num)
        },
    );
    run_pair_for(&mut a, &mut b, 1000);

    let d = &a.decode;
    eprintln!("[{test}] observer {}", d.summary());
    eprintln!("[{test}] actor {}", b.decode.summary());
    assert!(
        d.other_players.contains(&b_num),
        "[{test}] the actor's ET_PLAYER entity ({b_num}) never reached the observer: {:?}",
        d.other_players
    );
    for name in ["EV_OBITUARY", "EV_FIRE_WEAPON"] {
        assert!(
            d.events.contains_key(name),
            "[{test}] observer never decoded {name}: {:?}",
            d.events
        );
    }
    let chat = d
        .chat
        .iter()
        .find(|(_, team, t)| !team && t.contains("hello etgold"))
        .expect("say line");
    assert_eq!(chat.0, Some(b_num), "[{test}] chat sender: {chat:?}");
    assert!(
        chat.2.contains("ETGoldActor"),
        "[{test}] chat text: {chat:?}"
    );
    let obituaries: Vec<_> = d
        .obituaries
        .iter()
        .filter(|&&(_, victim, _)| victim == b_num)
        .collect();
    assert_eq!(
        obituaries.len(),
        1,
        "[{test}] one /kill, one kill-feed entry: {obituaries:?}"
    );
    let obituary = obituaries[0];
    assert!(
        matches!(obituary.2, "MOD_SUICIDE" | "MOD_UNKNOWN"),
        "[{test}] /kill obituary: {obituary:?}"
    );
    // `tinfo` (`TeamplayInfoMessage`): the observer barely moved and is alive; the actor
    // was just killed (dead players report health <= 0).
    let a_origin = a
        .latest
        .as_ref()
        .expect("observer snapshot")
        .player_state
        .origin;
    let mine = a.runtime.state.team_info[&a_num];
    assert!(
        (1..=200).contains(&mine.health),
        "[{test}] observer tinfo health {mine:?}"
    );
    assert!(
        mine.location.truncate().distance(a_origin.truncate()) < 128.0,
        "[{test}] observer tinfo location {:?} vs {a_origin:?}",
        mine.location
    );
    let actor = a.runtime.state.team_info[&b_num];
    assert!(actor.health <= 200, "[{test}] actor tinfo {actor:?}");
    assert!(
        d.commands.get("tinfo").copied().unwrap_or(0) > 0,
        "[{test}] no tinfo command: {:?}",
        d.commands
    );
    for s in [&a, &b] {
        assert!(s.disconnects.is_empty(), "{:?}", s.disconnects);
        s.assert_clean();
        s.assert_decoding();
    }
}

#[test]
fn live_two_clients_events_chat_tinfo_legacy() {
    two_clients("live_two_clients_events_chat_tinfo_legacy", "legacy");
}

#[test]
fn live_two_clients_events_chat_tinfo_etmain() {
    two_clients("live_two_clients_events_chat_tinfo_etmain", "etmain");
}

/// #249: a pure server whose homepath holds 120 generated map paks. The gamestate's `sv_paks`
/// lists all of them, the client mounts the same paks, references one, and its `cp` must be
/// accepted (no "Unpure client" kick) through spawn and gameplay.
fn pure_many_paks(test: &str, mod_name: &'static str) {
    const PAKS: usize = 120;
    let Some(env) = live_env(test) else { return };
    let mut spec = ServerSpec::new(mod_name, "oasis");
    let Some(backend) = server_backend(&env, test, mod_name) else {
        return;
    };
    spec.backend = backend;
    spec.synthetic_paks = PAKS;
    let _guard = serial();
    let server = EtldedServer::start(&env, &spec);
    let mut opts = SessionOptions::new(&format!("{test} [{}]", spec.label()), spec.sv_fps);
    opts.home_path = Some(server.homepath().to_path_buf());
    opts.reference_file = Some(format!("maps/{}.bsp", synthetic_pak_name(PAKS / 2)));
    let mut s = LiveSession::connect(&env, server.addr, opts);
    s.wait_active(CONNECT_TIMEOUT);
    s.join_and_spawn(COVERT_STEN, SPAWN_TIMEOUT);
    // Idle only: the cell is about `sv_pure`, and the jump divergences against 2.60b are
    // covered by the `live_matrix_etmain_*` cells.
    s.run_scenarios(&quick_scenarios()[..1]);
    eprintln!(
        "[{test}] sv_paks={} cp={}",
        s.server_pure_paks,
        s.last_cp.chars().take(160).collect::<String>()
    );
    assert!(
        s.server_pure_paks >= PAKS,
        "[{test}] sv_paks lists only {} paks",
        s.server_pure_paks
    );
    // `cp <serverId> <cgame> <ui> @ <referenced...> <encoded count>`: stock pak0 + the
    // synthetic map pak at least.
    let referenced = s
        .last_cp
        .split_once('@')
        .map_or(0, |(_, r)| r.split_whitespace().count().saturating_sub(1));
    assert!(
        referenced >= 2,
        "[{test}] cp references {referenced} paks: {}",
        s.last_cp
    );
    assert!(s.disconnects.is_empty(), "kicked: {:?}", s.disconnects);
    let name = s
        .client
        .config()
        .userinfo
        .get("name")
        .unwrap_or_default()
        .to_owned();
    assert!(
        server.player_names().iter().any(|n| n == &name),
        "[{test}] the server no longer lists {name}"
    );
    s.assert_parity(10);
    s.assert_clean();
    s.assert_decoding();
}

#[test]
fn live_pure_server_120_synthetic_paks_legacy() {
    pure_many_paks("live_pure_server_120_synthetic_paks_legacy", "legacy");
}

#[test]
fn live_pure_server_120_synthetic_paks_etmain() {
    pure_many_paks("live_pure_server_120_synthetic_paks_etmain", "etmain");
}

/// #50: `cg_time` stays inside `[snap.server_time, next_snap.server_time]` on >= 99% of frames.
fn clock_sync(test: &str, sv_fps: u32) {
    let Some(env) = live_env(test) else { return };
    let _guard = serial();
    let mut spec = ServerSpec::new("legacy", "oasis");
    spec.sv_fps = sv_fps;
    let server = EtldedServer::start(&env, &spec);
    let mut opts = SessionOptions::new(&format!("{test} [{}]", spec.label()), sv_fps);
    opts.compare = false;
    let mut s = LiveSession::connect(&env, server.addr, opts);
    s.wait_active(CONNECT_TIMEOUT);
    s.join_and_spawn(COVERT_STEN, SPAWN_TIMEOUT);
    s.run_for(15_000);
    s.assert_clock(1000);
    s.assert_clean();
}

#[test]
fn live_clock_sync_sv_fps_20() {
    clock_sync("live_clock_sync_sv_fps_20", 20);
}

#[test]
fn live_clock_sync_sv_fps_40() {
    clock_sync("live_clock_sync_sv_fps_40", 40);
}

/// Adversarial network: 10% loss each way + 30 ms latency with 0-60 ms jitter (reordering)
/// through `etgold_net::netsim`. Zero disconnects, zero Netchan / XOR / Huffman decode errors,
/// and clean delta-snapshot recovery.
#[test]
fn live_netsim_loss_jitter_reorder() {
    let test = "live_netsim_loss_jitter_reorder";
    let Some(env) = live_env(test) else { return };
    let _guard = serial();
    let spec = ServerSpec::new("legacy", "oasis");
    let server = EtldedServer::start(&env, &spec);
    let proxy = NetsimProxy::start(
        server.addr,
        10,
        Duration::from_millis(30),
        Duration::from_millis(60),
        0x005e_ede7_901d,
    );
    let mut opts = SessionOptions::new(&format!("{test} [{}]", spec.label()), spec.sv_fps);
    // Lost usercmds legitimately change the server's pmove msec, so the parity oracle is off.
    opts.compare = false;
    opts.packet_dup = 2;
    opts.tolerate_protocol_errors = true;
    let mut s = LiveSession::connect(&env, proxy.addr, opts);
    s.wait_active(Duration::from_secs(90));
    s.join_and_spawn(COVERT_STEN, Duration::from_secs(90));
    s.run_scenarios(&quick_scenarios());
    s.run_for(10_000);
    let valid_before = s.snapshots - s.invalid_snapshots;
    s.run_for(3_000);
    let stats = proxy.finish();
    eprintln!(
        "[{test}] proxy {stats:?}; snapshots={} invalid={} protocol_errors={:?}",
        s.snapshots, s.invalid_snapshots, s.protocol_errors
    );
    assert!(
        s.disconnects.is_empty(),
        "disconnected under impairment: {:?}",
        s.disconnects
    );
    assert!(
        s.protocol_errors.is_empty(),
        "Netchan / XOR / Huffman desync under impairment: {:?}",
        s.protocol_errors
    );
    assert!(stats.dropped > 0, "proxy dropped nothing: {stats:?}");
    assert!(stats.reordered > 0, "proxy reordered nothing: {stats:?}");
    let valid_after = s.snapshots - s.invalid_snapshots;
    assert!(
        valid_after > valid_before + 20,
        "delta snapshots did not recover: {valid_before} -> {valid_after} valid"
    );
    assert!(
        s.latest.as_ref().is_some_and(|snap| snap.valid),
        "last snapshot invalid"
    );
    assert_eq!(s.client.state(), etgold_net::ConnectionState::Active);
    s.assert_clean_cgame();
}

/// #186: a gamestate whose fragments arrive back to front is dropped by the netchan without
/// delivering a corrupt message, and the server's dropped-gamestate retransmission connects.
#[test]
fn live_netsim_reordered_gamestate_fragments_recover() {
    let test = "live_netsim_reordered_gamestate_fragments_recover";
    let Some(env) = live_env(test) else { return };
    let _guard = serial();
    let spec = ServerSpec::new("legacy", "oasis");
    let server = EtldedServer::start(&env, &spec);
    let proxy = NetsimProxy::start_with(
        server.addr,
        NetsimConfig {
            loss_percent: 0,
            base: Duration::from_millis(10),
            jitter: Duration::ZERO,
            seed: 0x0186_f4a9,
            fragment_order: FragmentOrder::ReverseFirst(1),
        },
    );
    let mut opts = SessionOptions::new(&format!("{test} [{}]", spec.label()), spec.sv_fps);
    opts.compare = false;
    opts.tolerate_protocol_errors = true;
    let mut s = LiveSession::connect(&env, proxy.addr, opts);
    s.wait_active(Duration::from_secs(60));
    s.run_for(2_000);
    let stats = proxy.finish();
    eprintln!(
        "[{test}] proxy {stats:?}; gamestates={} protocol_errors={:?}",
        s.gamestates, s.protocol_errors
    );
    assert!(
        stats.fragments_reordered > 0,
        "the gamestate was not fragmented / reordered: {stats:?}"
    );
    assert!(
        s.protocol_errors.is_empty(),
        "reordered fragments surfaced as Netchan / XOR / Huffman errors: {:?}",
        s.protocol_errors
    );
    assert!(
        s.disconnects.is_empty(),
        "disconnected: {:?}",
        s.disconnects
    );
    assert_eq!(
        s.gamestates, 1,
        "exactly the retransmitted gamestate was parsed"
    );
    assert_eq!(s.client.state(), etgold_net::ConnectionState::Active);
    s.assert_clean_cgame();
}

/// The proxy reorders the fragments of the first fragmented message only (no `etlded` needed).
#[test]
fn netsim_proxy_reverses_the_first_fragmented_message_only() {
    use std::net::UdpSocket;

    let server = UdpSocket::bind("127.0.0.1:0").expect("bind fake server");
    let client = UdpSocket::bind("127.0.0.1:0").expect("bind fake client");
    for socket in [&server, &client] {
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("read timeout");
    }
    let proxy = NetsimProxy::start_with(
        server.local_addr().expect("server addr"),
        NetsimConfig {
            loss_percent: 0,
            base: Duration::ZERO,
            jitter: Duration::ZERO,
            seed: 1,
            fragment_order: FragmentOrder::ReverseFirst(1),
        },
    );
    // The client speaks first so the proxy learns where to deliver downstream traffic.
    client.send_to(b"hello", proxy.addr).expect("client send");
    let mut buf = [0u8; 2048];
    let (_, back) = server.recv_from(&mut buf).expect("forwarded client packet");

    let fragment = |sequence: u32, start: u16, len: u16| {
        let mut datagram = (sequence | etgold_net::FRAGMENT_BIT).to_le_bytes().to_vec();
        datagram.extend_from_slice(&start.to_le_bytes());
        datagram.extend_from_slice(&len.to_le_bytes());
        datagram.extend_from_slice(&[0xAB; 8]);
        datagram
    };
    let full = u16::try_from(etgold_net::FRAGMENT_SIZE).expect("FRAGMENT_SIZE fits u16");
    for sequence in [5u32, 6] {
        for (start, len) in [(0, full), (full, full), (2 * full, 10)] {
            server
                .send_to(&fragment(sequence, start, len), back)
                .expect("server send");
        }
    }
    let mut received = Vec::new();
    for _ in 0..6 {
        let (n, _) = client.recv_from(&mut buf).expect("delivered fragment");
        assert!(n >= 8);
        let header = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
        let sequence = header & !etgold_net::FRAGMENT_BIT;
        received.push((sequence, u16::from_le_bytes([buf[4], buf[5]])));
    }
    let stats = proxy.finish();
    assert_eq!(
        received,
        vec![
            (5, 2 * full),
            (5, full),
            (5, 0),
            (6, 0),
            (6, full),
            (6, 2 * full),
        ]
    );
    assert_eq!(stats.fragments_reordered, 2, "{stats:?}");
}

/// `sv_allowDownload` is a per-test option, off by default.
#[test]
fn server_args_allow_downloads_only_when_requested() {
    let mut spec = ServerSpec::new("legacy", "oasis");
    assert_eq!(spec.backend, Backend::Etlded);
    assert!(spec.extra_server_args().contains("+set sv_allowDownload 0"));
    assert!(!spec.label().contains("sv_allowDownload"));
    spec.allow_download = true;
    let args = spec.extra_server_args();
    assert!(args.contains("+set sv_allowDownload 1"), "{args}");
    assert!(!args.contains("sv_allowDownload 0"), "{args}");
    assert!(spec.label().contains("sv_allowDownload=1"));
}
