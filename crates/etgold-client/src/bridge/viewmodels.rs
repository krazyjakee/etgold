//! Maps the live snapshot `playerState` and [`CGameState`] onto the UI view-models (#56):
//! HUD vitals (`cg_draw_hud.c`, which reads `cg.snap->ps`), scoreboard, fireteam, limbo, the
//! active vote, and the cgame alert / chat / kill-feed feeds (`cg_servercmds.c`).

use bevy::prelude::*;
use etgold_cgame::{
    CGameOutput, CGameState, HudAlertChannel, PlayerClass as CgClass, Team as CgTeam, WeaponId,
    calculate_charge_fraction, class_recharge_time_ms, rank_for_xp, rank_title,
};
use etgold_net::{PlayerState, Snapshot};

use super::ClientGameSession;
use super::net_loop::LiveFrame;
use crate::ui::{
    ActiveVote, ChatChannel, ChatEntry, FireteamMember, FireteamViewModel, HudViewModel,
    KillFeedEntry, LimboViewModel, MapMarker, MapMarkerKind, PlayerClass, ScoreboardPlayer,
    ScoreboardViewModel, SpawnPointPin, Team,
};

/// `statIndex_t` (`bg_public.h`).
pub const STAT_HEALTH: usize = 0;
/// `STAT_MAX_HEALTH`.
pub const STAT_MAX_HEALTH: usize = 3;
/// `STAT_PLAYER_CLASS`.
pub const STAT_PLAYER_CLASS: usize = 4;
/// `STAT_XP`.
pub const STAT_XP: usize = 5;
/// `STAT_SPRINTTIME`.
pub const STAT_SPRINTTIME: usize = 8;
/// `persEnum_t::PERS_TEAM`.
pub const PERS_TEAM: usize = 3;
/// Full sprint bar (`SPRINTTIME`).
pub const SPRINT_TIME_MAX: f32 = 20_000.0;
/// `EV_PLAYER_HIT` (`entity_event_t`).
pub const EV_PLAYER_HIT: i32 = 132;
/// Kill feed entry lifetime.
pub const KILL_FEED_TTL_SECS: f32 = 6.0;
/// Chat line lifetime.
pub const CHAT_TTL_SECS: f32 = 10.0;
const MAX_KILL_FEED: usize = 8;
const MAX_CHAT_LINES: usize = 12;

/// Converts the wire team to the UI team.
#[must_use]
pub const fn ui_team(team: CgTeam) -> Team {
    match team {
        CgTeam::Axis => Team::Axis,
        CgTeam::Allies => Team::Allies,
        CgTeam::Spectator | CgTeam::Free => Team::Spectator,
    }
}

/// Converts the wire class to the UI class.
#[must_use]
pub const fn ui_class(class: CgClass) -> PlayerClass {
    match class {
        CgClass::Soldier => PlayerClass::Soldier,
        CgClass::Medic => PlayerClass::Medic,
        CgClass::Engineer => PlayerClass::Engineer,
        CgClass::FieldOps => PlayerClass::FieldOps,
        CgClass::CovertOps => PlayerClass::CovertOps,
    }
}

/// `weaponTable[w].ammoIndex` (`bg_misc.c`); identity except for alternate weapon modes.
#[must_use]
pub const fn ammo_index(weapon: i32) -> usize {
    let index = match weapon {
        14 | 36 | 46 => 2, // SILENCER, AKIMBO_LUGER, AKIMBO_SILENCEDLUGER -> LUGER
        35 | 39 | 45 => 7, // AKIMBO_COLT, SILENCED_COLT, AKIMBO_SILENCEDCOLT -> COLT
        40 => 25,          // GARAND_SCOPE -> GARAND
        41 => 31,          // K43_SCOPE -> K43
        42 => 32,          // FG42_SCOPE -> FG42
        43 => 34,          // MORTAR_SET -> MORTAR
        44 => 11,          // MEDIC_ADRENALINE -> MEDIC_SYRINGE
        47 => 30,          // MOBILE_MG42_SET -> MOBILE_MG42
        50 => 49,          // MOBILE_BROWNING_SET -> MOBILE_BROWNING
        52 => 51,          // MORTAR2_SET -> MORTAR2
        w => w,
    };
    if index < 0 { 0 } else { index as usize }
}

