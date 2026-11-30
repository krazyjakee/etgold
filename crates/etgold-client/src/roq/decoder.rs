//! Pure-Rust id Software RoQ VQ video and square-table DPCM audio codec.

use std::sync::Arc;

use tracing::warn;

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
    pub(super) cb2: [[[u8; 4]; 4]; 256],
    /// 4×4 codebook (`256` entries × 4 indices into `cb2`).
    pub(super) cb4: [[u8; 4]; 256],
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

pub(super) struct VqBitReader<'a> {
    buf: &'a [u8],
    pos: usize,
    vqflg: u16,
    vqflg_pos: i8,
}

impl<'a> VqBitReader<'a> {
    pub(super) const fn new(buf: &'a [u8]) -> Self {
        Self {
            buf,
            pos: 0,
            vqflg: 0,
            vqflg_pos: -1,
        }
    }

    #[inline]
    pub(super) fn next_u8(&mut self) -> Option<u8> {
        let b = *self.buf.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    #[inline]
    pub(super) fn next_code(&mut self) -> Option<u8> {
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

pub(super) fn clear_opaque_black(buf: &mut [u8]) {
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
