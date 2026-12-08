//! RoQ square-table DPCM audio (`cl_cin.c` `RllDecodeMonoToStereo` / `RllDecodeStereoToStereo`)
//! and its resampling `bevy_seedling` sample resource.

use std::num::{NonZeroU32, NonZeroUsize};
use std::ops::Range;
use std::sync::Arc;

use bevy_seedling::firewheel::sample_resource::{SampleResource, SampleResourceInfo};

use super::decoder::{ROQ_FILE, ROQ_SOUND_MONO, ROQ_SOUND_STEREO, le_u16, le_u32};

/// Native sample rate (Hz) of RoQ DPCM audio tracks.
const ROQ_AUDIO_SAMPLE_RATE: u32 = 22_050;

/// 256-entry DPCM delta table: `i²` for `i < 128`, `-(i - 128)²` above.
const ROQ_DPCM_SQR_TABLE: [i32; 256] = {
    let mut table = [0i32; 256];
    let mut i = 0usize;
    while i < 128 {
        let sq = (i as i32) * (i as i32);
        table[i] = sq;
        table[i + 128] = -sq;
        i += 1;
    }
    table
};

/// Decodes a `ROQ_SOUND_MONO` chunk into 22050 Hz mono 16-bit PCM.
pub(super) fn decode_dpcm_mono(payload: &[u8], chunk_arg: u16) -> Vec<i16> {
    let mut pred = i32::from(chunk_arg as i16);
    payload
        .iter()
        .map(|&b| {
            pred = (pred + ROQ_DPCM_SQR_TABLE[usize::from(b)]).clamp(-32_768, 32_767);
            pred as i16
        })
        .collect()
}

/// Decodes a `ROQ_SOUND_STEREO` chunk into 22050 Hz interleaved stereo 16-bit PCM.
pub(super) fn decode_dpcm_stereo(payload: &[u8], chunk_arg: u16) -> Vec<i16> {
    let pairs = payload.as_chunks::<2>().0;
    let mut out = Vec::with_capacity(pairs.len() * 2);
    let mut left = i32::from((chunk_arg >> 8) as i8) << 8;
    let mut right = i32::from((chunk_arg & 0xFF) as i8) << 8;
    for pair in pairs {
        left = (left + ROQ_DPCM_SQR_TABLE[usize::from(pair[0])]).clamp(-32_768, 32_767);
        right = (right + ROQ_DPCM_SQR_TABLE[usize::from(pair[1])]).clamp(-32_768, 32_767);
        out.push(left as i16);
        out.push(right as i16);
    }
    out
}

/// Maximum total `i16` PCM samples extracted from a RoQ audio track (~64 MiB, >12 min stereo at
/// 22050 Hz), bounding DPCM mono->stereo upmix amplification bombs.
const MAX_ROQ_AUDIO_SAMPLES: usize = 32 * 1024 * 1024;

/// Scans a whole RoQ stream and extracts its 22050 Hz PCM audio track as `(channels, pcm)`,
/// skipping video/codebook payloads. Mono chunks are upmixed once any stereo chunk appears.
/// Returns `None` when there is no audio.
pub(super) fn extract_roq_audio(data: &[u8]) -> Option<(u16, Vec<i16>)> {
    if le_u16(data, 0) != Some(ROQ_FILE) {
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
                if channels == 2 {
                    let room = MAX_ROQ_AUDIO_SAMPLES.saturating_sub(pcm.len()) / 2;
                    pcm.extend(decoded.into_iter().take(room).flat_map(|s| [s, s]));
                } else {
                    channels = 1;
                    let room = MAX_ROQ_AUDIO_SAMPLES.saturating_sub(pcm.len());
                    pcm.extend_from_slice(&decoded[..decoded.len().min(room)]);
                }
            }
            ROQ_SOUND_STEREO => {
                if channels == 1 {
                    let keep = pcm.len().min(MAX_ROQ_AUDIO_SAMPLES / 2);
                    let mut stereo = Vec::with_capacity(keep * 2);
                    for &s in &pcm[..keep] {
                        stereo.push(s);
                        stereo.push(s);
                    }
                    pcm = stereo;
                }
                channels = 2;
                let decoded = decode_dpcm_stereo(payload, carg);
                let room = MAX_ROQ_AUDIO_SAMPLES.saturating_sub(pcm.len());
                pcm.extend_from_slice(&decoded[..decoded.len().min(room)]);
            }
            _ => {}
        }
        if pcm.len() >= MAX_ROQ_AUDIO_SAMPLES {
            break;
        }
        pos = body_end;
    }

    (channels != 0 && !pcm.is_empty()).then_some((channels, pcm))
}

/// Linearly resampled 22050 Hz RoQ DPCM audio for `bevy_seedling` / Firewheel playback.
#[derive(Debug, Clone)]
pub(super) struct RoqPcmAudio {
    samples: Arc<[i16]>,
    channels: u16,
    out_rate: u32,
    src_frames: u64,
    out_frames: u64,
}

impl RoqPcmAudio {
    /// Wraps decoded interleaved 22050 Hz `i16` PCM samples for playback at `out_rate`.
    pub(super) fn new(samples: Arc<[i16]>, channels: u16, out_rate: NonZeroU32) -> Option<Self> {
        if !(1..=2).contains(&channels) {
            return None;
        }
        let src_frames = (samples.len() / usize::from(channels)) as u64;
        if src_frames == 0 {
            return None;
        }
        let out_rate = out_rate.get();
        let out_frames = src_frames * u64::from(out_rate) / u64::from(ROQ_AUDIO_SAMPLE_RATE);
        Some(Self {
            samples,
            channels,
            out_rate,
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
        let ratio = f64::from(ROQ_AUDIO_SAMPLE_RATE) / f64::from(self.out_rate);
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
