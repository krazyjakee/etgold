use std::sync::Arc;

use etgold_net::{EntityState, PlayerState, SNAPFLAG_SERVERCOUNT, Snapshot, TrajectoryType};
use etgold_physics::{ChargeTimes, ClipMap, EntityFlags, PERS_TEAM, PmFlags, PmType};
use glam::{Vec2, Vec3};

use super::intern_arc_str;
use crate::bg_public::{
    EF_FAKEBMODEL, ET_CONSTRUCTIBLE, ET_MISSILE, ET_MOVER, ET_OID_TRIGGER, ET_PLAYER, ET_SPEAKER,
    PW_INVULNERABLE,
};
use crate::classes::Team;
use crate::engine_api::{
    CGameAudioEvent, CGameFrameInput, CGameHitEvent, CGameHudAlert, CGameOutput, CHAN_ITEM,
    CHAN_WEAPON, HitEventKind, HudAlertChannel, SOUND_RANGE_DEFAULT,
};
use crate::events::{EventContext, et_events_base};
use crate::interp::{
    InterpolatedEntity, SOLID_BMODEL, find_entity_by_num_sorted, find_interpolated_by_num_sorted,
};
use crate::predict::{
    MoverPose, PredictionFrame, PredictionState, TriggerVolume, can_touch_triggers,
    net_pm_type_to_physics, trigger_volume_touched,
};
use crate::profile::GameProfile;
use crate::state::loop_sounds::{
    LOCAL_ON_FIRE_DURATION_MS, angles_forward, burning_entity_loop_sounds, crandom,
    entity_is_invulnerable, flamethrower_loop_sounds, held_weapon_loop_sound,
    local_flamethrower_loaded, loop_sound_volume_range, missile_loop_sound, smoke_bomb_loop_sound,
};
use crate::state::model::set_dense_slot;
use crate::state::{CGameRuntime, CGameState};
use crate::weapons::WeaponId;

/// `CG_DrawOIDPrint` fade after the last `CG_ObjectivePrint`.
const OBJECTIVE_PRINT_FADE_MS: i32 = 250;

/// Minimum refresh interval (ms) while standing inside the same objective trigger so the 250 ms
/// HUD fade timer stays refreshed without formatting and pushing an alert every render frame.
const OBJECTIVE_PRINT_REFRESH_MS: i32 = 125;

/// Snapshot, prediction, and trigger state produced by [`CGameRuntime::step_snapshot_and_predict`]
/// for downstream event dispatch, view calculation, and HUD sync.
pub(super) struct SnapshotStepOutput {
    pub(super) time: i32,
    pub(super) frametime_ms: i32,
    pub(super) skipped_snaps: Vec<Arc<Snapshot>>,
    pub(super) interpolated: Vec<InterpolatedEntity>,
    pub(super) interpolated_sorted: bool,
    pub(super) predict_from_next_snap: bool,
    pub(super) frame_correction: Vec3,
    pub(super) frame_mover_step: Option<(MoverPose, MoverPose)>,
    pub(super) this_frame_teleport: bool,
    pub(super) following: bool,
    pub(super) interpolating: bool,
}

/// Deterministic FNV-1a 64-bit hash used to detect objective-name changes without allocating.
#[inline]
fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Walk `CS_TAGCONNECTS` parents from `client_num` to find the root `ET_MOVER` (tank hull)
/// carrying a mounted tank gunner (`EF_MOUNTEDTANK`), falling back to the direct `tagParent`.
fn resolve_tag_mover(
    state: &CGameState,
    entities: &[EntityState],
    sorted: bool,
    client_num: i32,
) -> Option<i32> {
    let mut cur = state.tag_parents.get(&client_num).copied()?;
    let mut best = cur;
    for _ in 0..8 {
        if find_entity_by_num_sorted(entities, cur, sorted).is_some_and(|e| e.e_type == ET_MOVER) {
            best = cur;
        }
        let Some(&next) = state.tag_parents.get(&cur) else {
            break;
        };
        if next == cur {
            break;
        }
        cur = next;
    }
    Some(best)
}

/// `CG_PredictPlayerState` per-frame `cg_pmove` inputs for the snapshot's client `ps`: its
/// skills (`cgs.clientinfo[].skill`), its team's class charge times (only on a playing team;
/// `CS_CHARGETIMES`, or the `CS_SERVERINFO` / default times until it arrives) and the entity it
/// is tagged to (`EF_MOUNTEDTANK`).
#[cfg(test)]
pub(in crate::state) fn sync_prediction_inputs(
    state: &CGameState,
    prediction: &mut PredictionState,
    ps: &PlayerState,
    entities: &[EntityState],
) {
    sync_prediction_inputs_sorted(state, prediction, ps, entities, false);
}

