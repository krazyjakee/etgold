//! Underwater lowpass stage after the effects and voice buses: a stereo Butterworth SVF that
//! muffles audio while submerged and bypasses itself in open air.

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
use bevy_seedling::prelude::NodeLabel;

use crate::render::fog::{GlobalFogState, SubmersionMedium};

/// Minimum supported cutoff frequency (Hz) for [`UnderwaterLowpassNode`].
const UNDERWATER_FILTER_MIN_HZ: f32 = 120.0;
/// Open-air cutoff frequency (Hz) for [`UnderwaterLowpassNode`] (triggers transparent bypass).
const UNDERWATER_FILTER_OPEN_HZ: f32 = 20_000.0;
/// Cutoff above which a settled [`UnderwaterLowpassNode`] returns `ProcessStatus::Bypass`.
const UNDERWATER_FILTER_BYPASS_HZ: f32 = 19_500.0;
/// Default smoothing duration (seconds) when sweeping into or out of water.
const UNDERWATER_FILTER_SMOOTH_SECS: f32 = 0.085;

/// Firewheel node label of the effects bus underwater lowpass ([`super::EffectsBusNode`]).
#[derive(NodeLabel, Debug, Clone, PartialEq, Eq, Hash)]
pub struct EffectsUnderwaterFilter;

/// Firewheel node label of the gentler voice bus underwater lowpass ([`super::VoiceBusNode`]).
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

#[cfg(test)]
mod tests {
    use super::*;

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
