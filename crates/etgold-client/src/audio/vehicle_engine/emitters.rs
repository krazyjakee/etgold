//! Spatial emitter spawning, parameter updates, and idle/move/turret synchronization.

use bevy::prelude::*;
use bevy_seedling::firewheel::nodes::sampler::PlayFrom;
use bevy_seedling::prelude::{
    AudioSample, PlaybackSettings, SampleEffects, SamplePlayer, SamplePriority, SpatialBasicNode,
    SpatialScale, Volume as SeedlingVolume,
};
use bevy_seedling::sample_effects;

use super::model::{
    EngineMixOutput, SOUND_TANK_TURRET_SPIN, SOUND_TANK_TURRET_STOP, TURRET_AUDIO_RANGE,
    TurretAudioOutput,
};
use super::state::ActiveVehicleEngine;
use crate::audio::buses::{VehicleSpatialPool, linear_to_seedling_volume, spatial_sample_priority};
use crate::audio::channels::{
    audible_cutoff_distance, et_local_vehicle_distance_attenuation,
    et_vehicle_distance_attenuation, et_vehicle_spatial_node,
};
use crate::audio::playback::{EmitterMuffleCutoff, SoundLoader, sample_effect_mut};
use crate::audio::scripts::AudioRng;
use crate::render::coords::bevy_to_et_pos;

/// Hysteresis multiplier on active vehicle emitters to prevent rapid cull/respawn flicker at the
/// audible range boundary (matches `audio/playback.rs` and `audio/speakers.rs`).
const VEHICLE_STOP_HYSTERESIS: f32 = 1.12;
/// Gain floor below which a spatial emitter's volume is updated only when it crosses silence.
const GAIN_UPDATE_EPS: f32 = 1e-3;
/// Voice priority of every emitter belonging to the vehicle the local player is seated in.
const LOCAL_VEHICLE_PRIORITY: SamplePriority = SamplePriority(100);
/// Nominal gain used to rank turret traverse loops against engine loops in the vehicle pool.
const TURRET_NOMINAL_GAIN: f32 = 0.6;
/// Priority drift that triggers re-inserting an emitter's [`SamplePriority`].
const PRIORITY_UPDATE_STEP: i32 = 5;

/// Live vehicle sample-player emitters whose transform, playback speed, muffling and spatial
/// effect node are driven every frame (voice priority is re-inserted when it drifts, since
/// [`SamplePriority`] is an immutable component).
pub(crate) type EmitterQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static mut Transform,
        &'static mut PlaybackSettings,
        &'static mut EmitterMuffleCutoff,
        &'static SamplePriority,
        Option<&'static SampleEffects>,
    ),
    With<SamplePlayer>,
>;

/// Voice priority for a continuous vehicle emitter: maximal for the local player's own vehicle,
/// otherwise from listener distance at the layer's *nominal* gain. The live gain is deliberately
/// not used: it is ~0 on the frame an engine cold-starts (fade-in envelope), which would rank a
/// running engine below every other voice for its whole lifetime.
#[must_use]
pub(super) fn loop_priority(
    is_local_vehicle: bool,
    dist_et: Option<f32>,
    range: f32,
    nominal_gain: f32,
) -> SamplePriority {
    if is_local_vehicle {
        return LOCAL_VEHICLE_PRIORITY;
    }
    let nominal = if nominal_gain.is_finite() {
        nominal_gain.clamp(0.0, 1.0)
    } else {
        1.0
    };
    dist_et
        .map(|d| spatial_sample_priority(d, range, nominal))
        .unwrap_or(SamplePriority(50))
}

