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
//! into failures. Tests run serially (shared lock) to keep timing oracles stable. See
//! `docs/testing-live-harness.md` for the matrix and the exact commands.

#[allow(dead_code)]
mod live_support;

use std::time::Duration;

use live_support::{
    COVERT_STEN, EtldedServer, FragmentOrder, LiveSession, NetsimConfig, NetsimProxy, ServerSpec,
    SessionOptions, full_scenarios, live_env, mod_available, quick_scenarios, serial,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(45);
const SPAWN_TIMEOUT: Duration = Duration::from_secs(45);

/// Handshake -> spawn -> gameplay -> `map_restart` -> map change -> `reconnect` -> `disconnect`
/// with the prediction and clock oracles on every gameplay leg.
fn lifecycle(test: &str, spec: ServerSpec) {
    let Some(env) = live_env(test) else { return };
    if !mod_available(&env, test, spec.mod_name) {
        return;
    }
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

// Acceptance matrix: etmain + legacy, sv_pure 1, sv_fps 20/40, pmove_fixed 0/1.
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
    assert!(spec.extra_server_args().contains("+set sv_allowDownload 0"));
    assert!(!spec.label().contains("sv_allowDownload"));
    spec.allow_download = true;
    let args = spec.extra_server_args();
    assert!(args.contains("+set sv_allowDownload 1"), "{args}");
    assert!(!args.contains("sv_allowDownload 0"), "{args}");
    assert!(spec.label().contains("sv_allowDownload=1"));
}
