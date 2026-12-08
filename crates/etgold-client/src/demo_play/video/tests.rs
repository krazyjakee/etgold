use super::audio_tap::*;
use super::encode::*;
use super::wav::*;

use std::io::Cursor;

use super::*;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;
use image::DynamicImage;

use crate::screenshot::{ScreenshotFormat, write_image};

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
        assert_eq!(ring.len(), 0);
    }
    // The reused drain buffer never reallocated.
    assert_eq!(out.as_ptr(), buffer);

    // A block that doesn't fit is dropped whole (stereo frames stay aligned).
    let ring = SampleRing::with_limit(8);
    assert!(ring.push_frames(3, |_| (1.0, 2.0)));
    assert!(!ring.push_frames(2, |_| (3.0, 4.0)));
    assert_eq!(ring.len(), 6);
    ring.clear();
    assert_eq!(ring.len(), 0);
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

#[test]
fn pipe_format_allowlist_blocks_injected_inputs_and_outputs() {
    validate_pipe_format(DEFAULT_PIPE_FORMAT).unwrap();
    validate_pipe_format("").unwrap();
    validate_pipe_format("-c:v libx265 -crf 20 -an -x264-params keyint=60:min-keyint=60").unwrap();
    for hostile in [
        "-i https://evil.example/x",
        "-attach /home/u/.ssh/id_rsa",
        "-vf movie=/etc/passwd",
        "-crf 23 /home/u/.bashrc",
        "-crf",
        "-preset -i",
        "-f data",
        "-c:v ..\\..\\x",
    ] {
        assert!(validate_pipe_format(hostile).is_err(), "{hostile}");
    }
    assert!(valid_pipe_extension(DEFAULT_PIPE_EXTENSION));
    assert!(valid_pipe_extension("mkv"));
    for bad in ["", "mp4/../../x", "..", "m.p4", "toolongext", "mp 4"] {
        assert!(!valid_pipe_extension(bad), "{bad}");
    }
}
