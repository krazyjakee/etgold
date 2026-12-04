//! Spatial emitter spawning, parameter updates, and idle/move/turret synchronization.

use bevy::prelude::*;
use bevy_seedling::firewheel::nodes::sampler::PlayFrom;
use bevy_seedling::prelude::{
    AudioSample, EffectsQuery, PlaybackSettings, SampleEffects, SamplePlayer, SamplePriority,
    SpatialBasicNode, SpatialScale, Volume as SeedlingVolume,
};
use bevy_seedling::sample_effects;

use super::model::{
    EngineMixOutput, SOUND_TANK_TURRET_SPIN, SOUND_TANK_TURRET_STOP, TURRET_AUDIO_RANGE,
    TurretAudioOutput,
};
use super::state::ActiveVehicleEngine;
use crate::audio::buses::{EffectsSpatialPool, linear_to_seedling_volume, spatial_sample_priority};
use crate::audio::channels::{
    audible_cutoff_distance, et_local_vehicle_distance_attenuation,
    et_vehicle_distance_attenuation, et_vehicle_spatial_node,
};
use crate::audio::playback::{EmitterMuffleCutoff, SoundLoader};
use crate::audio::scripts::AudioRng;
use crate::render::coords::bevy_to_et_pos;

/// Hysteresis multiplier on active vehicle emitters to prevent rapid cull/respawn flicker at the
/// audible range boundary (matches `audio/playback.rs` and `audio/speakers.rs`).
const VEHICLE_STOP_HYSTERESIS: f32 = 1.12;
/// Gain floor below which a spatial emitter's volume is updated only when it crosses silence.
const GAIN_UPDATE_EPS: f32 = 1e-3;

#[allow(clippy::too_many_arguments)]
fn spawn_vehicle_loop_emitter(
    commands: &mut Commands,
    handle: Handle<AudioSample>,
    pos: Vec3,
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
    // Spawn at volume 0.0 so Firewheel smoothly ramps up from silence with zero start click.
    let effects = sample_effects![(
        et_vehicle_spatial_node(range, 0.0, panning_threshold, cutoff_hz, is_local_vehicle),
        SpatialScale(Vec3::ONE),
    )];
    commands
        .spawn((
            EffectsSpatialPool,
            transform,
            player,
            settings,
            priority,
            EmitterMuffleCutoff(cutoff_hz),
            effects,
        ))
        .id()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_vehicle_oneshot(
    commands: &mut Commands,
    loader: &mut SoundLoader<'_>,
    path: &str,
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
    let Some(handle) = loader.load(path) else {
        return;
    };
    let priority = if is_local_vehicle {
        SamplePriority(100)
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
        EffectsSpatialPool,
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
    entity: Entity,
    pos: Vec3,
    gain: f32,
    speed: f64,
    range: f32,
    panning_threshold: f32,
    cutoff_hz: f32,
    is_local_vehicle: bool,
    emitters: &mut Query<
        (
            &mut Transform,
            &mut PlaybackSettings,
            &mut EmitterMuffleCutoff,
            Option<&SampleEffects>,
        ),
        With<SamplePlayer>,
    >,
    spatial_nodes: &mut Query<&mut SpatialBasicNode>,
) -> bool {
    let Ok((mut tf, mut settings, mut muffle, effects)) = emitters.get_mut(entity) else {
        return false;
    };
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
        && let Ok(mut node) = spatial_nodes.get_effect_mut(effects)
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
    emitters: &mut Query<
        (
            &mut Transform,
            &mut PlaybackSettings,
            &mut EmitterMuffleCutoff,
            Option<&SampleEffects>,
        ),
        With<SamplePlayer>,
    >,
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

    let priority = if is_local_vehicle {
        SamplePriority(100)
    } else {
        dist_et
            .map(|d| spatial_sample_priority(d, range, mix.idle_gain.max(mix.move_gain)))
            .unwrap_or_default()
    };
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
            idle_ent,
            pos_bevy,
            gain,
            speed,
            range,
            effective_pan,
            mix.muffle_cutoff_hz,
            is_local_vehicle,
            emitters,
            spatial_nodes,
        ) {
            entry.handles.idle = None;
        }
    }
    if entry.handles.idle.is_none() && !entry.handles.idle_missing {
        if let Some(handle) = loader.load(&entry.spec.idle_path) {
            let phase = random_loop_phase_secs(loader, rng, &entry.spec.idle_path);
            let ent = spawn_vehicle_loop_emitter(
                commands,
                handle,
                pos_bevy,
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
                move_ent,
                pos_bevy,
                move_gain,
                mix.move_speed,
                range,
                effective_pan,
                mix.muffle_cutoff_hz,
                is_local_vehicle,
                emitters,
                spatial_nodes,
            )
        {
            entry.handles.move_layer = None;
        }
        if entry.handles.move_layer.is_none() {
            if let Some(handle) = loader.load(move_path) {
                let phase = random_loop_phase_secs(loader, rng, move_path);
                let ent = spawn_vehicle_loop_emitter(
                    commands,
                    handle,
                    pos_bevy,
                    range,
                    effective_pan,
                    mix.muffle_cutoff_hz,
                    mix.move_speed,
                    phase,
                    priority,
                    is_local_vehicle,
                );
                entry.handles.move_layer = Some(ent);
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
                roll_ent,
                pos_bevy,
                mix.surface_roll_gain,
                mix.surface_roll_speed,
                range,
                effective_pan,
                mix.muffle_cutoff_hz,
                is_local_vehicle,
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
    emitters: &mut Query<
        (
            &mut Transform,
            &mut PlaybackSettings,
            &mut EmitterMuffleCutoff,
            Option<&SampleEffects>,
        ),
        With<SamplePlayer>,
    >,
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

    if let Some(spin_ent) = entry.handles.turret_spin
        && !update_emitter_params(
            spin_ent,
            pos_bevy,
            turret_out.spin_gain,
            turret_out.spin_speed,
            TURRET_AUDIO_RANGE,
            panning_threshold,
            cutoff_hz,
            is_local_vehicle,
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
        if let Some(handle) = loader.load(spin_path) {
            let phase = random_loop_phase_secs(loader, rng, spin_path);
            let priority = if is_local_vehicle {
                SamplePriority(95)
            } else {
                dist_et
                    .map(|d| spatial_sample_priority(d, TURRET_AUDIO_RANGE, turret_out.spin_gain))
                    .unwrap_or_default()
            };
            let ent = spawn_vehicle_loop_emitter(
                commands,
                handle,
                pos_bevy,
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