fn sync_prediction_inputs_sorted(
    state: &CGameState,
    prediction: &mut PredictionState,
    ps: &PlayerState,
    entities: &[EntityState],
    sorted: bool,
) {
    let cfg = &mut prediction.pmove_config;
    cfg.game = state.game_profile;
    // Fixed physics comes only from what the server advertises: `CS_MODINFO` `fp`/`fpv`, or
    // `b_fixedphysics`/`b_fixedphysicsfps` in `CS_SERVERINFO` via
    // `PredictionState::apply_serverinfo` (which defaults the rate to 125). It is never forced
    // from the mod profile, because predicting a physics mode the server does not run
    // rubber-bands the player. Mod double-jump is not predicted until its in-air rules are
    // verified against the mod sources (#248); the server's jump corrects the prediction.
    cfg.skills = state
        .players
        .get(&ps.client_num)
        .map_or([0; 7], |info| info.skill_levels.map(i32::from));
    let team = match i32::from(ps.persistant[PERS_TEAM]) {
        1 => Some(0),
        2 => Some(1),
        _ => None,
    };
    if let Some(team) = team {
        let times = state
            .team_charge_times
            .map_or(state.match_info.charge_config, |t| t[team]);
        cfg.charge_times = ChargeTimes {
            soldier: times.soldier_ms,
            medic: times.medic_ms,
            engineer: times.engineer_ms,
            fieldops: times.fieldops_ms,
            covertops: times.covertops_ms,
        };
    }
    prediction.local_tag_parent = state.tag_parents.get(&ps.client_num).copied();
    prediction.local_tag_mover = resolve_tag_mover(state, entities, sorted, ps.client_num);
}

/// The trigger volume of an `ET_OID_TRIGGER` / `ET_CONSTRUCTIBLE` entity
/// (`CG_TouchTriggerPrediction`): its inline model's bounds, or for etpro fake brush models the
/// box packed into `solid`, around the lerped origin.
fn objective_trigger_volume(ent: &InterpolatedEntity, clipmap: &ClipMap) -> Option<TriggerVolume> {
    if ent.e_type != ET_OID_TRIGGER && ent.e_type != ET_CONSTRUCTIBLE {
        return None;
    }
    let es = &ent.state;
    let model_bounds = || {
        usize::try_from(es.modelindex)
            .ok()
            .filter(|&m| m > 0)
            .and_then(|m| clipmap.model_bounds(m))
    };
    let (mins, maxs) = if es.e_flags & EF_FAKEBMODEL != 0 && es.solid != SOLID_BMODEL {
        let x = (es.solid & 255) as f32;
        let zd = ((es.solid >> 8) & 255) as f32;
        let zu = ((es.solid >> 16) & 255) as f32 - 32.0;
        (Vec3::new(-x, -x, -zd), Vec3::new(x, x, zu))
    } else if es.solid == SOLID_BMODEL {
        model_bounds()?
    } else {
        return None;
    };
    Some(TriggerVolume {
        entity_num: ent.number,
        e_type: ent.e_type,
        mins: ent.origin + mins,
        maxs: ent.origin + maxs,
        constructed: ent.e_type == ET_CONSTRUCTIBLE && es.ai_state != 0,
    })
}

/// `(objective_index, name)` for the last objective trigger / constructible the predicted player
/// touches (`CS_OID_TRIGGERS + teamNum`, constructibles `+ otherEntityNum2`), borrowing from
/// [`CGameState`] with zero allocation.
fn objective_near_print<'a>(
    state: &'a CGameState,
    ps: &PlayerState,
    entities: &[InterpolatedEntity],
    clipmap: &ClipMap,
) -> Option<(u8, &'a str)> {
    if !can_touch_triggers(ps) {
        return None;
    }
    let pmins = ps.origin + ps.mins;
    let pmaxs = ps.origin + ps.maxs;
    entities.iter().rev().find_map(|ent| {
        let trigger = objective_trigger_volume(ent, clipmap)?;
        if !trigger_volume_touched(pmins, pmaxs, &trigger) {
            return None;
        }
        let raw_index = if ent.e_type == ET_OID_TRIGGER {
            ent.state.team_num
        } else {
            ent.state.other_entity_num2
        };
        let index = u8::try_from(raw_index).ok()?;
        let name = state.objectives.get(&index)?.name.as_str();
        (!name.is_empty()).then_some((index, name))
    })
}