#[allow(clippy::too_many_arguments)]
fn spawn_vehicle_loop_emitter(
    commands: &mut Commands,
    handle: Handle<AudioSample>,
    pos: Vec3,
    gain: f32,
    range: f32,
    panning_threshold: f32,
    cutoff_hz: f32,
    speed: f64,
    start_offset_secs: f64,
    priority: SamplePriority,
    is_local_vehicle: bool,
) -> Entity {
    let player = SamplePlayer::new(handle)
        .with_volume(SeedlingVolume::UNITY_GAIN)
        .looping();
    let mut settings = PlaybackSettings::default().with_speed(speed);
    if start_offset_secs > 0.0 && start_offset_secs.is_finite() {
        settings = settings.with_play_from(PlayFrom::Seconds(start_offset_secs));
    }
    let transform = Transform::from_translation(pos);
    // Spawn at the layer's current gain so the loop is audible from its first block even before
    // any per-frame parameter update reaches the pooled voice. Starting at a random playhead
    // makes Firewheel's sampler declicker fade the voice in, so this never clicks.
    let effects = sample_effects![(
        et_vehicle_spatial_node(range, gain, panning_threshold, cutoff_hz, is_local_vehicle),
        SpatialScale(Vec3::ONE),
    )];
    commands
        .spawn((
            VehicleSpatialPool,
            transform,
            player,
            settings,
            priority,
            EmitterMuffleCutoff(cutoff_hz),
            effects,
        ))
        .id()
}

