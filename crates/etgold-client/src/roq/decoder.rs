//! RoQ chunk walker and vector-quantized video decoder (`cl_cin.c` `RoQInterrupt` /
//! `blitVQQuad32fs`).

use std::sync::Arc;

use tracing::warn;

/// File signature chunk (`chunk_arg` = frame rate).
pub(super) const ROQ_FILE: u16 = 0x1084;
/// Frame dimensions.
pub(super) const ROQ_INFO: u16 = 0x1001;
/// 2×2 and 4×4 vector-quantization codebooks.
pub(super) const ROQ_QUAD_CODEBOOK: u16 = 0x1002;
/// Vector-quantized video frame.
pub(super) const ROQ_QUAD_VQ: u16 = 0x1011;
/// Mono DPCM audio.
pub(super) const ROQ_SOUND_MONO: u16 = 0x1020;
/// Stereo DPCM audio.
pub(super) const ROQ_SOUND_STEREO: u16 = 0x1021;

/// Frame rate used when the RoQ header specifies `0`.
pub(super) const ROQ_DEFAULT_FPS: u16 = 30;
/// Cap on decoded video width/height so corrupt input cannot force runaway allocations.
const MAX_ROQ_DIM: usize = 2048;

/// Errors returned when opening a malformed RoQ stream.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RoqError {
    #[error("RoQ stream is truncated (fewer than 8 bytes)")]
    TruncatedHeader,
    #[error("invalid RoQ file signature: 0x{0:04x} (expected 0x1084)")]
    InvalidSignature(u16),
}

/// Result of decoding one RoQ chunk via [`RoqDecoder::decode_next_chunk`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RoqStep {
    /// A new RGBA8 video frame is ready in [`RoqDecoder::current_frame_rgba`].
    VideoFrame,
    /// Any other chunk (info, codebook, audio, unknown); audio is decoded separately by
    /// [`super::audio::extract_roq_audio`].
    Other,
    EndOfStream,
}

#[inline]
pub(super) fn le_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

#[inline]
pub(super) fn le_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// Exact BT.601 YCbCr -> RGBA8 conversion matching id Tech 3 `ROQ_GenYUVTables`.
#[inline]
#[must_use]
fn ycbcr_to_rgba(y: u8, cb: u8, cr: u8) -> [u8; 4] {
    let y = i32::from(y);
    let u = i32::from(cb) - 128;
    let v = i32::from(cr) - 128;
    let r = (y + ((v * 359) >> 8)).clamp(0, 255) as u8;
    let g = (y - ((u * 88 + v * 183) >> 8)).clamp(0, 255) as u8;
    let b = (y + ((u * 454) >> 8)).clamp(0, 255) as u8;
    [r, g, b, 255]
}

/// Panic-free id Software RoQ video decoder.
#[derive(Debug, Clone)]
pub(super) struct RoqDecoder {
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
    /// Destination written while decoding the next `ROQ_QUAD_VQ` chunk.
    curr_frame: Vec<u8>,
}

