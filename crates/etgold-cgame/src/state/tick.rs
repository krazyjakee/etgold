//! Per-frame `cgame` simulation tick ([`CGameRuntime::tick_frame_into`]) and helpers.

use etgold_net::{PlayerState, SNAPFLAG_SERVERCOUNT, TrajectoryType};
use etgold_physics::weapon::{
    WEAPON_TYPE_RIFLE, WEAPON_TYPE_RIFLENADE, WEAPON_TYPE_SCOPED, WEAPON_TYPE_SET,
};
use etgold_physics::{
    ChargeTimes, ClipMap, CompositeWorld, EntityFlags, PERS_TEAM, PW_ADRENALINE, PmFlags, PmType,
    STAT_HEALTH, weapon_has_type,
};
use glam::Vec3;

use super::reducers::set_dense_slot;
use super::{CGameRuntime, CGameState};
use crate::classes::{Team, adrenaline_fov_boost_deg};
use crate::engine_api::{
    CGameAudioEvent, CGameError, CGameFrameInput, CGameHudAlert, CGameOutput, CGameRenderEvent,
    CHAN_ITEM, CHAN_WEAPON, HudAlertChannel, SOUND_RANGE_DEFAULT,
};
use crate::entity_const::{
    ET_CORPSE, ET_FLAMEBARREL, ET_ITEM, ET_MISSILE, ET_MOVER, ET_PLAYER, ET_RAMJET, ET_SPEAKER,
};
use crate::events::{EntityEvent, EventContext, et_events_base};
use crate::interp::{EF_FAKEBMODEL, InterpolatedEntity, SOLID_BMODEL};
use crate::items::{ItemDef, ItemType, item_by_index_for};
use crate::lightstyles::DLIGHT_STYLE_RADIUS;
use crate::predict::{
    ET_CONSTRUCTIBLE, ET_OID_TRIGGER, PredictionFrame, PredictionState, TriggerVolume,
    can_touch_triggers, net_pm_type_to_physics, trigger_volume_touched,
};
use crate::profile::GameProfile;
use crate::view::{ViewHeightEvent, ViewInput};
use crate::weapons::{
    WeaponAssetTable, WeaponId, WeaponSelectContext, WeaponSelection, mortar_crouch_eye_in_water,
    weapon_bank_index,
};

pub(super) fn live_render_view_angles(live_deg: [f32; 3], delta_angles: [i32; 3]) -> Vec3 {
    use etgold_net::{angle2short, short2angle};
    let pitch_short = (i32::from(angle2short(live_deg[0])).wrapping_add(delta_angles[0])) as i16;
    let clamped_pitch = pitch_short.clamp(-16000, 16000);
    let yaw_short = (i32::from(angle2short(live_deg[1])).wrapping_add(delta_angles[1])) as i16;
    let roll_short = (i32::from(angle2short(live_deg[2])).wrapping_add(delta_angles[2])) as i16;
    Vec3::new(
        short2angle(clamped_pitch),
        short2angle(yaw_short),
        short2angle(roll_short),
    )
}

