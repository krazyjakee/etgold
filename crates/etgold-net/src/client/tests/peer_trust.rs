use crate::netchan::NetSource;
use crate::oob::{OobPacket, build_oob_print};
use crate::protocol::{ProtocolProfile, SvcOp};

use super::super::*;
use super::{
    connected_client, loopback_client, loopback_server, poll_until, recv, server_packet, silent,
};

#[test]
fn unconfirmed_challenge_response_from_unexpected_address_does_not_redirect() {
    let server = loopback_server();
    let mut client = loopback_client(NetClientConfig::default());
    client.connect(server.local_addr()).unwrap();
    let attacker = SocketAddr::from(([10, 6, 6, 6], 27960));
    let forged = b"\xff\xff\xff\xffchallengeResponse 12345";
    let mut events = Vec::new();
    client.handle_oob(attacker, forged, &mut events).unwrap();
    assert!(events.is_empty());
    assert_eq!(client.state(), ConnectionState::Challenging);
    assert_eq!(client.server_addr(), Some(server.local_addr()));
    assert_eq!(client.challenge(), 0);
    // Not a silent hang: the connecting screen can tell why.
    assert_eq!(
        client.server_message(),
        Some("challenge from unexpected address 10.6.6.6:27960")
    );

    // Repeating the forged reply, or answering the probe without our nonce, confirms nothing.
    client.handle_oob(attacker, forged, &mut events).unwrap();
    let guessed = b"\xff\xff\xff\xffinfoResponse\n\\challenge\\12345\\protocol\\84";
    client.handle_oob(attacker, guessed, &mut events).unwrap();
    assert_eq!(client.state(), ConnectionState::Challenging);
    assert_eq!(client.server_addr(), Some(server.local_addr()));
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, ClientEvent::ChallengeReceived(_)))
    );

    // The dialled server always wins and clears the notice.
    let real = b"\xff\xff\xff\xffchallengeResponse 54321";
    client
        .handle_oob(server.local_addr(), real, &mut events)
        .unwrap();
    assert_eq!(client.state(), ConnectionState::Connecting);
    assert_eq!(client.challenge(), 54321);
    assert_eq!(client.server_addr(), Some(server.local_addr()));
    assert_eq!(client.server_message(), None);
}

#[test]
fn challenge_handoff_follows_an_address_that_echoes_the_nonce() {
    // A multi-homed server dialled on one IP answers from another.
    let dialled = loopback_server();
    let handoff = loopback_server();
    let mut client = loopback_client(NetClientConfig::default());
    client.connect(dialled.local_addr()).unwrap();
    assert_eq!(recv(&dialled).unwrap().0, b"\xff\xff\xff\xffgetchallenge");

    let from = handoff.local_addr();
    let mut events = Vec::new();
    let response = b"\xff\xff\xff\xffchallengeResponse 777 1";
    client.handle_oob(from, response, &mut events).unwrap();
    assert!(events.is_empty());
    assert_eq!(client.server_addr(), Some(dialled.local_addr()));

    // The new address is probed with `getinfo <nonce>`...
    let (probe, _) = recv(&handoff).expect("hand-off probe");
    let nonce = probe
        .strip_prefix(&b"\xff\xff\xff\xffgetinfo "[..])
        .expect("getinfo probe");
    let nonce = std::str::from_utf8(nonce).unwrap().to_owned();
    assert!(nonce.parse::<u32>().is_ok(), "{nonce:?}");

    // ...and only an `infoResponse` echoing it from that address adopts it.
    let info = format!("infoResponse\n\\challenge\\{nonce}\\protocol\\84");
    let stranger = SocketAddr::from(([127, 0, 0, 1], 9));
    client
        .handle_oob(stranger, &build_oob_print(&info), &mut events)
        .unwrap();
    assert_eq!(client.state(), ConnectionState::Challenging);
    client
        .handle_oob(from, &build_oob_print(&info), &mut events)
        .unwrap();
    assert_eq!(client.state(), ConnectionState::Connecting);
    assert_eq!(client.server_addr(), Some(from));
    assert_eq!(client.challenge(), 777);
    assert!(client.only_visible_clients());
    assert_eq!(client.server_message(), None);
    assert!(
        events.contains(&ClientEvent::ChallengeReceived(ChallengeResponse {
            challenge: 777,
            only_visible_clients: true,
        }))
    );
    // Every later handshake step goes to the new address.
    assert_eq!(recv(&handoff).unwrap().0, b"\xff\xff\xff\xffgetinfo 777");
    assert!(silent(&dialled));
}

