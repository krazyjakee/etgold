use super::ammo::*;
use super::crosshair::*;
use super::feeds::*;
use super::hud::*;
use super::panels::*;
use etgold_cgame::bg_public::{EF_AAGUN_ACTIVE, EF_MG42_ACTIVE, EF_MOUNTEDTANK, PW_OPS_DISGUISED};
use etgold_physics::weapon_entry;

use crate::ui::state::{BigPopupKind, PopupKind, PopupRequest};
use crate::ui::{
    ChatEntry, FireteamViewModel, HudViewModel, PlayerClass, ScoreboardViewModel, Team,
};
use bevy::prelude::*;
use etgold_cgame::{
    CGameChatMessage, CGameHudAlert, CGameKillFeedEntry, CS_PLAYERS, CS_SERVERINFO,
};
use etgold_cgame::{
    CGameHitEvent, CGameOutput, CGameRenderEvent, CGameState, GameStateKind, HitEventKind,
    HudAlertChannel, InterpolatedEntity, MeansOfDeath, PlayerClass as CgClass, PopupIcon,
    SkillCategory, SkillLevelTable, Team as CgTeam, TeamLandmineSupply, WeaponId, rank_title,
};
use etgold_net::EntityState;
use etgold_net::{PlayerState, Snapshot};
use etgold_physics::DynamicEntityCollider;
use etgold_physics::contents::{CONTENTS_BODY, CONTENTS_SOLID};
use etgold_physics::weapon::WeaponState;

use super::*;
use crate::ui::ChatChannel;

fn apply_player_state(
    hud: &mut HudViewModel,
    ps: &PlayerState,
    state: &CGameState,
    server_time_ms: i32,
) {
    apply_player_state_with_context(hud, ps, state, server_time_ms, None, None);
}

/// `weaponTable[w].ammoIndex` (`bg_misc.c`).
fn ammo_index(weapon: i32) -> usize {
    weapon_entry(weapon).ammo_index.max(0) as usize
}

/// `weaponTable[w].clipIndex`: akimbo weapons keep their own magazine slots (`35` / `36`).
fn clip_index(weapon: i32) -> usize {
    weapon_entry(weapon).clip_index.max(0) as usize
}

fn recorded_snapshot() -> Snapshot {
    let mut ps = PlayerState {
        client_num: 1,
        weapon: 8, // WP_THOMPSON
        cur_weap_heat: 51,
        viewangles: glam::Vec3::new(0.0, -90.0, 0.0),
        ..PlayerState::default()
    };
    ps.stats[STAT_HEALTH] = 87;
    ps.stats[STAT_MAX_HEALTH] = 125;
    ps.stats[STAT_PLAYER_CLASS] = 1; // PC_MEDIC
    ps.stats[STAT_XP] = 1234;
    ps.stats[STAT_SPRINTTIME] = 10_000;
    ps.persistant[PERS_TEAM] = 2; // TEAM_ALLIES
    ps.ammoclip[8] = 24;
    ps.ammo[8] = 60;
    Snapshot {
        server_time: 61_000,
        valid: true,
        player_state: ps,
        ..Snapshot::default()
    }
}

fn recorded_state() -> CGameState {
    let mut state = CGameState::new();
    state.local_client_num = 1;
    state.apply_configstring(
        CS_SERVERINFO,
        r"\mapname\oasis\sv_hostname\ETGold Test\timelimit\20",
    );
    state.apply_configstring(CS_PLAYERS + 1, r"\n\^2PlayerOne\t\2\c\1\w\8\r\4\s\1321100");
    state.apply_configstring(CS_PLAYERS + 2, r"\n\^1EnemyTwo\t\1\c\0\w\3\r\2\s\1000010");
    state.match_info.level_start_time_ms = 1_000;
    state
}

#[test]
fn snapshot_and_cgame_state_map_to_hud_view_model() {
    let snap = recorded_snapshot();
    let state = recorded_state();
    let mut hud = HudViewModel::default();
    apply_player_state(&mut hud, &snap.player_state, &state, snap.server_time);
    apply_match_state(&mut hud, &state, snap.server_time);

    assert_eq!(hud.health, 87);
    assert_eq!(hud.max_health, 125);
    assert!((hud.stamina - 0.5).abs() < 1e-6);
    assert_eq!(hud.team, Team::Allies);
    assert_eq!(hud.player_class, PlayerClass::Medic);
    assert_eq!(hud.weapon_name, WeaponId::Thompson.def().name);
    assert_eq!((hud.ammo_clip, hud.ammo_reserve), (24, 60));
    assert!((hud.weapon_heat - 0.2).abs() < 1e-6);
    assert_eq!(hud.xp, 1234);
    assert_eq!(hud.rank, 4);
    assert_eq!(hud.rank_name, rank_title(CgTeam::Allies, 4));
    assert!((hud.yaw_deg - 270.0).abs() < 1e-4);
    assert_eq!(hud.round_time_secs, 60);
    assert_eq!(hud.round_limit_secs, 20 * 60);
}

