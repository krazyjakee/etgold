//! Maps the live snapshot `playerState` and [`CGameState`] onto the UI view-models (#56):
//! HUD vitals (`cg_draw_hud.c`, which reads `cg.snap->ps`), scoreboard, fireteam, limbo, the
//! active vote, and the cgame alert / chat / kill-feed feeds (`cg_servercmds.c`).

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use bevy::prelude::*;
use etgold_cgame::{
    CGameModule, CGameOutput, CGameState, FireteamInfo, GameStateKind, HudAlertChannel,
    MeansOfDeath, PlayerClass as CgClass, PopupIcon, SkillCategory, Team as CgTeam, WeaponId,
    calculate_charge_fraction, class_recharge_time_ms, rank_for_xp, rank_title,
};
use etgold_net::{ENTITYNUM_NONE, PlayerState, Snapshot};
use etgold_physics::contents::CONTENTS_SOLID;

use super::ClientGameSession;
use super::net_loop::LiveFrame;
use crate::audio::{AudioBus, PlaySoundEvent};
use crate::render::viewmodel::mounted_tank_uses_browning;
use crate::render::weapons::{EF_AAGUN_ACTIVE, EF_MG42_ACTIVE, EF_MOUNTEDTANK};
use crate::ui::chat::{IncomingChat, LocationGrid, format_chat_line, hidden_by_team_chats_only};
use crate::ui::console::ConsolePrintEvent;
use crate::ui::damage::{damage_angle, damage_kick};
use crate::ui::state::{
    BigPopupKind, BigPopupRequest, CrosshairTarget, DamageHit, HitKind, ObituaryInfo, PopupKind,
    PopupRequest, XpGainRequest,
};
use crate::ui::{
    ActiveVote, ChatEntry, CvarStore, FireteamMember, FireteamViewModel, HudViewModel,
    LimboViewModel, MapMarker, MapMarkerKind, PlayerClass, ScoreboardPlayer, ScoreboardViewModel,
    SpawnPointPin, Team, UiOverlays,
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
/// Chat line lifetime.
pub const CHAT_TTL_SECS: f32 = 10.0;
/// `PMF_FOLLOW` (`pmoveFlags`).
pub const PMF_FOLLOW: i32 = 4096;
/// `ET_PLAYER` (`entityType_t`).
const ET_PLAYER: i32 = 1;
const MAX_CHAT_LINES: usize = 32;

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

/// Whether `e_flags` indicates the player is firing a mounted weapon (MG42, tank MG, or AA gun).
#[must_use]
pub const fn is_mounted_gun(e_flags: i32) -> bool {
    e_flags & (EF_MG42_ACTIVE | EF_MOUNTEDTANK | EF_AAGUN_ACTIVE) != 0
}

/// HUD weapon display name for `ps`, overriding the handheld weapon when on a mounted gun
/// (`CG_DrawWeaponIcon` / `EF_MG42_ACTIVE` / `EF_MOUNTEDTANK` / `EF_AAGUN_ACTIVE`).
#[must_use]
pub fn hud_weapon_display_name(
    ps: &PlayerState,
    team: CgTeam,
    tank_density: Option<i32>,
) -> &'static str {
    if ps.e_flags & EF_MOUNTEDTANK != 0 {
        if mounted_tank_uses_browning(tank_density, team as i32) {
            "Browning"
        } else {
            "MG42"
        }
    } else if ps.e_flags & (EF_MG42_ACTIVE | EF_AAGUN_ACTIVE) != 0 {
        "MG42"
    } else {
        WeaponId::from_i32(ps.weapon)
            .filter(|w| *w != WeaponId::None)
            .map_or("", |w| w.def().name)
    }
}

/// Writes the local `playerState` vitals (`cg.snap->ps`) into the HUD.
pub fn apply_player_state(
    hud: &mut HudViewModel,
    ps: &PlayerState,
    state: &CGameState,
    server_time_ms: i32,
) {
    apply_player_state_with_tank_density(hud, ps, state, server_time_ms, None);
}

/// Writes `ps` vitals into `hud`, using `tank_density` (`tank->currentState.density & 8`) when
/// available to distinguish an Allied tank Browning from an Axis tank MG42.
pub fn apply_player_state_with_tank_density(
    hud: &mut HudViewModel,
    ps: &PlayerState,
    state: &CGameState,
    server_time_ms: i32,
    tank_density: Option<i32>,
) {
    let stat = |i: usize| ps.stats.get(i).copied().map_or(0, i32::from);
    let team = CgTeam::from_i32(ps.persistant.get(PERS_TEAM).copied().map_or(0, i32::from));
    let class = CgClass::from_i32(stat(STAT_PLAYER_CLASS)).unwrap_or_default();

    hud.health = stat(STAT_HEALTH);
    hud.max_health = stat(STAT_MAX_HEALTH).max(1);
    hud.stamina = (stat(STAT_SPRINTTIME) as f32 / SPRINT_TIME_MAX).clamp(0.0, 1.0);
    hud.team = ui_team(team);
    hud.player_class = ui_class(class);

    let weapon_name = hud_weapon_display_name(ps, team, tank_density);
    set_str(&mut hud.weapon_name, weapon_name);
    if is_mounted_gun(ps.e_flags) {
        // Mounted MG42 / tank MG / AA guns use overheat instead of clip/reserve ammo.
        hud.ammo_clip = -1;
        hud.ammo_reserve = -1;
    } else {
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
    }
    hud.weapon_heat = (ps.cur_weap_heat as f32 / 255.0).clamp(0.0, 1.0);

    // #299: the playerstate client (the followed player while spectating), with its team's
    // `CS_CHARGETIMES` (the `CS_SERVERINFO` times until it arrives).
    let local = state.players.get(&ps.client_num);
    let skill = local.map_or(0, |p| p.active_class_skill_level());
    let charge = match team {
        CgTeam::Axis | CgTeam::Allies => state
            .team_charge_times
            .map_or(state.match_info.charge_config, |t| {
                t[usize::from(team == CgTeam::Allies)]
            }),
        _ => state.match_info.charge_config,
    };
    let recharge_ms = class_recharge_time_ms(class, skill, &charge);
    hud.charge_fraction =
        calculate_charge_fraction(ps.class_weapon_time, server_time_ms, recharge_ms);

    hud.xp = stat(STAT_XP).max(0);
    hud.rank = local.map_or_else(|| rank_for_xp(hud.xp), |p| p.rank);
    set_str(&mut hud.rank_name, rank_title(team, hud.rank));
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
    let objective = if info.map_message.trim().is_empty() {
        &info.map_name
    } else {
        &info.map_message
    };
    set_str(&mut hud.objective_summary, objective);

    let vote = state
        .active_vote
        .as_ref()
        .filter(|v| v.is_active(server_time_ms));
    match (vote, &mut hud.active_vote) {
        (None, slot) => *slot = None,
        // Same vote: refresh in place, keeping the local ballot (no per-frame clone).
        (Some(v), Some(current)) if current.description == v.vote_string => {
            current.yes_votes = v.yes_votes.max(0).unsigned_abs();
            current.no_votes = v.no_votes.max(0).unsigned_abs();
            current.time_left_secs = v.remaining_ms(server_time_ms).max(0) as f32 / 1000.0;
        }
        (Some(v), slot) => {
            *slot = Some(ActiveVote {
                description: v.vote_string.clone(),
                yes_votes: v.yes_votes.max(0).unsigned_abs(),
                no_votes: v.no_votes.max(0).unsigned_abs(),
                time_left_secs: v.remaining_ms(server_time_ms).max(0) as f32 / 1000.0,
                local_voted: None,
            });
        }
    }
}

