use std::net::SocketAddr;

use bevy::prelude::*;
use etgold_cgame::{CGameAudioEvent, ScriptSpeakerAction};
use etgold_cvar::{CmdArgs, CvarRegistry};
// The `CL_CreateNewCommands` / `CL_ReadyToSendPacket` pacing lives in `etgold_net::pacing`
// so the live `etlded` harness drives the exact same connect path.
use etgold_net::pacing::is_lan_address;
use etgold_net::{AddressFamily, ConnectionState, NetClient, NetClientConfig, userinfo_from_cvars};

use super::connection::*;
use crate::audio::{PlaySoundEvent, ScriptSpeakerCommand, SpeakerAction};
use crate::bridge::ClientGameSession;
use crate::input::{ConsoleCommandEvent, InputState};
use crate::render::{LoadMapRequest, LoadedMapAssets};
use crate::ui::connection::ConnectionUiState;
use crate::ui::console::ConsolePrintEvent;
use crate::ui::{CvarStore, HudViewModel, NetGraphHistory, ServerBrowserState, UiScreen};
use crate::vfx::gore::GoreSettings;
use crate::vfx::routing::next_roll;
use crate::vfx::{SpawnDecalEvent, SpawnVfxEvent};

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, UdpSocket};
use std::time::{Duration, Instant};

use etgold_net::oob::build_oob_print;

use super::*;
use crate::net_features::sysinfo::SystemInfoState;
use crate::vfx::routing::{cgame_vfx_allowed, impact_surface_from_flags};
use crate::vfx::{DecalKind, ImpactSurface};
use etgold_cgame::{DecalKind as CgDecalKind, VfxKind};

const GETCHALLENGE: &[u8] = b"\xff\xff\xff\xffgetchallenge";

