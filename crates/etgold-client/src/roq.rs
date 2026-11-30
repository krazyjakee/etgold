//! Pure-Rust id Software RoQ video + square-table DPCM audio decoder, full-screen startup intro
//! cinematic player (`etmain/video/etintro.roq`, `com_introplayed`, `cinematic <file.roq>`), and
//! `videoMap` shader stage texture streaming (Issue #119).
//!
//! Format reference: id Tech 3 / ET:Legacy `src/client/cl_cin.c`:
//! - `0x1084` (`ROQ_FILE`): 8-byte file signature header (`chunk_arg` = frame rate in fps).
//! - `0x1001` (`ROQ_INFO`): frame dimensions (`width`, `height`, macroblock sizes).
//! - `0x1002` (`ROQ_QUAD_CODEBOOK`): 2×2 YCbCr VQ codebook (`nv1` × 6 bytes) and 4×4 quad
//!   codebook (`nv2` × 4 bytes), converted via exact BT.601 YCbCr -> RGBA8.
//! - `0x1011` (`ROQ_QUAD_VQ`): 16×16 superblocks subdivided into 8×8 / 4×4 / 2×2 blocks with
//!   `MOT` (skip), `FCC` (motion-compensated copy), `SLD` (codebook blit / 2× upscale), and
//!   `CCC` (subdivide) 2-bit codes over a previous/current frame double buffer.
//! - `0x1020` (`ROQ_SOUND_MONO`) and `0x1021` (`ROQ_SOUND_STEREO`): 22050 Hz square-table DPCM
//!   audio decoded into 16-bit PCM and resampled on demand via `bevy_seedling`'s
//!   [`SampleResource`].

use std::collections::{HashMap, HashSet};
use std::num::{NonZeroU32, NonZeroUsize};
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageAddressMode, ImageSampler, ImageSamplerDescriptor};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use bevy::tasks::futures::check_ready;
use bevy::tasks::{IoTaskPool, Task};
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};
use bevy_seedling::context::SampleRate;
use bevy_seedling::firewheel::sample_resource::{SampleResource, SampleResourceInfo};
use bevy_seedling::prelude::{AudioSample, SamplePlayer, Volume as SeedlingVolume};
use etgold_cvar::CvarRegistry;
use etgold_vfs::Vfs;
use tracing::{debug, info, warn};

use crate::audio::buses::EffectsBusPool;
use crate::audio::{MENU_MUSIC_TRACK, MusicCommand, is_menu_music_screen};
use crate::cmd::{CmdSystems, CommandRegistry, LocalCommandEvent};
use crate::config::ConfigState;
use crate::render::{
    MapVfsResource, Q3EnhancedExtension, Q3EnhancedMaterial, Q3MaterialAnimations,
};
use crate::ui::menu_backdrop::MenuFadeTrigger;
use crate::ui::vfs_assets::register_egui_image;
use crate::ui::{ConsoleState, CvarStore, UiOverlays, UiScreen};

/// RoQ file magic / signature chunk ID (`0x1084`).
pub const ROQ_FILE: u16 = 0x1084;
/// RoQ stream dimensions chunk ID (`0x1001`).
pub const ROQ_INFO: u16 = 0x1001;
/// RoQ 2×2 and 4×4 vector-quantization codebook chunk ID (`0x1002`).
pub const ROQ_QUAD_CODEBOOK: u16 = 0x1002;
/// RoQ vector-quantized video frame chunk ID (`0x1011`).
pub const ROQ_QUAD_VQ: u16 = 0x1011;
/// RoQ mono DPCM audio chunk ID (`0x1020`).
pub const ROQ_SOUND_MONO: u16 = 0x1020;
/// RoQ stereo DPCM audio chunk ID (`0x1021`).
pub const ROQ_SOUND_STEREO: u16 = 0x1021;

/// Native sample rate (Hz) of id Software RoQ DPCM audio tracks.
pub const ROQ_AUDIO_SAMPLE_RATE: u32 = 22_050;
/// Default frame rate used when a RoQ header specifies `0`.
pub const ROQ_DEFAULT_FPS: u16 = 30;
/// Stock Wolfenstein: Enemy Territory startup intro cinematic path.
pub const DEFAULT_INTRO_CINEMATIC: &str = "video/etintro.roq";
/// Safety cap on decoded video width/height to prevent runaway allocations on corrupt input.
const MAX_ROQ_DIM: usize = 2048;

/// Errors returned when opening a malformed RoQ stream.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RoqError {
    /// Input is shorter than the 8-byte RoQ file header.
    #[error("RoQ stream is truncated (fewer than 8 bytes)")]
    TruncatedHeader,
    /// First two bytes do not match `0x1084`.
    #[error("invalid RoQ file signature: 0x{0:04x} (expected 0x1084)")]
    InvalidSignature(u16),
}

/// Decoded 16-bit PCM audio emitted by a single RoQ audio chunk (`22050 Hz`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoqAudioChunk {
    /// Mono 16-bit signed PCM samples.
    Mono(Vec<i16>),
    /// Interleaved stereo `[L0, R0, L1, R1, ...]` 16-bit signed PCM samples.
    Stereo(Vec<i16>),
}

/// Result of decoding one RoQ chunk via [`RoqDecoder::decode_next_chunk`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoqStep {
    /// A new RGBA8 video frame is ready in [`RoqDecoder::current_frame_rgba`].
    VideoFrame,
    /// A decoded DPCM audio chunk (`22050 Hz`).
    Audio(RoqAudioChunk),
    /// Non-output chunk (`ROQ_INFO`, `ROQ_QUAD_CODEBOOK`, or unknown chunk skipped safely).
    Metadata,
    /// Reached end of stream.
    EndOfStream,
}

#[inline]
fn le_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

#[inline]
fn le_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// Exact BT.601 YCbCr -> RGBA8 conversion matching id Tech 3 `ROQ_GenYUVTables`.
#[inline]
#[must_use]
pub fn ycbcr_to_rgba(y: u8, cb: u8, cr: u8) -> [u8; 4] {
    let y = i32::from(y);
    let u = i32::from(cb) - 128;
    let v = i32::from(cr) - 128;
    let r = (y + ((v * 359) >> 8)).clamp(0, 255) as u8;
    let g = (y - ((u * 88 + v * 183) >> 8)).clamp(0, 255) as u8;
    let b = (y + ((u * 454) >> 8)).clamp(0, 255) as u8;
    [r, g, b, 255]
}

/// Builds the 256-entry RoQ square-table DPCM delta lookup table.
const fn build_dpcm_square_table() -> [i32; 256] {
    let mut table = [0i32; 256];
    let mut i = 0usize;
    while i < 128 {
        let sq = (i as i32) * (i as i32);
        table[i] = sq;
        table[i + 128] = -sq;
        i += 1;
    }
    table
}

const ROQ_DPCM_SQR_TABLE: [i32; 256] = build_dpcm_square_table();

/// Decodes a `ROQ_SOUND_MONO` (`0x1020`) chunk into 22050 Hz mono 16-bit PCM.
#[must_use]
pub fn decode_dpcm_mono(payload: &[u8], chunk_arg: u16) -> Vec<i16> {
    let mut out = Vec::with_capacity(payload.len());
    let mut pred = i32::from(chunk_arg as i16);
    for &b in payload {
        pred = (pred + ROQ_DPCM_SQR_TABLE[usize::from(b)]).clamp(-32_768, 32_767);
        out.push(pred as i16);
    }
    out
}

/// Decodes a `ROQ_SOUND_STEREO` (`0x1021`) chunk into 22050 Hz interleaved stereo 16-bit PCM.
#[must_use]
pub fn decode_dpcm_stereo(payload: &[u8], chunk_arg: u16) -> Vec<i16> {
    let pairs = payload.len() / 2;
    let mut out = Vec::with_capacity(pairs * 2);
    let mut left = i32::from((chunk_arg >> 8) as i8) << 8;
    let mut right = i32::from((chunk_arg & 0xFF) as i8) << 8;
    for pair in payload.as_chunks::<2>().0 {
        left = (left + ROQ_DPCM_SQR_TABLE[usize::from(pair[0])]).clamp(-32_768, 32_767);
        right = (right + ROQ_DPCM_SQR_TABLE[usize::from(pair[1])]).clamp(-32_768, 32_767);
        out.push(left as i16);
        out.push(right as i16);
    }
    out
}

