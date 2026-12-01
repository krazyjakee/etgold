use etgold_cvar::{CvarFlags, CvarRegistry};

use super::config::CL_MAXPING;
use super::*;

fn v4(a: [u8; 4], port: u16) -> SocketAddr {
    SocketAddr::from((a, port))
}

fn master_list(header: &str, v4s: &[SocketAddr], v6s: &[SocketAddr], eot: bool) -> Vec<u8> {
    let mut pkt = b"\xff\xff\xff\xff".to_vec();
    pkt.extend_from_slice(header.as_bytes());
    for a in v4s {
        let SocketAddr::V4(a) = a else { unreachable!() };
        pkt.push(b'\\');
        pkt.extend_from_slice(&a.ip().octets());
        pkt.extend_from_slice(&a.port().to_be_bytes());
    }
    for a in v6s {
        let SocketAddr::V6(a) = a else { unreachable!() };
        pkt.push(b'/');
        pkt.extend_from_slice(&a.ip().octets());
        pkt.extend_from_slice(&a.port().to_be_bytes());
    }
    if eot {
        pkt.extend_from_slice(b"\\EOT\0\0\0");
    }
    pkt
}

fn info(challenge: &str, host: &str) -> Vec<u8> {
    let mut v = b"\xff\xff\xff\xff".to_vec();
    v.extend_from_slice(
        format!("infoResponse\n\\challenge\\{challenge}\\hostname\\{host}\\mapname\\oasis")
            .as_bytes(),
    );
    v
}

#[test]
fn global_refresh_queries_masters_per_family() {
    let mut b = ServerBrowser::default();
    let m4 = v4([1, 2, 3, 4], PORT_MASTER);
    let m6: SocketAddr = "[2001:db8::1]:27950".parse().unwrap();
    let t0 = Instant::now();
    b.refresh_global(&[m4, m6], Some(m4), t0);
    let out = b.take_outgoing();
    let texts: Vec<(SocketAddr, String)> = out
        .iter()
        .map(|d| (d.to, String::from_utf8_lossy(&d.payload[4..]).into_owned()))
        .collect();
    assert!(texts.contains(&(m4, "getservers 84 full empty".to_owned())));
    assert!(texts.contains(&(m6, "getserversExt et 84 full empty".to_owned())));
    assert!(texts.contains(&(m4, "getBlockedServers 84".to_owned())));
    // IPv4 masters also get an `ipv6` extended query so IPv6-only servers are listed.
    assert!(texts.contains(&(m4, "getserversExt et 84 ipv6 full empty".to_owned())));
    assert_eq!(texts.len(), 4, "{texts:?}");

    // IPv4-only client: plain `getservers`, IPv6 masters skipped.
    let mut b = ServerBrowser::new(BrowserConfig {
        ipv6: false,
        ..BrowserConfig::default()
    });
    b.refresh_global(&[m4, m6], None, t0);
    let out = b.take_outgoing();
    assert_eq!(out.len(), 1);
    assert!(out[0].payload.ends_with(b"getservers 84 full empty"));
}

#[test]
fn master_lists_dedupe_and_complete() {
    let mut b = ServerBrowser::default();
    let m1 = v4([1, 1, 1, 1], PORT_MASTER);
    let m2 = v4([2, 2, 2, 2], PORT_MASTER);
    let t0 = Instant::now();
    b.refresh_global(&[m1, m2], None, t0);
    b.take_outgoing();

    let s1 = v4([10, 0, 0, 1], 27960);
    let s2 = v4([10, 0, 0, 2], 27961);
    let s6: SocketAddr = "[2001:db8::42]:27960".parse().unwrap();
    assert!(b.handle_packet(
        m1,
        &master_list("getserversResponse", &[s1, s2], &[], false),
        t0
    ));
    assert!(b.handle_packet(
        m2,
        &master_list("getserversExtResponse", &[s1], &[s6], true),
        t0
    ));
    // Dual-stack: m2 also owes the `getservers` stream before it is finished.
    assert!(!b.take_events().iter().any(|e| matches!(
        e,
        BrowserEvent::MasterFinished { master, .. } if *master == m2
    )));
    assert!(b.handle_packet(m2, &master_list("getserversResponse", &[], &[], true), t0));
    // Spoofed list from a non-master is ignored.
    b.handle_packet(
        v4([6, 6, 6, 6], 1),
        &master_list("getserversResponse", &[v4([9, 9, 9, 9], 1)], &[], true),
        t0,
    );
    let addrs: Vec<_> = b.servers().iter().map(|s| s.address).collect();
    assert_eq!(addrs, vec![s1, s2, s6]);
    let ev = b.take_events();
    assert!(ev.contains(&BrowserEvent::MasterFinished {
        master: m2,
        servers: 2,
        timed_out: false
    }));
    assert!(b.is_refreshing());
}