fn poll_until(net: &mut NetClient, done: impl Fn(&NetClient) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !done(net) && Instant::now() < deadline {
        let _ = net.poll();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(done(net), "handshake stalled in {:?}", net.state());
}

fn drain(server: &UdpSocket) {
    let mut buf = vec![0u8; 16_384];
    server.set_nonblocking(true).unwrap();
    while server.recv_from(&mut buf).is_ok() {}
    server.set_nonblocking(false).unwrap();
}

/// A [`NetClient`] handshaken to `Connected` by a scripted loopback server.
fn connected_client(cvars: &CvarRegistry) -> (NetClient, UdpSocket) {
    let server = UdpSocket::bind("127.0.0.1:0").unwrap();
    server
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let config = NetClientConfig {
        auto_send_cp: false,
        // The scripted server does not answer the `getinfo` profile probe.
        detect_profile: false,
        ..NetClientConfig::from_cvars(cvars)
    };
    let mut net = NetClient::new(SocketAddr::from(([127, 0, 0, 1], 0)), config).unwrap();
    net.connect(server.local_addr().unwrap()).unwrap();
    let mut buf = vec![0u8; 16_384];
    let (n, client) = server.recv_from(&mut buf).unwrap();
    assert_eq!(&buf[..n], GETCHALLENGE);
    server
        .send_to(&build_oob_print("challengeResponse 4242"), client)
        .unwrap();
    poll_until(&mut net, |n| n.state() == ConnectionState::Connecting);
    server.recv_from(&mut buf).unwrap();
    server
        .send_to(&build_oob_print("connectResponse"), client)
        .unwrap();
    poll_until(&mut net, |n| n.state() >= ConnectionState::Connected);
    (net, server)
}

#[test]
fn reconnect_drops_the_live_slot_and_restores_the_server_label() {
    let cvars = CvarRegistry::new();
    // Nothing to reconnect to yet.
    let mut idle = ClientGameSession::default();
    assert!(reconnect(&mut idle, &cvars, 0.0).is_err());
    assert_eq!(idle.link.phase, LinkPhase::Idle);

    let (net, server) = connected_client(&cvars);
    let server_addr = server.local_addr().unwrap();
    let mut session = ClientGameSession {
        net: Some(net),
        ..ClientGameSession::default()
    };
    session.link = LinkState::enter(LinkPhase::Active, 0.0);
    drain(&server);

    let addr = reconnect(&mut session, &cvars, 1.0).unwrap();
    assert_eq!(addr, server_addr);
    assert_eq!(session.link.phase, LinkPhase::Handshake);
    assert_eq!(
        session.target_server.as_deref(),
        Some(server_addr.to_string().as_str()),
        "the connecting screen shows the server again"
    );

    // The reliable `disconnect` goes out on the netchan before the new `getchallenge`.
    let mut buf = vec![0u8; 16_384];
    let mut netchan_packets = 0;
    loop {
        let (n, _) = server.recv_from(&mut buf).unwrap();
        if buf[..n] == *GETCHALLENGE {
            break;
        }
        assert_ne!(&buf[..4], b"\xff\xff\xff\xff", "unexpected OOB packet");
        netchan_packets += 1;
    }
    assert_eq!(
        netchan_packets,
        etgold_net::client::DISCONNECT_PACKET_COUNT,
        "the disconnect goes out three times before reconnecting (#234)"
    );
}

/// Counts the netchan (non-OOB) datagrams `server` receives within a short window.
fn count_netchan_packets(server: &UdpSocket) -> usize {
    server
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let mut buf = vec![0u8; 16_384];
    let mut count = 0;
    while let Ok((n, _)) = server.recv_from(&mut buf) {
        if n >= 4 && buf[..4] != *b"\xff\xff\xff\xff" {
            count += 1;
        }
    }
    count
}

#[test]
fn quitting_disconnects_from_the_server() {
    let mut app = App::new();
    app.init_resource::<ClientGameSession>()
        .add_message::<AppExit>()
        .add_systems(Last, disconnect_on_exit_system);
    let (net, server) = connected_client(&CvarRegistry::new());
    app.world_mut().resource_mut::<ClientGameSession>().net = Some(net);
    drain(&server);

    app.update();
    assert_eq!(
        count_netchan_packets(&server),
        0,
        "nothing sent without AppExit"
    );

    // Window close (`exit_on_all_closed`), the menu's `quit` and `/quit` all write AppExit.
    app.world_mut().write_message(AppExit::Success);
    app.update();
    let session = app.world().resource::<ClientGameSession>();
    assert_eq!(
        session.net.as_ref().map(NetClient::state),
        Some(ConnectionState::Disconnected)
    );
    assert_eq!(
        count_netchan_packets(&server),
        etgold_net::client::DISCONNECT_PACKET_COUNT
    );
}

/// An app running only [`net_frame_system`].
fn frame_app() -> App {
    let mut app = App::new();
    app.init_resource::<Time<Real>>()
        .init_resource::<CvarStore>()
        .init_resource::<InputState>()
        .init_resource::<ClientGameSession>()
        .init_resource::<LiveFrame>()
        .init_resource::<HudViewModel>()
        .add_message::<ConsolePrintEvent>()
        .add_message::<ConsoleCommandEvent>()
        .add_systems(PostUpdate, net_frame_system);
    app
}

#[test]
fn et_url_password_is_stored_in_the_userinfo_password_cvar() {
    let mut app = frame_app();
    let cvars = app.world().resource::<CvarStore>().0.clone();
    let flags = cvars.get("password").expect("registered").flags();
    assert!(flags.contains(etgold_cvar::CvarFlags::USERINFO), "#233");
    {
        let mut session = app.world_mut().resource_mut::<ClientGameSession>();
        // Quoted like `handle_connection_ui_actions_system` does (`//` starts a comment).
        let args = CmdArgs::tokenize("connect \"et://127.0.0.1:27960/scrim\"");
        connect(&mut session, &cvars, &args, 0.0).unwrap();
        let net = session.net.as_ref().unwrap();
        assert_eq!(net.config().userinfo.get("password"), Some("scrim"));
        assert_eq!(
            session.target_server.as_deref(),
            Some("et://127.0.0.1:27960/scrim")
        );
    }
    app.update();
    let cvars = &app.world().resource::<CvarStore>().0;
    assert_eq!(cvars.get_str("password"), Some("scrim"));
    // The userinfo diff rebuilt from cvars keeps sending it.
    let session = app.world().resource::<ClientGameSession>();
    let net = session.net.as_ref().unwrap();
    let info = userinfo_from_cvars(cvars, &net.config().userinfo);
    assert_eq!(info.get("password"), Some("scrim"));
}

#[test]
fn primed_client_sends_usercmds_before_any_snapshot() {
    use etgold_net::{
        Gamestate, MAX_MSGLEN, MsgReader, MsgWriter, NetSource, Netchan, ProtocolProfile, SvcOp,
        netchan_decode, netchan_encode_from_header, write_gamestate,
    };

    let mut app = frame_app();
    let (mut net, server) = connected_client(&CvarRegistry::new());

    // An ET:Legacy server sends the gamestate and then no snapshot at all while primed.
    let mut sv = Netchan::new(NetSource::Server, 0);
    let mut w = MsgWriter::new(MAX_MSGLEN);
    w.write_long(0).unwrap(); // reliable acknowledge
    write_gamestate(&mut w, &Gamestate::default(), ProtocolProfile::EtLegacy).unwrap();
    w.write_byte(SvcOp::Eof as u8).unwrap();
    let mut payload = w.into_bytes();
    netchan_decode(&mut payload, 4242, sv.outgoing_sequence, "", false);
    let dgram = sv.transmit(&payload).unwrap();
    server.send_to(&dgram, net.local_addr()).unwrap();
    poll_until(&mut net, |n| n.state() == ConnectionState::Primed);
    drain(&server);

    {
        let mut session = app.world_mut().resource_mut::<ClientGameSession>();
        session.net = Some(net);
        session.link = LinkState::enter(
            LinkPhase::Loading {
                map: "oasis".to_owned(),
            },
            0.0,
        );
    }
    // No usercmd before `cp` is queued (vanilla drops a move that precedes it).
    app.update();
    let cmd_number = |app: &App| {
        let session = app.world().resource::<ClientGameSession>();
        session.net.as_ref().map_or(0, NetClient::cmd_number)
    };
    assert_eq!(cmd_number(&app), 0);
    drain(&server);

    // `cp` queued (`finish_loading_system`): usercmds flow every frame although the clock
    // has not started, so the server can put us into the world (#225).
    app.world_mut()
        .resource_mut::<ClientGameSession>()
        .link
        .phase = LinkPhase::Active;
    app.update();
    app.update();
    assert!(cmd_number(&app) >= 2, "one usercmd per frame while primed");
    let session = app.world().resource::<ClientGameSession>();
    assert_eq!(
        session.net.as_ref().map(NetClient::state),
        Some(ConnectionState::Primed)
    );

    let mut sv_in = Netchan::new(NetSource::Server, 0);
    let mut buf = vec![0u8; 16_384];
    let (n, _) = server.recv_from(&mut buf).unwrap();
    let mut payload = sv_in
        .process(&buf[..n])
        .unwrap()
        .expect("netchan packet")
        .payload;
    netchan_encode_from_header(&mut payload, 4242, false, |_| "").unwrap();
    let mut r = MsgReader::new(&payload);
    for _ in 0..3 {
        r.read_long().unwrap();
    }
    assert_eq!(r.read_byte().unwrap(), etgold_net::ClcOp::MoveNoDelta as u8);
    assert!(r.read_byte().unwrap() >= 1);
}

#[derive(Resource, Default)]
struct PendingCvar(Option<(&'static str, &'static str)>);

/// A console `set` during `Update`, before the bridge's cvar sync runs.
fn apply_pending_cvar(mut pending: ResMut<PendingCvar>, mut cvars: ResMut<CvarStore>) {
    if let Some((name, value)) = pending.0.take() {
        cvars.0.set(name, value).unwrap();
    }
}

/// Queues a no-op reliable command and returns its sequence number.
fn queue_probe(app: &mut App) -> i32 {
    app.world_mut()
        .resource_mut::<ClientGameSession>()
        .net
        .as_mut()
        .unwrap()
        .queue_reliable_command("noop")
        .unwrap()
}

#[test]
fn www_download_change_is_sent_to_the_server_as_userinfo() {
    let mut app = App::new();
    app.add_plugins(bevy::state::app::StatesPlugin)
        .init_state::<UiScreen>()
        .init_resource::<Time<Real>>()
        .init_resource::<CvarStore>()
        .init_resource::<ClientGameSession>()
        .init_resource::<HudViewModel>()
        .init_resource::<NetGraphHistory>()
        .init_resource::<ServerBrowserState>()
        .init_resource::<ConnectionUiState>()
        .init_resource::<SystemInfoState>()
        .init_resource::<PendingCvar>()
        .add_message::<ConsolePrintEvent>()
        .add_message::<LoadMapRequest>()
        .add_message::<crate::audio::MusicCommand>()
        .add_message::<crate::audio::ClearLoopingSoundsEvent>()
        .add_message::<crate::ui::stats::UiServerCommand>()
        .add_systems(PreUpdate, net_receive_system)
        .add_systems(Update, apply_pending_cvar);
    crate::bridge::register_cgame_cvars(&mut app.world_mut().resource_mut::<CvarStore>().0);
    let (net, _server) = connected_client(&app.world().resource::<CvarStore>().0);
    app.world_mut().resource_mut::<ClientGameSession>().net = Some(net);
    app.update();

    let before = queue_probe(&mut app);
    app.world_mut().resource_mut::<PendingCvar>().0 = Some(("cl_wwwDownload", "0"));
    app.update();
    app.update();
    let after = queue_probe(&mut app);

    let session = app.world().resource::<ClientGameSession>();
    let net = session.net.as_ref().unwrap();
    assert_eq!(net.config().userinfo.get("cl_wwwDownload"), Some("0"));
    assert!(!net.config().www_download_enabled());
    assert_eq!(
        after - before,
        2,
        "exactly one `userinfo` command was queued"
    );
}

#[derive(Resource, Default)]
struct LoadedIsCurrent(Option<bool>);

fn probe_loaded_map(
    loaded: Res<LoadedMapAssets>,
    session: Res<ClientGameSession>,
    mut out: ResMut<LoadedIsCurrent>,
) {
    if let LinkPhase::Loading { map } = &session.link.phase {
        out.0 = Some(loaded_map_is_current(
            &loaded,
            map,
            session.link.map_requested_tick,
        ));
    }
}

#[test]
fn stale_same_name_map_does_not_finish_loading() {
    let mut app = App::new();
    app.init_resource::<LoadedMapAssets>()
        .init_resource::<ClientGameSession>()
        .init_resource::<LoadedIsCurrent>()
        .add_systems(Update, probe_loaded_map);
    // `oasis` is already resident (local `map oasis`, or the previous connection).
    app.world_mut().resource_mut::<LoadedMapAssets>().map_name = Some("oasis".to_owned());
    app.update();

    // The server's gamestate asks for `oasis` again (pure VFS / new checksum feed).
    let requested = app.world_mut().change_tick();
    {
        let mut session = app.world_mut().resource_mut::<ClientGameSession>();
        session.link = LinkState::enter(
            LinkPhase::Loading {
                map: "oasis".to_owned(),
            },
            0.0,
        );
        session.link.map_requested_tick = Some(requested);
    }
    app.update();
    assert_eq!(app.world().resource::<LoadedIsCurrent>().0, Some(false));

    // The renderer reloads the map for this request.
    {
        let mut loaded = app.world_mut().resource_mut::<LoadedMapAssets>();
        loaded.map_name = Some("maps/Oasis.bsp".to_owned());
    }
    app.update();
    assert_eq!(app.world().resource::<LoadedIsCurrent>().0, Some(true));

    // A different map never matches.
    {
        let mut session = app.world_mut().resource_mut::<ClientGameSession>();
        session.link.phase = LinkPhase::Loading {
            map: "goldrush".to_owned(),
        };
    }
    app.update();
    assert_eq!(app.world().resource::<LoadedIsCurrent>().0, Some(false));
}

#[test]
fn impact_surfaces_follow_surface_flags() {
    use etgold_physics::contents::{SURF_METAL, SURF_SNOW, SURF_WOOD};
    assert_eq!(impact_surface_from_flags(SURF_METAL), ImpactSurface::Metal);
    assert_eq!(impact_surface_from_flags(SURF_WOOD), ImpactSurface::Wood);
    assert_eq!(impact_surface_from_flags(SURF_SNOW), ImpactSurface::Snow);
    assert_eq!(impact_surface_from_flags(0), ImpactSurface::Stone);
}

#[test]
fn gore_cvars_gate_cgame_effects() {
    let mut gore = GoreSettings::default();
    assert!(cgame_vfx_allowed(VfxKind::Gibs, &gore, 0.0));
    assert!(cgame_vfx_allowed(VfxKind::BulletTracer, &gore, 0.3));
    assert!(!cgame_vfx_allowed(VfxKind::BulletTracer, &gore, 0.5));
    gore.gibs = false;
    gore.brass_time_ms = 0;
    gore.tracers = 0;
    assert!(!cgame_vfx_allowed(VfxKind::Gibs, &gore, 0.0));
    assert!(!cgame_vfx_allowed(VfxKind::BrassEject, &gore, 0.0));
    assert!(!cgame_vfx_allowed(VfxKind::BulletTracer, &gore, 0.0));
    assert!(cgame_vfx_allowed(VfxKind::RailTrail, &gore, 0.99));
    assert!(cgame_vfx_allowed(VfxKind::Explosion, &gore, 0.99));

    let mut state = 0;
    for _ in 0..1000 {
        let r = next_roll(&mut state);
        assert!((0.0..1.0).contains(&r));
    }
}

#[test]
fn lan_detection_and_map_names() {
    assert!(is_lan_address(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    assert!(is_lan_address(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 144))));
    assert!(is_lan_address(IpAddr::V6(Ipv6Addr::LOCALHOST)));
    assert!(!is_lan_address(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))));
    assert_eq!(normalize_map_name("maps/Oasis.bsp"), "oasis");
    assert_eq!(normalize_map_name(" goldrush "), "goldrush");
    assert_eq!(raw_map_name("maps/Oasis.bsp"), "oasis");
    assert_eq!(raw_map_name("goldrush"), "goldrush");
    assert_eq!(normalize_map_name("maps/sub/Oasis.bsp"), "sub/oasis");
    assert_eq!(raw_map_name("maps\\sub\\Oasis.bsp"), "oasis");
}