/// Scans an entire RoQ stream and extracts its complete 22050 Hz PCM audio track (`(channels, pcm)`),
/// skipping video/codebook payloads in O(chunks). Returns `None` when no audio chunks exist.
#[must_use]
pub fn extract_roq_audio(data: &[u8]) -> Option<(u16, Vec<i16>)> {
    if data.len() < 8 || le_u16(data, 0) != Some(ROQ_FILE) {
        return None;
    }
    let mut pos = 8usize;
    let mut channels: u16 = 0;
    let mut pcm: Vec<i16> = Vec::new();

    while pos + 8 <= data.len() {
        let cid = le_u16(data, pos)?;
        let csize = le_u32(data, pos + 2)? as usize;
        let carg = le_u16(data, pos + 6)?;
        let body_start = pos + 8;
        if cid == ROQ_FILE {
            pos = body_start;
            continue;
        }
        let body_end = body_start.saturating_add(csize).min(data.len());
        let payload = &data[body_start..body_end];

        match cid {
            ROQ_SOUND_MONO => {
                let decoded = decode_dpcm_mono(payload, carg);
                if channels == 0 {
                    channels = 1;
                    pcm.extend_from_slice(&decoded);
                } else if channels == 1 {
                    pcm.extend_from_slice(&decoded);
                } else {
                    for s in decoded {
                        pcm.push(s);
                        pcm.push(s);
                    }
                }
            }
            ROQ_SOUND_STEREO => {
                let decoded = decode_dpcm_stereo(payload, carg);
                if channels == 1 {
                    // Promote previously collected mono samples to stereo.
                    let mut promoted = Vec::with_capacity(pcm.len() * 2 + decoded.len());
                    for s in pcm {
                        promoted.push(s);
                        promoted.push(s);
                    }
                    pcm = promoted;
                }
                channels = 2;
                pcm.extend_from_slice(&decoded);
            }
            _ => {}
        }
        pos = body_end;
    }

    if channels == 0 || pcm.is_empty() {
        None
    } else {
        Some((channels, pcm))
    }
}

/// Pure-Rust, panic-free id Software RoQ decoder supporting VQ video and DPCM audio.
#[derive(Debug, Clone)]
pub struct RoqDecoder {
    data: Arc<[u8]>,
    cursor: usize,
    frame_rate: u16,
    width: usize,
    height: usize,
    /// 2×2 RGBA codebook (`256` entries × 4 pixels `[tl, tr, bl, br]`).
    cb2: [[[u8; 4]; 4]; 256],
    /// 4×4 codebook (`256` entries × 4 indices into `cb2`).
    cb4: [[u8; 4]; 256],
    /// Most recently completed RGBA8 frame (also the reference frame for the next `ROQ_QUAD_VQ`).
    prev_frame: Vec<u8>,
    /// Scratch destination buffer written while decoding the next `ROQ_QUAD_VQ` chunk.
    curr_frame: Vec<u8>,
    frames_decoded: u64,
}

impl RoqDecoder {
    /// Creates a new decoder for `data`, validating the 8-byte `0x1084` RoQ header.
    pub fn new(data: Arc<[u8]>) -> Result<Self, RoqError> {
        if data.len() < 8 {
            return Err(RoqError::TruncatedHeader);
        }
        let sig = le_u16(&data, 0).ok_or(RoqError::TruncatedHeader)?;
        if sig != ROQ_FILE {
            return Err(RoqError::InvalidSignature(sig));
        }
        let raw_fps = le_u16(&data, 6).unwrap_or(ROQ_DEFAULT_FPS);
        let frame_rate = if raw_fps == 0 {
            ROQ_DEFAULT_FPS
        } else {
            raw_fps
        };

        Ok(Self {
            data,
            cursor: 8,
            frame_rate,
            width: 0,
            height: 0,
            cb2: [[[0, 0, 0, 255]; 4]; 256],
            cb4: [[0; 4]; 256],
            prev_frame: Vec::new(),
            curr_frame: Vec::new(),
            frames_decoded: 0,
        })
    }

    /// Rewinds the decoder to the first chunk after the RoQ file header (for looping `videoMap`).
    pub fn reset(&mut self) {
        self.cursor = 8;
        self.frames_decoded = 0;
        clear_opaque_black(&mut self.prev_frame);
        clear_opaque_black(&mut self.curr_frame);
    }

    /// Video frame rate from the RoQ header (frames per second).
    #[must_use]
    pub const fn frame_rate(&self) -> u16 {
        self.frame_rate
    }

    /// Decoded video width in pixels (`0` until `ROQ_INFO` is processed).
    #[must_use]
    pub const fn width(&self) -> usize {
        self.width
    }

    /// Decoded video height in pixels (`0` until `ROQ_INFO` is processed).
    #[must_use]
    pub const fn height(&self) -> usize {
        self.height
    }

    /// Total `ROQ_QUAD_VQ` frames decoded so far.
    #[must_use]
    pub const fn frames_decoded(&self) -> u64 {
        self.frames_decoded
    }

    /// Most recently decoded RGBA8 video frame (`width * height * 4` bytes).
    #[must_use]
    pub fn current_frame_rgba(&self) -> &[u8] {
        &self.prev_frame
    }

    /// Decodes the next chunk from the stream without panicking on malformed or truncated data.
    pub fn decode_next_chunk(&mut self) -> RoqStep {
        if self.cursor + 8 > self.data.len() {
            return RoqStep::EndOfStream;
        }
        let Some(chunk_id) = le_u16(&self.data, self.cursor) else {
            return RoqStep::EndOfStream;
        };
        let Some(chunk_size) = le_u32(&self.data, self.cursor + 2) else {
            return RoqStep::EndOfStream;
        };
        let Some(chunk_arg) = le_u16(&self.data, self.cursor + 6) else {
            return RoqStep::EndOfStream;
        };

        let payload_start = self.cursor + 8;
        if chunk_id == ROQ_FILE {
            self.cursor = payload_start;
            return RoqStep::Metadata;
        }
        let payload_end = payload_start
            .saturating_add(chunk_size as usize)
            .min(self.data.len());
        self.cursor = payload_end;

        // Clone-free borrow via slice index against `self.data`.
        match chunk_id {
            ROQ_INFO => {
                self.decode_info(payload_start, payload_end);
                RoqStep::Metadata
            }
            ROQ_QUAD_CODEBOOK => {
                self.decode_codebook(payload_start, payload_end, chunk_arg);
                RoqStep::Metadata
            }
            ROQ_QUAD_VQ => {
                if self.width == 0 || self.height == 0 {
                    return RoqStep::Metadata;
                }
                self.decode_vq(payload_start, payload_end, chunk_arg);
                std::mem::swap(&mut self.prev_frame, &mut self.curr_frame);
                self.frames_decoded += 1;
                RoqStep::VideoFrame
            }
            ROQ_SOUND_MONO => {
                let payload = &self.data[payload_start..payload_end];
                RoqStep::Audio(RoqAudioChunk::Mono(decode_dpcm_mono(payload, chunk_arg)))
            }
            ROQ_SOUND_STEREO => {
                let payload = &self.data[payload_start..payload_end];
                RoqStep::Audio(RoqAudioChunk::Stereo(decode_dpcm_stereo(
                    payload, chunk_arg,
                )))
            }
            _ => RoqStep::Metadata,
        }
    }

    /// Advances the stream until the next `ROQ_QUAD_VQ` frame is decoded, returning `false` on EOF.
    pub fn advance_to_next_video_frame(&mut self) -> bool {
        loop {
            match self.decode_next_chunk() {
                RoqStep::VideoFrame => return true,
                RoqStep::EndOfStream => return false,
                RoqStep::Audio(_) | RoqStep::Metadata => {}
            }
        }
    }

    fn decode_info(&mut self, start: usize, end: usize) {
        let payload = &self.data[start..end];
        let (Some(w), Some(h)) = (le_u16(payload, 0), le_u16(payload, 2)) else {
            return;
        };
        let width = usize::from(w);
        let height = usize::from(h);
        if width == 0
            || height == 0
            || width > MAX_ROQ_DIM
            || height > MAX_ROQ_DIM
            || !width.is_multiple_of(8)
            || !height.is_multiple_of(8)
        {
            warn!(
                width,
                height, "ignoring RoQ ROQ_INFO with invalid dimensions"
            );
            return;
        }
        if width != self.width || height != self.height {
            self.width = width;
            self.height = height;
            let bytes = width * height * 4;
            self.prev_frame = vec![0u8; bytes];
            self.curr_frame = vec![0u8; bytes];
            clear_opaque_black(&mut self.prev_frame);
            clear_opaque_black(&mut self.curr_frame);
        }
    }

