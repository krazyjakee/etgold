//! Video capture from demos (#105), after ET:Legacy `src/client/cl_main.c` (`video`,
//! `video-pipe`, `stopvideo`, `wav_record`, `wav_stoprecord`, `cl_avidemo`, `cl_forceavidemo`,
//! `cl_aviFrameRate`, `cl_aviPipeFormat`, `cl_aviPipeExtension`, `CL_VideoFrameStep`) and
//! `cl_demo.c` (`democlip`).
//!
//! - Capture locks the simulation to a fixed step: while a demo plays and `cl_avidemo N` is set
//!   or a `video` is recording, every frame advances the demo clock (and Bevy's clock, through
//!   [`TimeUpdateStrategy::ManualDuration`]) by `CL_VideoFrameStep` whole milliseconds, carrying
//!   the fraction, so exactly `N` frames are captured per demo second.
//! - Frames are read back with Bevy's [`Screenshot`] and moved (not copied) to a worker thread,
//!   which encodes numbered images on a few threads (`cl_avidemo`, `video`) or re-orders raw
//!   RGBA frames into a buffered `ffmpeg` stdin (`video-pipe`; only spawned by that command).
//! - Audio is tapped from the Firewheel main bus ([`CaptureTapNode`]) through a lock-free ring
//!   into a 16-bit stereo WAV written on its own thread (`wav_record`, and alongside `video` /
//!   `video-pipe`). The mixer runs in real time, so while audio is captured the fixed steps are
//!   held back to wall-clock pace; `video-pipe` muxes the WAV in a second `ffmpeg` pass (with
//!   `atempo` correcting any residual drift when rendering was slower than real time).
//! - While a step is held back (audio pacing or encoder backpressure) the frame limiter naps
//!   for [`VideoCapture::stall`] instead of rendering identical frames flat out.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender, channel, sync_channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;
use bevy::render::view::window::screenshot::{Screenshot, ScreenshotCaptured};
use bevy::time::TimeUpdateStrategy;
use bevy_seedling::firewheel::StreamInfo;
use bevy_seedling::firewheel::channel_config::{ChannelConfig, ChannelCount};
use bevy_seedling::firewheel::node::{
    AudioNode, AudioNodeInfo, AudioNodeProcessor, ConstructProcessorContext, NodeError,
    ProcBuffers, ProcExtra, ProcInfo, ProcStreamCtx, ProcessStatus,
};
use bevy_seedling::prelude::{Connect, MainBus};
use etgold_cvar::{CmdArgs, CvarRegistry};
use image::DynamicImage;

use super::player::{DemoPhase, DemoPlayback, clamp_timescale};
use crate::cmd::home_game_dir;
use crate::screenshot::{DEFAULT_JPEG_QUALITY, ScreenshotFormat, write_image};
use crate::ui::{ConsoleState, CvarStore};

/// Default `cl_aviFrameRate`.
pub const DEFAULT_AVI_FRAME_RATE: i32 = 25;
/// Default `cl_aviPipeFormat` (ffmpeg encoder options).
pub const DEFAULT_PIPE_FORMAT: &str = "-preset medium -crf 23 -vcodec libx264 -flags +cgop \
     -pix_fmt yuvj420p -bf 2 -codec:a aac -strict -2 -b:a 160k -movflags faststart";
/// Default `cl_aviPipeExtension`.
pub const DEFAULT_PIPE_EXTENSION: &str = "mp4";
/// Video folder under `<fs_game>/`.
pub const VIDEO_DIR: &str = "videos";
/// `wav_record` folder under `<fs_game>/`.
pub const WAV_DIR: &str = "wav";
/// Highest frame rate (`cl_aviFrameRate` range).
pub const MAX_VIDEO_FPS: f32 = 1000.0;
/// Audio buffered by the tap before samples are dropped (10 s at 48 kHz stereo).
pub const MAX_TAP_SAMPLES: usize = 48_000 * 2 * 10;
/// Wait this long for in-flight frame readbacks after `stopvideo`.
pub const STOP_DRAIN_SECS: f64 = 2.0;
/// Maximum unread/unencoded video capture frames allowed in flight before applying backpressure.
const MAX_IN_FLIGHT_FRAMES: u64 = 16;
/// Longest nap while the video waits for the audio clock (keeps the window responsive).
const MAX_AUDIO_STALL_MS: f64 = 20.0;
/// Nap while the encoder works through its backlog.
const BACKPRESSURE_STALL_MS: f64 = 2.0;
/// Buffer in front of `ffmpeg`'s stdin.
const PIPE_BUFFER_BYTES: usize = 1 << 20;
/// Most threads encoding an image sequence.
const MAX_IMAGE_ENCODERS: usize = 4;
/// Sample chunks queued to a WAV writer thread before the sender waits.
const WAV_QUEUE_CHUNKS: usize = 256;
/// Consecutive frames the pipeline cache must report idle before a held frame is captured:
/// the flag comes from the render world a frame or two behind, and entities spawned by a map
/// load or seek only request their pipelines once they are queued (as `--screenshot` waits).
const PIPELINES_READY_FRAMES: u32 = 8;
/// Capture a held frame anyway after this long, so a pipeline that never finishes compiling
/// cannot stall a recording.
const MAX_PIPELINE_HOLD_SECS: f64 = 5.0;

// ---------------------------------------------------------------------------------------------
// Frame timing
// ---------------------------------------------------------------------------------------------

/// Whether the render world has no pipelines left to compile. Bevy compiles pipelines in the
/// background and skips the draws that need them, so a frame captured right after a map load or
/// `democlip` seek has no world (measured: the first ~10 frames of a clip were HUD-only).
/// Without a render app (headless) it stays `true`.
#[derive(Resource, Clone, Debug)]
pub struct CapturePipelinesReady(pub Arc<AtomicBool>);

impl Default for CapturePipelinesReady {
    fn default() -> Self {
        Self(Arc::new(AtomicBool::new(true)))
    }
}

/// Render world (`Cleanup`): publishes whether the pipeline cache is idle.
pub fn track_capture_pipelines_system(
    cache: Res<bevy::render::render_resource::PipelineCache>,
    ready: Res<CapturePipelinesReady>,
) {
    ready.0.store(
        cache.waiting_pipelines().next().is_none(),
        Ordering::Relaxed,
    );
}

/// `CL_VideoFrameStep`: whole-millisecond frame lengths with the fraction carried over, so
/// `fps` frames always add up to one second.
#[derive(Debug, Clone, Copy, Default)]
pub struct FrameStepper {
    remainder: f64,
}

impl FrameStepper {
    /// Length of the next frame in ms at `fps` (clamped to `1..=1000`).
    pub fn next_step_ms(&mut self, fps: f32) -> i32 {
        let fps = if fps.is_finite() {
            fps.clamp(1.0, MAX_VIDEO_FPS)
        } else {
            1.0
        };
        self.remainder += (1000.0 / f64::from(fps)).max(1.0);
        let step = (self.remainder + 1e-9).floor();
        self.remainder -= step;
        step as i32
    }

    /// Drops the carried fraction (`aviFrameRemainder = 0`).
    pub fn reset(&mut self) {
        self.remainder = 0.0;
    }
}

/// Frames per demo second: the video rate, slowed by `timescale` (`timescale 0.5` doubles the
/// frames of each demo second, i.e. slow motion).
#[must_use]
pub fn effective_capture_fps(video_fps: i32, timescale: f32) -> f32 {
    let ts = clamp_timescale(timescale);
    let fps = video_fps.max(1) as f32;
    if ts > 0.0 {
        (fps / ts).min(MAX_VIDEO_FPS)
    } else {
        fps
    }
}

/// How long to nap on a frame whose step is held back: the video's lead over the wall clock
/// (`lead_ms`, audio pacing) clamped to 1..=20 ms, and at least 2 ms under encoder
/// `backpressure`. Zero when neither applies.
#[must_use]
pub fn capture_stall(lead_ms: f64, backpressure: bool) -> Duration {
    let mut wait_ms = if lead_ms > 0.0 {
        lead_ms.clamp(1.0, MAX_AUDIO_STALL_MS)
    } else {
        0.0
    };
    if backpressure {
        wait_ms = wait_ms.max(BACKPRESSURE_STALL_MS);
    }
    Duration::from_micros((wait_ms * 1000.0).round() as u64)
}