#[test]
fn console_target_arguments_accept_family_flags() {
    let (family, target) = family_and_target(&CmdArgs::tokenize("connect -6 [::1]:27960"));
    assert_eq!(family, AddressFamily::V6);
    assert_eq!(target.as_deref(), Some("[::1]:27960"));
    let (family, target) = family_and_target(&CmdArgs::tokenize("ping"));
    assert_eq!(family, AddressFamily::Any);
    assert!(target.is_none());
}

#[test]
fn live_music_configstring_server_commands_are_routed() {
    use crate::audio::MusicCommand;

    assert_eq!(
        music_command_for_server_command("cs 2 \"sound/music/intro.wav sound/music/loop.wav\""),
        Some(MusicCommand::Start {
            intro: "sound/music/intro.wav".to_owned(),
            loop_track: "sound/music/loop.wav".to_owned(),
            fade_in_ms: 0,
        })
    );
    assert_eq!(
        music_command_for_server_command("cs 2 \"sound/music/oasis.wav\""),
        Some(MusicCommand::Start {
            intro: "sound/music/oasis.wav".to_owned(),
            loop_track: "sound/music/oasis.wav".to_owned(),
            fade_in_ms: 0,
        })
    );
    assert_eq!(
        music_command_for_server_command("cs 2 \"\""),
        Some(MusicCommand::Stop { fade_out_ms: 0 })
    );
    assert_eq!(
        music_command_for_server_command("cs 27 \"sound/music/next_loop.wav\""),
        Some(MusicCommand::Queue {
            track: "sound/music/next_loop.wav".to_owned(),
        })
    );
    assert_eq!(
        music_command_for_server_command("cs 27 \"\""),
        Some(MusicCommand::Queue {
            track: String::new(),
        })
    );
    assert!(music_command_for_server_command("cs 3 \"non-music\"").is_none());
}