/// Load `primary` from VFS, falling back to `fallback` when `primary` is missing.
pub(super) fn load_with_fallback<'a>(
    loader: &mut SoundLoader<'_>,
    primary: &'a str,
    fallback: Option<&'a str>,
) -> Option<(&'a str, Handle<AudioSample>)> {
    if let Some(handle) = loader.load(primary) {
        return Some((primary, handle));
    }
    if let Some(fb) = fallback
        && fb != primary
        && let Some(handle) = loader.load(fb)
    {
        return Some((fb, handle));
    }
    None
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_vehicle_oneshot(
    commands: &mut Commands,
    loader: &mut SoundLoader<'_>,
    path: &str,
    fallback_path: Option<&str>,
    pos: Vec3,
    volume: f32,
    range: f32,
    panning_threshold: f32,
    cutoff_hz: f32,
    speed: f64,
    listener_et: Option<glam::Vec3>,
    is_local_vehicle: bool,
) {
    if !is_local_vehicle && let Some(l_et) = listener_et {
        let cutoff = audible_cutoff_distance(range);
        if !pos.is_finite() || l_et.distance(bevy_to_et_pos(pos)) > cutoff {
            return;
        }
    }
    let Some((_, handle)) = load_with_fallback(loader, path, fallback_path) else {
        return;
    };
    let priority = if is_local_vehicle {
        LOCAL_VEHICLE_PRIORITY
    } else {
        listener_et
            .filter(|_| pos.is_finite())
            .map(|l_et| spatial_sample_priority(l_et.distance(bevy_to_et_pos(pos)), range, volume))
            .unwrap_or_default()
    };
    let player = SamplePlayer::new(handle).with_volume(SeedlingVolume::UNITY_GAIN);
    let settings = PlaybackSettings::default().with_speed(speed);
    let transform = Transform::from_translation(pos);
    let effects = sample_effects![(
        et_vehicle_spatial_node(
            range,
            volume,
            panning_threshold,
            cutoff_hz,
            is_local_vehicle
        ),
        SpatialScale(Vec3::ONE),
    )];
    commands.spawn((
        VehicleSpatialPool,
        transform,
        player,
        settings,
        priority,
        EmitterMuffleCutoff(cutoff_hz),
        effects,
    ));
}

fn random_loop_phase_secs(loader: &mut SoundLoader<'_>, rng: &mut AudioRng, path: &str) -> f64 {
    let Some(dur_ms) = loader.duration_ms(path) else {
        return 0.0;
    };
    if !dur_ms.is_finite() || dur_ms <= 50.0 {
        return 0.0;
    }
    let frac = f64::from(rng.next_u32() % 10_000) / 10_000.0;
    (dur_ms * 0.001) * frac * 0.90
}

#[allow(clippy::too_many_arguments)]
fn update_emitter_params(
    commands: &mut Commands,
    entity: Entity,
    pos: Vec3,
    gain: f32,
    speed: f64,
    range: f32,
    panning_threshold: f32,
    cutoff_hz: f32,
    is_local_vehicle: bool,
    priority: SamplePriority,
    emitters: &mut EmitterQuery<'_, '_>,
    spatial_nodes: &mut Query<&mut SpatialBasicNode>,
) -> bool {
    let Ok((mut tf, mut settings, mut muffle, current_priority, effects)) =
        emitters.get_mut(entity)
    else {
        return false;
    };
    if (current_priority.0 - priority.0).abs() >= PRIORITY_UPDATE_STEP
        || (current_priority.0 != priority.0 && priority == LOCAL_VEHICLE_PRIORITY)
    {
        commands.entity(entity).insert(priority);
    }
    if pos.is_finite() && tf.translation != pos {
        tf.translation = pos;
    }
    if speed.is_finite() && (settings.speed - speed).abs() > 1e-4 {
        settings.speed = speed;
    }
    if cutoff_hz.is_finite() && (muffle.0 - cutoff_hz).abs() > 1.0 {
        muffle.0 = cutoff_hz;
    }
    if let Some(effects) = effects
        && let Some(mut node) = sample_effect_mut(spatial_nodes, effects)
    {
        let target_vol = linear_to_seedling_volume(gain);
        if (node.volume.linear() - target_vol.linear()).abs() > GAIN_UPDATE_EPS
            || (gain <= 1e-5 && node.volume != SeedlingVolume::SILENT)
        {
            node.volume = target_vol;
        }
        let target_pan = if is_local_vehicle {
            panning_threshold.min(0.25).clamp(0.0, 1.0)
        } else {
            panning_threshold.clamp(0.0, 1.0)
        };
        if (node.panning_threshold - target_pan).abs() > 1e-3 {
            node.panning_threshold = target_pan;
        }
        let target_att = if is_local_vehicle {
            et_local_vehicle_distance_attenuation()
        } else {
            et_vehicle_distance_attenuation(range)
        };
        if node.distance_attenuation != target_att {
            node.distance_attenuation = target_att;
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
pub(super) fn sync_engine_emitters(
    commands: &mut Commands,
    entry: &mut ActiveVehicleEngine,
    pos_bevy: Vec3,
    range: f32,
    mix: EngineMixOutput,
    listener_et: Option<glam::Vec3>,
    is_local_vehicle: bool,
    loader: &mut SoundLoader<'_>,
    rng: &mut AudioRng,
    emitters: &mut EmitterQuery<'_, '_>,
    spatial_nodes: &mut Query<&mut SpatialBasicNode>,
) {
    if mix.is_silent {
        entry.handles.despawn_engine(commands);
        return;
    }

    // Distance culling with hysteresis so distant vehicles do not consume spatial pool voices.
    let dist_et = listener_et.map(|l_et| l_et.distance(bevy_to_et_pos(pos_bevy)));
    let cutoff = audible_cutoff_distance(range);
    let in_range = is_local_vehicle
        || match (dist_et, entry.handles.has_engine_emitters()) {
            (Some(d), true) => d.is_finite() && d <= cutoff * VEHICLE_STOP_HYSTERESIS,
            (Some(d), false) => d.is_finite() && d <= cutoff,
            (None, _) => true,
        };
    if !in_range {
        entry.handles.despawn_engine(commands);
        return;
    }

    let priority = loop_priority(is_local_vehicle, dist_et, range, entry.last_volume_scale);
    let effective_pan = if is_local_vehicle {
        mix.panning_threshold.min(0.25)
    } else {
        mix.panning_threshold
    };

    // Ensure idle (primary) loop emitter is alive.
    let idle_single_layer = entry.spec.move_path.is_none() || entry.handles.move_missing;
    if let Some(idle_ent) = entry.handles.idle {
        let gain = if idle_single_layer {
            mix.single_gain
        } else {
            mix.idle_gain
        };
        let speed = if idle_single_layer {
            mix.move_speed
        } else {
            mix.idle_speed
        };
        if !update_emitter_params(
            commands,
            idle_ent,
            pos_bevy,
            gain,
            speed,
            range,
            effective_pan,
            mix.muffle_cutoff_hz,
            is_local_vehicle,
            priority,
            emitters,
            spatial_nodes,
        ) {
            entry.handles.idle = None;
            entry.handles.loop_vanished += 1;
        }
    }
    if entry.handles.idle.is_none() && !entry.handles.idle_missing {
        let fallback_idle = entry.spec.fallback_idle_path();
        if let Some((resolved_path, handle)) =
            load_with_fallback(loader, &entry.spec.idle_path, Some(fallback_idle))
        {
            let phase = random_loop_phase_secs(loader, rng, resolved_path);
            let gain = if idle_single_layer {
                mix.single_gain
            } else {
                mix.idle_gain
            };
            let ent = spawn_vehicle_loop_emitter(
                commands,
                handle,
                pos_bevy,
                gain,
                range,
                effective_pan,
                mix.muffle_cutoff_hz,
                if idle_single_layer {
                    mix.move_speed
                } else {
                    mix.idle_speed
                },
                phase,
                priority,
                is_local_vehicle,
            );
            entry.handles.idle = Some(ent);
            entry.handles.loop_spawns += 1;
        } else {
            entry.handles.idle_missing = true;
        }
    }

    // Ensure move (load) loop emitter is alive when a paired move WAV exists.
    if let Some(move_path) = entry.spec.move_path.as_deref()
        && !entry.handles.move_missing
    {
        let move_gain = if entry.handles.idle_missing {
            mix.single_gain
        } else {
            mix.move_gain
        };
        if let Some(move_ent) = entry.handles.move_layer
            && !update_emitter_params(
                commands,
                move_ent,
                pos_bevy,
                move_gain,
                mix.move_speed,
                range,
                effective_pan,
                mix.muffle_cutoff_hz,
                is_local_vehicle,
                priority,
                emitters,
                spatial_nodes,
            )
        {
            entry.handles.move_layer = None;
            entry.handles.loop_vanished += 1;
        }
        if entry.handles.move_layer.is_none() {
            let fallback_move = entry.spec.fallback_move_path();
            if let Some((resolved_path, handle)) =
                load_with_fallback(loader, move_path, Some(fallback_move))
            {
                let phase = random_loop_phase_secs(loader, rng, resolved_path);
                let ent = spawn_vehicle_loop_emitter(
                    commands,
                    handle,
                    pos_bevy,
                    move_gain,
                    range,
                    effective_pan,
                    mix.muffle_cutoff_hz,
                    mix.move_speed,
                    phase,
                    priority,
                    is_local_vehicle,
                );
                entry.handles.move_layer = Some(ent);
                entry.handles.loop_spawns += 1;
            } else {
                // Paired move WAV absent in VFS: fall back gracefully to single-layer modulation.
                entry.handles.move_missing = true;
            }
        }
    }

    // Ensure optional continuous track-clatter / tyre-roll loop emitter is alive when declared in
    // `[audio] track_or_tyre_loop`.
    if let Some(roll_path) = entry.spec.track_or_tyre_path.as_deref()
        && !entry.handles.track_or_tyre_missing
    {
        if let Some(roll_ent) = entry.handles.track_or_tyre
            && !update_emitter_params(
                commands,
                roll_ent,
                pos_bevy,
                mix.surface_roll_gain,
                mix.surface_roll_speed,
                range,
                effective_pan,
                mix.muffle_cutoff_hz,
                is_local_vehicle,
                priority,
                emitters,
                spatial_nodes,
            )
        {
            entry.handles.track_or_tyre = None;
        }
        if entry.handles.track_or_tyre.is_none() && mix.surface_roll_gain > GAIN_UPDATE_EPS {
            if let Some(handle) = loader.load(roll_path) {
                let phase = random_loop_phase_secs(loader, rng, roll_path);
                let ent = spawn_vehicle_loop_emitter(
                    commands,
                    handle,
                    pos_bevy,
                    mix.surface_roll_gain,
                    range,
                    effective_pan,
                    mix.muffle_cutoff_hz,
                    mix.surface_roll_speed,
                    phase,
                    priority,
                    is_local_vehicle,
                );
                entry.handles.track_or_tyre = Some(ent);
            } else {
                entry.handles.track_or_tyre_missing = true;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn sync_turret_emitters(
    commands: &mut Commands,
    entry: &mut ActiveVehicleEngine,
    pos_bevy: Vec3,
    turret_out: TurretAudioOutput,
    panning_threshold: f32,
    cutoff_hz: f32,
    listener_et: Option<glam::Vec3>,
    is_local_vehicle: bool,
    loader: &mut SoundLoader<'_>,
    rng: &mut AudioRng,
    emitters: &mut EmitterQuery<'_, '_>,
    spatial_nodes: &mut Query<&mut SpatialBasicNode>,
) {
    if turret_out.trigger_stop {
        let stop_path = entry
            .spec
            .turret_stop_path
            .as_deref()
            .unwrap_or(SOUND_TANK_TURRET_STOP);
        spawn_vehicle_oneshot(
            commands,
            loader,
            stop_path,
            Some(SOUND_TANK_TURRET_STOP),
            pos_bevy,
            0.35,
            TURRET_AUDIO_RANGE,
            panning_threshold,
            cutoff_hz,
            1.0,
            listener_et,
            is_local_vehicle,
        );
    }

    if turret_out.is_silent {
        entry.handles.despawn_turret(commands);
        return;
    }

    let dist_et = listener_et.map(|l_et| l_et.distance(bevy_to_et_pos(pos_bevy)));
    let cutoff = audible_cutoff_distance(TURRET_AUDIO_RANGE);
    let in_range = is_local_vehicle
        || match (dist_et, entry.handles.turret_spin.is_some()) {
            (Some(d), true) => d.is_finite() && d <= cutoff * VEHICLE_STOP_HYSTERESIS,
            (Some(d), false) => d.is_finite() && d <= cutoff,
            (None, _) => true,
        };
    if !in_range {
        entry.handles.despawn_turret(commands);
        return;
    }

    let priority = loop_priority(
        is_local_vehicle,
        dist_et,
        TURRET_AUDIO_RANGE,
        TURRET_NOMINAL_GAIN,
    );
    if let Some(spin_ent) = entry.handles.turret_spin
        && !update_emitter_params(
            commands,
            spin_ent,
            pos_bevy,
            turret_out.spin_gain,
            turret_out.spin_speed,
            TURRET_AUDIO_RANGE,
            panning_threshold,
            cutoff_hz,
            is_local_vehicle,
            priority,
            emitters,
            spatial_nodes,
        )
    {
        entry.handles.turret_spin = None;
    }
    if entry.handles.turret_spin.is_none() && !entry.handles.turret_missing {
        let spin_path = entry
            .spec
            .turret_spin_path
            .as_deref()
            .unwrap_or(SOUND_TANK_TURRET_SPIN);
        if let Some((resolved_path, handle)) =
            load_with_fallback(loader, spin_path, Some(SOUND_TANK_TURRET_SPIN))
        {
            let phase = random_loop_phase_secs(loader, rng, resolved_path);
            let ent = spawn_vehicle_loop_emitter(
                commands,
                handle,
                pos_bevy,
                turret_out.spin_gain,
                TURRET_AUDIO_RANGE,
                panning_threshold,
                cutoff_hz,
                turret_out.spin_speed,
                phase,
                priority,
                is_local_vehicle,
            );
            entry.handles.turret_spin = Some(ent);
        } else {
            entry.handles.turret_missing = true;
        }
    }
}
