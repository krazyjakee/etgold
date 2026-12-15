//! Streamed PCM WAV playback for music: the file's PCM bytes are kept as-is and decoded plus
//! resampled block by block on the audio thread, instead of being expanded up front into a
//! resampled `f32` buffer (about 4x the file size for 22 kHz 16-bit ET music).

use std::num::{NonZeroU32, NonZeroUsize};
use std::ops::Range;
use std::sync::Arc;

use bevy_seedling::firewheel::sample_resource::{SampleResource, SampleResourceInfo};

/// PCM layout of a RIFF/WAVE file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WavInfo {
    /// Channel count (1 or 2).
    pub channels: u16,
    /// Source sample rate.
    pub sample_rate: u32,
    /// Bits per sample (8 or 16).
    pub bits: u16,
    /// Byte offset of the `data` chunk payload.
    pub data_offset: usize,
    /// Byte length of the `data` chunk payload.
    pub data_len: usize,
}

impl WavInfo {
    /// Frames in the file at the source rate.
    #[must_use]
    pub fn frames(&self) -> u64 {
        let frame_bytes = usize::from(self.channels) * usize::from(self.bits / 8);
        (self.data_len / frame_bytes.max(1)) as u64
    }

    /// Playback length in milliseconds (`trap_S_GetSoundLength`).
    #[must_use]
    pub fn duration_ms(&self) -> f64 {
        self.frames() as f64 * 1000.0 / f64::from(self.sample_rate)
    }
}

fn le_u16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn le_u32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// Parses a PCM WAV header (8/16-bit, mono/stereo). Returns `None` for anything else.
#[must_use]
pub fn parse_wav_header(bytes: &[u8]) -> Option<WavInfo> {
    if bytes.get(0..4)? != b"RIFF" || bytes.get(8..12)? != b"WAVE" {
        return None;
    }
    let mut pos = 12;
    let mut fmt = None;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let len = le_u32(bytes, pos + 4)? as usize;
        let body = pos + 8;
        if id == b"fmt " {
            let format = le_u16(bytes, body)?;
            let channels = le_u16(bytes, body + 2)?;
            let sample_rate = le_u32(bytes, body + 4)?;
            let bits = le_u16(bytes, body + 14)?;
            if format != 1 || !(1..=2).contains(&channels) || !matches!(bits, 8 | 16) {
                return None;
            }
            fmt = Some((channels, sample_rate, bits));
        } else if id == b"data" {
            let (channels, sample_rate, bits) = fmt?;
            if !(4_000..=192_000).contains(&sample_rate) {
                return None;
            }
            return Some(WavInfo {
                channels,
                sample_rate,
                bits,
                data_offset: body,
                data_len: len.min(bytes.len().saturating_sub(body)),
            });
        }
        let next = body.checked_add(len)?.checked_add(len & 1)?;
        if next <= pos {
            break;
        }
        pos = next;
    }
    None
}

const INV_U8: f32 = 1.0 / 128.0;
const INV_I16: f32 = 1.0 / 32768.0;

#[inline(always)]
fn decode_u8(b: u8) -> f32 {
    (f32::from(b) - 128.0) * INV_U8
}

#[inline(always)]
fn decode_i16(bytes: [u8; 2]) -> f32 {
    f32::from(i16::from_le_bytes(bytes)) * INV_I16
}

fn fill_same_rate_i16_mono(pcm: &[u8], start: usize, dst: &mut [f32]) {
    let (frames, _) = pcm.as_chunks::<2>();
    for (out, &f) in dst.iter_mut().zip(&frames[start..]) {
        *out = decode_i16(f);
    }
}

fn fill_same_rate_i16_stereo(pcm: &[u8], start: usize, dst0: &mut [f32], dst1: &mut [f32]) {
    let (frames, _) = pcm.as_chunks::<4>();
    for ((out0, out1), &f) in dst0.iter_mut().zip(dst1.iter_mut()).zip(&frames[start..]) {
        *out0 = decode_i16([f[0], f[1]]);
        *out1 = decode_i16([f[2], f[3]]);
    }
}