    fn decode_codebook(&mut self, start: usize, end: usize, chunk_arg: u16) {
        let payload = &self.data[start..end];
        let mut n2 = usize::from(chunk_arg >> 8);
        let mut n4 = usize::from(chunk_arg & 0xFF);
        if n2 == 0 {
            n2 = 256;
        }
        if n4 == 0 && n2 * 6 < payload.len() {
            n4 = 256;
        }

        let mut offset = 0usize;
        for entry in self.cb2.iter_mut().take(n2.min(256)) {
            let Some(chunk) = payload.get(offset..offset + 6) else {
                return;
            };
            let cb = chunk[4];
            let cr = chunk[5];
            entry[0] = ycbcr_to_rgba(chunk[0], cb, cr);
            entry[1] = ycbcr_to_rgba(chunk[1], cb, cr);
            entry[2] = ycbcr_to_rgba(chunk[2], cb, cr);
            entry[3] = ycbcr_to_rgba(chunk[3], cb, cr);
            offset += 6;
        }

        for entry in self.cb4.iter_mut().take(n4.min(256)) {
            let Some(chunk) = payload.get(offset..offset + 4) else {
                return;
            };
            *entry = [chunk[0], chunk[1], chunk[2], chunk[3]];
            offset += 4;
        }
    }

    fn decode_vq(&mut self, start: usize, end: usize, chunk_arg: u16) {
        // Every 4×4 unit is written by its block (skips copy from `prev_frame`), so the previous
        // frame is only copied where a truncated chunk stopped early, which degrades cleanly
        // instead of leaving stale/black blocks.
        let mut done = 0usize;
        if self
            .decode_vq_blocks(start, end, chunk_arg, &mut done)
            .is_some()
        {
            return;
        }
        let (width, height) = (self.width, self.height);
        let (prev, curr) = (&self.prev_frame, &mut self.curr_frame);
        let mut unit = 0usize;
        for_each_vq_unit(width, height, |x, y| {
            if unit >= done {
                copy_block(prev, curr, width, height, x as isize, y as isize, x, y, 4);
            }
            unit += 1;
        });
    }

    /// Decodes the VQ blocks into `curr_frame`, counting finished 4×4 units (in
    /// [`for_each_vq_unit`] order) in `done`; `None` when the chunk is truncated.
    fn decode_vq_blocks(
        &mut self,
        start: usize,
        end: usize,
        chunk_arg: u16,
        done: &mut usize,
    ) -> Option<()> {
        let mx_mean = i32::from((chunk_arg >> 8) as i8);
        let my_mean = i32::from((chunk_arg & 0xFF) as i8);
        let width = self.width;
        let height = self.height;

        let mut reader = VqBitReader::new(&self.data[start..end]);

        for ypos in (0..height).step_by(16) {
            for xpos in (0..width).step_by(16) {
                for sub8 in 0..4usize {
                    let x = xpos + if (sub8 & 1) != 0 { 8 } else { 0 };
                    let y = ypos + if (sub8 & 2) != 0 { 8 } else { 0 };
                    if x >= width || y >= height {
                        continue;
                    }
                    match reader.next_code()? {
                        0 => {
                            // ROQ_ID_MOT: unchanged 8×8 block from prev_frame.
                            copy_block(
                                &self.prev_frame,
                                &mut self.curr_frame,
                                width,
                                height,
                                x as isize,
                                y as isize,
                                x,
                                y,
                                8,
                            );
                        }
                        1 => {
                            // ROQ_ID_FCC: motion-compensated 8×8 copy from prev_frame.
                            let arg = reader.next_u8()?;
                            let dx = 8 - i32::from(arg >> 4) - mx_mean;
                            let dy = 8 - i32::from(arg & 0x0F) - my_mean;
                            copy_block(
                                &self.prev_frame,
                                &mut self.curr_frame,
                                width,
                                height,
                                x as isize + dx as isize,
                                y as isize + dy as isize,
                                x,
                                y,
                                8,
                            );
                        }
                        2 => {
                            // ROQ_ID_SLD: 4×4 codebook entry upscaled 2× to fill 8×8.
                            let idx = reader.next_u8()?;
                            blit_4x4_doubled(
                                &mut self.curr_frame,
                                width,
                                height,
                                x,
                                y,
                                &self.cb2,
                                &self.cb4[usize::from(idx)],
                            );
                        }
                        _ => {
                            // ROQ_ID_CCC: subdivide 8×8 into four 4×4 sub-blocks.
                            for sub4 in 0..4usize {
                                let sx = x + if (sub4 & 1) != 0 { 4 } else { 0 };
                                let sy = y + if (sub4 & 2) != 0 { 4 } else { 0 };
                                match reader.next_code()? {
                                    0 => {
                                        // ROQ_ID_MOT: unchanged 4×4 block from prev_frame.
                                        copy_block(
                                            &self.prev_frame,
                                            &mut self.curr_frame,
                                            width,
                                            height,
                                            sx as isize,
                                            sy as isize,
                                            sx,
                                            sy,
                                            4,
                                        );
                                    }
                                    1 => {
                                        let arg = reader.next_u8()?;
                                        let dx = 8 - i32::from(arg >> 4) - mx_mean;
                                        let dy = 8 - i32::from(arg & 0x0F) - my_mean;
                                        copy_block(
                                            &self.prev_frame,
                                            &mut self.curr_frame,
                                            width,
                                            height,
                                            sx as isize + dx as isize,
                                            sy as isize + dy as isize,
                                            sx,
                                            sy,
                                            4,
                                        );
                                    }
                                    2 => {
                                        let idx = reader.next_u8()?;
                                        blit_4x4(
                                            &mut self.curr_frame,
                                            width,
                                            height,
                                            sx,
                                            sy,
                                            &self.cb2,
                                            &self.cb4[usize::from(idx)],
                                        );
                                    }
                                    _ => {
                                        let b0 = reader.next_u8()?;
                                        let b1 = reader.next_u8()?;
                                        let b2 = reader.next_u8()?;
                                        let b3 = reader.next_u8()?;
                                        blit_4x4(
                                            &mut self.curr_frame,
                                            width,
                                            height,
                                            sx,
                                            sy,
                                            &self.cb2,
                                            &[b0, b1, b2, b3],
                                        );
                                    }
                                }
                                *done += 1;
                            }
                            continue;
                        }
                    }
                    *done += 4;
                }
            }
        }
        Some(())
    }
}

/// Calls `f(x, y)` for every 4×4 unit of a `width`×`height` frame in VQ decode order
/// (16×16 macroblocks, their 8×8 blocks, then their 4×4 sub-blocks).
fn for_each_vq_unit(width: usize, height: usize, mut f: impl FnMut(usize, usize)) {
    for ypos in (0..height).step_by(16) {
        for xpos in (0..width).step_by(16) {
            for sub8 in 0..4usize {
                let x = xpos + (sub8 & 1) * 8;
                let y = ypos + ((sub8 >> 1) & 1) * 8;
                if x >= width || y >= height {
                    continue;
                }
                for sub4 in 0..4usize {
                    f(x + (sub4 & 1) * 4, y + ((sub4 >> 1) & 1) * 4);
                }
            }
        }
    }
}

struct VqBitReader<'a> {
    buf: &'a [u8],
    pos: usize,
    vqflg: u16,
    vqflg_pos: i8,
}

impl<'a> VqBitReader<'a> {
    const fn new(buf: &'a [u8]) -> Self {
        Self {
            buf,
            pos: 0,
            vqflg: 0,
            vqflg_pos: -1,
        }
    }