#[test]
fn alert_speaker_cgame_events_map_to_script_speaker_commands() {
    assert_eq!(
        script_speaker_command_from_cgame(&CGameAudioEvent::AlertSpeaker {
            speaker_index: 5,
            action: ScriptSpeakerAction::Toggle,
        }),
        Some(ScriptSpeakerCommand {
            index: 5,
            action: SpeakerAction::Toggle,
        })
    );
    assert_eq!(
        script_speaker_command_from_cgame(&CGameAudioEvent::AlertSpeaker {
            speaker_index: 2,
            action: ScriptSpeakerAction::On,
        }),
        Some(ScriptSpeakerCommand {
            index: 2,
            action: SpeakerAction::On,
        })
    );
    assert_eq!(
        script_speaker_command_from_cgame(&CGameAudioEvent::AlertSpeaker {
            speaker_index: 2,
            action: ScriptSpeakerAction::Off,
        }),
        Some(ScriptSpeakerCommand {
            index: 2,
            action: SpeakerAction::Off,
        })
    );
    assert!(
        script_speaker_command_from_cgame(&CGameAudioEvent::StopEntity { entity_num: 1 }).is_none()
    );
}

#[test]
fn route_cgame_output_routes_blood_gibs_and_deduplicates_bullet_decals() {
    use etgold_cgame::{CGameDecalEvent, CGameVfxEvent};

    let mut app = App::new();
    let mut frame = LiveFrame {
        active: true,
        ..LiveFrame::default()
    };
    frame.output.vfx.push(CGameVfxEvent {
        kind: VfxKind::BloodImpact,
        origin: glam::Vec3::new(10.0, 20.0, 30.0),
        direction_or_end: glam::Vec3::Z,
        scale: 1.0,
        color: [0.7, 0.05, 0.05, 1.0],
        duration_ms: 250,
    });
    frame.output.vfx.push(CGameVfxEvent {
        kind: VfxKind::Gibs,
        origin: glam::Vec3::new(40.0, 50.0, 60.0),
        direction_or_end: glam::Vec3::Z,
        scale: 1.2,
        color: [0.6, 0.04, 0.04, 1.0],
        duration_ms: 800,
    });
    frame.output.vfx.push(CGameVfxEvent {
        kind: VfxKind::ImpactSparks,
        origin: glam::Vec3::new(100.0, 0.0, 32.0),
        direction_or_end: glam::Vec3::X,
        scale: 0.8,
        color: [1.0, 0.85, 0.4, 1.0],
        duration_ms: 200,
    });
    frame.output.decals.push(CGameDecalEvent {
        kind: CgDecalKind::BulletHole,
        origin: glam::Vec3::new(100.0, 0.0, 32.0),
        normal: glam::Vec3::X,
        radius: 3.0,
    });

    app.insert_resource(frame)
        .init_resource::<ClientGameSession>()
        .init_resource::<HudViewModel>()
        .init_resource::<GoreSettings>()
        .add_message::<crate::audio::VoiceChatEvent>()
        .add_message::<ConsolePrintEvent>()
        .add_message::<PlaySoundEvent>()
        .add_message::<ScriptSpeakerCommand>()
        .add_message::<SpawnVfxEvent>()
        .add_message::<SpawnDecalEvent>()
        .add_message::<crate::render::splash::WaterSplashEvent>()
        .add_systems(Update, route_cgame_output_system);

    app.update();

    let vfx_events: Vec<_> = app
        .world()
        .resource::<Messages<SpawnVfxEvent>>()
        .iter_current_update_messages()
        .cloned()
        .collect();
    assert!(
        vfx_events
            .iter()
            .any(|e| matches!(e, SpawnVfxEvent::BloodPuff { .. })),
        "BloodImpact must route to SpawnVfxEvent::BloodPuff"
    );
    assert!(
        vfx_events
            .iter()
            .any(|e| matches!(e, SpawnVfxEvent::GibBurst { .. })),
        "Gibs must route to SpawnVfxEvent::GibBurst"
    );
    assert!(
        !vfx_events.iter().any(|e| matches!(
            e,
            SpawnVfxEvent::ImpactSparks {
                surface: ImpactSurface::Flesh,
                ..
            }
        )),
        "Blood/Gibs must never route to ImpactSparks"
    );

    let decal_events: Vec<_> = app
        .world()
        .resource::<Messages<SpawnDecalEvent>>()
        .iter_current_update_messages()
        .cloned()
        .collect();
    assert_eq!(decal_events.len(), 1);
    assert_eq!(decal_events[0].kind, DecalKind::BulletHole);
}

