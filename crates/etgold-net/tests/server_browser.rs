//! Server browser backend (issue #61): master list parsing for IPv4/IPv6 entries with `EOT`,
//! block lists, and an end-to-end loopback refresh through [`BrowserService`].

use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use etgold_net::{
    BrowserConfig, BrowserEvent, BrowserService, OobPacket, PingState, ServerBrowser,
    ServerListKind, ServerSource, parse_oob_packet, parse_server_list,
};

fn list_packet(header: &str, entries: &[SocketAddr], eot: bool) -> Vec<u8> {
    let mut pkt = b"\xff\xff\xff\xff".to_vec();
    pkt.extend_from_slice(header.as_bytes());
    for a in entries {
        match a {
            SocketAddr::V4(a) => {
                pkt.push(b'\\');
                pkt.extend_from_slice(&a.ip().octets());
                pkt.extend_from_slice(&a.port().to_be_bytes());
            }
            SocketAddr::V6(a) => {
                pkt.push(b'/');
                pkt.extend_from_slice(&a.ip().octets());
                pkt.extend_from_slice(&a.port().to_be_bytes());
            }
        }
    }
    if eot {
        pkt.extend_from_slice(b"\\EOT\0\0\0");
    }
    pkt
}

#[test]
fn extended_list_mixes_ipv4_and_ipv6_until_eot() {
    let v4: SocketAddr = "203.0.113.5:27960".parse().unwrap();
    let v6: SocketAddr = "[2001:db8::dead:beef]:27961".parse().unwrap();
    let pkt = list_packet("getserversExtResponse", &[v4, v6], true);
    let list = parse_server_list(&pkt).unwrap();
    assert_eq!(list.kind, ServerListKind::Extended);
    assert_eq!(list.servers, vec![v4, v6]);
    assert!(list.complete);

    // A partial datagram (no EOT) is not complete; trailing truncated entries are dropped.
    let mut partial = list_packet("getserversExtResponse", &[v6], false);
    partial.extend_from_slice(b"/\x20\x01");
    let list = parse_server_list(&partial).unwrap();
    assert_eq!(list.servers, vec![v6]);
    assert!(!list.complete);

    // The standard response does not understand `/` IPv6 entries.
    let std_pkt = list_packet("getserversResponse", &[v4, v6], true);
    let list = parse_server_list(&std_pkt).unwrap();
    assert_eq!(list.kind, ServerListKind::Standard);
    assert_eq!(list.servers, vec![v4]);
}

#[test]
fn eot_lookalike_ipv4_address_is_not_a_terminator() {
    // 69.79.84.1 spells "EOT\x01".
    let tricky: SocketAddr = "69.79.84.1:27960".parse().unwrap();
    let pkt = list_packet("getserversResponse", &[tricky], true);
    let list = parse_server_list(&pkt).unwrap();
    assert_eq!(list.servers, vec![tricky]);
    assert!(list.complete);
}

#[test]
fn blocked_servers_response_is_classified() {
    let a: SocketAddr = "198.51.100.1:27960".parse().unwrap();
    let pkt = list_packet("getBlockedServersResponse", &[a], true);
    let from: SocketAddr = "127.0.0.1:27950".parse().unwrap();
    assert_eq!(
        parse_oob_packet(&pkt, from, 0).unwrap(),
        OobPacket::BlockedServersResponse(vec![a])
    );
    assert!(etgold_net::parse_getservers_response(&pkt).is_err());
}

fn udp() -> UdpSocket {
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    sock.set_nonblocking(true).unwrap();
    sock
}

fn recv_from(sock: &UdpSocket) -> Option<(Vec<u8>, SocketAddr)> {
    let mut buf = [0u8; 2048];
    sock.recv_from(&mut buf)
        .ok()
        .map(|(n, from)| (buf[..n].to_vec(), from))
}

fn oob(text: &str) -> Vec<u8> {
    let mut pkt = b"\xff\xff\xff\xff".to_vec();
    pkt.extend_from_slice(text.as_bytes());
    pkt
}

