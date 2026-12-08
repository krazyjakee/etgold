//! Frame sinks: numbered image encoders and the buffered `ffmpeg` pipe (`video-pipe`), plus the soundtrack mux pass.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;
use image::DynamicImage;

use crate::screenshot::{ScreenshotFormat, write_image};

/// Buffer in front of `ffmpeg`'s stdin.
const PIPE_BUFFER_BYTES: usize = 1 << 20;
/// Most threads encoding an image sequence.
const MAX_IMAGE_ENCODERS: usize = 4;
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
pub(super) fn shown(path: &Path, base: &Path) -> String {
    path.strip_prefix(base)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// Encoder flags allowed in `cl_aviPipeFormat`. Every flag takes a single safe scalar value;
/// input/output, filter, protocol, and arbitrary path flags (`-i`, `-f`, `-vf`, `-af`,
/// `-filter_complex`, `-protocol_whitelist`, positional paths/URLs) are rejected.
const ALLOWED_FFMPEG_PIPE_FLAGS: &[&str] = &[
    "-preset",
    "-tune",
    "-crf",
    "-qp",
    "-vcodec",
    "-c:v",
    "-codec:v",
    "-acodec",
    "-c:a",
    "-codec:a",
    "-b:v",
    "-b:a",
    "-maxrate",
    "-bufsize",
    "-pix_fmt",
    "-profile:v",
    "-level",
    "-bf",
    "-g",
    "-keyint_min",
    "-flags",
    "-movflags",
    "-strict",
    "-threads",
    "-color_primaries",
    "-color_trc",
    "-colorspace",
    "-color_range",
    "-x264-params",
    "-x265-params",
    "-rc",
    "-cq",
];

fn is_safe_ffmpeg_value(flag: &str, val: &str) -> bool {
    if val.is_empty() || val.len() > 128 {
        return false;
    }
    if val.starts_with('-') {
        // `-strict -2` / `-strict -1` is used by stock ET:Legacy `DEFAULT_PIPE_FORMAT`.
        return flag == "-strict" && matches!(val, "-2" | "-1");
    }
    if val.contains("://") || val.contains(['/', '\\', '\0']) {
        return false;
    }
    val.bytes().all(|b| {
        b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'+' | b'=' | b',' | b'-')
    })
}

fn sanitize_ffmpeg_pipe_format(format: &str) -> Option<Vec<String>> {
    let tokens: Vec<&str> = format.split_whitespace().collect();
    if tokens.is_empty() || !tokens.len().is_multiple_of(2) || tokens.len() > 64 {
        return None;
    }
    let mut out = Vec::with_capacity(tokens.len());
    for pair in tokens.as_chunks::<2>().0 {
        let flag = pair[0];
        let val = pair[1];
        if !ALLOWED_FFMPEG_PIPE_FLAGS.contains(&flag) || !is_safe_ffmpeg_value(flag, val) {
            return None;
        }
        out.push(flag.to_owned());
        out.push(val.to_owned());
    }
    Some(out)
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
    if let Some(safe_opts) = sanitize_ffmpeg_pipe_format(format) {
        args.extend(safe_opts);
    } else {
        warn!(
            format,
            "cl_aviPipeFormat contains disallowed ffmpeg arguments; falling back to default"
        );
        args.extend(
            super::DEFAULT_PIPE_FORMAT
                .split_whitespace()
                .map(str::to_owned),
        );
    }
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
pub(super) fn frame_image(frame: Image) -> Result<DynamicImage, String> {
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
pub(super) struct FrameWorker {
    pub(super) kind: SinkKind,
    pub(super) base: PathBuf,
    pub(super) ffmpeg: Option<(Child, BufWriter<ChildStdin>, u32, u32, PathBuf)>,
    pub(super) written: u64,
    pub(super) error: Option<String>,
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
    pub(super) fn finish(mut self, wav: Option<(PathBuf, f64)>, fps: i32) -> String {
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
pub(super) fn run_worker(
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