#[test]
fn local_client_gunfire_audio_plays_non_spatially_while_remote_stays_spatial() {
    let local_client = 3;
    let local_shot = CGameAudioEvent::Spatial {
        sound_path: "sound/weapons/mp40/mp40_fire.wav".into(),
        origin: glam::Vec3::new(120.0, 240.0, 64.0),
        entity_num: Some(local_client),
        volume: 1.0,
        max_distance: 1250.0,
    };
    match play_sound_from_cgame_for_listener(&local_shot, local_client) {
        Some(PlaySoundEvent::Entity {
            entity_num,
            channel,
            origin,
            ..
        }) => {
            assert_eq!(entity_num, local_client);
            assert_eq!(channel, crate::audio::SoundChannel::Weapon);
            assert_eq!(
                origin, None,
                "local player gunfire must play head-locked (non-spatial)"
            );
        }
        other => panic!("expected head-locked Entity sound, got {other:?}"),
    }

    let remote_shot = CGameAudioEvent::Spatial {
        sound_path: "sound/weapons/mp40/mp40_fire.wav".into(),
        origin: glam::Vec3::new(500.0, 240.0, 64.0),
        entity_num: Some(7),
        volume: 1.0,
        max_distance: 1250.0,
    };
    match play_sound_from_cgame_for_listener(&remote_shot, local_client) {
        Some(PlaySoundEvent::Entity {
            entity_num, origin, ..
        }) => {
            assert_eq!(entity_num, 7);
            assert!(
                origin.is_some(),
                "remote player gunfire must stay 3D spatialized"
            );
        }
        other => panic!("expected spatial Entity sound, got {other:?}"),
    }

    let local_channel = CGameAudioEvent::ChannelSound {
        entity_num: local_client,
        channel: etgold_cgame::CHAN_WEAPON,
        flags: 0,
        sound_path: "sound/weapons/mp40/mp40_reload.wav".into(),
        origin: Some(glam::Vec3::new(120.0, 240.0, 64.0)),
        volume: 1.0,
        max_distance: 1250.0,
    };
    match play_sound_from_cgame_for_listener(&local_channel, local_client) {
        Some(PlaySoundEvent::Entity { origin, .. }) => {
            assert_eq!(origin, None, "local ChannelSound must play non-spatially");
        }
        other => panic!("expected head-locked ChannelSound, got {other:?}"),
    }
}

