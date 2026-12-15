//! Audio mixing buses (`Master`, `Effects`, `Music`, `Voice`, `Ui`), their volumes, and the
//! Firewheel `bevy_seedling` bus / sampler-pool graph.

mod energy;
mod underwater;

use bevy::prelude::*;
use bevy_seedling::prelude::{
    Connect, ItdNode, MainBus, NodeLabel, PoolLabel, PoolSize, SamplePriority, SamplerPool,
    SpatialBasicNode, Volume as SeedlingVolume, VolumeNode,
};
use bevy_seedling::sample_effects;

pub use energy::{AudioBusEnergy, AudioBusEnergyTracker};
pub use underwater::{
    EffectsUnderwaterFilter, UnderwaterLowpassNode, VoiceUnderwaterFilter,
    sync_underwater_audio_filter, underwater_filter_cutoffs,
};

use crate::audio::channels::et_distance_gain;
use crate::audio::reverb::{reverb_send, spawn_reverb_bus, vehicle_loop_send};

/// Threshold below which linear gain is treated as digital silence.
const SILENCE_EPSILON: f32 = 1e-6;

/// Minimum pre-allocated voices for [`EffectsSpatialPool`].
pub const EFFECTS_SPATIAL_POOL_MIN_VOICES: usize = 2;

/// Maximum simultaneous voices for [`EffectsSpatialPool`] (one-shot and entity combat SFX).
pub const EFFECTS_SPATIAL_POOL_MAX_VOICES: usize = 64;

/// Minimum pre-allocated voices for [`VehicleSpatialPool`].
pub const VEHICLE_SPATIAL_POOL_MIN_VOICES: usize = 1;

/// Maximum simultaneous engine, turret and track loops within earshot.
pub const VEHICLE_SPATIAL_POOL_MAX_VOICES: usize = 32;

/// Minimum pre-allocated voices for [`DistantSpatialPool`].
pub const DISTANT_SPATIAL_POOL_MIN_VOICES: usize = 1;

/// Maximum simultaneous voices for [`DistantSpatialPool`] (far gunfire, explosions and far
/// engine loops of native servers).
pub const DISTANT_SPATIAL_POOL_MAX_VOICES: usize = 24;

/// Maximum new spatial combat/entity sound spawns accepted in a single frame before more distant
/// spawns are dropped so 64–128 player firefights cannot saturate [`EffectsSpatialPool`] and evict
/// close combat audio.
pub const MAX_SPATIAL_SPAWNS_PER_FRAME: usize = 16;

/// Priority assigned to a spatial emitter (`0..=100`) from its ET distance attenuation and linear
/// gain so closer, louder combat audio is never evicted by distant sounds when a spatial pool is
/// saturated.
#[must_use]
pub fn spatial_sample_priority(distance: f32, range: f32, volume: f32) -> SamplePriority {
    if !distance.is_finite() || !volume.is_finite() {
        return SamplePriority(0);
    }
    let gain = et_distance_gain(distance, range) * volume.clamp(0.0, 1.0);
    SamplePriority((gain * 100.0).round().clamp(0.0, 100.0) as i32)
}

/// Logical audio mixing buses matching Wolfenstein: Enemy Territory user settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AudioBus {
    Master,
    #[default]
    Effects,
    Music,
    Voice,
    Ui,
}

/// Per-bus normalized volume sliders (`0.0..=1.0`).
#[derive(Resource, Debug, Clone, Copy, PartialEq)]
pub struct AudioBusVolumes {
    pub master: f32,
    pub effects: f32,
    pub music: f32,
    pub voice: f32,
    pub ui: f32,
}

impl Default for AudioBusVolumes {
    fn default() -> Self {
        Self {
            master: 1.0,
            effects: 0.85,
            music: 0.60,
            voice: 0.90,
            ui: 0.80,
        }
    }
}

impl AudioBusVolumes {
    /// Returns the raw clamped slider value (`0.0..=1.0`) for `bus`.
    #[must_use]
    pub fn get(&self, bus: AudioBus) -> f32 {
        let raw = match bus {
            AudioBus::Master => self.master,
            AudioBus::Effects => self.effects,
            AudioBus::Music => self.music,
            AudioBus::Voice => self.voice,
            AudioBus::Ui => self.ui,
        };
        raw.clamp(0.0, 1.0)
    }

    /// Sets the volume slider for `bus`, clamping to `0.0..=1.0`.
    pub fn set(&mut self, bus: AudioBus, value: f32) {
        let clamped = if value.is_finite() {
            value.clamp(0.0, 1.0)
        } else {
            0.0
        };
        match bus {
            AudioBus::Master => self.master = clamped,
            AudioBus::Effects => self.effects = clamped,
            AudioBus::Music => self.music = clamped,
            AudioBus::Voice => self.voice = clamped,
            AudioBus::Ui => self.ui = clamped,
        }
    }