// ---------------------------------------------------------------------------------------------
// WAV
// ---------------------------------------------------------------------------------------------

/// Canonical 44-byte PCM WAV header (`CL_WriteWaveHeader`).
#[must_use]
pub fn wav_header(
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
    data_bytes: u32,
) -> [u8; 44] {
    let block_align = channels * (bits_per_sample / 8);
    let byte_rate = sample_rate * u32::from(block_align);
    let mut h = [0u8; 44];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&data_bytes.saturating_add(36).to_le_bytes());
    h[8..12].copy_from_slice(b"WAVE");
    h[12..16].copy_from_slice(b"fmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
    h[22..24].copy_from_slice(&channels.to_le_bytes());
    h[24..28].copy_from_slice(&sample_rate.to_le_bytes());
    h[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    h[32..34].copy_from_slice(&block_align.to_le_bytes());
    h[34..36].copy_from_slice(&bits_per_sample.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data_bytes.to_le_bytes());
    h
}

/// Streaming 16-bit PCM WAV writer; the header sizes are patched on [`Self::finish`].
#[derive(Debug)]
pub struct WavWriter<W: Write + Seek> {
    out: W,
    sample_rate: u32,
    channels: u16,
    data_bytes: u32,
    /// Reused PCM conversion buffer.
    scratch: Vec<u8>,
}

impl<W: Write + Seek> WavWriter<W> {
    /// Writes a placeholder header.
    pub fn new(mut out: W, sample_rate: u32, channels: u16) -> io::Result<Self> {
        out.write_all(&wav_header(sample_rate, channels, 16, 0))?;
        Ok(Self {
            out,
            sample_rate,
            channels,
            data_bytes: 0,
            scratch: Vec::new(),
        })
    }

    /// Appends interleaved `[-1, 1]` samples as 16-bit PCM.
    pub fn write_samples(&mut self, samples: &[f32]) -> io::Result<()> {
        self.scratch.clear();
        self.scratch.reserve(samples.len() * 2);
        for &s in samples {
            let v = (s.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16;
            self.scratch.extend_from_slice(&v.to_le_bytes());
        }
        self.out.write_all(&self.scratch)?;
        let added = u32::try_from(self.scratch.len()).unwrap_or(u32::MAX);
        self.data_bytes = self.data_bytes.saturating_add(added);
        Ok(())
    }

    /// Seconds of audio written.
    #[must_use]
    pub fn seconds(&self) -> f64 {
        let frame_bytes = f64::from(self.channels.max(1)) * 2.0;
        f64::from(self.data_bytes) / frame_bytes / f64::from(self.sample_rate.max(1))
    }

    /// Patches the header sizes and returns the sink.
    pub fn finish(mut self) -> io::Result<W> {
        self.out.seek(SeekFrom::Start(0))?;
        self.out.write_all(&wav_header(
            self.sample_rate,
            self.channels,
            16,
            self.data_bytes,
        ))?;
        self.out.seek(SeekFrom::End(0))?;
        self.out.flush()?;
        Ok(self.out)
    }
}

/// An open WAV file. Samples are converted and written on its own thread, so file I/O stays
/// off the main thread; chunk buffers are recycled, so steady-state recording doesn't allocate.
/// Dropping it without [`Self::close`] still finishes the file.
#[derive(Debug)]
pub struct WavFile {
    /// Path on disk.
    pub path: PathBuf,
    tx: Option<SyncSender<Vec<f32>>>,
    /// Emptied chunks coming back from the writer (`Mutex` only for `Sync`; never locked).
    recycled: Mutex<Receiver<Vec<f32>>>,
    thread: Option<JoinHandle<io::Result<f64>>>,
    sample_rate: u32,
    /// Stereo frames queued so far.
    frames: u64,
}

impl WavFile {
    /// Creates `path` (and parent folders).
    pub fn create(path: &Path, sample_rate: u32) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let writer = WavWriter::new(BufWriter::new(File::create(path)?), sample_rate, 2)?;
        let (tx, rx) = sync_channel(WAV_QUEUE_CHUNKS);
        let (recycle, recycled) = sync_channel(WAV_QUEUE_CHUNKS);
        let thread = std::thread::Builder::new()
            .name("etgold-wav".to_owned())
            .spawn(move || write_wav_chunks(writer, &rx, &recycle))?;
        Ok(Self {
            path: path.to_path_buf(),
            tx: Some(tx),
            recycled: Mutex::new(recycled),
            thread: Some(thread),
            sample_rate: sample_rate.max(1),
            frames: 0,
        })
    }

    /// Seconds of audio queued so far.
    #[must_use]
    pub fn seconds(&self) -> f64 {
        self.frames as f64 / f64::from(self.sample_rate)
    }

    /// Appends silence until the file lasts `secs`. A video's audio is cut when its last frame
    /// is requested, one frame (plus part of a mixer block) before that frame ends; padding
    /// the tail keeps the WAV as long as the frames without moving the start.
    pub fn pad_to(&mut self, secs: f64) {
        let target = (secs.max(0.0) * f64::from(self.sample_rate)).round() as u64;
        // At most a second of silence per chunk.
        let chunk = vec![0.0; self.sample_rate as usize * 2];
        while self.tx.is_some() && self.frames < target {
            let frames = (target - self.frames).min(u64::from(self.sample_rate));
            self.push(&chunk[..frames as usize * 2]);
        }
    }

    /// Queues interleaved stereo samples for the writer thread.
    pub fn push(&mut self, samples: &[f32]) {
        let Some(tx) = self.tx.as_ref() else {
            return;
        };
        if samples.is_empty() {
            return;
        }
        let mut chunk = match self.recycled.get_mut() {
            Ok(recycled) => recycled.try_recv().unwrap_or_default(),
            Err(_) => Vec::new(),
        };
        chunk.clear();
        chunk.extend_from_slice(samples);
        self.frames += (samples.len() / 2) as u64;
        let _ = tx.send(chunk);
    }

    /// Writes what is queued and closes the file; returns its length in seconds.
    pub fn close(mut self) -> io::Result<f64> {
        self.tx = None;
        match self.thread.take().map(JoinHandle::join) {
            Some(Ok(result)) => result,
            _ => Err(io::Error::other("WAV writer thread failed")),
        }
    }
}

/// WAV writer thread: writes chunks until the sender is dropped, then patches the header.
/// Returns the length in seconds.
fn write_wav_chunks<W: Write + Seek>(
    mut writer: WavWriter<W>,
    chunks: &Receiver<Vec<f32>>,
    recycle: &SyncSender<Vec<f32>>,
) -> io::Result<f64> {
    let mut result = Ok(());
    for chunk in chunks {
        if result.is_ok() {
            result = writer.write_samples(&chunk);
        }
        let _ = recycle.try_send(chunk);
    }
    result?;
    let secs = writer.seconds();
    writer.finish()?;
    Ok(secs)
}

// ---------------------------------------------------------------------------------------------
// Mixer tap
// ---------------------------------------------------------------------------------------------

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

    /// Whether nothing waits to be drained.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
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
    ring: OnceLock<SampleRing>,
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

// ---------------------------------------------------------------------------------------------
// Frame sinks
// ---------------------------------------------------------------------------------------------

/// Where captured frames go.
#[derive(Debug, Clone)]
pub enum SinkKind {
    /// Numbered images `<dir>/<prefix><NNNNNN>.<ext>`.
    Images {
        /// Output folder.
        dir: PathBuf,
        /// File name prefix.
        prefix: String,
        /// Image format (`r_screenshotFormat`).
        format: ScreenshotFormat,
        /// JPEG quality.
        quality: u8,
    },
    /// Raw RGBA frames into `ffmpeg` writing `out`.
    Pipe {
        /// Final video path.
        out: PathBuf,
        /// `cl_aviPipeFormat` options.
        format: String,
        /// Frame rate.
        fps: i32,
    },
}

/// Display path for messages.
fn shown(path: &Path, base: &Path) -> String {
    path.strip_prefix(base)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// The `ffmpeg` command line for raw RGBA frames on stdin (`CL_OpenAVIForWriting` pipe).
#[must_use]
pub fn ffmpeg_pipe_args(
    width: u32,
    height: u32,
    fps: i32,
    format: &str,
    out: &Path,
) -> Vec<String> {
    let mut args: Vec<String> = [
        "-y",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgba",
        "-s",
        &format!("{width}x{height}"),
        "-r",
        &fps.max(1).to_string(),
        "-i",
        "-",
        "-threads",
        "0",
    ]
    .iter()
    .map(ToString::to_string)
    .collect();
    args.extend(format.split_whitespace().map(str::to_owned));
    args.push(out.to_string_lossy().into_owned());
    args
}

/// The `ffmpeg` command line muxing `video` and `wav` into `out`. `atempo` fits the audio to
/// the video length when they differ by more than 0.5 %.
#[must_use]
pub fn ffmpeg_mux_args(
    video: &Path,
    wav: &Path,
    out: &Path,
    audio_secs: f64,
    video_secs: f64,
) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-y".into(),
        "-i".into(),
        video.to_string_lossy().into_owned(),
        "-i".into(),
        wav.to_string_lossy().into_owned(),
        "-map".into(),
        "0:v".into(),
        "-map".into(),
        "1:a".into(),
        "-c:v".into(),
        "copy".into(),
        "-c:a".into(),
        "aac".into(),
        "-b:a".into(),
        "160k".into(),
    ];
    if video_secs > 0.0 && audio_secs > 0.0 {
        let ratio = audio_secs / video_secs;
        if (ratio - 1.0).abs() > 0.005 {
            args.push("-af".into());
            args.push(format!("atempo={:.6}", ratio.clamp(0.5, 100.0)));
        }
    }
    args.push("-shortest".into());
    args.push(out.to_string_lossy().into_owned());
    args
}