fn fill_same_rate_i16_stereo_ch(pcm: &[u8], start: usize, dst: &mut [f32], ch: usize) {
    let (frames, _) = pcm.as_chunks::<4>();
    let off = ch.min(1) * 2;
    for (out, &f) in dst.iter_mut().zip(&frames[start..]) {
        *out = decode_i16([f[off], f[off + 1]]);
    }
}

fn fill_same_rate_u8_mono(pcm: &[u8], start: usize, dst: &mut [f32]) {
    for (out, &b) in dst.iter_mut().zip(&pcm[start..]) {
        *out = decode_u8(b);
    }
}

fn fill_same_rate_u8_stereo(pcm: &[u8], start: usize, dst0: &mut [f32], dst1: &mut [f32]) {
    let (frames, _) = pcm.as_chunks::<2>();
    for ((out0, out1), &f) in dst0.iter_mut().zip(dst1.iter_mut()).zip(&frames[start..]) {
        *out0 = decode_u8(f[0]);
        *out1 = decode_u8(f[1]);
    }
}

fn fill_same_rate_u8_stereo_ch(pcm: &[u8], start: usize, dst: &mut [f32], ch: usize) {
    let (frames, _) = pcm.as_chunks::<2>();
    let ch = ch.min(1);
    for (out, &f) in dst.iter_mut().zip(&frames[start..]) {
        *out = decode_u8(f[ch]);
    }
}

fn fill_resampled_i16_mono(pcm: &[u8], start_frame: u64, ratio: f64, dst: &mut [f32]) {
    let (frames, _) = pcm.as_chunks::<2>();
    let Some(last) = frames.len().checked_sub(1) else {
        return;
    };
    for (i, out) in dst.iter_mut().enumerate() {
        let pos = (start_frame + i as u64) as f64 * ratio;
        let idx = (pos as usize).min(last);
        let frac = (pos - idx as f64) as f32;
        let next = (idx + 1).min(last);
        let a = decode_i16(frames[idx]);
        let b = decode_i16(frames[next]);
        *out = a + (b - a) * frac;
    }
}

fn fill_resampled_i16_stereo(
    pcm: &[u8],
    start_frame: u64,
    ratio: f64,
    dst0: &mut [f32],
    dst1: &mut [f32],
) {
    let (frames, _) = pcm.as_chunks::<4>();
    let Some(last) = frames.len().checked_sub(1) else {
        return;
    };
    for (i, (out0, out1)) in dst0.iter_mut().zip(dst1.iter_mut()).enumerate() {
        let pos = (start_frame + i as u64) as f64 * ratio;
        let idx = (pos as usize).min(last);
        let frac = (pos - idx as f64) as f32;
        let next = (idx + 1).min(last);
        let fa = frames[idx];
        let fb = frames[next];
        let a0 = decode_i16([fa[0], fa[1]]);
        let b0 = decode_i16([fb[0], fb[1]]);
        let a1 = decode_i16([fa[2], fa[3]]);
        let b1 = decode_i16([fb[2], fb[3]]);
        *out0 = a0 + (b0 - a0) * frac;
        *out1 = a1 + (b1 - a1) * frac;
    }
}

fn fill_resampled_i16_stereo_ch(
    pcm: &[u8],
    start_frame: u64,
    ratio: f64,
    dst: &mut [f32],
    ch: usize,
) {
    let (frames, _) = pcm.as_chunks::<4>();
    let Some(last) = frames.len().checked_sub(1) else {
        return;
    };
    let off = ch.min(1) * 2;
    for (i, out) in dst.iter_mut().enumerate() {
        let pos = (start_frame + i as u64) as f64 * ratio;
        let idx = (pos as usize).min(last);
        let frac = (pos - idx as f64) as f32;
        let next = (idx + 1).min(last);
        let fa = frames[idx];
        let fb = frames[next];
        let a = decode_i16([fa[off], fa[off + 1]]);
        let b = decode_i16([fb[off], fb[off + 1]]);
        *out = a + (b - a) * frac;
    }
}