#[test]
fn scoreboard_and_fireteam_use_the_live_roster() {
    let mut state = recorded_state();
    if let Some(p) = state.players.get_mut(&2) {
        p.ping = 48;
    }
    let mut sb = ScoreboardViewModel::default();
    build_scoreboard(&mut sb, &state);
    assert_eq!(sb.server_name, "ETGold Test");
    assert_eq!(sb.allies_players.len(), 1);
    assert_eq!(sb.axis_players.len(), 1);
    assert_eq!(sb.axis_players[0].ping_ms, 48);

    let mut ft = FireteamViewModel::default();
    build_fireteam(&mut ft, &state, (87, 125));
    assert!(!ft.in_fireteam);
}

/// #262: `CG_ObjectivePrint` shows while near and never covers a server centerprint.
#[test]
fn objective_print_uses_the_free_centerprint_slot_briefly() {
    let near = |text: &str| CGameOutput {
        alerts: vec![CGameHudAlert {
            channel: HudAlertChannel::ObjectivePrint,
            message: text.to_owned(),
            team: None,
            duration_ms: 250,
            icon: None,
        }],
        ..CGameOutput::default()
    };
    let mut hud = HudViewModel::default();
    let console = apply_cgame_feeds(&mut hud, &near("You are near the Old City Wall"));
    assert!(console.is_empty());
    assert_eq!(
        hud.center_print.as_deref(),
        Some("You are near the Old City Wall")
    );
    assert!((hud.center_print_ttl - 0.25).abs() < 1e-6);

    hud.center_print = Some("Axis have breached the wall!".to_owned());
    hud.center_print_ttl = 3.0;
    apply_cgame_feeds(&mut hud, &near("You are near the Old City Wall"));
    assert_eq!(
        hud.center_print.as_deref(),
        Some("Axis have breached the wall!")
    );
}

#[test]
fn alerts_chat_and_kills_reach_the_hud_feeds() {
    let mut hud = HudViewModel::default();
    let out = CGameOutput {
        alerts: vec![
            CGameHudAlert {
                channel: HudAlertChannel::CenterPrint,
                message: "test\n".to_owned(),
                team: None,
                duration_ms: 3000,
                icon: None,
            },
            CGameHudAlert {
                channel: HudAlertChannel::Popup,
                message: "popup test".to_owned(),
                team: None,
                duration_ms: 4000,
                icon: None,
            },
        ],
        chat: vec![CGameChatMessage {
            client_num: Some(2),
            text: "EnemyTwo^7: ^2hi".to_owned(),
            team_only: true,
            origin: None,
            location: None,
        }],
        kill_feed: vec![CGameKillFeedEntry {
            timestamp_ms: 0,
            attacker_client_num: Some(2),
            attacker_name: Some("EnemyTwo".to_owned()),
            victim_client_num: 1,
            victim_name: "PlayerOne".to_owned(),
            means_of_death: MeansOfDeath::Mp40,
            is_suicide: false,
            headshot: false,
            weapon: WeaponId::Mp40,
        }],
        ..CGameOutput::default()
    };
    let console = apply_cgame_feeds(&mut hud, &out);
    assert_eq!(hud.center_print.as_deref(), Some("test"));
    assert!((hud.center_print_ttl - 3.0).abs() < 1e-6);
    assert_eq!(
        hud.feedback.popups,
        vec![PopupRequest::Message {
            kind: PopupKind::Message,
            text: "popup test".to_owned()
        }]
    );
    assert!(hud.chat_log.is_empty());
    assert_eq!(
        console,
        vec![
            "[skipnotify]test".to_owned(),
            "[skipnotify]popup test".to_owned()
        ]
    );

    // Chat, obituaries and XP need the cgame state.
    let mut state = recorded_state();
    state.team_info.insert(
        2,
        etgold_cgame::TeamInfoEntry {
            client_num: 2,
            location: glam::Vec3::new(-4100.0, 4100.0, 0.0),
            health: 50,
            ..Default::default()
        },
    );
    let mut out = out;
    out.chat[0].text = "^5push".to_owned();
    out.xp_gains.push(etgold_cgame::CGameXpGain {
        skill: 1,
        points: 3.0,
        reason: "kill".to_owned(),
    });
    let ctx = FeedContext {
        team_chats_only: true,
        mention: true,
        chat_ttl_secs: 8.0,
        grid: Some(etgold_cgame::LocationGrid::new(&etgold_cgame::MapCoords {
            mins: glam::Vec2::new(-4200.0, 4200.0),
            maxs: glam::Vec2::new(4200.0, -4200.0),
        })),
    };
    let feeds = apply_cgame_hud_feeds(&mut hud, &out, &state, &ctx);
    assert_eq!(hud.chat_log.len(), 1);
    assert_eq!(hud.chat_log[0].channel, ChatChannel::Team);
    assert_eq!(hud.chat_log[0].message, "(^1EnemyTwo^7)^3(A,0^3)^5: ^5push");
    assert!((hud.chat_log[0].ttl_secs - 8.0).abs() < 1e-6);
    assert_eq!(feeds.console.len(), 1);
    let Some(PopupRequest::Obituary(ob)) = hud.feedback.popups.last() else {
        panic!("missing obituary");
    };
    assert_eq!(ob.means_of_death, MeansOfDeath::Mp40);
    assert_eq!(ob.victim_team, Team::Allies);
    assert_eq!(ob.attacker.as_ref().map(|a| a.2), Some(Team::Axis));
    assert_eq!(hud.feedback.xp_gains.len(), 1);

    // `cg_teamChatsOnly` hides global chat in game but still prints it.
    out.chat[0].team_only = false;
    out.chat[0].text = "^1EnemyTwo^7: ^2hi PlayerOne".to_owned();
    let feeds = apply_cgame_hud_feeds(&mut hud, &out, &state, &ctx);
    assert_eq!(hud.chat_log.len(), 1);
    assert_eq!(feeds.console.len(), 1);
    assert!(feeds.console[0].contains("hi PlayerOne"));
    let ctx = FeedContext {
        team_chats_only: false,
        ..ctx
    };
    let feeds = apply_cgame_hud_feeds(&mut hud, &out, &state, &ctx);
    assert!(feeds.mentioned);
    assert!(
        hud.chat_log[1]
            .message
            .starts_with(crate::ui::chat::MENTION_PREFIX)
    );
}

