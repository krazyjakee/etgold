use etgold_net::{PlayerState, angle2short, short2angle};
use etgold_physics::weapon::WEAPON_TYPE_SET;
use etgold_physics::{
    ClipMap, CompositeWorld, EntityFlags, PERS_TEAM, PW_ADRENALINE, PmFlags, PmType, STAT_HEALTH,
    TEAM_SPECTATOR, weapon_has_type,
};
use glam::Vec3;

use super::intern_arc_str;
use super::snapshot_step::SnapshotStepOutput;
use crate::bg_public::ET_PLAYER;
use crate::classes::adrenaline_fov_boost_deg;
use crate::engine_api::{
    CGameAudioEvent, CGameFrameInput, CGameOutput, CGameRenderEvent, SOUND_RANGE_DEFAULT,
};
use crate::events::EntityEvent;
use crate::interp::find_interpolated_by_num_sorted;
use crate::items::item_by_index_for_profile;
use crate::predict::net_pm_type_to_physics;
use crate::profile::GameProfile;
use crate::state::CGameRuntime;
use crate::state::autoswitch::handle_pickup_autoswitch;
use crate::state::loop_sounds::UNDERWATER_LOOP_ENTITY;
use crate::view::{ViewHeightEvent, ViewInput};
use crate::weapons::{WeaponId, WeaponSelectContext, mortar_crouch_eye_in_water};

/// `GIB_HEALTH`: at or below it the body is gone.
const GIB_HEALTH: i16 = -175;

