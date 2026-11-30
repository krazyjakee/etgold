//! Maps the live snapshot `playerState` and [`CGameState`] onto the UI view-models:
//! HUD vitals (`cg_draw_hud.c`, which reads `cg.snap->ps`), scoreboard, limbo, the active vote,
//! and the cgame alert / chat / kill-feed feeds (`cg_servercmds.c`).

mod ammo_hud;
mod crosshair_scan;
mod feeds;
#[cfg(test)]
mod tests;

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use bevy::prelude::*;
use etgold_cgame::{
    CGameHitEvent, CGameModule, CGameState, PlayerClass as CgClass, Team as CgTeam,
    TeamLandmineSupply,
};
use etgold_net::{PlayerState, Snapshot};
use etgold_physics::DynamicEntityCollider;

use super::ClientGameSession;
use super::net_loop::LiveFrame;
use crate::audio::{AudioBus, PlaySoundEvent};
use crate::ui::chat::LocationGrid;
use crate::ui::console::ConsolePrintEvent;
use crate::ui::damage::{damage_angle, damage_kick};
use crate::ui::state::{DamageHit, HitKind, ServerGame};
use crate::ui::{
    CvarStore, HudViewModel, LimboViewModel, MapMarker, MapMarkerKind, PlayerClass,
    ScoreboardPlayer, ScoreboardViewModel, SpawnPointPin, Team, UiOverlays,
};

use etgold_cgame::entity_const::EF_MOUNTEDTANK;
pub use etgold_cgame::entity_const::{
    PERS_TEAM, STAT_HEALTH, STAT_MAX_HEALTH, STAT_PLAYER_CLASS, STAT_SPRINTTIME, STAT_XP,
};

pub use ammo_hud::{
    PlayerAmmoValue, SPRINT_TIME_MAX, ammo_index, apply_feedback_state, apply_match_state,
    apply_player_state_with_context, bg_max_ammo_for_weapon, clip_index, hud_weapon_display_name,
    is_mounted_gun, player_ammo_value, player_ammo_value_for,
};
pub use crosshair_scan::{CrosshairView, crosshair_view_from_render, scan_crosshair_target};
pub use feeds::{
    FeedContext, HudFeedOutput, apply_cgame_feeds, apply_cgame_hud_feeds, detect_level_ups,
};

/// `PMF_FOLLOW` (`pmoveFlags`).
pub const PMF_FOLLOW: i32 = 4096;
/// `PMF_LIMBO` (`pmoveFlags`).
pub const PMF_LIMBO: i32 = 16_384;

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

