//! Maps the live snapshot `playerState` and [`CGameState`] onto the UI view-models:
//! HUD vitals (`cg_draw_hud.c`, which reads `cg.snap->ps`), scoreboard, fireteam, limbo, the
//! active vote, and the cgame alert / chat / kill-feed feeds (`cg_servercmds.c`).

mod ammo;
mod crosshair;
mod feeds;
mod hud;
mod panels;
#[cfg(test)]
mod tests;

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use bevy::prelude::*;
use etgold_cgame::bg_public::{EF_MOUNTEDTANK, ET_CONSTRUCTIBLE_MARKER, ET_MOVER, ET_PLAYER};
use etgold_cgame::{
    CGameModule, CGameState, FireteamInfo, LocationGrid, MapCoords, PlayerClass as CgClass,
    Team as CgTeam, TeamLandmineSupply,
};
use etgold_physics::weapon::WeaponState;
use etgold_physics::{DynamicEntityCollider, EntityFlags, PmFlags};
use etgold_physics::{PERS_TEAM, STAT_HEALTH, STAT_PLAYER_CLASS, STAT_SPRINTTIME};

use super::ClientGameSession;
use super::net_loop::LiveFrame;
use crate::audio::{AudioBus, PlaySoundEvent};
use crate::ui::console::ConsolePrintEvent;
use crate::ui::{
    CvarStore, FireteamViewModel, HudViewModel, LimboViewModel, PlayerClass, ScoreboardViewModel,
    Team, UiOverlays,
};

pub use self::ammo::{player_ammo_value, player_ammo_value_for};
use self::crosshair::{CROSSHAIR_SCAN_INTERVAL_MS, crosshair_target};
pub use self::crosshair::{CrosshairView, crosshair_view_from_render};
pub use self::feeds::apply_cgame_feeds;
use self::feeds::{
    FeedContext, HudFeedOutput, apply_cgame_hud_feeds, apply_hit_and_damage, detect_level_ups,
};
use self::hud::{apply_feedback_state, apply_match_state, apply_player_state_with_context};
use self::panels::{apply_limbo, build_fireteam, build_scoreboard};

/// `statIndex_t::STAT_MAX_HEALTH` (`bg_public.h`).
pub const STAT_MAX_HEALTH: usize = 3;
/// `statIndex_t::STAT_XP` (`bg_public.h`).
pub const STAT_XP: usize = 5;
/// Full sprint bar (`SPRINTTIME`).
pub const SPRINT_TIME_MAX: f32 = 20_000.0;
/// `PMF_FOLLOW` (`pmoveFlags`).
pub const PMF_FOLLOW: i32 = PmFlags::FOLLOW.bits() as i32;
/// `PMF_LIMBO` (`pmoveFlags`).
pub const PMF_LIMBO: i32 = PmFlags::LIMBO.bits() as i32;
/// `VIEWLOCK_MEDIC` (`ps.viewlocked`).
const VIEWLOCK_MEDIC: i32 = 7;
const EF_PRONE_MOVING: i32 = EntityFlags::PRONE_MOVING.bits() as i32;
const WEAPON_RAISING: i32 = WeaponState::Raising as i32;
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

fn ceil_secs(ms: i32) -> u32 {
    ms.max(0).unsigned_abs().div_ceil(1000)
}

fn floor_secs(ms: i32) -> u32 {
    ms.max(0).unsigned_abs() / 1000
}

/// Assigns `value` only when it differs (no per-frame `String` allocation).
fn set_str(dst: &mut String, value: &str) {
    if dst.as_str() != value {
        value.clone_into(dst);
    }
}

/// Monotonic server-packet token `(server_id, incoming_sequence, gamestate_ptr)` while connected
/// to a live server (`None` in offline / demo / test sessions without a `NetClient`).
///
/// Server-owned `CGameState` tables (`players`, `spawn_points`, `objectives`, `fireteams`,
/// `match_info`, `team_scores`) only mutate when a server packet arrives, so high-FPS render
/// frames between packets skip re-hashing every player, spawn, and objective string.
pub(super) fn server_packet_revision(session: &ClientGameSession) -> Option<(i32, i32, usize)> {
    let net = session.net.as_ref()?;
    let seq = net.netchan()?.incoming_sequence;
    let gs_ptr = net
        .gamestate()
        .map_or(0, |gs| std::ptr::from_ref(gs) as usize);
    Some((net.server_id(), seq, gs_ptr))
}

