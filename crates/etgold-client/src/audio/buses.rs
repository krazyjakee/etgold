//! Audio mixing buses (`Master`, `Effects`, `Music`, `Voice`, `Ui`), linear/dB gain math,
//! and Firewheel `bevy_seedling` bus/pool routing.

use bevy::prelude::*;
use bevy_seedling::prelude::{
    Connect, MainBus, NodeLabel, PoolLabel, SamplerPool, SpatialBasicNode,
    Volume as SeedlingVolume, VolumeNode,
};
use bevy_seedling::sample_effects;
use serde::{Deserialize, Serialize};

/// Threshold below which linear gain is treated as digital silence (`-inf dB`).
const SILENCE_EPSILON: f32 = 1e-6;

/// Logical audio mixing buses matching Wolfenstein: Enemy Territory user settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum AudioBus {
    Master,
    #[default]
    Effects,
    Music,
    Voice,
    Ui,
}

/// Per-bus normalized volume sliders (`0.0..=1.0`) with effective linear and decibel
/// gain calculation.
#[derive(Resource, Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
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

    /// Computes effective linear gain in `0.0..=1.0` after cascading through [`AudioBus::Master`].
    #[must_use]
    pub fn effective_linear(&self, bus: AudioBus) -> f32 {
        let master = self.get(AudioBus::Master);
        match bus {
            AudioBus::Master => master,
            sub => (master * self.get(sub)).clamp(0.0, 1.0),
        }
    }

    /// Computes effective gain in decibels (`20 * log10(linear)`), returning
    /// `f32::NEG_INFINITY` when silent.
    #[must_use]
    pub fn effective_db(&self, bus: AudioBus) -> f32 {
        linear_to_db(self.effective_linear(bus))
    }

    /// Converts the effective cascaded gain for `bus` into a Firewheel [`SeedlingVolume`].
    #[must_use]
    pub fn effective_seedling_volume(&self, bus: AudioBus) -> SeedlingVolume {
        linear_to_seedling_volume(self.effective_linear(bus))
    }

    /// Converts ONLY the local bus gain (without multiplying by `Master`) into a
    /// Firewheel [`SeedlingVolume`], suitable for sub-bus [`VolumeNode`]s already routed
    /// into [`MainBus`].
    #[must_use]
    pub fn local_bus_seedling_volume(&self, bus: AudioBus) -> SeedlingVolume {
        linear_to_seedling_volume(self.get(bus))
    }
}

/// Converts a linear amplitude gain (`>= 0.0`) to decibels (`20 * log10(gain)`).
#[inline]
#[must_use]
pub fn linear_to_db(linear: f32) -> f32 {
    if !linear.is_finite() || linear <= SILENCE_EPSILON {
        f32::NEG_INFINITY
    } else {
        20.0 * linear.log10()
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

/// Firewheel node label for the `Effects` mixing bus (routes into [`MainBus`]).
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

/// 3D spatialized sampler pool routed to [`EffectsBusNode`].
#[derive(PoolLabel, Debug, Clone, PartialEq, Eq, Hash)]
pub struct EffectsSpatialPool;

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
    // Sub-bus volume nodes connected into MainBus.
    commands
        .spawn((
            EffectsBusNode,
            VolumeNode {
                volume: volumes.local_bus_seedling_volume(AudioBus::Effects),
                ..Default::default()
            },
        ))
        .connect(MainBus);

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
        .connect(MainBus);

    commands
        .spawn((
            UiBusNode,
            VolumeNode {
                volume: volumes.local_bus_seedling_volume(AudioBus::Ui),
                ..Default::default()
            },
        ))
        .connect(MainBus);

    // Sampler pools routed into their respective mixing buses.
    commands
        .spawn(SamplerPool(EffectsBusPool))
        .connect(EffectsBusNode);

    commands
        .spawn((
            SamplerPool(EffectsSpatialPool),
            sample_effects![SpatialBasicNode::default()],
        ))
        .connect(EffectsBusNode);

    commands
        .spawn(SamplerPool(MusicBusPool))
        .connect(MusicBusNode);

    commands
        .spawn(SamplerPool(VoiceBusPool))
        .connect(VoiceBusNode);

    commands
        .spawn((
            SamplerPool(VoiceSpatialPool),
            sample_effects![SpatialBasicNode::default()],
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
    fn audio_bus_volumes_clamp_and_compute_linear_and_db_gains() {
        let mut vols = AudioBusVolumes::default();
        vols.set(AudioBus::Master, 0.5);
        vols.set(AudioBus::Effects, 0.5);
        vols.set(AudioBus::Music, 2.5); // clamped to 1.0
        vols.set(AudioBus::Voice, -0.4); // clamped to 0.0
        vols.set(AudioBus::Ui, f32::NAN); // sanitized to 0.0

        assert!((vols.get(AudioBus::Master) - 0.5).abs() < 1e-6);
        assert!((vols.get(AudioBus::Music) - 1.0).abs() < 1e-6);
        assert_eq!(vols.get(AudioBus::Voice), 0.0);
        assert_eq!(vols.get(AudioBus::Ui), 0.0);

        // Effective cascaded gain: 0.5 * 0.5 = 0.25 -> -12.0412 dB.
        let eff_fx = vols.effective_linear(AudioBus::Effects);
        assert!((eff_fx - 0.25).abs() < 1e-6);
        let eff_fx_db = vols.effective_db(AudioBus::Effects);
        assert!((eff_fx_db - (-12.041_2)).abs() < 1e-3);

        // Master 0.5 -> ~-6.0206 dB.
        assert!((vols.effective_db(AudioBus::Master) - (-6.020_6)).abs() < 1e-3);

        // Silent bus -> -inf dB and zero linear SeedlingVolume.
        assert!(vols.effective_db(AudioBus::Voice).is_infinite());
        assert!(vols.effective_db(AudioBus::Voice).is_sign_negative());
        assert_eq!(
            vols.effective_seedling_volume(AudioBus::Voice).linear(),
            0.0
        );

        // Unity gain: 1.0 -> 0.0 dB.
        vols.set(AudioBus::Master, 1.0);
        vols.set(AudioBus::Effects, 1.0);
        assert!((vols.effective_db(AudioBus::Effects)).abs() < 1e-6);

        let mut gains = AudioMixGains::default();
        assert_eq!(gains.master_factor(), 1.0);
        gains.all_fade = 0.5;
        assert_eq!(gains.master_factor(), 0.5);
        gains.muted = true;
        assert_eq!(gains.master_factor(), 0.0);
    }
}