/// Walk `CS_TAGCONNECTS` parents from `client_num` to find the root `ET_MOVER` (tank hull)
/// carrying a mounted tank gunner (`EF_MOUNTEDTANK`), falling back to the direct `tagParent`.
fn resolve_tag_mover(
    state: &CGameState,
    entities: &[etgold_net::EntityState],
    client_num: i32,
) -> Option<i32> {
    let mut cur = state.tag_parents.get(&client_num).copied()?;
    let mut best = cur;
    for _ in 0..8 {
        if entities
            .iter()
            .any(|e| e.number == cur && e.e_type == ET_MOVER)
        {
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
pub(super) fn sync_prediction_inputs(
    state: &CGameState,
    prediction: &mut PredictionState,
    ps: &PlayerState,
    entities: &[etgold_net::EntityState],
) {
    let cfg = &mut prediction.pmove_config;
    cfg.game = state.game_profile;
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
    prediction.local_tag_mover = resolve_tag_mover(state, entities, ps.client_num);
}

/// Loop slot of the listener's underwater ambience (`ENTITYNUM_NONE`: no real entity).
const UNDERWATER_LOOP_ENTITY: i32 = 1023;

/// `CG_AddSoundWeapon` (`cg_weapons.c:3064`): `.weap` `firingSound` while `EF_FIRING`, else
/// `readySound` for a living player holding `weapon_id`.
pub(super) fn held_weapon_loop_sound(
    weapon_assets: &WeaponAssetTable,
    weapon_id: i32,
    e_flags: i32,
) -> Option<&str> {
    let flags = EntityFlags::from_bits_truncate(e_flags as u32);
    if flags.contains(EntityFlags::DEAD) {
        return None;
    }
    let weapon = WeaponId::from_i32(weapon_id)?;
    if flags.contains(EntityFlags::FIRING)
        && let Some(firing) = weapon_assets.firing_sound(weapon).filter(|s| !s.is_empty())
    {
        return Some(firing);
    }
    weapon_assets.ready_sound(weapon).filter(|s| !s.is_empty())
}

/// `CG_Missile` (`cg_ents.c:1280`): `.weap` `missileSound` for an airborne projectile, applying
/// the rifle-grenade flight-time gate (`effect1Time == 0 && flytime > 300 ms`).
pub(super) fn missile_loop_sound<'a>(
    weapon_assets: &'a WeaponAssetTable,
    ent: &InterpolatedEntity,
    time: i32,
) -> Option<(&'a str, f32)> {
    if !matches!(ent.e_type, ET_MISSILE | ET_FLAMEBARREL | ET_RAMJET) {
        return None;
    }
    let weapon = WeaponId::from_i32(ent.weapon)?;
    let sound = weapon_assets
        .missile_sound(weapon)
        .filter(|s| !s.is_empty())?;
    if weapon_has_type(ent.weapon, WEAPON_TYPE_RIFLENADE) {
        if ent.state.effect1_time != 0 {
            return None;
        }
        let flytime = time.wrapping_sub(ent.state.pos.tr_time);
        if flytime <= 300 {
            return None;
        }
        let volume = if flytime > 375 {
            1.0
        } else {
            ((flytime - 300) as f32 / 75.0).clamp(0.05, 1.0)
        };
        Some((sound, volume))
    } else {
        Some((sound, 1.0))
    }
}

/// `CG_EntityEffects` loop sound volume / range: speakers (`trap_S_AddRealLoopingSound` with
/// `dmgFlags` range, else `DEFAULT_SPEAKER_RANGE`), movers and brush models use `onFireStart`
/// as the volume, everything else `DEFAULT_SPEAKER_VOLUME` (255). An unset `onFireStart` plays
/// at full volume.
fn loop_sound_volume_range(ent: &InterpolatedEntity) -> (f32, f32) {
    let es = &ent.state;
    let custom_volume =
        ent.e_type == ET_SPEAKER || ent.e_type == ET_MOVER || es.solid == SOLID_BMODEL;
    let volume = if custom_volume && es.on_fire_start > 0 {
        (es.on_fire_start as f32 / 255.0).min(1.0)
    } else {
        1.0
    };
    let range = if ent.e_type == ET_SPEAKER && es.dmg_flags > 0 {
        es.dmg_flags as f32
    } else {
        crate::engine_api::SOUND_RANGE_DEFAULT
    };
    (volume, range)
}

/// `crandom()`: uniform `-1.0..1.0` (xorshift32).
fn crandom(state: &mut u32) -> f32 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    *state = x;
    (x >> 8) as f32 / (1u32 << 23) as f32 - 1.0
}

/// `GIB_HEALTH`: at or below it the body is gone.
const GIB_HEALTH: i16 = -175;

/// Whether `BG_PlayerStateToEntityState` makes the playerstate client an `ET_PLAYER` (drawn by
/// `CG_AddCEntity(&cg.predictedPlayerEntity)`) rather than `ET_INVISIBLE`: not for
/// intermission, spectators (including limbo without anyone to follow), gibbed bodies, and on
/// ET:Legacy noclip.
pub(super) fn predicted_entity_visible(ps: &PlayerState, game: GameProfile) -> bool {
    let pm_type = net_pm_type_to_physics(ps.pm_type);
    !(matches!(pm_type, PmType::Intermission | PmType::Spectator)
        || (game.is_legacy() && pm_type == PmType::Noclip)
        || ps.stats[STAT_HEALTH] <= GIB_HEALTH)
}

/// `CG_DrawOIDPrint` fade after the last `CG_ObjectivePrint`.
const OBJECTIVE_PRINT_FADE_MS: i32 = 250;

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

/// "You are near <objective>" for the last objective trigger / constructible the predicted
/// player touches (`CS_OID_TRIGGERS + teamNum`, constructibles `+ otherEntityNum2`).
fn objective_near_print(
    state: &CGameState,
    ps: &PlayerState,
    entities: &[InterpolatedEntity],
    clipmap: &ClipMap,
) -> Option<String> {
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
        let index = if ent.e_type == ET_OID_TRIGGER {
            ent.state.team_num
        } else {
            ent.state.other_entity_num2
        };
        let name = &state.objectives.get(&u8::try_from(index).ok()?)?.name;
        (!name.is_empty()).then(|| format!("You are near {name}"))
    })
}