/// `weaponTable[w].clipIndex` (`bg_misc.c`); akimbo weapons keep their own clip.
#[must_use]
pub const fn clip_index(weapon: i32) -> usize {
    match weapon {
        14 => 2,
        39 => 7,
        45 => 35,
        46 => 36,
        w => ammo_index(w),
    }
}

fn ceil_secs(ms: i32) -> u32 {
    ms.max(0).unsigned_abs().div_ceil(1000)
}

fn floor_secs(ms: i32) -> u32 {
    ms.max(0).unsigned_abs() / 1000
}

/// Writes the local `playerState` vitals (`cg.snap->ps`) into the HUD.
pub fn apply_player_state(
    hud: &mut HudViewModel,
    ps: &PlayerState,
    state: &CGameState,
    server_time_ms: i32,
) {
    let stat = |i: usize| ps.stats.get(i).copied().map_or(0, i32::from);
    let team = CgTeam::from_i32(ps.persistant.get(PERS_TEAM).copied().map_or(0, i32::from));
    let class = CgClass::from_i32(stat(STAT_PLAYER_CLASS)).unwrap_or_default();

    hud.health = stat(STAT_HEALTH);
    hud.max_health = stat(STAT_MAX_HEALTH).max(1);
    hud.stamina = (stat(STAT_SPRINTTIME) as f32 / SPRINT_TIME_MAX).clamp(0.0, 1.0);
    hud.team = ui_team(team);
    hud.player_class = ui_class(class);

    hud.weapon_name = WeaponId::from_i32(ps.weapon)
        .filter(|w| *w != WeaponId::None)
        .map(|w| w.def().name.to_owned())
        .unwrap_or_default();
    hud.ammo_clip = ps
        .ammoclip
        .get(clip_index(ps.weapon))
        .copied()
        .map_or(0, i32::from);
    hud.ammo_reserve = ps
        .ammo
        .get(ammo_index(ps.weapon))
        .copied()
        .map_or(0, i32::from);
    hud.weapon_heat = (ps.cur_weap_heat as f32 / 255.0).clamp(0.0, 1.0);

    let local = state.local_player();
    let skill = local.map_or(0, |p| p.active_class_skill_level());
    let recharge_ms = class_recharge_time_ms(class, skill, &state.match_info.charge_config);
    hud.charge_fraction =
        calculate_charge_fraction(ps.class_weapon_time, server_time_ms, recharge_ms);

    hud.xp = stat(STAT_XP).max(0);
    hud.rank = local.map_or_else(|| rank_for_xp(hud.xp), |p| p.rank);
    hud.rank_name = rank_title(team, hud.rank).to_owned();
    hud.yaw_deg = ps.viewangles.y.rem_euclid(360.0);
}

/// Writes match timers, objective line, and the active vote into the HUD.
pub fn apply_match_state(hud: &mut HudViewModel, state: &CGameState, server_time_ms: i32) {
    let info = &state.match_info;
    hud.reinforce_secs = match hud.team {
        Team::Axis => ceil_secs(info.axis_respawn_remaining_ms(server_time_ms)),
        Team::Allies => ceil_secs(info.allies_respawn_remaining_ms(server_time_ms)),
        Team::Spectator => 0,
    };
    hud.round_time_secs = floor_secs(server_time_ms - info.level_start_time_ms);
    hud.round_limit_secs = (info.time_limit_min.max(0.0) * 60.0).round() as u32;
    hud.objective_summary = if info.map_message.trim().is_empty() {
        info.map_name.clone()
    } else {
        info.map_message.clone()
    };

    let previous = hud.active_vote.take();
    hud.active_vote = state
        .active_vote
        .as_ref()
        .filter(|v| v.is_active(server_time_ms))
        .map(|v| ActiveVote {
            description: v.vote_string.clone(),
            yes_votes: v.yes_votes.max(0).unsigned_abs(),
            no_votes: v.no_votes.max(0).unsigned_abs(),
            time_left_secs: v.remaining_ms(server_time_ms).max(0) as f32 / 1000.0,
            local_voted: previous
                .as_ref()
                .filter(|p| p.description == v.vote_string)
                .and_then(|p| p.local_voted),
        });
}