fn fill_resampled_u8_mono(pcm: &[u8], start_frame: u64, ratio: f64, dst: &mut [f32]) {
    let Some(last) = pcm.len().checked_sub(1) else {
        return;
    };
    for (i, out) in dst.iter_mut().enumerate() {
        let pos = (start_frame + i as u64) as f64 * ratio;
        let idx = (pos as usize).min(last);
        let frac = (pos - idx as f64) as f32;
        let next = (idx + 1).min(last);
        let a = decode_u8(pcm[idx]);
        let b = decode_u8(pcm[next]);
        *out = a + (b - a) * frac;
    }
}

fn fill_resampled_u8_stereo(
    pcm: &[u8],
    start_frame: u64,
    ratio: f64,
    dst0: &mut [f32],
    dst1: &mut [f32],
) {
    let (frames, _) = pcm.as_chunks::<2>();
    let Some(last) = frames.len().checked_sub(1) else {
        return;
    };
    for (i, (out0, out1)) in dst0.iter_mut().zip(dst1.iter_mut()).enumerate() {
        let pos = (start_frame + i as u64) as f64 * ratio;
        let idx = (pos as usize).min(last);
        let frac = (pos - idx as f64) as f32;
        let next = (idx + 1).min(last);
        let fa = frames[idx];
        let fb = frames[next];
        let a0 = decode_u8(fa[0]);
        let b0 = decode_u8(fb[0]);
        let a1 = decode_u8(fa[1]);
        let b1 = decode_u8(fb[1]);
        *out0 = a0 + (b0 - a0) * frac;
        *out1 = a1 + (b1 - a1) * frac;
    }
}

fn fill_resampled_u8_stereo_ch(
    pcm: &[u8],
    start_frame: u64,
    ratio: f64,
    dst: &mut [f32],
    ch: usize,
) {
    let (frames, _) = pcm.as_chunks::<2>();
    let Some(last) = frames.len().checked_sub(1) else {
        return;
    };
    let ch = ch.min(1);
    for (i, out) in dst.iter_mut().enumerate() {
        let pos = (start_frame + i as u64) as f64 * ratio;
        let idx = (pos as usize).min(last);
        let frac = (pos - idx as f64) as f32;
        let next = (idx + 1).min(last);
        let a = decode_u8(frames[idx][ch]);
        let b = decode_u8(frames[next][ch]);
        *out = a + (b - a) * frac;
    }
}

/// A WAV resource decoded and linearly resampled on demand.
#[derive(Debug, Clone)]
pub struct StreamedWav {
    bytes: Arc<[u8]>,
    info: WavInfo,
    out_rate: u32,
    src_frames: usize,
    out_frames: u64,
}

impl StreamedWav {
    /// Wraps the raw file bytes for playback at `out_rate`.
    #[must_use]
    pub fn new(bytes: Arc<[u8]>, out_rate: NonZeroU32) -> Option<Self> {
        let mut info = parse_wav_header(&bytes)?;
        if info.data_offset > bytes.len() {
            return None;
        }
        let max_data_len = bytes.len().saturating_sub(info.data_offset);
        info.data_len = info.data_len.min(max_data_len);
        let frame_bytes = usize::from(info.channels) * usize::from(info.bits / 8);
        if frame_bytes == 0 {
            return None;
        }
        let src_frames = info.data_len / frame_bytes;
        // Clamp `data_len` to complete PCM frames so inner-loop slice accesses are provably
        // in-bounds even for truncated files.
        info.data_len = src_frames * frame_bytes;
        let out_rate = out_rate.get();
        let out_frames = u64::try_from(
            (src_frames as u128) * u128::from(out_rate) / u128::from(info.sample_rate),
        )
        .ok()?;
        Some(Self {
            bytes,
            info,
            out_rate,
            src_frames,
            out_frames,
        })
    }

    /// Source PCM layout.
    #[must_use]
    pub fn info(&self) -> WavInfo {
        self.info
    }

    /// Bytes held by this resource (the file itself; nothing is pre-decoded).
    #[must_use]
    pub fn resident_bytes(&self) -> usize {
        self.bytes.len()
    }
}

