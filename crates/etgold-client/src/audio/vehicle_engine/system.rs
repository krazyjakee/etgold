//! `PostUpdate` vehicle engine, turret traverse, and suspension audio system.

use std::collections::{HashMap, HashSet};

use bevy::prelude::*;
use bevy_seedling::prelude::{SpatialBasicNode, SpatialListener3D};
use etgold_cgame::{CGameModule, decode_vehicle_def_id};
use etgold_net::{ET_VEHICLE, VehicleNetState};
use etgold_physics::shortest_deg_delta;

use super::emitters::{
    EmitterQuery, spawn_vehicle_oneshot, sync_engine_emitters, sync_turret_emitters,
};
use super::model::{
    EngineTickInput, EngineTuning, NATIVE_VEHICLE_ENGINE_RANGE, SOUND_VEHICLE_SUSPENSION_THUMP,
    SUSPENSION_THUMP_RANGE, VehicleLoopSpec, doppler_pitch_factor,
};
use super::state::{
    ActiveVehicleEngine, ClassicEngineObservation, VehicleAudioKey, VehicleEngineAudio,
    VehicleEngineFeed,
};
use crate::audio::channels::{NO_MUFFLE_CUTOFF_HZ, effective_range};
use crate::audio::playback::SoundLoader;
use crate::audio::scripts::AudioRng;
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::render::coords::{bevy_to_et_pos, et_to_bevy_pos};
use crate::render::multiview::MultiviewCamera;
use crate::render::sky::SkyPortalCamera;

/// Displacement (Quake units in a single frame) above which a mover is treated as teleported
/// rather than smoothly moving.
const TELEPORT_DIST_SQ: f32 = 160.0 * 160.0;

/// One frame's sampled kinematic snapshot for either a Native `ET_VEHICLE` or classic `ET_MOVER`.
struct FrameVehicleSample {
    key: VehicleAudioKey,
    is_classic: bool,
    spec: VehicleLoopSpec,
    tuning: EngineTuning,
    has_turret: bool,
    origin_et: glam::Vec3,
    vel_et: glam::Vec3,
    speed_qu: f32,
    hull_yaw: Option<f32>,
    turret_yaw: Option<f32>,
    vel_z: Option<f32>,
    active_demand: bool,
    destroyed: bool,
    server_move_hint: Option<bool>,
    volume_scale: f32,
    range: f32,
    enclosed_first_person: bool,
    is_local_vehicle: bool,
}