#[test]
fn pings_are_batched_rate_limited_and_time_out() {
    let cfg = BrowserConfig {
        max_in_flight: 2,
        max_pings_per_poll: 8,
        ..BrowserConfig::default()
    };
    let mut b = ServerBrowser::new(cfg);
    let t0 = Instant::now();
    let addrs: Vec<_> = (1..=3).map(|i| v4([10, 0, 0, i], 27960)).collect();
    for a in &addrs {
        b.add_server(*a, ServerSource::Manual);
    }
    b.poll(t0);
    let sent = b.take_outgoing();
    assert_eq!(sent.len(), 2, "concurrency limit");
    let query = format!("getinfo {}", b.challenge());
    assert!(sent.iter().all(|d| d.payload.ends_with(query.as_bytes())));

    // First server answers after 42 ms, freeing a slot for the third.
    let t1 = t0 + Duration::from_millis(42);
    let ch = b.challenge().to_owned();
    assert!(b.handle_packet(addrs[0], &info(&ch, "one"), t1));
    b.poll(t1);
    let sent = b.take_outgoing();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].to, addrs[2]);
    assert_eq!(b.server(addrs[0]).unwrap().ping_ms(), Some(42));
    assert_eq!(
        b.server(addrs[0])
            .unwrap()
            .info
            .as_ref()
            .unwrap()
            .get("hostname"),
        Some("one")
    );

    // Second times out at cl_maxPing (800 ms); third replies just in time.
    let t2 = t0 + Duration::from_millis(800);
    b.handle_packet(
        addrs[2],
        &info(&ch, "three"),
        t1 + Duration::from_millis(700),
    );
    b.poll(t2);
    assert_eq!(b.server(addrs[1]).unwrap().ping, PingState::TimedOut);
    assert_eq!(b.server(addrs[2]).unwrap().ping_ms(), Some(700));
    let ev = b.take_events();
    assert!(ev.contains(&BrowserEvent::PingTimedOut(addrs[1])));
    assert!(ev.contains(&BrowserEvent::RefreshComplete));
    assert!(!b.is_refreshing());
}

#[test]
fn per_poll_rate_limit() {
    let cfg = BrowserConfig {
        max_in_flight: 100,
        max_pings_per_poll: 3,
        ..BrowserConfig::default()
    };
    let mut b = ServerBrowser::new(cfg);
    for i in 1..=10 {
        b.add_server(v4([10, 0, 1, i], 27960), ServerSource::Global);
    }
    let t0 = Instant::now();
    b.poll(t0);
    assert_eq!(b.take_outgoing().len(), 3);
    b.poll(t0);
    assert_eq!(b.take_outgoing().len(), 3);
    assert_eq!(b.pending_pings(), 10);
}

#[test]
fn master_timeout_and_block_list() {
    let mut b = ServerBrowser::default();
    let m = v4([1, 1, 1, 1], PORT_MASTER);
    let t0 = Instant::now();
    b.refresh_global(&[m], Some(m), t0);
    b.take_outgoing();
    let bad = v4([10, 0, 0, 66], 27960);
    let good = v4([10, 0, 0, 7], 27960);
    b.handle_packet(
        m,
        &master_list("getserversResponse", &[bad, good], &[], false),
        t0,
    );
    b.handle_packet(
        m,
        &master_list("getBlockedServersResponse", &[bad], &[], true),
        t0,
    );
    assert!(b.server(bad).unwrap().blocked);
    b.poll(t0);
    let sent: Vec<_> = b.take_outgoing().into_iter().map(|d| d.to).collect();
    assert_eq!(sent, vec![good], "blocked servers are not pinged");
    b.poll(t0 + Duration::from_secs(3));
    let ev = b.take_events();
    assert!(ev.contains(&BrowserEvent::ServerBlocked(bad)));
    assert!(ev.contains(&BrowserEvent::MasterFinished {
        master: m,
        servers: 2,
        timed_out: true
    }));
}