#[test]
fn active_drop_returns_to_main_menu_with_connection_lost_dialog() {
    use crate::ui::connection::ConnectionDialog;

    let mut app = App::new();
    app.add_plugins(bevy::state::app::StatesPlugin)
        .init_state::<UiScreen>()
        .init_resource::<Time<Real>>()
        .init_resource::<CvarStore>()
        .init_resource::<ClientGameSession>()
        .init_resource::<HudViewModel>()
        .init_resource::<NetGraphHistory>()
        .init_resource::<ServerBrowserState>()
        .init_resource::<ConnectionUiState>()
        .init_resource::<SystemInfoState>()
        .add_message::<ConsolePrintEvent>()
        .add_message::<LoadMapRequest>()
        .add_message::<crate::audio::MusicCommand>()
        .add_message::<crate::audio::ClearLoopingSoundsEvent>()
        .add_message::<crate::ui::stats::UiServerCommand>()
        .add_systems(PreUpdate, net_receive_system);

    app.world_mut()
        .resource_mut::<NextState<UiScreen>>()
        .set(UiScreen::InGame);
    app.update();
    assert_eq!(
        *app.world().resource::<State<UiScreen>>().get(),
        UiScreen::InGame
    );

    {
        let mut session = app.world_mut().resource_mut::<ClientGameSession>();
        session.link.phase = LinkPhase::Active;
        session.link.drop_reason = Some(etgold_net::TIMEOUT_MESSAGE.to_owned());
    }
    app.update();
    app.update();

    assert_eq!(
        *app.world().resource::<State<UiScreen>>().get(),
        UiScreen::MainMenu
    );
    assert_eq!(
        app.world().resource::<ClientGameSession>().link.phase,
        LinkPhase::Idle
    );
    assert_eq!(
        app.world().resource::<ConnectionUiState>().dialog,
        Some(ConnectionDialog::Error {
            title: "Connection Lost".to_owned(),
            message: "Lost connection to the server.".to_owned(),
        })
    );

    // Dropping while still handshaking from the browser returns to the server browser.
    app.world_mut()
        .resource_mut::<NextState<UiScreen>>()
        .set(UiScreen::Connecting);
    app.update();
    {
        let mut session = app.world_mut().resource_mut::<ClientGameSession>();
        session.link.phase = LinkPhase::Handshake;
        session.link.drop_reason = Some("Server is full.".to_owned());
    }
    app.update();
    app.update();
    assert_eq!(
        *app.world().resource::<State<UiScreen>>().get(),
        UiScreen::ServerBrowser
    );
}