/// Assigns `value` only when it differs (no per-frame `String` allocation).
fn set_str(dst: &mut String, value: &str) {
    if dst.as_str() != value {
        value.clone_into(dst);
    }
}

/// Drops the oldest chat lines beyond [`MAX_CHAT_LINES`] in place.
fn trim_chat_log(chat_log: &mut Vec<ChatEntry>) {
    let excess = chat_log.len().saturating_sub(MAX_CHAT_LINES);
    if excess > 0 {
        chat_log.drain(..excess);
    }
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

/// Applies a cgame frame's centre prints and popup / objective alerts to the HUD; returns
/// console lines.
///
/// Text the HUD already shows (centerprints, popups) is printed with `[skipnotify]` so it stays
/// out of the console notify overlay; plain `print` text keeps notifying. `chat` / `tchat`
/// lines, obituaries and XP gains need the cgame state and are handled by
/// [`apply_cgame_hud_feeds`].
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
            HudAlertChannel::ObjectivePrint => {
                // `CG_ObjectivePrint` ("You are near ..."): refreshed every frame while near,
                // gone 250 ms later; never over a server centerprint, never in the console.
                if hud
                    .center_print
                    .as_deref()
                    .is_none_or(|current| current == message)
                {
                    hud.center_print = Some(message);
                    hud.center_print_ttl = alert.duration_ms.max(0) as f32 / 1000.0;
                }
            }
            HudAlertChannel::Chat => {
                // Chat lines are printed formatted by `apply_cgame_hud_feeds`.
                if !out.chat.iter().any(|c| c.text.trim_end() == message) {
                    console.push(message);
                }
            }
            HudAlertChannel::Popup | HudAlertChannel::Objective => {
                console.push(format!("{SKIP_NOTIFY}{message}"));
                hud.feedback.popups.push(PopupRequest::Message {
                    kind: if alert.channel == HudAlertChannel::Objective {
                        PopupKind::Mission
                    } else {
                        alert.icon.map_or(PopupKind::Message, popup_kind)
                    },
                    text: message,
                });
            }
            // `bp` renders in the HUD `banner` component (`CG_DrawBannerPrint`), not the chat.
            HudAlertChannel::Banner => {
                console.push(format!("{SKIP_NOTIFY}{message}"));
            }
        }
    }
    trim_chat_log(&mut hud.chat_log);
    console
}

/// `cpm` icon type (`popupMessageType_t`) → popup stack kind.
fn popup_kind(icon: PopupIcon) -> PopupKind {
    match icon {
        PopupIcon::Connect | PopupIcon::Disconnect => PopupKind::Connect,
        PopupIcon::Team => PopupKind::TeamJoin,
        PopupIcon::Dynamite
        | PopupIcon::Construction
        | PopupIcon::Mines
        | PopupIcon::Objective
        | PopupIcon::Destruction => PopupKind::Mission,
        PopupIcon::AmmoPickup | PopupIcon::HealthPickup | PopupIcon::WeaponPickup => {
            PopupKind::Pickup
        }
        PopupIcon::Death | PopupIcon::DeathHeadshot => PopupKind::Death,
        PopupIcon::Message => PopupKind::Message,
        PopupIcon::Announce => PopupKind::Announce,
    }
}

/// Local-player context for chat / obituary formatting.
#[derive(Debug, Clone, Default)]
pub struct FeedContext {
    /// `cg_teamChatsOnly`.
    pub team_chats_only: bool,
    /// `cg_teamChatMention`.
    pub mention: bool,
    /// `cg_teamChatTime` in seconds.
    pub chat_ttl_secs: f32,
    /// Command-map grid for team chat locations.
    pub grid: Option<LocationGrid>,
}

/// Result of [`apply_cgame_hud_feeds`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HudFeedOutput {
    /// Console lines (formatted chat).
    pub console: Vec<String>,
    /// A chat line mentioned the local player (`cg_teamChatMention` sound).
    pub mentioned: bool,
}