#[test]
fn malformed_datagram_from_stranger_does_not_drop_earlier_events() {
    let server = loopback_server();
    let stranger = loopback_server();
    let mut client = loopback_client(NetClientConfig::default());
    client.connect(server.local_addr()).unwrap();
    let client_addr = client.local_addr();
    server
        .send_to(&build_oob_print("challengeResponse 1234"), client_addr)
        .unwrap();
    stranger
        .send_to(&build_oob_print("challengeResponse bad"), client_addr)
        .unwrap();
    // `poll_until` unwraps every `poll()`: an error here would fail the test.
    let events = poll_until(&mut client, |evs| {
        evs.iter()
            .any(|e| matches!(e, ClientEvent::ChallengeReceived(_)))
    });
    assert!(
        events
            .iter()
            .any(|e| matches!(e, ClientEvent::ChallengeReceived(_)))
    );
    assert_eq!(client.state(), ConnectionState::Connecting);

    let mut events = Vec::new();
    client
        .handle_oob(
            stranger.local_addr(),
            b"\xff\xff\xff\xffchallengeResponse bad",
            &mut events,
        )
        .unwrap();
    assert!(events.is_empty());
}

#[test]
fn rejected_sequenced_packets_do_not_refresh_last_packet_recv() {
    let server = SocketAddr::from(([127, 0, 0, 1], 27960));
    let mut client = connected_client(server, ConnectionState::Active);
    let mut chan = Netchan::new_client(1);
    chan.incoming_sequence = 10;
    client.netchan = Some(chan);
    let stale = Instant::now() - Duration::from_secs(10);
    client.last_packet_recv = stale;
    let mut events = Vec::new();
    // Runt packet.
    assert!(
        client
            .handle_datagram(server, &[1, 2, 3], &mut events)
            .is_err()
    );
    // Out-of-order / duplicate sequence.
    let mut dup = 5u32.to_le_bytes().to_vec();
    dup.extend_from_slice(&[0; 8]);
    client.handle_datagram(server, &dup, &mut events).unwrap();
    assert_eq!(client.last_packet_recv, stale);
    assert!(events.is_empty());
}

#[test]
fn echo_from_an_untrusted_peer_is_not_reflected() {
    let server = loopback_server();
    let stranger = loopback_server();
    let mut client = connected_client(server.local_addr(), ConnectionState::Active);
    let mut events = Vec::new();
    let echo = b"\xff\xff\xff\xffecho reflected";
    let from = stranger.local_addr();
    client.handle_oob(from, echo, &mut events).unwrap();
    assert!(silent(&stranger), "no reflection to a stranger");
    assert!(silent(&server));
    assert!(events.is_empty());

    // The rcon target is trusted like the server (`CL_ConnectionlessPacket`).
    client.rcon_addr = Some(from);
    client.handle_oob(from, echo, &mut events).unwrap();
    let (pkt, _) = recv(&stranger).expect("echo reply to the rcon target");
    assert_eq!(pkt, b"\xff\xff\xff\xffreflected");
}

#[test]
fn connect_response_from_a_stranger_does_not_open_the_netchan() {
    let server = loopback_server();
    let stranger = SocketAddr::from(([10, 6, 6, 6], 27960));
    let mut client = connected_client(server.local_addr(), ConnectionState::Connecting);
    let mut events = Vec::new();
    let pkt = b"\xff\xff\xff\xffconnectResponse";
    client.handle_oob(stranger, pkt, &mut events).unwrap();
    assert_eq!(client.state(), ConnectionState::Connecting);
    assert!(client.netchan().is_none());
    assert_eq!(events, vec![ClientEvent::Oob(OobPacket::ConnectResponse)]);
    assert!(silent(&server), "no netchan packet yet");

    events.clear();
    let server_addr = server.local_addr();
    client.handle_oob(server_addr, pkt, &mut events).unwrap();
    assert_eq!(client.state(), ConnectionState::Connected);
    assert!(client.netchan().is_some());
    assert!(recv(&server).is_some(), "first netchan packet");
}

