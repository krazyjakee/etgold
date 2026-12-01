//! Audio mixing buses (`Master`, `Effects`, `Music`, `Voice`, `Ui`), linear/dB gain math,
//! and Firewheel `bevy_seedling` bus/pool routing.

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::Arc;

use bevy::prelude::*;
use bevy_seedling::firewheel::StreamInfo;
use bevy_seedling::firewheel::channel_config::{ChannelConfig, ChannelCount};
use bevy_seedling::firewheel::diff::{Diff, EventQueue, Patch, PatchError, PathBuilder};
use bevy_seedling::firewheel::dsp::coeff_update::{CoeffUpdateFactor, CoeffUpdateMask};
use bevy_seedling::firewheel::dsp::filter::butterworth::Q_BUTTERWORTH_ORD2;
use bevy_seedling::firewheel::dsp::filter::svf::{SvfCoeff, SvfCoeffSimd, SvfStateSimd};
use bevy_seedling::firewheel::event::{ParamData, ProcEvents};
use bevy_seedling::firewheel::node::{
    AudioNode, AudioNodeInfo, AudioNodeProcessor, ConstructProcessorContext, EmptyConfig,
    NodeError, ProcBuffers, ProcExtra, ProcInfo, ProcStreamCtx, ProcessStatus,
};
use bevy_seedling::firewheel::param::smoother::{SmoothedParam, SmootherConfig};
use bevy_seedling::firewheel::sample_resource::{SampleResource, SampleResourceInfo};
use bevy_seedling::prelude::{
    Connect, ItdNode, MainBus, NodeLabel, PoolLabel, PoolSize, SamplerPool, SpatialBasicNode,
    Volume as SeedlingVolume, VolumeNode,
};
use bevy_seedling::sample_effects;
use serde::{Deserialize, Serialize};

use crate::audio::reverb::{reverb_send, spawn_reverb_bus};
use crate::audio::stream::StreamedWav;
use crate::render::fog::{GlobalFogState, SubmersionMedium};

/// Threshold below which linear gain is treated as digital silence (`-inf dB`).
const SILENCE_EPSILON: f32 = 1e-6;
/// Maximum resampled PCM frames analyzed per tap invocation (keeps runtime overhead bounded).
const MAX_TAP_FRAMES: usize = 4096;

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

/// Minimum supported cutoff frequency (Hz) for [`UnderwaterLowpassNode`].
pub const UNDERWATER_FILTER_MIN_HZ: f32 = 120.0;
/// Open-air cutoff frequency (Hz) for [`UnderwaterLowpassNode`] (triggers transparent bypass).
pub const UNDERWATER_FILTER_OPEN_HZ: f32 = 20_000.0;
/// Cutoff above which a settled [`UnderwaterLowpassNode`] returns `ProcessStatus::Bypass`.
pub const UNDERWATER_FILTER_BYPASS_HZ: f32 = 19_500.0;
/// Default smoothing duration (seconds) when sweeping into or out of water.
const UNDERWATER_FILTER_SMOOTH_SECS: f32 = 0.085;

/// Firewheel node label for the underwater lowpass filter inserted after [`EffectsBusNode`].
#[derive(NodeLabel, Debug, Clone, PartialEq, Eq, Hash)]
pub struct EffectsUnderwaterFilter;

/// Firewheel node label for the gentler underwater lowpass filter inserted after [`VoiceBusNode`].
#[derive(NodeLabel, Debug, Clone, PartialEq, Eq, Hash)]
pub struct VoiceUnderwaterFilter;

/// Stereo 2-pole Butterworth SVF low-pass filter used to muffle audio naturally while submerged.
///
/// Sweeps smoothly over ~85 ms on plunge / surface transitions and returns
/// [`ProcessStatus::Bypass`] once settled in open air so dry-land playback has zero DSP overhead.
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct UnderwaterLowpassNode {
    /// Target cutoff frequency in Hz (`UNDERWATER_FILTER_MIN_HZ..=UNDERWATER_FILTER_OPEN_HZ`).
    pub cutoff_hz: f32,
}