#[test]
fn lan_discovery_broadcasts_and_accepts_replies() {
    let mut b = ServerBrowser::default();
    let t0 = Instant::now();
    b.refresh_lan(t0);
    let out = b.take_outgoing();
    // 2 rounds x 4 ports x (broadcast + multicast).
    assert_eq!(out.len(), 16);
    let ports: HashSet<u16> = out.iter().map(|d| d.to.port()).collect();
    assert_eq!(ports, (27960..=27963).collect());
    assert!(out.iter().any(|d| d.to == v4([255, 255, 255, 255], 27961)));
    assert!(
        out.iter()
            .any(|d| d.to.ip() == IpAddr::V6(NET_MULTICAST_IP6))
    );

    let ch = b.challenge().to_owned();
    let lan = v4([192, 168, 1, 20], 27960);
    assert!(b.handle_packet(lan, &info(&ch, "lan box"), t0 + Duration::from_millis(3)));
    let row = b.server(lan).unwrap();
    assert_eq!(row.source, ServerSource::Lan);
    assert_eq!(row.ping_ms(), Some(3));
    b.poll(t0 + Duration::from_millis(10));
    assert!(b.take_outgoing().is_empty(), "LAN reply is not re-pinged");

    // After the window, unsolicited infoResponses are ignored.
    b.poll(t0 + Duration::from_secs(1));
    assert!(!b.handle_packet(
        v4([192, 168, 1, 21], 27960),
        &info(&ch, "x"),
        t0 + Duration::from_secs(1)
    ));
}

#[test]
fn status_request_and_timeout() {
    let mut b = ServerBrowser::default();
    let s = v4([10, 0, 0, 9], 27960);
    let t0 = Instant::now();
    b.add_server(s, ServerSource::Manual);
    b.request_status(s, t0);
    let query = format!("getstatus {}", b.challenge());
    assert!(
        b.take_outgoing()
            .iter()
            .any(|d| d.to == s && d.payload.ends_with(query.as_bytes()))
    );
    let status = |ch: &str| {
        let mut v = b"\xff\xff\xff\xff".to_vec();
        v.extend_from_slice(
            format!("statusResponse\n\\challenge\\{ch}\\sv_hostname\\X\n5 20 \"^1A\"\n").as_bytes(),
        );
        v
    };
    // A spoofed reply (wrong challenge) or a malformed one keeps the request pending.
    assert!(!b.handle_packet(s, &status("nope"), t0));
    assert!(!b.handle_packet(s, b"\xff\xff\xff\xffstatusResponseX\n", t0));
    assert!(b.server(s).unwrap().status.is_none());
    let ch = b.challenge().to_owned();
    assert!(b.handle_packet(s, &status(&ch), t0 + Duration::from_millis(25)));
    let st = b.server(s).unwrap().status.as_ref().unwrap();
    assert_eq!(st.players.len(), 1);
    assert_eq!(st.ping_ms, 25);

    b.request_status(s, t0);
    b.poll(t0 + Duration::from_secs(5));
    assert!(b.take_events().contains(&BrowserEvent::StatusTimedOut(s)));
}

#[test]
fn ipv6_disabled_skips_v6_rows_and_mapped_addresses_canonicalise() {
    let cfg = BrowserConfig {
        ipv6: false,
        ..BrowserConfig::default()
    };
    let mut b = ServerBrowser::new(cfg);
    let s6: SocketAddr = "[2001:db8::7]:27960".parse().unwrap();
    b.add_server(s6, ServerSource::Manual);
    b.poll(Instant::now());
    assert!(b.take_outgoing().is_empty());
    assert_eq!(b.server(s6).unwrap().ping, PingState::Skipped);

    let mapped: SocketAddr = "[::ffff:10.0.0.1]:27960".parse().unwrap();
    assert_eq!(canonical(mapped), v4([10, 0, 0, 1], 27960));
}