/// Computes live render-frame view angles from raw client mouse angles + `ps.delta_angles`,
/// matching `PM_UpdateViewAngles` (`short2angle(angle2short(cmd) + delta)` with `±16000` pitch
/// short clamp) so camera look stays 0 ms responsive between decoupled physics ticks.
fn live_render_view_angles(live_deg: [f32; 3], delta_angles: [i32; 3]) -> Vec3 {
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

/// Whether `BG_PlayerStateToEntityState` makes the playerstate client an `ET_PLAYER` (drawn by
/// `CG_AddCEntity(&cg.predictedPlayerEntity)`) rather than `ET_INVISIBLE`: not for
/// intermission, spectators (including limbo without anyone to follow), gibbed bodies, and on
/// ET:Legacy noclip.
pub(super) fn predicted_entity_visible(ps: &PlayerState, game: GameProfile) -> bool {
    let pm_type = net_pm_type_to_physics(ps.pm_type);
    !(matches!(pm_type, PmType::Intermission | PmType::Spectator)
        || i32::from(ps.persistant[PERS_TEAM]) == TEAM_SPECTATOR
        || (game.is_legacy() && pm_type == PmType::Noclip)
        || ps.stats[STAT_HEALTH] <= GIB_HEALTH)
}

/// Returns `true` when intermediate render frames may bypass `predicted_ps.viewangles` with
/// live mouse look (disabled when prone, deployed on a mortar or bipod MG, in limbo,
/// viewlocked, player-locked, mounted, or outside normal/noclip/spectator movement).
#[must_use]
pub(in crate::state) fn allow_free_look(interpolating: bool, predicted_ps: &PlayerState) -> bool {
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

impl CGameRuntime {
    /// Update weapon selection, process local player event records, evaluate view smoothing /
    /// camera pose / vehicle optics / FOV boosts, and emit `CameraUpdate`, `ViewModelUpdate`, or
    /// third-person `EntitySync`.
    pub(super) fn update_predicted_view_and_camera(
        &mut self,
        step: &SnapshotStepOutput,
        clipmap: &ClipMap,
        input: &CGameFrameInput,
        out: &mut CGameOutput,
    ) {
        let time = step.time;
        let predicted_ps = self.prediction.predicted_player_state();
        let snap_ps = self
            .interpolator
            .snap()
            .map_or(predicted_ps, |s| &s.player_state);

        // `CG_Trace` / `CG_PointContents` see the solid entities too (doors, tanks, moving
        // water), not just the static world.
        let view_world = CompositeWorld::with_collider_index(clipmap, &self.dynamic_collider_index);
        self.crouch_eye_in_water = mortar_crouch_eye_in_water(snap_ps, &view_world);

        let seated = self.prediction.seated_vehicle().cloned();
        // Only seats with `can_fire_personal_weapon = true` (e.g. open truck bed passengers) use
        // their personal weapon from the seat. Also hide personal weapons if the playerstate is
        // seated even when the vehicle entity is temporarily absent from the snapshot.
        let seat_hides_weapon = seated.as_ref().map_or_else(
            || etgold_net::decode_player_vehicle_seat(predicted_ps).is_some(),
            |s| {
                s.spec
                    .seats
                    .get(usize::from(s.seat_index))
                    .is_none_or(|seat| !seat.uses_personal_weapon())
            },
        );
        if seat_hides_weapon {
            self.weapon_selection
                .release_binoc_zoom(&mut out.console_commands);
        }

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
        let game_profile = self.state.game_profile;
        let mut step_event_total = 0i32;
        let mut step_event_count = 0i32;
        for rec in self.events.drain_player_event_records() {
            let (event, parm) = (rec.event, rec.parm);
            if let Some(view_event) = event.view_height_event() {
                match view_event {
                    ViewHeightEvent::Step(s) => {
                        step_event_total += s;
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
            if !step.following {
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
                    // `bg_itemlist` order differs between `etmain`, No Quarter, and ET:Legacy.
                    item_by_index_for_profile(parm, game_profile),
                    &mut out.console_commands,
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
        if self.interpolator.snap().is_some() {
            self.view.check_viewheight_sub(
                predicted_ps,
                time,
                input.sub_ms,
                step.this_frame_teleport,
            );
        }

        // Smooth upward stair / slope steps (`EV_STEP_*`) using the exact predicted vertical rise
        // rather than the coarse 4/8/12/16 event buckets, and pass the absorbed delta to
        // `LocalTickInterp` so sub-tick blending never fights `CG_StepOffset`.
        let step_absorbed =
            if step_event_total > 0 && !step.interpolating && !step.this_frame_teleport {
                let step_amount = if let Some((prev_origin, prev_cmd_time)) = self
                    .local_tick_interp
                    .pre_step_origin(predicted_ps, step.frame_correction, step.frame_mover_step)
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
                    .on_step(step_amount, time, input.sub_ms, step.interpolating)
            } else {
                0.0
            };

        // `CG_CalcViewValues`: camera pose, FOV, zoom and mouse sensitivity.
        let viewlock_target = (predicted_ps.viewlocked != 0)
            .then(|| {
                find_interpolated_by_num_sorted(
                    &step.interpolated,
                    predicted_ps.viewlocked_ent_num,
                    step.interpolated_sorted,
                )
                .map(|e| e.origin)
            })
            .flatten();
        let view_origin = if !step.interpolating && input.tick_interval_ms > 1 {
            self.local_tick_interp.sample(
                predicted_ps,
                time,
                input.sub_ms,
                input.tick_interval_ms,
                step.frame_correction,
                step.frame_mover_step,
                step_absorbed,
            ) + self.prediction.decayed_error_offset(time)
        } else {
            if !step.interpolating {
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
                step.frame_correction.length(),
                self.prediction.stats.num_predicted,
                self.prediction.stats.num_played_back,
                self.prediction.stats.last_mismatch,
                step.interpolating,
            );
        }

        let free_look = allow_free_look(step.interpolating, predicted_ps);
        let viewangles_override = if free_look && let Some(live_angles) = input.live_view_angles_deg
        {
            Some(live_render_view_angles(
                live_angles,
                predicted_ps.delta_angles,
            ))
        } else {
            None
        };
        let view_input = ViewInput {
            ps: predicted_ps,
            snap_ps,
            time,
            sub_ms: input.sub_ms,
            frametime_ms: step.frametime_ms,
            origin: view_origin,
            weapon_select: self.weapon_selection.weapon_select,
            seat_hides_weapon,
            demo_playback: self.demo_playback,
            viewlock_target,
            viewangles_override,
        };
        let mut view = self.view.calc_view_indexed(&view_input, Some(&view_world));

        // Share the effective seat camera with the HUD and vehicle audio. A tank optic
        // preference must never put a driver back inside an enclosed cab or wheelhouse.
        let mut vehicle_optic_zoom = false;
        // First-person Native mounted MG seat (`SeatRole::Gunner`, e.g. the tank cupola MG):
        // W:ET's `EF_MOUNTEDTANK` gunner view (`CG_CalcFov`: `fov_x = 75`).
        let mut vehicle_mg_seat = false;
        if let Some(seated) = &seated {
            let mode = seated.camera_mode(
                self.view.settings.third_person != 0,
                self.vehicle_driver_first_person,
            );
            let chase = mode == crate::vehicles::VehicleCameraMode::ThirdPerson;
            if !chase && seated.role == etgold_physics::SeatRole::DriverGunner {
                vehicle_optic_zoom = true;
            }
            if !chase && seated.role == etgold_physics::SeatRole::Gunner {
                vehicle_mg_seat = true;
            }
            // Same render time as the hull renderer (`LiveFrame`), so the camera and the drawn
            // hull share one sub-tick blended, sprung presentation pose.
            if let Some(cam) = crate::vehicles::local_vehicle_view(
                seated,
                view.angles,
                mode,
                clipmap,
                time,
                input.sub_ms,
            ) {
                view.origin = cam.origin;
                view.angles = cam.angles_deg;
                view.third_person = chase;
            }
        } else {
            self.vehicle_driver_first_person = false;
        }
        // Crew inside an armoured hull (e.g. Tank driver) are not visible from outside.
        let seat_hides_body = seated.as_ref().is_some_and(|s| {
            s.spec
                .seats
                .get(usize::from(s.seat_index))
                .is_some_and(|seat| !seat.exposed)
        });

        // `CG_UnderwaterSounds`: `underwater.wav` loops at the listener while the view is
        // submerged.
        if view.underwater {
            out.audio.push(CGameAudioEvent::Looping {
                entity_num: UNDERWATER_LOOP_ENTITY,
                sound_path: intern_arc_str(
                    &mut self.frame_path_interner,
                    "sound/player/underwater.wav",
                ),
                origin: view.origin,
                volume: 1.0,
                range: SOUND_RANGE_DEFAULT,
            });
        } else if self.underwater_loop {
            out.audio.push(CGameAudioEvent::StopEntity {
                entity_num: UNDERWATER_LOOP_ENTITY,
            });
        }
        self.underwater_loop = view.underwater;

        // Medic adrenaline FOV boost on top of the un-zoomed view, or tank gunner optic zoom.
        let (mut fov_x, mut fov_y) = (view.fov_x, view.fov_y);
        if vehicle_mg_seat {
            (fov_x, fov_y) = crate::view::hor_plus_fov(
                crate::view::MOUNTED_TANK_FOV,
                self.view.settings.viewport_width,
                self.view.settings.viewport_height,
            );
        }
        if vehicle_optic_zoom {
            fov_x = fov_x.min(62.0);
            let aspect = self.view.settings.viewport_width / self.view.settings.viewport_height;
            fov_y = 2.0
                * ((fov_x * 0.5).to_radians().tan() / aspect)
                    .atan()
                    .to_degrees();
        }
        let adrenaline_boost = adrenaline_fov_boost_deg(
            predicted_ps.powerups[PW_ADRENALINE],
            self.state.server_time_ms,
        );
        if !view.scoped
            && !view.binoculars
            && !vehicle_optic_zoom
            && !vehicle_mg_seat
            && adrenaline_boost != 0.0
        {
            fov_x += adrenaline_boost;
            let aspect = self.view.settings.viewport_width / self.view.settings.viewport_height;
            fov_y = 2.0
                * ((fov_x * 0.5).to_radians().tan() / aspect)
                    .atan()
                    .to_degrees();
        }

        out.render.reserve(step.interpolated.len() + 3);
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
            let emitted_weapon = if seat_hides_weapon {
                WeaponId::None
            } else {
                crate::weapons::weapon_id_or_mod_fallback_for(
                    self.state.game_profile,
                    predicted_ps.weapon,
                )
                .unwrap_or(WeaponId::None)
            };
            let path = if emitted_weapon == WeaponId::None {
                ""
            } else {
                emitted_weapon.def().viewmodel_path
            };
            let model_path = intern_arc_str(&mut self.frame_path_interner, path);
            out.render.push(CGameRenderEvent::ViewModelUpdate {
                weapon: emitted_weapon,
                model_path,
                offset: self.viewmodel.total_offset(),
                angles_deg: self.viewmodel.total_angles_deg(),
                crosshair_spread: self.viewmodel.crosshair_spread_radius,
            });
        } else if predicted_entity_visible(predicted_ps, self.state.game_profile)
            && !seat_hides_body
        {
            // The playerstate client has no snapshot entity (`BG_PlayerStateToEntityState`):
            // derive it so third-person, death and follow cameras show the body.
            out.render.push(CGameRenderEvent::EntitySync {
                entity_num: predicted_ps.client_num,
                origin: predicted_ps.origin,
                angles_deg: Vec3::new(0.0, predicted_ps.viewangles.y, 0.0),
                inline_model: None,
                model_path: None,
                weapon: if seat_hides_weapon {
                    None
                } else {
                    crate::weapons::weapon_id_or_mod_fallback_for(
                        self.state.game_profile,
                        predicted_ps.weapon,
                    )
                },
                e_type: ET_PLAYER,
            });
        }
    }
}
