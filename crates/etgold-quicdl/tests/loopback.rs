//! End to end over loopback: a simulated game loop shares its UDP socket with QuicDL, game
//! datagrams keep arriving in order before and after the router takes over, and a pak downloads,
//! verifies and lands in `dlcache`.

use std::collections::HashMap;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use etgold_quicdl::{
    QuicDlError, QuicDlOffer, QuicDlPolicy, QuicDlServer, QuicDlSession, ResponseStatus,
    download_pk3, is_quicdl_datagram, parse_offer,
};
use etgold_vfs::{Pk3DownloadTarget, pk3_file_checksum};

const CLIENT_NUM: u16 = 3;
const CHALLENGE: i32 = 0x1234_5678;
const PAK: &str = "etmain/test_map.pk3";

struct TestPolicy {
    pak: PathBuf,
}

impl QuicDlPolicy for TestPolicy {
    fn authorize(&self, client_num: u16, challenge: i32, peer: IpAddr) -> bool {
        client_num == CLIENT_NUM && challenge == CHALLENGE && peer.to_canonical().is_loopback()
    }

    fn resolve(&self, name: &str) -> Option<PathBuf> {
        name.eq_ignore_ascii_case(PAK).then(|| self.pak.clone())
    }

    fn rate_kbps(&self) -> u32 {
        0
    }
}

struct MultiPakPolicy {
    paks: HashMap<String, PathBuf>,
}

impl QuicDlPolicy for MultiPakPolicy {
    fn authorize(&self, client_num: u16, challenge: i32, peer: IpAddr) -> bool {
        client_num == CLIENT_NUM && challenge == CHALLENGE && peer.to_canonical().is_loopback()
    }

    fn resolve(&self, name: &str) -> Option<PathBuf> {
        self.paks.get(&name.to_ascii_lowercase()).cloned()
    }

    fn rate_kbps(&self) -> u32 {
        0
    }
}

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("etgold-quicdl-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A pk3 with one stored entry of pseudo-random bytes.
fn write_pak(path: &Path, len: usize) {
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let data: Vec<u8> = (0..len)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 56) as u8
        })
        .collect();
    let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    zip.start_file("maps/test_map.bsp", options).unwrap();
    zip.write_all(&data).unwrap();
    zip.finish().unwrap();
}

/// The game server's frame loop: reads the socket itself until QuicDL routes it, records every
/// game datagram.
fn run_game_loop(
    socket: UdpSocket,
    mut quicdl: QuicDlServer,
    stop: Arc<AtomicBool>,
    game: Arc<Mutex<Vec<Vec<u8>>>>,
) -> thread::JoinHandle<bool> {
    thread::spawn(move || {
        let mut buf = [0u8; 2048];
        while !stop.load(Ordering::Relaxed) {
            if quicdl.is_routing() {
                while let Some((datagram, _)) = quicdl.recv_game() {
                    game.lock().unwrap().push(datagram.to_vec());
                }
            } else {
                while let Ok((len, from)) = socket.recv_from(&mut buf) {
                    if !quicdl.intercept(&buf[..len], from) {
                        game.lock().unwrap().push(buf[..len].to_vec());
                    }
                    if quicdl.is_routing() {
                        break;
                    }
                }
            }
            thread::sleep(Duration::from_millis(5));
        }
        quicdl.is_routing()
    })
}

