//! Lock-free tap of the Firewheel main bus feeding the capture WAV ([`CaptureTapNode`]).

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use bevy::prelude::*;
use bevy_seedling::firewheel::StreamInfo;
use bevy_seedling::firewheel::channel_config::{ChannelConfig, ChannelCount};
use bevy_seedling::firewheel::node::{
    AudioNode, AudioNodeInfo, AudioNodeProcessor, ConstructProcessorContext, NodeError,
    ProcBuffers, ProcExtra, ProcInfo, ProcStreamCtx, ProcessStatus,
};
use bevy_seedling::prelude::{Connect, MainBus};

/// Audio buffered by the tap before samples are dropped (10 s at 48 kHz stereo).
pub const MAX_TAP_SAMPLES: usize = 48_000 * 2 * 10;
/// Lock-free single-producer / single-consumer ring of interleaved samples: the real-time
/// audio callback pushes without locking or allocating, the main thread drains.
pub struct SampleRing {
    slots: Box<[AtomicU32]>,
    mask: usize,
    /// Most samples held; a block that doesn't fit is dropped whole.
    limit: usize,
    /// Total samples pushed (producer-owned).
    write: AtomicUsize,
    /// Total samples drained (consumer-owned).
    read: AtomicUsize,
}

impl std::fmt::Debug for SampleRing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SampleRing")
            .field("limit", &self.limit)
            .field("len", &self.len())
            .finish_non_exhaustive()
    }
}

impl SampleRing {
    /// A ring holding up to `limit` samples (storage rounded up to a power of two).
    #[must_use]
    pub fn with_limit(limit: usize) -> Self {
        let limit = limit.max(2);
        let capacity = limit.next_power_of_two();
        Self {
            slots: (0..capacity).map(|_| AtomicU32::new(0)).collect(),
            mask: capacity - 1,
            limit,
            write: AtomicUsize::new(0),
            read: AtomicUsize::new(0),
        }
    }

    fn slot(&self, at: usize) -> &AtomicU32 {
        &self.slots[at & self.mask]
    }

    /// Samples waiting to be drained.
    #[must_use]
    pub fn len(&self) -> usize {
        let read = self.read.load(Ordering::Acquire);
        self.write.load(Ordering::Acquire).wrapping_sub(read)
    }

    /// Producer: appends `frames` stereo frames from `frame(i)`; returns `false` (dropping the
    /// whole block) when it doesn't fit.
    pub fn push_frames(&self, frames: usize, mut frame: impl FnMut(usize) -> (f32, f32)) -> bool {
        let write = self.write.load(Ordering::Relaxed);
        let read = self.read.load(Ordering::Acquire);
        let samples = frames * 2;
        if write.wrapping_sub(read) + samples > self.limit {
            return false;
        }
        for i in 0..frames {
            let (left, right) = frame(i);
            let at = write.wrapping_add(i * 2);
            let next = at.wrapping_add(1);
            self.slot(at).store(left.to_bits(), Ordering::Relaxed);
            self.slot(next).store(right.to_bits(), Ordering::Relaxed);
        }
        self.write
            .store(write.wrapping_add(samples), Ordering::Release);
        true
    }

    /// Consumer: appends every buffered sample to `out` (no allocation once `out` has grown).
    pub fn drain_into(&self, out: &mut Vec<f32>) {
        let read = self.read.load(Ordering::Relaxed);
        let write = self.write.load(Ordering::Acquire);
        let count = write.wrapping_sub(read);
        out.reserve(count);
        for i in 0..count {
            let sample = self.slot(read.wrapping_add(i)).load(Ordering::Relaxed);
            out.push(f32::from_bits(sample));
        }
        self.read.store(write, Ordering::Release);
    }

    /// Consumer: drops everything buffered.
    pub fn clear(&self) {
        self.read
            .store(self.write.load(Ordering::Acquire), Ordering::Release);
    }
}

/// State shared between the audio thread tap and the main thread.
#[derive(Debug, Default)]
pub struct TapShared {
    /// Samples are only collected while enabled.
    pub enabled: AtomicBool,
    /// Output stream sample rate.
    pub sample_rate: AtomicU32,
    /// Interleaved stereo samples since the last drain (allocated when first enabled).
    pub(super) ring: OnceLock<SampleRing>,
}