#[test]
fn finished_master_streams_reject_spoofed_lists() {
    let mut b = ServerBrowser::default();
    let m = v4([1, 1, 1, 1], PORT_MASTER);
    let t0 = Instant::now();
    b.refresh_global(&[m], None, t0);
    b.take_outgoing();
    let s1 = v4([10, 0, 0, 1], 27960);
    b.handle_packet(m, &master_list("getserversResponse", &[s1], &[], true), t0);
    // Duplicate `getservers` stream after its EOT is ignored.
    b.handle_packet(
        m,
        &master_list("getserversResponse", &[v4([10, 0, 0, 2], 1)], &[], true),
        t0,
    );
    assert_eq!(b.servers().len(), 1);
    b.handle_packet(m, &master_list("getserversExtResponse", &[], &[], true), t0);
    let ch = b.challenge().to_owned();
    b.poll(t0);
    b.take_outgoing();
    b.handle_packet(s1, &info(&ch, "one"), t0);
    b.poll(t0);
    assert!(b.take_events().contains(&BrowserEvent::RefreshComplete));
    assert!(!b.is_refreshing());

    // Long after the refresh, a datagram spoofing the master's address is ignored: no row,
    // no refresh and no `getinfo` sent to the attacker's targets.
    let victim = v4([203, 0, 113, 9], 27960);
    for header in ["getserversResponse", "getserversExtResponse"] {
        b.handle_packet(m, &master_list(header, &[victim], &[], true), t0);
    }
    b.poll(t0 + Duration::from_secs(60));
    assert!(b.server(victim).is_none());
    assert!(!b.is_refreshing());
    assert!(b.take_outgoing().is_empty());
}

#[test]
fn dual_stack_master_finishes_after_both_eots() {
    let mut b = ServerBrowser::default();
    let m = v4([1, 1, 1, 1], PORT_MASTER);
    let t0 = Instant::now();
    b.refresh_global(&[m], None, t0);
    b.take_outgoing();
    b.handle_packet(m, &master_list("getserversResponse", &[], &[], true), t0);
    b.poll(t0);
    assert!(
        b.is_refreshing(),
        "the ipv6 getserversExt stream is still open"
    );
    assert!(!b.take_events().iter().any(|e| matches!(
        e,
        BrowserEvent::MasterFinished { .. } | BrowserEvent::RefreshComplete
    )));
    let s6: SocketAddr = "[2001:db8::42]:27960".parse().unwrap();
    b.handle_packet(
        m,
        &master_list("getserversExtResponse", &[], &[s6], true),
        t0,
    );
    assert!(b.server(s6).is_some());
    assert!(b.take_events().contains(&BrowserEvent::MasterFinished {
        master: m,
        servers: 1,
        timed_out: false
    }));
}

#[test]
fn rows_and_block_list_are_capped() {
    let mut b = ServerBrowser::new(BrowserConfig {
        ipv6: false,
        ..BrowserConfig::default()
    });
    let m = v4([1, 1, 1, 1], PORT_MASTER);
    let t0 = Instant::now();
    b.refresh_global(&[m], Some(m), t0);
    b.take_outgoing();
    let addrs: Vec<SocketAddr> = (0..MAX_GLOBAL_SERVERS + 100)
        .map(|i| {
            let i = u32::try_from(i).unwrap();
            SocketAddr::from(((0x0a00_0000 + i).to_be_bytes(), 27960))
        })
        .collect();
    for chunk in addrs.chunks(100) {
        b.handle_packet(m, &master_list("getserversResponse", chunk, &[], false), t0);
        b.handle_packet(
            m,
            &master_list("getBlockedServersResponse", chunk, &[], false),
            t0,
        );
    }
    assert_eq!(b.servers().len(), MAX_GLOBAL_SERVERS);
    assert!(b.pending_pings() <= MAX_GLOBAL_SERVERS);
    assert!(b.blocked.len() <= MAX_GLOBAL_SERVERS);
    // Manual rows have their own budget.
    assert!(b.add_server(v4([192, 0, 2, 1], 27960), ServerSource::Manual));
}

