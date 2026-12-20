//! `PostUpdate` vehicle engine, turret traverse, and suspension audio system.

use std::collections::HashSet;
use std::sync::Arc;

use bevy::prelude::*;
use bevy_seedling::pool::Sampler;
use bevy_seedling::prelude::{SampleEffects, SamplePlayer, SpatialBasicNode, SpatialListener3D};
use bevy_seedling::sample::QueuedSample;
use etgold_cgame::{CGameModule, VehicleCameraMode, decode_vehicle_def_id};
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
    ActiveVehicleEngine, FrameVehicleSample, VehicleAudioKey, VehicleEngineAudio, VehicleEngineFeed,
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

/// Seconds between `debug`-level vehicle audio summaries.
const DIAG_SUMMARY_SECS: f32 = 2.0;

/// Rate-limited diagnostics for the vehicle audio path, enabled with
/// `RUST_LOG=etgold_client::audio::vehicle_engine=debug`.
#[derive(Default)]
pub struct VehicleAudioDiag {
    /// `(entity_num, reason)` pairs already reported as skipped.
    skipped: HashSet<(i32, &'static str)>,
    summary_secs: f32,
}

impl VehicleAudioDiag {
    fn skip(&mut self, entity_num: i32, reason: &'static str) {
        if self.skipped.insert((entity_num, reason)) {
            tracing::debug!(entity_num, reason, "vehicle audio: ignoring ET_VEHICLE");
        }
    }
}

/// Diagnostics view of vehicle sample players: assigned voice, queue state, effect nodes.
type VoiceQuery<'w, 's> = Query<
    'w,
    's,
    (
        Option<&'static Sampler>,
        Has<QueuedSample>,
        Option<&'static SampleEffects>,
    ),
    With<SamplePlayer>,
>;

/// Seedling voice state of a vehicle emitter for diagnostics: assignment, live playhead
/// (seconds), and the emitter's spatial node volume / lowpass cutoff.
fn voice_state(
    entity: Option<Entity>,
    voices: &VoiceQuery<'_, '_>,
    nodes: &Query<&mut SpatialBasicNode>,
) -> String {
    let Some(entity) = entity else {
        return "none".to_owned();
    };
    let Ok((sampler, queued, effects)) = voices.get(entity) else {
        return "gone".to_owned();
    };
    let node = effects
        .and_then(|fx| fx.iter().find_map(|e| nodes.get(e).ok()))
        .map_or_else(
            || " spatial_node=missing".to_owned(),
            |n| {
                format!(
                    " vol={:.3} cutoff={:.0}Hz pan={:.2}",
                    n.volume.linear(),
                    n.muffle_cutoff_hz,
                    n.panning_threshold
                )
            },
        );
    match sampler {
        Some(s) => format!(
            "playing={} head={:.2}s{node}",
            s.is_playing(),
            s.try_playhead_seconds().map_or(-1.0, |h| h.0)
        ),
        None if queued => format!("queued{node}"),
        None => format!("unassigned{node}"),
    }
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
    voices: VoiceQuery<'_, '_>,
    mut diag: Local<VehicleAudioDiag>,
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
    audio.stopped_classic_scratch.clear();
    audio
        .stopped_classic_scratch
        .extend(feed.classic_stops.drain(..));

    audio.samples_scratch.clear();
    let interpolated = session
        .as_deref()
        .map(|s| s.cgame.interpolated_entities())
        .unwrap_or(&[]);

    // 1. Collect Native drivable vehicles (`ET_VEHICLE`) at full render frame rate.
    if let Some(session) = session.as_deref()
        && session.cgame.interpolator.snap().is_some()
    {
        let (registry, revision) = match client_defs.as_deref() {
            Some(d) => (&d.registry, d.revision),
            None => (
                &session.cgame.state.vehicle_defs,
                session.cgame.state.vehicle_defs_revision,
            ),
        };
        let registry_key = (Arc::as_ptr(registry) as usize, revision);
        if audio.def_cache_registry_key != registry_key {
            audio.def_cache.clear();
            audio.def_cache_registry_key = registry_key;
        }
        let seated = session.cgame.prediction.seated_vehicle();
        let third_person_cvar = session.cgame.view.settings.third_person != 0;
        let chase = match seated {
            Some(s) => {
                s.camera_mode(third_person_cvar, session.cgame.vehicle_driver_first_person)
                    == VehicleCameraMode::ThirdPerson
            }
            None => third_person_cvar,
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
                diag.skip(ent.number, "undecodable vehicle net state");
                continue;
            };
            let Some(def_id) = decode_vehicle_def_id(&net) else {
                diag.skip(ent.number, "no vehicle definition id");
                continue;
            };
            let Some(def) = registry.get(def_id) else {
                diag.skip(ent.number, "vehicle definition not in client registry");
                continue;
            };
            let Some(veh_spec) = registry.get_spec(def_id) else {
                diag.skip(ent.number, "vehicle spec not in client registry");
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
                diag.skip(ent.number, "non-finite origin");
                continue;
            }

            // The vehicle the local player is seated in always runs its engine, even before the
            // server's occupied-seat bitmask catches up with local seat prediction.
            let occupied = net.occupied_count();
            let active_demand = !destroyed && (is_local || occupied > 0 || speed_qu > 8.0);
            let tuning = audio
                .def_cache
                .entry(def_id)
                .or_insert_with(|| {
                    (
                        VehicleLoopSpec::for_definition(def, veh_spec),
                        EngineTuning::for_definition(def, veh_spec),
                    )
                })
                .1;
            let has_turret = veh_spec.turret_slew_deg_per_sec > 0.0;
            audio.samples_scratch.push(FrameVehicleSample {
                key: VehicleAudioKey::Native(net.entity_num),
                is_classic: false,
                native_def_id: Some(def_id),
                classic_spec: None,
                tuning,
                has_turret,
                origin_et,
                vel_et,
                speed_qu,
                hull_yaw: Some(hull_yaw),
                turret_yaw: has_turret.then_some(turret_yaw),
                vel_z: Some(vel_et.z),
                active_demand,
                occupied,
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
    audio.classic_by_ent_scratch.clear();
    for obs in feed.classic_loops.drain(..) {
        if !audio.stopped_classic_scratch.contains(&obs.entity_num) && obs.origin_et.is_finite() {
            audio.classic_by_ent_scratch.insert(obs.entity_num, obs);
        }
    }
    let VehicleEngineAudio {
        vehicles,
        def_cache,
        def_cache_registry_key,
        seen_scratch,
        remove_scratch,
        stopped_classic_scratch,
        classic_by_ent_scratch,
        samples_scratch,
        ..
    } = &mut *audio;

    for (ent_num, obs) in classic_by_ent_scratch.drain() {
        let interp = interpolated
            .binary_search_by_key(&ent_num, |e| e.number)
            .ok()
            .map(|idx| &interpolated[idx]);
        let origin_et = interp
            .map(|e| e.origin)
            .filter(|o| o.is_finite())
            .unwrap_or(obs.origin_et);
        let hull_yaw = interp.map(|e| e.angles.y).filter(|y| y.is_finite());

        let is_move_hint = obs.spec.is_move_hint;
        let tuning = obs.spec.archetype.tuning();
        samples_scratch.push(FrameVehicleSample {
            key: VehicleAudioKey::Classic(ent_num),
            is_classic: true,
            native_def_id: None,
            classic_spec: Some(obs.spec),
            tuning,
            has_turret: false,
            origin_et,
            vel_et: glam::Vec3::ZERO,
            speed_qu: 0.0,
            hull_yaw,
            turret_yaw: None,
            vel_z: None,
            active_demand: true,
            occupied: 0,
            destroyed: false,
            server_move_hint: Some(is_move_hint),
            volume_scale: obs.volume,
            range: effective_range(obs.range),
            enclosed_first_person: false,
            is_local_vehicle: false,
        });
    }

    diag.summary_secs += dt;
    let log_summary = diag.summary_secs >= DIAG_SUMMARY_SECS
        && tracing::enabled!(target: "etgold_client::audio::vehicle_engine", tracing::Level::DEBUG);
    if log_summary {
        diag.summary_secs = 0.0;
        tracing::debug!(
            session = session.is_some(),
            et_vehicles = interpolated.iter().filter(|e| e.e_type == ET_VEHICLE).count(),
            samples = samples_scratch.len(),
            tracked = vehicles.len(),
            listener = ?listener_et,
            "vehicle audio summary"
        );
    }

    // Fast path when no vehicles are active or fading.
    if samples_scratch.is_empty() && vehicles.is_empty() {
        return;
    }

    seen_scratch.clear();
    remove_scratch.clear();

    let (registry_ptr, registry_rev) = *def_cache_registry_key;

    // 3. Process all vehicles seen this frame.
    for sample in samples_scratch.drain(..) {
        seen_scratch.insert(sample.key);
        let native_key = sample
            .native_def_id
            .map(|id| (id, registry_ptr, registry_rev));
        let mut newly_created = false;
        let entry = vehicles.entry(sample.key).or_insert_with(|| {
            newly_created = true;
            let spec = match sample.classic_spec.clone() {
                Some(spec) => spec,
                None => sample
                    .native_def_id
                    .and_then(|id| def_cache.get(&id))
                    .map(|(spec, _)| spec.clone())
                    .expect("native vehicle def cached"),
            };
            tracing::debug!(
                key = ?sample.key,
                local = sample.is_local_vehicle,
                idle = %spec.idle_path,
                move_path = ?spec.move_path,
                range = sample.range,
                "vehicle audio: tracking vehicle"
            );
            let mut active = ActiveVehicleEngine::new(
                spec,
                sample.tuning,
                sample.is_classic,
                sample.key.entity_num(),
                sample.origin_et,
                sample.range,
                sample.volume_scale,
            );
            active.cached_def_key = native_key;
            active
        });

        // Keep spec, tuning, and looping layer paths updated only when a vehicle definition
        // changes or a classic scripted loop reports a different spec.
        if !newly_created {
            let updated_spec = if let Some(spec) = sample.classic_spec {
                Some(spec)
            } else if native_key.is_some() && entry.cached_def_key != native_key {
                entry.cached_def_key = native_key;
                sample
                    .native_def_id
                    .and_then(|id| def_cache.get(&id))
                    .map(|(spec, _)| spec.clone())
            } else {
                None
            };
            if let Some(new_spec) = updated_spec {
                entry.model.set_tuning(new_spec.archetype, sample.tuning);
                let engine_layers_changed = entry.spec.idle_path != new_spec.idle_path
                    || entry.spec.move_path != new_spec.move_path
                    || entry.spec.track_or_tyre_path != new_spec.track_or_tyre_path;
                let turret_layer_changed = entry.spec.turret_spin_path != new_spec.turret_spin_path;
                if engine_layers_changed || turret_layer_changed {
                    entry.spec = new_spec;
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
                    entry.spec.revup_path = new_spec.revup_path;
                    entry.spec.revdown_path = new_spec.revdown_path;
                    entry.spec.start_path = new_spec.start_path;
                    entry.spec.stop_path = new_spec.stop_path;
                    entry.spec.turret_stop_path = new_spec.turret_stop_path;
                    entry.spec.suspension_thump_path = new_spec.suspension_thump_path;
                    entry.spec.horn_path = new_spec.horn_path;
                    entry.spec.weapon_fire_path = new_spec.weapon_fire_path;
                }
            }
        }
        entry.last_range = sample.range;
        entry.diag_local = sample.is_local_vehicle;
        entry.diag_occupied = sample.occupied;
        entry.diag_speed = sample.speed_qu;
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
        let fallback_revup = entry.spec.fallback_revup_path();
        let fallback_revdown = entry.spec.fallback_revdown_path();
        let cue = if mix.trigger_start {
            entry
                .spec
                .start_path
                .as_deref()
                .or(entry.spec.revup_path.as_deref())
                .map(|p| {
                    (
                        p,
                        Some(fallback_revup),
                        if local { 1.0 } else { 0.9 },
                        8_000.0,
                    )
                })
        } else if mix.trigger_stop {
            entry
                .spec
                .stop_path
                .as_deref()
                .or(entry.spec.revdown_path.as_deref())
                .map(|p| {
                    (
                        p,
                        Some(fallback_revdown),
                        if local { 0.95 } else { 0.85 },
                        6_500.0,
                    )
                })
        } else if mix.trigger_revup {
            entry.spec.revup_path.as_deref().map(|p| {
                (
                    p,
                    Some(fallback_revup),
                    if local { 0.8 } else { 0.7 },
                    8_000.0,
                )
            })
        } else if mix.trigger_revdown {
            entry.spec.revdown_path.as_deref().map(|p| {
                (
                    p,
                    Some(fallback_revdown),
                    if local { 0.75 } else { 0.65 },
                    6_500.0,
                )
            })
        } else {
            None
        };
        if let Some((path, fallback, volume, min_cutoff_hz)) = cue {
            tracing::debug!(
                key = ?sample.key,
                path,
                volume,
                local,
                "vehicle audio: engine cue"
            );
            spawn_vehicle_oneshot(
                &mut commands,
                &mut loader,
                path,
                fallback,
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
                Some(SOUND_VEHICLE_SUSPENSION_THUMP),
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
        if let Ok(idx) = interpolated.binary_search_by_key(&key.entity_num(), |e| e.number)
            && interpolated[idx].origin.is_finite()
        {
            entry.last_origin_et = interpolated[idx].origin;
        }
        let pos_bevy = et_to_bevy_pos(entry.last_origin_et);
        let explicit_stop =
            matches!(key, VehicleAudioKey::Classic(n) if stopped_classic_scratch.contains(&n));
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

    if log_summary {
        for (key, entry) in vehicles.iter() {
            let mix = entry.last_mix;
            tracing::debug!(
                ?key,
                dist = listener_et.map(|l| l.distance(entry.last_origin_et)),
                range = entry.last_range,
                local = entry.diag_local,
                occupied = entry.diag_occupied,
                speed = entry.diag_speed,
                idle = %voice_state(entry.handles.idle, &voices, &spatial_nodes),
                move_layer = %voice_state(entry.handles.move_layer, &voices, &spatial_nodes),
                idle_missing = entry.handles.idle_missing,
                move_missing = entry.handles.move_missing,
                idle_gain = mix.map(|m| m.idle_gain),
                move_gain = mix.map(|m| m.move_gain),
                single_gain = mix.map(|m| m.single_gain),
                silent = mix.map(|m| m.is_silent),
                loop_spawns = entry.handles.loop_spawns,
                loop_vanished = entry.handles.loop_vanished,
                "vehicle audio entry"
            );
        }
    }
}
