//! Video capture from demos (#105), after ET:Legacy `src/client/cl_main.c` (`video`,
//! `video-pipe`, `stopvideo`, `wav_record`, `wav_stoprecord`, `cl_avidemo`, `cl_forceavidemo`,
//! `cl_aviFrameRate`, `cl_aviPipeFormat`, `cl_aviPipeExtension`, `CL_VideoFrameStep`) and
//! `cl_demo.c` (`democlip`).
//!
//! - Capture locks the simulation to a fixed step: while a demo plays and `cl_avidemo N` is set
//!   or a `video` is recording, every frame advances the demo clock (and Bevy's clock, through
//!   [`TimeUpdateStrategy::ManualDuration`]) by `CL_VideoFrameStep` whole milliseconds, carrying
//!   the fraction, so exactly `N` frames are captured per demo second.
//! - Frames are read back with Bevy's [`Screenshot`] and handed to one worker thread, which
//!   re-orders them and writes numbered images (`cl_avidemo`, `video`) or raw RGBA frames into
//!   an `ffmpeg` process on stdin (`video-pipe`; only spawned by that command).
//! - Audio is tapped from the Firewheel main bus ([`CaptureTapNode`]) into a 16-bit stereo WAV
//!   (`wav_record`, and alongside `video` / `video-pipe`). The mixer runs in real time, so while
//!   audio is captured the fixed steps are held back to wall-clock pace; `video-pipe` muxes the
//!   WAV in a second `ffmpeg` pass (with `atempo` correcting any residual drift when rendering
//!   was slower than real time).

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bevy::prelude::*;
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