#[test]
fn followed_player_uses_its_team_charge_times_and_banner_skips_chat() {
    // #299: the playerstate client (here followed client 2, Axis Medic) and its team's
    // `CS_CHARGETIMES`, not the local player and the serverinfo times.
    let mut state = recorded_state();
    let mut times = [state.match_info.charge_config; 2];
    times[0].medic_ms = 10_000;
    times[1].medic_ms = 40_000;
    state.team_charge_times = Some(times);
    let mut ps = recorded_snapshot().player_state;
    ps.client_num = 2;
    ps.persistant[PERS_TEAM] = 1; // TEAM_AXIS
    ps.class_weapon_time = 55_000;
    let mut hud = HudViewModel::default();
    apply_player_state(&mut hud, &ps, &state, 60_000);
    assert!(
        (hud.charge_fraction - 0.5).abs() < 1e-3,
        "{}",
        hud.charge_fraction
    );
    assert_eq!(hud.rank, 2, "followed player's rank");

    let out = CGameOutput {
        alerts: vec![CGameHudAlert {
            channel: HudAlertChannel::Banner,
            message: "Server restarting".to_owned(),
            team: None,
            duration_ms: 4000,
            icon: None,
        }],
        ..CGameOutput::default()
    };
    let _ = apply_cgame_hud_feeds(&mut hud, &out, &state, &FeedContext::default());
    assert!(
        hud.chat_log.is_empty(),
        "bannerprints render in the banner component"
    );
}

#[test]
fn disguised_covert_ops_wear_their_victims_identity() {
    // #272: ET:Legacy `dn` = disguiseClientNum; vanilla `dn` / `dr` = name / rank.
    let mut state = recorded_state();
    let mut spy = state.players[&2].clone();
    spy.disguised_name = Some("1".to_owned());
    let engineer = 2 << (PW_OPS_DISGUISED + 1);
    let shown = disguise_identity(
        &state,
        &spy,
        engineer | 1 << PW_OPS_DISGUISED,
        CgTeam::Allies,
    );
    assert_eq!(shown.name, "^2PlayerOne");
    assert_eq!(shown.rank, 4);
    assert_eq!(shown.class, CgClass::Engineer);
    assert_eq!(shown.team, CgTeam::Allies);
    spy.disguised_name = Some("Fake".to_owned());
    spy.disguised_rank = 3;
    state.players.insert(2, spy.clone());
    let shown = disguise_identity(&state, &spy, 1 << PW_OPS_DISGUISED, CgTeam::Allies);
    assert_eq!((shown.name.as_str(), shown.rank), ("Fake", 3));
}

#[test]
fn cpm_icons_select_the_popup_kind() {
    let mut hud = HudViewModel::default();
    let out = CGameOutput {
        alerts: vec![CGameHudAlert {
            channel: HudAlertChannel::Popup,
            message: "Bob disconnected".to_owned(),
            team: None,
            duration_ms: 4000,
            icon: Some(PopupIcon::Disconnect),
        }],
        ..CGameOutput::default()
    };
    apply_cgame_feeds(&mut hud, &out);
    assert_eq!(
        hud.feedback.popups,
        vec![PopupRequest::Message {
            kind: PopupKind::Connect,
            text: "Bob disconnected".to_owned()
        }]
    );
}

