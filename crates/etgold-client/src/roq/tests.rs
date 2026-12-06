use std::num::NonZeroU32;
use std::sync::Arc;

use bevy::image::{ImageAddressMode, ImageSampler};
use bevy::prelude::*;
use bevy_seedling::firewheel::sample_resource::{SampleResource, SampleResourceInfo};
use etgold_cvar::{CvarFlags, CvarRegistry};

use super::audio::{RoqPcmAudio, decode_dpcm_mono, decode_dpcm_stereo, extract_roq_audio};
use super::decoder::{
    ROQ_DEFAULT_FPS, ROQ_FILE, ROQ_INFO, ROQ_QUAD_CODEBOOK, ROQ_QUAD_VQ, ROQ_SOUND_STEREO,
    RoqDecoder, RoqError, RoqStep, clear_opaque_black,
};
use super::player::{
    CinematicLaunchConfig, CinematicPlayerState, demo_or_capture_suppresses_intro,
    should_play_startup_intro, should_render_active_cinematic, should_skip_cinematic,
    startup_intro_cinematic_system, update_cinematic_playback_system,
};
use super::{create_roq_bevy_image, resolve_roq_candidates};
use crate::audio::MusicCommand;
use crate::demo_play::video::ClipJob;
use crate::demo_play::{DemoPhase, DemoPlayback, VideoCapture};
use crate::ui::menu_backdrop::MenuFadeTrigger;
use crate::ui::{CvarStore, UiScreen};

fn push_chunk(out: &mut Vec<u8>, id: u16, arg: u16, payload: &[u8]) {
    out.extend_from_slice(&id.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&arg.to_le_bytes());
    out.extend_from_slice(payload);
}

fn roq_header(fps: u16) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&ROQ_FILE.to_le_bytes());
    out.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    out.extend_from_slice(&fps.to_le_bytes());
    out
}