/// Fills the limbo map name, briefing, weapon table profile, spawn pins, and objective markers.
/// Player selections (team, class, weapon, spawn) stay owned by the limbo UI.
pub fn apply_limbo(limbo: &mut LimboViewModel, state: &CGameState) {
    if limbo.server_game != state.game_profile {
        limbo.set_server_game(state.game_profile);
    }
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

/// Per-session edge detection for the bridge feedback.
#[derive(Default)]
pub struct FeedbackTracker {
    /// `cg.time` of the last crosshair-target trace.
    last_target_scan_ms: Option<i32>,
    /// Fallback collider scratch used only when the cached cgame collider list includes the
    /// active `playerState.client_num`.
    crosshair_colliders: Vec<DynamicEntityCollider>,
    last_damage_event: Option<i32>,
    last_levels: Option<(i32, u8, [u8; 7])>,
    last_hud_hash: Option<u64>,
    last_scoreboard_hash: Option<u64>,
    last_limbo_hash: Option<u64>,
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
    (state.game_profile as u8).hash(&mut h);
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

/// Clears live data from the view-models after a disconnect, keeping user HUD settings.
pub fn reset_view_models(
    hud: &mut HudViewModel,
    sb: &mut ScoreboardViewModel,
    limbo: &mut LimboViewModel,
) {
    let crosshair = hud.crosshair;
    let hud_scale = hud.hud_scale;
    *hud = HudViewModel::default();
    hud.crosshair = crosshair;
    hud.hud_scale = hud_scale;
    *sb = ScoreboardViewModel::default();
    limbo.map_name.clear();
    limbo.map_briefing.clear();
    limbo.spawn_points.clear();
    limbo.markers.clear();
}

/// `PostUpdate`: binds the HUD, scoreboard, and limbo view-models to the live cgame,
/// and feeds the chat, popups, crosshair target, timers and hit / damage feedback.
#[allow(clippy::too_many_arguments)]
pub fn sync_view_models_system(
    frame: Res<LiveFrame>,
    session: Res<ClientGameSession>,
    cvars: Res<CvarStore>,
    overlays: Option<Res<UiOverlays>>,
    mut hud: ResMut<HudViewModel>,
    mut scoreboard: ResMut<ScoreboardViewModel>,
    mut limbo: ResMut<LimboViewModel>,
    mut console: MessageWriter<ConsolePrintEvent>,
    mut sounds: MessageWriter<PlaySoundEvent>,
    mut was_live: Local<bool>,
    mut tracker: Local<FeedbackTracker>,
) {
    if !frame.active {
        if *was_live {
            reset_view_models(&mut hud, &mut scoreboard, &mut limbo);
            *tracker = FeedbackTracker::default();
            *was_live = false;
        }
        let offline_game = ServerGame::detect(None, cvars.0.get_str("fs_game"));
        if limbo.server_game != offline_game {
            limbo.set_server_game(offline_game);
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

    // Keep limbo weapon tables synced even while the guided join flow is open instead of limbo.
    if limbo.server_game != cgame.state.game_profile {
        limbo.set_server_game(cgame.state.game_profile);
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
        let landmines = TeamLandmineSupply::from_entities(&snap.entities);
        apply_player_state_with_context(
            hud,
            &snap.player_state,
            &cgame.state,
            t,
            tank_density,
            landmines,
        );
        // The compass follows the predicted view, not the last snapshot.
        hud.yaw_deg = predicted.viewangles.y.rem_euclid(360.0);
        hud.spread_px = cgame.viewmodel.crosshair_spread_radius;
        apply_feedback_state(hud, &snap.player_state, predicted, &cgame.state, t);
        let latest = cgame.interpolator.next_snap().unwrap_or(snap);
        hud.feedback.snapshot_time_ms = latest.server_time;
        hud.feedback.lag_frame_offset_ms = Some(t - latest.server_time);
        apply_hit_and_damage(hud, tracker, snap, predicted, &frame.output.hits, session);
        // `CG_ScanForCrosshairEntity`: the 8192-unit trace against world + dynamic solids runs at
        // ~30 Hz along the rendered camera ray.
        let due = tracker
            .last_target_scan_ms
            .is_none_or(|last| t < last || t - last >= crosshair_scan::CROSSHAIR_SCAN_INTERVAL_MS);
        if due {
            tracker.last_target_scan_ms = Some(t);
            let view = crosshair_view_from_render(&frame.output.render, predicted);
            let target = crosshair_scan::crosshair_target(
                hud,
                snap,
                view,
                session,
                &mut tracker.crosshair_colliders,
            );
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
        hud.ammo_akimbo,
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
    (
        fb.free_spectating,
        fb.airborne,
        fb.crosshair_suppressed,
        fb.playing,
        fb.warmup,
    )
        .hash(&mut h);
    (fb.warmup_countdown_secs, fb.time_limit_ms, fb.lives_left).hash(&mut h);
    (
        fb.enemy_reinforce_secs,
        fb.enemy_limbo_secs,
        fb.own_limbo_secs,
    )
        .hash(&mut h);
    if let Some(t) = &fb.crosshair_target {
        (
            t.client_num,
            &t.name,
            t.health,
            t.max_health,
            t.rank,
            t.is_player,
        )
            .hash(&mut h);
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

/// Filters cgame hit confirmations (`EV_BULLET` `modelindex` and `EV_PLAYER_HIT` `eventParm`)
/// using ET:Legacy's `CG_PlayHitSound` rules (`cg_event.c:2036-2046`).
fn filter_viewed_hits(
    hits: &[CGameHitEvent],
    viewed_client: i32,
    local_client: i32,
    local_team: CgTeam,
    pm_flags: i32,
) -> impl Iterator<Item = HitKind> + '_ {
    let skip_followed_hits = viewed_client != local_client
        && local_team != CgTeam::Spectator
        && pm_flags & PMF_LIMBO == 0;
    hits.iter()
        .filter(move |hit| !skip_followed_hits && hit.attacker_client_num == viewed_client)
        .map(|hit| HitKind::from(hit.kind))
}

/// Attacker hit feedback (`EV_BULLET` and `EV_PLAYER_HIT` from `CGameOutput::hits`) for the
/// viewed player and `CG_DamageFeedback` on `damageEvent` changes.
fn apply_hit_and_damage(
    hud: &mut HudViewModel,
    tracker: &mut FeedbackTracker,
    snap: &Snapshot,
    predicted: &PlayerState,
    hits: &[CGameHitEvent],
    session: &ClientGameSession,
) {
    let ps = &snap.player_state;
    if !hits.is_empty() {
        let local_client = session.cgame.state.local_client_num;
        let local_team = session
            .cgame
            .state
            .players
            .get(&local_client)
            .map_or(CgTeam::Spectator, |p| p.team);
        hud.feedback.hits.extend(filter_viewed_hits(
            hits,
            ps.client_num,
            local_client,
            local_team,
            ps.pm_flags,
        ));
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
