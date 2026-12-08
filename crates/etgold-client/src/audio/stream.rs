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

/// A WAV resource decoded and linearly resampled on demand.
#[derive(Debug, Clone)]
pub struct StreamedWav {
    bytes: Arc<[u8]>,
    info: WavInfo,
    out_rate: u32,
    out_frames: u64,
}

impl StreamedWav {
    /// Wraps the raw file bytes for playback at `out_rate`.
    #[must_use]
    pub fn new(bytes: Arc<[u8]>, out_rate: NonZeroU32) -> Option<Self> {
        let info = parse_wav_header(&bytes)?;
        let out_rate = out_rate.get();
        let out_frames = info.frames() * u64::from(out_rate) / u64::from(info.sample_rate);
        Some(Self {
            bytes,
            info,
            out_rate,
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

    fn sample(&self, frame: u64, channel: usize) -> f32 {
        let ch = usize::from(self.info.channels);
        let width = usize::from(self.info.bits / 8);
        let at = self.info.data_offset + (frame as usize * ch + channel.min(ch - 1)) * width;
        match self.info.bits {
            8 => self
                .bytes
                .get(at)
                .map_or(0.0, |&b| (f32::from(b) - 128.0) / 128.0),
            _ => le_u16(&self.bytes, at).map_or(0.0, |v| f32::from(v as i16) / 32768.0),
        }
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
        let src_frames = self.info.frames();
        let ratio = f64::from(self.info.sample_rate) / f64::from(self.out_rate);
        let channels = out_buffer.len().min(usize::from(self.info.channels));
        let mut filled = 0;
        for (i, out_index) in out_buffer_range.enumerate() {
            let out_frame = start_frame + i as u64;
            if out_frame >= self.out_frames {
                break;
            }
            let pos = out_frame as f64 * ratio;
            let idx = pos as u64;
            let frac = (pos - idx as f64) as f32;
            let next = (idx + 1).min(src_frames.saturating_sub(1));
            for (ch, buf) in out_buffer.iter_mut().take(channels).enumerate() {
                let a = self.sample(idx, ch);
                let b = self.sample(next, ch);
                if let Some(slot) = buf.get_mut(out_index) {
                    *slot = a + (b - a) * frac;
                }
            }
            filled += 1;
        }
        filled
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
}