/// Rebuilds the scoreboard roster from `CS_PLAYERS` and `scores`.
pub fn build_scoreboard(sb: &mut ScoreboardViewModel, state: &CGameState) {
    sb.server_name.clone_from(&state.match_info.hostname);
    sb.map_name.clone_from(&state.match_info.map_name);
    sb.axis_players.clear();
    sb.allies_players.clear();
    sb.spectators.clear();
    for player in state.scoreboard_sorted() {
        let row = ScoreboardPlayer {
            name: player.name.clone(),
            class: ui_class(player.class),
            xp: player.score,
            ping_ms: player.ping.max(0).unsigned_abs(),
            ready: false,
            is_bot: false,
        };
        match player.team {
            CgTeam::Axis => sb.axis_players.push(row),
            CgTeam::Allies => sb.allies_players.push(row),
            CgTeam::Spectator | CgTeam::Free => sb.spectators.push(player.name.clone()),
        }
    }
}

/// Rebuilds the fireteam overlay for the fireteam containing the local player.
///
/// Other members' health is not networked to the client outside their entity state, so they
/// show full health; the local player uses the HUD vitals.
pub fn build_fireteam(ft: &mut FireteamViewModel, state: &CGameState, local_health: (i32, i32)) {
    let local = state.local_client_num;
    let Some(team) = state
        .fireteams
        .values()
        .find(|f| f.members.contains(&local))
    else {
        ft.in_fireteam = false;
        ft.fireteam_name.clear();
        ft.members.clear();
        return;
    };
    ft.in_fireteam = true;
    ft.fireteam_name.clone_from(&team.name);
    ft.members = team
        .members
        .iter()
        .filter_map(|cid| state.players.get(cid))
        .map(|p| {
            let (health, max_health) = if p.client_num == local {
                local_health
            } else {
                (100, 100)
            };
            FireteamMember {
                name: p.name.clone(),
                class: ui_class(p.class),
                health,
                max_health,
                location: String::new(),
                is_leader: p.client_num == team.leader_client_num,
            }
        })
        .collect();
}

/// Normalizes world `(x, y)` positions into `0.1..=0.9` command-map coordinates (north up).
fn command_map_projector(points: &[glam::Vec3]) -> impl Fn(glam::Vec3) -> [f32; 2] {
    let (mut min, mut max) = (glam::Vec2::splat(f32::MAX), glam::Vec2::splat(f32::MIN));
    for p in points {
        min = min.min(p.truncate());
        max = max.max(p.truncate());
    }
    let span = (max - min).max(glam::Vec2::splat(1.0));
    let empty = points.is_empty();
    move |p: glam::Vec3| {
        if empty {
            return [0.5, 0.5];
        }
        let n = (p.truncate() - min) / span;
        [0.1 + n.x * 0.8, 0.9 - n.y * 0.8]
    }
}

/// Fills the limbo map name, briefing, spawn pins, and objective markers. Player selections
/// (team, class, weapon, spawn) stay owned by the limbo UI.
pub fn apply_limbo(limbo: &mut LimboViewModel, state: &CGameState) {
    limbo.map_name.clone_from(&state.match_info.map_name);
    limbo.map_briefing.clone_from(&state.match_info.map_message);

    let points: Vec<glam::Vec3> = state
        .spawn_points
        .values()
        .filter_map(|s| s.origin)
        .chain(state.objectives.values().map(|o| o.origin))
        .collect();
    let project = command_map_projector(&points);

    limbo.spawn_points = state
        .spawn_points
        .values()
        .filter(|s| s.active)
        .map(|s| SpawnPointPin {
            // `SpawnPointInfo::index` is already the 1-based `setspawnpt` number (`0` = auto).
            id: u32::from(s.index),
            name: s.name.clone(),
            norm_pos: s.origin.map_or([0.5, 0.5], &project),
            team: ui_team(s.team),
        })
        .collect();
    limbo.markers = state
        .objectives
        .values()
        .map(|o| MapMarker {
            label: o.name.clone(),
            norm_pos: project(o.origin),
            kind: MapMarkerKind::Objective,
            team: ui_team(o.owner),
        })
        .collect();
}