/// Formats `chat` / `tchat` (channels, sender + location for team chat, mentions,
/// `cg_teamChatsOnly`), queues obituaries / XP gains for the popup stacks and the
/// `"You killed ..."` centre print (`CG_Obituary`).
pub fn apply_cgame_hud_feeds(
    hud: &mut HudViewModel,
    out: &CGameOutput,
    state: &CGameState,
    ctx: &FeedContext,
) -> HudFeedOutput {
    let mut result = HudFeedOutput::default();
    let local = state.local_client_num;
    let local_player = state.players.get(&local);
    let local_name = local_player.map_or("", |p| p.name.as_str());
    let local_team = local_player.map_or(CgTeam::Spectator, |p| p.team);
    let spectator = matches!(local_team, CgTeam::Spectator | CgTeam::Free);

    for chat in &out.chat {
        let sender = chat.client_num.and_then(|c| state.players.get(&c));
        // `tchat` carries the cgame's `CG_BuildLocationString`; fall back to the `tinfo` grid.
        let location = chat.location.clone().or_else(|| {
            let c = chat.client_num?;
            let grid = ctx.grid?;
            let info = state.team_info.get(&c)?;
            Some(grid.location(info.location.x, info.location.y))
        });
        let formatted = format_chat_line(
            &IncomingChat {
                text: chat.text.trim_end(),
                client_num: chat.client_num,
                team_only: chat.team_only,
                sender_name: sender.map_or("console", |p| p.name.as_str()),
                location: location.as_deref(),
            },
            local,
            local_name,
            ctx.mention,
        );
        result
            .console
            .push(format!("[skipnotify]{}", formatted.text));
        if hidden_by_team_chats_only(formatted.channel, ctx.team_chats_only, spectator) {
            continue;
        }
        result.mentioned |= formatted.mentioned;
        hud.chat_log.push(ChatEntry {
            channel: formatted.channel,
            sender: String::new(),
            message: formatted.text,
            ttl_secs: ctx.chat_ttl_secs,
        });
    }
    trim_chat_log(&mut hud.chat_log);

    for kill in &out.kill_feed {
        let player = |c: i32| state.players.get(&c);
        let victim_team = player(kill.victim_client_num).map_or(CgTeam::Spectator, |p| p.team);
        let victim = player(kill.victim_client_num)
            .map_or_else(|| kill.victim_name.clone(), |p| p.name.clone());
        let attacker = kill.attacker_client_num.map(|a| {
            let p = player(a);
            (
                a,
                p.map_or_else(
                    || kill.attacker_name.clone().unwrap_or_default(),
                    |p| p.name.clone(),
                ),
                p.map_or(CgTeam::Spectator, |p| p.team),
            )
        });
        // `CG_PriorityCenterPrint` for the local player's kills.
        if let Some((a, _, a_team)) = &attacker
            && *a == local
            && *a != kill.victim_client_num
        {
            let text = if *a_team == victim_team {
                if kill.means_of_death == MeansOfDeath::SwapPlaces {
                    format!("You swapped places with {victim}")
                } else {
                    format!("^1You killed teammate^7 {victim}")
                }
            } else {
                format!("You killed {victim}")
            };
            hud.center_print = Some(text);
            hud.center_print_ttl = 1.5;
        }
        hud.feedback
            .popups
            .push(PopupRequest::Obituary(ObituaryInfo {
                means_of_death: kill.means_of_death,
                victim_client: kill.victim_client_num,
                victim,
                victim_team: ui_team(victim_team),
                attacker: attacker.map(|(a, n, t)| (a, n, ui_team(t))),
                headshot: kill.headshot,
                local_client: local,
                local_team: ui_team(local_team),
            }));
    }

    for xp in &out.xp_gains {
        hud.feedback.xp_gains.push(XpGainRequest {
            skill: xp.skill,
            points: xp.points,
            reason: xp.reason.clone(),
        });
    }
    result
}

/// Skill names (`skillTable[].skillNames`).
const SKILL_NAMES: [&str; 7] = [
    "Battle Sense",
    "Engineering",
    "First Aid",
    "Signals",
    "Light Weapons",
    "Heavy Weapons",
    "Covert Ops",
];

/// `cgs.media.skillPics[]`.
const SKILL_ICONS: [&str; 7] = [
    "gfx/limbo/ic_battlesense",
    "gfx/limbo/ic_engineer",
    "gfx/limbo/ic_medic",
    "gfx/limbo/ic_fieldops",
    "gfx/limbo/ic_lightweap",
    "gfx/limbo/ic_soldier",
    "gfx/limbo/ic_covertops",
];

/// Rank / skill level-ups of the local player (`CG_NewClientInfo` -> `CG_AddPMItemBig`):
/// compares against the previous `(client, rank, skills)` and updates it.
pub fn detect_level_ups(
    previous: &mut Option<(i32, u8, [u8; 7])>,
    state: &CGameState,
) -> Vec<BigPopupRequest> {
    let Some(p) = state.local_player() else {
        return Vec::new();
    };
    let mut skills = [0_u8; 7];
    for (dst, src) in skills.iter_mut().zip(p.skill_levels.iter()) {
        *dst = *src;
    }
    let current = (p.client_num, p.rank, skills);
    let mut out = Vec::new();
    if let Some((client, rank, old_skills)) = *previous
        && client == current.0
    {
        if current.1 > rank {
            out.push(BigPopupRequest {
                kind: BigPopupKind::Rank,
                text: format!("Promoted to rank {}!", rank_title(p.team, current.1)),
                icon: crate::ui::vfs_assets::rank_icon_path(current.1).unwrap_or_default(),
            });
        }
        for (i, (new, old)) in skills.iter().zip(old_skills.iter()).enumerate() {
            if new > old {
                out.push(BigPopupRequest {
                    kind: BigPopupKind::Skill,
                    text: format!("Increased {} skill to level {new}!", SKILL_NAMES[i]),
                    icon: SKILL_ICONS[i].to_owned(),
                });
            }
        }
    }
    *previous = Some(current);
    out
}

/// `EV_PLAYER_HIT` temp entities fired by `local_client` that were not in the previous
/// snapshot, with their hit type (`eventParm`, `HIT_NONE` dropped).
pub fn detect_new_player_hits(
    snap: &Snapshot,
    et_events_base: i32,
    local_client: i32,
    previous: &mut Vec<i32>,
) -> Vec<HitKind> {
    let event = et_events_base + EV_PLAYER_HIT;
    let is_hit = |e_type: i32, client: i32| e_type == event && client == local_client;
    let hits = snap
        .entities
        .iter()
        .filter(|e| is_hit(e.e_type, e.client_num) && !previous.contains(&e.number))
        .filter_map(|e| HitKind::from_event_parm(e.event_parm))
        .collect();
    // Reuse the previous-number buffer instead of collecting fresh `Vec`s.
    previous.clear();
    previous.extend(
        snap.entities
            .iter()
            .filter(|e| is_hit(e.e_type, e.client_num))
            .map(|e| e.number),
    );
    hits
}

