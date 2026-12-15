//! Early reflections for sustained vehicle sounds. An engine holding a steady pitch can
//! continuously excite a room's comb filters. Only the input enters this delay line, so
//! even a perfectly periodic engine loop cannot build up a resonant tail.

use bevy::prelude::Component;
use bevy_seedling::prelude::{NodeLabel, SendConfig, SendNode, Volume};
use firewheel::StreamInfo;
use firewheel::channel_config::{ChannelConfig, ChannelCount};
use firewheel::diff::{Diff, Notify, Patch};
use firewheel::event::ProcEvents;
use firewheel::node::{
    AudioNode, AudioNodeInfo, AudioNodeProcessor, ConstructProcessorContext, EmptyConfig,
    NodeError, ProcBuffers, ProcExtra, ProcInfo, ProcStreamCtx, ProcessStatus,
};
use firewheel::param::smoother::SmootherConfig;

#[derive(NodeLabel, Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct VehicleReflectionsBus;

/// Ease changes in enclosure across several 15 Hz probe updates as a vehicle passes a wall.
pub(crate) fn vehicle_loop_send() -> (SendNode, SendConfig) {
    (
        SendNode::new(Volume::SILENT, VehicleReflectionsBus),
        SendConfig {
            smooth_config: SmootherConfig {
                smooth_seconds: 0.20,
                settle_ratio: 0.00075,
            },
            ..Default::default()
        },
    )
}

/// Stereo return for the vehicle loop pool. Room changes only adjust the input sends.
#[derive(Component, Clone, Default, Diff, Patch)]
pub struct VehicleReflectionsNode {
    pub(super) paused: bool,
    pub(super) reset: Notify<()>,
}

impl AudioNode for VehicleReflectionsNode {
    type Configuration = EmptyConfig;

    fn info(&self, _: &EmptyConfig) -> Result<AudioNodeInfo, NodeError> {
        Ok(AudioNodeInfo::new()
            .debug_name("etgold_vehicle_reflections")
            .channel_config(ChannelConfig {
                num_inputs: ChannelCount::STEREO,
                num_outputs: ChannelCount::STEREO,
            }))
    }

    fn construct_processor(
        &self,
        _: &EmptyConfig,
        cx: ConstructProcessorContext,
    ) -> Result<impl AudioNodeProcessor, NodeError> {
        Ok(Reflections::new(
            cx.stream_info.sample_rate.get(),
            self.paused,
        ))
    }
}

// Left/right arrival times in ms and signed gain. Irregular spacing avoids a repeated
// slapback. Absolute gains sum to one, bounding each output by the peak wet input.
const TAPS: [(f32, f32, f32); 5] = [
    (11.3, 16.9, 0.38),
    (23.7, 20.1, 0.26),
    (34.1, 40.7, -0.18),
    (57.9, 51.3, 0.12),
    (79.7, 87.1, -0.06),
];

struct Reflections {
    history: Vec<f32>,
    taps: [(usize, usize, f32); TAPS.len()],
    cursor: usize,
    remaining: usize,
    paused: bool,
}

impl Reflections {
    fn new(rate: u32, paused: bool) -> Self {
        let frames = |ms: f32| ((rate as f32 * ms * 0.001).round() as usize).max(1);
        let taps = TAPS.map(|(l, r, gain)| (frames(l), frames(r), gain));
        let longest = taps.iter().map(|&(l, r, _)| l.max(r)).max().unwrap_or(1);
        Self {
            history: vec![0.0; (longest + 1).next_power_of_two()],
            taps,
            cursor: 0,
            remaining: 0,
            paused,
        }
    }

    fn reset(&mut self) {
        self.history.fill(0.0);
        self.remaining = 0;
    }

    fn tick(&mut self, input: f32) -> (f32, f32) {
        let mask = self.history.len() - 1;
        self.history[self.cursor] = if input.is_finite() { input } else { 0.0 };
        let mut left = 0.0;
        let mut right = 0.0;
        for &(l, r, gain) in &self.taps {
            left += self.history[self.cursor.wrapping_sub(l) & mask] * gain;
            right += self.history[self.cursor.wrapping_sub(r) & mask] * gain;
        }
        self.cursor = (self.cursor + 1) & mask;
        (left, right)
    }
}

impl AudioNodeProcessor for Reflections {
    fn events(&mut self, _: &ProcInfo, events: &mut ProcEvents, _: &mut ProcExtra) {
        for patch in events.drain_patches::<VehicleReflectionsNode>() {
            match patch {
                VehicleReflectionsNodePatch::Paused(value) => self.paused = value,
                VehicleReflectionsNodePatch::Reset(_) => self.reset(),
            }
        }
    }

    fn process(
        &mut self,
        info: &ProcInfo,
        buffers: ProcBuffers,
        _: &mut ProcExtra,
    ) -> ProcessStatus {
        let silent = info.in_silence_mask.all_channels_silent(2);
        if self.paused || (silent && self.remaining == 0) {
            return ProcessStatus::ClearAllOutputs;
        }
        self.remaining = if silent {
            self.remaining.saturating_sub(info.frames)
        } else {
            self.history.len()
        };
        for i in 0..info.frames {
            let mono = (buffers.inputs[0][i] + buffers.inputs[1][i]) * 0.5;
            let (left, right) = self.tick(mono);
            buffers.outputs[0][i] = left;
            buffers.outputs[1][i] = right;
        }
        ProcessStatus::OutputsModified
    }

    fn new_stream(&mut self, stream: &StreamInfo, _: &mut ProcStreamCtx) {
        *self = Self::new(stream.sample_rate.get(), self.paused);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sustained_engine_tone_reflects_without_building_up_and_then_stops() {
        for rate in [44_100, 48_000, 96_000] {
            let mut reflections = Reflections::new(rate, false);
            let mut peak = 0.0_f32;
            for i in 0..rate {
                let phase = std::f32::consts::TAU * 120.0 * i as f32 / rate as f32;
                let (l, r) = reflections.tick(phase.sin());
                assert!(l.abs() <= 1.000_001 && r.abs() <= 1.000_001);
                peak = peak.max(l.abs()).max(r.abs());
            }
            assert!(peak > 0.1, "the engine should still reflect");
            for _ in 0..rate / 10 {
                reflections.tick(0.0);
            }
            for _ in 0..reflections.history.len() {
                assert_eq!(reflections.tick(0.0), (0.0, 0.0));
            }
        }
    }

    #[test]
    fn teleport_clears_pending_reflections() {
        let mut reflections = Reflections::new(48_000, false);
        reflections.tick(1.0);
        reflections.reset();
        for _ in 0..reflections.history.len() {
            assert_eq!(reflections.tick(0.0), (0.0, 0.0));
        }
    }
}