    #[inline]
    fn next_u8(&mut self) -> Option<u8> {
        let b = *self.buf.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    #[inline]
    fn next_code(&mut self) -> Option<u8> {
        if self.vqflg_pos < 0 {
            let lo = self.next_u8()?;
            let hi = self.next_u8()?;
            self.vqflg = u16::from_le_bytes([lo, hi]);
            self.vqflg_pos = 7;
        }
        let code = ((self.vqflg >> (self.vqflg_pos as u32 * 2)) & 0x03) as u8;
        self.vqflg_pos -= 1;
        Some(code)
    }
}

fn clear_opaque_black(buf: &mut [u8]) {
    for px in buf.as_chunks_mut::<4>().0 {
        px[0] = 0;
        px[1] = 0;
        px[2] = 0;
        px[3] = 255;
    }
}

/// Writes a row of pixels starting at `(x, y)` with one slice copy, clipped to the frame.
#[inline]
fn put_row(dst: &mut [u8], width: usize, height: usize, x: usize, y: usize, row: &[[u8; 4]]) {
    if y >= height || x >= width {
        return;
    }
    let n = row.len().min(width - x);
    let base = (y * width + x) * 4;
    if let Some(slot) = dst.get_mut(base..base + n * 4) {
        slot.copy_from_slice(row[..n].as_flattened());
    }
}

#[allow(clippy::too_many_arguments)]
fn copy_block(
    src: &[u8],
    dst: &mut [u8],
    width: usize,
    height: usize,
    src_x: isize,
    src_y: isize,
    dst_x: usize,
    dst_y: usize,
    size: usize,
) {
    if width == 0 || height == 0 {
        return;
    }
    let total_bytes = width * height * 4;
    if src_x >= 0
        && src_y >= 0
        && (src_x as usize) + size <= width
        && (src_y as usize) + size <= height
        && dst_x + size <= width
        && dst_y + size <= height
        && src.len() >= total_bytes
        && dst.len() >= total_bytes
    {
        let sx = src_x as usize;
        let sy = src_y as usize;
        let row_bytes = size * 4;
        let stride = width * 4;
        for dy in 0..size {
            let s_off = (sy + dy) * stride + sx * 4;
            let d_off = (dst_y + dy) * stride + dst_x * 4;
            dst[d_off..d_off + row_bytes].copy_from_slice(&src[s_off..s_off + row_bytes]);
        }
        return;
    }
    let max_x = (width - 1) as isize;
    let max_y = (height - 1) as isize;
    for dy in 0..size {
        let ty = dst_y + dy;
        if ty >= height {
            break;
        }
        let sy = (src_y + dy as isize).clamp(0, max_y) as usize;
        for dx in 0..size {
            let tx = dst_x + dx;
            if tx >= width {
                break;
            }
            let sx = (src_x + dx as isize).clamp(0, max_x) as usize;
            let s_off = (sy * width + sx) * 4;
            let d_off = (ty * width + tx) * 4;
            if let Some(pixel) = src.get(s_off..s_off + 4)
                && let Some(slot) = dst.get_mut(d_off..d_off + 4)
            {
                slot.copy_from_slice(pixel);
            }
        }
    }
}

/// Four 2×2 codebook cells `[tl, tr, bl, br]` forming a 4×4 block, written as rows.
#[inline]
fn blit_4x4(
    dst: &mut [u8],
    width: usize,
    height: usize,
    x: usize,
    y: usize,
    cb2: &[[[u8; 4]; 4]; 256],
    quad: &[u8; 4],
) {
    for half in 0..2 {
        let left = &cb2[usize::from(quad[half * 2])];
        let right = &cb2[usize::from(quad[half * 2 + 1])];
        for cell_row in 0..2 {
            let i = cell_row * 2;
            let row = [left[i], left[i + 1], right[i], right[i + 1]];
            put_row(dst, width, height, x, y + half * 2 + cell_row, &row);
        }
    }
}

/// [`blit_4x4`] scaled 2× into an 8×8 block, written as rows.
#[inline]
fn blit_4x4_doubled(
    dst: &mut [u8],
    width: usize,
    height: usize,
    x: usize,
    y: usize,
    cb2: &[[[u8; 4]; 4]; 256],
    quad: &[u8; 4],
) {
    for half in 0..2 {
        let left = &cb2[usize::from(quad[half * 2])];
        let right = &cb2[usize::from(quad[half * 2 + 1])];
        for cell_row in 0..2 {
            let i = cell_row * 2;
            let (a, b, c, d) = (left[i], left[i + 1], right[i], right[i + 1]);
            let row = [a, a, b, b, c, c, d, d];
            let row_y = y + half * 4 + cell_row * 2;
            put_row(dst, width, height, x, row_y, &row);
            put_row(dst, width, height, x, row_y + 1, &row);
        }
    }
}

/// Linearly resampled 22050 Hz RoQ DPCM audio resource for `bevy_seedling` / Firewheel playback.
#[derive(Debug, Clone)]
pub struct RoqPcmAudio {
    samples: Arc<[i16]>,
    channels: u16,
    src_rate: u32,
    out_rate: u32,
    src_frames: u64,
    out_frames: u64,
}

impl RoqPcmAudio {
    /// Wraps decoded interleaved 22050 Hz `i16` PCM samples for playback at `out_rate`.
    #[must_use]
    pub fn new(samples: Arc<[i16]>, channels: u16, out_rate: NonZeroU32) -> Option<Self> {
        if !(1..=2).contains(&channels) || samples.is_empty() {
            return None;
        }
        let src_frames = (samples.len() / usize::from(channels)) as u64;
        if src_frames == 0 {
            return None;
        }
        let out_rate_u32 = out_rate.get();
        let out_frames = src_frames * u64::from(out_rate_u32) / u64::from(ROQ_AUDIO_SAMPLE_RATE);
        Some(Self {
            samples,
            channels,
            src_rate: ROQ_AUDIO_SAMPLE_RATE,
            out_rate: out_rate_u32,
            src_frames,
            out_frames,
        })
    }

    #[inline]
    fn sample_f32(&self, frame: u64, channel: usize) -> f32 {
        let ch = usize::from(self.channels);
        let idx = frame as usize * ch + channel.min(ch - 1);
        self.samples
            .get(idx)
            .map_or(0.0, |&s| f32::from(s) / 32_768.0)
    }
}

impl SampleResourceInfo for RoqPcmAudio {
    fn num_channels(&self) -> NonZeroUsize {
        NonZeroUsize::new(usize::from(self.channels)).unwrap_or(NonZeroUsize::MIN)
    }

    fn len_frames(&self) -> u64 {
        self.out_frames
    }