#[test]
fn decodes_synthetic_roq_info_codebook_vq_and_motion_frames() {
    let mut stream = roq_header(30);

    // ROQ_INFO: 16x16 frame.
    let mut info = Vec::new();
    info.extend_from_slice(&16u16.to_le_bytes());
    info.extend_from_slice(&16u16.to_le_bytes());
    info.extend_from_slice(&8u16.to_le_bytes());
    info.extend_from_slice(&4u16.to_le_bytes());
    push_chunk(&mut stream, ROQ_INFO, 0, &info);

    // ROQ_QUAD_CODEBOOK: 2 entries of 2x2 (`nv1 = 2`), 1 entry of 4x4 (`nv2 = 1`).
    // Entry 0: bright neutral (Y=200, Cb=128, Cr=128) -> (200, 200, 200, 255).
    // Entry 1: dark neutral (Y=40, Cb=128, Cr=128) -> (40, 40, 40, 255).
    let cb_payload = [
        200, 200, 200, 200, 128, 128, // cb2[0]
        40, 40, 40, 40, 128, 128, // cb2[1]
        0, 1, 1, 0, // cb4[0]: checkerboard of bright/dark 2x2 cells
    ];
    push_chunk(&mut stream, ROQ_QUAD_CODEBOOK, (2 << 8) | 1, &cb_payload);

    // Frame 1 (ROQ_QUAD_VQ): 16x16 has four 8x8 blocks.
    // Codes (MSB first in u16):
    //   block 0 (0,0) = 2 (SLD 4x4 doubled, idx 0)
    //   block 1 (8,0) = 3 (CCC -> four 4x4 sub-blocks:
    //       sub 0 = 2 (SLD 4x4 idx 0), sub 1 = 3 (CCC four 2x2s [0,0,0,0]),
    //       sub 2 = 0 (MOT skip -> black), sub 3 = 2 (SLD 4x4 idx 0))
    //   block 2 (0,8) = 0 (MOT skip -> black)
    //   block 3 (8,8) = 2 (SLD 4x4 doubled, idx 0)
    // First 8 codes: [2, 3, 2, 3, 0, 2, 0, 2]
    #[allow(clippy::identity_op)]
    let word0: u16 =
        (2 << 14) | (3 << 12) | (2 << 10) | (3 << 8) | (0 << 6) | (2 << 4) | (0 << 2) | 2;
    let mut vq1 = Vec::new();
    vq1.extend_from_slice(&word0.to_le_bytes());
    vq1.push(0); // block 0 SLD idx 0
    vq1.push(0); // block 1 sub 0 SLD idx 0
    vq1.extend_from_slice(&[0, 0, 0, 0]); // block 1 sub 1 CCC 2x2x4
    vq1.push(0); // block 1 sub 3 SLD idx 0
    vq1.push(0); // block 3 SLD idx 0
    push_chunk(&mut stream, ROQ_QUAD_VQ, 0, &vq1);

    // Frame 2 (ROQ_QUAD_VQ): block 2 (0,8) copies block 0 (0,0) via motion vector dy = -8.
    // dy = 8 - (arg & 0xf) - my_mean => want dy = -8 with my_mean = 8 (chunk_arg low byte = 8)
    // and arg = 0x88 (dx = 8 - 8 - 0 = 0, dy = 8 - 8 - 8 = -8).
    // Codes: [0 (MOT), 0 (MOT), 1 (FCC), 0 (MOT), 0, 0, 0, 0].
    let word1: u16 = 1 << 10;
    let mut vq2 = Vec::new();
    vq2.extend_from_slice(&word1.to_le_bytes());
    vq2.push(0x88);
    push_chunk(&mut stream, ROQ_QUAD_VQ, 0x0008, &vq2);

    let mut dec = RoqDecoder::new(Arc::from(stream)).expect("valid RoQ");
    assert_eq!(dec.frame_rate(), 30);
    assert!(dec.advance_to_next_video_frame());
    assert_eq!((dec.width(), dec.height()), (16, 16));

    let f1 = dec.current_frame_rgba().to_vec();
    // Top-left (0,0) is cb2[0] -> 200, (4,0) is cb2[1] -> 40 (doubled 4x4).
    assert_eq!(&f1[0..4], &[200, 200, 200, 255]);
    assert_eq!(&f1[4 * 4..4 * 4 + 4], &[40, 40, 40, 255]);
    // Block 2 (0,8) was skipped from black initial buffer.
    let b2_off = (8 * 16) * 4;
    assert_eq!(&f1[b2_off..b2_off + 4], &[0, 0, 0, 255]);

    // Frame 2 motion-copies (0,0) down to (0,8).
    assert!(dec.advance_to_next_video_frame());
    let f2 = dec.current_frame_rgba();
    assert_eq!(&f2[b2_off..b2_off + 4], &[200, 200, 200, 255]);
    assert!(!dec.advance_to_next_video_frame());
}

/// The previous decoder (`prev_frame` pre-copy, per-pixel bounds-checked writes), kept as
/// the parity reference for the row-copy decoder.
mod reference {
    use super::super::decoder::VqBitReader;

    type Cb2 = [[[u8; 4]; 4]; 256];