#[test]
fn local_rank_and_skill_ups_queue_big_popups() {
    let mut state = recorded_state();
    let mut prev = None;
    assert!(detect_level_ups(&mut prev, &state).is_empty());
    if let Some(p) = state.players.get_mut(&1) {
        p.rank += 1;
        p.skill_levels[4] += 1;
    }
    let ups = detect_level_ups(&mut prev, &state);
    assert_eq!(ups.len(), 2);
    assert_eq!(ups[0].kind, BigPopupKind::Rank);
    assert!(ups[0].text.starts_with("Promoted to rank "));
    assert_eq!(ups[1].kind, BigPopupKind::Skill);
    assert!(
        ups[1]
            .text
            .starts_with("Increased Light Weapons skill to level ")
    );
    assert!(detect_level_ups(&mut prev, &state).is_empty());
}

#[test]
fn feedback_state_tracks_warmup_spread_and_enemy_wave() {
    let snap = recorded_snapshot();
    let mut state = recorded_state();
    state.match_info.game_state = GameStateKind::WarmupCountdown;
    state.match_info.warmup_end_time_ms = 64_500;
    let mut hud = HudViewModel {
        team: Team::Allies,
        ..Default::default()
    };
    let mut ps = snap.player_state.clone();
    ps.aim_spread_scale = 255;
    ps.velocity = glam::Vec3::new(320.0, 0.0, 0.0);
    apply_feedback_state(&mut hud, &ps, &ps, &state, 61_000);
    let fb = &hud.feedback;
    assert!(fb.warmup && !fb.playing);
    assert_eq!(fb.warmup_countdown_secs, Some(4));
    assert!((fb.aim_spread - 1.0).abs() < 1e-6);
    assert!((fb.speed_ups - 320.0).abs() < 1e-3);
    assert_eq!(fb.enemy_limbo_secs, 30);
    assert_eq!(fb.own_limbo_secs, 20);
    assert_eq!(fb.level_elapsed_ms, 60_000);
    assert!(!fb.free_spectating);
}

#[test]
fn filter_viewed_hits_matches_cg_play_hit_sound_rules() {
    let hits = [
        CGameHitEvent {
            attacker_client_num: 3,
            kind: etgold_cgame::HitEventKind::Head,
        },
        CGameHitEvent {
            attacker_client_num: 7,
            kind: etgold_cgame::HitEventKind::Body,
        },
    ];
    // Own hit plays.
    let own: Vec<_> = filter_viewed_hits(&hits, 3, 3, CgTeam::Axis, 0).collect();
    assert_eq!(own, vec![HitEventKind::Head]);
    // Following another player as a spectator plays the followed player's hits.
    let spec: Vec<_> = filter_viewed_hits(&hits, 3, 1, CgTeam::Spectator, 0).collect();
    assert_eq!(spec, vec![HitEventKind::Head]);
    // Following a teammate while in limbo also plays their hits (`PMF_LIMBO`).
    let limbo: Vec<_> = filter_viewed_hits(&hits, 3, 1, CgTeam::Axis, PMF_LIMBO).collect();
    assert_eq!(limbo, vec![HitEventKind::Head]);
    // Following someone else while neither spectator nor in limbo suppresses hits.
    let non_limbo: Vec<_> = filter_viewed_hits(&hits, 3, 1, CgTeam::Axis, 0).collect();
    assert!(non_limbo.is_empty());
}

#[test]
fn alternate_weapon_modes_share_ammo_pools() {
    assert_eq!(ammo_index(40), 25); // GARAND_SCOPE
    assert_eq!(clip_index(45), 35); // AKIMBO_SILENCEDCOLT keeps the akimbo clip
    assert_eq!(ammo_index(45), 7);
    assert_eq!(ammo_index(8), 8);
}

fn chat(message: &str) -> ChatEntry {
    ChatEntry {
        channel: ChatChannel::Global,
        sender: String::new(),
        message: message.to_owned(),
        ttl_secs: 10.0,
    }
}

#[test]
fn chat_log_trim_keeps_buffer_when_under_cap_and_drops_oldest_over_it() {
    let mut log: Vec<ChatEntry> = (0..4).map(|i| chat(&i.to_string())).collect();
    let ptr = log.as_ptr();
    trim_chat_log(&mut log);
    assert_eq!(log.len(), 4);
    assert_eq!(log.as_ptr(), ptr, "no reallocation when nothing is trimmed");

    let mut log: Vec<ChatEntry> = (0..MAX_CHAT_LINES + 3)
        .map(|i| chat(&i.to_string()))
        .collect();
    let ptr = log.as_ptr();
    trim_chat_log(&mut log);
    assert_eq!(log.len(), MAX_CHAT_LINES);
    assert_eq!(log[0].message, "3");
    assert_eq!(log.as_ptr(), ptr, "trimmed in place");
}