#[test]
fn info_replies_are_validated_before_mutating_state() {
    let mut b = ServerBrowser::default();
    let t0 = Instant::now();
    let s = v4([10, 0, 0, 5], 27960);
    b.add_server(s, ServerSource::Manual);
    b.poll(t0);
    b.take_outgoing();
    let ch = b.challenge().to_owned();
    // Wrong challenge, missing delimiter and malformed packets are not consumed.
    assert!(!b.handle_packet(s, &info("spoofed", "evil"), t0));
    let mut glued = b"\xff\xff\xff\xffinfoResponseX\n".to_vec();
    glued.extend_from_slice(format!("\\challenge\\{ch}").as_bytes());
    assert!(!b.handle_packet(s, &glued, t0));
    assert!(matches!(b.server(s).unwrap().ping, PingState::InFlight(_)));
    assert!(b.server(s).unwrap().info.is_none());
    // The in-flight ping then times out with an event.
    b.poll(t0 + Duration::from_secs(1));
    assert!(b.take_events().contains(&BrowserEvent::PingTimedOut(s)));
    assert_eq!(b.pending_pings(), 0);
    // A late reply for a timed-out row does not overwrite anything.
    assert!(!b.handle_packet(s, &info(&ch, "late"), t0 + Duration::from_secs(2)));
    assert!(b.server(s).unwrap().info.is_none());
    assert_eq!(b.server(s).unwrap().ping, PingState::TimedOut);
}

#[test]
fn lan_scan_ignores_malformed_blocked_and_spoofed_replies() {
    let mut b = ServerBrowser::default();
    let m = v4([1, 1, 1, 1], PORT_MASTER);
    let t0 = Instant::now();
    b.refresh_global(&[], Some(m), t0);
    let bad = v4([192, 168, 1, 66], 27960);
    b.handle_packet(
        m,
        &master_list("getBlockedServersResponse", &[bad], &[], true),
        t0,
    );
    b.refresh_lan(t0);
    b.take_outgoing();
    let ch = b.challenge().to_owned();
    let phantom = v4([192, 168, 1, 30], 27960);
    assert!(!b.handle_packet(phantom, b"\xff\xff\xff\xffinfoResponse", t0));
    assert!(!b.handle_packet(phantom, &info("wrong", "x"), t0));
    assert!(b.server(phantom).is_none(), "no phantom rows");
    assert!(!b.handle_packet(bad, &info(&ch, "blocked"), t0));
    assert!(
        b.server(bad).is_none(),
        "blocked servers stay out of the LAN list"
    );
    assert_eq!(b.pending_pings(), 0);
}

#[test]
fn disabled_family_rows_are_never_pinged() {
    let mut b = ServerBrowser::new(BrowserConfig {
        ipv6: false,
        ..BrowserConfig::default()
    });
    let s6: SocketAddr = "[2001:db8::7]:27960".parse().unwrap();
    b.add_server(s6, ServerSource::Manual);
    b.ping_server(s6);
    b.poll(Instant::now());
    assert!(b.take_outgoing().is_empty());
    assert_eq!(b.server(s6).unwrap().ping, PingState::Skipped);
    assert_eq!(b.pending_pings(), 0);

    // A row queued before IPv6 was disabled is skipped instead of taking a slot.
    let mut b = ServerBrowser::default();
    b.add_server(s6, ServerSource::Manual);
    b.config_mut().ipv6 = false;
    b.poll(Instant::now());
    assert!(b.take_outgoing().is_empty());
    assert_eq!(b.server(s6).unwrap().ping, PingState::Skipped);
}

#[test]
fn mapped_master_addresses_are_canonical() {
    let mut b = ServerBrowser::default();
    let mapped: SocketAddr = "[::ffff:1.1.1.1]:27950".parse().unwrap();
    let m = v4([1, 1, 1, 1], PORT_MASTER);
    let t0 = Instant::now();
    b.refresh_global(&[mapped], Some(mapped), t0);
    let out = b.take_outgoing();
    assert!(out.iter().all(|d| d.to == m), "{out:?}");
    let s1 = v4([10, 0, 0, 1], 27960);
    b.handle_packet(
        mapped,
        &master_list("getserversResponse", &[s1], &[], true),
        t0,
    );
    assert!(b.server(s1).is_some());
    assert_eq!(
        resolve_master("[::ffff:1.1.1.1]:27950", true, false).unwrap(),
        vec![m]
    );
}