impl SampleResourceInfo for StreamedWav {
    fn num_channels(&self) -> NonZeroUsize {
        NonZeroUsize::new(usize::from(self.info.channels)).unwrap_or(NonZeroUsize::MIN)
    }

    fn len_frames(&self) -> u64 {
        self.out_frames
    }

    fn sample_rate(&self) -> Option<NonZeroU32> {
        NonZeroU32::new(self.out_rate)
    }
}

impl SampleResource for StreamedWav {
    fn fill_buffers(
        &self,
        out_buffer: &mut [&mut [f32]],
        out_buffer_range: Range<usize>,
        start_frame: u64,
    ) -> usize {
        let range_start = out_buffer_range.start;
        let range_len = out_buffer_range.end.saturating_sub(range_start);
        let avail = self.out_frames.saturating_sub(start_frame);
        let count = avail.min(range_len as u64) as usize;
        if count == 0 || self.src_frames == 0 {
            return 0;
        }
        let channels = out_buffer.len().min(usize::from(self.info.channels));
        if channels == 0 {
            return count;
        }
        let frame_bytes = usize::from(self.info.channels) * usize::from(self.info.bits / 8);
        let usable_bytes = self.src_frames * frame_bytes;
        let pcm = &self.bytes[self.info.data_offset..self.info.data_offset + usable_bytes];
        let same_rate = self.info.sample_rate == self.out_rate;
        let range_end = range_start + count;

        if channels == 1 {
            let Some(dst0) = out_buffer[0].get_mut(range_start..) else {
                return count;
            };
            let n = count.min(dst0.len());
            let dst0 = &mut dst0[..n];
            if same_rate {
                let start = start_frame as usize;
                match (self.info.channels, self.info.bits) {
                    (1, 16) => fill_same_rate_i16_mono(pcm, start, dst0),
                    (1, 8) => fill_same_rate_u8_mono(pcm, start, dst0),
                    (2, 16) => fill_same_rate_i16_stereo_ch(pcm, start, dst0, 0),
                    (2, 8) => fill_same_rate_u8_stereo_ch(pcm, start, dst0, 0),
                    _ => {}
                }
            } else {
                let ratio = f64::from(self.info.sample_rate) / f64::from(self.out_rate);
                match (self.info.channels, self.info.bits) {
                    (1, 16) => fill_resampled_i16_mono(pcm, start_frame, ratio, dst0),
                    (1, 8) => fill_resampled_u8_mono(pcm, start_frame, ratio, dst0),
                    (2, 16) => fill_resampled_i16_stereo_ch(pcm, start_frame, ratio, dst0, 0),
                    (2, 8) => fill_resampled_u8_stereo_ch(pcm, start_frame, ratio, dst0, 0),
                    _ => {}
                }
            }
            return count;
        }

        let [b0, b1, ..] = out_buffer else {
            return count;
        };
        if b0.len() >= range_end && b1.len() >= range_end {
            let dst0 = &mut b0[range_start..range_end];
            let dst1 = &mut b1[range_start..range_end];
            if same_rate {
                let start = start_frame as usize;
                match self.info.bits {
                    16 => fill_same_rate_i16_stereo(pcm, start, dst0, dst1),
                    8 => fill_same_rate_u8_stereo(pcm, start, dst0, dst1),
                    _ => {}
                }
            } else {
                let ratio = f64::from(self.info.sample_rate) / f64::from(self.out_rate);
                match self.info.bits {
                    16 => fill_resampled_i16_stereo(pcm, start_frame, ratio, dst0, dst1),
                    8 => fill_resampled_u8_stereo(pcm, start_frame, ratio, dst0, dst1),
                    _ => {}
                }
            }
        } else {
            for (ch, buf) in [b0, b1].into_iter().enumerate() {
                let Some(dst) = buf.get_mut(range_start..) else {
                    continue;
                };
                let n = count.min(dst.len());
                let dst = &mut dst[..n];
                if same_rate {
                    let start = start_frame as usize;
                    match self.info.bits {
                        16 => fill_same_rate_i16_stereo_ch(pcm, start, dst, ch),
                        8 => fill_same_rate_u8_stereo_ch(pcm, start, dst, ch),
                        _ => {}
                    }
                } else {
                    let ratio = f64::from(self.info.sample_rate) / f64::from(self.out_rate);
                    match self.info.bits {
                        16 => fill_resampled_i16_stereo_ch(pcm, start_frame, ratio, dst, ch),
                        8 => fill_resampled_u8_stereo_ch(pcm, start_frame, ratio, dst, ch),
                        _ => {}
                    }
                }
            }
        }
        count
    }
}