/// Edge-detects `EV_PLAYER_HIT` temp entities fired by `local_client` (hitmarker).
pub fn detect_new_hits(
    snap: &Snapshot,
    et_events_base: i32,
    local_client: i32,
    previous: &mut Vec<i32>,
) -> bool {
    !detect_new_player_hits(snap, et_events_base, local_client, previous).is_empty()
}

/// Player bounding box (`playerMins` / `playerMaxs`).
const PLAYER_MINS: glam::Vec3 = glam::Vec3::new(-18.0, -18.0, -24.0);
const PLAYER_MAXS: glam::Vec3 = glam::Vec3::new(18.0, 18.0, 48.0);
/// `CG_ScanForCrosshairEntity` trace length.
const CROSSHAIR_RANGE: f32 = 8192.0;
/// Crosshair-target re-trace period (~30 Hz) instead of every render frame.
const CROSSHAIR_SCAN_INTERVAL_MS: i32 = 33;

/// Ray / AABB slab test: distance along `dir` to the box, if hit within `max_dist`.
fn ray_box(
    origin: glam::Vec3,
    dir: glam::Vec3,
    mins: glam::Vec3,
    maxs: glam::Vec3,
    max_dist: f32,
) -> Option<f32> {
    let (mut t0, mut t1) = (0.0_f32, max_dist);
    for i in 0..3 {
        if dir[i].abs() < 1e-6 {
            if origin[i] < mins[i] || origin[i] > maxs[i] {
                return None;
            }
            continue;
        }
        let inv = 1.0 / dir[i];
        let (a, b) = ((mins[i] - origin[i]) * inv, (maxs[i] - origin[i]) * inv);
        t0 = t0.max(a.min(b));
        t1 = t1.min(a.max(b));
        if t0 > t1 {
            return None;
        }
    }
    Some(t0)
}

/// `CG_ScanForCrosshairEntity` for players: the nearest player box along the view, not
/// occluded by world geometry (`world_dist`).
#[must_use]
pub fn scan_crosshair_client(
    eye: glam::Vec3,
    view_angles: glam::Vec3,
    players: impl IntoIterator<Item = (i32, glam::Vec3)>,
    world_dist: f32,
) -> Option<i32> {
    scan_crosshair_boxes(
        eye,
        view_angles,
        players
            .into_iter()
            .map(|(client, origin)| (client, origin, PLAYER_MAXS.z)),
        world_dist,
    )
}