/// The captured frame as an image without copying its pixels: 8-bit RGBA / BGRA readbacks
/// (the swapchain formats) are reused in place, anything else goes through Bevy's conversion.
fn frame_image(frame: Image) -> Result<DynamicImage, String> {
    let (width, height) = (frame.width(), frame.height());
    let format = frame.texture_descriptor.format;
    let bgra = match format {
        TextureFormat::Rgba8UnormSrgb => false,
        TextureFormat::Bgra8UnormSrgb | TextureFormat::Bgra8Unorm => true,
        _ => return frame.try_into_dynamic().map_err(|err| err.to_string()),
    };
    let mut data = frame.data.ok_or_else(|| "uninitialized frame".to_owned())?;
    if bgra {
        for px in data.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
    }
    image::RgbaImage::from_raw(width, height, data)
        .map(DynamicImage::ImageRgba8)
        .ok_or_else(|| "frame size mismatch".to_owned())
}

/// Encodes frame `index` of an image-sequence sink (`kind`).
fn write_frame_image(kind: &SinkKind, base: &Path, index: u64, img: Image) -> Result<(), String> {
    match kind {
        SinkKind::Images {
            dir,
            prefix,
            format,
            quality,
        } => {
            let dynamic = frame_image(img).map_err(|err| format!("frame {index}: {err}"))?;
            let path = dir.join(format!("{prefix}{index:06}.{}", format.extension()));
            write_image(&dynamic, &path, *format, *quality, false)
                .map_err(|err| format!("couldn't write {}: {err}", shown(&path, base)))
        }
        SinkKind::Pipe { .. } => Ok(()),
    }
}

/// Frame writer running on its own thread.
struct FrameWorker {
    kind: SinkKind,
    base: PathBuf,
    ffmpeg: Option<(Child, BufWriter<ChildStdin>, u32, u32, PathBuf)>,
    written: u64,
    error: Option<String>,
}

impl FrameWorker {
    fn tmp_video(out: &Path) -> PathBuf {
        let ext = out.extension().and_then(|e| e.to_str()).unwrap_or("mp4");
        out.with_extension(format!("tmp.{ext}"))
    }

    fn write(&mut self, index: u64, frame: Image) {
        if self.error.is_some() {
            return;
        }
        let result = if matches!(self.kind, SinkKind::Images { .. }) {
            write_frame_image(&self.kind, &self.base, index, frame)
        } else {
            self.write_pipe(index, frame)
        };
        match result {
            Ok(()) => self.written += 1,
            Err(err) => self.error = Some(err),
        }
    }

    /// Writes one raw RGBA frame into `ffmpeg`, started on the first frame.
    fn write_pipe(&mut self, index: u64, frame: Image) -> Result<(), String> {
        let SinkKind::Pipe { out, format, fps } = &self.kind else {
            return Ok(());
        };
        let mut rgba = match frame_image(frame).map_err(|err| format!("frame {index}: {err}"))? {
            DynamicImage::ImageRgba8(rgba) => rgba,
            other => other.to_rgba8(),
        };
        if self.ffmpeg.is_none() {
            let (w, h) = rgba.dimensions();
            // Even sizes for yuv420p.
            let (w, h) = ((w & !1).max(2), (h & !1).max(2));
            let tmp = Self::tmp_video(out);
            if let Some(parent) = tmp.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let log = File::create(out.with_extension("log.txt")).ok();
            let mut cmd = Command::new("ffmpeg");
            cmd.args(ffmpeg_pipe_args(w, h, *fps, format, &tmp))
                .stdin(Stdio::piped())
                .stdout(Stdio::null());
            match log {
                Some(log) => cmd.stderr(log),
                None => cmd.stderr(Stdio::null()),
            };
            let mut child = cmd.spawn().map_err(|err| {
                format!("couldn't start ffmpeg ({err}); make sure ffmpeg is in PATH")
            })?;
            let Some(stdin) = child.stdin.take() else {
                let _ = child.kill();
                return Err("ffmpeg has no stdin".to_owned());
            };
            let stdin = BufWriter::with_capacity(PIPE_BUFFER_BYTES, stdin);
            self.ffmpeg = Some((child, stdin, w, h, tmp));
        }
        let Some((_, stdin, w, h, _)) = self.ffmpeg.as_mut() else {
            return Ok(());
        };
        if rgba.dimensions() != (*w, *h) {
            rgba = image::imageops::resize(&rgba, *w, *h, image::imageops::FilterType::Triangle);
        }
        stdin
            .write_all(rgba.as_raw())
            .map_err(|err| format!("ffmpeg pipe closed ({err}), see the -log.txt"))
    }

    /// Closes the sink; muxes `wav` into a piped video. Returns the console report.
    fn finish(mut self, wav: Option<(PathBuf, f64)>, fps: i32) -> String {
        if let Some(err) = self.error.take() {
            if let Some((mut child, stdin, ..)) = self.ffmpeg.take() {
                drop(stdin);
                let _ = child.wait();
            }
            return format!("^1video: {err}");
        }
        let video_secs = self.written as f64 / f64::from(fps.max(1));
        match &self.kind {
            SinkKind::Images { dir, .. } => {
                let mut line = format!(
                    "Wrote {} frames to {}",
                    self.written,
                    shown(dir, &self.base)
                );
                if let Some((wav, _)) = wav {
                    line.push_str(&format!(" and {}", shown(&wav, &self.base)));
                }
                line
            }
            SinkKind::Pipe { out, .. } => {
                let Some((mut child, stdin, _, _, tmp)) = self.ffmpeg.take() else {
                    if let Some((wav, _)) = wav {
                        let _ = std::fs::remove_file(wav);
                    }
                    return "video-pipe: no frames captured".to_owned();
                };
                // Flushes the pipe buffer, then closes stdin so ffmpeg finishes.
                let flushed = stdin.into_inner().is_ok();
                let ok = child.wait().is_ok_and(|s| s.success()) && flushed;
                if !ok {
                    return format!(
                        "^1video-pipe: ffmpeg failed, see {}",
                        shown(&out.with_extension("log.txt"), &self.base)
                    );
                }
                let muxed = match &wav {
                    Some((wav, secs)) if *secs > 0.0 => Command::new("ffmpeg")
                        .args(ffmpeg_mux_args(&tmp, wav, out, *secs, video_secs))
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                        .is_ok_and(|s| s.success()),
                    _ => std::fs::rename(&tmp, out).is_ok(),
                };
                if !muxed {
                    return format!(
                        "^1video-pipe: muxing audio failed; video kept as {}",
                        shown(&tmp, &self.base)
                    );
                }
                let _ = std::fs::remove_file(&tmp);
                if let Some((wav, _)) = wav {
                    let _ = std::fs::remove_file(wav);
                }
                let _ = std::fs::remove_file(out.with_extension("log.txt"));
                format!(
                    "Wrote {} frames ({video_secs:.1} s) to pipe: {}",
                    self.written,
                    shown(out, &self.base)
                )
            }
        }
    }
}