fn wait_for(game: &Mutex<Vec<Vec<u8>>>, count: usize) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while game.lock().unwrap().len() < count {
        assert!(
            Instant::now() < deadline,
            "game datagrams were not delivered"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn downloads_over_the_shared_game_port_and_keeps_game_traffic_flowing() {
    let server_dir = temp_dir("server");
    let home = temp_dir("home");
    let pak_path = server_dir.join("test_map.pk3");
    write_pak(&pak_path, 3 * 1024 * 1024 + 777);
    let checksum = pk3_file_checksum(&pak_path).unwrap();

    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    socket.set_nonblocking(true).unwrap();
    let server_addr = socket.local_addr().unwrap();
    let quicdl = QuicDlServer::start(
        &socket,
        Arc::new(TestPolicy {
            pak: pak_path.clone(),
        }),
    )
    .unwrap();
    let fingerprint = parse_offer(&quicdl.offer()).expect("offer parses");
    assert_eq!(&fingerprint, quicdl.fingerprint());

    let stop = Arc::new(AtomicBool::new(false));
    let game = Arc::new(Mutex::new(Vec::new()));
    let game_loop = run_game_loop(socket, quicdl, Arc::clone(&stop), Arc::clone(&game));

    // Game traffic before QuicDL is read by the game loop itself.
    let player = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    player
        .send_to(b"\xff\xff\xff\xffgetinfo", server_addr)
        .unwrap();
    wait_for(&game, 1);

    let offer = QuicDlOffer {
        server: server_addr,
        fingerprint,
        client_num: CLIENT_NUM,
        challenge: CHALLENGE,
    };
    let target = Pk3DownloadTarget {
        remote: PAK,
        local: "etmain/dlcache/test_map.pk3",
        expected_size: None,
        expected_checksum: Some(checksum),
    };
    let cancel = AtomicBool::new(false);
    let mut last_progress = 0;
    let path = download_pk3(&offer, &target, &home, 64 << 20, &cancel, &mut |p| {
        assert!(p.bytes_received >= last_progress);
        last_progress = p.bytes_received;
    })
    .expect("QuicDL download");
    assert_eq!(path, home.join("etmain/dlcache/test_map.pk3"));
    assert_eq!(
        std::fs::read(&path).unwrap(),
        std::fs::read(&pak_path).unwrap()
    );
    assert_eq!(last_progress, std::fs::metadata(&pak_path).unwrap().len());

    // Now routed: game datagrams still arrive, in order, and QUIC never leaks into them.
    for i in 0..20u8 {
        player.send_to(&[i, 0, 0, 0, 0xAB], server_addr).unwrap();
    }
    wait_for(&game, 21);
    {
        let game = game.lock().unwrap();
        assert!(game.iter().all(|d| !is_quicdl_datagram(d)));
        let routed: Vec<u8> = game[1..].iter().map(|d| d[0]).collect();
        assert_eq!(routed, (0..20).collect::<Vec<u8>>());
    }

    // Wrong challenge and unknown paks are refused, without touching the destination.
    let wrong = QuicDlOffer {
        challenge: CHALLENGE ^ 1,
        ..offer
    };
    let other = Pk3DownloadTarget {
        local: "etmain/dlcache/other.pk3",
        ..target
    };
    match download_pk3(&wrong, &other, &home, 64 << 20, &cancel, &mut |_| {}) {
        Err(QuicDlError::Refused { status, .. }) => {
            assert_eq!(status, ResponseStatus::Unauthorized)
        }
        other => panic!("expected Unauthorized, got {other:?}"),
    }
    let missing = Pk3DownloadTarget {
        remote: "etmain/missing.pk3",
        ..other
    };
    match download_pk3(&offer, &missing, &home, 64 << 20, &cancel, &mut |_| {}) {
        Err(QuicDlError::Refused { status, .. }) => assert_eq!(status, ResponseStatus::NotFound),
        other => panic!("expected NotFound, got {other:?}"),
    }
    assert!(!home.join("etmain/dlcache/other.pk3").exists());
    assert!(!home.join("etmain/dlcache/other.pk3.tmp").exists());

    // A mismatching checksum is caught by the shared pak verification.
    let wrong_sum = Pk3DownloadTarget {
        local: "etmain/dlcache/bad.pk3",
        expected_checksum: Some(checksum ^ 1),
        ..target
    };
    let err = download_pk3(&offer, &wrong_sum, &home, 64 << 20, &cancel, &mut |_| {})
        .expect_err("checksum mismatch");
    assert!(err.is_checksum_mismatch(), "{err}");
    assert!(!home.join("etmain/dlcache/bad.pk3").exists());

    stop.store(true, Ordering::Relaxed);
    assert!(game_loop.join().unwrap(), "router took over the socket");
    let _ = std::fs::remove_dir_all(&server_dir);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn session_reuses_connection_across_multiple_paks() {
    let server_dir = temp_dir("session-server");
    let home = temp_dir("session-home");

    // 5 paks exceeds the server's `MAX_STREAMS = 4` concurrent stream cap, verifying sequential
    // streams replenish cleanly on a single persistent QUIC connection.
    let mut paks = HashMap::new();
    let mut expected = Vec::new();
    for idx in 0..5usize {
        let remote = format!("etmain/pack_{idx}.pk3");
        let path = server_dir.join(format!("pack_{idx}.pk3"));
        write_pak(&path, 128 * 1024 + idx * 1_337);
        let checksum = pk3_file_checksum(&path).unwrap();
        paks.insert(remote.clone(), path.clone());
        expected.push((remote, path, checksum));
    }

    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    socket.set_nonblocking(true).unwrap();
    let server_addr = socket.local_addr().unwrap();
    let quicdl = QuicDlServer::start(&socket, Arc::new(MultiPakPolicy { paks })).unwrap();
    let fingerprint = *quicdl.fingerprint();

    let stop = Arc::new(AtomicBool::new(false));
    let game = Arc::new(Mutex::new(Vec::new()));
    let game_loop = run_game_loop(socket, quicdl, Arc::clone(&stop), game);

    let offer = QuicDlOffer {
        server: server_addr,
        fingerprint,
        client_num: CLIENT_NUM,
        challenge: CHALLENGE,
    };
    let cancel = AtomicBool::new(false);
    let mut session = QuicDlSession::new(offer).expect("create session");
    assert_eq!(session.offer(), offer);
    assert!(!session.is_connected());

    let mut conn_id = None;
    for (idx, (remote, server_path, checksum)) in expected.iter().enumerate() {
        let local = format!("etmain/dlcache/pack_{idx}.pk3");
        let target = Pk3DownloadTarget {
            remote,
            local: &local,
            expected_size: None,
            expected_checksum: Some(*checksum),
        };
        let path = session
            .download_pk3(&target, &home, 64 << 20, &cancel, &mut |_| {})
            .expect("session download");
        assert_eq!(path, home.join(&local));
        assert_eq!(
            std::fs::read(&path).unwrap(),
            std::fs::read(server_path).unwrap()
        );
        assert!(session.is_connected());
        let id = session.connection_id().expect("active connection id");
        if let Some(first_id) = conn_id {
            assert_eq!(id, first_id, "expected QUIC connection reuse across paks");
        } else {
            conn_id = Some(id);
        }
    }

    // A refusal does not tear down the reusable connection.
    let missing = Pk3DownloadTarget {
        remote: "etmain/does_not_exist.pk3",
        local: "etmain/dlcache/does_not_exist.pk3",
        expected_size: None,
        expected_checksum: None,
    };
    match session.download_pk3(&missing, &home, 64 << 20, &cancel, &mut |_| {}) {
        Err(QuicDlError::Refused { status, .. }) => assert_eq!(status, ResponseStatus::NotFound),
        other => panic!("expected NotFound, got {other:?}"),
    }
    assert_eq!(session.connection_id(), conn_id);

    // Downloading again after a refusal still reuses the same connection.
    let (remote, server_path, checksum) = &expected[0];
    let retry_target = Pk3DownloadTarget {
        remote,
        local: "etmain/dlcache/pack_0_again.pk3",
        expected_size: None,
        expected_checksum: Some(*checksum),
    };
    let retry_path = session
        .download_pk3(&retry_target, &home, 64 << 20, &cancel, &mut |_| {})
        .expect("reuse after refusal");
    assert_eq!(
        std::fs::read(&retry_path).unwrap(),
        std::fs::read(server_path).unwrap()
    );
    assert_eq!(session.connection_id(), conn_id);

    drop(session);
    stop.store(true, Ordering::Relaxed);
    assert!(game_loop.join().unwrap());
    let _ = std::fs::remove_dir_all(&server_dir);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn direct_demux_downloads_without_taking_over_socket() {
    let server_dir = temp_dir("demux-server");
    let home = temp_dir("demux-home");
    let pak_path = server_dir.join("test_map.pk3");
    write_pak(&pak_path, 512 * 1024 + 321);
    let checksum = pk3_file_checksum(&pak_path).unwrap();

    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    socket.set_nonblocking(true).unwrap();
    let server_addr = socket.local_addr().unwrap();
    let quicdl = QuicDlServer::start(
        &socket,
        Arc::new(TestPolicy {
            pak: pak_path.clone(),
        }),
    )
    .unwrap();
    let fingerprint = *quicdl.fingerprint();

    let stop = Arc::new(AtomicBool::new(false));
    let game = Arc::new(Mutex::new(Vec::new()));
    let stop_flag = Arc::clone(&stop);
    let game_log = Arc::clone(&game);
    let game_loop = thread::spawn(move || {
        let mut buf = [0u8; 2048];
        while !stop_flag.load(Ordering::Relaxed) {
            while let Ok((len, from)) = socket.recv_from(&mut buf) {
                if !quicdl.feed_quic_datagram(&buf[..len], from) {
                    game_log.lock().unwrap().push(buf[..len].to_vec());
                }
            }
            thread::sleep(Duration::from_millis(1));
        }
        quicdl.is_routing()
    });

    let player = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    player
        .send_to(b"\xff\xff\xff\xffgetinfo", server_addr)
        .unwrap();
    wait_for(&game, 1);

    let offer = QuicDlOffer {
        server: server_addr,
        fingerprint,
        client_num: CLIENT_NUM,
        challenge: CHALLENGE,
    };
    let target = Pk3DownloadTarget {
        remote: PAK,
        local: "etmain/dlcache/test_map.pk3",
        expected_size: None,
        expected_checksum: Some(checksum),
    };
    let cancel = AtomicBool::new(false);
    let mut session = QuicDlSession::new(offer).expect("create session");
    let path = session
        .download_pk3(&target, &home, 64 << 20, &cancel, &mut |_| {})
        .expect("direct demux download");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        std::fs::read(&pak_path).unwrap()
    );

    for i in 0..10u8 {
        player.send_to(&[i, 0, 0, 0, 0xCD], server_addr).unwrap();
    }
    wait_for(&game, 11);
    {
        let game = game.lock().unwrap();
        assert!(game.iter().all(|d| !is_quicdl_datagram(d)));
        let seq: Vec<u8> = game[1..].iter().map(|d| d[0]).collect();
        assert_eq!(seq, (0..10).collect::<Vec<u8>>());
    }

    drop(session);
    stop.store(true, Ordering::Relaxed);
    assert!(
        !game_loop.join().unwrap(),
        "direct demux must never hand off socket ownership to route()"
    );
    let _ = std::fs::remove_dir_all(&server_dir);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn rejects_mismatched_fingerprint_and_closes_unauthorized_connection() {
    let server_dir = temp_dir("auth-server");
    let home = temp_dir("auth-home");
    let pak_path = server_dir.join("test_map.pk3");
    write_pak(&pak_path, 64 * 1024);
    let checksum = pk3_file_checksum(&pak_path).unwrap();

    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    socket.set_nonblocking(true).unwrap();
    let server_addr = socket.local_addr().unwrap();
    let quicdl = QuicDlServer::start(&socket, Arc::new(TestPolicy { pak: pak_path })).unwrap();
    let fingerprint = *quicdl.fingerprint();

    let stop = Arc::new(AtomicBool::new(false));
    let game = Arc::new(Mutex::new(Vec::new()));
    let game_loop = run_game_loop(socket, quicdl, Arc::clone(&stop), game);

    let target = Pk3DownloadTarget {
        remote: PAK,
        local: "etmain/dlcache/auth_test.pk3",
        expected_size: None,
        expected_checksum: Some(checksum),
    };
    let cancel = AtomicBool::new(false);

    // Mismatched SHA-256 certificate fingerprint must fail handshake without leaving `.tmp` or
    // the destination file behind.
    let mut bad_fingerprint = fingerprint;
    bad_fingerprint[0] ^= 0xFF;
    let bad_fp_offer = QuicDlOffer {
        server: server_addr,
        fingerprint: bad_fingerprint,
        client_num: CLIENT_NUM,
        challenge: CHALLENGE,
    };
    match download_pk3(
        &bad_fp_offer,
        &target,
        &home,
        64 << 20,
        &cancel,
        &mut |_| {},
    ) {
        Err(QuicDlError::Connection(_)) => {}
        other => panic!("expected Connection error for mismatched fingerprint, got {other:?}"),
    }
    assert!(!home.join("etmain/dlcache/auth_test.pk3").exists());
    assert!(!home.join("etmain/dlcache/auth_test.pk3.tmp").exists());

    // An unauthorized request must be refused and the server must close the QUIC connection so a
    // subsequent request cannot reuse the same connection ID.
    let unauth_offer = QuicDlOffer {
        server: server_addr,
        fingerprint,
        client_num: CLIENT_NUM,
        challenge: CHALLENGE ^ 1,
    };
    let mut session = QuicDlSession::new(unauth_offer).expect("create unauthorized session");
    match session.download_pk3(&target, &home, 64 << 20, &cancel, &mut |_| {}) {
        Err(QuicDlError::Refused { status, .. }) => {
            assert_eq!(status, ResponseStatus::Unauthorized);
        }
        other => panic!("expected Unauthorized, got {other:?}"),
    }
    let first_conn_id = session.connection_id();
    thread::sleep(Duration::from_millis(400));
    match session.download_pk3(&target, &home, 64 << 20, &cancel, &mut |_| {}) {
        Err(QuicDlError::Refused { status, .. }) => {
            assert_eq!(status, ResponseStatus::Unauthorized);
        }
        other => panic!("expected Unauthorized on retry, got {other:?}"),
    }
    assert!(
        session.connection_id() != first_conn_id || first_conn_id.is_none(),
        "server must close unauthorized QUIC connections instead of allowing reuse"
    );
    assert!(!home.join("etmain/dlcache/auth_test.pk3").exists());
    assert!(!home.join("etmain/dlcache/auth_test.pk3.tmp").exists());

    drop(session);
    stop.store(true, Ordering::Relaxed);
    assert!(game_loop.join().unwrap());
    let _ = std::fs::remove_dir_all(&server_dir);
    let _ = std::fs::remove_dir_all(&home);
}