#[test]
fn hud_signature_ignores_per_frame_readouts() {
    let mut hud = HudViewModel::default();
    let mut tracker = FeedbackTracker::default();
    let out = CGameOutput::default();
    let base = hud_signature(&hud, &mut tracker, &out);
    hud.yaw_deg = 123.0;
    hud.feedback.lag_frame_offset_ms = Some(12);
    hud.feedback.speed_ups = 300.0;
    hud.feedback.ping_ms = Some(40);
    hud.center_print_ttl = 2.5;
    assert_eq!(hud_signature(&hud, &mut tracker, &out), base);
    hud.health = 42;
    assert_ne!(hud_signature(&hud, &mut tracker, &out), base);
    let changed = hud_signature(&hud, &mut tracker, &out);
    hud.chat_log.push(chat("hi"));
    assert_ne!(hud_signature(&hud, &mut tracker, &out), changed);
}

#[test]
fn set_str_reuses_the_buffer_when_unchanged() {
    let mut hud = HudViewModel::default();
    set_str(&mut hud.weapon_name, "MP40");
    let ptr = hud.weapon_name.as_ptr();
    set_str(&mut hud.weapon_name, "MP40");
    assert_eq!(hud.weapon_name.as_ptr(), ptr);
    set_str(&mut hud.weapon_name, "Thompson");
    assert_eq!(hud.weapon_name, "Thompson");
}

#[test]
fn mounted_guns_override_hud_weapon_icon_and_hide_clip_ammo() {
    let mut state = recorded_state();
    let mut ps = recorded_snapshot().player_state;
    let mut hud = HudViewModel::default();

    // Stationary MG42 (`EF_MG42_ACTIVE`) overrides handheld Thompson.
    ps.e_flags = EF_MG42_ACTIVE;
    apply_player_state(&mut hud, &ps, &state, 10_000);
    assert_eq!(hud.weapon_name, "MG42");
    assert_eq!((hud.ammo_clip, hud.ammo_reserve), (-1, -1));

    // AA gun (`EF_AAGUN_ACTIVE`) also shows MG42.
    ps.e_flags = EF_AAGUN_ACTIVE;
    apply_player_state(&mut hud, &ps, &state, 10_000);
    assert_eq!(hud.weapon_name, "MG42");
    assert_eq!((hud.ammo_clip, hud.ammo_reserve), (-1, -1));

    // Mounted tank respects `tank_density & 8` (Browning vs MG42) regardless of gunner team.
    ps.e_flags = EF_MOUNTEDTANK;
    apply_player_state_with_context(&mut hud, &ps, &state, 10_000, Some(8), None);
    assert_eq!(hud.weapon_name, "Browning");
    apply_player_state_with_context(&mut hud, &ps, &state, 10_000, Some(0), None);
    assert_eq!(hud.weapon_name, "MG42");
    // Without tank entity density, falls back to gunner team (Allies -> Browning).
    apply_player_state(&mut hud, &ps, &state, 10_000);
    assert_eq!(hud.weapon_name, "Browning");

    // Community mod weapons (Jaymod M97 shotgun, silEnT PPSh-41) display HUD names & ammo.
    ps.e_flags = 0;
    state.game_profile = etgold_cgame::GameProfile::Jaymod;
    ps.weapon = etgold_physics::WP_MOD_SHOTGUN;
    ps.ammoclip[etgold_physics::WP_MOD_SHOTGUN as usize] = 6;
    ps.ammo[etgold_physics::WP_MOD_SHOTGUN as usize] = 18;
    apply_player_state(&mut hud, &ps, &state, 10_000);
    assert_eq!(hud.weapon_name, "M97 Shotgun");
    assert_eq!((hud.ammo_clip, hud.ammo_reserve), (6, 18));

    state.game_profile = etgold_cgame::GameProfile::Silent;
    ps.weapon = etgold_physics::WP_MOD_PPSH;
    ps.ammoclip[etgold_physics::WP_MOD_PPSH as usize] = 71;
    ps.ammo[etgold_physics::WP_MOD_PPSH as usize] = 142;
    apply_player_state(&mut hud, &ps, &state, 10_000);
    assert_eq!(hud.weapon_name, "PPSh-41");
    assert_eq!((hud.ammo_clip, hud.ammo_reserve), (71, 142));
}