/// Re-orders `(index, image)` pairs and writes them in sequence until the session is closed
/// (readbacks that never complete keep a sender alive, so `closed` also ends the loop).
fn run_worker(
    mut worker: FrameWorker,
    rx: Receiver<(u64, Image)>,
    closed: Arc<AtomicBool>,
    written: Arc<AtomicU64>,
) -> FrameWorker {
    if matches!(worker.kind, SinkKind::Images { .. }) {
        return run_image_encoders(worker, rx, &closed, &written);
    }
    let mut pending: BTreeMap<u64, Image> = BTreeMap::new();
    let mut next = 0u64;
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok((index, image)) => {
                pending.insert(index, image);
                while let Some(image) = pending.remove(&next) {
                    worker.write(next, image);
                    written.fetch_add(1, Ordering::Relaxed);
                    next += 1;
                }
            }
            Err(RecvTimeoutError::Timeout) if closed.load(Ordering::Acquire) => break,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    pending.extend(rx.try_iter());
    // Frames lost in readback leave gaps; write what arrived, in order.
    for (index, image) in pending {
        worker.write(index, image);
        written.fetch_add(1, Ordering::Relaxed);
    }
    worker
}

/// Image sequences need no ordering (every frame names its own file), so they are encoded on
/// several threads until the session is closed.
fn run_image_encoders(
    mut worker: FrameWorker,
    rx: Receiver<(u64, Image)>,
    closed: &AtomicBool,
    written: &AtomicU64,
) -> FrameWorker {
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get() / 2)
        .clamp(1, MAX_IMAGE_ENCODERS);
    let rx = Mutex::new(rx);
    let error: Mutex<Option<String>> = Mutex::new(None);
    let encoded = AtomicU64::new(0);
    let encode = |index: u64, frame: Image| {
        // After the first error nothing more is written (like the sequential writer).
        if !error.lock().is_ok_and(|e| e.is_some()) {
            match write_frame_image(&worker.kind, &worker.base, index, frame) {
                Ok(()) => {
                    encoded.fetch_add(1, Ordering::Relaxed);
                }
                Err(err) => {
                    if let Ok(mut first) = error.lock()
                        && first.is_none()
                    {
                        *first = Some(err);
                    }
                }
            }
        }
        written.fetch_add(1, Ordering::Relaxed);
    };
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let next = match rx.lock() {
                        Ok(rx) => rx.recv_timeout(Duration::from_millis(100)),
                        Err(_) => break,
                    };
                    match next {
                        Ok((index, frame)) => encode(index, frame),
                        Err(RecvTimeoutError::Timeout) if closed.load(Ordering::Acquire) => break,
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
            });
        }
    });
    // Readbacks that arrived after the close.
    if let Ok(rx) = rx.into_inner() {
        for (index, frame) in rx.try_iter() {
            encode(index, frame);
        }
    }
    worker.written += encoded.into_inner();
    worker.error = error.into_inner().ok().flatten();
    worker
}

/// A running capture (`video`, `video-pipe` or `cl_avidemo`).
pub struct VideoSession {
    /// Frame rate.
    pub fps: i32,
    /// From `cl_avidemo` (stops when it is reset to `0`).
    pub avidemo: bool,
    /// Frames requested from the renderer.
    pub requested: u64,
    received: Arc<AtomicU64>,
    written: Arc<AtomicU64>,
    tx: Option<Sender<(u64, Image)>>,
    closed: Arc<AtomicBool>,
    worker: Option<JoinHandle<FrameWorker>>,
    /// Audio alongside the video.
    wav: Option<WavFile>,
    /// Frame steps scheduled (for real-time pacing with audio).
    pub scheduled: u64,
    started: Instant,
    stopping_since: Option<f64>,
}

impl VideoSession {
    fn start(kind: SinkKind, base: PathBuf, fps: i32, avidemo: bool, wav: Option<WavFile>) -> Self {
        let (tx, rx) = channel();
        let closed = Arc::new(AtomicBool::new(false));
        let worker_closed = Arc::clone(&closed);
        let written = Arc::new(AtomicU64::new(0));
        let worker_written = Arc::clone(&written);
        let worker = FrameWorker {
            kind,
            base,
            ffmpeg: None,
            written: 0,
            error: None,
        };
        let handle = std::thread::Builder::new()
            .name("etgold-video".to_owned())
            .spawn(move || run_worker(worker, rx, worker_closed, worker_written))
            .ok();
        Self {
            fps,
            avidemo,
            requested: 0,
            received: Arc::new(AtomicU64::new(0)),
            written,
            tx: Some(tx),
            closed,
            worker: handle,
            wav,
            scheduled: 0,
            started: Instant::now(),
            stopping_since: None,
        }
    }

    fn in_flight(&self) -> u64 {
        self.requested
            .saturating_sub(self.written.load(Ordering::Relaxed))
    }

    /// Requests a readback of this frame.
    fn capture(&mut self, commands: &mut Commands) {
        let Some(tx) = self.tx.clone() else {
            return;
        };
        let index = self.requested;
        self.requested += 1;
        let received = Arc::clone(&self.received);
        commands.spawn(Screenshot::primary_window()).observe(
            move |mut captured: On<ScreenshotCaptured>| {
                // Move the readback out instead of cloning the whole framebuffer.
                let frame =
                    std::mem::replace(&mut captured.event_mut().image, Image::default_uninit());
                let _ = tx.send((index, frame));
                received.fetch_add(1, Ordering::Relaxed);
            },
        );
    }

    fn drained(&self) -> bool {
        self.received.load(Ordering::Relaxed) >= self.requested
    }

    /// Closes the channel and finishes on a background thread, reporting into `finished`.
    fn close(mut self, finished: Arc<Mutex<Vec<String>>>, has_finished: Arc<AtomicBool>) {
        self.tx = None;
        self.closed.store(true, Ordering::Release);
        let fps = self.fps;
        let mut wav = self.wav.take();
        if let Some(file) = wav.as_mut() {
            file.pad_to(self.requested as f64 / f64::from(fps.max(1)));
        }
        let worker = self.worker.take();
        std::thread::spawn(move || {
            let wav = wav.and_then(|w| {
                let path = w.path.clone();
                w.close().ok().map(|secs| (path, secs))
            });
            let line = match worker.map(JoinHandle::join) {
                Some(Ok(worker)) => worker.finish(wav, fps),
                _ => "^1video: capture thread failed".to_owned(),
            };
            if let Ok(mut lines) = finished.lock() {
                lines.push(line);
                has_finished.store(true, Ordering::Release);
            }
        });
    }
}

/// A `democlip` video clip waiting for its demo.
#[derive(Debug, Clone)]
pub struct ClipJob {
    /// Server time of the first frame.
    pub start_time: Option<i32>,
    /// Start offset in ms from the first snapshot.
    pub start_ms: i32,
    /// Frames to record.
    pub frames: u64,
    /// Output name.
    pub name: String,
    /// Frame rate.
    pub fps: i32,
    /// `avi`: image sequence instead of `ffmpeg`.
    pub images: bool,
    /// Recording started.
    pub recording: bool,
}

