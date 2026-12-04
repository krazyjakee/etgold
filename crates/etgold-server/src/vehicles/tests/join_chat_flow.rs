//! Spectator join through the limbo menu, latched class changes and the ET:Legacy chat / voice
//! chat wire formats.

use etgold_net::{UserCmd, angle2short};
use etgold_physics::bg_classes::{PC_ENGINEER, PC_MEDIC, PC_SOLDIER, WP_MEDIC_SYRINGE, WP_PLIERS};
use etgold_physics::{PERS_TEAM, PmFlags, PmType, TEAM_SPECTATOR, owns_weapon};

use super::{
    NativeVehicleGameHost, TestBridge, duel_test_world, run_to_next_wave, test_host, think,
};
use crate::game_abi::{GameEngineBridge, GameHost};
use crate::interest::EntityTeam;
use crate::vehicles::player::REEQUIP_SPAWN_RADIUS;

/// `CS_FIRETEAMS` slot 0.
const CS_FIRETEAMS: u16 = 893;

fn in_limbo(host: &NativeVehicleGameHost, cid: i32) -> bool {
    host.players[&cid].pm_ps.pm_flags.contains(PmFlags::LIMBO)
}

fn alive(host: &NativeVehicleGameHost, cid: i32) -> bool {
    host.player_health(cid).is_some_and(|h| h > 0)
}

fn sent_to(bridge: &TestBridge, cid: i32) -> Vec<String> {
    bridge
        .server_commands
        .iter()
        .filter(|(dst, _)| *dst == cid)
        .map(|(_, line)| line.clone())
        .collect()
}