/// Applies a cgame frame's alerts, chat, and kill feed to the HUD; returns console lines.
///
/// Text the HUD already shows (centerprints, popups, chat) is printed with `[skipnotify]` so
/// it stays out of the console notify overlay; plain `print` text keeps notifying.
pub fn apply_cgame_feeds(hud: &mut HudViewModel, out: &CGameOutput) -> Vec<String> {
    const SKIP_NOTIFY: &str = "[skipnotify]";
    let mut console = Vec::new();
    for alert in &out.alerts {
        let message = alert.message.trim_end().to_owned();
        if message.is_empty() {
            continue;
        }
        let ttl = (alert.duration_ms.max(0) as f32 / 1000.0).max(1.0);
        match alert.channel {
            HudAlertChannel::CenterPrint => {
                console.push(format!("{SKIP_NOTIFY}{message}"));
                hud.center_print = Some(message);
                hud.center_print_ttl = ttl;
            }
            HudAlertChannel::Chat => {
                let is_chat_line = out.chat.iter().any(|c| c.text.trim_end() == message);
                console.push(if is_chat_line {
                    format!("{SKIP_NOTIFY}{message}")
                } else {
                    message
                });
            }
            // Popup (`cpm`), objective, and banner messages.
            _ => {
                console.push(format!("{SKIP_NOTIFY}{message}"));
                hud.chat_log.push(ChatEntry {
                    channel: ChatChannel::Global,
                    sender: String::new(),
                    message,
                    ttl_secs: ttl,
                });
            }
        }
    }
    for chat in &out.chat {
        hud.chat_log.push(ChatEntry {
            channel: if chat.team_only {
                ChatChannel::Team
            } else {
                ChatChannel::Global
            },
            sender: String::new(),
            message: chat.text.trim_end().to_owned(),
            ttl_secs: CHAT_TTL_SECS,
        });
    }
    for kill in &out.kill_feed {
        hud.kill_feed.push(KillFeedEntry {
            attacker: kill.attacker_name.clone().unwrap_or_default(),
            victim: kill.victim_name.clone(),
            weapon: kill.means_of_death.display_name().to_owned(),
            ttl_secs: KILL_FEED_TTL_SECS,
        });
    }
    let excess = hud.kill_feed.len().saturating_sub(MAX_KILL_FEED);
    hud.kill_feed = hud.kill_feed.split_off(excess);
    let excess = hud.chat_log.len().saturating_sub(MAX_CHAT_LINES);
    hud.chat_log = hud.chat_log.split_off(excess);
    console
}

/// Edge-detects `EV_PLAYER_HIT` temp entities aimed at `local_client` (hitmarker).
pub fn detect_new_hits(
    snap: &Snapshot,
    et_events_base: i32,
    local_client: i32,
    previous: &mut Vec<i32>,
) -> bool {
    let current: Vec<i32> = snap
        .entities
        .iter()
        .filter(|e| e.e_type == et_events_base + EV_PLAYER_HIT && e.client_num == local_client)
        .map(|e| e.number)
        .collect();
    let hit = current.iter().any(|n| !previous.contains(n));
    *previous = current;
    hit
}

/// Clears live data from the view-models after a disconnect, keeping user HUD settings.
pub fn reset_view_models(
    hud: &mut HudViewModel,
    sb: &mut ScoreboardViewModel,
    ft: &mut FireteamViewModel,
    limbo: &mut LimboViewModel,
) {
    let crosshair = hud.crosshair;
    let hud_scale = hud.hud_scale;
    *hud = HudViewModel::default();
    hud.crosshair = crosshair;
    hud.hud_scale = hud_scale;
    *sb = ScoreboardViewModel::default();
    *ft = FireteamViewModel::default();
    limbo.map_name.clear();
    limbo.map_briefing.clear();
    limbo.spawn_points.clear();
    limbo.markers.clear();
}