#[test]
fn config_from_cvars() {
    let mut cvars = CvarRegistry::new();
    register_browser_cvars(&mut cvars).unwrap();
    for i in 1..=MAX_MASTER_SERVERS {
        let name = format!("sv_master{i}");
        assert!(
            cvars
                .get(&name)
                .unwrap()
                .flags()
                .contains(CvarFlags::PROTECTED),
            "{name} must be PROTECTED"
        );
    }
    let cfg = BrowserConfig::from_cvars(&cvars);
    assert_eq!(
        cfg.masters,
        vec![
            ID_MASTER_SERVER_NAME.to_owned(),
            MASTER_SERVER_NAME.to_owned()
        ]
    );
    assert!(cfg.ipv4 && cfg.ipv6);
    cvars.set("sv_master3", "[2001:db8::5]:27951").unwrap();
    cvars.set(CL_MAXPING, "50").unwrap();
    let cfg = BrowserConfig::from_cvars(&cvars);
    assert_eq!(cfg.masters.len(), 3);
    assert_eq!(cfg.max_ping, Duration::from_millis(100));
    assert_eq!(
        resolve_master("[2001:db8::5]:27951", true, true).unwrap(),
        vec!["[2001:db8::5]:27951".parse::<SocketAddr>().unwrap()]
    );
    assert_eq!(
        resolve_master("127.0.0.1", true, false).unwrap(),
        vec![v4([127, 0, 0, 1], PORT_MASTER)]
    );
}

#[test]
fn master_list_promotes_manual_row_to_global_and_repings() {
    let mut b = ServerBrowser::default();
    let t0 = Instant::now();
    let srv = v4([10, 0, 0, 9], 27960);
    b.ping_server(srv);
    b.poll(t0);
    b.take_outgoing();
    let ch = b.challenge().to_owned();
    assert!(b.handle_packet(srv, &info(&ch, "RecentSrv"), t0 + Duration::from_millis(25)));
    b.poll(t0 + Duration::from_millis(25));
    b.take_events();
    assert_eq!(b.server(srv).unwrap().source, ServerSource::Manual);

    let master = v4([1, 1, 1, 1], PORT_MASTER);
    let t1 = t0 + Duration::from_secs(1);
    b.refresh_global(&[master], None, t1);
    b.take_outgoing();
    assert!(b.handle_packet(
        master,
        &master_list("getserversResponse", &[srv], &[], true),
        t1,
    ));
    let row = b.server(srv).unwrap();
    assert_eq!(row.source, ServerSource::Global);
    assert_eq!(row.ping, PingState::Queued);
    assert_eq!(b.pending_pings(), 1);
}

#[test]
fn browser_row_parses_etgold_mode_and_min_version() {
    let mut b = ServerBrowser::default();
    let t0 = Instant::now();
    let stock = v4([10, 0, 0, 10], 27960);
    let native = v4([10, 0, 0, 11], 27960);
    b.add_server(stock, ServerSource::Manual);
    b.add_server(native, ServerSource::Manual);
    b.poll(t0);
    b.take_outgoing();
    let ch = b.challenge().to_owned();

    assert!(b.handle_packet(
        stock,
        &info(&ch, "StockSrv"),
        t0 + Duration::from_millis(10)
    ));
    let stock_row = b.server(stock).unwrap();
    assert_eq!(stock_row.etgold_mode, None);
    assert_eq!(stock_row.etgold_min, None);
    assert!(stock_row.is_compatible_with_client(SemVer::new(0, 1, 5)));

    let mut native_info = InfoString::new();
    native_info.set("challenge", &ch).unwrap();
    native_info.set("hostname", "Native").unwrap();
    native_info.set("mapname", "oasis").unwrap();
    crate::oob::set_etgold_server_info(
        &mut native_info,
        EtGoldServerMode::Native,
        Some(SemVer::new(0, 2, 0)),
    )
    .unwrap();
    let raw_native = crate::oob::build_info_response(&native_info);
    assert!(b.handle_packet(native, &raw_native, t0 + Duration::from_millis(20)));
    let native_row = b.server(native).unwrap();
    assert_eq!(native_row.etgold_mode, Some(EtGoldServerMode::Native));
    assert_eq!(native_row.etgold_min, Some(SemVer::new(0, 2, 0)));
    assert!(!native_row.is_compatible_with_client(SemVer::new(0, 1, 5)));
    assert!(native_row.is_compatible_with_client(SemVer::new(0, 2, 0)));
}
