//! Server browser backend (issue #61): master list parsing for IPv4/IPv6 entries with `EOT`,
//! block lists, and an end-to-end loopback refresh through [`BrowserService`].

use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use etgold_net::{
    BrowserConfig, BrowserEvent, BrowserService, OobPacket, ServerListKind, parse_oob_packet,
    parse_server_list,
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

#[test]
fn loopback_refresh_lists_and_pings_server() {
    let master = UdpSocket::bind("127.0.0.1:0").unwrap();
    let server = UdpSocket::bind("127.0.0.1:0").unwrap();
    master.set_nonblocking(true).unwrap();
    server.set_nonblocking(true).unwrap();
    let server_addr = server.local_addr().unwrap();

    let mut svc = BrowserService::new(BrowserConfig {
        masters: vec![master.local_addr().unwrap().to_string()],
        block_list_master: None,
        ipv6: false,
        ..BrowserConfig::default()
    })
    .unwrap();
    svc.refresh_global();

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut buf = [0u8; 2048];
    let mut got_info = None;
    while Instant::now() < deadline && got_info.is_none() {
        for ev in svc.poll(Instant::now()) {
            if let BrowserEvent::ServerInfo { address, ping_ms } = ev {
                got_info = Some((address, ping_ms));
            }
        }
        if let Ok((n, from)) = master.recv_from(&mut buf)
            && buf[4..n].starts_with(b"getservers ")
        {
            master
                .send_to(
                    &list_packet("getserversResponse", &[server_addr], true),
                    from,
                )
                .unwrap();
        }
        if let Ok((n, from)) = server.recv_from(&mut buf)
            && let Some(challenge) = buf[4..n].strip_prefix(b"getinfo ")
        {
            // `SVC_Info` echoes the browser's challenge.
            let challenge = String::from_utf8_lossy(challenge).into_owned();
            let mut reply = b"\xff\xff\xff\xff".to_vec();
            reply.extend_from_slice(
                format!(
                    "infoResponse\n\\challenge\\{challenge}\\hostname\\Loopback\\protocol\\84"
                )
                .as_bytes(),
            );
            server.send_to(&reply, from).unwrap();
        }
        std::thread::sleep(Duration::from_millis(2));
    }

    let (address, ping_ms) = got_info.expect("server pinged within 5 s");
    assert_eq!(address, server_addr);
    assert!(ping_ms < 5000);
    let row = svc.browser().server(server_addr).unwrap();
    assert_eq!(
        row.info.as_ref().and_then(|i| i.get("hostname")),
        Some("Loopback")
    );
}