impl CGameRuntime {
    /// Advance snapshot interpolation, build dynamic entity colliders, run local movement/vehicle
    /// prediction, update viewmodel dynamics, and emit proximity objective / grenade timer hints.
    pub(super) fn step_snapshot_and_predict(
        &mut self,
        clipmap: &ClipMap,
        input: &CGameFrameInput,
        out: &mut CGameOutput,
    ) -> SnapshotStepOutput {
        let time = input.cg_time_ms;

        self.interpolator.advance_time_sub_ms(time, input.sub_ms);
        let skipped_snaps = self.interpolator.take_skipped_snaps();
        self.state.server_time_ms = time;
        let frametime_ms = self.last_frame_time.map_or(0, |t| (time - t).max(0));
        self.last_frame_time = Some(time);
        self.view.settings.fov = input.base_fov_deg;

        // `CG_ReadNextSnapshot`: a server restart cancels transient view kicks.
        if let Some(snap) = self.interpolator.snap() {
            let count = snap.snap_flags & SNAPFLAG_SERVERCOUNT;
            if self.last_server_count.is_some_and(|c| c != count) {
                self.view.on_server_restart();
            }
            self.last_server_count = Some(count);
        }

        // Learn the local client number before building the solid list so the very first
        // predicted frame never collides with the player's own entity.
        if let Some(snap) = self.interpolator.snap() {
            let auth_ps = &snap.player_state;
            let following =
                PmFlags::from_bits_truncate(auth_ps.pm_flags as u32).contains(PmFlags::FOLLOW);
            if self.state.local_client_num == 0 && auth_ps.client_num != 0 && !following {
                self.state.local_client_num = auth_ps.client_num;
            }
        }

        let mut interpolated = std::mem::take(&mut self.latest_entities);
        self.interpolator
            .interpolate_entities_into(&mut interpolated);
        self.interpolator.build_dynamic_colliders_into(
            &interpolated,
            self.state.local_client_num,
            &mut self.dynamic_colliders_scratch,
        );
        self.dynamic_collider_index
            .sync(clipmap, &self.dynamic_colliders_scratch);

        // Predict the local player from `cg.nextSnap` when available and not teleporting
        // (`CG_PredictPlayerState`), cutting an entire snapshot interval (~50 ms) of stale
        // prediction replay debt; following, `cg_nopredict` and intermission interpolate between
        // `cg.snap` and `cg.nextSnap` instead.
        let mut predict_from_next_snap = false;
        if let Some(snap) = self.interpolator.snap() {
            let next_snap = self.interpolator.next_snap();
            let next_teleport = self.interpolator.next_frame_teleport();
            let this_teleport = self.interpolator.this_frame_teleport();
            let snap_ps = &snap.player_state;
            let pm_flags = PmFlags::from_bits_retain(snap_ps.pm_flags as u32);
            let interpolating = pm_flags.contains(PmFlags::FOLLOW)
                || self.prediction.config.demo_playback
                || self.prediction.config.no_predict
                || net_pm_type_to_physics(snap_ps.pm_type) == PmType::Intermission;
            predict_from_next_snap = !interpolating && !next_teleport && !this_teleport;
            let (pred_snap, pred_snap_sorted) = if predict_from_next_snap {
                match next_snap {
                    Some(ns) => (ns, self.interpolator.next_snap_entities_sorted()),
                    None => (snap, self.interpolator.snap_entities_sorted()),
                }
            } else {
                (snap, self.interpolator.snap_entities_sorted())
            };
            let auth_ps = &pred_snap.player_state;
            let next = if next_teleport {
                None
            } else {
                next_snap.map(|n| (&n.player_state, n.server_time))
            };
            sync_prediction_inputs_sorted(
                &self.state,
                &mut self.prediction,
                auth_ps,
                &pred_snap.entities,
                pred_snap_sorted,
            );
            let frame = PredictionFrame {
                physics_time: pred_snap.server_time,
                cg_time: time,
                entities: &pred_snap.entities,
            };
            self.prediction.predict_interpolated_with_rendered_sub_ms(
                auth_ps,
                next,
                &frame,
                &interpolated,
                clipmap,
                &self.dynamic_colliders_scratch,
                input.sub_ms,
                Some(&self.dynamic_collider_index),
            );
            // `PmoveSingle`'s `#ifdef CGAMEDLL` blocks: a forced switch (set MG without prone,
            // scoped rifle unscope, empty satchel detonator) moves `cg.weaponSelect` along so
            // the next usercmd stops asking for the old weapon.
            if let Some(forced) = self.prediction.take_forced_weapon_select() {
                self.weapon_selection.weapon_select = forced.weapon;
                if forced.weapon != WeaponId::Binoculars.as_i32() {
                    self.weapon_selection
                        .release_binoc_zoom(&mut out.console_commands);
                }
                if let Some(firing) = forced.during_firing {
                    self.weapon_selection.weapon_select_during_firing =
                        if firing { time } else { 0 };
                }
            }
        }

        // Reconciliation shift and frame-to-frame mover step from this frame's prediction pass
        // (zero / none without one) for the sub-tick view interpolation below.
        let frame_correction = self.prediction.take_frame_correction();
        let frame_mover_step = self.prediction.take_frame_mover_step();
        let predicted_ps = self.prediction.predicted_player_state();

        // `CG_TouchTriggerPrediction`: next to an objective trigger or an unbuilt
        // constructible the predicted player reads "You are near <objective>"
        // (`CG_ObjectivePrint`). Item pickups are not predicted: vanilla `CG_TouchItem` returns
        // at once and ET:Legacy skips `ET_ITEM` there; neither predicts teleporters.
        // Emit only on trigger entry/change or slow TTL refresh to avoid per-frame allocs.
        if !self.demo_playback
            && let Some((index, name)) =
                objective_near_print(&self.state, predicted_ps, &interpolated, clipmap)
        {
            let name_hash = fnv1a_64(name.as_bytes());
            if self.local_tick_interp.should_emit_near_objective(
                index,
                name_hash,
                time,
                OBJECTIVE_PRINT_REFRESH_MS,
            ) {
                out.alerts.push(CGameHudAlert {
                    channel: HudAlertChannel::ObjectivePrint,
                    message: format!("You are near {name}"),
                    team: None,
                    duration_ms: OBJECTIVE_PRINT_FADE_MS,
                    icon: None,
                });
            }
        } else {
            self.local_tick_interp.clear_near_objective();
        }

        let snap_ps = self
            .interpolator
            .snap()
            .map_or(predicted_ps, |s| &s.player_state);
        let following = self.demo_playback
            || PmFlags::from_bits_truncate(snap_ps.pm_flags as u32).contains(PmFlags::FOLLOW);
        let interpolating = following || self.prediction.config.no_predict;

        // Advance viewmodel bob/sway/recoil/overheat/FOV/crosshair spread.
        // While spectating/following (or playing a demo), local mouse movements belong to the
        // spectator and must not sway the followed player's first-person weapon.
        let look_delta_deg = if following {
            Vec2::ZERO
        } else {
            input.look_delta_deg
        };
        self.viewmodel.update_for_profile(
            predicted_ps,
            input.dt_sec,
            look_delta_deg,
            input.base_fov_deg,
            self.state.game_profile,
        );

        // `CG_AddSoundWeapon`: hand-grenade cooking timer clicks (`gren_timer4..1.wav`) on each
        // 1000 ms countdown crossing of `ps.grenadeTimeLeft` (4 s fuse).
        if !following {
            let gren_left = predicted_ps.grenade_time_left;
            if gren_left > 0 {
                if (self.grenade_last_time % 1000) < (gren_left % 1000) {
                    let sound = match gren_left / 1000 {
                        0 => Some("sound/weapons/grenade/gren_timer1.wav"),
                        1 => Some("sound/weapons/grenade/gren_timer2.wav"),
                        2 => Some("sound/weapons/grenade/gren_timer3.wav"),
                        3 if gren_left > 2999 => Some("sound/weapons/grenade/gren_timer4.wav"),
                        _ => None,
                    };
                    if let Some(path) = sound {
                        out.audio.push(CGameAudioEvent::Global {
                            sound_path: intern_arc_str(&mut self.frame_path_interner, path),
                            volume: 1.0,
                        });
                    }
                }
                self.grenade_last_time = gren_left;
            } else {
                self.grenade_last_time = 0;
            }
        } else {
            self.grenade_last_time = 0;
        }

        let this_frame_teleport = self.interpolator.this_frame_teleport();
        let interpolated_sorted = self.interpolator.snap_entities_sorted();
        SnapshotStepOutput {
            time,
            frametime_ms,
            skipped_snaps,
            interpolated,
            interpolated_sorted,
            predict_from_next_snap,
            frame_correction,
            frame_mover_step,
            this_frame_teleport,
            following,
            interpolating,
        }
    }