    /// Frame being written: `(pixels, width, height)`.
    type Out<'a> = (&'a mut [u8], usize, usize);

    fn px(out: &mut Out<'_>, x: usize, y: usize, rgba: [u8; 4]) {
        let (buf, w, h) = (&mut *out.0, out.1, out.2);
        if x < w && y < h {
            let base = (y * w + x) * 4;
            buf[base..base + 4].copy_from_slice(&rgba);
        }
    }

    fn motion(prev: &[u8], out: &mut Out<'_>, at: (usize, usize), size: usize, d: (i32, i32)) {
        let (w, h) = (out.1 as isize, out.2 as isize);
        for j in 0..size {
            for i in 0..size {
                let sx = (at.0 as isize + d.0 as isize + i as isize).clamp(0, w - 1);
                let sy = (at.1 as isize + d.1 as isize + j as isize).clamp(0, h - 1);
                let s = (sy * w + sx) as usize * 4;
                let rgba = [prev[s], prev[s + 1], prev[s + 2], prev[s + 3]];
                px(out, at.0 + i, at.1 + j, rgba);
            }
        }
    }

    /// Four 2×2 cells at `scale` (1: a 4×4 block, 2: the doubled 8×8 block).
    fn quad(out: &mut Out<'_>, at: (usize, usize), scale: usize, cb2: &Cb2, q: [u8; 4]) {
        const OFFSETS: [(usize, usize); 4] = [(0, 0), (1, 0), (0, 1), (1, 1)];
        for (k, (qx, qy)) in OFFSETS.into_iter().enumerate() {
            let cell = &cb2[usize::from(q[k])];
            for (p, (cx, cy)) in OFFSETS.into_iter().enumerate() {
                for j in 0..scale {
                    for i in 0..scale {
                        let x = at.0 + (qx * 2 + cx) * scale + i;
                        let y = at.1 + (qy * 2 + cy) * scale + j;
                        px(out, x, y, cell[p]);
                    }
                }
            }
        }
    }

    fn blocks(
        prev: &[u8],
        out: &mut Out<'_>,
        books: (&Cb2, &[[u8; 4]; 256]),
        r: &mut VqBitReader<'_>,
        mean: (i32, i32),
    ) -> Option<()> {
        let (cb2, cb4) = books;
        let (w, h) = (out.1, out.2);
        let mv = |arg: u8| {
            (
                8 - i32::from(arg >> 4) - mean.0,
                8 - i32::from(arg & 0x0F) - mean.1,
            )
        };
        for ypos in (0..h).step_by(16) {
            for xpos in (0..w).step_by(16) {
                for sub8 in 0..4usize {
                    let at = (xpos + (sub8 & 1) * 8, ypos + (sub8 >> 1) * 8);
                    if at.0 >= w || at.1 >= h {
                        continue;
                    }
                    match r.next_code()? {
                        0 => {}
                        1 => motion(prev, out, at, 8, mv(r.next_u8()?)),
                        2 => quad(out, at, 2, cb2, cb4[usize::from(r.next_u8()?)]),
                        _ => {
                            for sub4 in 0..4usize {
                                let sub = (at.0 + (sub4 & 1) * 4, at.1 + (sub4 >> 1) * 4);
                                match r.next_code()? {
                                    0 => {}
                                    1 => motion(prev, out, sub, 4, mv(r.next_u8()?)),
                                    2 => {
                                        let q = cb4[usize::from(r.next_u8()?)];
                                        quad(out, sub, 1, cb2, q);
                                    }
                                    _ => {
                                        let mut q = [0u8; 4];
                                        for b in &mut q {
                                            *b = r.next_u8()?;
                                        }
                                        quad(out, sub, 1, cb2, q);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        Some(())
    }

    pub(super) fn decode_vq(
        prev: &[u8],
        size: (usize, usize),
        books: (&Cb2, &[[u8; 4]; 256]),
        payload: &[u8],
        arg: u16,
    ) -> Vec<u8> {
        let mut pixels = prev.to_vec();
        let mean = (i32::from((arg >> 8) as i8), i32::from((arg & 0xFF) as i8));
        let mut r = VqBitReader::new(payload);
        let mut out = (pixels.as_mut_slice(), size.0, size.1);
        let _ = blocks(prev, &mut out, books, &mut r, mean);
        pixels
    }
}

#[test]
fn row_copy_vq_decoder_matches_the_per_pixel_reference() {
    let mut seed = 0x2468_ace1_u32;
    let mut rand = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    // 40×24: partial 16×16 macroblocks exercise the out-of-frame skips and edge clipping.
    let (w, h) = (40u16, 24u16);
    let mut stream = roq_header(30);
    let mut info = Vec::new();
    info.extend_from_slice(&w.to_le_bytes());
    info.extend_from_slice(&h.to_le_bytes());
    info.extend_from_slice(&[8, 0, 4, 0]);
    push_chunk(&mut stream, ROQ_INFO, 0, &info);
    let codebook: Vec<u8> = (0..256 * 6 + 256 * 4).map(|_| rand() as u8).collect();
    push_chunk(&mut stream, ROQ_QUAD_CODEBOOK, 0, &codebook);
    let mut frames = Vec::new();
    for f in 0..64 {
        // Every fourth frame is complete; the rest are cut short at random points.
        let len = if f % 4 == 0 {
            400
        } else {
            (rand() % 120) as usize
        };
        let payload: Vec<u8> = (0..len).map(|_| rand() as u8).collect();
        let arg = rand() as u16;
        push_chunk(&mut stream, ROQ_QUAD_VQ, arg, &payload);
        frames.push((payload, arg));
    }

    let mut dec = RoqDecoder::new(Arc::from(stream)).expect("valid RoQ");
    let mut expected = Vec::new();
    for (payload, arg) in &frames {
        assert!(dec.advance_to_next_video_frame());
        if expected.is_empty() {
            expected = vec![0u8; usize::from(w) * usize::from(h) * 4];
            clear_opaque_black(&mut expected);
        }
        expected = reference::decode_vq(
            &expected,
            (usize::from(w), usize::from(h)),
            (&dec.cb2, &dec.cb4),
            payload,
            *arg,
        );
        assert_eq!(dec.current_frame_rgba(), expected.as_slice());
    }
    assert!(!dec.advance_to_next_video_frame());
}

#[test]
fn decodes_roq_mono_and_stereo_dpcm_audio_chunks() {
    // Mono: initial predictor = 1000, deltas: +10^2 (+100), -5^2 (-25), +0 (0).
    let mono_payload = [10u8, 128 + 5, 0];
    let mono = decode_dpcm_mono(&mono_payload, 1000u16);
    assert_eq!(mono, vec![1100, 1075, 1075]);

    // Stereo: chunk_arg high=1 (+256), low=0xFF (-256).
    // Pair 0: L += 4^2 (+16) -> 272, R -= 3^2 (-9) -> -265.
    // Pair 1: L -= 2^2 (-4) -> 268, R += 6^2 (+36) -> -229.
    let stereo_payload = [4u8, 128 + 3, 128 + 2, 6];
    let stereo = decode_dpcm_stereo(&stereo_payload, 0x01FF);
    assert_eq!(stereo, vec![272, -265, 268, -229]);

    // Round-trip through full RoQ stream & `RoqPcmAudio` resampler.
    let mut stream = roq_header(30);
    push_chunk(&mut stream, ROQ_SOUND_STEREO, 0x01FF, &stereo_payload);
    let (ch, pcm) = extract_roq_audio(&stream).expect("audio extracted");
    assert_eq!(ch, 2);
    assert_eq!(pcm, vec![272, -265, 268, -229]);

    let rate = NonZeroU32::new(44_100).unwrap();
    let res = RoqPcmAudio::new(Arc::from(pcm), ch, rate).expect("RoqPcmAudio");
    assert_eq!(res.num_channels().get(), 2);
    assert_eq!(res.len_frames(), 4);
    let mut l = [0.0f32; 4];
    let mut r = [0.0f32; 4];
    assert_eq!(res.fill_buffers(&mut [&mut l, &mut r], 0..4, 0), 4);
    assert!((l[0] - 272.0 / 32_768.0).abs() < 1e-5);
    assert!((r[0] + 265.0 / 32_768.0).abs() < 1e-5);
}

#[test]
fn malformed_and_truncated_roq_inputs_never_panic() {
    // Too short / bad signature.
    assert_eq!(
        RoqDecoder::new(Arc::from(&[][..])).unwrap_err(),
        RoqError::TruncatedHeader
    );
    assert_eq!(
        RoqDecoder::new(Arc::from(&[0, 1, 2, 3, 4, 5, 6, 7][..])).unwrap_err(),
        RoqError::InvalidSignature(0x0100)
    );

    // Huge chunk_size pointing past EOF, absurd ROQ_INFO dims, truncated codebook & VQ.
    let mut corrupt = roq_header(0); // 0 fps defaults safely to 30
    // Invalid dimensions (0xFFFF x 0xFFFF).
    push_chunk(&mut corrupt, ROQ_INFO, 0, &[0xFF, 0xFF, 0xFF, 0xFF, 8, 4]);
    // Valid 8x8 dimensions.
    push_chunk(&mut corrupt, ROQ_INFO, 0, &[8, 0, 8, 0, 8, 4]);
    // Truncated codebook claiming 256+256 entries with only 5 bytes.
    push_chunk(&mut corrupt, ROQ_QUAD_CODEBOOK, 0x0000, &[1, 2, 3, 4, 5]);
    // Truncated VQ chunk with out-of-bounds motion vector and short payload.
    push_chunk(&mut corrupt, ROQ_QUAD_VQ, 0x7F7F, &[0xFF, 0xFF, 0x00]);
    // Trailing truncated chunk header (3 bytes).
    corrupt.extend_from_slice(&[0x11, 0x10, 0x99]);

    let mut dec = RoqDecoder::new(Arc::from(corrupt)).expect("header ok");
    assert_eq!(dec.frame_rate(), ROQ_DEFAULT_FPS);
    let mut steps = 0;
    while dec.decode_next_chunk() != RoqStep::EndOfStream {
        steps += 1;
        assert!(steps < 32, "decoder must terminate on malformed input");
    }
    assert_eq!((dec.width(), dec.height()), (8, 8));
    assert_eq!(dec.current_frame_rgba().len(), 8 * 8 * 4);
}

#[test]
fn com_introplayed_gating_and_skip_logic() {
    let mut cvars = CvarRegistry::new();
    cvars
        .register("com_introplayed", "0", CvarFlags::ARCHIVE)
        .unwrap();

    // First launch with com_introplayed == 0 plays intro unless suppressed.
    assert!(should_play_startup_intro(&cvars, false, false));
    assert!(!should_play_startup_intro(&cvars, true, false));
    assert!(!should_play_startup_intro(&cvars, false, true));

    // After com_introplayed becomes 1, startup intro is skipped.
    cvars.set("com_introplayed", "1").unwrap();
    assert!(!should_play_startup_intro(&cvars, false, false));

    // Skip logic guards frame 0/1 (console Enter key) and triggers immediately from frame 2+.
    assert!(!should_skip_cinematic(0, true, false));
    assert!(!should_skip_cinematic(1, true, true));
    assert!(!should_skip_cinematic(2, false, false));
    assert!(should_skip_cinematic(2, true, false));
    assert!(should_skip_cinematic(2, false, true));

    // Candidate path resolution adds `.roq` and `video/` fallback.
    assert_eq!(
        resolve_roq_candidates("etintro"),
        vec!["etintro.roq", "video/etintro.roq"]
    );
    assert_eq!(
        resolve_roq_candidates("video/etintro.roq"),
        vec!["video/etintro.roq"]
    );
}

#[test]
fn roq_bevy_image_sampler_repeats_only_for_world_videomaps() {
    use bevy::image::ImageFilterMode;

    let mut images = Assets::<Image>::default();
    let rgba = [0u8; 2 * 2 * 4];

    let world_handle = create_roq_bevy_image(&mut images, 2, 2, &rgba, true);
    let world_img = images.get(&world_handle).expect("world videoMap image");
    let ImageSampler::Descriptor(world_desc) = &world_img.sampler else {
        panic!("expected explicit sampler descriptor for world videoMap");
    };
    assert_eq!(world_desc.address_mode_u, ImageAddressMode::Repeat);
    assert_eq!(world_desc.address_mode_v, ImageAddressMode::Repeat);
    assert_eq!(world_desc.mag_filter, ImageFilterMode::Linear);
    assert_eq!(world_desc.min_filter, ImageFilterMode::Linear);

    let cine_handle = create_roq_bevy_image(&mut images, 2, 2, &rgba, false);
    let cine_img = images.get(&cine_handle).expect("cinematic image");
    let ImageSampler::Descriptor(cine_desc) = &cine_img.sampler else {
        panic!("expected explicit sampler descriptor for cinematic");
    };
    assert_eq!(cine_desc.address_mode_u, ImageAddressMode::ClampToEdge);
    assert_eq!(cine_desc.address_mode_v, ImageAddressMode::ClampToEdge);
    assert_eq!(cine_desc.mag_filter, ImageFilterMode::Linear);
    assert_eq!(cine_desc.min_filter, ImageFilterMode::Linear);
}

fn minimal_roq_decoder() -> RoqDecoder {
    let mut stream = roq_header(30);
    push_chunk(&mut stream, ROQ_INFO, 0, &[8, 0, 8, 0, 8, 4]);
    push_chunk(&mut stream, ROQ_QUAD_VQ, 0, &[0, 0]);
    let mut dec = RoqDecoder::new(Arc::from(stream)).expect("valid RoQ");
    assert!(dec.advance_to_next_video_frame());
    dec
}

fn sample_clip_job() -> ClipJob {
    ClipJob {
        start_time: Some(1000),
        start_ms: 500,
        frames: 300,
        name: "out_clip".to_owned(),
        fps: 60,
        images: false,
        recording: false,
    }
}

#[test]
fn demo_or_capture_suppresses_intro_predicate_and_overlay_gate() {
    let suppressed = demo_or_capture_suppresses_intro;
    let renders = should_render_active_cinematic;

    let idle = DemoPlayback::default();
    let idle_cap = VideoCapture::default();
    assert!(!suppressed(None, None));
    assert!(!suppressed(Some(&idle), Some(&idle_cap)));

    let loading = DemoPlayback {
        phase: DemoPhase::Loading {
            map: "oasis".to_owned(),
        },
        ..DemoPlayback::default()
    };
    let playing = DemoPlayback {
        phase: DemoPhase::Playing,
        ..DemoPlayback::default()
    };
    let mut recording = VideoCapture::default();
    recording.set_recording_for_test();
    let queued_clip = VideoCapture {
        clip: Some(sample_clip_job()),
        ..VideoCapture::default()
    };

    assert!(suppressed(Some(&loading), None));
    assert!(suppressed(Some(&playing), None));
    assert!(suppressed(None, Some(&recording)));
    assert!(suppressed(None, Some(&queued_clip)));

    // Startup intro overlay renders while idle, but is suppressed during demo/capture.
    let mut images = Assets::<Image>::default();
    let dec = minimal_roq_decoder();
    let handle = create_roq_bevy_image(
        &mut images,
        dec.width() as u32,
        dec.height() as u32,
        dec.current_frame_rgba(),
        false,
    );
    let mut intro = CinematicPlayerState::default();
    intro.seed_active_for_test(dec, handle.clone(), None, true, false);
    assert!(renders(&intro, Some(&idle), Some(&idle_cap)));
    assert!(!renders(&intro, Some(&loading), None));
    assert!(!renders(&intro, Some(&playing), None));
    assert!(!renders(&intro, None, Some(&recording)));
    assert!(!renders(&intro, None, Some(&queued_clip)));

    // Explicit `cinematic <file>` playback is not blocked by the startup-intro guard.
    let mut user = CinematicPlayerState::default();
    user.seed_active_for_test(minimal_roq_decoder(), handle, None, false, false);
    assert!(renders(&user, Some(&playing), Some(&recording)));
}

#[test]
fn startup_intro_system_is_suppressed_during_demo_or_video_capture() {
    let run_case = |demo: DemoPlayback, capture: VideoCapture| {
        let mut cvars = CvarRegistry::new();
        cvars
            .register("com_introplayed", "0", CvarFlags::ARCHIVE)
            .unwrap();
        cvars
            .register("fs_basepath", "/nonexistent", CvarFlags::empty())
            .unwrap();

        let mut app = App::new();
        app.insert_resource(CinematicLaunchConfig {
            suppress_intro: false,
        })
        .init_resource::<CinematicPlayerState>()
        .insert_resource(CvarStore(cvars))
        .insert_resource(demo)
        .insert_resource(capture)
        .add_systems(Update, startup_intro_cinematic_system);

        app.update();
        let state = app.world().resource::<CinematicPlayerState>();
        (state.intro_checked(), state.is_playing())
    };

    let loading = DemoPlayback {
        phase: DemoPhase::Loading {
            map: "oasis".to_owned(),
        },
        ..DemoPlayback::default()
    };
    assert_eq!(run_case(loading, VideoCapture::default()), (true, false));

    let playing = DemoPlayback {
        phase: DemoPhase::Playing,
        ..DemoPlayback::default()
    };
    assert_eq!(run_case(playing, VideoCapture::default()), (true, false));

    let mut rec = VideoCapture::default();
    rec.set_recording_for_test();
    assert_eq!(run_case(DemoPlayback::default(), rec), (true, false));

    let clip = VideoCapture {
        clip: Some(sample_clip_job()),
        ..VideoCapture::default()
    };
    assert_eq!(run_case(DemoPlayback::default(), clip), (true, false));
}

#[test]
fn update_cinematic_stops_active_and_pending_startup_intro_for_demo_and_capture() {
    // Active startup intro stops cleanly when DemoPlayback enters Loading: audio entity is
    // despawned, menu music is NOT restarted over demo audio, and MenuFadeTrigger stays false.
    let mut app = App::new();
    app.add_plugins(bevy::state::app::StatesPlugin)
        .init_state::<UiScreen>()
        .init_resource::<Time<Real>>()
        .init_resource::<CinematicPlayerState>()
        .init_resource::<Assets<Image>>()
        .init_resource::<MenuFadeTrigger>()
        .insert_resource(DemoPlayback {
            phase: DemoPhase::Loading {
                map: "oasis".to_owned(),
            },
            ..DemoPlayback::default()
        })
        .init_resource::<VideoCapture>()
        .add_message::<MusicCommand>()
        .add_systems(Update, update_cinematic_playback_system);

    let audio_entity = app.world_mut().spawn_empty().id();
    let dec = minimal_roq_decoder();
    let handle = {
        let mut images = app.world_mut().resource_mut::<Assets<Image>>();
        create_roq_bevy_image(
            &mut images,
            dec.width() as u32,
            dec.height() as u32,
            dec.current_frame_rgba(),
            false,
        )
    };
    app.world_mut()
        .resource_mut::<CinematicPlayerState>()
        .seed_active_for_test(dec, handle.clone(), Some(audio_entity), true, true);

    app.update();

    let state = app.world().resource::<CinematicPlayerState>();
    assert!(!state.is_playing());
    assert!(state.intro_checked());
    assert!(app.world().get_entity(audio_entity).is_err());
    assert!(!app.world().resource::<MenuFadeTrigger>().pending);
    assert_eq!(
        app.world()
            .resource::<Messages<MusicCommand>>()
            .iter_current_update_messages()
            .count(),
        0
    );

    // Pending startup intro is aborted before activation when VideoCapture begins recording.
    app.world_mut().resource_mut::<DemoPlayback>().phase = DemoPhase::Idle;
    app.world_mut()
        .resource_mut::<VideoCapture>()
        .set_recording_for_test();
    app.world_mut()
        .resource_mut::<CinematicPlayerState>()
        .seed_pending_for_test(minimal_roq_decoder(), true);

    app.update();

    let state = app.world().resource::<CinematicPlayerState>();
    assert!(!state.is_playing());
    assert!(!state.intro_played());

    // Non-startup `cinematic <file>` playback is left alone when a demo plays.
    app.world_mut().resource_mut::<DemoPlayback>().phase = DemoPhase::Playing;
    app.world_mut()
        .resource_mut::<CinematicPlayerState>()
        .seed_active_for_test(minimal_roq_decoder(), handle, None, false, false);

    app.update();

    assert!(app.world().resource::<CinematicPlayerState>().is_playing());
}