    fn sample_rate(&self) -> Option<NonZeroU32> {
        NonZeroU32::new(self.out_rate)
    }
}

impl SampleResource for RoqPcmAudio {
    fn fill_buffers(
        &self,
        out_buffer: &mut [&mut [f32]],
        out_buffer_range: Range<usize>,
        start_frame: u64,
    ) -> usize {
        let ratio = f64::from(self.src_rate) / f64::from(self.out_rate);
        let channels = out_buffer.len().min(usize::from(self.channels));
        let mut filled = 0;
        for (i, out_index) in out_buffer_range.enumerate() {
            let out_frame = start_frame + i as u64;
            if out_frame >= self.out_frames {
                break;
            }
            let pos = out_frame as f64 * ratio;
            let idx = pos as u64;
            let frac = (pos - idx as f64) as f32;
            let next = (idx + 1).min(self.src_frames.saturating_sub(1));
            for (ch, buf) in out_buffer.iter_mut().take(channels).enumerate() {
                let a = self.sample_f32(idx, ch);
                let b = self.sample_f32(next, ch);
                if let Some(slot) = buf.get_mut(out_index) {
                    *slot = a + (b - a) * frac;
                }
            }
            filled += 1;
        }
        filled
    }
}

/// Candidate VFS / filesystem relative paths for a `.roq` cinematic request.
#[must_use]
pub fn resolve_roq_candidates(raw: &str) -> Vec<String> {
    let trimmed = raw.trim().replace('\\', "/");
    let clean = trimmed.trim_start_matches('/');
    if clean.is_empty() {
        return Vec::new();
    }
    let with_ext = if clean.to_ascii_lowercase().ends_with(".roq") {
        clean.to_owned()
    } else {
        format!("{clean}.roq")
    };
    let mut out = vec![with_ext.clone()];
    if !with_ext.to_ascii_lowercase().starts_with("video/") {
        out.push(format!("video/{with_ext}"));
    }
    out
}

/// Loads `.roq` bytes from the mounted VFS first, then `<fs_basepath>/<fs_game>/` and
/// `<fs_basepath>/etmain/`.
#[must_use]
pub fn load_roq_bytes(
    raw: &str,
    vfs: Option<&Vfs>,
    cvars: &CvarRegistry,
) -> Option<(String, Vec<u8>)> {
    load_roq_bytes_with(raw, vfs, cvars, false)
}

/// Loads `.roq` bytes from base `etmain` layers and `<fs_basepath>/etmain/` only so game mods
/// cannot override the startup intro cinematic (`video/etintro.roq`).
#[must_use]
pub fn load_base_roq_bytes(
    raw: &str,
    vfs: Option<&Vfs>,
    cvars: &CvarRegistry,
) -> Option<(String, Vec<u8>)> {
    load_roq_bytes_with(raw, vfs, cvars, true)
}

fn load_roq_bytes_with(
    raw: &str,
    vfs: Option<&Vfs>,
    cvars: &CvarRegistry,
    base_only: bool,
) -> Option<(String, Vec<u8>)> {
    let candidates = resolve_roq_candidates(raw);
    if candidates.is_empty() {
        return None;
    }

    if let Some(vfs) = vfs {
        for cand in &candidates {
            let read = if base_only {
                vfs.read_base_bytes(cand)
            } else {
                vfs.read_bytes(cand)
            };
            if let Ok(bytes) = read {
                return Some((cand.clone(), bytes));
            }
        }
    }

    let base_path = cvars
        .get_str("fs_basepath")
        .map(str::trim)
        .filter(|p| !p.is_empty())?;
    let fs_game = if base_only {
        "etmain"
    } else {
        cvars
            .get_str("fs_game")
            .map(str::trim)
            .filter(|g| !g.is_empty())
            .unwrap_or("etmain")
    };

    let mut game_dirs = vec![fs_game];
    if !fs_game.eq_ignore_ascii_case("etmain") {
        game_dirs.push("etmain");
    }

    for cand in &candidates {
        if etgold_vfs::normalize_vfs_path(cand).is_err() {
            continue;
        }
        for game in &game_dirs {
            if etgold_vfs::normalize_vfs_path(game).is_err() {
                continue;
            }
            let disk_path = Path::new(base_path).join(game).join(cand);
            if let Ok(bytes) = std::fs::read(&disk_path) {
                return Some((cand.clone(), bytes));
            }
        }
    }

    None
}

/// Returns `true` when the startup intro cinematic (`video/etintro.roq`) should play.
#[must_use]
pub fn should_play_startup_intro(
    cvars: &CvarRegistry,
    suppress_intro: bool,
    already_checked: bool,
) -> bool {
    if already_checked || suppress_intro {
        return false;
    }
    cvars.get_i32("com_introplayed").unwrap_or(0) == 0
}

/// Returns `true` when user input should immediately skip the active full-screen cinematic.
///
/// Requires at least two presented frames so the Enter key used to run `cinematic <file>` in the
/// console cannot instantaneously skip frame 0.
#[must_use]
pub const fn should_skip_cinematic(
    frames_presented: u32,
    any_key_pressed: bool,
    any_mouse_pressed: bool,
) -> bool {
    frames_presented >= 2 && (any_key_pressed || any_mouse_pressed)
}

/// Display aspect ratio (`w / h`) for a RoQ frame.
///
/// Classic id Tech 3 cinematics (`etintro.roq`, `512×512`) are packed into square power-of-2
/// textures mastered for 4:3 (`640×480`) presentation.
#[must_use]
pub fn cinematic_display_aspect(width: usize, height: usize) -> f32 {
    if width == 0 || height == 0 {
        return 4.0 / 3.0;
    }
    if width == height && width >= 256 {
        4.0 / 3.0
    } else {
        width as f32 / height as f32
    }
}

/// Fits a rectangle of `aspect` (`w / h`) centered inside `container` without cropping.
#[must_use]
pub fn fit_aspect_rect(container: egui::Rect, aspect: f32) -> egui::Rect {
    let aspect = if aspect.is_finite() && aspect > 0.0 {
        aspect
    } else {
        4.0 / 3.0
    };
    let cw = container.width().max(1.0);
    let ch = container.height().max(1.0);
    let (w, h) = if cw / ch > aspect {
        (ch * aspect, ch)
    } else {
        (cw, cw / aspect)
    };
    egui::Rect::from_center_size(container.center(), egui::vec2(w, h))
}

/// Launch flags governing whether the startup intro cinematic is suppressed (`--screenshot`,
/// `--map`, or direct `+map` / `+connect`).
#[derive(Resource, Debug, Clone, Copy)]
pub struct CinematicLaunchConfig {
    /// When `true`, skip the automatic `com_introplayed` startup intro.
    pub suppress_intro: bool,
}

impl Default for CinematicLaunchConfig {
    fn default() -> Self {
        let suppress = crate::ui::wizard::is_screenshot_launch()
            || std::env::args_os().any(|a| a == "--map" || a == "+map" || a == "+devmap");
        Self {
            suppress_intro: suppress,
        }
    }
}

struct ActiveCinematic {
    name: String,
    decoder: RoqDecoder,
    image_handle: Handle<Image>,
    elapsed_secs: f32,
    next_frame_time: f32,
    frames_presented: u32,
    audio_pcm: Option<(u16, Arc<[i16]>)>,
    audio_entity: Option<Entity>,
    from_startup_intro: bool,
}

/// State of the full-screen RoQ cinematic player.
#[derive(Resource, Default)]
pub struct CinematicPlayerState {
    intro_checked: bool,
    active: Option<ActiveCinematic>,
    paused_menu_music: bool,
    /// Cinematic being read / decoded off the main thread (#211).
    pending: Option<PendingCinematic>,
    /// Error of a `cinematic` command's background load, reported on the console.
    load_error: Option<String>,
    /// A `cinematic` command's playback started (closes the console).
    command_started: bool,
    /// The startup intro started playing (`com_introplayed 1`).
    intro_played: bool,
}

/// `.roq` read, all audio decoded and the first video frame decoded (#211).
struct PreparedCinematic {
    name: String,
    decoder: RoqDecoder,
    audio_pcm: Option<(u16, Arc<[i16]>)>,
}

type CinematicLoadResult = Result<PreparedCinematic, String>;

/// Background start of a cinematic.
struct PendingCinematic {
    task: Option<Task<CinematicLoadResult>>,
    ready: Option<CinematicLoadResult>,
    from_startup_intro: bool,
}

impl CinematicPlayerState {
    /// Returns `true` while a full-screen cinematic is currently playing (or starting).
    #[must_use]
    pub fn is_playing(&self) -> bool {
        self.active.is_some() || self.pending.is_some()
    }

    /// Name of the currently playing cinematic, if any.
    #[must_use]
    pub fn current_name(&self) -> Option<&str> {
        self.active.as_ref().map(|a| a.name.as_str())
    }
}

/// One looping `videoMap` RoQ texture stream shared across materials referencing the same path.
struct VideoMapStream {
    decoder: RoqDecoder,
    image: Handle<Image>,
    elapsed_secs: f32,
    next_frame_time: f32,
}

/// Normalized [`VideoMapStreams`] key of a `videoMap` path.
fn video_stream_key(path: &str) -> String {
    path.trim().replace('\\', "/").to_ascii_lowercase()
}

/// Registry of active `videoMap` shader stage streams updating dynamic Bevy [`Image`] assets.
#[derive(Resource, Default)]
pub struct VideoMapStreams {
    streams: HashMap<String, VideoMapStream>,
    missing: HashSet<String>,
    vfs_ptr: Option<usize>,
}

impl VideoMapStreams {
    /// Opens (or returns the cached) dynamic [`Handle<Image>`] streaming frames from `path`.
    pub fn get_or_open(
        &mut self,
        path: &str,
        vfs: Option<&Vfs>,
        cvars: &CvarRegistry,
        images: &mut Assets<Image>,
    ) -> Option<Handle<Image>> {
        let key = video_stream_key(path);
        if key.is_empty() {
            return None;
        }
        if let Some(stream) = self.streams.get(&key) {
            return Some(stream.image.clone());
        }
        if self.missing.contains(&key) {
            return None;
        }
        let (_, bytes) = match load_roq_bytes(path, vfs, cvars) {
            Some(found) => found,
            None => {
                debug!(path, "videoMap RoQ asset not found");
                self.missing.insert(key);
                return None;
            }
        };
        let mut decoder = match RoqDecoder::new(Arc::from(bytes)) {
            Ok(dec) => dec,
            Err(err) => {
                warn!(path, error = %err, "failed to open videoMap RoQ");
                self.missing.insert(key);
                return None;
            }
        };
        if !decoder.advance_to_next_video_frame() || decoder.width() == 0 || decoder.height() == 0 {
            self.missing.insert(key);
            return None;
        }
        let image_handle = create_roq_bevy_image(
            images,
            decoder.width() as u32,
            decoder.height() as u32,
            decoder.current_frame_rgba(),
            true,
        );
        let frame_step = 1.0 / f32::from(decoder.frame_rate().max(1));
        self.streams.insert(
            key,
            VideoMapStream {
                decoder,
                image: image_handle.clone(),
                elapsed_secs: 0.0,
                next_frame_time: frame_step,
            },
        );
        Some(image_handle)
    }