impl RoqDecoder {
    /// Creates a new decoder for `data`, validating the 8-byte `0x1084` RoQ header.
    pub(super) fn new(data: Arc<[u8]>) -> Result<Self, RoqError> {
        if data.len() < 8 {
            return Err(RoqError::TruncatedHeader);
        }
        let sig = le_u16(&data, 0).ok_or(RoqError::TruncatedHeader)?;
        if sig != ROQ_FILE {
            return Err(RoqError::InvalidSignature(sig));
        }
        let frame_rate = match le_u16(&data, 6) {
            Some(0) | None => ROQ_DEFAULT_FPS,
            Some(fps) => fps,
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
        })
    }

    /// Rewinds to the first chunk after the file header (looping `videoMap`).
    pub(super) fn reset(&mut self) {
        self.cursor = 8;
        clear_opaque_black(&mut self.prev_frame);
        clear_opaque_black(&mut self.curr_frame);
    }

    pub(super) const fn frame_rate(&self) -> u16 {
        self.frame_rate
    }

    /// Seconds between video frames.
    pub(super) fn frame_step(&self) -> f32 {
        1.0 / f32::from(self.frame_rate.max(1))
    }

    /// Decoded video width in pixels (`0` until `ROQ_INFO` is processed).
    pub(super) const fn width(&self) -> usize {
        self.width
    }

    /// Decoded video height in pixels (`0` until `ROQ_INFO` is processed).
    pub(super) const fn height(&self) -> usize {
        self.height
    }

    /// Most recently decoded RGBA8 video frame (`width * height * 4` bytes).
    pub(super) fn current_frame_rgba(&self) -> &[u8] {
        &self.prev_frame
    }

    /// Decodes the next chunk without panicking on malformed or truncated data.
    pub(super) fn decode_next_chunk(&mut self) -> RoqStep {
        let header = (
            le_u16(&self.data, self.cursor),
            le_u32(&self.data, self.cursor + 2),
            le_u16(&self.data, self.cursor + 6),
        );
        let (Some(chunk_id), Some(chunk_size), Some(chunk_arg)) = header else {
            return RoqStep::EndOfStream;
        };

        let payload_start = self.cursor + 8;
        if chunk_id == ROQ_FILE {
            self.cursor = payload_start;
            return RoqStep::Other;
        }
        let payload_end = payload_start
            .saturating_add(chunk_size as usize)
            .min(self.data.len());
        self.cursor = payload_end;

        match chunk_id {
            ROQ_INFO => self.decode_info(payload_start, payload_end),
            ROQ_QUAD_CODEBOOK => self.decode_codebook(payload_start, payload_end, chunk_arg),
            ROQ_QUAD_VQ if self.width != 0 && self.height != 0 => {
                self.decode_vq(payload_start, payload_end, chunk_arg);
                std::mem::swap(&mut self.prev_frame, &mut self.curr_frame);
                return RoqStep::VideoFrame;
            }
            _ => {}
        }
        RoqStep::Other
    }

    /// Advances until the next `ROQ_QUAD_VQ` frame is decoded, returning `false` on EOF.
    pub(super) fn advance_to_next_video_frame(&mut self) -> bool {
        loop {
            match self.decode_next_chunk() {
                RoqStep::VideoFrame => return true,
                RoqStep::EndOfStream => return false,
                RoqStep::Other => {}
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
            let (cb, cr) = (chunk[4], chunk[5]);
            for (px, &y) in entry.iter_mut().zip(&chunk[..4]) {
                *px = ycbcr_to_rgba(y, cb, cr);
            }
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
        let (width, height) = (self.width, self.height);
        let (prev, curr) = (&self.prev_frame, &mut self.curr_frame);
        let (cb2, cb4) = (&self.cb2, &self.cb4);
        // Codes: 0 = MOT (unchanged), 1 = FCC (motion-compensated copy), 2 = SLD (codebook
        // blit), 3 = CCC (subdivide into four 4×4 blocks).
        let motion = |arg: u8| {
            (
                8 - i32::from(arg >> 4) - mx_mean,
                8 - i32::from(arg & 0x0F) - my_mean,
            )
        };
        let copy = |curr: &mut [u8], x: usize, y: usize, (dx, dy): (i32, i32), size| {
            let (sx, sy) = (x as isize + dx as isize, y as isize + dy as isize);
            copy_block(prev, curr, width, height, sx, sy, x, y, size);
        };

        let mut reader = VqBitReader::new(&self.data[start..end]);
        for ypos in (0..height).step_by(16) {
            for xpos in (0..width).step_by(16) {
                for sub8 in 0..4usize {
                    let x = xpos + (sub8 & 1) * 8;
                    let y = ypos + (sub8 >> 1) * 8;
                    if x >= width || y >= height {
                        continue;
                    }
                    match reader.next_code()? {
                        0 => copy(curr, x, y, (0, 0), 8),
                        1 => copy(curr, x, y, motion(reader.next_u8()?), 8),
                        2 => {
                            let quad = &cb4[usize::from(reader.next_u8()?)];
                            blit_4x4_doubled(curr, width, height, x, y, cb2, quad);
                        }
                        _ => {
                            for sub4 in 0..4usize {
                                let sx = x + (sub4 & 1) * 4;
                                let sy = y + (sub4 >> 1) * 4;
                                match reader.next_code()? {
                                    0 => copy(curr, sx, sy, (0, 0), 4),
                                    1 => copy(curr, sx, sy, motion(reader.next_u8()?), 4),
                                    2 => {
                                        let quad = &cb4[usize::from(reader.next_u8()?)];
                                        blit_4x4(curr, width, height, sx, sy, cb2, quad);
                                    }
                                    _ => {
                                        let mut quad = [0u8; 4];
                                        for b in &mut quad {
                                            *b = reader.next_u8()?;
                                        }
                                        blit_4x4(curr, width, height, sx, sy, cb2, &quad);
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
                let y = ypos + (sub8 >> 1) * 8;
                if x >= width || y >= height {
                    continue;
                }
                for sub4 in 0..4usize {
                    f(x + (sub4 & 1) * 4, y + (sub4 >> 1) * 4);
                }
            }
        }
    }
}

/// Reads the 2-bit VQ codes (16-bit little-endian flag words, consumed MSB first) interleaved
/// with their argument bytes.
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
        *px = [0, 0, 0, 255];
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

/// Copies a `size`×`size` block from `(src_x, src_y)` in `src` to `(dst_x, dst_y)` in `dst`,
/// clamping source coordinates to the frame edge (motion vectors may point outside it).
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