    /// Converts ONLY the local bus gain (without multiplying by `Master`) into a
    /// Firewheel [`SeedlingVolume`], suitable for sub-bus [`VolumeNode`]s already routed
    /// into [`MainBus`].
    #[must_use]
    pub fn local_bus_seedling_volume(&self, bus: AudioBus) -> SeedlingVolume {
        linear_to_seedling_volume(self.get(bus))
    }
}

/// Converts a linear gain (`0.0..=1.0`) to a Firewheel [`SeedlingVolume`].
#[inline]
#[must_use]
pub fn linear_to_seedling_volume(linear: f32) -> SeedlingVolume {
    if !linear.is_finite() || linear <= SILENCE_EPSILON {
        SeedlingVolume::SILENT
    } else {
        SeedlingVolume::Linear(linear.clamp(0.0, 1.0))
    }
}

/// Runtime gain multipliers on top of [`AudioBusVolumes`]: focus/minimize muting
/// (`s_muteWhenUnfocused` / `s_muteWhenMinimized`), the music stream fade (`mu_fade`,
/// `mu_start` fade-in) and the global fade (`snd_fade`).
#[derive(Resource, Debug, Clone, Copy, PartialEq)]
pub struct AudioMixGains {
    /// Output muted (window unfocused / minimized).
    pub muted: bool,
    /// Music stream fade `0..=1`.
    pub music_fade: f32,
    /// Global fade `0..=1`.
    pub all_fade: f32,
}

impl Default for AudioMixGains {
    fn default() -> Self {
        Self {
            muted: false,
            music_fade: 1.0,
            all_fade: 1.0,
        }
    }
}

impl AudioMixGains {
    /// Linear gain applied to the main bus on top of `s_volume`.
    #[must_use]
    pub fn master_factor(&self) -> f32 {
        if self.muted {
            0.0
        } else {
            self.all_fade.clamp(0.0, 1.0)
        }
    }
}

/// Firewheel node label for the `Effects` mixing bus (routes into [`EffectsUnderwaterFilter`]).
#[derive(NodeLabel, Debug, Clone, PartialEq, Eq, Hash)]
pub struct EffectsBusNode;

/// Firewheel node label for the `Music` mixing bus (routes into [`MainBus`]).
#[derive(NodeLabel, Debug, Clone, PartialEq, Eq, Hash)]
pub struct MusicBusNode;

/// Firewheel node label for the `Voice` mixing bus (routes into [`MainBus`]).
#[derive(NodeLabel, Debug, Clone, PartialEq, Eq, Hash)]
pub struct VoiceBusNode;

/// Firewheel node label for the `Ui` mixing bus (routes into [`MainBus`]).
#[derive(NodeLabel, Debug, Clone, PartialEq, Eq, Hash)]
pub struct UiBusNode;

/// Non-spatial sampler pool routed to [`EffectsBusNode`].
#[derive(PoolLabel, Debug, Clone, PartialEq, Eq, Hash)]
pub struct EffectsBusPool;

/// 3D spatialized sampler pool routed to [`EffectsBusNode`] for one-shot and entity combat SFX.
#[derive(PoolLabel, Debug, Clone, PartialEq, Eq, Hash)]
pub struct EffectsSpatialPool;

/// Continuous vehicle sounds have their own voices and a non-recursive reflection send.
#[derive(PoolLabel, Debug, Clone, PartialEq, Eq, Hash)]
pub struct VehicleSpatialPool;

/// Brief vehicle cues keep the full room tail even when every engine voice is busy.
#[derive(PoolLabel, Debug, Clone, PartialEq, Eq, Hash)]
pub struct VehicleOneShotPool;

/// Dedicated 3D spatialized sampler pool routed to [`EffectsBusNode`] for the far-field battle
/// layer (`audio/distant`): distant gunfire, explosions and engine loops can never steal a voice
/// from close combat or a nearby engine.
#[derive(PoolLabel, Debug, Clone, PartialEq, Eq, Hash)]
pub struct DistantSpatialPool;

/// Dedicated 3D spatialized sampler pool routed to [`EffectsBusNode`] for map `.sps` ambient
/// looping speakers so ambient loops can never starve spatial combat SFX voices.
#[derive(PoolLabel, Debug, Clone, PartialEq, Eq, Hash)]
pub struct AmbientSpatialPool;

/// Non-spatial sampler pool routed to [`MusicBusNode`].
#[derive(PoolLabel, Debug, Clone, PartialEq, Eq, Hash)]
pub struct MusicBusPool;