impl Default for UnderwaterLowpassNode {
    fn default() -> Self {
        Self {
            cutoff_hz: UNDERWATER_FILTER_OPEN_HZ,
        }
    }
}

impl Diff for UnderwaterLowpassNode {
    fn diff<E: EventQueue>(&self, baseline: &Self, path: PathBuilder, event_queue: &mut E) {
        if (self.cutoff_hz - baseline.cutoff_hz).abs() > 1e-3 {
            event_queue.push_param(ParamData::F32(self.cutoff_hz), path.with(0));
        }
    }
}

impl Patch for UnderwaterLowpassNode {
    type Patch = f32;

    fn patch(data: &ParamData, path: &[u32]) -> Result<Self::Patch, PatchError> {
        match path {
            [0] => data.try_into(),
            _ => Err(PatchError::InvalidPath),
        }
    }

    fn apply(&mut self, patch: Self::Patch) {
        if patch.is_finite() {
            self.cutoff_hz = patch.clamp(UNDERWATER_FILTER_MIN_HZ, UNDERWATER_FILTER_OPEN_HZ);
        }
    }
}

fn underwater_svf_coeff(cutoff_hz: f32, sample_rate_recip: f32) -> SvfCoeffSimd<2> {
    let max_safe_hz = (0.45 / sample_rate_recip.max(1e-7)).min(UNDERWATER_FILTER_OPEN_HZ);
    let hz = cutoff_hz.clamp(UNDERWATER_FILTER_MIN_HZ, max_safe_hz);
    SvfCoeffSimd::splat(SvfCoeff::lowpass_ord2(
        hz,
        Q_BUTTERWORTH_ORD2,
        sample_rate_recip,
    ))
}

impl AudioNode for UnderwaterLowpassNode {
    type Configuration = EmptyConfig;

    fn info(&self, _config: &Self::Configuration) -> Result<AudioNodeInfo, NodeError> {
        Ok(AudioNodeInfo::new()
            .debug_name("etgold_underwater_lowpass")
            .channel_config(ChannelConfig {
                num_inputs: ChannelCount::STEREO,
                num_outputs: ChannelCount::STEREO,
            }))
    }

    fn construct_processor(
        &self,
        _config: &Self::Configuration,
        cx: ConstructProcessorContext,
    ) -> Result<impl AudioNodeProcessor, NodeError> {
        let initial_hz = if self.cutoff_hz.is_finite() {
            self.cutoff_hz
                .clamp(UNDERWATER_FILTER_MIN_HZ, UNDERWATER_FILTER_OPEN_HZ)
        } else {
            UNDERWATER_FILTER_OPEN_HZ
        };
        let recip = cx.stream_info.sample_rate_recip as f32;
        Ok(UnderwaterLowpassProcessor {
            filter: SvfStateSimd::default(),
            coeff: underwater_svf_coeff(initial_hz, recip),
            cutoff_hz: SmoothedParam::new(
                initial_hz,
                UNDERWATER_FILTER_OPEN_HZ - UNDERWATER_FILTER_MIN_HZ,
                SmootherConfig {
                    smooth_seconds: UNDERWATER_FILTER_SMOOTH_SECS,
                    ..Default::default()
                },
                cx.stream_info.sample_rate,
            ),
            coeff_update_mask: CoeffUpdateFactor::DEFAULT.mask(),
            cutoff_changed: false,
        })
    }
}

struct UnderwaterLowpassProcessor {
    filter: SvfStateSimd<2>,
    coeff: SvfCoeffSimd<2>,
    cutoff_hz: SmoothedParam,
    coeff_update_mask: CoeffUpdateMask,
    cutoff_changed: bool,
}

impl UnderwaterLowpassProcessor {
    fn reset(&mut self) {
        self.cutoff_hz.reset_to_target();
        self.filter.reset();
    }
}