impl CGameRuntime {
    /// Execute a single `cgame` frame directly against a [`ClipMap`] without needing a trait
    /// object wrapper (ergonomic helper for `etgold-client` ECS systems and tests).
    pub fn tick_frame(
        &mut self,
        clipmap: &ClipMap,
        input: CGameFrameInput,
    ) -> Result<CGameOutput, CGameError> {
        let mut out = CGameOutput::new();
        self.tick_frame_into(clipmap, input, &mut out)?;
        Ok(out)
    }

    /// Execute a single `cgame` frame writing directly into a caller-supplied [`CGameOutput`]
    /// buffer (cleared at entry to retain heap allocations across frames).
    #[allow(clippy::too_many_lines)]
    pub fn tick_frame_into(
        &mut self,
        clipmap: &ClipMap,
        input: CGameFrameInput,
        out: &mut CGameOutput,
    ) -> Result<(), CGameError> {
        out.clear();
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
        let skip_client = self
            .interpolator
            .snap()
            .map_or(self.state.local_client_num, |s| s.player_state.client_num);
        self.interpolator.build_dynamic_colliders_into(
            &interpolated,
            skip_client,
            &mut self.dynamic_colliders_scratch,
        );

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
            let pred_snap = if predict_from_next_snap {
                next_snap.unwrap_or(snap)
            } else {
                snap
            };
            let auth_ps = &pred_snap.player_state;
            let next = if next_teleport {
                None
            } else {
                next_snap.map(|n| (&n.player_state, n.server_time))
            };
            sync_prediction_inputs(
                &self.state,
                &mut self.prediction,
                auth_ps,
                &pred_snap.entities,
            );
            let frame = PredictionFrame {
                physics_time: pred_snap.server_time,
                cg_time: time,
                entities: &pred_snap.entities,
            };
            self.prediction.predict_interpolated_with_rendered(
                auth_ps,
                next,
                &frame,
                &interpolated,
                clipmap,
                &self.dynamic_colliders_scratch,
            );
            // `PmoveSingle`'s `#ifdef CGAMEDLL` blocks: a forced switch (set MG without prone,
            // scoped rifle unscope, empty satchel detonator) moves `cg.weaponSelect` along so
            // the next usercmd stops asking for the old weapon.
            if let Some(forced) = self.prediction.take_forced_weapon_select() {
                self.weapon_selection.weapon_select = forced.weapon;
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
        if !self.demo_playback
            && let Some(message) =
                objective_near_print(&self.state, predicted_ps, &interpolated, clipmap)
        {
            out.alerts.push(CGameHudAlert {
                channel: HudAlertChannel::ObjectivePrint,
                message,
                team: None,
                duration_ms: OBJECTIVE_PRINT_FADE_MS,
                icon: None,
            });
        }

        let snap_ps = self
            .interpolator
            .snap()
            .map_or(predicted_ps, |s| &s.player_state);
        let following = self.demo_playback
            || PmFlags::from_bits_truncate(snap_ps.pm_flags as u32).contains(PmFlags::FOLLOW);

        // Advance viewmodel bob/sway/recoil/overheat/FOV/crosshair spread.
        self.viewmodel.update(
            predicted_ps,
            input.dt_sec,
            input.look_delta_deg,
            input.base_fov_deg,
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
                            sound_path: path.to_owned(),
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

        // Dispatch entity & local player events, and emit entity render sync commands.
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
            legacy_game_sounds: self.state.game_profile.is_legacy(),
            game_profile: self.state.game_profile,
            weapon_assets: &self.weapon_assets,
            objectives: &self.state.objectives,
            cs_strings: &self.state.cs_strings,
            entities: &interpolated,
            clipmap: Some(clipmap),
        };
        // Dispatch server-only playerstate events from skipped snapshots and the active
        // authoritative snapshot(s) before predicted events so high-rate predicted tools like
        // `WP_PLIERS` (50 ms `EV_FIRE_WEAPON`) cannot evict `EV_GENERAL_SOUND(GAMESOUND_WORLD_BUILD)`
        // or `EV_MG42_FIXED` from the 4-slot ring buffer before dispatch.
        for skipped in &skipped_snaps {
            self.events
                .dispatch_authoritative_player_events(&skipped.player_state, &ev_ctx, out);
        }
        if let Some(snap) = self.interpolator.snap() {
            self.events
                .dispatch_authoritative_player_events(&snap.player_state, &ev_ctx, out);
        }
        if predict_from_next_snap && let Some(next_snap) = self.interpolator.next_snap() {
            self.events
                .dispatch_authoritative_player_events(&next_snap.player_state, &ev_ctx, out);
        }
        self.events
            .dispatch_player_events(predicted_ps, &ev_ctx, out);
        // Dispatch events from any intermediate snapshots skipped during a multi-snapshot advance
        // so single-snapshot `freeAfterEvent` entities (e.g. grenade/mine explosions) are never
        // missed across frame hitches.
        for skipped in &skipped_snaps {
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
        self.frame_looping.clear();
        self.frame_triggered_mines.clear();
        self.state.satchel_charge_origin = None;
        self.events
            .begin_entity_frame(self.interpolator.snap().map_or(time, |s| s.server_time));
        for ent in &interpolated {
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
                self.frame_triggered_mines.insert(ent.number);
                if !self.triggered_mines.contains(ent.number) {
                    out.audio.push(CGameAudioEvent::ChannelSound {
                        entity_num: ent.number,
                        channel: CHAN_WEAPON,
                        flags: 0,
                        sound_path: "sound/weapons/landmine/mine_on.wav".to_owned(),
                        origin: Some(ent.origin),
                        volume: 1.0,
                        max_distance: crate::engine_api::SOUND_RANGE_DEFAULT,
                    });
                }
            }

            // Emit spatial looping audio for non-temp entities with `loopSound > 0`
            // (temp-event entities reuse `loopSound` as event metadata, e.g. headshot).
            if ent.e_type < et_events
                && ent.state.loop_sound > 0
                && let Some(sound_path) = self.state.game_sound(ent.state.loop_sound)
            {
                self.frame_looping.insert(ent.number);
                let (volume, range) = loop_sound_volume_range(ent);
                out.audio.push(CGameAudioEvent::Looping {
                    entity_num: ent.number,
                    sound_path: sound_path.to_owned(),
                    origin: ent.origin,
                    volume,
                    range,
                });
            }
            // `CG_AddSoundWeapon` (`cg_weapons.c:3064`): `.weap` `readySound` / `firingSound`
            // loops for third-person player entities.
            if ent.e_type == ET_PLAYER
                && let Some(sound_path) =
                    held_weapon_loop_sound(&self.weapon_assets, ent.weapon, ent.e_flags)
            {
                self.frame_looping.insert(ent.number);
                out.audio.push(CGameAudioEvent::Looping {
                    entity_num: ent.number,
                    sound_path: sound_path.to_owned(),
                    origin: ent.origin,
                    volume: 1.0,
                    range: SOUND_RANGE_DEFAULT,
                });
            }
            // `CG_Missile` (`cg_ents.c:1280`): `.weap` `missileSound` for airborne projectiles
            // and armed dynamite `spindownSound`.
            if let Some((sound_path, volume)) = missile_loop_sound(&self.weapon_assets, ent, time) {
                self.frame_looping.insert(ent.number);
                out.audio.push(CGameAudioEvent::Looping {
                    entity_num: ent.number,
                    sound_path: sound_path.to_owned(),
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
                self.frame_looping.insert(ent.number);
                out.audio.push(CGameAudioEvent::Looping {
                    entity_num: ent.number,
                    sound_path: sound_path.to_owned(),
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
                    if let Some(sound_path) = self.state.game_sound(ent.state.event_parm) {
                        out.audio.push(CGameAudioEvent::ChannelSound {
                            entity_num: ent.number,
                            channel: CHAN_ITEM,
                            flags: 0,
                            sound_path: sound_path.to_owned(),
                            origin: Some(ent.origin),
                            volume: 1.0,
                            max_distance: crate::engine_api::SOUND_RANGE_DEFAULT,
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
        // `CG_AddSoundWeapon` for the local or followed player (`cg.predictedPlayerEntity` is
        // omitted from the snapshot's entity list).
        if predicted_entity_visible(predicted_ps, self.state.game_profile)
            && !interpolated
                .iter()
                .any(|e| e.number == predicted_ps.client_num && e.e_type == ET_PLAYER)
            && let Some(sound_path) = held_weapon_loop_sound(
                &self.weapon_assets,
                predicted_ps.weapon,
                predicted_ps.e_flags,
            )
        {
            self.frame_looping.insert(predicted_ps.client_num);
            out.audio.push(CGameAudioEvent::Looping {
                entity_num: predicted_ps.client_num,
                sound_path: sound_path.to_owned(),
                origin: predicted_ps.origin,
                volume: 1.0,
                range: SOUND_RANGE_DEFAULT,
            });
        }
        for (word_idx, (&prev_word, &curr_word)) in self
            .active_looping_entities
            .0
            .iter()
            .zip(&self.frame_looping.0)
            .enumerate()
        {
            let mut stopped = prev_word & !curr_word;
            while stopped != 0 {
                let bit = stopped.trailing_zeros() as usize;
                stopped &= stopped - 1;
                out.audio.push(CGameAudioEvent::StopEntity {
                    entity_num: (word_idx * 64 + bit) as i32,
                });
            }
        }
        self.active_looping_entities = self.frame_looping;
        self.frame_looping.clear();
        self.triggered_mines = self.frame_triggered_mines;
        self.frame_triggered_mines.clear();

        // `CG_Trace` / `CG_PointContents` see the solid entities too (doors, tanks, moving
        // water), not just the static world.
        let view_world = CompositeWorld {
            clipmap,
            entities: &self.dynamic_colliders_scratch,
        };
        self.crouch_eye_in_water = mortar_crouch_eye_in_water(snap_ps, &view_world);

        // Weapon selection bookkeeping and event-driven auto-switching.
        let ctx = WeaponSelectContext {
            ps: predicted_ps,
            snap_ps,
            time,
            silenced_side_arm: self.prediction.silenced_side_arm(),
            zoomed_binoc: self.view.zoomed_binoc,
            water_level: self.prediction.predicted_pmove_state().water_level,
            pronedelay: self.prediction.pmove_config.pronedelay,
            crouch_eye_in_water: self.crouch_eye_in_water,
        };
        self.weapon_selection
            .update(&ctx, &mut out.console_commands);
        // `CG_EntityEvent` for the predicted client: stair step / landing eye smoothing (steps
        // are not smoothed while the playerstate is interpolated).
        let interpolating = following || self.prediction.config.no_predict;
        let legacy_items = self.state.game_profile.is_legacy();
        let mut step_event_total = 0i32;
        let mut step_event_count = 0i32;
        for rec in self.events.drain_player_event_records() {
            let (event, parm) = (rec.event, rec.parm);
            if let Some(view_event) = event.view_height_event() {
                match view_event {
                    ViewHeightEvent::Step(step) => {
                        step_event_total += step;
                        step_event_count += 1;
                    }
                    ViewHeightEvent::Land(change) => {
                        self.view.on_land(change as f32, time, input.sub_ms);
                    }
                }
            }
            // `cg_event.c:2433`: nonzero `eventParm` on `EV_FIRE_WEAPON(B)` only stops artillery
            // sfx and must not trigger local recoil or update `last_fired_weapon`.
            if matches!(event, EntityEvent::FireWeapon | EntityEvent::FireWeaponB) && parm != 0 {
                continue;
            }
            // `CG_FireWeapon` for the playerstate client: kick the first-person weapon.
            match event {
                EntityEvent::FireWeapon
                | EntityEvent::FireWeaponB
                | EntityEvent::FireWeaponLastShot
                | EntityEvent::Mg42Fire
                | EntityEvent::MountedMg42Fire
                | EntityEvent::FireWeaponAaGun => self.viewmodel.on_fire(),
                _ => {}
            }
            if !following {
                let mounted = EntityFlags::from_bits_truncate(rec.e_flags as u32).intersects(
                    EntityFlags::MG42_ACTIVE | EntityFlags::AAGUN_ACTIVE | EntityFlags::MOUNTEDTANK,
                ) || matches!(
                    event,
                    EntityEvent::Mg42Fire
                        | EntityEvent::MountedMg42Fire
                        | EntityEvent::FireWeaponAaGun
                );
                if !mounted {
                    self.weapon_selection.on_player_event(
                        &ctx,
                        event,
                        rec.weapon,
                        &mut out.console_commands,
                    );
                }
                handle_pickup_autoswitch(
                    self.auto_switch,
                    self.prev_weapons,
                    &mut self.weapon_selection,
                    &ctx,
                    event,
                    // #235: `bg_itemlist` order differs between `etmain` and ET:Legacy.
                    item_by_index_for(parm, legacy_items),
                );
            }
        }
        self.prev_weapons = predicted_ps.weapons;

        // View reactions: `EV_SHAKE` and damage kicks.
        for (origin, radius) in self.events.drain_shakes() {
            self.view
                .on_shake_event(snap_ps.origin, origin, radius, time);
        }
        self.view
            .check_damage(predicted_ps, predicted_ps.viewangles, time);
        let this_frame_teleport = self.interpolator.this_frame_teleport();
        if self.interpolator.snap().is_some() {
            self.view
                .check_viewheight_sub(predicted_ps, time, input.sub_ms, this_frame_teleport);
        }

        // Smooth upward stair / slope steps (`EV_STEP_*`) using the exact predicted vertical rise
        // rather than the coarse 4/8/12/16 event buckets, and pass the absorbed delta to
        // `LocalTickInterp` so sub-tick blending never fights `CG_StepOffset`.
        let step_absorbed = if step_event_total > 0 && !interpolating && !this_frame_teleport {
            let step_amount = if let Some((prev_origin, prev_cmd_time)) = self
                .local_tick_interp
                .pre_step_origin(predicted_ps, frame_correction, frame_mover_step)
            {
                if predicted_ps.command_time > prev_cmd_time {
                    let actual_dz = predicted_ps.origin.z - prev_origin.z;
                    let max_step = step_event_total as f32 + 3.0 * step_event_count as f32;
                    actual_dz.clamp(0.0, max_step)
                } else {
                    // Retroactive server event without a new local tick: any Z discrepancy is
                    // already being smoothed by `cg_errordecay`.
                    0.0
                }
            } else {
                step_event_total as f32
            };
            self.view
                .on_step(step_amount, time, input.sub_ms, interpolating)
        } else {
            0.0
        };

        // `CG_CalcViewValues`: camera pose, FOV, zoom and mouse sensitivity.
        let viewlock_target = (predicted_ps.viewlocked != 0)
            .then(|| {
                interpolated
                    .iter()
                    .find(|e| e.number == predicted_ps.viewlocked_ent_num)
                    .map(|e| e.origin)
            })
            .flatten();
        let view_origin = if !interpolating && input.tick_interval_ms > 1 {
            self.local_tick_interp.sample(
                predicted_ps,
                time,
                input.sub_ms,
                input.tick_interval_ms,
                frame_correction,
                frame_mover_step,
                step_absorbed,
            ) + self.prediction.decayed_error_offset(time)
        } else {
            if !interpolating {
                self.local_tick_interp.record_unsampled(predicted_ps);
            } else {
                self.local_tick_interp.reset();
            }
            self.prediction.smoothed_origin(time)
        };
        self.latest_view_base_origin = view_origin;
        // Prediction diagnostics: per-frame view trace
        // (`RUST_LOG=etgold_cgame::predtrace=trace`; `cg_showmiss` is printed by the client).
        if tracing::enabled!(target: "etgold_cgame::predtrace", tracing::Level::TRACE) {
            let err = self.prediction.decayed_error_offset(time);
            tracing::trace!(
                target: "etgold_cgame::predtrace",
                "t={time} sub={:.3} cmd={} snap={} raw={:.3},{:.3},{:.3} view={:.3},{:.3},{:.3} \
                 vel={:.1},{:.1} err={:.3} corr={:.3} pred={} back={} mismatch={} interp={}",
                input.sub_ms,
                predicted_ps.command_time,
                self.interpolator.snap().map_or(0, |s| s.server_time),
                predicted_ps.origin.x,
                predicted_ps.origin.y,
                predicted_ps.origin.z,
                view_origin.x,
                view_origin.y,
                view_origin.z,
                predicted_ps.velocity.x,
                predicted_ps.velocity.y,
                err.length(),
                frame_correction.length(),
                self.prediction.stats.num_predicted,
                self.prediction.stats.num_played_back,
                self.prediction.stats.last_mismatch,
                interpolating,
            );
        }
        let free_look = allow_free_look(interpolating, predicted_ps);
        let mut live_ps_storage;
        let view_ps = if free_look && let Some(live_angles) = input.live_view_angles_deg {
            live_ps_storage = predicted_ps.clone();
            live_ps_storage.viewangles =
                live_render_view_angles(live_angles, predicted_ps.delta_angles);
            &live_ps_storage
        } else {
            predicted_ps
        };
        let view_input = ViewInput {
            ps: view_ps,
            snap_ps,
            time,
            sub_ms: input.sub_ms,
            frametime_ms,
            origin: view_origin,
            weapon_select: self.weapon_selection.weapon_select,
            demo_playback: self.demo_playback,
            viewlock_target,
        };
        let view = self.view.calc_view(&view_input, Some(&view_world));
        // `CG_UnderwaterSounds`: `underwater.wav` loops at the listener while the view is
        // submerged.
        if view.underwater {
            out.audio.push(CGameAudioEvent::Looping {
                entity_num: UNDERWATER_LOOP_ENTITY,
                sound_path: "sound/player/underwater.wav".to_owned(),
                origin: view.origin,
                volume: 1.0,
                range: crate::engine_api::SOUND_RANGE_DEFAULT,
            });
        } else if self.underwater_loop {
            out.audio.push(CGameAudioEvent::StopEntity {
                entity_num: UNDERWATER_LOOP_ENTITY,
            });
        }
        self.underwater_loop = view.underwater;

        // Medic adrenaline FOV boost on top of the un-zoomed view.
        let (mut fov_x, mut fov_y) = (view.fov_x, view.fov_y);
        let adrenaline_boost = adrenaline_fov_boost_deg(
            predicted_ps.powerups[PW_ADRENALINE],
            self.state.server_time_ms,
        );
        if !view.scoped && !view.binoculars && adrenaline_boost != 0.0 {
            fov_x += adrenaline_boost;
            let aspect = self.view.settings.viewport_width / self.view.settings.viewport_height;
            fov_y = 2.0
                * ((fov_x * 0.5).to_radians().tan() / aspect)
                    .atan()
                    .to_degrees();
        }

        out.render.reserve(interpolated.len() + 3);
        out.render.push(CGameRenderEvent::CameraUpdate {
            origin: view.origin,
            angles_deg: view.angles,
            fov_x_deg: fov_x,
            fov_y_deg: fov_y,
            leanf: predicted_ps.leanf,
            scoped: view.scoped,
            binoculars: view.binoculars,
            zoom_sensitivity: view.zoom_sensitivity,
            third_person: view.third_person,
        });

        if !view.third_person {
            let emitted_weapon = WeaponId::from_i32(predicted_ps.weapon).unwrap_or(WeaponId::None);
            let model_path = if emitted_weapon == WeaponId::None {
                String::new()
            } else {
                emitted_weapon.def().viewmodel_path.to_owned()
            };
            out.render.push(CGameRenderEvent::ViewModelUpdate {
                weapon: emitted_weapon,
                model_path,
                offset: self.viewmodel.total_offset(),
                angles_deg: self.viewmodel.total_angles_deg(),
                crosshair_spread: self.viewmodel.crosshair_spread_radius,
            });
        } else if predicted_entity_visible(predicted_ps, self.state.game_profile) {
            // The playerstate client has no snapshot entity (`BG_PlayerStateToEntityState`):
            // derive it so third-person, death and follow cameras show the body.
            out.render.push(CGameRenderEvent::EntitySync {
                entity_num: predicted_ps.client_num,
                origin: predicted_ps.origin,
                angles_deg: Vec3::new(0.0, predicted_ps.viewangles.y, 0.0),
                inline_model: None,
                model_path: None,
                weapon: WeaponId::from_i32(predicted_ps.weapon),
                e_type: ET_PLAYER,
            });
        }
        for ent in &interpolated {
            let needs_model_path = ent.model_index > 0
                && ent.inline_model_index.is_none()
                && ent.e_type < et_events
                && !matches!(ent.e_type, ET_PLAYER | ET_ITEM | ET_CORPSE);
            let model_path = if needs_model_path {
                self.state
                    .model_path(ent.model_index as usize)
                    .map(str::to_owned)
            } else {
                None
            };
            out.render.push(CGameRenderEvent::EntitySync {
                entity_num: ent.number,
                origin: ent.origin,
                angles_deg: ent.angles,
                inline_model: ent.inline_model_index,
                model_path,
                weapon: WeaponId::from_i32(ent.weapon),
                e_type: ent.e_type,
            });
        }

        // `CG_EntityEffects` light styles (`CS_DLIGHTS`) and `CG_DrawFlashFade` (`CS_SCREENFADE`).
        if self.light_styles_revision != Some(self.state.dlight_revision) {
            self.light_styles.setup(&self.state.dlight_styles, time);
            self.light_styles_revision = Some(self.state.dlight_revision);
        }
        for ent in &interpolated {
            let constant_light = ent.state.constant_light;
            if constant_light == 0 {
                continue;
            }
            let Some(light) = self.light_styles.light(ent.number, constant_light, time) else {
                continue;
            };
            out.render.push(CGameRenderEvent::ScriptedLight {
                entity_num: ent.number,
                origin: ent.origin,
                color: light.color,
                intensity: light.intensity,
                radius: DLIGHT_STYLE_RADIUS,
            });
            if let Some(sound_path) = light.sound.and_then(|i| self.state.game_sound(i)) {
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: sound_path.to_owned(),
                    origin: ent.origin,
                    entity_num: Some(ent.number),
                    volume: 1.0,
                    max_distance: 1250.0,
                });
            }
        }
        let elapsed_ms = (input.dt_sec * 1000.0).round() as i32;
        let alpha = self
            .screen_fade
            .update(&self.state.screen_fade, time, elapsed_ms);
        out.render.push(CGameRenderEvent::ScreenFade { alpha });

        if !out.kill_feed.is_empty() {
            self.state.record_kill_feed(&out.kill_feed);
        }

        self.latest_entities = interpolated;
        Ok(())
    }
}

/// Returns `true` when intermediate render frames may bypass `predicted_ps.viewangles` with
/// live mouse look (disabled when prone, deployed on a mortar or bipod MG, in limbo,
/// viewlocked, player-locked, mounted, or outside normal/noclip/spectator movement).
#[must_use]
pub(super) fn allow_free_look(interpolating: bool, predicted_ps: &PlayerState) -> bool {
    let pm_type = net_pm_type_to_physics(predicted_ps.pm_type);
    let pm_flags = PmFlags::from_bits_truncate(predicted_ps.pm_flags as u32);
    let eflags = EntityFlags::from_bits_truncate(predicted_ps.e_flags as u32);
    !interpolating
        && predicted_ps.viewlocked == 0
        && !pm_flags.intersects(PmFlags::TIME_LOCKPLAYER | PmFlags::LIMBO)
        && !eflags.intersects(
            EntityFlags::MG42_ACTIVE
                | EntityFlags::AAGUN_ACTIVE
                | EntityFlags::MOUNTEDTANK
                | EntityFlags::PRONE,
        )
        && !weapon_has_type(predicted_ps.weapon, WEAPON_TYPE_SET)
        && matches!(pm_type, PmType::Normal | PmType::Noclip | PmType::Spectator)
}

/// `weaponstate_t::WEAPON_FIRING` / `WEAPON_RELOADING`.
const WEAPON_FIRING: i32 = 7;
pub(super) const WEAPON_RELOADING: i32 = 9;

/// Evaluates `CG_ItemPickup` (`cg_event.c`): handles unconditional `selectedWeaponDropped`
/// replacement even when `cg_autoswitch == 0`, then `cg_autoswitch` (`1` = Always, `2` = If new,
/// `3` = If better by weapon-bank order, `4` = New or better) for `IT_WEAPON` pickups only.
pub(super) fn handle_pickup_autoswitch(
    auto_switch: i32,
    prev_weapons: [i32; 2],
    weapon_selection: &mut WeaponSelection,
    ctx: &WeaponSelectContext<'_>,
    event: EntityEvent,
    item: Option<&ItemDef>,
) {
    if !matches!(
        event,
        EntityEvent::ItemPickup | EntityEvent::ItemPickupQuiet | EntityEvent::GlobalItemPickup
    ) {
        return;
    }
    // Do not auto-switch while dead (`PM_DEAD = 3`) or frozen (`PM_FREEZE = 4`).
    if matches!(ctx.snap_ps.pm_type, 3 | 4) {
        return;
    }
    let Some(item) = item else {
        return;
    };
    if item.item_type != ItemType::Weapon {
        return;
    }
    let picked = item.weapon;
    let picked_id = picked.as_i32();
    let owns_in = |mask: [i32; 2], id: i32| {
        (0..64).contains(&id) && (mask[(id >> 5) as usize] & (1 << (id & 31))) != 0
    };

    let mut selected_weapon_dropped = false;
    // We just dropped the currently selected weapon
    // (`!COM_BitCheck(cg.snap->ps.weapons, cg.weaponSelect)`).
    if weapon_selection.weapon_select != 0
        && !owns_in(ctx.snap_ps.weapons, weapon_selection.weapon_select)
    {
        let firing = ctx.snap_ps.weaponstate == WEAPON_FIRING;
        weapon_selection.weapon_select = 0;
        weapon_selection.weapon_select_during_firing = if firing { ctx.time } else { 0 };
        selected_weapon_dropped = true;
    }

    let select_picked = |sel: &mut WeaponSelection| {
        sel.weapon_select_time = ctx.time;
        sel.weapon_select = picked_id;
        sel.weapon_select_during_firing = if ctx.ps.weaponstate == WEAPON_FIRING {
            ctx.time
        } else {
            0
        };
    };

    // Keep a valid active weapon when a pickup replaces the currently selected one (for example
    // MP40 -> Thompson swap via `+activate`). This does not depend on `cg_autoswitch`.
    if selected_weapon_dropped && picked != WeaponId::AmmoPack && picked != WeaponId::None {
        select_picked(weapon_selection);
    }

    if auto_switch <= 0 || ctx.ps.weaponstate == WEAPON_RELOADING {
        return;
    }

    // Never autoswitch to scoped secondary modes, to a rifle while holding a rifle grenade, or to
    // ammo packs (`WP_AMMO`).
    if weapon_has_type(picked_id, WEAPON_TYPE_SCOPED)
        || (weapon_has_type(weapon_selection.weapon_select, WEAPON_TYPE_RIFLENADE)
            && weapon_has_type(picked_id, WEAPON_TYPE_RIFLE))
        || !is_autoswitch_combat_weapon(picked)
    {
        return;
    }

    let current_id = weapon_selection.weapon_select;
    if current_id == 0 || auto_switch == 1 {
        select_picked(weapon_selection);
        return;
    }

    let is_new = !picked.is_owned_in_mask(prev_weapons);
    let is_better = weapon_bank_index(current_id)
        .zip(weapon_bank_index(picked_id))
        .is_some_and(|((cur_bank, _), (pickup_bank, _))| pickup_bank > cur_bank);

    let should_switch = match auto_switch {
        2 => is_new,
        3 => is_better,
        4 => is_new || is_better,
        _ => false,
    };
    if should_switch {
        select_picked(weapon_selection);
    }
}

/// Returns `true` if `weapon` is a real combat weapon eligible for `cg_autoswitch`.
#[must_use]
const fn is_autoswitch_combat_weapon(weapon: WeaponId) -> bool {
    !matches!(
        weapon,
        WeaponId::None
            | WeaponId::Medpack
            | WeaponId::AmmoPack
            | WeaponId::DummyMg42
            | WeaponId::SmokeTrail
            | WeaponId::MapMortar
            | WeaponId::VeryBigExplosion
            | WeaponId::Airstrike
            | WeaponId::Artillery
    )
}