/// Non-spatial sampler pool routed to [`VoiceBusNode`] (team radio / global vsay).
#[derive(PoolLabel, Debug, Clone, PartialEq, Eq, Hash)]
pub struct VoiceBusPool;

/// 3D spatialized sampler pool routed to [`VoiceBusNode`] (proximity vsay).
#[derive(PoolLabel, Debug, Clone, PartialEq, Eq, Hash)]
pub struct VoiceSpatialPool;

/// Non-spatial sampler pool routed to [`UiBusNode`].
#[derive(PoolLabel, Debug, Clone, PartialEq, Eq, Hash)]
pub struct UiBusPool;

/// Startup system spawning ETGold's Firewheel bus [`VolumeNode`]s and per-bus [`SamplerPool`]s,
/// all routed into [`MainBus`].
pub fn setup_audio_buses(mut commands: Commands, volumes: Res<AudioBusVolumes>) {
    // Underwater lowpass filter stages (transparent bypass in air, muffled while submerged).
    commands
        .spawn((EffectsUnderwaterFilter, UnderwaterLowpassNode::default()))
        .connect(MainBus);

    commands
        .spawn((VoiceUnderwaterFilter, UnderwaterLowpassNode::default()))
        .connect(MainBus);

    // Shared environmental reverb, fed by per-voice sends on combat/vehicle/voice pools and
    // returned through EffectsBusNode so it obeys s_sfxVolume and the underwater lowpass.
    spawn_reverb_bus(&mut commands, EffectsBusNode);

    // Sub-bus volume nodes into MainBus (Effects and Voice pass through underwater filters).
    commands
        .spawn((
            EffectsBusNode,
            VolumeNode {
                volume: volumes.local_bus_seedling_volume(AudioBus::Effects),
                ..Default::default()
            },
        ))
        .connect(EffectsUnderwaterFilter);

    commands
        .spawn((
            MusicBusNode,
            VolumeNode {
                volume: volumes.local_bus_seedling_volume(AudioBus::Music),
                ..Default::default()
            },
        ))
        .connect(MainBus);

    commands
        .spawn((
            VoiceBusNode,
            VolumeNode {
                volume: volumes.local_bus_seedling_volume(AudioBus::Voice),
                ..Default::default()
            },
        ))
        .connect(VoiceUnderwaterFilter);

    commands
        .spawn((
            UiBusNode,
            VolumeNode {
                volume: volumes.local_bus_seedling_volume(AudioBus::Ui),
                ..Default::default()
            },
        ))
        .connect(MainBus);

    commands
        .spawn((
            SamplerPool(EffectsBusPool),
            PoolSize(2..=32),
            sample_effects![VolumeNode::default(), reverb_send()],
        ))
        .connect(EffectsBusNode);

    commands
        .spawn((
            SamplerPool(EffectsSpatialPool),
            PoolSize(EFFECTS_SPATIAL_POOL_MIN_VOICES..=EFFECTS_SPATIAL_POOL_MAX_VOICES),
            sample_effects![
                reverb_send(),
                SpatialBasicNode::default(),
                ItdNode::default()
            ],
        ))
        .connect(EffectsBusNode);

    commands
        .spawn((
            SamplerPool(VehicleSpatialPool),
            PoolSize(VEHICLE_SPATIAL_POOL_MIN_VOICES..=VEHICLE_SPATIAL_POOL_MAX_VOICES),
            sample_effects![
                vehicle_loop_send(),
                SpatialBasicNode::default(),
                ItdNode::default()
            ],
        ))
        .connect(EffectsBusNode);

    commands
        .spawn((
            SamplerPool(VehicleOneShotPool),
            PoolSize(1..=8),
            sample_effects![
                reverb_send(),
                SpatialBasicNode::default(),
                ItdNode::default()
            ],
        ))
        .connect(EffectsBusNode);

    // Distant far-field samples already carry baked outdoor echoes and distance rolloff;
    // keep them dry so they never excite the local room reverb.
    commands
        .spawn((
            SamplerPool(DistantSpatialPool),
            PoolSize(DISTANT_SPATIAL_POOL_MIN_VOICES..=DISTANT_SPATIAL_POOL_MAX_VOICES),
            sample_effects![SpatialBasicNode::default()],
        ))
        .connect(EffectsBusNode);

    // Map `.sps` ambient loops (wind, water, hum, transformers, crickets) stay dry so continuous
    // steady-state tones never drive Freeverb's comb filters into feedback-like ringing.
    commands
        .spawn((
            SamplerPool(AmbientSpatialPool),
            PoolSize(1..=32),
            sample_effects![SpatialBasicNode::default()],
        ))
        .connect(EffectsBusNode);

    commands
        .spawn(SamplerPool(MusicBusPool))
        .connect(MusicBusNode);

    commands
        .spawn((
            SamplerPool(VoiceBusPool),
            PoolSize(1..=32),
            sample_effects![VolumeNode::default(), reverb_send()],
        ))
        .connect(VoiceBusNode);

    commands
        .spawn((
            SamplerPool(VoiceSpatialPool),
            PoolSize(1..=16),
            sample_effects![
                reverb_send(),
                SpatialBasicNode::default(),
                ItdNode::default()
            ],
        ))
        .connect(VoiceBusNode);

    commands.spawn(SamplerPool(UiBusPool)).connect(UiBusNode);
}