    /// Dispatch authoritative + predicted `PlayerState` events, skipped/current snapshot entity
    /// events, looping weapon/mover/tank/missile sounds, triggered landmine alerts, and
    /// `ET_SPEAKER` auto-triggers.
    pub(super) fn dispatch_snapshot_events(
        &mut self,
        step: &SnapshotStepOutput,
        clipmap: &ClipMap,
        out: &mut CGameOutput,
    ) {
        let time = step.time;
        let predicted_ps = self.prediction.predicted_player_state();
        let snap_ps = self
            .interpolator
            .snap()
            .map_or(predicted_ps, |s| &s.player_state);

        // `CG_CheckLocalSounds`: non-ET:Legacy game modules (No Quarter, ETPro, Jaymod, silEnT,
        // N!tmod) confirm enemy/team hits via `ps.persistant[PERS_HITS]` (slot 1) instead of
        // ET:Legacy's `EV_PLAYER_HIT` / `EV_BULLET.modelindex`. No Quarter additionally increments
        // `ps.persistant[PERS_HEADSHOTS]` (slot 6) on headshots.
        if !self.state.game_profile.is_legacy()
            && let Some(snap) = self.interpolator.snap()
        {
            const PERS_HITS: usize = 1;
            const PERS_HEADSHOTS: usize = 6;
            let ps = &snap.player_state;
            let cur = (
                ps.client_num,
                ps.persistant[PERS_HITS],
                ps.persistant[PERS_HEADSHOTS],
            );
            if !step.this_frame_teleport
                && let Some((prev_client, prev_hits, prev_hs)) = self.last_hit_state
                && prev_client == cur.0
                && cur.1 != prev_hits
                && cur.1 != 0
            {
                let kind = if cur.1 < prev_hits {
                    HitEventKind::Team
                } else if self.state.game_profile == GameProfile::NoQuarter && cur.2 > prev_hs {
                    HitEventKind::Head
                } else {
                    HitEventKind::Body
                };
                out.hits.push(CGameHitEvent {
                    attacker_client_num: ps.client_num,
                    kind,
                });
            }
            self.last_hit_state = Some(cur);
        }

        let team_of = |c: i32| {
            self.state
                .players
                .get(&c)
                .map_or(Team::Spectator, |p| p.team)
        };
        let ev_ctx = EventContext {
            sound_table: &self.state.sounds,
            players: &self.state.players,
            server_time_ms: time,
            target_effect: &self.state.target_effect,
            local_client_num: snap_ps.client_num,
            local_team: team_of(snap_ps.client_num),
            own_team: team_of(self.state.local_client_num),
            view_origin: predicted_ps.origin + Vec3::new(0.0, 0.0, predicted_ps.viewheight as f32),
            view_angles: predicted_ps.viewangles,
            view_weapon: snap_ps.weapon,
            view_e_flags: predicted_ps.e_flags,
            view_locked_ent_num: predicted_ps.viewlocked_ent_num,
            view_height: predicted_ps.viewheight as f32,
            tag_parents: &self.state.tag_parents,
            game_assets: self.state.builtin_assets(),
            game_profile: self.state.game_profile,
            weapon_assets: &self.weapon_assets,
            objectives: &self.state.objectives,
            cs_strings: &self.state.cs_strings,
            entities: &step.interpolated,
            clipmap: Some(clipmap),
        };
        // Dispatch server-only playerstate events from skipped snapshots and the active
        // authoritative snapshot(s) before predicted events so high-rate predicted tools like
        // `WP_PLIERS` (50 ms `EV_FIRE_WEAPON`) cannot evict `EV_GENERAL_SOUND(GAMESOUND_WORLD_BUILD)`
        // or `EV_MG42_FIXED` from the 4-slot ring buffer before dispatch.
        for skipped in &step.skipped_snaps {
            self.events
                .dispatch_authoritative_player_events(&skipped.player_state, &ev_ctx, out);
        }
        if let Some(snap) = self.interpolator.snap() {
            self.events
                .dispatch_authoritative_player_events(&snap.player_state, &ev_ctx, out);
        }
        if step.predict_from_next_snap
            && let Some(next_snap) = self.interpolator.next_snap()
        {
            self.events
                .dispatch_authoritative_player_events(&next_snap.player_state, &ev_ctx, out);
        }
        self.events
            .dispatch_player_events(predicted_ps, &ev_ctx, out);
        // Dispatch events from any intermediate snapshots skipped during a multi-snapshot advance
        // so single-snapshot `freeAfterEvent` entities (e.g. grenade/mine explosions) are never
        // missed across frame hitches.
        for skipped in &step.skipped_snaps {
            self.events.begin_entity_frame(skipped.server_time);
            for ent in &skipped.entities {
                let origin =
                    if ent.pos.tr_type == TrajectoryType::Stationary && ent.origin != Vec3::ZERO {
                        ent.origin
                    } else {
                        ent.pos.tr_base
                    };
                self.events
                    .dispatch_entity_events(ent, origin, &ev_ctx, out);
            }
            self.events.end_entity_frame();
        }

        let et_events = et_events_base(self.events.profile());
        // Tank hulls named by mounted-MG `script_mover`s (`density & 4` -> `effect3Time`).
        self.tank_hulls_scratch.clear();
        for e in &step.interpolated {
            if e.e_type == ET_MOVER && e.state.density & 4 != 0 && e.state.effect3_time > 0 {
                self.tank_hulls_scratch.push(e.state.effect3_time);
            }
        }
        self.looping_entities.begin_frame();
        self.frame_flamethrower_firing.clear();
        self.frame_triggered_mines.clear();
        self.state.satchel_charge_origin = None;
        self.events
            .begin_entity_frame(self.interpolator.snap().map_or(time, |s| s.server_time));
        for ent in &step.interpolated {
            self.events
                .dispatch_entity_events(&ent.state, ent.origin, &ev_ctx, out);

            // `CG_Missile` (`cg_ents.c:1248-1254`): track the viewed player's planted satchel
            // via `s1->clientNum == cg.snap->ps.clientNum` so the detonator works both locally
            // and while spectating a Covert Ops.
            if ent.e_type == ET_MISSILE
                && ent.weapon == WeaponId::Satchel.as_i32()
                && ent.state.client_num == snap_ps.client_num
            {
                self.state.satchel_charge_origin = Some(ent.origin);
            }

            // `G_LandmineTriggered` / `CG_Missile`: stepping on an armed landmine sets
            // `es.effect1Time = 2` (no `EV_*` event) and triggers `mine_on.wav` once.
            if ent.e_type == ET_MISSILE
                && ent.weapon == WeaponId::Landmine.as_i32()
                && ent.state.effect1_time == 2
            {
                self.frame_triggered_mines.push(ent.number);
                if !self.triggered_mines.contains(&ent.number) {
                    out.audio.push(CGameAudioEvent::ChannelSound {
                        entity_num: ent.number,
                        channel: CHAN_WEAPON,
                        flags: 0,
                        sound_path: intern_arc_str(
                            &mut self.frame_path_interner,
                            "sound/weapons/landmine/mine_on.wav",
                        ),
                        origin: Some(ent.origin),
                        volume: 1.0,
                        max_distance: SOUND_RANGE_DEFAULT,
                    });
                }
            }

            // Emit spatial looping audio for non-temp entities with `loopSound > 0`
            // (temp-event entities reuse `loopSound` as event metadata, e.g. headshot).
            let (volume, range) = loop_sound_volume_range(ent);
            let server_loop = (ent.e_type < et_events && ent.state.loop_sound > 0)
                .then(|| self.state.game_sound_arc(ent.state.loop_sound))
                .flatten();
            // A moving tank plays its engine loop even before the map script starts it.
            let tank_loop = (ent.e_type == ET_MOVER)
                .then(|| {
                    self.tank_engine.observe(
                        ent.number,
                        self.tank_hulls_scratch.contains(&ent.number),
                        ent.origin,
                        server_loop.as_deref().map(|p| (p, volume)),
                        time,
                    )
                })
                .flatten();
            let loop_entry = if let Some((tank_path, vol)) = tank_loop {
                Some((
                    intern_arc_str(&mut self.frame_path_interner, tank_path),
                    vol,
                ))
            } else {
                server_loop.map(|p| (p, volume))
            };
            if let Some((sound_path, volume)) = loop_entry {
                self.looping_entities.mark(ent.number);
                out.audio.push(CGameAudioEvent::Looping {
                    entity_num: ent.number,
                    sound_path,
                    origin: ent.origin,
                    volume,
                    range,
                });
            }
            // `CG_AddSoundWeapon` (`cg_weapons.c:3064`): `.weap` `readySound` / `firingSound`
            // loops for third-person player entities; stock flamethrower has neither and uses
            // `CG_UpdateFlamethrowerSounds` (`cg_flamethrower.c:1350-1391`).
            if ent.e_type == ET_PLAYER {
                if let Some(sound_path) =
                    held_weapon_loop_sound(&self.weapon_assets, ent.weapon, ent.e_flags)
                {
                    self.looping_entities.mark(ent.number);
                    out.audio.push(CGameAudioEvent::Looping {
                        entity_num: ent.number,
                        sound_path: intern_arc_str(&mut self.frame_path_interner, sound_path),
                        origin: ent.origin,
                        volume: 1.0,
                        range: SOUND_RANGE_DEFAULT,
                    });
                } else if ent.weapon == WeaponId::Flamethrower.as_i32() {
                    self.frame_flame_loops.clear();
                    let firing = EntityFlags::from_bits_truncate(ent.e_flags as u32)
                        .contains(EntityFlags::FIRING);
                    let blow_entry = firing.then(|| {
                        self.flamethrower_blow
                            .entry(ent.number)
                            .or_insert_with(|| (angles_forward(ent.angles), 0.25))
                    });
                    let firing_flame = flamethrower_loop_sounds(
                        ent.weapon,
                        ent.e_flags,
                        ent.origin,
                        ent.angles,
                        None,
                        clipmap,
                        step.frametime_ms,
                        blow_entry,
                        &mut self.frame_flame_loops,
                    );
                    if firing_flame {
                        self.frame_flamethrower_firing.push(ent.number);
                    }
                    for &(sound_path, origin, volume) in &self.frame_flame_loops {
                        self.looping_entities.mark(ent.number);
                        out.audio.push(CGameAudioEvent::Looping {
                            entity_num: ent.number,
                            sound_path: intern_arc_str(&mut self.frame_path_interner, sound_path),
                            origin,
                            volume,
                            range: SOUND_RANGE_DEFAULT,
                        });
                    }
                }
            }
            // `CG_EntOnFire` (`cg_ents.c:288-294`): burning player / corpse crackle & blow loops.
            self.frame_flame_loops.clear();
            burning_entity_loop_sounds(
                ent.e_type,
                ent.state.on_fire_start,
                ent.state.on_fire_end,
                entity_is_invulnerable(ent.state.powerups),
                ent.origin,
                ent.velocity,
                time,
                &mut self.frame_flame_loops,
            );
            for &(sound_path, origin, volume) in &self.frame_flame_loops {
                self.looping_entities.mark(ent.number);
                out.audio.push(CGameAudioEvent::Looping {
                    entity_num: ent.number,
                    sound_path: intern_arc_str(&mut self.frame_path_interner, sound_path),
                    origin,
                    volume,
                    range: SOUND_RANGE_DEFAULT,
                });
            }
            // `CG_Missile` (`cg_ents.c:1280`): `.weap` `missileSound` for airborne projectiles
            // and armed dynamite `spindownSound`.
            if let Some((sound_path, volume)) = missile_loop_sound(&self.weapon_assets, ent, time) {
                self.looping_entities.mark(ent.number);
                out.audio.push(CGameAudioEvent::Looping {
                    entity_num: ent.number,
                    sound_path: intern_arc_str(&mut self.frame_path_interner, sound_path),
                    origin: ent.origin,
                    volume,
                    range: SOUND_RANGE_DEFAULT,
                });
            }
            if let Some((sound_path, volume)) = smoke_bomb_loop_sound(&self.weapon_assets, ent) {
                self.looping_entities.mark(ent.number);
                out.audio.push(CGameAudioEvent::Looping {
                    entity_num: ent.number,
                    sound_path: intern_arc_str(&mut self.frame_path_interner, sound_path),
                    origin: ent.origin,
                    volume,
                    range: SOUND_RANGE_DEFAULT,
                });
            }
            if ent.e_type == ET_MISSILE
                && ent.weapon == WeaponId::Dynamite.as_i32()
                && ent.state.effect1_time != 0
                && let Some(sound_path) = self
                    .weapon_assets
                    .spindown_sound(WeaponId::Dynamite)
                    .filter(|s| !s.is_empty())
            {
                self.looping_entities.mark(ent.number);
                out.audio.push(CGameAudioEvent::Looping {
                    entity_num: ent.number,
                    sound_path: intern_arc_str(&mut self.frame_path_interner, sound_path),
                    origin: ent.origin,
                    volume: 1.0,
                    range: SOUND_RANGE_DEFAULT,
                });
            }
            // `CG_Speaker`: an auto-triggering `ET_SPEAKER` (`clientNum` = random wait) plays
            // its `eventParm` sound on `CHAN_ITEM` every `frame * 100 + clientNum * 100 *
            // crandom()` ms.
            if ent.e_type == ET_SPEAKER && ent.state.client_num != 0 {
                let slot = usize::try_from(ent.number).ok().filter(|&i| i < 1024);
                let due = slot
                    .and_then(|i| self.speaker_next_ms.get(i).copied().flatten())
                    .is_none_or(|next| time >= next);
                if due {
                    if let Some(sound_path) = self.state.game_sound_arc(ent.state.event_parm) {
                        out.audio.push(CGameAudioEvent::ChannelSound {
                            entity_num: ent.number,
                            channel: CHAN_ITEM,
                            flags: 0,
                            sound_path,
                            origin: Some(ent.origin),
                            volume: 1.0,
                            max_distance: SOUND_RANGE_DEFAULT,
                        });
                    }
                    let crandom = crandom(&mut self.speaker_rng);
                    let next = time as f32
                        + ent.state.frame as f32 * 100.0
                        + ent.state.client_num as f32 * 100.0 * crandom;
                    if let Some(i) = slot {
                        set_dense_slot(&mut self.speaker_next_ms, i, Some(next as i32));
                    }
                }
            }
        }
        self.events.end_entity_frame();
        if let Some(revive_ms) = self.events.take_last_revive_time_ms() {
            self.state.last_revive_time_ms = Some(revive_ms);
        }

        // `CG_AddSoundWeapon` + `CG_UpdateFlamethrowerSounds` + `CG_EntOnFire` for the local or
        // followed player (`cg.predictedPlayerEntity` is omitted from the snapshot's entity list).
        if super::predict_view::predicted_entity_visible(predicted_ps, self.state.game_profile)
            && !find_interpolated_by_num_sorted(
                &step.interpolated,
                predicted_ps.client_num,
                step.interpolated_sorted,
            )
            .is_some_and(|e| e.e_type == ET_PLAYER)
        {
            if let Some(sound_path) = held_weapon_loop_sound(
                &self.weapon_assets,
                predicted_ps.weapon,
                predicted_ps.e_flags,
            ) {
                self.looping_entities.mark(predicted_ps.client_num);
                out.audio.push(CGameAudioEvent::Looping {
                    entity_num: predicted_ps.client_num,
                    sound_path: intern_arc_str(&mut self.frame_path_interner, sound_path),
                    origin: predicted_ps.origin,
                    volume: 1.0,
                    range: SOUND_RANGE_DEFAULT,
                });
            } else if predicted_ps.weapon == WeaponId::Flamethrower.as_i32() {
                self.frame_flame_loops.clear();
                let firing = EntityFlags::from_bits_truncate(predicted_ps.e_flags as u32)
                    .contains(EntityFlags::FIRING);
                let blow_entry = firing.then(|| {
                    self.flamethrower_blow
                        .entry(predicted_ps.client_num)
                        .or_insert_with(|| (angles_forward(predicted_ps.viewangles), 0.25))
                });
                let firing_flame = flamethrower_loop_sounds(
                    predicted_ps.weapon,
                    predicted_ps.e_flags,
                    predicted_ps.origin,
                    predicted_ps.viewangles,
                    Some(local_flamethrower_loaded(predicted_ps)),
                    clipmap,
                    step.frametime_ms,
                    blow_entry,
                    &mut self.frame_flame_loops,
                );
                if firing_flame {
                    self.frame_flamethrower_firing.push(predicted_ps.client_num);
                }
                for &(sound_path, origin, volume) in &self.frame_flame_loops {
                    self.looping_entities.mark(predicted_ps.client_num);
                    out.audio.push(CGameAudioEvent::Looping {
                        entity_num: predicted_ps.client_num,
                        sound_path: intern_arc_str(&mut self.frame_path_interner, sound_path),
                        origin,
                        volume,
                        range: SOUND_RANGE_DEFAULT,
                    });
                }
            }
            if predicted_ps.on_fire_start != 0 {
                self.frame_flame_loops.clear();
                burning_entity_loop_sounds(
                    ET_PLAYER,
                    predicted_ps.on_fire_start,
                    predicted_ps
                        .on_fire_start
                        .saturating_add(LOCAL_ON_FIRE_DURATION_MS),
                    predicted_ps.powerups[PW_INVULNERABLE] > time,
                    predicted_ps.origin,
                    predicted_ps.velocity,
                    time,
                    &mut self.frame_flame_loops,
                );
                for &(sound_path, origin, volume) in &self.frame_flame_loops {
                    self.looping_entities.mark(predicted_ps.client_num);
                    out.audio.push(CGameAudioEvent::Looping {
                        entity_num: predicted_ps.client_num,
                        sound_path: intern_arc_str(&mut self.frame_path_interner, sound_path),
                        origin,
                        volume,
                        range: SOUND_RANGE_DEFAULT,
                    });
                }
            }
        }
        if !self.flamethrower_blow.is_empty() {
            self.flamethrower_blow
                .retain(|num, _| self.frame_flamethrower_firing.contains(num));
        }
        self.looping_entities.finish_frame(|stale_entity_num| {
            out.audio.push(CGameAudioEvent::StopEntity {
                entity_num: stale_entity_num,
            });
        });
        std::mem::swap(&mut self.triggered_mines, &mut self.frame_triggered_mines);
    }
}