/// Per-session edge detection for the bridge feedback.
#[derive(Default)]
pub struct FeedbackTracker {
    /// `cg.time` of the last crosshair-target trace.
    last_target_scan_ms: Option<i32>,
    /// Reusable dynamic entity collider buffer for the scene-aware crosshair query.
    crosshair_colliders: Vec<DynamicEntityCollider>,
    last_damage_event: Option<i32>,
    last_levels: Option<(i32, u8, [u8; 7])>,
    last_hud_hash: Option<u64>,
    last_scoreboard_hash: Option<u64>,
    last_scoreboard_net_rev: Option<(i32, i32, usize)>,
    last_limbo_hash: Option<u64>,
    last_limbo_net_rev: Option<(i32, i32, usize)>,
    last_fireteam_hash: Option<u64>,
    last_fireteam_net_rev: Option<(i32, i32, usize, (i32, i32))>,
    /// Cached `hud.chat_log` signature so steady frames skip hashing up to 32 chat strings.
    last_chat_sig: u64,
    last_chat_len: usize,
    last_chat_head_ptr: Option<usize>,
    /// Cached `hud.kill_feed` signature so steady frames skip hashing kill-feed strings.
    last_kill_sig: u64,
    last_kill_len: usize,
    last_kill_head_ptr: Option<usize>,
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
    let hud_hash = hud_signature(&hud, &mut tracker, &frame.output);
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
    let net_rev = server_packet_revision(&session);
    if overlays.as_deref().is_none_or(|o| o.show_scoreboard)
        && (net_rev.is_none() || tracker.last_scoreboard_net_rev != net_rev)
    {
        tracker.last_scoreboard_net_rev = net_rev;
        let sig = scoreboard_signature(&cgame.state);
        if tracker.last_scoreboard_hash != Some(sig) {
            build_scoreboard(&mut scoreboard, &cgame.state);
            tracker.last_scoreboard_hash = Some(sig);
        }
    }

    let local_health = (hud.health, hud.max_health);
    let fireteam_rev = net_rev.map(|(id, seq, gs)| (id, seq, gs, local_health));
    if fireteam_rev.is_none() || tracker.last_fireteam_net_rev != fireteam_rev {
        tracker.last_fireteam_net_rev = fireteam_rev;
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
                let sig = fireteam_signature(team, &cgame.state, local_health);
                if tracker.last_fireteam_hash != Some(sig) {
                    build_fireteam(&mut fireteam, &cgame.state, local_health);
                    tracker.last_fireteam_hash = Some(sig);
                }
            }
        }
    }

    if overlays.as_deref().is_none_or(|o| o.show_limbo)
        && (net_rev.is_none() || tracker.last_limbo_net_rev != net_rev)
    {
        tracker.last_limbo_net_rev = net_rev;
        let sig = limbo_signature(&cgame.state);
        if tracker.last_limbo_hash != Some(sig) {
            apply_limbo(&mut limbo, &cgame.state);
            tracker.last_limbo_hash = Some(sig);
        }
    }
}