impl AudioNodeProcessor for UnderwaterLowpassProcessor {
    fn events(&mut self, _info: &ProcInfo, events: &mut ProcEvents, _extra: &mut ProcExtra) {
        for cutoff in events.drain_patches::<UnderwaterLowpassNode>() {
            if cutoff.is_finite() {
                self.cutoff_changed = true;
                self.cutoff_hz
                    .set_value(cutoff.clamp(UNDERWATER_FILTER_MIN_HZ, UNDERWATER_FILTER_OPEN_HZ));
            }
        }
    }

    fn bypassed(&mut self, _bypassed: bool) {
        self.reset();
    }

    fn process(
        &mut self,
        info: &ProcInfo,
        buffers: ProcBuffers,
        _extra: &mut ProcExtra,
    ) -> ProcessStatus {
        if info.in_silence_mask.all_channels_silent(2) {
            self.reset();
            return ProcessStatus::ClearAllOutputs;
        }
        if !self.cutoff_hz.is_smoothing()
            && self.cutoff_hz.target_value() >= UNDERWATER_FILTER_BYPASS_HZ
        {
            self.filter.reset();
            return ProcessStatus::Bypass;
        }

        let (Some(in_l), Some(in_r)) = (buffers.inputs.first(), buffers.inputs.get(1)) else {
            return ProcessStatus::Bypass;
        };
        let (out_l, rest) = match buffers.outputs.split_first_mut() {
            Some(pair) => pair,
            None => return ProcessStatus::Bypass,
        };
        let Some(out_r) = rest.first_mut() else {
            return ProcessStatus::Bypass;
        };
        let frames = info
            .frames
            .min(in_l.len())
            .min(in_r.len())
            .min(out_l.len())
            .min(out_r.len());

        let recip = info.sample_rate_recip as f32;
        if self.cutoff_hz.is_smoothing() {
            for i in 0..frames {
                let hz = self.cutoff_hz.next_smoothed();
                if self.coeff_update_mask.do_update(i) {
                    self.coeff = underwater_svf_coeff(hz, recip);
                }
                let out = self.filter.process([in_l[i], in_r[i]], &self.coeff);
                out_l[i] = out[0];
                out_r[i] = out[1];
            }
            if self.cutoff_hz.settle() {
                self.coeff = underwater_svf_coeff(self.cutoff_hz.target_value(), recip);
            }
        } else {
            if self.cutoff_changed {
                self.cutoff_changed = false;
                self.coeff = underwater_svf_coeff(self.cutoff_hz.target_value(), recip);
            }
            for i in 0..frames {
                let out = self.filter.process([in_l[i], in_r[i]], &self.coeff);
                out_l[i] = out[0];
                out_r[i] = out[1];
            }
        }

        ProcessStatus::OutputsModified
    }

    fn new_stream(&mut self, stream_info: &StreamInfo, _context: &mut ProcStreamCtx) {
        self.cutoff_hz.update_sample_rate(stream_info.sample_rate);
        self.coeff = underwater_svf_coeff(
            self.cutoff_hz.target_value(),
            stream_info.sample_rate_recip as f32,
        );
    }
}

/// Target `(effects_cutoff_hz, voice_cutoff_hz)` for a given [`SubmersionMedium`].
#[must_use]
pub const fn underwater_filter_cutoffs(medium: SubmersionMedium) -> (f32, f32) {
    match medium {
        SubmersionMedium::None => (UNDERWATER_FILTER_OPEN_HZ, UNDERWATER_FILTER_OPEN_HZ),
        SubmersionMedium::Water => (520.0, 1_250.0),
        SubmersionMedium::Slime => (440.0, 1_100.0),
        SubmersionMedium::Lava => (620.0, 1_350.0),
    }
}