#[test]
fn handshake_info_response_from_a_stranger_is_not_trusted() {
    let server = loopback_server();
    let stranger = SocketAddr::from(([10, 6, 6, 6], 27960));
    let mut client = connected_client(server.local_addr(), ConnectionState::Connecting);
    client.awaiting_info = true;
    let mut events = Vec::new();
    // A spoofed protocol mismatch must not abort the handshake...
    let spoof = b"\xff\xff\xff\xffinfoResponse\n\\protocol\\83\\version\\ET 2.60b";
    client.handle_oob(stranger, spoof, &mut events).unwrap();
    assert_eq!(client.state(), ConnectionState::Connecting);
    assert!(client.awaiting_server_info());
    assert_eq!(events.len(), 1);
    assert!(matches!(
        events[0],
        ClientEvent::Oob(OobPacket::InfoResponse(_))
    ));
    assert!(silent(&server), "no connect on a stranger's info");

    // ...while the real server's reply picks the profile and sends `connect`.
    events.clear();
    let info = "infoResponse\n\\protocol\\84\\version\\ET Legacy v2.83.2 linux-x86_64";
    let real = build_oob_print(info);
    let server_addr = server.local_addr();
    client.handle_oob(server_addr, &real, &mut events).unwrap();
    assert!(!client.awaiting_server_info());
    assert!(events.iter().any(|e| matches!(
        e,
        ClientEvent::ProfileDetected {
            profile: ProtocolProfile::EtLegacy,
            ..
        }
    )));
    let (pkt, _) = recv(&server).expect("connect");
    assert!(crate::oob::parse_connect_packet(&pkt).is_ok());
}

#[test]
fn oob_disconnect_from_a_stranger_is_ignored() {
    let server = SocketAddr::from(([127, 0, 0, 1], 27960));
    let stranger = SocketAddr::from(([10, 6, 6, 6], 27960));
    let mut client = connected_client(server, ConnectionState::Active);
    // Outside the 3 s anti-spoof window a server disconnect would be honoured.
    client.last_packet_recv = Instant::now() - Duration::from_secs(10);
    let mut events = Vec::new();
    let pkt = b"\xff\xff\xff\xffdisconnect";
    client.handle_oob(stranger, pkt, &mut events).unwrap();
    assert_eq!(client.state(), ConnectionState::Active);
    assert_eq!(events, vec![ClientEvent::Oob(OobPacket::Disconnect(None))]);

    events.clear();
    client.handle_oob(server, pkt, &mut events).unwrap();
    assert_eq!(client.state(), ConnectionState::Disconnected);
}

#[test]
fn sequenced_packets_from_a_stranger_are_ignored() {
    let server = SocketAddr::from(([127, 0, 0, 1], 27960));
    let stranger = SocketAddr::from(([10, 6, 6, 6], 27960));
    let mut client = connected_client(server, ConnectionState::Active);
    client.netchan = Some(Netchan::new_client(1));
    let stale = Instant::now() - Duration::from_secs(10);
    client.last_packet_recv = stale;
    let mut sv = Netchan::new(NetSource::Server, 0);
    let dgram = server_packet(&mut sv, 0, |w| {
        w.write_long(0).unwrap();
        w.write_byte(SvcOp::ServerCommand as u8).unwrap();
        w.write_long(1).unwrap();
        w.write_string("print \"spoofed\"").unwrap();
    });

    let mut events = Vec::new();
    client
        .handle_datagram(stranger, &dgram, &mut events)
        .unwrap();
    assert!(events.is_empty());
    assert_eq!(client.last_packet_recv, stale);
    assert_eq!(client.netchan().map(|c| c.incoming_sequence), Some(0));
    assert_eq!(client.server_command_sequence, 0);

    // The identical datagram from the server is accepted.
    client.handle_datagram(server, &dgram, &mut events).unwrap();
    assert_eq!(client.netchan().map(|c| c.incoming_sequence), Some(1));
    assert_eq!(client.server_command_sequence, 1);
    assert!(client.last_packet_recv > stale);
}