/// Extracts [`TeamLandmineSupply`] from `entities` only while holding `WeaponId::Landmine`,
/// caching the result in `cache` keyed by `server_time` so repeated render frames and
/// `hud_extras` never re-scan `snap.entities` between network snapshots.
#[must_use]
pub fn resolve_landmine_supply(
    cache: &mut Option<(i32, Option<TeamLandmineSupply>)>,
    weapon: i32,
    server_time: i32,
    entities: &[etgold_net::EntityState],
) -> Option<TeamLandmineSupply> {
    if weapon != etgold_cgame::WeaponId::Landmine.as_i32() {
        return None;
    }
    if let Some((cached_time, supply)) = *cache
        && cached_time == server_time
    {
        return supply;
    }
    let supply = TeamLandmineSupply::from_entities(entities);
    *cache = Some((server_time, supply));
    supply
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
                let ents = cgame.interpolated_entities();
                cgame
                    .state
                    .tag_parents
                    .get(&snap.player_state.client_num)
                    .and_then(|&parent| {
                        ents.binary_search_by_key(&parent, |e| e.number)
                            .ok()
                            .map(|idx| &ents[idx])
                    })
                    .map(|e| e.state.density)
            })
            .flatten();
        let landmines = resolve_landmine_supply(
            &mut hud.feedback.landmine_supply,
            snap.player_state.weapon,
            snap.server_time,
            &snap.entities,
        );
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
        // Vehicle seats with nothing to aim (drivers, enclosed passengers) draw no crosshair.
        if cgame
            .prediction
            .seated_vehicle()
            .is_some_and(|s| !s.seat_can_aim())
        {
            hud.feedback.crosshair_suppressed = true;
        }
        let latest = cgame.interpolator.next_snap().unwrap_or(snap);
        hud.feedback.snapshot_time_ms = latest.server_time;
        hud.feedback.lag_frame_offset_ms = Some(t - latest.server_time);
        apply_hit_and_damage(hud, tracker, snap, predicted, &frame.output.hits, session);
        // `CG_ScanForCrosshairEntity`: the 8192-unit trace against world + dynamic solids runs at
        // ~30 Hz along the rendered camera ray.
        let due = tracker
            .last_target_scan_ms
            .is_none_or(|last| t < last || t - last >= CROSSHAIR_SCAN_INTERVAL_MS);
        if due {
            tracker.last_target_scan_ms = Some(t);
            let view = crosshair_view_from_render(&frame.output.render, predicted);
            let target =
                crosshair_target(hud, snap, view, session, &mut tracker.crosshair_colliders);
            if hud.feedback.crosshair_target != target {
                hud.feedback.crosshair_target = target;
            }
        }
    } else {
        hud.feedback.lag_frame_offset_ms = None;
        hud.feedback.crosshair_target = None;
        hud.feedback.landmine_supply = None;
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
                .map(|(mins, maxs)| {
                    // BSP bounds -> top-left / bottom-right `mapcoords` corners.
                    LocationGrid::new(&MapCoords {
                        mins: glam::Vec2::new(mins.x, maxs.y),
                        maxs: glam::Vec2::new(maxs.x, mins.y),
                    })
                }),
        }
    };
    let feeds = apply_cgame_hud_feeds(hud, &frame.output, &cgame.state, &ctx);
    let level_ups = detect_level_ups(&mut tracker.last_levels, &cgame.state);
    hud.feedback.big_popups.extend(level_ups);

    const INTERRUPTED_PREFIX: &str = "Connection Interrupted";
    if frame.interrupted {
        let banner = match frame.interrupted_remaining_secs {
            Some(rem) if rem.is_finite() => {
                let secs = rem.ceil().max(1.0) as u32;
                format!("{INTERRUPTED_PREFIX}\nWaiting for server... ({secs}s)")
            }
            _ => INTERRUPTED_PREFIX.to_owned(),
        };
        if hud.center_print.as_deref() != Some(banner.as_str()) {
            hud.center_print = Some(banner);
        }
        hud.center_print_ttl = hud.center_print_ttl.max(0.25);
    } else if hud
        .center_print
        .as_deref()
        .is_some_and(|text| text.starts_with(INTERRUPTED_PREFIX))
    {
        hud.center_print = None;
        hud.center_print_ttl = 0.0;
    }
    feeds
}