#[test]
fn weapon_table_ammo_covers_akimbo_silenced_knife_mounted_and_riflenade_skills() {
    // #383: Akimbo Colt (35) and Akimbo Luger (36) keep their own magazine slots.
    assert_eq!((clip_index(35), ammo_index(35)), (35, 7));
    assert_eq!((clip_index(36), ammo_index(36)), (36, 2));
    assert_eq!((clip_index(45), ammo_index(45)), (35, 7));
    assert_eq!((clip_index(46), ammo_index(46)), (36, 2));

    let mut state = recorded_state();
    let mut ps = recorded_snapshot().player_state;
    let mut hud = HudViewModel::default();

    // Unequal Akimbo Colt magazines: sidearm Colt (slot 7) = 6, akimbo Colt (slot 35) = 5,
    // reserve (slot 7) = 32 -> "6:5/32", clip fraction = 11 / 16.
    ps.weapon = WeaponId::AkimboColt.as_i32();
    ps.ammoclip[7] = 6;
    ps.ammoclip[35] = 5;
    ps.ammo[7] = 32;
    let val = player_ammo_value(&ps, &state, None);
    assert_eq!(
        (val.akimbo, val.ammo, val.clips, val.max_ammo),
        (6, 5, 32, 16)
    );
    assert!((val.clip_fraction(ps.weapon).unwrap() - 11.0 / 16.0).abs() < 1e-6);
    apply_player_state(&mut hud, &ps, &state, 10_000);
    assert_eq!(
        (hud.ammo_akimbo, hud.ammo_clip, hud.ammo_reserve),
        (6, 5, 32)
    );

    // Unequal silenced Akimbo Luger pair: Luger (slot 2) = 3, akimbo (slot 36) = 7, reserve = 24.
    ps.weapon = WeaponId::AkimboSilencedLuger.as_i32();
    ps.ammoclip[2] = 3;
    ps.ammoclip[36] = 7;
    ps.ammo[2] = 24;
    let luger = player_ammo_value(&ps, &state, None);
    assert_eq!(
        (luger.akimbo, luger.ammo, luger.clips, luger.max_ammo),
        (3, 7, 24, 16)
    );

    // Knife hides ammo completely (never 0/0).
    ps.weapon = WeaponId::Knife.as_i32();
    let knife = player_ammo_value(&ps, &state, None);
    assert_eq!(knife, PlayerAmmoValue::HIDDEN);
    assert!(knife.clip_fraction(ps.weapon).is_none());

    // Mounted gun hides ammo completely.
    ps.weapon = WeaponId::Thompson.as_i32();
    ps.e_flags = EF_MG42_ACTIVE;
    let mg = player_ammo_value(&ps, &state, None);
    assert_eq!(mg, PlayerAmmoValue::HIDDEN);
    assert!(mg.clip_fraction(ps.weapon).is_none());
    ps.e_flags = 0;

    // Rifle grenade capacity scales with Engineer skill (`SK_ENGINEER_EXTRA_GRENADE`: 5 -> 9).
    ps.weapon = WeaponId::M7.as_i32();
    ps.ammoclip[38] = 1;
    ps.ammo[38] = 3;
    if let Some(p) = state.players.get_mut(&1) {
        p.skill_levels[SkillCategory::ExplosivesAndConstruction as usize] = 0;
    }
    let eng0 = player_ammo_value(&ps, &state, None);
    assert_eq!(eng0.max_ammo, 5);
    assert!((eng0.clip_fraction(ps.weapon).unwrap() - 3.0 / 5.0).abs() < 1e-6);

    if let Some(p) = state.players.get_mut(&1) {
        p.skill_levels[SkillCategory::ExplosivesAndConstruction as usize] = 1;
    }
    let eng1 = player_ammo_value(&ps, &state, None);
    assert_eq!(eng1.max_ammo, 9);
    assert!((eng1.clip_fraction(ps.weapon).unwrap() - 3.0 / 9.0).abs() < 1e-6);

    // Server disabling Engineer level 1 reverts capacity back to 5.
    let mut table: SkillLevelTable = [[20, 50, 90, 140]; 7];
    table[SkillCategory::ExplosivesAndConstruction as usize][0] = -1;
    state.skill_levels = Some(table);
    let disabled = player_ammo_value(&ps, &state, None);
    assert_eq!(disabled.max_ammo, 5);
}

#[test]
fn landmine_hud_reads_team_supply_from_game_manager_and_tracks_updates() {
    // #392: ET_GAMEMANAGER carries Axis (`other_entity_num`) and Allies (`other_entity_num2`).
    let mut state = recorded_state();
    state.team_restrictions = etgold_cgame::TeamRestrictions::parse(r"\w5\10");
    let mut ps = recorded_snapshot().player_state;
    ps.weapon = WeaponId::Landmine.as_i32();
    ps.persistant[PERS_TEAM] = 2; // Allies

    let gm = EntityState {
        number: 400,
        e_type: etgold_cgame::ET_GAMEMANAGER,
        other_entity_num: 8,
        other_entity_num2: 3,
        ..EntityState::default()
    };
    let supply = TeamLandmineSupply::from_entities(&[gm]);
    let mut hud = HudViewModel::default();
    apply_player_state_with_context(&mut hud, &ps, &state, 10_000, None, supply);
    assert_eq!(
        (hud.ammo_clip, hud.ammo_reserve, hud.ammo_akimbo),
        (3, -1, -1)
    );

    // Team switch to Axis shows Axis mine count (8).
    ps.persistant[PERS_TEAM] = 1; // Axis
    apply_player_state_with_context(&mut hud, &ps, &state, 10_000, None, supply);
    assert_eq!(
        (hud.ammo_clip, hud.ammo_reserve, hud.ammo_akimbo),
        (8, -1, -1)
    );

    // Arming/removing a mine updates the count.
    let gm_armed = EntityState {
        other_entity_num: 7,
        other_entity_num2: 4,
        ..gm
    };
    let supply_armed = TeamLandmineSupply::from_entities(&[gm_armed]);
    apply_player_state_with_context(&mut hud, &ps, &state, 10_000, None, supply_armed);
    assert_eq!(hud.ammo_clip, 7);

    // Absent game manager (e.g. map change / before broadcast) degrades cleanly to 0.
    apply_player_state_with_context(&mut hud, &ps, &state, 10_000, None, None);
    assert_eq!(
        (hud.ammo_clip, hud.ammo_reserve, hud.ammo_akimbo),
        (0, -1, -1)
    );
}