/// Builds a 16-bit PCM WAV file (shared by the audio unit tests).
#[cfg(test)]
pub(crate) fn test_pcm_wav(channels: u16, rate: u32, samples: &[i16]) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut v = Vec::new();
    v.extend_from_slice(b"RIFF");
    v.extend_from_slice(&(36 + data_len).to_le_bytes());
    v.extend_from_slice(b"WAVEfmt ");
    v.extend_from_slice(&16u32.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&channels.to_le_bytes());
    v.extend_from_slice(&rate.to_le_bytes());
    v.extend_from_slice(&(rate * u32::from(channels) * 2).to_le_bytes());
    v.extend_from_slice(&(channels * 2).to_le_bytes());
    v.extend_from_slice(&16u16.to_le_bytes());
    v.extend_from_slice(b"data");
    v.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        v.extend_from_slice(&s.to_le_bytes());
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_and_resamples_on_demand() {
        let bytes: Arc<[u8]> = test_pcm_wav(1, 22050, &[0, 16384, -16384, 0]).into();
        let file_len = bytes.len();
        let res = StreamedWav::new(bytes, NonZeroU32::new(44100).unwrap()).unwrap();
        assert_eq!(res.info().frames(), 4);
        assert_eq!(res.len_frames(), 8);
        // Only the file is resident: no decoded / resampled copy.
        assert_eq!(res.resident_bytes(), file_len);
        let mut ch0 = [9.0f32; 8];
        let filled = res.fill_buffers(&mut [&mut ch0], 0..8, 0);
        assert_eq!(filled, 8);
        assert_eq!(ch0[0], 0.0);
        assert!((ch0[1] - 0.25).abs() < 1e-6, "interpolated midpoint");
        assert!((ch0[2] - 0.5).abs() < 1e-6);
        assert!((ch0[4] + 0.5).abs() < 1e-6);
        // Reads past the end fill nothing.
        let mut tail = [7.0f32; 4];
        assert_eq!(res.fill_buffers(&mut [&mut tail], 0..4, 8), 0);
        assert_eq!(tail[0], 7.0);
        assert!(parse_wav_header(b"OggS....").is_none());
    }

    fn test_u8_wav(channels: u16, rate: u32, samples: &[u8]) -> Vec<u8> {
        let data_len = samples.len() as u32;
        let mut v = Vec::new();
        v.extend_from_slice(b"RIFF");
        v.extend_from_slice(&(36 + data_len).to_le_bytes());
        v.extend_from_slice(b"WAVEfmt ");
        v.extend_from_slice(&16u32.to_le_bytes());
        v.extend_from_slice(&1u16.to_le_bytes());
        v.extend_from_slice(&channels.to_le_bytes());
        v.extend_from_slice(&rate.to_le_bytes());
        v.extend_from_slice(&(rate * u32::from(channels)).to_le_bytes());
        v.extend_from_slice(&channels.to_le_bytes());
        v.extend_from_slice(&8u16.to_le_bytes());
        v.extend_from_slice(b"data");
        v.extend_from_slice(&data_len.to_le_bytes());
        v.extend_from_slice(samples);
        v
    }

    #[test]
    fn resident_memory_is_independent_of_decoded_length() {
        // A 10x longer track costs 10x the PCM file bytes but never the 4x f32/resample expansion.
        let short = test_pcm_wav(2, 22050, &vec![1; 2 * 2205]);
        let long = test_pcm_wav(2, 22050, &vec![1; 2 * 22050]);
        let rate = NonZeroU32::new(48000).unwrap();
        let s = StreamedWav::new(short.clone().into(), rate).unwrap();
        let l = StreamedWav::new(long.clone().into(), rate).unwrap();
        assert_eq!(s.resident_bytes(), short.len());
        assert_eq!(l.resident_bytes(), long.len());
        let decoded_f32 = l.len_frames() as usize * 2 * 4;
        assert!(l.resident_bytes() * 4 < decoded_f32);
    }

    #[test]
    fn specialized_same_rate_and_resampled_paths_match_expected_pcm() {
        let rate_48k = NonZeroU32::new(48_000).unwrap();
        let rate_22k = NonZeroU32::new(22_050).unwrap();

        // Same-rate 16-bit stereo with >2 output channels (extra channel stays untouched).
        let stereo_i16 = StreamedWav::new(
            test_pcm_wav(2, 48_000, &[0, 16384, -16384, 8192]).into(),
            rate_48k,
        )
        .unwrap();
        let mut l = [9.0f32; 4];
        let mut r = [9.0f32; 4];
        let mut extra = [5.0f32; 4];
        assert_eq!(
            stereo_i16.fill_buffers(&mut [&mut l, &mut r, &mut extra], 1..4, 0),
            2
        );
        assert_eq!([l[0], l[1], l[2], l[3]], [9.0, 0.0, -0.5, 9.0]);
        assert_eq!([r[0], r[1], r[2], r[3]], [9.0, 0.5, 0.25, 9.0]);
        assert_eq!(extra, [5.0; 4]);

        // Same-rate 8-bit stereo.
        let stereo_u8 = StreamedWav::new(
            test_u8_wav(2, 22_050, &[128, 192, 64, 128]).into(),
            rate_22k,
        )
        .unwrap();
        let mut l8 = [0.0f32; 2];
        let mut r8 = [0.0f32; 2];
        assert_eq!(stereo_u8.fill_buffers(&mut [&mut l8, &mut r8], 0..2, 0), 2);
        assert_eq!(l8, [0.0, -0.5]);
        assert_eq!(r8, [0.5, 0.0]);

        // Resampled 16-bit stereo split across buffer boundaries matches single-shot fill.
        let resampled_stereo = StreamedWav::new(
            test_pcm_wav(2, 22_050, &[0, 32767, 16384, -16384, -8192, 8192, 0, 0]).into(),
            rate_48k,
        )
        .unwrap();
        let n = resampled_stereo.len_frames() as usize;
        let mut full_l = vec![0.0f32; n];
        let mut full_r = vec![0.0f32; n];
        assert_eq!(
            resampled_stereo.fill_buffers(&mut [&mut full_l, &mut full_r], 0..n, 0),
            n
        );
        let mid = n / 2;
        let mut split_l = vec![0.0f32; n];
        let mut split_r = vec![0.0f32; n];
        assert_eq!(
            resampled_stereo.fill_buffers(&mut [&mut split_l, &mut split_r], 0..mid, 0),
            mid
        );
        assert_eq!(
            resampled_stereo.fill_buffers(&mut [&mut split_l, &mut split_r], mid..n, mid as u64),
            n - mid
        );
        assert_eq!(full_l, split_l);
        assert_eq!(full_r, split_r);

        // Truncated WAV with partial trailing frame bytes never panics.
        let mut trunc = test_pcm_wav(2, 48_000, &[16384, -16384, 8192, -8192]);
        trunc.pop(); // leave 3 bytes of the second stereo frame
        let trunc_wav = StreamedWav::new(trunc.into(), rate_48k).unwrap();
        assert_eq!(trunc_wav.info().frames(), 1);
        let mut tl = [0.0f32; 2];
        let mut tr = [0.0f32; 2];
        assert_eq!(trunc_wav.fill_buffers(&mut [&mut tl, &mut tr], 0..2, 0), 1);
        assert_eq!(tl[0], 0.5);
        assert_eq!(tr[0], -0.5);
    }
}