/// Video / WAV capture state.
#[derive(Resource, Default)]
pub struct VideoCapture {
    stepper: FrameStepper,
    /// Active capture.
    pub session: Option<VideoSession>,
    /// `wav_record` file.
    pub wav: Option<WavFile>,
    /// A frame step was scheduled, so this frame is captured.
    capture_pending: bool,
    /// `TimeUpdateStrategy` is overridden.
    fixed_time: bool,
    /// Pending `democlip` video.
    pub clip: Option<ClipJob>,
    /// A demo was playing last frame (`CL_DemoCompleted` closes `wav_record`).
    demo_was_active: bool,
    finished: Arc<Mutex<Vec<String>>>,
    has_finished: Arc<AtomicBool>,
    closing: Vec<VideoSession>,
    /// Nap for the frame limiter while this frame's step is held back.
    stall: Duration,
    /// Reused buffer for the tapped audio.
    audio_scratch: Vec<f32>,
    /// Consecutive frames with an idle pipeline cache.
    ready_frames: u32,
    /// A scheduled frame is held for the renderer since this instant.
    held_since: Option<Instant>,
    /// A hold timed out: this session no longer waits for the renderer.
    pipeline_wait_expired: bool,
}

impl VideoCapture {
    /// A video (or `cl_avidemo` sequence) is being captured (`CL_VideoRecording`).
    #[must_use]
    pub fn recording(&self) -> bool {
        self.session.is_some()
    }

    /// How long the frame limiter should nap this frame: non-zero only while the capture holds
    /// a step back for the audio clock or the encoder (see [`capture_stall`]).
    #[must_use]
    pub fn stall(&self) -> Duration {
        self.stall
    }

    /// Whether this frame's scheduled capture waits for the renderer: a frame is pending and the
    /// pipeline cache hasn't been idle for [`PIPELINES_READY_FRAMES`] frames. A session waits
    /// at most [`MAX_PIPELINE_HOLD_SECS`] once, then never again.
    fn pipeline_hold(&mut self, active: bool, pipelines_idle: bool, now: Instant) -> bool {
        self.ready_frames = if pipelines_idle {
            self.ready_frames.saturating_add(1)
        } else {
            0
        };
        let mut hold = active
            && self.capture_pending
            && self.ready_frames < PIPELINES_READY_FRAMES
            && !self.pipeline_wait_expired;
        if hold {
            let since = *self.held_since.get_or_insert(now);
            if now.saturating_duration_since(since).as_secs_f64() >= MAX_PIPELINE_HOLD_SECS {
                self.pipeline_wait_expired = true;
                hold = false;
            }
        }
        if !hold {
            self.held_since = None;
        }
        hold
    }

    /// Starts a capture into `kind`; with `audio`, a WAV next to it.
    pub fn start_session(
        &mut self,
        kind: SinkKind,
        base: PathBuf,
        fps: i32,
        avidemo: bool,
        audio: Option<(PathBuf, u32)>,
    ) -> Result<(), String> {
        let wav = match audio {
            Some((path, rate)) => Some(
                WavFile::create(&path, rate)
                    .map_err(|e| format!("couldn't create {}: {e}", path.display()))?,
            ),
            None => None,
        };
        self.stepper.reset();
        self.capture_pending = false;
        self.held_since = None;
        self.pipeline_wait_expired = false;
        // The first frame waits for fresh idle frames: a `democlip` seek just respawned the
        // scene.
        self.ready_frames = 0;
        self.session = Some(VideoSession::start(kind, base, fps, avidemo, wav));
        Ok(())
    }

    /// `stopvideo`: frames still being read back are drained first.
    pub fn stop_session(&mut self, now_secs: f64) -> bool {
        match self.session.take() {
            Some(mut session) => {
                session.stopping_since = Some(now_secs);
                self.closing.push(session);
                true
            }
            None => false,
        }
    }
}

/// Next free `<dir>/<stem>_NNNN<suffix>` (`CL_StartVideoRecording` without a name).
#[must_use]
pub fn next_free_numbered(dir: &Path, stem: &str, suffix: &str) -> Option<PathBuf> {
    (0..=9999)
        .map(|n| dir.join(format!("{stem}_{n:04}{suffix}")))
        .find(|p| !p.exists())
}

fn base_dir(cvars: &CvarRegistry) -> Result<PathBuf, String> {
    home_game_dir(cvars).ok_or_else(|| "^1fs_homepath is not set".to_owned())
}

fn screenshot_format(cvars: &CvarRegistry) -> (ScreenshotFormat, u8) {
    let format = cvars
        .get_i32("r_screenshotFormat")
        .and_then(ScreenshotFormat::from_cvar)
        .unwrap_or(ScreenshotFormat::Tga);
    let quality = cvars
        .get_i32("r_screenshotJpegQuality")
        .map_or(DEFAULT_JPEG_QUALITY, |q| {
            u8::try_from(q.clamp(1, 100)).unwrap_or(90)
        });
    (format, quality)
}

/// `CL_Video_f`: `video [name|$demo] [fps]` / `video-pipe [name|$demo] [fps]`.
pub fn video_command(
    capture: &mut VideoCapture,
    demo: &DemoPlayback,
    tap: &AudioTap,
    cvars: &mut CvarRegistry,
    args: &CmdArgs,
) -> Vec<String> {
    let cmd = args.argv(0).to_ascii_lowercase();
    if !demo.active() {
        return vec![format!(
            "The {cmd} command can only be used when playing back demos"
        )];
    }
    if cvars.get_i32("cl_avidemo").unwrap_or(0) != 0 {
        return vec![format!(
            "The {cmd} command cannot be used unless cl_avidemo is 0"
        )];
    }
    if capture.recording() {
        return vec!["Already recording a video; use stopvideo".to_owned()];
    }
    let pipe = cmd == "video-pipe";
    if args.argc() >= 3 {
        let _ = cvars.set("cl_aviFrameRate", args.argv(2));
    }
    let fps = cvars
        .get_i32("cl_aviFrameRate")
        .unwrap_or(DEFAULT_AVI_FRAME_RATE)
        .clamp(1, 1000);
    match start_video(
        capture,
        demo,
        tap,
        cvars,
        (args.argc() >= 2).then(|| args.argv(1)),
        fps,
        pipe,
    ) {
        Ok(line) => vec![line],
        Err(err) => vec![err],
    }
}

/// Opens a `video` (images + WAV) or `video-pipe` (ffmpeg) capture named `name`.
pub fn start_video(
    capture: &mut VideoCapture,
    demo: &DemoPlayback,
    tap: &AudioTap,
    cvars: &CvarRegistry,
    name: Option<&str>,
    fps: i32,
    pipe: bool,
) -> Result<String, String> {
    let base = base_dir(cvars)?;
    let videos = base.join(VIDEO_DIR);
    let demo_name = demo.name.rsplit('/').next().unwrap_or("demo").to_owned();
    let ext = cvars
        .get_str("cl_aviPipeExtension")
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .unwrap_or(DEFAULT_PIPE_EXTENSION)
        .to_owned();
    let suffix = if pipe {
        format!(".{ext}")
    } else {
        String::new()
    };
    let target = match name {
        Some(n) if n.eq_ignore_ascii_case("$demo") => videos.join(format!("{demo_name}{suffix}")),
        Some(n) => {
            etgold_vfs::normalize_vfs_path(&format!("{VIDEO_DIR}/{n}"))
                .map_err(|_| format!("^1invalid video name: {n}"))?;
            videos.join(format!("{n}{suffix}"))
        }
        None => next_free_numbered(&videos, &demo_name, &suffix)
            .ok_or_else(|| "^1ERROR: no free file names to create video".to_owned())?,
    };
    let rate = tap.sample_rate();
    let (kind, wav) = if pipe {
        let format = cvars
            .get_str("cl_aviPipeFormat")
            .unwrap_or(DEFAULT_PIPE_FORMAT)
            .to_owned();
        let wav = target.with_extension("tmp.wav");
        (
            SinkKind::Pipe {
                out: target.clone(),
                format,
                fps,
            },
            wav,
        )
    } else {
        let (format, quality) = screenshot_format(cvars);
        let wav = target.with_extension("wav");
        let kind = SinkKind::Images {
            dir: target.clone(),
            prefix: "frame".to_owned(),
            format,
            quality,
        };
        (kind, wav)
    };
    capture.start_session(kind, base.clone(), fps, false, Some((wav, rate)))?;
    Ok(format!(
        "Recording video to {} at {fps} fps",
        shown(&target, &base)
    ))
}