#[test]
fn crosshair_scan_respects_dynamic_doors_and_identifies_tanks_and_constructibles() {
    // #378: closed door occludes teammate; open door restores teammate; named tank &
    // constructible marker report display name and applicable health.
    let mut state = recorded_state();
    state.apply_configstring(
        CS_PLAYERS + 3,
        r"\n\^2TeammateThree\t\2\c\2\w\8\r\5\s\0000000",
    );
    state.objective_cs.apply_configstring(
        etgold_cgame::objectives::CS_SCRIPT_MOVER_NAMES,
        r"\120\the Tank",
    );
    state.objective_cs.apply_configstring(
        etgold_cgame::objectives::CS_CONSTRUCTION_NAMES,
        r"\210\Command Post",
    );

    let ps = recorded_snapshot().player_state;
    let view = CrosshairView {
        origin: glam::Vec3::new(0.0, 0.0, 20.0),
        angles_deg: glam::Vec3::ZERO,
        third_person: false,
    };
    let teammate_ent = InterpolatedEntity {
        number: 3,
        e_type: ET_PLAYER,
        e_flags: 0,
        origin: glam::Vec3::new(300.0, 0.0, 0.0),
        angles: glam::Vec3::ZERO,
        velocity: glam::Vec3::ZERO,
        inline_model_index: None,
        model_index: 0,
        weapon: 8,
        client_num: 3,
        team_num: 2,
        teleported: false,
        state: EntityState {
            number: 3,
            e_type: ET_PLAYER,
            client_num: 3,
            solid: etgold_cgame::encode_packed_solid_bounds(
                glam::Vec3::new(-18.0, -18.0, -24.0),
                glam::Vec3::new(18.0, 18.0, 48.0),
            ),
            ..EntityState::default()
        },
    };
    let door_ent = InterpolatedEntity {
        number: 90,
        e_type: ET_MOVER,
        e_flags: 0,
        origin: glam::Vec3::new(150.0, 0.0, 0.0),
        angles: glam::Vec3::ZERO,
        velocity: glam::Vec3::ZERO,
        inline_model_index: None,
        model_index: 0,
        weapon: 0,
        client_num: 0,
        team_num: 0,
        teleported: false,
        state: EntityState {
            number: 90,
            e_type: ET_MOVER,
            effect1_time: 0, // ordinary door, not a tank
            ..EntityState::default()
        },
    };
    let teammate_collider = DynamicEntityCollider::TempBox {
        entity_num: 3,
        origin: teammate_ent.origin,
        mins: glam::Vec3::new(-18.0, -18.0, -24.0),
        maxs: glam::Vec3::new(18.0, 18.0, 48.0),
        contents: CONTENTS_BODY,
    };
    let closed_door_collider = DynamicEntityCollider::TempBox {
        entity_num: 90,
        origin: door_ent.origin,
        mins: glam::Vec3::new(-8.0, -64.0, -64.0),
        maxs: glam::Vec3::new(8.0, 64.0, 64.0),
        contents: CONTENTS_SOLID,
    };

    // Closed door blocks the view ray to the teammate behind it.
    let door_scene = [teammate_ent, door_ent];
    let hidden = scan_crosshair_target(
        Team::Allies,
        &ps,
        &state,
        view,
        None,
        &door_scene,
        &[teammate_collider, closed_door_collider],
    );
    assert!(hidden.is_none(), "closed door must hide teammate label");

    // Opening the door moves its collider aside and restores the teammate label.
    let open_door_collider = DynamicEntityCollider::TempBox {
        entity_num: 90,
        origin: glam::Vec3::new(150.0, 160.0, 0.0),
        mins: glam::Vec3::new(-8.0, -64.0, -64.0),
        maxs: glam::Vec3::new(8.0, 64.0, 64.0),
        contents: CONTENTS_SOLID,
    };
    let restored = scan_crosshair_target(
        Team::Allies,
        &ps,
        &state,
        view,
        None,
        &door_scene,
        &[teammate_collider, open_door_collider],
    )
    .expect("opening door restores teammate");
    assert_eq!(restored.client_num, 3);
    assert_eq!(restored.name, "^2TeammateThree");
    assert!(restored.is_player);

    // Named tank (`ET_MOVER` with `effect1_time != 0`) reports name and `dl_intensity` health.
    let tank_ent = InterpolatedEntity {
        number: 120,
        e_type: ET_MOVER,
        e_flags: 0,
        origin: glam::Vec3::new(200.0, 0.0, 0.0),
        angles: glam::Vec3::ZERO,
        velocity: glam::Vec3::ZERO,
        inline_model_index: None,
        model_index: 0,
        weapon: 0,
        client_num: 0,
        team_num: 0,
        teleported: false,
        state: EntityState {
            number: 120,
            e_type: ET_MOVER,
            effect1_time: 1,
            dl_intensity: 192,
            ..EntityState::default()
        },
    };
    let tank_collider = DynamicEntityCollider::TempBox {
        entity_num: 120,
        origin: tank_ent.origin,
        mins: glam::Vec3::new(-64.0, -64.0, -32.0),
        maxs: glam::Vec3::new(64.0, 64.0, 64.0),
        contents: CONTENTS_SOLID,
    };
    let tank = scan_crosshair_target(
        Team::Allies,
        &ps,
        &state,
        view,
        None,
        &[tank_ent],
        &[tank_collider],
    )
    .expect("named tank identified");
    assert_eq!(tank.name, "the Tank");
    assert_eq!((tank.health, tank.max_health), (192, 255));
    assert!(!tank.is_player);

    // Named constructible marker reports name with no health bar (`max_health == 0`).
    let marker_ent = InterpolatedEntity {
        number: 210,
        e_type: ET_CONSTRUCTIBLE_MARKER,
        e_flags: 0,
        origin: glam::Vec3::new(220.0, 0.0, 0.0),
        angles: glam::Vec3::ZERO,
        velocity: glam::Vec3::ZERO,
        inline_model_index: None,
        model_index: 0,
        weapon: 0,
        client_num: 0,
        team_num: 0,
        teleported: false,
        state: EntityState {
            number: 210,
            e_type: ET_CONSTRUCTIBLE_MARKER,
            ..EntityState::default()
        },
    };
    let marker_collider = DynamicEntityCollider::TempBox {
        entity_num: 210,
        origin: marker_ent.origin,
        mins: glam::Vec3::new(-32.0, -32.0, -32.0),
        maxs: glam::Vec3::new(32.0, 32.0, 64.0),
        contents: CONTENTS_SOLID,
    };
    let marker = scan_crosshair_target(
        Team::Allies,
        &ps,
        &state,
        view,
        None,
        &[marker_ent],
        &[marker_collider],
    )
    .expect("constructible marker identified");
    assert_eq!(marker.name, "Command Post");
    assert_eq!((marker.health, marker.max_health), (0, 0));
    assert!(!marker.is_player);

    // Rendered `CameraUpdate` overrides raw `predicted` pose.
    let cam_view = crosshair_view_from_render(
        &[CGameRenderEvent::CameraUpdate {
            origin: glam::Vec3::new(10.0, 20.0, 30.0),
            angles_deg: glam::Vec3::new(5.0, 90.0, 0.0),
            fov_x_deg: 90.0,
            fov_y_deg: 73.7,
            leanf: 12.0,
            scoped: false,
            binoculars: false,
            zoom_sensitivity: 1.0,
            third_person: false,
        }],
        &ps,
    );
    assert_eq!(cam_view.origin, glam::Vec3::new(10.0, 20.0, 30.0));
    assert_eq!(cam_view.angles_deg, glam::Vec3::new(5.0, 90.0, 0.0));
}