// ---------------------------------------------------------------------------------------------
// Frame timing
// ---------------------------------------------------------------------------------------------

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
        })
    }

    /// Appends interleaved `[-1, 1]` samples as 16-bit PCM.
    pub fn write_samples(&mut self, samples: &[f32]) -> io::Result<()> {
        let mut bytes = Vec::with_capacity(samples.len() * 2);
        for &s in samples {
            let v = (s.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16;
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        self.out.write_all(&bytes)?;
        let added = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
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

/// An open WAV file.
#[derive(Debug)]
pub struct WavFile {
    /// Path on disk.
    pub path: PathBuf,
    writer: WavWriter<BufWriter<File>>,
}

impl WavFile {
    /// Creates `path` (and parent folders).
    pub fn create(path: &Path, sample_rate: u32) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let writer = WavWriter::new(BufWriter::new(File::create(path)?), sample_rate, 2)?;
        Ok(Self {
            path: path.to_path_buf(),
            writer,
        })
    }

    /// Closes the file; returns its length in seconds.
    pub fn close(self) -> io::Result<f64> {
        let secs = self.writer.seconds();
        self.writer.finish()?;
        Ok(secs)
    }
}

// ---------------------------------------------------------------------------------------------
// Mixer tap
// ---------------------------------------------------------------------------------------------

/// State shared between the audio thread tap and the main thread.
#[derive(Debug, Default)]
pub struct TapShared {
    /// Samples are only collected while enabled.
    pub enabled: AtomicBool,
    /// Output stream sample rate.
    pub sample_rate: AtomicU32,
    /// Interleaved stereo samples since the last drain.
    pub buffer: Mutex<Vec<f32>>,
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
        if self.shared.enabled.swap(on, Ordering::AcqRel) != on
            && let Ok(mut buf) = self.shared.buffer.lock()
        {
            buf.clear();
        }
    }

    /// Takes the collected samples.
    pub fn drain(&self) -> Vec<f32> {
        self.shared
            .buffer
            .lock()
            .map(|mut b| std::mem::take(&mut *b))
            .unwrap_or_default()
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
        let silent = info.in_silence_mask.all_channels_silent(2);
        let left = buffers.inputs.first();
        let right = buffers.inputs.get(1).or(left);
        if let Ok(mut buf) = self.shared.buffer.lock()
            && buf.len() < MAX_TAP_SAMPLES
        {
            for i in 0..info.frames {
                let (l, r) = match (silent, left, right) {
                    (false, Some(l), Some(r)) => (l[i], r[i]),
                    _ => (0.0, 0.0),
                };
                buf.push(l);
                buf.push(r);
            }
        }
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

/// Frame writer running on its own thread.
struct FrameWorker {
    kind: SinkKind,
    base: PathBuf,
    ffmpeg: Option<(Child, ChildStdin, u32, u32, PathBuf)>,
    written: u64,
    error: Option<String>,
}

impl FrameWorker {
    fn tmp_video(out: &Path) -> PathBuf {
        let ext = out.extension().and_then(|e| e.to_str()).unwrap_or("mp4");
        out.with_extension(format!("tmp.{ext}"))
    }

    fn write(&mut self, index: u64, image: Image) {
        if self.error.is_some() {
            return;
        }
        let dynamic = match image.try_into_dynamic() {
            Ok(img) => img,
            Err(err) => {
                self.error = Some(format!("frame {index}: {err}"));
                return;
            }
        };
        match &self.kind {
            SinkKind::Images {
                dir,
                prefix,
                format,
                quality,
            } => {
                let path = dir.join(format!("{prefix}{index:06}.{}", format.extension()));
                if let Err(err) = write_image(&dynamic, &path, *format, *quality, false) {
                    self.error = Some(format!(
                        "couldn't write {}: {err}",
                        shown(&path, &self.base)
                    ));
                    return;
                }
            }
            SinkKind::Pipe { out, format, fps } => {
                let mut rgba = dynamic.to_rgba8();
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
                    match cmd.spawn() {
                        Ok(mut child) => match child.stdin.take() {
                            Some(stdin) => self.ffmpeg = Some((child, stdin, w, h, tmp)),
                            None => {
                                let _ = child.kill();
                                self.error = Some("ffmpeg has no stdin".to_owned());
                                return;
                            }
                        },
                        Err(err) => {
                            self.error = Some(format!(
                                "couldn't start ffmpeg ({err}); make sure ffmpeg is in PATH"
                            ));
                            return;
                        }
                    }
                }
                let Some((_, stdin, w, h, _)) = self.ffmpeg.as_mut() else {
                    return;
                };
                if rgba.dimensions() != (*w, *h) {
                    rgba = image::imageops::resize(
                        &rgba,
                        *w,
                        *h,
                        image::imageops::FilterType::Triangle,
                    );
                }
                if let Err(err) = stdin.write_all(rgba.as_raw()) {
                    self.error = Some(format!("ffmpeg pipe closed ({err}), see the -log.txt"));
                    return;
                }
            }
        }
        self.written += 1;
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
                drop(stdin);
                let ok = child.wait().is_ok_and(|s| s.success());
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
            move |captured: On<ScreenshotCaptured>| {
                let _ = tx.send((index, captured.image.clone()));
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
        let wav = self.wav.take();
        let fps = self.fps;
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
}

impl VideoCapture {
    /// A video (or `cl_avidemo` sequence) is being captured (`CL_VideoRecording`).
    #[must_use]
    pub fn recording(&self) -> bool {
        self.session.is_some()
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

    // Audio.
    let want_audio =
        capture.wav.is_some() || capture.session.as_ref().is_some_and(|s| s.wav.is_some());
    tap.set_enabled(want_audio);
    if want_audio {
        let samples = tap.drain();
        if let Some(file) = capture.wav.as_mut() {
            let _ = file.writer.write_samples(&samples);
        }
        if let Some(file) = capture.session.as_mut().and_then(|s| s.wav.as_mut()) {
            let _ = file.writer.write_samples(&samples);
        }
    }

    // Capture this frame.
    let paused = demo.paused;
    let active = capture.session.is_some() && (playing || force) && !paused;
    if active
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
    if active && let Some(session) = capture.session.as_mut() {
        let timescale = cvars.0.get_f32("timescale").unwrap_or(1.0);
        // The mixer runs in real time: with audio, don't let the video get ahead of the clock.
        let audio = session.wav.is_some() || capture.wav.is_some();
        let video_ms = session.scheduled as f64 * 1000.0 / f64::from(session.fps.max(1));
        let ahead = audio && video_ms > session.started.elapsed().as_secs_f64() * 1000.0;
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
        let step_ms = u64::try_from(step).unwrap_or(0);
        *strategy = TimeUpdateStrategy::ManualDuration(Duration::from_millis(step_ms));
        capture.fixed_time = true;
    } else {
        capture.capture_pending = false;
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