#[test]
fn class_change_after_walking_off_the_spawn_latches_until_the_next_spawn() {
    let mut bridge = TestBridge::new(duel_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    host.client_begin(0, &mut bridge).expect("begin");
    assert_eq!(host.player_class(0), Some(PC_SOLDIER));
    let spawn = host.client_player_state(0).origin;
    for step in 1..=10 {
        let cmd = UserCmd {
            server_time: step * 50,
            forward_move: 127,
            angles: [0, angle2short(0.0) as i32, 0],
            ..Default::default()
        };
        think(&mut host, &mut bridge, 0, cmd);
    }
    let moved = host.client_player_state(0).origin;
    assert!(
        moved.truncate().distance(spawn.truncate()) > REEQUIP_SPAWN_RADIUS,
        "walked off the spawn: {spawn:?} -> {moved:?}"
    );

    // Out in the field the pick only latches (`Cmd_Team_f`): class and weapons stay put.
    let weapons = host.client_player_state(0).weapons;
    bridge.set_argv(&["team", "r", "2", "0", "0"]);
    host.client_command(0, &mut bridge).expect("engineer");
    assert_eq!(host.player_class(0), Some(PC_SOLDIER));
    let ps = host.client_player_state(0);
    assert_eq!(ps.weapons, weapons);
    assert!(!owns_weapon(ps.weapons, WP_PLIERS));
    assert!(bridge.get_configstring(689).contains("\\c\\0\\lc\\2"));

    // The latched class is what the next spawn hands out.
    let now = 1_000;
    host.last_frame_time = now;
    host.kill_player(0, now, bridge.collision_world());
    host.force_limbo(0, now);
    assert_eq!(host.player_class(0), Some(PC_SOLDIER));
    run_to_next_wave(&mut host, &mut bridge, 0, now);
    assert!(alive(&host, 0));
    assert_eq!(host.player_class(0), Some(PC_ENGINEER));
    assert!(owns_weapon(host.client_player_state(0).weapons, WP_PLIERS));
}

#[test]
fn fresh_human_joins_as_spectator_and_deploys_through_limbo_on_the_wave() {
    let mut bridge = TestBridge::new(duel_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    // A fresh human, a bot and a map-change reconnect.
    host.client_connect(0, true, false, &mut bridge)
        .expect("human connect");
    host.client_connect(1, true, true, &mut bridge)
        .expect("bot connect");
    host.client_connect(3, false, false, &mut bridge)
        .expect("reconnect");
    for cid in [0, 1, 3] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }

    // `ClientBegin` as `TEAM_SPECTATOR`: team 3 in `CS_PLAYERS` opens the client's onboarding /
    // limbo menu on fresh connections and fresh rounds alike. Bots still go straight onto a team.
    for cid in [0, 3] {
        let ps = host.client_player_state(cid);
        assert_eq!(i32::from(ps.persistant[PERS_TEAM]), TEAM_SPECTATOR);
        assert_eq!(ps.pm_type, PmType::Spectator as i32);
        assert!(!host.snapshot_entities().iter().any(|e| e.number == cid));
    }
    assert!(bridge.get_configstring(689).contains("\\t\\3"));
    assert!(alive(&host, 1), "bot client 1 spawned");
    assert_eq!(host.players[&1].team, EntityTeam::Allies);

    // The limbo menu's `team` pick waits in limbo for the team's reinforcement wave.
    let joined = 1_000;
    host.last_frame_time = joined;
    bridge.set_argv(&["team", "r", "1", "0", "0"]);
    host.client_command(0, &mut bridge).expect("join axis");
    assert_eq!(host.players[&0].team, EntityTeam::Axis);
    assert!(!alive(&host, 0) && in_limbo(&host, 0));
    assert!(bridge.get_configstring(689).contains("\\t\\1"));
    let wave = run_to_next_wave(&mut host, &mut bridge, 0, joined);
    assert!(alive(&host, 0));
    assert_eq!(host.player_class(0), Some(PC_MEDIC));
    assert!(owns_weapon(
        host.client_player_state(0).weapons,
        WP_MEDIC_SYRINGE
    ));

    // Death -> limbo: a limbo menu pick takes effect on the next wave, not before.
    let died = wave + 1_000;
    host.last_frame_time = died;
    host.kill_player(0, died, bridge.collision_world());
    host.force_limbo(0, died);
    bridge.set_argv(&["team", "r", "2", "0", "0"]);
    host.client_command(0, &mut bridge).expect("limbo pick");
    assert_eq!(host.player_class(0), Some(PC_MEDIC));
    assert!(bridge.get_configstring(689).contains("\\c\\1\\lc\\2"));
    run_to_next_wave(&mut host, &mut bridge, 0, died);
    assert!(alive(&host, 0));
    assert_eq!(host.player_class(0), Some(PC_ENGINEER));
    assert!(owns_weapon(host.client_player_state(0).weapons, WP_PLIERS));
}

#[test]
fn chat_and_voice_chat_use_the_legacy_wire_formats() {
    let mut bridge = TestBridge::new(duel_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    // 0 and 2 are Axis, 1 is Allies.
    for cid in [0, 1, 2] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }
    let o = host.players[&0].pm_ps.origin;
    let at = format!("{} {} {}", o.x as i32, o.y as i32, o.z as i32);

    // `say_buddy` outside a fireteam only reaches the sender.
    let buddy = vec![format!("tchat \"^3on me\" 0 {at}")];
    bridge.set_argv(&["say_buddy", "on", "me"]);
    host.client_command(0, &mut bridge).expect("say_buddy");
    assert_eq!(sent_to(&bridge, 0), buddy);
    assert!(sent_to(&bridge, 2).is_empty());

    // With a fireteam (`CS_FIRETEAMS` member mask) it reaches the members only.
    let members = format!("{:032x}", 0b101u128);
    let fireteam = format!("\\id\\0\\l\\0\\p\\0\\n\\Able\\t\\1\\c\\{members}");
    bridge.set_configstring(CS_FIRETEAMS, &fireteam);
    bridge.server_commands.clear();
    host.client_command(0, &mut bridge)
        .expect("fireteam say_buddy");
    for cid in [0, 2] {
        assert_eq!(sent_to(&bridge, cid), buddy);
    }
    assert!(sent_to(&bridge, 1).is_empty());

    let no_location = vec!["chat \"^7(Player0^7): ^5regroup\" 0".to_owned()];
    bridge.server_commands.clear();
    bridge.set_argv(&["say_teamnl", "regroup"]);
    host.client_command(0, &mut bridge).expect("say_teamnl");
    assert_eq!(sent_to(&bridge, 2), no_location);
    assert!(sent_to(&bridge, 1).is_empty());

    // Global `vsay`: `vchat voiceonly client id random vsayNum "custom"` to everyone.
    bridge.server_commands.clear();
    bridge.set_argv(&["vsay", "Hi"]);
    host.client_command(0, &mut bridge).expect("vsay");
    for cid in [0, 1, 2] {
        let lines = sent_to(&bridge, cid);
        assert_eq!(lines.len(), 1, "{lines:?}");
        let t: Vec<&str> = lines[0].split(' ').collect();
        assert_eq!(t[..4], ["vchat", "0", "0", "Hi"]);
        let random: f32 = t[4].parse().expect("random");
        assert!((0.0..=1.0).contains(&random));
        assert_eq!(t[5..], ["-1", "\"\""]);
    }

    // `vsay_team [vsayNum] id custom`: `vtchat` with the sender origin, team only.
    bridge.server_commands.clear();
    bridge.set_argv(&["vsay_team", "3", "Medic", "need", "a", "medic"]);
    host.client_command(0, &mut bridge).expect("vsay_team");
    let head = format!("vtchat 0 0 Medic {at} ");
    for cid in [0, 2] {
        let lines = sent_to(&bridge, cid);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].starts_with(&head), "{lines:?}");
        assert!(lines[0].ends_with(" 3 \"need a medic\""), "{lines:?}");
    }
    assert!(sent_to(&bridge, 1).is_empty());

    // `vosay_buddy class count clients... id`: voice only, listed fireteam members.
    bridge.server_commands.clear();
    bridge.set_argv(&["vosay_buddy", "-1", "1", "2", "Hi"]);
    host.client_command(0, &mut bridge).expect("vosay_buddy");
    let head = format!("vbchat 1 0 Hi {at} ");
    let lines = sent_to(&bridge, 2);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].starts_with(&head), "{lines:?}");
    assert!(sent_to(&bridge, 0).is_empty());
    assert!(sent_to(&bridge, 1).is_empty());

    // `G_Voice` squelch: 4 voice chats per 30 s (`g_voiceChatsAllowed`), then ignored.
    let spam = vec!["cp \"^1Spam Protection^7: VoiceChat ignored\"".to_owned()];
    bridge.set_argv(&["vsay", "Thanks"]);
    bridge.server_commands.clear();
    host.client_command(0, &mut bridge).expect("4th vsay");
    assert_eq!(sent_to(&bridge, 1).len(), 1);
    bridge.server_commands.clear();
    host.client_command(0, &mut bridge).expect("5th vsay");
    assert!(sent_to(&bridge, 1).is_empty());
    assert_eq!(sent_to(&bridge, 0), spam);
    host.last_frame_time = 30_000;
    bridge.server_commands.clear();
    host.client_command(0, &mut bridge).expect("squelch over");
    assert_eq!(sent_to(&bridge, 1).len(), 1);
}