#[test]
fn feedback_suppresses_crosshair_for_deployed_mortar_and_crawling() {
    let state = recorded_state();
    let mut hud = HudViewModel::default();
    let mut ps = recorded_snapshot().player_state;

    apply_feedback_state(&mut hud, &ps, &ps, &state, 61_000);
    assert!(!hud.feedback.crosshair_suppressed);

    // Crawling (`EF_PRONE_MOVING`) suppresses crosshair.
    ps.e_flags = EF_PRONE_MOVING;
    apply_feedback_state(&mut hud, &ps, &ps, &state, 61_000);
    assert!(hud.feedback.crosshair_suppressed);

    // Deployed mortar suppresses crosshair once raised, not while raising.
    ps.e_flags = 0;
    ps.weapon = WeaponId::MortarSet.as_i32();
    ps.weaponstate = WEAPON_RAISING;
    apply_feedback_state(&mut hud, &ps, &ps, &state, 61_000);
    assert!(!hud.feedback.crosshair_suppressed);
    ps.weaponstate = WeaponState::Ready as i32;
    apply_feedback_state(&mut hud, &ps, &ps, &state, 61_000);
    assert!(hud.feedback.crosshair_suppressed);
    ps.weapon = WeaponId::Mortar2Set.as_i32();
    apply_feedback_state(&mut hud, &ps, &ps, &state, 61_000);
    assert!(hud.feedback.crosshair_suppressed);
}