/// Global refresh over loopback with the block list and IPv6 enabled (issue #186): the master's
/// list streams end with `EOT`, the block list only counts from the block-list master, blocked
/// servers are never pinged, and the refresh reports `MasterFinished` then `RefreshComplete`.
#[test]
fn loopback_refresh_lists_blocks_pings_and_completes() {
    let master = udp();
    let block_master = udp();
    let stranger = udp();
    let good = udp();
    let bad = udp();
    let good_addr = good.local_addr().unwrap();
    let bad_addr = bad.local_addr().unwrap();
    let master_addr = master.local_addr().unwrap();

    let mut svc = BrowserService::new(BrowserConfig {
        masters: vec![master_addr.to_string()],
        block_list_master: Some(block_master.local_addr().unwrap().to_string()),
        ipv6: true,
        status_timeout: Duration::from_millis(300),
        ..BrowserConfig::default()
    })
    .unwrap();
    let dual_stack = svc.browser().config().ipv6;
    let started = Instant::now();
    svc.refresh_global();

    let deadline = started + Duration::from_secs(5);
    let mut events = Vec::new();
    let mut block_answered = false;
    let mut master_queries: Vec<(String, SocketAddr)> = Vec::new();
    let mut master_answered = false;
    let wanted_queries = 1 + usize::from(dual_stack);
    while Instant::now() < deadline && !events.contains(&BrowserEvent::RefreshComplete) {
        events.extend(svc.poll(Instant::now()));
        if let Some((pkt, from)) = recv_from(&block_master) {
            assert!(pkt[4..].starts_with(b"getBlockedServers"), "{pkt:?}");
            // A stranger racing the master tries to block the good server: ignored.
            let spoof = list_packet("getBlockedServersResponse", &[good_addr], true);
            stranger.send_to(&spoof, from).unwrap();
            let blocked = list_packet("getBlockedServersResponse", &[bad_addr], true);
            block_master.send_to(&blocked, from).unwrap();
            block_answered = true;
        }
        if let Some((pkt, from)) = recv_from(&master) {
            master_queries.push((String::from_utf8_lossy(&pkt[4..]).into_owned(), from));
        }
        // Answer the master only once the block list is out, so it is applied first.
        if block_answered && !master_answered && master_queries.len() == wanted_queries {
            for (query, from) in &master_queries {
                let reply = if query.starts_with("getserversExt") {
                    list_packet("getserversExtResponse", &[], true)
                } else {
                    list_packet("getserversResponse", &[good_addr, bad_addr], true)
                };
                master.send_to(&reply, *from).unwrap();
            }
            master_answered = true;
        }
        if let Some((pkt, from)) = recv_from(&good)
            && let Some(challenge) = pkt[4..].strip_prefix(b"getinfo ")
        {
            // `SVC_Info` echoes the browser's challenge.
            let challenge = String::from_utf8_lossy(challenge).into_owned();
            let reply = oob(&format!(
                "infoResponse\n\\challenge\\{challenge}\\hostname\\Loopback\\protocol\\84"
            ));
            good.send_to(&reply, from).unwrap();
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let elapsed_ms = u32::try_from(started.elapsed().as_millis()).unwrap();

    assert!(recv_from(&bad).is_none(), "blocked: never pinged");
    let queries: Vec<&str> = master_queries.iter().map(|(q, _)| q.as_str()).collect();
    let standard = queries.iter().any(|q| q.starts_with("getservers 84"));
    assert!(standard, "{queries:?}");
    if dual_stack {
        assert!(
            queries
                .iter()
                .any(|q| q.starts_with("getserversExt et 84 ipv6"))
        );
    }

    let ping_ms = events.iter().find_map(|e| match e {
        BrowserEvent::ServerInfo { address, ping_ms } if *address == good_addr => Some(*ping_ms),
        _ => None,
    });
    let ping_ms = ping_ms.expect("good server pinged");
    assert!(ping_ms <= elapsed_ms, "{ping_ms} > {elapsed_ms}");
    let finished = BrowserEvent::MasterFinished {
        master: master_addr,
        servers: 2,
        timed_out: false,
    };
    assert!(events.contains(&finished), "{events:?}");
    assert!(events.contains(&BrowserEvent::ServerAdded(good_addr)));
    assert!(events.contains(&BrowserEvent::ServerAdded(bad_addr)));
    assert!(!events.contains(&BrowserEvent::PingTimedOut(good_addr)));
    assert_eq!(events.last(), Some(&BrowserEvent::RefreshComplete));
    assert!(!svc.is_refreshing());

    let row = svc.browser().server(good_addr).unwrap();
    assert!(!row.blocked, "the stranger's block list was ignored");
    assert_eq!(row.ping, PingState::Replied(ping_ms));
    assert_eq!(
        row.info.as_ref().and_then(|i| i.get("hostname")),
        Some("Loopback")
    );
    let blocked = svc.browser().server(bad_addr).unwrap();
    assert!(blocked.blocked);
    assert_eq!(blocked.ping, PingState::Skipped);

    // `getstatus <challenge>`: the reply must echo the challenge; silence times out.
    let t0 = Instant::now();
    svc.request_status(good_addr, t0);
    svc.request_status(bad_addr, t0);
    let deadline = t0 + Duration::from_secs(3);
    let mut status_events = Vec::new();
    while Instant::now() < deadline && status_events.len() < 2 {
        status_events.extend(svc.poll(Instant::now()));
        if let Some((pkt, from)) = recv_from(&good) {
            let challenge = String::from_utf8_lossy(&pkt[4..]).into_owned();
            let challenge = challenge.strip_prefix("getstatus ").expect("getstatus");
            // A reply with the wrong challenge is dropped, the real one is accepted.
            let forged = oob("statusResponse\n\\challenge\\nope\\sv_hostname\\Forged\n");
            good.send_to(&forged, from).unwrap();
            let reply = oob(&format!(
                "statusResponse\n\\challenge\\{challenge}\\sv_hostname\\Loopback\n7 25 \"Bot\"\n"
            ));
            good.send_to(&reply, from).unwrap();
        }
        let _ = recv_from(&bad);
        std::thread::sleep(Duration::from_millis(2));
    }
    let status = status_events.iter().find_map(|e| match e {
        BrowserEvent::Status(s) => Some(s),
        _ => None,
    });
    let status = status.expect("statusResponse event");
    assert_eq!(status.address, good_addr);
    assert_eq!(status.info.get("sv_hostname"), Some("Loopback"));
    assert_eq!(status.players.len(), 1);
    let player = &status.players[0];
    assert_eq!((player.score, player.ping), (7, 25));
    assert!(status_events.contains(&BrowserEvent::StatusTimedOut(bad_addr)));
    let row = svc.browser().server(good_addr).unwrap();
    assert_eq!(row.status.as_ref(), Some(status));
}

/// `localservers` (sans I/O): broadcast `getinfo` to every LAN port, accept challenge-echoing
/// replies as LAN rows, ignore forged ones, and complete once `cl_maxPing` elapsed.
#[test]
fn lan_refresh_accepts_challenge_echoing_replies_and_completes() {
    let mut b = ServerBrowser::new(BrowserConfig {
        ipv6: false,
        lan_base_port: 27960,
        lan_port_count: 2,
        max_ping: Duration::from_millis(200),
        ..BrowserConfig::default()
    });
    let t0 = Instant::now();
    b.refresh_lan(t0);
    let out = b.take_outgoing();
    let query = oob(&format!("getinfo {}", b.challenge()));
    // Two rounds over every LAN port, IPv4 broadcast only (IPv6 disabled).
    let ports: Vec<u16> = out.iter().map(|d| d.to.port()).collect();
    assert_eq!(ports, vec![27960, 27961, 27960, 27961]);
    for d in &out {
        assert_eq!(d.to.ip(), IpAddr::from([255, 255, 255, 255]));
        assert_eq!(d.payload, query);
    }

    let lan: SocketAddr = "192.168.1.20:27961".parse().unwrap();
    let forged: SocketAddr = "192.168.1.66:27960".parse().unwrap();
    let info = |challenge: &str| {
        let text = format!("infoResponse\n\\challenge\\{challenge}\\hostname\\LAN\\protocol\\84");
        oob(&text)
    };
    let challenge = b.challenge().to_owned();
    assert!(!b.handle_packet(forged, &info("wrong"), t0));
    assert!(b.handle_packet(lan, &info(&challenge), t0 + Duration::from_millis(4)));
    let row = b.server(lan).unwrap();
    assert_eq!(row.source, ServerSource::Lan);
    assert_eq!(row.ping_ms(), Some(4));
    assert!(b.server(forged).is_none());

    b.poll(t0 + Duration::from_millis(50));
    assert!(b.is_refreshing(), "LAN window still open");
    b.poll(t0 + Duration::from_millis(250));
    let events = b.take_events();
    assert!(events.contains(&BrowserEvent::ServerAdded(lan)));
    assert!(events.contains(&BrowserEvent::ServerInfo {
        address: lan,
        ping_ms: 4
    }));
    assert_eq!(events.last(), Some(&BrowserEvent::RefreshComplete));
    assert!(!b.is_refreshing());
}