/// Synchronizes [`AudioBusVolumes`] onto [`MainBus`] and each sub-bus [`VolumeNode`]
/// whenever volumes change.
#[allow(clippy::type_complexity)]
pub fn sync_bus_volumes(
    volumes: Res<AudioBusVolumes>,
    gains: Res<AudioMixGains>,
    mut main_bus: Query<&mut VolumeNode, With<MainBus>>,
    mut effects_bus: Query<&mut VolumeNode, (With<EffectsBusNode>, Without<MainBus>)>,
    mut music_bus: Query<
        &mut VolumeNode,
        (
            With<MusicBusNode>,
            Without<MainBus>,
            Without<EffectsBusNode>,
        ),
    >,
    mut voice_bus: Query<
        &mut VolumeNode,
        (
            With<VoiceBusNode>,
            Without<MainBus>,
            Without<EffectsBusNode>,
            Without<MusicBusNode>,
        ),
    >,
    mut ui_bus: Query<
        &mut VolumeNode,
        (
            With<UiBusNode>,
            Without<MainBus>,
            Without<EffectsBusNode>,
            Without<MusicBusNode>,
            Without<VoiceBusNode>,
        ),
    >,
) {
    if !volumes.is_changed() && !gains.is_changed() {
        return;
    }

    for mut node in &mut main_bus {
        node.volume =
            linear_to_seedling_volume(volumes.get(AudioBus::Master) * gains.master_factor());
    }
    for mut node in &mut effects_bus {
        node.volume = volumes.local_bus_seedling_volume(AudioBus::Effects);
    }
    for mut node in &mut music_bus {
        node.volume = linear_to_seedling_volume(
            volumes.get(AudioBus::Music) * gains.music_fade.clamp(0.0, 1.0),
        );
    }
    for mut node in &mut voice_bus {
        node.volume = volumes.local_bus_seedling_volume(AudioBus::Voice);
    }
    for mut node in &mut ui_bus {
        node.volume = volumes.local_bus_seedling_volume(AudioBus::Ui);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_bus_volumes_clamp_and_mix_gains_scale_master() {
        let mut vols = AudioBusVolumes::default();
        vols.set(AudioBus::Master, 0.5);
        vols.set(AudioBus::Music, 2.5); // clamped to 1.0
        vols.set(AudioBus::Voice, -0.4); // clamped to 0.0
        vols.set(AudioBus::Ui, f32::NAN); // sanitized to 0.0

        assert!((vols.get(AudioBus::Master) - 0.5).abs() < 1e-6);
        assert!((vols.get(AudioBus::Music) - 1.0).abs() < 1e-6);
        assert_eq!(vols.get(AudioBus::Voice), 0.0);
        assert_eq!(vols.get(AudioBus::Ui), 0.0);
        assert_eq!(
            vols.local_bus_seedling_volume(AudioBus::Voice).linear(),
            0.0
        );

        let mut gains = AudioMixGains::default();
        assert_eq!(gains.master_factor(), 1.0);
        gains.all_fade = 0.5;
        assert_eq!(gains.master_factor(), 0.5);
        gains.muted = true;
        assert_eq!(gains.master_factor(), 0.0);
    }

    #[test]
    fn spatial_sample_priority_orders_closer_louder_sounds_above_distant_ones() {
        let close = spatial_sample_priority(50.0, 1250.0, 1.0);
        let mid = spatial_sample_priority(625.0, 1250.0, 1.0);
        let far = spatial_sample_priority(1200.0, 1250.0, 1.0);
        let silent = spatial_sample_priority(5000.0, 1250.0, 1.0);
        let quiet_close = spatial_sample_priority(50.0, 1250.0, 0.25);

        assert_eq!(close, SamplePriority(100));
        assert!(close > mid && mid > far && far > silent);
        assert_eq!(silent, SamplePriority(0));
        assert!(close > quiet_close);
        assert_eq!(
            spatial_sample_priority(f32::NAN, 1250.0, 1.0),
            SamplePriority(0)
        );
        assert_eq!(
            spatial_sample_priority(10.0, 1250.0, f32::NAN),
            SamplePriority(0)
        );
    }
}
