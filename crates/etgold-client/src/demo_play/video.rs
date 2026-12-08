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

mod audio_tap;
mod encode;
#[cfg(test)]
mod tests;
mod wav;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bevy::prelude::*;
use bevy::render::view::window::screenshot::{Screenshot, ScreenshotCaptured};
use bevy::time::TimeUpdateStrategy;
use etgold_cvar::{CmdArgs, CvarRegistry};

use super::player::{DemoPhase, DemoPlayback, clamp_timescale};
use crate::cmd::home_game_dir;
use crate::screenshot::{DEFAULT_JPEG_QUALITY, ScreenshotFormat};
use crate::ui::{ConsoleState, CvarStore};

pub use self::audio_tap::{AudioTap, CaptureTapNode, connect_audio_tap_system};
use self::encode::{FrameWorker, SinkKind, run_worker, shown};
use self::wav::WavFile;
pub use self::wav::wav_header;

/// Default `cl_aviFrameRate`.
pub const DEFAULT_AVI_FRAME_RATE: i32 = 25;
/// Default `cl_aviPipeFormat` (ffmpeg encoder options).
pub const DEFAULT_PIPE_FORMAT: &str = "-preset medium -crf 23 -vcodec libx264 -flags +cgop \
     -pix_fmt yuvj420p -bf 2 -codec:a aac -strict -2 -b:a 160k -movflags faststart";
/// Default `cl_aviPipeExtension`.
pub const DEFAULT_PIPE_EXTENSION: &str = "mp4";
/// ffmpeg encoder options `cl_aviPipeFormat` may use, each followed by one value.
///
/// The cvar is archived, so a hostile config could otherwise inject extra inputs (`-i
/// https://…`, `-attach ~/.ssh/id_rsa`), filters that read files (`-vf movie=…`), or extra
/// positional output paths that overwrite arbitrary files the next time a video is recorded.
const PIPE_FORMAT_VALUE_OPTIONS: &[&str] = &[
    "preset",
    "crf",
    "qp",
    "cq",
    "vcodec",
    "c:v",
    "codec:v",
    "pix_fmt",
    "b:v",
    "maxrate",
    "minrate",
    "bufsize",
    "profile:v",
    "level",
    "tune",
    "g",
    "bf",
    "flags",
    "movflags",
    "strict",
    "acodec",
    "c:a",
    "codec:a",
    "b:a",
    "ar",
    "ac",
    "threads",
    "rc",
    "row-mt",
    "cpu-used",
    "deadline",
    "quality",
    "x264-params",
    "x265-params",
    "svtav1-params",
    "vtag",
    "tag:v",
];
/// Value-less ffmpeg flags `cl_aviPipeFormat` may use.
const PIPE_FORMAT_FLAG_OPTIONS: &[&str] = &["an", "sn", "dn"];

/// Validates `cl_aviPipeFormat` against [`PIPE_FORMAT_VALUE_OPTIONS`] and
/// [`PIPE_FORMAT_FLAG_OPTIONS`]: every token is an allowlisted option or that option's value,
/// and no value names a path or URL.
pub fn validate_pipe_format(format: &str) -> Result<(), String> {
    let mut tokens = format.split_whitespace();
    while let Some(token) = tokens.next() {
        let Some(option) = token.strip_prefix('-') else {
            return Err(format!("unexpected cl_aviPipeFormat argument '{token}'"));
        };
        if PIPE_FORMAT_FLAG_OPTIONS.contains(&option) {
            continue;
        }
        if !PIPE_FORMAT_VALUE_OPTIONS.contains(&option) {
            return Err(format!("cl_aviPipeFormat option '{token}' is not allowed"));
        }
        let Some(value) = tokens.next() else {
            return Err(format!("cl_aviPipeFormat option '{token}' has no value"));
        };
        let negative_number = value.parse::<i64>().is_ok_and(|n| n < 0);
        if (value.starts_with('-') && !negative_number) || value.contains(['/', '\\']) {
            return Err(format!(
                "cl_aviPipeFormat value '{value}' for '{token}' is not allowed"
            ));
        }
    }
    Ok(())
}

/// `true` when `cl_aviPipeExtension` is a plain extension (1-8 ASCII letters/digits), so it
/// cannot add path separators or `..` to the output file name.
#[must_use]
pub fn valid_pipe_extension(ext: &str) -> bool {
    (1..=8).contains(&ext.len()) && ext.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Video folder under `<fs_game>/`.
pub const VIDEO_DIR: &str = "videos";
/// `wav_record` folder under `<fs_game>/`.
pub const WAV_DIR: &str = "wav";
/// Highest frame rate (`cl_aviFrameRate` range).
pub const MAX_VIDEO_FPS: f32 = 1000.0;
/// Wait this long for in-flight frame readbacks after `stopvideo`.
pub const STOP_DRAIN_SECS: f64 = 2.0;
/// Maximum unread/unencoded video capture frames allowed in flight before applying backpressure.
const MAX_IN_FLIGHT_FRAMES: u64 = 16;
/// Longest nap while the video waits for the audio clock (keeps the window responsive).
const MAX_AUDIO_STALL_MS: f64 = 20.0;
/// Nap while the encoder works through its backlog.
const BACKPRESSURE_STALL_MS: f64 = 2.0;
/// Consecutive frames the pipeline cache must report idle before a held frame is captured:
/// the flag comes from the render world a frame or two behind, and entities spawned by a map
/// load or seek only request their pipelines once they are queued (as `--screenshot` waits).
const PIPELINES_READY_FRAMES: u32 = 8;
/// Capture a held frame anyway after this long, so a pipeline that never finishes compiling
/// cannot stall a recording.
const MAX_PIPELINE_HOLD_SECS: f64 = 5.0;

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

    /// Marks this capture state as actively recording without spawning a worker thread or
    /// touching disk (for unit tests in sibling modules).
    #[cfg(test)]
    pub(crate) fn set_recording_for_test(&mut self) {
        self.session = Some(VideoSession {
            fps: DEFAULT_AVI_FRAME_RATE,
            avidemo: false,
            requested: 0,
            received: Arc::new(AtomicU64::new(0)),
            written: Arc::new(AtomicU64::new(0)),
            tx: None,
            closed: Arc::new(AtomicBool::new(true)),
            worker: None,
            wav: None,
            scheduled: 0,
            started: Instant::now(),
            stopping_since: None,
        });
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
    if pipe && !valid_pipe_extension(&ext) {
        return Err(format!("^1invalid cl_aviPipeExtension: {ext}"));
    }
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
        validate_pipe_format(&format).map_err(|err| format!("^1{err}"))?;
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