#[test]
fn interrupted_frame_freezes_player_and_sends_neutral_probe() {
    use etgold_cgame::CGameModule;
    use etgold_net::server_msg::build_server_message;
    use etgold_net::{
        CMD_BACKUP, ClcOp, Gamestate, MsgReader, NetSource, Netchan, PlayerState, ProtocolProfile,
        Snapshot, UserCmd, netchan_encode_from_header,
    };

    let mut app = frame_app();
    let (mut net, server) = connected_client(&CvarRegistry::new());
    let mut sv = Netchan::new(NetSource::Server, 0);

    let gs = Gamestate::default();
    let gs_payload = build_server_message(
        0,
        &[],
        Some(&gs),
        None,
        None,
        4242,
        sv.outgoing_sequence,
        ProtocolProfile::EtLegacy,
        |_| "",
    )
    .unwrap();
    for dgram in sv.transmit_all(&gs_payload).unwrap() {
        server.send_to(&dgram, net.local_addr()).unwrap();
    }
    poll_until(&mut net, |n| n.state() == ConnectionState::Primed);

    let snap = Snapshot {
        server_time: 1000,
        message_num: sv.outgoing_sequence,
        delta_num: -1,
        player_state: PlayerState {
            command_time: 1000,
            ..PlayerState::default()
        },
        valid: true,
        ..Snapshot::default()
    };
    let snap_payload = build_server_message(
        0,
        &[],
        None,
        None,
        Some((&snap, None, &gs.baselines)),
        4242,
        sv.outgoing_sequence,
        ProtocolProfile::EtLegacy,
        |_| "",
    )
    .unwrap();
    for dgram in sv.transmit_all(&snap_payload).unwrap() {
        server.send_to(&dgram, net.local_addr()).unwrap();
    }
    poll_until(&mut net, |n| n.state() == ConnectionState::Active);
    drain(&server);

    // Start the server clock at realtime 0 -> server_time 1000 and simulate >1 s of server
    // silence so the unresponsive-server freeze path engages.
    net.set_cgame_time(0, 8, 1.0).unwrap();
    net.simulate_server_silence(Duration::from_secs(2));
    for i in 0..CMD_BACKUP as i32 {
        net.push_usercmd(UserCmd {
            server_time: 1008 + i * 8,
            ..UserCmd::default()
        });
    }

    let origin = {
        let time = app.world().resource::<Time<Real>>();
        time.first_update().unwrap_or_else(|| time.startup())
    };
    {
        let mut session = app.world_mut().resource_mut::<ClientGameSession>();
        session.cgame.on_gamestate(&gs).unwrap();
        session.cgame.on_snapshot(Arc::new(snap)).unwrap();
        session.net = Some(net);
        session.link = LinkState::enter(LinkPhase::Active, 0.0);
        session.link.clipmap = Some(Arc::new(ClipMap::empty()));
        session.link.net_realtime = Some(origin + Duration::from_millis(600));
    }
    {
        let mut input = app.world_mut().resource_mut::<InputState>();
        input.view_angles_deg = [12.0, 45.0, 0.0];
        input.last_user_cmd.forward_move = 127;
        input.last_user_cmd.buttons = 1;
    }

    app.update();

    let frame = app.world().resource::<LiveFrame>();
    assert!(frame.active);
    assert!(frame.interrupted);
    assert_eq!(frame.cg_time_ms, 1600);
    assert_eq!(
        app.world()
            .resource::<ClientGameSession>()
            .cgame
            .prediction
            .current_cmd_number(),
        0,
        "frozen frames must not push movement usercmds into cgame prediction"
    );

    // Verify a `MoveNoDelta` probe packet reached the server.
    let mut sv_in = Netchan::new(NetSource::Server, 0);
    let mut buf = vec![0u8; 16_384];
    let (n, _) = server.recv_from(&mut buf).unwrap();
    let mut payload = sv_in
        .process(&buf[..n])
        .unwrap()
        .expect("netchan probe")
        .payload;
    netchan_encode_from_header(&mut payload, 4242, false, |_| "").unwrap();
    let mut r = MsgReader::new(&payload);
    for _ in 0..3 {
        r.read_long().unwrap();
    }
    assert_eq!(r.read_byte().unwrap(), ClcOp::MoveNoDelta as u8);

    // Attempting to turn or move on a subsequent interrupted frame remains frozen.
    {
        let mut input = app.world_mut().resource_mut::<InputState>();
        input.view_angles_deg = [30.0, 180.0, 0.0];
        input.last_user_cmd.forward_move = 127;
        input.last_user_cmd.up_move = 127;
    }
    app.world_mut()
        .resource_mut::<ClientGameSession>()
        .link
        .net_realtime = Some(origin + Duration::from_millis(700));
    app.update();

    assert_eq!(
        app.world().resource::<InputState>().view_angles_deg,
        [12.0, 45.0, 0.0]
    );
    assert_eq!(app.world().resource::<LiveFrame>().cg_time_ms, 1600);
    assert_eq!(
        app.world()
            .resource::<ClientGameSession>()
            .cgame
            .prediction
            .current_cmd_number(),
        0
    );
}

#[test]
fn anticheat_notice_extraction_and_drop_hint_formatting() {
    let notice = super::receive::extract_anticheat_notice(
        "cpm \"^9NxAC ^5Server - Slot #0 ^7Player ^5(86BA051F) - [WALLHACK]\n\"",
    );
    assert_eq!(
        notice.as_deref(),
        Some("NxAC Server - Slot #0 Player (86BA051F) - [WALLHACK]")
    );
    assert_eq!(
        super::receive::extract_anticheat_notice("cpm \"Player connected\""),
        None
    );

    let mut msg = "Lost connection to the server.".to_owned();
    super::receive::append_mod_anticheat_hint(&mut msg, Some("N!tmod NxAC"), notice.as_deref());
    assert!(msg.contains("Last anti-cheat notice: NxAC Server - Slot #0 Player"));
    assert!(msg.contains("closed-source N!tmod NxAC"));

    let mut plain = "Lost connection to the server.".to_owned();
    super::receive::append_mod_anticheat_hint(&mut plain, Some("ETPro b_anticheat"), None);
    assert!(plain.contains("enforces ETPro b_anticheat"));
    assert!(!plain.contains("Last anti-cheat notice:"));
}