/// [`scan_crosshair_client`] with each player's bbox top (`maxs[2]`: standing 48, crouched
/// and prone `crouchMaxZ` 24).
fn scan_crosshair_boxes(
    eye: glam::Vec3,
    view_angles: glam::Vec3,
    players: impl IntoIterator<Item = (i32, glam::Vec3, f32)>,
    world_dist: f32,
) -> Option<i32> {
    let (sp, cp) = view_angles.x.to_radians().sin_cos();
    let (sy, cy) = view_angles.y.to_radians().sin_cos();
    let dir = glam::Vec3::new(cp * cy, cp * sy, -sp);
    players
        .into_iter()
        .filter_map(|(client, origin, max_z)| {
            ray_box(
                eye,
                dir,
                origin + PLAYER_MINS,
                origin + glam::Vec3::new(PLAYER_MAXS.x, PLAYER_MAXS.y, max_z),
                world_dist,
            )
            .map(|t| (client, t))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(client, _)| client)
}

/// Writes speed, spread, warmup, timers and lives (`cg.snap->ps`, `CS_WARMUP`, `sc0`).
pub fn apply_feedback_state(
    hud: &mut HudViewModel,
    ps: &PlayerState,
    predicted: &PlayerState,
    state: &CGameState,
    server_time_ms: i32,
) {
    let fb = &mut hud.feedback;
    let info = &state.match_info;
    fb.free_spectating = ps.persistant.get(PERS_TEAM).copied().map_or(0, i32::from) == 3
        && ps.pm_flags & PMF_FOLLOW == 0;
    fb.aim_spread = (ps.aim_spread_scale as f32 / 255.0).clamp(0.0, 1.0);
    fb.airborne = predicted.ground_entity_num == ENTITYNUM_NONE;
    fb.speed_ups = predicted.velocity.length();
    fb.playing = info.game_state == GameStateKind::Playing;
    fb.warmup = matches!(
        info.game_state,
        GameStateKind::Warmup | GameStateKind::WarmupCountdown | GameStateKind::WaitingForPlayers
    );
    fb.warmup_countdown_secs = (info.game_state == GameStateKind::WarmupCountdown
        && info.warmup_end_time_ms > server_time_ms)
        .then(|| ceil_secs(info.warmup_end_time_ms - server_time_ms));
    fb.level_elapsed_ms = server_time_ms - info.level_start_time_ms;
    fb.time_limit_ms = (info.time_limit_min.max(0.0) * 60_000.0).round() as i32;
    let (enemy_ms, own_period, enemy_period) = match hud.team {
        Team::Axis => (
            info.allies_respawn_remaining_ms(server_time_ms),
            info.axis_reinforce_interval_ms,
            info.allies_reinforce_interval_ms,
        ),
        _ => (
            info.axis_respawn_remaining_ms(server_time_ms),
            info.allies_reinforce_interval_ms,
            info.axis_reinforce_interval_ms,
        ),
    };
    fb.enemy_reinforce_secs = ceil_secs(enemy_ms);
    fb.own_limbo_secs = floor_secs(own_period);
    fb.enemy_limbo_secs = floor_secs(enemy_period);
    fb.lives_left = state
        .scores
        .iter()
        .find(|s| s.client_num == state.local_client_num)
        .map(|s| s.respawns_left)
        .filter(|l| *l >= 0);
}

/// Per-session edge detection for the bridge feedback.
#[derive(Default)]
pub struct FeedbackTracker {
    last_hits: Vec<i32>,
    /// `(server_time, message_num, client_num)` of the snapshot last scanned for hits.
    last_hit_snap: Option<(i32, i32, i32)>,
    /// `cg.time` of the last crosshair-target trace.
    last_target_scan_ms: Option<i32>,
    last_damage_event: Option<i32>,
    last_levels: Option<(i32, u8, [u8; 7])>,
    last_hud_hash: Option<u64>,
    last_scoreboard_hash: Option<u64>,
    last_limbo_hash: Option<u64>,
    last_fireteam_hash: Option<u64>,
}

fn scoreboard_signature(state: &CGameState) -> u64 {
    let mut h = DefaultHasher::new();
    state.match_info.hostname.hash(&mut h);
    state.match_info.map_name.hash(&mut h);
    state.team_scores.hash(&mut h);
    state.players.len().hash(&mut h);
    for (cid, p) in &state.players {
        cid.hash(&mut h);
        p.name.hash(&mut h);
        (p.team as i32).hash(&mut h);
        (p.class as i32).hash(&mut h);
        p.score.hash(&mut h);
        p.ping.hash(&mut h);
    }
    h.finish()
}

fn limbo_signature(state: &CGameState) -> u64 {
    let mut h = DefaultHasher::new();
    state.match_info.map_name.hash(&mut h);
    state.match_info.map_message.hash(&mut h);
    state.spawn_points.len().hash(&mut h);
    for (k, s) in &state.spawn_points {
        k.hash(&mut h);
        s.index.hash(&mut h);
        s.active.hash(&mut h);
        s.name.hash(&mut h);
        (s.team as i32).hash(&mut h);
        s.origin
            .map(|o| [o.x.to_bits(), o.y.to_bits(), o.z.to_bits()])
            .hash(&mut h);
    }
    state.objectives.len().hash(&mut h);
    for (k, o) in &state.objectives {
        k.hash(&mut h);
        o.name.hash(&mut h);
        (o.owner as i32).hash(&mut h);
        [
            o.origin.x.to_bits(),
            o.origin.y.to_bits(),
            o.origin.z.to_bits(),
        ]
        .hash(&mut h);
    }
    h.finish()
}

fn fireteam_signature(team: &FireteamInfo, state: &CGameState, local_health: (i32, i32)) -> u64 {
    let mut h = DefaultHasher::new();
    team.name.hash(&mut h);
    team.leader_client_num.hash(&mut h);
    local_health.hash(&mut h);
    team.members.len().hash(&mut h);
    for cid in &team.members {
        cid.hash(&mut h);
        if let Some(p) = state.players.get(cid) {
            p.name.hash(&mut h);
            (p.class as i32).hash(&mut h);
        }
    }
    // Reserve `0` for "not in a fireteam".
    h.finish().max(1)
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

/// `PostUpdate`: binds the HUD, scoreboard, fireteam, and limbo view-models to the live cgame,
/// and feeds the chat, popups, crosshair target, timers and hit / damage feedback.
#[allow(clippy::too_many_arguments)]
pub fn sync_view_models_system(
    frame: Res<LiveFrame>,
    session: Res<ClientGameSession>,
    cvars: Res<CvarStore>,
    overlays: Option<Res<UiOverlays>>,
    mut hud: ResMut<HudViewModel>,
    mut scoreboard: ResMut<ScoreboardViewModel>,
    mut fireteam: ResMut<FireteamViewModel>,
    mut limbo: ResMut<LimboViewModel>,
    mut console: MessageWriter<ConsolePrintEvent>,
    mut sounds: MessageWriter<PlaySoundEvent>,
    mut was_live: Local<bool>,
    mut tracker: Local<FeedbackTracker>,
) {
    if !frame.active {
        if *was_live {
            reset_view_models(&mut hud, &mut scoreboard, &mut fireteam, &mut limbo);
            *tracker = FeedbackTracker::default();
            *was_live = false;
        }
        return;
    }
    *was_live = true;

    // Write through `bypass_change_detection` and flag the HUD changed only when a value
    // drawn behind the `hud.is_changed()` guards differs (`hud_signature`), so those guards
    // hold between snapshots instead of firing every frame.
    let feeds = sync_hud(
        hud.bypass_change_detection(),
        &mut tracker,
        &frame,
        &session,
        &cvars,
    );
    let hud_hash = hud_signature(&hud);
    if tracker.last_hud_hash != Some(hud_hash) {
        tracker.last_hud_hash = Some(hud_hash);
        hud.set_changed();
    }
    for line in feeds.console {
        console.write(ConsolePrintEvent(line));
    }
    if feeds.mentioned {
        sounds.write(PlaySoundEvent::Global {
            path: crate::ui::chat::MENTION_SOUND.to_owned(),
            volume: 1.0,
            bus: AudioBus::Ui,
        });
    }

    let cgame = &session.cgame;
    if overlays.as_deref().is_none_or(|o| o.show_scoreboard) {
        let sig = scoreboard_signature(&cgame.state);
        if tracker.last_scoreboard_hash != Some(sig) {
            build_scoreboard(&mut scoreboard, &cgame.state);
            tracker.last_scoreboard_hash = Some(sig);
        }
    }

    let local = cgame.state.local_client_num;
    match cgame
        .state
        .fireteams
        .values()
        .find(|f| f.members.contains(&local))
    {
        None => {
            if tracker.last_fireteam_hash != Some(0) {
                if fireteam.in_fireteam
                    || !fireteam.fireteam_name.is_empty()
                    || !fireteam.members.is_empty()
                {
                    fireteam.in_fireteam = false;
                    fireteam.fireteam_name.clear();
                    fireteam.members.clear();
                }
                tracker.last_fireteam_hash = Some(0);
            }
        }
        Some(team) => {
            let local_health = (hud.health, hud.max_health);
            let sig = fireteam_signature(team, &cgame.state, local_health);
            if tracker.last_fireteam_hash != Some(sig) {
                build_fireteam(&mut fireteam, &cgame.state, local_health);
                tracker.last_fireteam_hash = Some(sig);
            }
        }
    }

    if overlays.as_deref().is_none_or(|o| o.show_limbo) {
        let sig = limbo_signature(&cgame.state);
        if tracker.last_limbo_hash != Some(sig) {
            apply_limbo(&mut limbo, &cgame.state);
            tracker.last_limbo_hash = Some(sig);
        }
    }
}

/// Per-frame HUD writes of [`sync_view_models_system`] (vitals, feedback, timers, feeds).
fn sync_hud(
    hud: &mut HudViewModel,
    tracker: &mut FeedbackTracker,
    frame: &LiveFrame,
    session: &ClientGameSession,
    cvars: &CvarStore,
) -> HudFeedOutput {
    let cgame = &session.cgame;
    let t = frame.cg_time_ms;
    let predicted = cgame.prediction.predicted_player_state();
    if let Some(snap) = cgame.interpolator.snap() {
        let tank_density = (snap.player_state.e_flags & EF_MOUNTEDTANK != 0)
            .then(|| {
                cgame
                    .state
                    .tag_parents
                    .get(&snap.player_state.client_num)
                    .and_then(|&parent| {
                        cgame
                            .interpolated_entities()
                            .iter()
                            .find(|e| e.number == parent)
                    })
                    .map(|e| e.state.density)
            })
            .flatten();
        apply_player_state_with_tank_density(
            hud,
            &snap.player_state,
            &cgame.state,
            t,
            tank_density,
        );
        // The compass follows the predicted view, not the last snapshot.
        hud.yaw_deg = predicted.viewangles.y.rem_euclid(360.0);
        hud.spread_px = cgame.viewmodel.crosshair_spread_radius;
        apply_feedback_state(hud, &snap.player_state, predicted, &cgame.state, t);
        let latest = cgame.interpolator.next_snap().unwrap_or(snap);
        hud.feedback.snapshot_time_ms = latest.server_time;
        hud.feedback.lag_frame_offset_ms = Some(t - latest.server_time);
        apply_hit_and_damage(hud, tracker, snap, predicted, session);
        // `CG_ScanForCrosshairEntity`: the 8192-unit trace + player scan runs at ~30 Hz.
        let due = tracker
            .last_target_scan_ms
            .is_none_or(|last| t < last || t - last >= CROSSHAIR_SCAN_INTERVAL_MS);
        if due {
            tracker.last_target_scan_ms = Some(t);
            let target = crosshair_target(hud, snap, predicted, session);
            if hud.feedback.crosshair_target != target {
                hud.feedback.crosshair_target = target;
            }
        }
    } else {
        hud.feedback.lag_frame_offset_ms = None;
        hud.feedback.crosshair_target = None;
        tracker.last_target_scan_ms = None;
    }
    hud.feedback.ping_ms = session.net.as_ref().and_then(|n| n.estimated_ping_ms());
    apply_match_state(hud, &cgame.state, t);

    let ctx = if frame.output.chat.is_empty() {
        FeedContext::default()
    } else {
        let reg = &cvars.0;
        FeedContext {
            team_chats_only: reg.get_i32("cg_teamChatsOnly").unwrap_or(0) != 0,
            mention: reg.get_i32("cg_teamChatMention").unwrap_or(1) != 0,
            chat_ttl_secs: reg
                .get_i32("cg_teamChatTime")
                .unwrap_or(crate::ui::chat::DEFAULT_TEAM_CHAT_TIME_MS)
                .max(0) as f32
                / 1000.0,
            grid: session
                .link
                .clipmap
                .as_ref()
                .and_then(|c| c.model_bounds(0))
                .map(|(mins, maxs)| LocationGrid::from_bounds([mins.x, mins.y], [maxs.x, maxs.y])),
        }
    };
    let feeds = apply_cgame_hud_feeds(hud, &frame.output, &cgame.state, &ctx);
    let level_ups = detect_level_ups(&mut tracker.last_levels, &cgame.state);
    hud.feedback.big_popups.extend(level_ups);

    if frame.interrupted {
        const INTERRUPTED: &str = "Connection Interrupted";
        if hud.center_print.as_deref() != Some(INTERRUPTED) {
            hud.center_print = Some(INTERRUPTED.to_owned());
        }
        hud.center_print_ttl = hud.center_print_ttl.max(0.25);
    }
    feeds
}

/// Signature of the HUD values drawn behind the `hud.is_changed()` guards in [`crate::ui::hud`]
/// (and everything else that only changes on game events). Per-frame readouts polled every
/// frame by their consumers — compass yaw, speed, ping, lagometer / level timers and the
/// centre-print TTL — are left out so they don't defeat those guards.
fn hud_signature(hud: &HudViewModel) -> u64 {
    use std::mem::discriminant;
    let mut h = DefaultHasher::new();
    (
        hud.health,
        hud.max_health,
        hud.ammo_clip,
        hud.ammo_reserve,
        hud.xp,
    )
        .hash(&mut h);
    for v in [
        hud.stamina,
        hud.weapon_heat,
        hud.charge_fraction,
        hud.spread_px,
        hud.hud_scale,
        hud.feedback.aim_spread,
    ] {
        v.to_bits().hash(&mut h);
    }
    hud.weapon_name.hash(&mut h);
    hud.rank.hash(&mut h);
    hud.rank_name.hash(&mut h);
    discriminant(&hud.team).hash(&mut h);
    discriminant(&hud.player_class).hash(&mut h);
    (
        hud.reinforce_secs,
        hud.round_time_secs,
        hud.round_limit_secs,
    )
        .hash(&mut h);
    hud.objective_summary.hash(&mut h);
    hud.center_print.hash(&mut h);
    hud.chat_draft.hash(&mut h);
    hud.kill_feed.len().hash(&mut h);
    for k in &hud.kill_feed {
        (&k.attacker, &k.victim, &k.weapon).hash(&mut h);
    }
    hud.chat_log.len().hash(&mut h);
    for c in &hud.chat_log {
        discriminant(&c.channel).hash(&mut h);
        (&c.sender, &c.message).hash(&mut h);
    }
    if let Some(v) = &hud.active_vote {
        v.description.hash(&mut h);
        (v.yes_votes, v.no_votes, v.local_voted).hash(&mut h);
        (v.time_left_secs.max(0.0).round() as u32).hash(&mut h);
    }
    let fb = &hud.feedback;
    (fb.free_spectating, fb.airborne, fb.playing, fb.warmup).hash(&mut h);
    (fb.warmup_countdown_secs, fb.time_limit_ms, fb.lives_left).hash(&mut h);
    (
        fb.enemy_reinforce_secs,
        fb.enemy_limbo_secs,
        fb.own_limbo_secs,
    )
        .hash(&mut h);
    if let Some(t) = &fb.crosshair_target {
        (t.client_num, &t.name, t.health, t.max_health, t.rank).hash(&mut h);
        discriminant(&t.class).hash(&mut h);
        discriminant(&t.team).hash(&mut h);
    }
    (
        fb.popups.len(),
        fb.big_popups.len(),
        fb.xp_gains.len(),
        fb.hits.len(),
        fb.damage.len(),
    )
        .hash(&mut h);
    h.finish()
}

/// `EV_PLAYER_HIT` for the viewed player (`CG_PlayHitSound` skips while following someone
/// else as a non-spectator) and `CG_DamageFeedback` on `damageEvent` changes.
fn apply_hit_and_damage(
    hud: &mut HudViewModel,
    tracker: &mut FeedbackTracker,
    snap: &Snapshot,
    predicted: &PlayerState,
    session: &ClientGameSession,
) {
    let ps = &snap.player_state;
    // Temp entities only change with the snapshot: scan once per snapshot, not per frame.
    let snap_key = (snap.server_time, snap.message_num, ps.client_num);
    // #296: also during `.dm_84` playback (no `NetClient`): the dialect is the cgame's.
    if tracker.last_hit_snap != Some(snap_key) {
        tracker.last_hit_snap = Some(snap_key);
        let base = etgold_cgame::events::et_events_base(session.cgame.events.profile());
        let hits = detect_new_player_hits(snap, base, ps.client_num, &mut tracker.last_hits);
        let following_as_player =
            ps.client_num != session.cgame.state.local_client_num && hud.team != Team::Spectator;
        if !following_as_player {
            hud.feedback.hits.extend(hits);
        }
    }
    let previous = tracker.last_damage_event.replace(ps.damage_event);
    if previous.is_some_and(|p| p != ps.damage_event) && ps.damage_count > 0 {
        hud.feedback.damage.push(DamageHit {
            angle_deg: damage_angle(
                ps.damage_yaw,
                ps.damage_pitch,
                predicted.viewangles.x,
                predicted.viewangles.y,
            ),
            kick: damage_kick(ps.damage_count, hud.health),
        });
    }
}

/// The teammate under the crosshair with health from `identifyClientHealth` or `tinfo`.
fn crosshair_target(
    hud: &HudViewModel,
    snap: &Snapshot,
    predicted: &PlayerState,
    session: &ClientGameSession,
) -> Option<CrosshairTarget> {
    let state = &session.cgame.state;
    let ps = &snap.player_state;
    let eye = predicted.origin + glam::Vec3::new(0.0, 0.0, predicted.viewheight as f32);
    let (sp, cp) = predicted.viewangles.x.to_radians().sin_cos();
    let (sy, cy) = predicted.viewangles.y.to_radians().sin_cos();
    let end = eye + glam::Vec3::new(cp * cy, cp * sy, -sp) * CROSSHAIR_RANGE;
    let world_dist = session.link.clipmap.as_ref().map_or(CROSSHAIR_RANGE, |c| {
        c.box_trace(
            eye,
            end,
            glam::Vec3::ZERO,
            glam::Vec3::ZERO,
            0,
            CONTENTS_SOLID,
        )
        .fraction
            * CROSSHAIR_RANGE
    });
    let entities = session.cgame.interpolated_entities();
    let players = entities
        .iter()
        .filter(|e| e.e_type == ET_PLAYER && e.client_num != ps.client_num)
        .map(|e| {
            let max_z = if e.e_flags & (EF_CROUCHING | EF_PRONE) != 0 {
                CROUCH_MAX_Z
            } else {
                PLAYER_MAXS.z
            };
            (e.client_num, e.origin, max_z)
        });
    let client = scan_crosshair_boxes(eye, predicted.viewangles, players, world_dist)?;
    let p = state.players.get(&client)?;
    let spectator = hud.team == Team::Spectator;
    let mut shown = CrosshairIdentity {
        name: p.name.clone(),
        class: p.class,
        rank: p.rank,
        team: p.team,
    };
    if !spectator && ui_team(p.team) != hud.team {
        // #272 (`CG_DrawCrosshairNames`): a disguised Covert Ops shows his disguise; a Field
        // Ops with enemy recognition (Signals 4) reads "Disguised Enemy!" instead.
        let powerups = entities
            .iter()
            .find(|e| e.e_type == ET_PLAYER && e.client_num == client)
            .map_or(0, |e| e.state.powerups);
        if powerups & (1 << PW_OPS_DISGUISED) == 0 {
            return None;
        }
        let viewer = state.players.get(&ps.client_num);
        let recognises = viewer.is_some_and(|v| {
            v.class == CgClass::FieldOps
                && v.skill_levels[SkillCategory::Signals as usize] >= SK_FIELDOPS_ENEMY_RECOGNITION
        });
        if recognises {
            return Some(CrosshairTarget {
                client_num: client,
                name: "Disguised Enemy!".to_owned(),
                health: 0,
                max_health: 0,
                class: ui_class(p.class),
                rank: p.rank,
                team: ui_team(p.team),
            });
        }
        shown = disguise_identity(state, p, powerups, viewer.map_or(CgTeam::Free, |v| v.team));
    }
    // `CG_GetPlayerMaxHealth`: 100, +10 per Medic on the team (125 cap), +15 with Battle
    // Sense 3.
    let medics = state
        .players
        .values()
        .filter(|m| m.team == p.team && m.class == CgClass::Medic)
        .count() as i32;
    let max_health = (100 + 10 * medics).min(125)
        + if p.skill_levels.first().copied().unwrap_or(0) >= 3 {
            15
        } else {
            0
        };
    let health = if ps.identify_client == client {
        if ps.identify_client_health > 156 {
            0
        } else {
            ps.identify_client_health
        }
    } else {
        state
            .team_info
            .get(&client)
            .map_or(max_health, |i| i.health)
    };
    Some(CrosshairTarget {
        client_num: client,
        name: shown.name,
        health,
        max_health: max_health.max(health),
        class: ui_class(shown.class),
        rank: shown.rank,
        team: ui_team(shown.team),
    })
}

/// `PW_OPS_DISGUISED` (`powerup_t`); the disguise class follows in `PW_OPS_CLASS_1..3`.
const PW_OPS_DISGUISED: i32 = 7;
/// `SK_FIELDOPS_ENEMY_RECOGNITION` (Signals level).
const SK_FIELDOPS_ENEMY_RECOGNITION: u8 = 4;
/// `EF_CROUCHING`.
const EF_CROUCHING: i32 = 0x0000_0010;
/// `EF_PRONE`.
const EF_PRONE: i32 = 0x0008_0000;
/// `crouchMaxZ`: bbox top of crouched / prone players.
const CROUCH_MAX_Z: f32 = 24.0;

/// Name, class, rank and team a player appears with under the crosshair.
struct CrosshairIdentity {
    name: String,
    class: CgClass,
    rank: u8,
    team: CgTeam,
}

/// The identity a disguised Covert Ops wears: `disguiseClientNum` (ET:Legacy `dn` = a client
/// number) or vanilla's spoofed `dn` name / `dr` rank, the class in the powerups and the
/// viewer's team.
fn disguise_identity(
    state: &CGameState,
    p: &etgold_cgame::PlayerInfo,
    powerups: i32,
    viewer_team: CgTeam,
) -> CrosshairIdentity {
    let class = CgClass::from_i32((powerups >> (PW_OPS_DISGUISED + 1)) & 7).unwrap_or(p.class);
    let victim = p
        .disguised_name
        .as_deref()
        .and_then(|dn| dn.parse::<i32>().ok())
        .and_then(|n| state.players.get(&n));
    let (name, rank) = match (victim, &p.disguised_name) {
        (Some(v), _) => (v.name.clone(), v.rank),
        (None, Some(name)) => (name.clone(), p.disguised_rank),
        (None, None) => (p.name.clone(), p.rank),
    };
    CrosshairIdentity {
        name,
        class,
        rank,
        team: viewer_team,
    }
}

#[cfg(test)]
mod tests {
    use etgold_cgame::{
        CGameChatMessage, CGameHudAlert, CGameKillFeedEntry, CS_PLAYERS, CS_SERVERINFO,
        MeansOfDeath,
    };
    use etgold_net::EntityState;

    use super::*;
    use crate::ui::ChatChannel;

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
            grid: Some(LocationGrid::new([-4200.0, 4200.0], [4200.0, -4200.0])),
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
        // A crouched player's box ends at `crouchMaxZ`: a shot over the head misses.
        let eye = glam::Vec3::new(-100.0, 0.0, 30.0);
        let target = [(7, glam::Vec3::ZERO, CROUCH_MAX_Z)];
        assert_eq!(
            scan_crosshair_boxes(eye, glam::Vec3::ZERO, target, 8192.0),
            None
        );
        let target = [(7, glam::Vec3::ZERO, PLAYER_MAXS.z)];
        assert_eq!(
            scan_crosshair_boxes(eye, glam::Vec3::ZERO, target, 8192.0),
            Some(7)
        );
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
    fn crosshair_scan_picks_the_nearest_visible_player() {
        let eye = glam::Vec3::ZERO;
        let players = [
            (4, glam::Vec3::new(500.0, 0.0, 0.0)),
            (5, glam::Vec3::new(200.0, 0.0, 0.0)),
            (6, glam::Vec3::new(200.0, 300.0, 0.0)),
        ];
        assert_eq!(
            scan_crosshair_client(eye, glam::Vec3::ZERO, players, 8192.0),
            Some(5)
        );
        // Occluded by a wall at 100 units.
        assert_eq!(
            scan_crosshair_client(eye, glam::Vec3::ZERO, players, 100.0),
            None
        );
        // Looking along +Y (yaw 90).
        let up = glam::Vec3::new(0.0, 90.0, 0.0);
        assert_eq!(scan_crosshair_client(eye, up, players, 8192.0), None);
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
    fn hitmarker_fires_once_per_new_player_hit_event() {
        let base = 100;
        let mut snap = recorded_snapshot();
        snap.entities.push(EntityState {
            number: 700,
            e_type: base + EV_PLAYER_HIT,
            client_num: 1,
            event_parm: 2, // HIT_HEADSHOT
            ..EntityState::default()
        });
        assert_eq!(
            detect_new_player_hits(&snap, base, 1, &mut Vec::new()),
            vec![HitKind::Head]
        );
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
        let base = hud_signature(&hud);
        hud.yaw_deg = 123.0;
        hud.feedback.lag_frame_offset_ms = Some(12);
        hud.feedback.speed_ups = 300.0;
        hud.feedback.ping_ms = Some(40);
        hud.center_print_ttl = 2.5;
        assert_eq!(hud_signature(&hud), base);
        hud.health = 42;
        assert_ne!(hud_signature(&hud), base);
        let changed = hud_signature(&hud);
        hud.chat_log.push(chat("hi"));
        assert_ne!(hud_signature(&hud), changed);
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
    fn repeated_snapshot_reports_hits_once_and_reuses_buffer() {
        let base = 100;
        let mut snap = recorded_snapshot();
        snap.entities.push(EntityState {
            number: 701,
            e_type: base + EV_PLAYER_HIT,
            client_num: 1,
            event_parm: 2,
            ..EntityState::default()
        });
        let mut seen = Vec::with_capacity(8);
        let ptr = seen.as_ptr();
        assert_eq!(detect_new_player_hits(&snap, base, 1, &mut seen).len(), 1);
        assert!(detect_new_player_hits(&snap, base, 1, &mut seen).is_empty());
        assert_eq!(seen, vec![701]);
        assert_eq!(seen.as_ptr(), ptr);
    }

    #[test]
    fn mounted_guns_override_hud_weapon_icon_and_hide_clip_ammo() {
        let state = recorded_state();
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
        apply_player_state_with_tank_density(&mut hud, &ps, &state, 10_000, Some(8));
        assert_eq!(hud.weapon_name, "Browning");
        apply_player_state_with_tank_density(&mut hud, &ps, &state, 10_000, Some(0));
        assert_eq!(hud.weapon_name, "MG42");
        // Without tank entity density, falls back to gunner team (Allies -> Browning).
        apply_player_state(&mut hud, &ps, &state, 10_000);
        assert_eq!(hud.weapon_name, "Browning");
    }
}