/// Signature of the HUD values drawn behind the `hud.is_changed()` guards in [`crate::ui::hud`]
/// (and everything else that only changes on game events). Per-frame readouts polled every
/// frame by their consumers — compass yaw, speed, ping, lagometer / level timers and the
/// centre-print TTL — are left out so they don't defeat those guards.
fn hud_signature(
    hud: &HudViewModel,
    tracker: &mut FeedbackTracker,
    out: &etgold_cgame::CGameOutput,
) -> u64 {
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
    // Quantize continuous bar/spread floats so sub-pixel / sub-0.5% jitter doesn't invalidate
    // `hud.is_changed()` guards every frame.
    for v in [hud.stamina, hud.weapon_heat, hud.charge_fraction] {
        let q = if v.is_finite() {
            (v.clamp(0.0, 1.0) * 200.0).round() as u16
        } else {
            0
        };
        q.hash(&mut h);
    }
    (hud.weapon_heat > 0.001).hash(&mut h);
    for v in [hud.spread_px, hud.feedback.aim_spread] {
        let q = if v.is_finite() {
            (v * 4.0).round() as i32
        } else {
            0
        };
        q.hash(&mut h);
    }
    hud.hud_scale.to_bits().hash(&mut h);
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
    hud.center_print.hash(&mut h);
    hud.chat_draft.hash(&mut h);

    let kill_head_ptr = hud.kill_feed.first().map(|k| k.victim.as_ptr() as usize);
    if tracker.last_hud_hash.is_none()
        || !out.kill_feed.is_empty()
        || hud.kill_feed.len() != tracker.last_kill_len
        || kill_head_ptr != tracker.last_kill_head_ptr
    {
        let mut kh = DefaultHasher::new();
        hud.kill_feed.len().hash(&mut kh);
        for k in &hud.kill_feed {
            (&k.attacker, &k.victim, &k.weapon).hash(&mut kh);
        }
        tracker.last_kill_sig = kh.finish();
        tracker.last_kill_len = hud.kill_feed.len();
        tracker.last_kill_head_ptr = kill_head_ptr;
    }
    tracker.last_kill_sig.hash(&mut h);

    let chat_head_ptr = hud.chat_log.first().map(|c| c.message.as_ptr() as usize);
    if tracker.last_hud_hash.is_none()
        || !out.chat.is_empty()
        || hud.chat_log.len() != tracker.last_chat_len
        || chat_head_ptr != tracker.last_chat_head_ptr
    {
        let mut ch = DefaultHasher::new();
        hud.chat_log.len().hash(&mut ch);
        for c in &hud.chat_log {
            discriminant(&c.channel).hash(&mut ch);
            (&c.sender, &c.message).hash(&mut ch);
        }
        tracker.last_chat_sig = ch.finish();
        tracker.last_chat_len = hud.chat_log.len();
        tracker.last_chat_head_ptr = chat_head_ptr;
    }
    tracker.last_chat_sig.hash(&mut h);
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
            &t.vehicle_crew,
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

#[cfg(test)]
mod landmine_cache_tests {
    use etgold_cgame::{ET_GAMEMANAGER, WeaponId};
    use etgold_net::EntityState;

    use super::*;

    fn game_manager(axis: i32, allies: i32) -> EntityState {
        EntityState {
            number: 100,
            e_type: ET_GAMEMANAGER,
            other_entity_num: axis,
            other_entity_num2: allies,
            ..EntityState::default()
        }
    }

    #[test]
    fn landmine_supply_cache_skips_non_landmine_and_reuses_same_snapshot() {
        let mut cache = None;
        let gm1 = [game_manager(7, 4)];
        let gm2 = [game_manager(2, 9)];

        // Non-landmine weapon skips scanning and leaves cache untouched.
        assert_eq!(
            resolve_landmine_supply(&mut cache, WeaponId::Mp40.as_i32(), 1000, &gm1),
            None
        );
        assert_eq!(cache, None);

        // Landmine weapon scans once for server_time=1000 and caches the result.
        let landmine = WeaponId::Landmine.as_i32();
        let expected1 = Some(TeamLandmineSupply { axis: 7, allies: 4 });
        assert_eq!(
            resolve_landmine_supply(&mut cache, landmine, 1000, &gm1),
            expected1
        );
        assert_eq!(cache, Some((1000, expected1)));

        // Same server_time returns cached supply without re-scanning entities.
        assert_eq!(
            resolve_landmine_supply(&mut cache, landmine, 1000, &gm2),
            expected1
        );

        // New server_time invalidates cache and picks up the new counts.
        let expected2 = Some(TeamLandmineSupply { axis: 2, allies: 9 });
        assert_eq!(
            resolve_landmine_supply(&mut cache, landmine, 1050, &gm2),
            expected2
        );
        assert_eq!(cache, Some((1050, expected2)));
    }
}