/// `CL_WriteWaveOpen`: `wav_record [name]`.
pub fn wav_record_command(
    capture: &mut VideoCapture,
    tap: &AudioTap,
    cvars: &CvarRegistry,
    args: &CmdArgs,
) -> String {
    if args.argc() > 2 {
        return "wav_record <wavname>".to_owned();
    }
    if capture.wav.is_some() {
        return "Already recording a wav file".to_owned();
    }
    let base = match base_dir(cvars) {
        Ok(b) => b,
        Err(e) => return e,
    };
    let dir = base.join(WAV_DIR);
    let path = if args.argc() == 2 {
        let name = args.argv(1);
        if etgold_vfs::normalize_vfs_path(&format!("{WAV_DIR}/{name}")).is_err() {
            return format!("^1invalid wav name: {name}");
        }
        dir.join(format!("{name}.wav"))
    } else {
        match (0..=9999)
            .map(|n| dir.join(format!("wav{n:04}.wav")))
            .find(|p| !p.exists())
        {
            Some(p) => p,
            None => dir.join("wav9999.wav"),
        }
    };
    match WavFile::create(&path, tap.sample_rate()) {
        Ok(file) => {
            capture.wav = Some(file);
            format!("Recording to {}", shown(&path, &base))
        }
        Err(err) => format!("^1wav_record: {err}"),
    }
}

/// `CL_WriteWaveClose`.
pub fn wav_stop(capture: &mut VideoCapture, cvars: &CvarRegistry) -> String {
    let Some(file) = capture.wav.take() else {
        return "Not recording a wav file".to_owned();
    };
    let shown_path = base_dir(cvars).map_or_else(
        |_| file.path.display().to_string(),
        |b| shown(&file.path, &b),
    );
    match file.close() {
        Ok(secs) => format!("Wrote {shown_path} ({secs:.1} s)"),
        Err(err) => format!("^1wav_record: {err}"),
    }
}