/// `PostUpdate` system driving continuous spatial engine, turret traverse, and suspension audio
/// for both Native drivable vehicles (`ET_VEHICLE`) and original W:ET scripted vehicles
/// (`ET_MOVER`).
#[allow(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    clippy::type_complexity
)]
pub fn update_vehicle_engine_audio(
    mut commands: Commands,
    time: Option<Res<Time>>,
    session: Option<Res<ClientGameSession>>,
    client_defs: Option<Res<crate::render::vehicles::ClientVehicleDefs>>,
    live_frame: Option<Res<LiveFrame>>,
    mut feed: ResMut<VehicleEngineFeed>,
    mut audio: ResMut<VehicleEngineAudio>,
    mut loader: SoundLoader<'_>,
    mut rng: ResMut<AudioRng>,
    listeners: Query<
        &GlobalTransform,
        (
            With<SpatialListener3D>,
            Without<SkyPortalCamera>,
            Without<MultiviewCamera>,
        ),
    >,
    mut emitters: EmitterQuery<'_, '_>,
    mut spatial_nodes: Query<&mut SpatialBasicNode>,
) {
    let dt = time
        .as_deref()
        .map_or(1.0 / 60.0, |t| t.delta_secs().clamp(0.0, 0.1));

    // Listener pose & smoothed velocity in Bevy Y-up space for Doppler and distance culling.
    let listener_pos_bevy = listeners
        .iter()
        .next()
        .map(|tf| tf.translation())
        .filter(|p| p.is_finite());
    let listener_vel_bevy = match (listener_pos_bevy, audio.last_listener_pos) {
        (Some(cur), Some(prev)) if dt > 1e-4 => {
            let delta = cur - prev;
            if delta.length_squared() > TELEPORT_DIST_SQ {
                Vec3::ZERO
            } else {
                delta / dt
            }
        }
        _ => Vec3::ZERO,
    };
    audio.last_listener_pos = listener_pos_bevy;
    let listener_et = listener_pos_bevy.map(bevy_to_et_pos);

    // Apply classic script revup / revdown nudges first.
    for (ent_num, cue) in feed.classic_rev_cues.drain(..) {
        if let Some(entry) = audio.vehicles.get_mut(&VehicleAudioKey::Classic(ent_num)) {
            entry.model.notify_script_rev(cue);
        }
    }

    // Track explicit `StopEntity` requests for classic movers.
    let stopped_classic: HashSet<i32> = feed.classic_stops.drain(..).collect();

    let mut samples: Vec<FrameVehicleSample> = Vec::new();
    let interpolated = session
        .as_deref()
        .map(|s| s.cgame.interpolated_entities())
        .unwrap_or(&[]);

    // 1. Collect Native drivable vehicles (`ET_VEHICLE`) at full render frame rate.
    if let Some(session) = session.as_deref()
        && session.cgame.interpolator.snap().is_some()
    {
        let registry = client_defs
            .as_deref()
            .map_or(&session.cgame.state.vehicle_defs, |d| &d.registry);
        let seated = session.cgame.prediction.seated_vehicle();
        let chase = match seated {
            Some(s) if s.role.is_driver() => {
                session.cgame.view.settings.third_person != 0
                    || !session.cgame.vehicle_driver_first_person
            }
            _ => session.cgame.view.settings.third_person != 0,
        };
        let render_time = live_frame
            .as_deref()
            .filter(|f| f.active)
            .map(|f| (f.cg_time_ms, f.cg_time_sub_ms));

        for ent in interpolated {
            if ent.e_type != ET_VEHICLE {
                continue;
            }
            let Some(net) = VehicleNetState::from_entity_state(&ent.state) else {
                continue;
            };
            let Some(def_id) = decode_vehicle_def_id(&net) else {
                continue;
            };
            let Some(def) = registry.get(def_id) else {
                continue;
            };
            let Some(veh_spec) = registry.get_spec(def_id) else {
                continue;
            };

            let local = seated.filter(|s| s.vehicle_entity_num == net.entity_num);
            let (
                origin_et,
                vel_et,
                speed_qu,
                hull_yaw,
                turret_yaw,
                destroyed,
                enclosed_fp,
                is_local,
            ) = if let Some(local) = local {
                let (chassis, _) = match render_time {
                    Some((time_ms, sub_ms)) => local.presentation_at(time_ms, sub_ms),
                    None => (
                        local.presentation.to.clone(),
                        local.presentation.suspension_to,
                    ),
                };
                let seat_enclosed = veh_spec
                    .seats
                    .get(usize::from(local.seat_index))
                    .is_some_and(|seat| !seat.exposed);
                let spd = chassis
                    .forward_speed()
                    .abs()
                    .max(chassis.velocity.truncate().length());
                (
                    chassis.origin,
                    chassis.velocity,
                    spd,
                    chassis.hull_angles.y,
                    chassis.turret_yaw,
                    chassis.destroyed || net.destroyed,
                    seat_enclosed && !chase,
                    true,
                )
            } else {
                let origin = if ent.origin.is_finite() {
                    ent.origin
                } else {
                    net.origin
                };
                let yaw = if ent.angles.is_finite() {
                    ent.angles.y
                } else {
                    net.hull_angles.y
                };
                let spd = net
                    .forward_speed
                    .abs()
                    .max(net.velocity.truncate().length());
                (
                    origin,
                    net.velocity,
                    spd,
                    yaw,
                    net.turret_yaw,
                    net.destroyed,
                    false,
                    false,
                )
            };

            if !origin_et.is_finite() {
                continue;
            }

            let active_demand = !destroyed && (net.occupied_count() > 0 || speed_qu > 8.0);
            let spec = VehicleLoopSpec::for_definition(def, veh_spec);
            let tuning = EngineTuning::for_definition(def, veh_spec);
            let has_turret = veh_spec.turret_slew_deg_per_sec > 0.0;
            samples.push(FrameVehicleSample {
                key: VehicleAudioKey::Native(net.entity_num),
                is_classic: false,
                spec,
                tuning,
                has_turret,
                origin_et,
                vel_et,
                speed_qu,
                hull_yaw: Some(hull_yaw),
                turret_yaw: has_turret.then_some(turret_yaw),
                vel_z: Some(vel_et.z),
                active_demand,
                destroyed,
                server_move_hint: None,
                volume_scale: 1.0,
                range: NATIVE_VEHICLE_ENGINE_RANGE,
                enclosed_first_person: enclosed_fp,
                is_local_vehicle: is_local,
            });
        }
    }

    // 2. Collect classic W:ET scripted vehicles (`ET_MOVER`) fed from `route_cgame_output_system`.
    // Deduplicate per entity (last observation wins if both server + TankEngineAudio wrote one).
    let mut classic_by_ent: HashMap<i32, ClassicEngineObservation> = HashMap::new();
    for obs in feed.classic_loops.drain(..) {
        if !stopped_classic.contains(&obs.entity_num) && obs.origin_et.is_finite() {
            classic_by_ent.insert(obs.entity_num, obs);
        }
    }
    for (ent_num, obs) in classic_by_ent {
        let interp = interpolated.iter().find(|e| e.number == ent_num);
        let origin_et = interp
            .map(|e| e.origin)
            .filter(|o| o.is_finite())
            .unwrap_or(obs.origin_et);
        let hull_yaw = interp.map(|e| e.angles.y).filter(|y| y.is_finite());

        let is_move_hint = obs.spec.is_move_hint;
        let tuning = obs.spec.archetype.tuning();
        samples.push(FrameVehicleSample {
            key: VehicleAudioKey::Classic(ent_num),
            is_classic: true,
            spec: obs.spec,
            tuning,
            has_turret: false,
            origin_et,
            vel_et: glam::Vec3::ZERO,
            speed_qu: 0.0,
            hull_yaw,
            turret_yaw: None,
            vel_z: None,
            active_demand: true,
            destroyed: false,
            server_move_hint: Some(is_move_hint),
            volume_scale: obs.volume,
            range: effective_range(obs.range),
            enclosed_first_person: false,
            is_local_vehicle: false,
        });
    }

    // Fast path when no vehicles are active or fading.
    if samples.is_empty() && audio.vehicles.is_empty() {
        return;
    }

    let VehicleEngineAudio {
        vehicles,
        seen_scratch,
        remove_scratch,
        ..
    } = &mut *audio;

    seen_scratch.clear();
    remove_scratch.clear();

    // 3. Process all vehicles seen this frame.
    for sample in samples {
        seen_scratch.insert(sample.key);
        let entry = vehicles.entry(sample.key).or_insert_with(|| {
            ActiveVehicleEngine::new(
                sample.spec.clone(),
                sample.tuning,
                sample.is_classic,
                sample.key.entity_num(),
                sample.origin_et,
                sample.range,
                sample.volume_scale,
            )
        });

        // Keep spec, tuning, and looping layer paths updated when definitions or classic loops
        // change.
        entry.model.set_tuning(sample.spec.archetype, sample.tuning);
        let engine_layers_changed = entry.spec.idle_path != sample.spec.idle_path
            || entry.spec.move_path != sample.spec.move_path
            || entry.spec.track_or_tyre_path != sample.spec.track_or_tyre_path;
        let turret_layer_changed = entry.spec.turret_spin_path != sample.spec.turret_spin_path;
        if engine_layers_changed || turret_layer_changed {
            entry.spec = sample.spec;
            if engine_layers_changed {
                entry.handles.idle_missing = false;
                entry.handles.move_missing = false;
                entry.handles.track_or_tyre_missing = false;
                entry.handles.despawn_engine(&mut commands);
            }
            if turret_layer_changed {
                entry.handles.turret_missing = false;
                entry.handles.despawn_turret(&mut commands);
            }
        } else {
            entry.spec.revup_path = sample.spec.revup_path;
            entry.spec.revdown_path = sample.spec.revdown_path;
            entry.spec.start_path = sample.spec.start_path;
            entry.spec.stop_path = sample.spec.stop_path;
            entry.spec.turret_stop_path = sample.spec.turret_stop_path;
            entry.spec.suspension_thump_path = sample.spec.suspension_thump_path;
        }
        entry.last_range = sample.range;
        entry.last_volume_scale = sample.volume_scale;

        // Derive displacement velocity & angular rates cleanly from previous frame pose.
        let delta_et = sample.origin_et - entry.last_origin_et;
        let teleported = !delta_et.is_finite() || delta_et.length_squared() > TELEPORT_DIST_SQ;
        let derived_vel_et = if !teleported && dt > 1e-4 {
            delta_et / dt
        } else {
            glam::Vec3::ZERO
        };
        let vel_et = if sample.is_classic {
            derived_vel_et
        } else if sample.vel_et.length_squared() > 1.0 {
            sample.vel_et
        } else {
            derived_vel_et
        };
        let speed_qu = if sample.is_classic {
            derived_vel_et.length()
        } else {
            sample.speed_qu.max(derived_vel_et.truncate().length())
        };
        let yaw_rate = match (sample.hull_yaw, entry.last_hull_yaw) {
            (Some(cur), Some(prev)) if !teleported && dt > 1e-4 => {
                let rate = shortest_deg_delta(prev, cur).abs() / dt;
                if rate < 360.0 { rate } else { 0.0 }
            }
            _ => 0.0,
        };
        let turret_yaw_rate = match (sample.turret_yaw, entry.last_turret_yaw) {
            (Some(cur), Some(prev)) if !teleported && dt > 1e-4 => {
                let rate = shortest_deg_delta(prev, cur).abs() / dt;
                if rate < 360.0 { rate } else { 0.0 }
            }
            _ => 0.0,
        };

        entry.last_origin_et = sample.origin_et;
        entry.last_hull_yaw = sample.hull_yaw;
        entry.last_turret_yaw = sample.turret_yaw;

        // Pivot-turning a tank in place counts as active engine demand too.
        let active_demand = sample.active_demand || (!sample.destroyed && yaw_rate > 6.0);

        let pos_bevy = et_to_bevy_pos(sample.origin_et);
        let vel_bevy = et_to_bevy_pos(vel_et);
        let doppler = if sample.is_local_vehicle {
            1.0
        } else if let Some(l_pos) = listener_pos_bevy {
            doppler_pitch_factor(
                l_pos.to_array(),
                listener_vel_bevy.to_array(),
                pos_bevy.to_array(),
                vel_bevy.to_array(),
            )
        } else {
            1.0
        };

        let mix = entry.model.tick(EngineTickInput {
            dt,
            active_demand,
            destroyed: sample.destroyed,
            speed_qu,
            yaw_rate_deg_per_sec: yaw_rate,
            server_move_hint: sample.server_move_hint,
            volume_scale: sample.volume_scale,
            enclosed_first_person: sample.enclosed_first_person,
            doppler_factor: doppler,
        });
        entry.last_mix = Some(mix);

        sync_engine_emitters(
            &mut commands,
            entry,
            pos_bevy,
            sample.range,
            mix,
            listener_et,
            sample.is_local_vehicle,
            &mut loader,
            &mut rng,
            &mut emitters,
            &mut spatial_nodes,
        );

        // Native engine one-shots: start-up / shutdown (falling back to the rev cues for custom
        // engines without dedicated start/stop sounds) and throttle `revup` / `revdown`.
        let rev_pan = if sample.is_local_vehicle {
            mix.panning_threshold.min(0.25)
        } else {
            mix.panning_threshold
        };
        let local = sample.is_local_vehicle;
        let cue = if mix.trigger_start {
            entry
                .spec
                .start_path
                .as_deref()
                .or(entry.spec.revup_path.as_deref())
                .map(|p| (p, if local { 1.0 } else { 0.9 }, 8_000.0))
        } else if mix.trigger_stop {
            entry
                .spec
                .stop_path
                .as_deref()
                .or(entry.spec.revdown_path.as_deref())
                .map(|p| (p, if local { 0.95 } else { 0.85 }, 6_500.0))
        } else if mix.trigger_revup {
            entry
                .spec
                .revup_path
                .as_deref()
                .map(|p| (p, if local { 0.8 } else { 0.7 }, 8_000.0))
        } else if mix.trigger_revdown {
            entry
                .spec
                .revdown_path
                .as_deref()
                .map(|p| (p, if local { 0.75 } else { 0.65 }, 6_500.0))
        } else {
            None
        };
        if let Some((path, volume, min_cutoff_hz)) = cue {
            spawn_vehicle_oneshot(
                &mut commands,
                &mut loader,
                path,
                pos_bevy,
                volume,
                sample.range,
                rev_pan,
                mix.muffle_cutoff_hz.max(min_cutoff_hz),
                1.0,
                listener_et,
                local,
            );
        }

        // Turret traverse audio for any Native vehicle mounting a slewing main turret.
        if !sample.is_classic && sample.has_turret && entry.spec.turret_spin_path.is_some() {
            let turret_out = entry.turret.tick(
                dt,
                turret_yaw_rate,
                !sample.destroyed,
                sample.enclosed_first_person,
            );
            sync_turret_emitters(
                &mut commands,
                entry,
                pos_bevy + Vec3::new(0.0, 64.0, 0.0),
                turret_out,
                rev_pan,
                if sample.enclosed_first_person {
                    5_500.0
                } else {
                    NO_MUFFLE_CUTOFF_HZ
                },
                listener_et,
                sample.is_local_vehicle,
                &mut loader,
                &mut rng,
                &mut emitters,
                &mut spatial_nodes,
            );
        }

        // Suspension landing/bump thump (Native vehicles).
        if let Some(vel_z) = sample.vel_z
            && let Some((thump_gain, thump_speed)) =
                entry
                    .thump
                    .tick(dt, vel_z, !sample.destroyed && !teleported)
        {
            let thump_path = entry
                .spec
                .suspension_thump_path
                .as_deref()
                .unwrap_or(SOUND_VEHICLE_SUSPENSION_THUMP);
            spawn_vehicle_oneshot(
                &mut commands,
                &mut loader,
                thump_path,
                pos_bevy,
                thump_gain,
                SUSPENSION_THUMP_RANGE,
                rev_pan,
                2_200.0,
                thump_speed,
                listener_et,
                sample.is_local_vehicle,
            );
        }

        if mix.is_silent && entry.turret.is_silent() {
            entry.handles.despawn_all(&mut commands);
        }
    }

    // 4. Smoothly fade out any tracked vehicles that were not active this frame (e.g., classic
    //    `ET_MOVER` after `stopsound` or a vehicle leaving PVS / destroyed).
    for (&key, entry) in vehicles.iter_mut() {
        if seen_scratch.contains(&key) {
            continue;
        }
        // Keep fading classic movers glued to their hull if still interpolated.
        if let Some(ent) = interpolated.iter().find(|e| e.number == key.entity_num())
            && ent.origin.is_finite()
        {
            entry.last_origin_et = ent.origin;
        }
        let pos_bevy = et_to_bevy_pos(entry.last_origin_et);
        let explicit_stop =
            matches!(key, VehicleAudioKey::Classic(n) if stopped_classic.contains(&n));
        if explicit_stop {
            // Explicit `StopEntity`: skip handoff grace and begin smooth fade-out immediately.
            entry.model.force_stop();
        }

        let mix = entry.model.tick(EngineTickInput {
            dt,
            active_demand: false,
            destroyed: false,
            speed_qu: 0.0,
            yaw_rate_deg_per_sec: 0.0,
            server_move_hint: None,
            volume_scale: entry.last_volume_scale,
            enclosed_first_person: false,
            doppler_factor: 1.0,
        });
        entry.last_mix = Some(mix);

        sync_engine_emitters(
            &mut commands,
            entry,
            pos_bevy,
            entry.last_range,
            mix,
            listener_et,
            false,
            &mut loader,
            &mut rng,
            &mut emitters,
            &mut spatial_nodes,
        );

        let turret_out = entry.turret.tick(dt, 0.0, false, false);
        if entry.handles.turret_spin.is_some() {
            sync_turret_emitters(
                &mut commands,
                entry,
                pos_bevy + Vec3::new(0.0, 64.0, 0.0),
                turret_out,
                1.0,
                NO_MUFFLE_CUTOFF_HZ,
                listener_et,
                false,
                &mut loader,
                &mut rng,
                &mut emitters,
                &mut spatial_nodes,
            );
        }

        if mix.is_silent && turret_out.is_silent {
            entry.handles.despawn_all(&mut commands);
            remove_scratch.push(key);
        }
    }

    for key in remove_scratch.drain(..) {
        vehicles.remove(&key);
    }
}