    /// Advances all active `videoMap` streams by `dt` seconds, uploading decoded frames in-place.
    pub fn tick_all(&mut self, dt: f32, images: &mut Assets<Image>) {
        if !dt.is_finite() || dt <= 0.0 {
            return;
        }
        let clamped_dt = dt.min(0.25);
        for stream in self.streams.values_mut() {
            stream.elapsed_secs += clamped_dt;
            let frame_step = 1.0 / f32::from(stream.decoder.frame_rate().max(1));
            let mut decoded_any = false;
            let mut catchup = 0u32;
            while stream.elapsed_secs >= stream.next_frame_time && catchup < 4 {
                if !stream.decoder.advance_to_next_video_frame() {
                    stream.decoder.reset();
                    if !stream.decoder.advance_to_next_video_frame() {
                        break;
                    }
                }
                stream.next_frame_time += frame_step;
                decoded_any = true;
                catchup += 1;
            }
            if catchup == 4 && stream.elapsed_secs > stream.next_frame_time {
                stream.next_frame_time = stream.elapsed_secs + frame_step;
            }
            if decoded_any {
                upload_roq_frame(
                    images,
                    &stream.image,
                    stream.decoder.width() as u32,
                    stream.decoder.height() as u32,
                    stream.decoder.current_frame_rgba(),
                );
            }
        }
    }