/// `PostUpdate` (after the demo frame): captures this frame when a step was scheduled, feeds
/// audio to the WAV files, then schedules the next fixed step (`CL_FrameHandleVideo`).
#[allow(clippy::too_many_arguments)]
pub fn video_frame_system(
    mut commands: Commands,
    real: Res<Time<Real>>,
    mut cvars: ResMut<CvarStore>,
    mut demo: ResMut<DemoPlayback>,
    mut capture: ResMut<VideoCapture>,
    tap: Res<AudioTap>,
    mut strategy: ResMut<TimeUpdateStrategy>,
    mut console: ResMut<ConsoleState>,
    pipelines: Option<Res<CapturePipelinesReady>>,
) {
    let avidemo = cvars.0.get_i32("cl_avidemo").unwrap_or(0);
    let demo_active = demo.active();
    if capture.session.is_none()
        && capture.wav.is_none()
        && capture.closing.is_empty()
        && !capture.fixed_time
        && !capture.capture_pending
        && !capture.demo_was_active
        && !demo_active
        && avidemo <= 0
        && !capture.has_finished.load(Ordering::Acquire)
        && !tap.shared.enabled.load(Ordering::Relaxed)
    {
        return;
    }

    let now = real.elapsed_secs_f64();
    let capture = &mut *capture;
    let playing = demo.phase == DemoPhase::Playing;
    let force = cvars.0.get_i32("cl_forceavidemo").unwrap_or(0) != 0;

    // `cl_avidemo N` starts / stops an image sequence.
    if avidemo > 0 && (playing || force) && capture.session.is_none() {
        let result = base_dir(&cvars.0).map(|base| {
            let name = if demo.name.is_empty() {
                "avidemo"
            } else {
                demo.name.as_str()
            };
            let (format, quality) = screenshot_format(&cvars.0);
            let dir = base
                .join(crate::screenshot::SCREENSHOT_DIR)
                .join(name.replace('/', "_"));
            (
                SinkKind::Images {
                    dir,
                    prefix: "shot".to_owned(),
                    format,
                    quality,
                },
                base,
            )
        });
        match result {
            Ok((kind, base)) => {
                let _ = capture.start_session(kind, base, avidemo, true, None);
            }
            Err(err) => {
                console.push_line(err);
                let _ = cvars.0.set("cl_avidemo", "0");
            }
        }
    }
    let stop_avidemo = capture
        .session
        .as_ref()
        .is_some_and(|s| s.avidemo && (avidemo <= 0 || !(playing || force)));
    let stop_video = capture
        .session
        .as_ref()
        .is_some_and(|s| !s.avidemo && !demo.active());
    if stop_avidemo || stop_video {
        capture.stop_session(now);
        if avidemo > 0 && !demo.active() {
            let _ = cvars.0.set("cl_avidemo", "0");
        }
    }
    let demo_active = demo.active();
    if std::mem::replace(&mut capture.demo_was_active, demo_active) && !demo_active {
        // `CL_DemoCompleted` closes the WAV.
        if capture.wav.is_some() {
            console.push_line(wav_stop(capture, &cvars.0));
        }
        if let Some(clip) = capture.clip.take()
            && clip.recording
        {
            console.push_line(format!(
                "^3democlip: {}: stopped early, {} frames were wanted",
                clip.name, clip.frames
            ));
        }
    }

    // A scheduled frame waits while the renderer still compiles pipelines.
    let paused = demo.paused;
    let active = capture.session.is_some() && (playing || force) && !paused;
    let pipelines_idle = pipelines
        .as_deref()
        .is_none_or(|p| p.0.load(Ordering::Relaxed));
    let hold = capture.pipeline_hold(active, pipelines_idle, Instant::now());

    // Audio.
    let want_audio =
        capture.wav.is_some() || capture.session.as_ref().is_some_and(|s| s.wav.is_some());
    tap.set_enabled(want_audio);
    if want_audio {
        let mut samples = std::mem::take(&mut capture.audio_scratch);
        samples.clear();
        tap.drain_into(&mut samples);
        if let Some(file) = capture.wav.as_mut() {
            file.push(&samples);
        }
        // The demo clock stands still while a frame is held: so does the video's audio.
        if !hold && let Some(file) = capture.session.as_mut().and_then(|s| s.wav.as_mut()) {
            file.push(&samples);
        }
        capture.audio_scratch = samples;
    }

    // Capture this frame.
    if active
        && !hold
        && std::mem::take(&mut capture.capture_pending)
        && let Some(session) = capture.session.as_mut()
    {
        session.capture(&mut commands);
    }

    // Democlip: count frames.
    if let Some(clip) = capture.clip.as_ref()
        && clip.recording
        && capture
            .session
            .as_ref()
            .is_some_and(|s| s.requested >= clip.frames)
    {
        capture.stop_session(now);
        if let Some(clip) = capture.clip.take() {
            console.push_line(format!(
                "democlip: {}: {} frames at {} fps",
                clip.name, clip.frames, clip.fps
            ));
        }
        demo.end_request = Some(String::new());
    }

    // Schedule the next frame.
    if hold && let Some(session) = capture.session.as_mut() {
        // Keep the demo clock on the held frame and restart the audio pacing from it.
        let video =
            Duration::from_secs_f64(session.scheduled as f64 / f64::from(session.fps.max(1)));
        session.started = Instant::now()
            .checked_sub(video)
            .unwrap_or_else(Instant::now);
        demo.fixed_step_ms = Some(0);
        capture.stall = capture_stall(0.0, true);
        *strategy = TimeUpdateStrategy::ManualDuration(Duration::ZERO);
        capture.fixed_time = true;
    } else if active && let Some(session) = capture.session.as_mut() {
        let timescale = cvars.0.get_f32("timescale").unwrap_or(1.0);
        // The mixer runs in real time: with audio, don't let the video get ahead of the clock.
        let audio = session.wav.is_some() || capture.wav.is_some();
        let video_ms = session.scheduled as f64 * 1000.0 / f64::from(session.fps.max(1));
        let lead_ms = if audio {
            video_ms - session.started.elapsed().as_secs_f64() * 1000.0
        } else {
            0.0
        };
        let ahead = lead_ms > 0.0;
        let backpressure = session.in_flight() >= MAX_IN_FLIGHT_FRAMES;
        let step = if ahead || backpressure {
            0
        } else {
            session.scheduled += 1;
            capture
                .stepper
                .next_step_ms(effective_capture_fps(session.fps, timescale))
        };
        demo.fixed_step_ms = Some(step);
        capture.capture_pending = step > 0;
        capture.stall = if step > 0 {
            Duration::ZERO
        } else {
            capture_stall(lead_ms, backpressure)
        };
        let step_ms = u64::try_from(step).unwrap_or(0);
        *strategy = TimeUpdateStrategy::ManualDuration(Duration::from_millis(step_ms));
        capture.fixed_time = true;
    } else {
        capture.capture_pending = false;
        capture.stall = Duration::ZERO;
        if std::mem::take(&mut capture.fixed_time) {
            demo.fixed_step_ms = None;
            capture.stepper.reset();
            *strategy = TimeUpdateStrategy::Automatic;
        }
    }

    // Finish stopped sessions once their frames are back.
    if !capture.closing.is_empty() {
        let finished = Arc::clone(&capture.finished);
        let has_finished = Arc::clone(&capture.has_finished);
        let mut i = 0;
        while i < capture.closing.len() {
            let s = &capture.closing[i];
            let due = s.drained() || s.stopping_since.is_some_and(|t| now - t > STOP_DRAIN_SECS);
            if due {
                capture
                    .closing
                    .swap_remove(i)
                    .close(Arc::clone(&finished), Arc::clone(&has_finished));
            } else {
                i += 1;
            }
        }
    }
    if capture.has_finished.swap(false, Ordering::AcqRel) {
        let lines: Vec<String> = match capture.finished.lock() {
            Ok(mut lines) if !lines.is_empty() => lines.drain(..).collect(),
            _ => Vec::new(),
        };
        for line in lines {
            console.push_line(line);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn avidemo_writes_exactly_fps_frames_per_demo_second() {
        for fps in [24, 25, 30, 60, 125, 144, 1000] {
            let mut stepper = FrameStepper::default();
            let steps: Vec<i32> = (0..fps * 3)
                .map(|_| stepper.next_step_ms(fps as f32))
                .collect();
            assert!(steps.iter().all(|&s| s >= 1));
            for second in steps.chunks(fps as usize) {
                assert_eq!(second.iter().sum::<i32>(), 1000, "{fps} fps");
            }
        }
        let mut stepper = FrameStepper::default();
        let steps: Vec<i32> = (0..6).map(|_| stepper.next_step_ms(60.0)).collect();
        assert_eq!(steps, vec![16, 17, 17, 16, 17, 17]);
        // Out-of-range rates are clamped.
        assert_eq!(FrameStepper::default().next_step_ms(5000.0), 1);
        assert_eq!(FrameStepper::default().next_step_ms(0.0), 1000);
    }

    #[test]
    fn capture_rate_follows_timescale() {
        assert_eq!(effective_capture_fps(60, 1.0), 60.0);
        assert_eq!(effective_capture_fps(60, 0.5), 120.0);
        assert_eq!(effective_capture_fps(60, 0.0), 60.0);
        assert_eq!(effective_capture_fps(600, 0.1), MAX_VIDEO_FPS);
    }

    #[test]
    fn wav_header_and_writer() {
        let h = wav_header(22_050, 2, 16, 1000);
        assert_eq!(&h[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes([h[4], h[5], h[6], h[7]]), 1036);
        assert_eq!(&h[8..16], b"WAVEfmt ");
        assert_eq!(u16::from_le_bytes([h[20], h[21]]), 1);
        assert_eq!(u16::from_le_bytes([h[22], h[23]]), 2);
        assert_eq!(u32::from_le_bytes([h[24], h[25], h[26], h[27]]), 22_050);
        assert_eq!(u32::from_le_bytes([h[28], h[29], h[30], h[31]]), 88_200);
        assert_eq!(u16::from_le_bytes([h[32], h[33]]), 4);
        assert_eq!(u16::from_le_bytes([h[34], h[35]]), 16);
        assert_eq!(&h[36..40], b"data");
        assert_eq!(u32::from_le_bytes([h[40], h[41], h[42], h[43]]), 1000);

        let mut w = WavWriter::new(Cursor::new(Vec::new()), 48_000, 2).unwrap();
        w.write_samples(&[0.0, 1.0, -1.0, 2.0]).unwrap();
        assert!((w.seconds() - 2.0 / 48_000.0).abs() < 1e-9);
        let bytes = w.finish().unwrap().into_inner();
        assert_eq!(bytes.len(), 44 + 8);
        assert_eq!(bytes[..44], wav_header(48_000, 2, 16, 8));
        let samples: Vec<i16> = bytes[44..]
            .chunks(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect();
        assert_eq!(samples, vec![0, i16::MAX, -i16::MAX, i16::MAX]);
    }

    #[test]
    fn ffmpeg_command_lines() {
        let args = ffmpeg_pipe_args(
            1280,
            720,
            60,
            "-c:v libx264 -crf 23",
            Path::new("v/a.tmp.mp4"),
        );
        let line = args.join(" ");
        assert!(line.starts_with("-y -f rawvideo -pix_fmt rgba -s 1280x720 -r 60 -i -"));
        assert!(line.ends_with("-c:v libx264 -crf 23 v/a.tmp.mp4"));

        let mux = ffmpeg_mux_args(
            Path::new("a.tmp.mp4"),
            Path::new("a.wav"),
            Path::new("a.mp4"),
            30.0,
            30.0,
        )
        .join(" ");
        assert!(!mux.contains("atempo"), "{mux}");
        assert!(mux.ends_with("-shortest a.mp4"));
        let mux = ffmpeg_mux_args(
            Path::new("a.tmp.mp4"),
            Path::new("a.wav"),
            Path::new("a.mp4"),
            33.0,
            30.0,
        )
        .join(" ");
        assert!(mux.contains("-af atempo=1.100000"), "{mux}");
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("etgold-video-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A `width`×1 readback in `format` with distinct channel bytes.
    fn readback(width: u32, format: TextureFormat) -> Image {
        use bevy::asset::RenderAssetUsages;
        use bevy::render::render_resource::{Extent3d, TextureDimension};
        let data = (0..width * 4).map(|i| (i * 37 % 251) as u8).collect();
        let size = Extent3d {
            width,
            height: 1,
            depth_or_array_layers: 1,
        };
        Image::new(
            size,
            TextureDimension::D2,
            data,
            format,
            RenderAssetUsages::default(),
        )
    }

    #[test]
    fn audio_ring_drains_without_locks_or_steady_state_allocation() {
        let ring = SampleRing::with_limit(64);
        let mut out = Vec::with_capacity(64);
        let buffer = out.as_ptr();
        let mut expected = 0.0f32;
        let mut next = 0.0f32;
        // Many wrap-arounds of the power-of-two storage keep the sample order.
        for round in 0..200 {
            let frames = 1 + round % 13;
            assert!(ring.push_frames(frames, |_| {
                next += 1.0;
                (next, -next)
            }));
            out.clear();
            ring.drain_into(&mut out);
            assert_eq!(out.len(), frames * 2);
            for pair in out.chunks(2) {
                expected += 1.0;
                assert_eq!(pair, [expected, -expected]);
            }
            assert!(ring.is_empty());
        }
        // The reused drain buffer never reallocated.
        assert_eq!(out.as_ptr(), buffer);

        // A block that doesn't fit is dropped whole (stereo frames stay aligned).
        let ring = SampleRing::with_limit(8);
        assert!(ring.push_frames(3, |_| (1.0, 2.0)));
        assert!(!ring.push_frames(2, |_| (3.0, 4.0)));
        assert_eq!(ring.len(), 6);
        ring.clear();
        assert!(ring.is_empty());
    }

    #[test]
    fn audio_tap_collects_only_while_enabled() {
        let tap = AudioTap::default();
        let mut out = Vec::new();
        tap.drain_into(&mut out);
        assert!(out.is_empty());
        // The audio thread finds no ring (and drops nothing into a lock) until enabled.
        assert!(tap.shared.ring.get().is_none());
        tap.set_enabled(true);
        let ring = tap.shared.ring.get().expect("allocated on enable");
        assert!(ring.push_frames(2, |i| (i as f32, 0.5)));
        tap.drain_into(&mut out);
        assert_eq!(out, vec![0.0, 0.5, 1.0, 0.5]);
        // Toggling clears stale samples.
        assert!(ring.push_frames(1, |_| (0.25, 0.25)));
        tap.set_enabled(false);
        tap.set_enabled(true);
        out.clear();
        tap.drain_into(&mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn wav_file_is_written_on_its_own_thread() {
        let dir = temp_dir("wav-thread");
        let path = dir.join("a.wav");
        let mut file = WavFile::create(&path, 48_000).unwrap();
        file.push(&[0.0, 1.0]);
        file.push(&[]);
        file.push(&[-1.0, 0.5]);
        let secs = file.close().unwrap();
        assert!((secs - 2.0 / 48_000.0).abs() < 1e-9);
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(bytes[..44], wav_header(48_000, 2, 16, 8));
        let samples: Vec<i16> = bytes[44..]
            .chunks(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect();
        assert_eq!(samples, vec![0, i16::MAX, -i16::MAX, 16_384]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn video_wav_is_padded_to_the_frame_count() {
        // Measured: `democlip ... 30 avi` wrote 300 frames (10.000 s) but only 9.963 s of WAV,
        // because the audio stops when the last frame is requested.
        let dir = temp_dir("wav-pad");
        let path = dir.join("a.wav");
        let mut file = WavFile::create(&path, 48_000).unwrap();
        file.push(&vec![0.25; 2 * 47_000]);
        assert!((file.seconds() - 47_000.0 / 48_000.0).abs() < 1e-9);
        file.pad_to(1.0);
        assert!((file.seconds() - 1.0).abs() < 1e-9);
        // Never truncates; a longer target pads in one-second chunks.
        file.pad_to(0.5);
        file.pad_to(3.5);
        let secs = file.close().unwrap();
        assert!((secs - 3.5).abs() < 1e-9);
        let bytes = std::fs::read(&path).unwrap();
        let sample = |i: usize| i16::from_le_bytes([bytes[44 + 2 * i], bytes[45 + 2 * i]]);
        // The recorded audio stays at the start, the silence goes at the end.
        assert_eq!(sample(0), 8192);
        assert_eq!(sample(2 * 47_000), 0);
        assert_eq!(bytes.len(), 44 + 2 * 2 * 48_000 * 7 / 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn frames_wait_for_compiling_pipelines() {
        // Measured: without this the first ~10 frames of a `democlip` had no world (Bevy skips
        // draws whose pipelines are still compiling after the seek / map load).
        let t0 = Instant::now();
        let mut capture = VideoCapture {
            capture_pending: true,
            ..VideoCapture::default()
        };
        // Compiling: hold; then idle, but only after PIPELINES_READY_FRAMES frames.
        assert!(capture.pipeline_hold(true, false, t0));
        for i in 1..PIPELINES_READY_FRAMES {
            assert!(capture.pipeline_hold(true, true, t0), "idle frame {i}");
        }
        assert!(!capture.pipeline_hold(true, true, t0));
        // Nothing pending, inactive or paused: never held.
        let mut idle = VideoCapture::default();
        assert!(!idle.pipeline_hold(true, false, t0));
        let mut inactive = VideoCapture {
            capture_pending: true,
            ..VideoCapture::default()
        };
        assert!(!inactive.pipeline_hold(false, false, t0));
        // A pipeline that never finishes: give up after MAX_PIPELINE_HOLD_SECS, for good.
        let mut stuck = VideoCapture {
            capture_pending: true,
            ..VideoCapture::default()
        };
        assert!(stuck.pipeline_hold(true, false, t0));
        let late = t0 + Duration::from_secs_f64(MAX_PIPELINE_HOLD_SECS);
        assert!(!stuck.pipeline_hold(true, false, late));
        assert!(!stuck.pipeline_hold(true, false, late + Duration::from_secs(1)));
    }

    #[test]
    fn held_back_steps_nap_instead_of_spinning() {
        assert_eq!(capture_stall(0.0, false), Duration::ZERO);
        assert_eq!(capture_stall(-12.0, false), Duration::ZERO);
        assert_eq!(capture_stall(f64::NAN, false), Duration::ZERO);
        // Ahead of the audio clock: sleep the lead, at least 1 ms, at most 20 ms.
        assert_eq!(capture_stall(0.2, false), Duration::from_millis(1));
        assert_eq!(capture_stall(7.5, false), Duration::from_micros(7_500));
        assert_eq!(capture_stall(400.0, false), Duration::from_millis(20));
        // Encoder backpressure: a short nap while it catches up.
        assert_eq!(capture_stall(0.0, true), Duration::from_millis(2));
        assert_eq!(capture_stall(9.0, true), Duration::from_millis(9));
        assert_eq!(VideoCapture::default().stall(), Duration::ZERO);
    }

    #[test]
    fn readbacks_are_converted_in_place() {
        for format in [TextureFormat::Bgra8UnormSrgb, TextureFormat::Rgba8UnormSrgb] {
            let frame = readback(5, format);
            let expected = frame.clone().try_into_dynamic().unwrap();
            let pixels = frame.data.as_ref().unwrap().as_ptr();
            let converted = frame_image(frame).unwrap();
            assert_eq!(converted, expected, "{format:?}");
            let DynamicImage::ImageRgba8(rgba) = converted else {
                panic!("{format:?}: not RGBA8");
            };
            // The readback buffer itself was reused: no framebuffer copy.
            assert_eq!(rgba.as_raw().as_ptr(), pixels, "{format:?}");
        }
        let bgra = readback(1, TextureFormat::Bgra8Unorm);
        let raw = bgra.data.clone().unwrap();
        let DynamicImage::ImageRgba8(rgba) = frame_image(bgra).unwrap() else {
            panic!("not RGBA8");
        };
        assert_eq!(rgba.as_raw()[..], [raw[2], raw[1], raw[0], raw[3]]);
    }

    #[test]
    fn image_sequences_encode_every_frame_on_worker_threads() {
        let dir = temp_dir("sequence");
        let worker = FrameWorker {
            kind: SinkKind::Images {
                dir: dir.clone(),
                prefix: "shot".to_owned(),
                format: ScreenshotFormat::Tga,
                quality: 90,
            },
            base: dir.clone(),
            ffmpeg: None,
            written: 0,
            error: None,
        };
        let (tx, rx) = channel();
        for index in [3u64, 0, 5, 1, 4, 2] {
            tx.send((index, readback(4, TextureFormat::Bgra8UnormSrgb)))
                .unwrap();
        }
        drop(tx);
        let written = Arc::new(AtomicU64::new(0));
        let worker = run_worker(
            worker,
            rx,
            Arc::new(AtomicBool::new(false)),
            Arc::clone(&written),
        );
        assert_eq!(worker.error, None);
        assert_eq!(worker.written, 6);
        assert_eq!(written.load(Ordering::Relaxed), 6);
        // Same bytes as encoding the converted copy the old way.
        let reference = dir.join("reference.tga");
        let old = readback(4, TextureFormat::Bgra8UnormSrgb)
            .try_into_dynamic()
            .unwrap();
        write_image(&old, &reference, ScreenshotFormat::Tga, 90, false).unwrap();
        let reference = std::fs::read(reference).unwrap();
        for index in 0..6 {
            let frame = std::fs::read(dir.join(format!("shot{index:06}.tga"))).unwrap();
            assert_eq!(frame, reference, "frame {index}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn numbered_video_names_skip_existing() {
        let dir = std::env::temp_dir().join(format!("etgold-video-names-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(
            next_free_numbered(&dir, "demo1", ".mp4").unwrap(),
            dir.join("demo1_0000.mp4")
        );
        std::fs::write(dir.join("demo1_0000.mp4"), b"x").unwrap();
        assert_eq!(
            next_free_numbered(&dir, "demo1", ".mp4").unwrap(),
            dir.join("demo1_0001.mp4")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