/// Main-bus tap handle; the node is connected once the [`MainBus`] exists.
#[derive(Resource, Debug, Default)]
pub struct AudioTap {
    /// Shared buffer.
    pub shared: Arc<TapShared>,
    connected: bool,
}

impl AudioTap {
    /// Starts / stops collecting, clearing stale samples.
    pub fn set_enabled(&self, on: bool) {
        if on {
            self.shared
                .ring
                .get_or_init(|| SampleRing::with_limit(MAX_TAP_SAMPLES));
        }
        if self.shared.enabled.swap(on, Ordering::AcqRel) != on
            && let Some(ring) = self.shared.ring.get()
        {
            ring.clear();
        }
    }

    /// Appends the collected samples to `out`.
    pub fn drain_into(&self, out: &mut Vec<f32>) {
        if let Some(ring) = self.shared.ring.get() {
            ring.drain_into(out);
        }
    }

    /// Stream sample rate (48 kHz until the stream reports).
    #[must_use]
    pub fn sample_rate(&self) -> u32 {
        match self.shared.sample_rate.load(Ordering::Relaxed) {
            0 => 48_000,
            r => r,
        }
    }
}

/// Firewheel node copying the stereo mix it receives into [`TapShared`].
#[derive(Component, Debug, Clone)]
pub struct CaptureTapNode {
    shared: Arc<TapShared>,
}

/// [`CaptureTapNode`] configuration (none).
#[derive(Component, Debug, Clone, Default, PartialEq, Eq)]
pub struct CaptureTapConfig;

impl AudioNode for CaptureTapNode {
    type Configuration = CaptureTapConfig;

    fn info(&self, _config: &Self::Configuration) -> Result<AudioNodeInfo, NodeError> {
        Ok(AudioNodeInfo::new()
            .debug_name("etgold_capture_tap")
            .channel_config(ChannelConfig {
                num_inputs: ChannelCount::STEREO,
                num_outputs: ChannelCount::ZERO,
            }))
    }

    fn construct_processor(
        &self,
        _config: &Self::Configuration,
        cx: ConstructProcessorContext,
    ) -> Result<impl AudioNodeProcessor, NodeError> {
        self.shared
            .sample_rate
            .store(cx.stream_info.sample_rate.get(), Ordering::Relaxed);
        Ok(CaptureTapProcessor {
            shared: Arc::clone(&self.shared),
        })
    }
}

struct CaptureTapProcessor {
    shared: Arc<TapShared>,
}

impl AudioNodeProcessor for CaptureTapProcessor {
    fn process(
        &mut self,
        info: &ProcInfo,
        buffers: ProcBuffers,
        _extra: &mut ProcExtra,
    ) -> ProcessStatus {
        if !self.shared.enabled.load(Ordering::Relaxed) {
            return ProcessStatus::ClearAllOutputs;
        }
        let Some(ring) = self.shared.ring.get() else {
            return ProcessStatus::ClearAllOutputs;
        };
        let silent = info.in_silence_mask.all_channels_silent(2);
        let left = buffers.inputs.first();
        let right = buffers.inputs.get(1).or(left);
        // Real-time safe: no lock, no allocation. A block that doesn't fit is dropped.
        ring.push_frames(info.frames, |i| match (silent, left, right) {
            (false, Some(l), Some(r)) => (l[i], r[i]),
            _ => (0.0, 0.0),
        });
        ProcessStatus::ClearAllOutputs
    }

    fn new_stream(&mut self, stream_info: &StreamInfo, _context: &mut ProcStreamCtx) {
        self.shared
            .sample_rate
            .store(stream_info.sample_rate.get(), Ordering::Relaxed);
    }
}

/// `Update`: spawns the tap and connects the main bus into it once.
pub fn connect_audio_tap_system(
    mut commands: Commands,
    mut tap: ResMut<AudioTap>,
    main_bus: Query<Entity, With<MainBus>>,
) {
    if tap.connected {
        return;
    }
    let Some(bus) = main_bus.iter().next() else {
        return;
    };
    let node = commands
        .spawn(CaptureTapNode {
            shared: Arc::clone(&tap.shared),
        })
        .id();
    commands.entity(bus).connect(node);
    tap.connected = true;
}