    /// Number of active streaming `videoMap` decoders.
    #[must_use]
    pub fn active_count(&self) -> usize {
        self.streams.len()
    }
}

fn create_roq_bevy_image(
    images: &mut Assets<Image>,
    width: u32,
    height: u32,
    rgba: &[u8],
    repeat: bool,
) -> Handle<Image> {
    let w = width.max(1);
    let h = height.max(1);
    let expected = (w * h * 4) as usize;
    let pixels = if rgba.len() == expected {
        rgba.to_vec()
    } else {
        vec![0u8; expected]
    };
    let mut image = Image::new(
        Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        pixels,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::default(),
    );
    image.sampler = if repeat {
        let mut desc = ImageSamplerDescriptor::linear();
        desc.set_address_mode(ImageAddressMode::Repeat);
        ImageSampler::Descriptor(desc)
    } else {
        ImageSampler::linear()
    };
    images.add(image)
}

fn upload_roq_frame(
    images: &mut Assets<Image>,
    handle: &Handle<Image>,
    width: u32,
    height: u32,
    rgba: &[u8],
) {
    let Some(mut img) = images.get_mut(handle) else {
        return;
    };
    let w = width.max(1);
    let h = height.max(1);
    let expected = (w * h * 4) as usize;
    if rgba.len() != expected {
        return;
    }
    if img.texture_descriptor.size.width != w || img.texture_descriptor.size.height != h {
        img.texture_descriptor.size.width = w;
        img.texture_descriptor.size.height = h;
        img.data = Some(rgba.to_vec());
    } else if let Some(buf) = img.data.as_mut()
        && buf.len() == expected
    {
        buf.copy_from_slice(rgba);
    } else {
        img.data = Some(rgba.to_vec());
    }
}

/// Bevy plugin wiring the RoQ startup intro (`etintro.roq`), `cinematic` console command,
/// full-screen video/audio player, and `videoMap` shader texture streaming.
#[derive(Debug, Default, Clone, Copy)]
pub struct EtCinematicPlugin;

impl Plugin for EtCinematicPlugin {
    fn build(&self, app: &mut App) {
        if !app.world().contains_resource::<CinematicLaunchConfig>() {
            app.init_resource::<CinematicLaunchConfig>();
        }
        app.init_resource::<CinematicPlayerState>()
            .init_resource::<VideoMapStreams>()
            .init_resource::<MenuFadeTrigger>()
            .add_systems(Startup, register_cinematic_commands_system)
            .add_systems(
                Update,
                (
                    handle_cinematic_commands_system.after(CmdSystems::Execute),
                    startup_intro_cinematic_system.after(handle_cinematic_commands_system),
                    update_cinematic_playback_system.after(startup_intro_cinematic_system),
                    update_video_map_streams_system,
                ),
            )
            .add_systems(EguiPrimaryContextPass, render_cinematic_overlay_system);
    }
}

fn register_cinematic_commands_system(registry: Option<ResMut<CommandRegistry>>) {
    if let Some(mut registry) = registry {
        registry.register_cinematic_commands();
    }
}

/// Reads `raw_name`, decodes all of its audio and its first video frame (worker side, #211).
fn prepare_cinematic(
    raw_name: &str,
    vfs: Option<&Vfs>,
    cvars: &CvarRegistry,
    base_only: bool,
) -> CinematicLoadResult {
    let (resolved, bytes) = load_roq_bytes_with(raw_name, vfs, cvars, base_only)
        .ok_or_else(|| format!("Couldn't find cinematic \"{raw_name}\""))?;
    let data: Arc<[u8]> = Arc::from(bytes);
    let audio_pcm = extract_roq_audio(&data).map(|(ch, pcm)| (ch, Arc::from(pcm)));
    let mut decoder =
        RoqDecoder::new(data).map_err(|err| format!("Failed to decode \"{resolved}\": {err}"))?;
    if !decoder.advance_to_next_video_frame() || decoder.width() == 0 || decoder.height() == 0 {
        return Err(format!("Cinematic \"{resolved}\" contains no video frames"));
    }
    Ok(PreparedCinematic {
        name: resolved,
        decoder,
        audio_pcm,
    })
}

/// Starts reading / decoding `raw_name` on the [`IoTaskPool`] (inline without one); playback
/// begins in [`update_cinematic_playback_system`] once it is ready, so multi-megabyte `.roq`
/// files never stall the main thread.
fn start_cinematic(
    raw_name: &str,
    from_startup_intro: bool,
    state: &mut CinematicPlayerState,
    vfs: Option<Arc<Vfs>>,
    cvars: &CvarRegistry,
) {
    let name = raw_name.to_owned();
    let cvars = cvars.clone();
    let job = move || prepare_cinematic(&name, vfs.as_deref(), &cvars, from_startup_intro);
    let (task, ready) = match IoTaskPool::try_get() {
        Some(pool) => (Some(pool.spawn(async move { job() })), None),
        None => (None, Some(job())),
    };
    state.pending = Some(PendingCinematic {
        task,
        ready,
        from_startup_intro,
    });
}

/// Begins playback of a [`PreparedCinematic`].
fn begin_cinematic(
    prepared: PreparedCinematic,
    from_startup_intro: bool,
    commands: &mut Commands,
    state: &mut CinematicPlayerState,
    images: &mut Assets<Image>,
    music_writer: &mut MessageWriter<MusicCommand>,
    screen: Option<UiScreen>,
) {
    let PreparedCinematic {
        name: resolved,
        decoder,
        audio_pcm,
    } = prepared;

    stop_active_cinematic(commands, state, music_writer, screen, false, None);

    let image_handle = create_roq_bevy_image(
        images,
        decoder.width() as u32,
        decoder.height() as u32,
        decoder.current_frame_rgba(),
        false,
    );
    let frame_step = 1.0 / f32::from(decoder.frame_rate().max(1));

    if screen.is_some_and(is_menu_music_screen) {
        music_writer.write(MusicCommand::Stop { fade_out_ms: 0 });
        state.paused_menu_music = true;
    }

    info!(
        file = %resolved,
        width = decoder.width(),
        height = decoder.height(),
        fps = decoder.frame_rate(),
        has_audio = audio_pcm.is_some(),
        "Starting RoQ cinematic playback"
    );

    state.active = Some(ActiveCinematic {
        name: resolved,
        decoder,
        image_handle,
        elapsed_secs: 0.0,
        next_frame_time: frame_step,
        frames_presented: 1,
        audio_pcm,
        audio_entity: None,
        from_startup_intro,
    });
}

/// Polls the background cinematic load and starts playback (or reports the error).
fn poll_pending_cinematic(
    commands: &mut Commands,
    state: &mut CinematicPlayerState,
    images: &mut Assets<Image>,
    music_writer: &mut MessageWriter<MusicCommand>,
    screen: Option<UiScreen>,
) {
    let Some(pending) = state.pending.as_mut() else {
        return;
    };
    let result = match pending.ready.take() {
        Some(result) => result,
        None => match pending.task.as_mut().and_then(check_ready) {
            Some(result) => result,
            None => return,
        },
    };
    let from_startup_intro = pending.from_startup_intro;
    state.pending = None;
    match result {
        Ok(prepared) => {
            begin_cinematic(
                prepared,
                from_startup_intro,
                commands,
                state,
                images,
                music_writer,
                screen,
            );
            if from_startup_intro {
                state.intro_played = true;
            } else {
                state.command_started = true;
            }
        }
        Err(err) if from_startup_intro => {
            debug!(reason = %err, "Startup intro cinematic unavailable; proceeding to menu");
        }
        Err(err) => state.load_error = Some(err),
    }
}

fn stop_active_cinematic(
    commands: &mut Commands,
    state: &mut CinematicPlayerState,
    music_writer: &mut MessageWriter<MusicCommand>,
    screen: Option<UiScreen>,
    trigger_fade: bool,
    fade_trigger: Option<&mut MenuFadeTrigger>,
) {
    // Stopping also abandons a cinematic still loading in the background.
    if trigger_fade {
        state.pending = None;
    }
    let Some(active) = state.active.take() else {
        return;
    };
    if let Some(entity) = active.audio_entity
        && let Ok(mut ec) = commands.get_entity(entity)
    {
        ec.try_despawn();
    }
    if trigger_fade && let Some(trigger) = fade_trigger {
        trigger.pending = true;
    }
    if state.paused_menu_music {
        state.paused_menu_music = false;
        if screen.is_some_and(is_menu_music_screen) {
            music_writer.write(MusicCommand::Start {
                intro: MENU_MUSIC_TRACK.to_owned(),
                loop_track: MENU_MUSIC_TRACK.to_owned(),
                fade_in_ms: 400,
            });
        }
    }
    debug!(
        file = %active.name,
        frames = active.frames_presented,
        startup_intro = active.from_startup_intro,
        "Stopped RoQ cinematic playback"
    );
}

#[allow(clippy::too_many_arguments)]
fn handle_cinematic_commands_system(
    mut commands: Commands,
    mut local_cmds: MessageReader<LocalCommandEvent>,
    mut state: ResMut<CinematicPlayerState>,
    vfs: Option<Res<MapVfsResource>>,
    cvars: Res<CvarStore>,
    mut overlays: ResMut<UiOverlays>,
    mut console: ResMut<ConsoleState>,
    screen: Option<Res<State<UiScreen>>>,
    mut music_writer: MessageWriter<MusicCommand>,
    mut fade_trigger: Option<ResMut<MenuFadeTrigger>>,
) {
    let cur_screen = screen.as_deref().map(|s| *s.get());
    if state.command_started {
        state.command_started = false;
        overlays.show_console = false;
    }
    if state.load_error.is_some()
        && let Some(err) = state.load_error.take()
    {
        console.push_line(format!("^1{err}"));
    }
    for ev in local_cmds.read() {
        match ev.name().as_str() {
            "cinematic" => {
                if ev.0.argc() < 2 {
                    console.push_line("usage: cinematic <file.roq>");
                    continue;
                }
                let file = ev.0.argv(1);
                start_cinematic(
                    file,
                    false,
                    &mut state,
                    vfs.as_deref().map(|v| Arc::clone(&v.vfs)),
                    &cvars.0,
                );
            }
            "stopcinematic" => {
                stop_active_cinematic(
                    &mut commands,
                    &mut state,
                    &mut music_writer,
                    cur_screen,
                    true,
                    fade_trigger.as_deref_mut(),
                );
            }
            _ => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn startup_intro_cinematic_system(
    launch_cfg: Res<CinematicLaunchConfig>,
    mut state: ResMut<CinematicPlayerState>,
    mut cvars: ResMut<CvarStore>,
    vfs: Option<Res<MapVfsResource>>,
    config_state: Option<Res<ConfigState>>,
) {
    if state.intro_played {
        state.intro_played = false;
        let _ = cvars.0.set("com_introplayed", "1");
    }
    if state.intro_checked || state.is_playing() {
        return;
    }
    if launch_cfg.suppress_intro {
        state.intro_checked = true;
        return;
    }

    // Wait until game data is mounted and either configs finished loading (so archived
    // `com_introplayed` is restored) or initial profile setup is waiting on a fresh install.
    let data_ready = vfs.is_some()
        || cvars
            .0
            .get_str("fs_basepath")
            .is_some_and(|p| !p.trim().is_empty());
    if !data_ready {
        return;
    }
    if let Some(cfg) = config_state.as_deref()
        && !cfg.is_loaded()
        && !cfg.is_awaiting_initial_profile()
    {
        return;
    }

    let play = should_play_startup_intro(&cvars.0, launch_cfg.suppress_intro, state.intro_checked);
    state.intro_checked = true;
    if !play {
        return;
    }

    start_cinematic(
        DEFAULT_INTRO_CINEMATIC,
        true,
        &mut state,
        vfs.as_deref().map(|v| Arc::clone(&v.vfs)),
        &cvars.0,
    );
}

#[allow(clippy::too_many_arguments)]
fn update_cinematic_playback_system(
    mut commands: Commands,
    time: Res<Time<Real>>,
    keys: Option<Res<ButtonInput<KeyCode>>>,
    mouse: Option<Res<ButtonInput<MouseButton>>>,
    mut state: ResMut<CinematicPlayerState>,
    mut images: ResMut<Assets<Image>>,
    mut audio_samples: Option<ResMut<Assets<AudioSample>>>,
    sample_rate: Option<Res<SampleRate>>,
    screen: Option<Res<State<UiScreen>>>,
    mut music_writer: MessageWriter<MusicCommand>,
    mut fade_trigger: Option<ResMut<MenuFadeTrigger>>,
) {
    let cur_screen = screen.as_deref().map(|s| *s.get());
    let any_key = keys
        .as_deref()
        .is_some_and(|k| k.get_just_pressed().next().is_some());
    let any_mouse = mouse
        .as_deref()
        .is_some_and(|m| m.get_just_pressed().next().is_some());

    if state.pending.is_some() {
        poll_pending_cinematic(
            &mut commands,
            &mut state,
            &mut images,
            &mut music_writer,
            cur_screen,
        );
    }

    let mut finish = false;
    if let Some(active) = state.active.as_mut() {
        if should_skip_cinematic(active.frames_presented, any_key, any_mouse) {
            finish = true;
        } else {
            // Attach synchronized DPCM audio once Firewheel reports the output sample rate.
            if active.audio_entity.is_none()
                && let Some((channels, pcm)) = active.audio_pcm.take()
            {
                if let (Some(rate), Some(samples)) =
                    (sample_rate.as_deref(), audio_samples.as_deref_mut())
                {
                    let out_rate = rate.get();
                    if let Some(res) = RoqPcmAudio::new(pcm, channels, out_rate) {
                        let handle = samples.add(AudioSample::new(res, out_rate));
                        let entity = commands
                            .spawn((
                                EffectsBusPool,
                                SamplePlayer::new(handle).with_volume(SeedlingVolume::UNITY_GAIN),
                            ))
                            .id();
                        active.audio_entity = Some(entity);
                    }
                } else if active.elapsed_secs < 0.5 {
                    // Put back while waiting briefly for audio device startup.
                    active.audio_pcm = Some((channels, pcm));
                }
            }

            let dt = time.delta_secs().min(0.1);
            active.elapsed_secs += dt;
            let frame_step = 1.0 / f32::from(active.decoder.frame_rate().max(1));
            let mut decoded_any = false;
            let mut catchup = 0u32;
            while active.elapsed_secs >= active.next_frame_time && catchup < 4 {
                if active.decoder.advance_to_next_video_frame() {
                    active.next_frame_time += frame_step;
                    decoded_any = true;
                    catchup += 1;
                } else {
                    finish = true;
                    break;
                }
            }
            if !finish && catchup == 4 && active.elapsed_secs > active.next_frame_time {
                active.next_frame_time = active.elapsed_secs + frame_step;
            }
            if decoded_any {
                upload_roq_frame(
                    &mut images,
                    &active.image_handle,
                    active.decoder.width() as u32,
                    active.decoder.height() as u32,
                    active.decoder.current_frame_rgba(),
                );
            }
            active.frames_presented = active.frames_presented.saturating_add(1);
        }
    }

    if finish {
        stop_active_cinematic(
            &mut commands,
            &mut state,
            &mut music_writer,
            cur_screen,
            true,
            fade_trigger.as_deref_mut(),
        );
    }
}

/// Renders the active full-screen RoQ cinematic above all menu/egui windows with aspect-preserving
/// framing and black letterbox/pillarbox bars.
fn render_cinematic_overlay_system(mut contexts: EguiContexts, state: Res<CinematicPlayerState>) {
    let Some(active) = state.active.as_ref() else {
        return;
    };
    let tex_id = register_egui_image(&mut contexts, &active.image_handle);
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };

    let screen = ctx.content_rect();
    let aspect = cinematic_display_aspect(active.decoder.width(), active.decoder.height());
    let video_rect = fit_aspect_rect(screen, aspect);
    let elapsed = active.elapsed_secs;

    egui::Area::new(egui::Id::new("etgold_cinematic_overlay"))
        .fixed_pos(screen.min)
        .order(egui::Order::Foreground)
        .interactable(true)
        .show(ctx, |ui| {
            ui.allocate_rect(screen, egui::Sense::click());
            let painter = ui.painter();
            painter.rect_filled(screen, 0.0, egui::Color32::BLACK);
            painter.image(
                tex_id,
                video_rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );

            // Subtle skip hint that fades away after 3.5 seconds.
            if elapsed < 3.5 {
                let alpha = ((1.0 - (elapsed - 2.0).max(0.0) / 1.5).clamp(0.0, 1.0) * 175.0) as u8;
                if alpha > 4 {
                    painter.text(
                        egui::pos2(screen.right() - 18.0, screen.bottom() - 16.0),
                        egui::Align2::RIGHT_BOTTOM,
                        "Press any key or click to skip",
                        egui::FontId::proportional(13.0),
                        egui::Color32::from_rgba_unmultiplied(220, 212, 192, alpha),
                    );
                }
            }
        });
}

fn layer_texture(ext: &Q3EnhancedExtension, index: usize) -> Option<&Option<Handle<Image>>> {
    match index {
        0 => Some(&ext.layer0_texture),
        1 => Some(&ext.layer1_texture),
        2 => Some(&ext.layer2_texture),
        _ => None,
    }
}

/// Streams decoded RoQ frames into dynamic Bevy [`Image`] handles for every `Q3EnhancedMaterial`
/// stage declaring `MapSource::VideoMap`.
#[allow(clippy::too_many_arguments)]
fn update_video_map_streams_system(
    time: Res<Time>,
    vfs: Option<Res<MapVfsResource>>,
    cvars: Res<CvarStore>,
    mut streams: ResMut<VideoMapStreams>,
    mut images: ResMut<Assets<Image>>,
    animations: Option<Res<Q3MaterialAnimations>>,
    mut materials: Option<ResMut<Assets<Q3EnhancedMaterial>>>,
    mut scanned_once: Local<bool>,
) {
    let vfs_ptr = vfs.as_ref().map(|v| Arc::as_ptr(&v.vfs) as usize);
    let vfs_changed = vfs_ptr != streams.vfs_ptr;
    let should_scan = animations
        .as_ref()
        .is_some_and(|a| !*scanned_once || a.is_changed() || vfs_changed);

    if !vfs_changed && !should_scan && streams.streams.is_empty() {
        return;
    }

    if vfs_changed {
        streams.vfs_ptr = vfs_ptr;
        streams.missing.clear();
        // Streams decoded from the previous mount are stale (#204).
        streams.streams.clear();
    }

    if should_scan
        && let (Some(anims), Some(mats)) = (animations.as_deref(), materials.as_deref_mut())
    {
        *scanned_once = true;
        let vfs_ref = vfs.as_deref().map(|v| v.vfs.as_ref());
        // Streams still referenced by a live material; the rest (previous map, unload) are
        // dropped below instead of decoding and uploading frames forever (#204).
        let mut referenced: HashSet<String> = HashSet::new();
        for (&id, anim) in &anims.entries {
            let has_base = anim.base.video_map.is_some();
            let has_layers = anim.layers.iter().any(|l| l.video_map.is_some());
            if !has_base && !has_layers {
                continue;
            }
            if mats.get(id).is_none() {
                continue;
            }
            referenced.extend(
                anim.base
                    .video_map
                    .iter()
                    .chain(anim.layers.iter().filter_map(|l| l.video_map.as_ref()))
                    .map(|path| video_stream_key(path)),
            );
            let base_handle = anim
                .base
                .video_map
                .as_deref()
                .and_then(|path| streams.get_or_open(path, vfs_ref, &cvars.0, &mut images));
            let mut layer_handles: [Option<Handle<Image>>; 3] = [None, None, None];
            for (idx, layer) in anim.layers.iter().enumerate().take(3) {
                if let Some(path) = layer.video_map.as_deref() {
                    layer_handles[idx] = streams.get_or_open(path, vfs_ref, &cvars.0, &mut images);
                }
            }

            // Inspect immutably first so `Assets<Q3EnhancedMaterial>` is not marked modified
            // unless a texture slot actually changes.
            let needs_update = mats.get(id).is_some_and(|mat| {
                let base_dirty = base_handle.as_ref().is_some_and(|h| {
                    mat.base.base_color_texture.as_ref() != Some(h)
                        || (mat.base.emissive_texture.is_some()
                            && mat.base.emissive_texture.as_ref() != Some(h))
                });
                let layer_dirty = layer_handles.iter().enumerate().any(|(idx, handle)| {
                    handle.as_ref().is_some_and(|h| {
                        layer_texture(&mat.extension, idx).and_then(Option::as_ref) != Some(h)
                    })
                });
                base_dirty || layer_dirty
            });
            if !needs_update {
                continue;
            }
            let Some(mut mat) = mats.get_mut(id) else {
                continue;
            };
            if let Some(handle) = base_handle {
                if mat.base.base_color_texture.as_ref() != Some(&handle) {
                    mat.base.base_color_texture = Some(handle.clone());
                }
                if mat.base.emissive_texture.is_some()
                    && mat.base.emissive_texture.as_ref() != Some(&handle)
                {
                    mat.base.emissive_texture = Some(handle);
                }
            }
            for (idx, handle) in layer_handles.into_iter().enumerate() {
                if let Some(handle) = handle
                    && let Some(slot) = mat.extension.layer_texture_mut(idx)
                    && slot.as_ref() != Some(&handle)
                {
                    *slot = Some(handle);
                }
            }
        }
        if streams.streams.keys().any(|key| !referenced.contains(key)) {
            streams.streams.retain(|key, _| referenced.contains(key));
        }
    }

    if !streams.streams.is_empty() {
        streams.tick_all(time.delta_secs(), &mut images);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use etgold_cvar::CvarFlags;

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
        assert_eq!(dec.frames_decoded(), 1);

        let f1 = dec.current_frame_rgba().to_vec();
        // Top-left (0,0) is cb2[0] -> 200, (4,0) is cb2[1] -> 40 (doubled 4x4).
        assert_eq!(&f1[0..4], &[200, 200, 200, 255]);
        assert_eq!(&f1[4 * 4..4 * 4 + 4], &[40, 40, 40, 255]);
        // Block 2 (0,8) was skipped from black initial buffer.
        let b2_off = (8 * 16) * 4;
        assert_eq!(&f1[b2_off..b2_off + 4], &[0, 0, 0, 255]);

        // Frame 2 motion-copies (0,0) down to (0,8).
        assert!(dec.advance_to_next_video_frame());
        assert_eq!(dec.frames_decoded(), 2);
        let f2 = dec.current_frame_rgba();
        assert_eq!(&f2[b2_off..b2_off + 4], &[200, 200, 200, 255]);
        assert!(!dec.advance_to_next_video_frame());
    }

    /// The previous decoder (`prev_frame` pre-copy, per-pixel bounds-checked writes), kept as
    /// the parity reference for the row-copy decoder.
    mod reference {
        use super::super::VqBitReader;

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
}