/// `PostUpdate`: binds the HUD, scoreboard, fireteam, and limbo view-models to the live cgame.
pub fn sync_view_models_system(
    frame: Res<LiveFrame>,
    session: Res<ClientGameSession>,
    mut hud: ResMut<HudViewModel>,
    mut scoreboard: ResMut<ScoreboardViewModel>,
    mut fireteam: ResMut<FireteamViewModel>,
    mut limbo: ResMut<LimboViewModel>,
    mut was_live: Local<bool>,
) {
    if !frame.active {
        if *was_live {
            reset_view_models(&mut hud, &mut scoreboard, &mut fireteam, &mut limbo);
            *was_live = false;
        }
        return;
    }
    *was_live = true;

    let cgame = &session.cgame;
    let t = frame.cg_time_ms;
    if let Some(snap) = cgame.interpolator.snap() {
        apply_player_state(&mut hud, &snap.player_state, &cgame.state, t);
        // The compass follows the predicted view, not the last snapshot.
        hud.yaw_deg = cgame
            .prediction
            .predicted_player_state()
            .viewangles
            .y
            .rem_euclid(360.0);
        hud.spread_px = cgame.viewmodel.crosshair_spread_radius;
    }
    apply_match_state(&mut hud, &cgame.state, t);
    if frame.interrupted {
        hud.center_print = Some("Connection Interrupted".to_owned());
        hud.center_print_ttl = hud.center_print_ttl.max(0.25);
    }
    build_scoreboard(&mut scoreboard, &cgame.state);
    build_fireteam(&mut fireteam, &cgame.state, (hud.health, hud.max_health));
    apply_limbo(&mut limbo, &cgame.state);
}

#[cfg(test)]
mod tests {
    use etgold_cgame::{
        CGameChatMessage, CGameHudAlert, CGameKillFeedEntry, CS_PLAYERS, CS_SERVERINFO,
        MeansOfDeath,
    };
    use etgold_net::EntityState;

    use super::*;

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
        assert_eq!(hud.objective_summary, "oasis");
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
                },
                CGameHudAlert {
                    channel: HudAlertChannel::Popup,
                    message: "popup test".to_owned(),
                    team: None,
                    duration_ms: 4000,
                },
            ],
            chat: vec![CGameChatMessage {
                client_num: Some(2),
                text: "EnemyTwo^7: ^2hi".to_owned(),
                team_only: true,
            }],
            kill_feed: vec![CGameKillFeedEntry {
                timestamp_ms: 0,
                attacker_client_num: Some(2),
                attacker_name: Some("EnemyTwo".to_owned()),
                victim_client_num: 1,
                victim_name: "PlayerOne".to_owned(),
                means_of_death: MeansOfDeath::Mp40,
                is_suicide: false,
            }],
            ..CGameOutput::default()
        };
        let console = apply_cgame_feeds(&mut hud, &out);
        assert_eq!(hud.center_print.as_deref(), Some("test"));
        assert!((hud.center_print_ttl - 3.0).abs() < 1e-6);
        assert_eq!(hud.chat_log.len(), 2);
        assert_eq!(hud.chat_log[0].message, "popup test");
        assert_eq!(hud.chat_log[1].channel, ChatChannel::Team);
        assert_eq!(hud.kill_feed[0].attacker, "EnemyTwo");
        assert_eq!(hud.kill_feed[0].weapon, "MP40");
        assert_eq!(
            console,
            vec![
                "[skipnotify]test".to_owned(),
                "[skipnotify]popup test".to_owned()
            ]
        );
    }

    #[test]
    fn hitmarker_fires_once_per_new_player_hit_event() {
        let base = 100;
        let mut snap = recorded_snapshot();
        snap.entities.push(EntityState {
            number: 700,
            e_type: base + EV_PLAYER_HIT,
            client_num: 1,
            ..EntityState::default()
        });
        let mut seen = Vec::new();
        assert!(detect_new_hits(&snap, base, 1, &mut seen));
        assert!(!detect_new_hits(&snap, base, 1, &mut seen));
        assert!(!detect_new_hits(&snap, base, 2, &mut Vec::new()));
    }

    #[test]
    fn alternate_weapon_modes_share_ammo_pools() {
        assert_eq!(ammo_index(40), 25); // GARAND_SCOPE
        assert_eq!(clip_index(45), 35); // AKIMBO_SILENCEDCOLT keeps the akimbo clip
        assert_eq!(ammo_index(45), 7);
        assert_eq!(ammo_index(8), 8);
    }
}