/// Drives [`EffectsUnderwaterFilter`] and [`VoiceUnderwaterFilter`] cutoffs from
/// [`GlobalFogState`] submersion state.
#[allow(clippy::type_complexity)]
pub fn sync_underwater_audio_filter(
    fog: Option<Res<GlobalFogState>>,
    mut effects_filter: Query<&mut UnderwaterLowpassNode, With<EffectsUnderwaterFilter>>,
    mut voice_filter: Query<
        &mut UnderwaterLowpassNode,
        (
            With<VoiceUnderwaterFilter>,
            Without<EffectsUnderwaterFilter>,
        ),
    >,
    mut last_medium: Local<Option<SubmersionMedium>>,
) {
    let medium = fog
        .as_deref()
        .map_or(SubmersionMedium::None, GlobalFogState::active_medium);
    if *last_medium == Some(medium) {
        return;
    }
    *last_medium = Some(medium);
    let (fx_hz, voice_hz) = underwater_filter_cutoffs(medium);
    for mut node in &mut effects_filter {
        node.cutoff_hz = fx_hz;
    }
    for mut node in &mut voice_filter {
        node.cutoff_hz = voice_hz;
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

    // Shared environmental reverb, fed by per-voice sends on the spatial pools below.
    spawn_reverb_bus(&mut commands, EffectsUnderwaterFilter);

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

    // Sampler pools routed into their respective mixing buses.
    commands
        .spawn((
            SamplerPool(EffectsBusPool),
            PoolSize(4..=32),
            sample_effects![reverb_send()],
        ))
        .connect(EffectsBusNode);

    commands
        .spawn((
            SamplerPool(EffectsSpatialPool),
            PoolSize(8..=64),
            sample_effects![
                reverb_send(),
                SpatialBasicNode::default(),
                ItdNode::default()
            ],
        ))
        .connect(EffectsBusNode);

    commands
        .spawn((
            SamplerPool(AmbientSpatialPool),
            PoolSize(4..=32),
            sample_effects![reverb_send(), SpatialBasicNode::default()],
        ))
        .connect(EffectsBusNode);

    commands
        .spawn(SamplerPool(MusicBusPool))
        .connect(MusicBusNode);

    commands
        .spawn((
            SamplerPool(VoiceBusPool),
            PoolSize(4..=32),
            sample_effects![reverb_send()],
        ))
        .connect(VoiceBusNode);

    commands
        .spawn((
            SamplerPool(VoiceSpatialPool),
            PoolSize(4..=16),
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

/// Measured PCM output energy for a single mixing bus.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AudioBusEnergy {
    /// Maximum absolute sample amplitude observed on this bus (`0.0..`).
    pub peak: f32,
    /// Root-mean-square amplitude across all observed samples on this bus.
    pub rms: f32,
    /// Total PCM sample values mixed through this bus.
    pub samples: u64,
    /// Total playback events routed into this bus.
    pub events: u64,
    sum_squares: f64,
}

impl AudioBusEnergy {
    /// Returns `true` when non-silent PCM energy has reached this bus.
    #[must_use]
    pub fn is_audible(&self) -> bool {
        self.samples > 0 && self.rms > SILENCE_EPSILON && self.peak > SILENCE_EPSILON
    }

    fn accumulate(&mut self, samples: &[f32], gain: f32) {
        self.events += 1;
        if samples.is_empty() {
            return;
        }
        let g = if gain.is_finite() && gain > 0.0 {
            gain
        } else {
            0.0
        };
        let mut local_peak = self.peak;
        let mut local_sq = 0.0f64;
        for &raw in samples {
            let scaled = if raw.is_finite() { raw * g } else { 0.0 };
            let abs = scaled.abs();
            if abs > local_peak {
                local_peak = abs;
            }
            local_sq += f64::from(scaled) * f64::from(scaled);
        }
        self.peak = local_peak;
        self.samples += samples.len() as u64;
        self.sum_squares += local_sq;
        self.rms = (self.sum_squares / self.samples as f64).sqrt() as f32;
    }

    fn accumulate_cached(&mut self, stats: CachedWavStats, gain: f32) {
        self.events += 1;
        if stats.samples == 0 {
            return;
        }
        let g = if gain.is_finite() && gain > 0.0 {
            gain
        } else {
            0.0
        };
        let scaled_peak = stats.peak * g;
        if scaled_peak > self.peak {
            self.peak = scaled_peak;
        }
        let g64 = f64::from(g);
        self.samples += stats.samples;
        self.sum_squares += stats.sum_squares * g64 * g64;
        self.rms = (self.sum_squares / self.samples as f64).sqrt() as f32;
    }
}

/// Cached unit-gain PCM statistics for a decoded WAV path + output rate.
#[derive(Debug, Clone, Copy)]
struct CachedWavStats {
    peak: f32,
    sum_squares: f64,
    samples: u64,
}

/// Diagnostic energy tap verifying non-silent PCM frames reach `Music`, `Effects`, `Voice`, `Ui`,
/// and `Master` buses through [`StreamedWav`], [`AudioBusVolumes`], and [`AudioMixGains`].
#[derive(Resource, Debug, Clone, Default)]
pub struct AudioBusEnergyTracker {
    pub master: AudioBusEnergy,
    pub effects: AudioBusEnergy,
    pub music: AudioBusEnergy,
    pub voice: AudioBusEnergy,
    pub ui: AudioBusEnergy,
    wav_stats_cache: HashMap<(String, u32), Option<CachedWavStats>>,
}

impl AudioBusEnergyTracker {
    /// Computes the cascaded linear output gain for `bus` matching the live Firewheel graph.
    #[must_use]
    pub fn effective_bus_gain(
        bus: AudioBus,
        volumes: &AudioBusVolumes,
        gains: &AudioMixGains,
    ) -> f32 {
        let master = volumes.get(AudioBus::Master) * gains.master_factor();
        match bus {
            AudioBus::Master => master.clamp(0.0, 1.0),
            AudioBus::Music => {
                (master * volumes.get(AudioBus::Music) * gains.music_fade.clamp(0.0, 1.0))
                    .clamp(0.0, 1.0)
            }
            sub => (master * volumes.get(sub)).clamp(0.0, 1.0),
        }
    }

    /// Returns a copy of the measured energy statistics for `bus`.
    #[must_use]
    pub const fn energy(&self, bus: AudioBus) -> AudioBusEnergy {
        match bus {
            AudioBus::Master => self.master,
            AudioBus::Effects => self.effects,
            AudioBus::Music => self.music,
            AudioBus::Voice => self.voice,
            AudioBus::Ui => self.ui,
        }
    }

    /// Returns `true` when all four sub-buses (`Effects`, `Music`, `Voice`, `Ui`) and `Master`
    /// have received non-silent PCM frames.
    #[must_use]
    pub fn all_sub_buses_audible(&self) -> bool {
        self.master.is_audible()
            && self.effects.is_audible()
            && self.music.is_audible()
            && self.voice.is_audible()
            && self.ui.is_audible()
    }

    /// Resets all accumulated bus energy metrics.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Mixes `samples` through `bus` using `source_gain`, [`AudioBusVolumes`], and
    /// [`AudioMixGains`], updating both `bus` and [`AudioBus::Master`].
    pub fn tap_pcm_samples(
        &mut self,
        bus: AudioBus,
        samples: &[f32],
        source_gain: f32,
        volumes: &AudioBusVolumes,
        gains: &AudioMixGains,
    ) -> AudioBusEnergy {
        let src = if source_gain.is_finite() {
            source_gain.clamp(0.0, 4.0)
        } else {
            0.0
        };
        let total_gain = src * Self::effective_bus_gain(bus, volumes, gains);
        let slot = match bus {
            AudioBus::Master => &mut self.master,
            AudioBus::Effects => &mut self.effects,
            AudioBus::Music => &mut self.music,
            AudioBus::Voice => &mut self.voice,
            AudioBus::Ui => &mut self.ui,
        };
        slot.accumulate(samples, total_gain);
        let measured = *slot;
        if bus != AudioBus::Master {
            self.master.accumulate(samples, total_gain);
        }
        measured
    }

    /// Decodes and resamples raw PCM WAV bytes via [`StreamedWav`] and records output energy on
    /// `bus` (and [`AudioBus::Master`]).
    pub fn tap_wav_bytes(
        &mut self,
        bus: AudioBus,
        wav_bytes: Arc<[u8]>,
        out_rate: NonZeroU32,
        source_gain: f32,
        volumes: &AudioBusVolumes,
        gains: &AudioMixGains,
    ) -> Option<AudioBusEnergy> {
        let res = StreamedWav::new(wav_bytes, out_rate)?;
        let frames = (res.len_frames() as usize).min(MAX_TAP_FRAMES);
        if frames == 0 {
            return None;
        }
        let channels = res.num_channels().get().clamp(1, 2);
        let mut ch0 = vec![0.0f32; frames];
        let mut ch1 = vec![0.0f32; frames];
        let filled = if channels == 1 {
            res.fill_buffers(&mut [&mut ch0[..]], 0..frames, 0)
        } else {
            res.fill_buffers(&mut [&mut ch0[..], &mut ch1[..]], 0..frames, 0)
        };
        if filled == 0 {
            return None;
        }
        let mut interleaved = Vec::with_capacity(filled * channels);
        for i in 0..filled {
            interleaved.push(ch0[i]);
            if channels == 2 {
                interleaved.push(ch1[i]);
            }
        }
        Some(self.tap_pcm_samples(bus, &interleaved, source_gain, volumes, gains))
    }

    /// Cached variant of [`Self::tap_wav_bytes`] keyed by `(path, out_rate)` so repeated taps
    /// of the same VFS sound never re-decompress or re-resample the `.wav` file.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn tap_cached_or_decode_wav<F>(
        &mut self,
        path: &str,
        bus: AudioBus,
        out_rate: NonZeroU32,
        source_gain: f32,
        volumes: &AudioBusVolumes,
        gains: &AudioMixGains,
        read_bytes: F,
    ) -> Option<AudioBusEnergy>
    where
        F: FnOnce() -> Option<Arc<[u8]>>,
    {
        let key = (path.to_owned(), out_rate.get());
        let stats = if let Some(&cached) = self.wav_stats_cache.get(&key) {
            cached?
        } else {
            let computed = read_bytes().and_then(|wav_bytes| {
                let res = StreamedWav::new(wav_bytes, out_rate)?;
                let frames = (res.len_frames() as usize).min(MAX_TAP_FRAMES);
                if frames == 0 {
                    return None;
                }
                let channels = res.num_channels().get().clamp(1, 2);
                let mut ch0 = vec![0.0f32; frames];
                let mut ch1 = vec![0.0f32; frames];
                let filled = if channels == 1 {
                    res.fill_buffers(&mut [&mut ch0[..]], 0..frames, 0)
                } else {
                    res.fill_buffers(&mut [&mut ch0[..], &mut ch1[..]], 0..frames, 0)
                };
                if filled == 0 {
                    return None;
                }
                let mut peak = 0.0f32;
                let mut sum_squares = 0.0f64;
                for i in 0..filled {
                    let s0 = if ch0[i].is_finite() { ch0[i] } else { 0.0 };
                    peak = peak.max(s0.abs());
                    sum_squares += f64::from(s0) * f64::from(s0);
                    if channels == 2 {
                        let s1 = if ch1[i].is_finite() { ch1[i] } else { 0.0 };
                        peak = peak.max(s1.abs());
                        sum_squares += f64::from(s1) * f64::from(s1);
                    }
                }
                Some(CachedWavStats {
                    peak,
                    sum_squares,
                    samples: (filled * channels) as u64,
                })
            });
            self.wav_stats_cache.insert(key, computed);
            computed?
        };
        let src = if source_gain.is_finite() {
            source_gain.clamp(0.0, 4.0)
        } else {
            0.0
        };
        let total_gain = src * Self::effective_bus_gain(bus, volumes, gains);
        let slot = match bus {
            AudioBus::Master => &mut self.master,
            AudioBus::Effects => &mut self.effects,
            AudioBus::Music => &mut self.music,
            AudioBus::Voice => &mut self.voice,
            AudioBus::Ui => &mut self.ui,
        };
        slot.accumulate_cached(stats, total_gain);
        let measured = *slot;
        if bus != AudioBus::Master {
            self.master.accumulate_cached(stats, total_gain);
        }
        Some(measured)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_sine_wav(channels: u16, rate: u32, frames: usize, freq_hz: f32, amp: f32) -> Vec<u8> {
        let mut samples = Vec::with_capacity(frames * usize::from(channels));
        for i in 0..frames {
            let t = i as f32 / rate as f32;
            let s = ((2.0 * std::f32::consts::PI * freq_hz * t).sin() * amp * 32767.0) as i16;
            for _ in 0..channels {
                samples.push(s);
            }
        }
        let data_len = (samples.len() * 2) as u32;
        let mut v = Vec::new();
        v.extend_from_slice(b"RIFF");
        v.extend_from_slice(&(36 + data_len).to_le_bytes());
        v.extend_from_slice(b"WAVEfmt ");
        v.extend_from_slice(&16u32.to_le_bytes());
        v.extend_from_slice(&1u16.to_le_bytes());
        v.extend_from_slice(&channels.to_le_bytes());
        v.extend_from_slice(&rate.to_le_bytes());
        v.extend_from_slice(&(rate * u32::from(channels) * 2).to_le_bytes());
        v.extend_from_slice(&(channels * 2).to_le_bytes());
        v.extend_from_slice(&16u16.to_le_bytes());
        v.extend_from_slice(b"data");
        v.extend_from_slice(&data_len.to_le_bytes());
        for s in samples {
            v.extend_from_slice(&s.to_le_bytes());
        }
        v
    }

    #[test]
    fn audio_bus_energy_tracker_verifies_all_four_buses_and_respects_mute() {
        let vols = AudioBusVolumes::default();
        let gains = AudioMixGains::default();
        let out_rate = NonZeroU32::new(48_000).unwrap();
        let wav: Arc<[u8]> = test_sine_wav(2, 22_050, 441, 440.0, 0.5).into();

        let mut tracker = AudioBusEnergyTracker::default();
        assert!(!tracker.all_sub_buses_audible());

        for bus in [
            AudioBus::Music,
            AudioBus::Effects,
            AudioBus::Voice,
            AudioBus::Ui,
        ] {
            let energy = tracker
                .tap_wav_bytes(bus, Arc::clone(&wav), out_rate, 1.0, &vols, &gains)
                .expect("valid sine wav should decode");
            assert!(
                energy.is_audible(),
                "bus {bus:?} should have non-zero energy"
            );
            assert!(energy.peak > 0.1 && energy.rms > 0.05);
        }
        assert!(tracker.all_sub_buses_audible());
        assert_eq!(tracker.energy(AudioBus::Master).events, 4);

        // Muting the master bus must result in zero PCM energy.
        let mut muted_tracker = AudioBusEnergyTracker::default();
        let muted = AudioMixGains {
            muted: true,
            ..AudioMixGains::default()
        };
        let energy = muted_tracker
            .tap_wav_bytes(AudioBus::Music, wav, out_rate, 1.0, &vols, &muted)
            .expect("valid sine wav should decode when muted");
        assert!(!energy.is_audible());
        assert_eq!(energy.peak, 0.0);
        assert_eq!(energy.rms, 0.0);
    }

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

    #[test]
    fn underwater_lowpass_node_diffs_patches_and_selects_medium_cutoffs() {
        let mut node = UnderwaterLowpassNode::default();
        let baseline = node;
        let (fx_water, voice_water) = underwater_filter_cutoffs(SubmersionMedium::Water);
        assert!(fx_water < voice_water && voice_water < UNDERWATER_FILTER_BYPASS_HZ);
        assert_eq!(
            underwater_filter_cutoffs(SubmersionMedium::None),
            (UNDERWATER_FILTER_OPEN_HZ, UNDERWATER_FILTER_OPEN_HZ)
        );

        node.cutoff_hz = fx_water;
        let mut events = Vec::new();
        node.diff(&baseline, PathBuilder::default(), &mut events);
        assert_eq!(events.len(), 1);

        let mut patched = baseline;
        let patch = UnderwaterLowpassNode::patch_event(&events[0]).expect("valid patch");
        patched.apply(patch);
        assert!((patched.cutoff_hz - fx_water).abs() < 1e-3);
    }
}
