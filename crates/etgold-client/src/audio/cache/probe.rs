//! Compressed-audio decode-budget probes and header-only PCM WAV duration parsing.

use std::io::Read;
use std::num::NonZeroU32;

/// Hard upper bound on non-PCM WAV header/metadata bytes scanned before the `data` chunk during
/// header-only duration probes so hostile/malformed streams never read unbounded data.
const MAX_WAV_HEADER_SCAN_BYTES: usize = 64 * 1024;

/// Maximum decoded PCM footprint (128 MiB of interleaved `f32` samples at the output rate, about
/// 5.8 minutes of 48 kHz stereo, so long custom-map music still plays) of one compressed sound
/// (`.ogg`, non-PCM `.wav`). `bevy_seedling`'s Symphonia loader decodes whole files up front with
/// `symphonium`'s default 1 GB cap, so a few hundred KiB of near-silent Vorbis from an untrusted
/// `.pk3` could otherwise expand to ~1 GB of RAM.
const MAX_DECODED_SOUND_BYTES: u64 = 128 * 1024 * 1024;

/// Output rate assumed by the decode budget before the audio stream publishes one.
const DECODE_BUDGET_FALLBACK_RATE: u64 = 48_000;

/// Interleaved `f32` byte size of `frames` source frames with `channels` channels once
/// resampled from `src_rate` (when known) to `out_rate`, rounded up and saturating.
pub(super) fn decoded_f32_bytes(
    frames: u64,
    channels: u64,
    src_rate: Option<u32>,
    out_rate: u64,
) -> u64 {
    let frames = u128::from(frames);
    let out_frames = match src_rate {
        Some(src) if src > 0 => (frames * u128::from(out_rate)).div_ceil(u128::from(src)),
        _ => frames,
    };
    let bytes = out_frames
        .saturating_mul(u128::from(channels))
        .saturating_mul(4);
    u64::try_from(bytes).unwrap_or(u64::MAX)
}

/// Checks that compressed sound `bytes` decode to at most [`MAX_DECODED_SOUND_BYTES`] before they
/// are handed to `bevy_seedling`'s whole-file decoder. Only container/codec headers and packet
/// durations are read (no decoding); a malformed stream that panics inside Symphonia is rejected.
pub(crate) fn check_encoded_sound_decode_budget(
    path: &str,
    bytes: &[u8],
    out_rate: Option<NonZeroU32>,
) -> Result<(), &'static str> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        probe_encoded_sound_budget(path, bytes, out_rate)
    }))
    .unwrap_or(Err("audio probe panicked on malformed data"))
}

/// Probe behind [`check_encoded_sound_decode_budget`]: the header frame count is checked first,
/// then every packet duration of the audio track is summed (cheap demux only), because a hostile
/// file can under-report its header length while still decoding far more frames.
fn probe_encoded_sound_budget(
    path: &str,
    bytes: &[u8],
    out_rate: Option<NonZeroU32>,
) -> Result<(), &'static str> {
    use symphonia::core::formats::probe::Hint;
    use symphonia::core::formats::{FormatOptions, TrackType};
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;

    const OVER_BUDGET: &str = "decoded audio would exceed the per-sound memory budget";
    let out_rate = out_rate.map_or(DECODE_BUDGET_FALLBACK_RATE, |rate| u64::from(rate.get()));
    let mut hint = Hint::new();
    if let Some((_, ext)) = path.rsplit_once('.') {
        hint.with_extension(ext);
    }
    let mss = MediaSourceStream::new(Box::new(std::io::Cursor::new(bytes)), Default::default());
    let mut reader = symphonia::default::get_probe()
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|_| "unrecognised compressed audio stream")?;
    let track = reader
        .default_track(TrackType::Audio)
        .ok_or("no audio track")?;
    let track_id = track.id;
    let header_frames = track.num_frames;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|params| params.audio())
        .ok_or("no audio codec parameters")?;
    let channels = params.channels.as_ref().map_or(0, |ch| ch.count()) as u64;
    let src_rate = params.sample_rate;
    if channels == 0 {
        return Err("unknown audio channel count");
    }
    let over_budget = |frames: u64| {
        decoded_f32_bytes(frames, channels, src_rate, out_rate) > MAX_DECODED_SOUND_BYTES
    };
    if let Some(frames) = header_frames
        && over_budget(frames)
    {
        return Err(OVER_BUDGET);
    }
    let mut packet_frames = 0u64;
    while let Ok(Some(packet)) = reader.next_packet() {
        if packet.track_id != track_id {
            continue;
        }
        packet_frames = packet_frames.saturating_add(packet.dur.get());
        if over_budget(packet_frames) {
            return Err(OVER_BUDGET);
        }
    }
    if header_frames.is_none() && packet_frames == 0 {
        return Err("unknown audio frame count");
    }
    Ok(())
}

/// Computes PCM WAV duration in milliseconds from its `fmt ` parameters and `data` chunk byte
/// length.
fn pcm_wav_duration_ms(channels: u16, sample_rate: u32, bits: u16, data_len: usize) -> Option<f64> {
    if sample_rate == 0 || !(1..=2).contains(&channels) || !matches!(bits, 8 | 16) {
        return None;
    }
    let frame_bytes = usize::from(channels) * usize::from(bits / 8);
    let frames = (data_len / frame_bytes.max(1)) as u64;
    Some(frames as f64 * 1000.0 / f64::from(sample_rate))
}

/// Parses a PCM WAV duration (ms) from a header prefix slice without requiring or clamping to the
/// full `data` chunk payload.
#[must_use]
pub fn parse_wav_header_duration_ms(bytes: &[u8]) -> Option<f64> {
    if bytes.get(0..4)? != b"RIFF" || bytes.get(8..12)? != b"WAVE" {
        return None;
    }
    let mut pos = 12usize;
    let mut fmt = None;
    while pos.checked_add(8).is_some_and(|end| end <= bytes.len()) {
        let id = &bytes[pos..pos + 4];
        let len = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().ok()?) as usize;
        let body = pos + 8;
        if id == b"fmt " {
            if body.checked_add(16).is_none_or(|end| end > bytes.len()) {
                return None;
            }
            let format = u16::from_le_bytes(bytes[body..body + 2].try_into().ok()?);
            let channels = u16::from_le_bytes(bytes[body + 2..body + 4].try_into().ok()?);
            let sample_rate = u32::from_le_bytes(bytes[body + 4..body + 8].try_into().ok()?);
            let bits = u16::from_le_bytes(bytes[body + 14..body + 16].try_into().ok()?);
            if format != 1 || !(1..=2).contains(&channels) || !matches!(bits, 8 | 16) {
                return None;
            }
            fmt = Some((channels, sample_rate, bits));
        } else if id == b"data" {
            let (channels, sample_rate, bits) = fmt?;
            return pcm_wav_duration_ms(channels, sample_rate, bits, len);
        }
        let padded = len.checked_add(len & 1)?;
        pos = body.checked_add(padded)?;
    }
    None
}

/// Header-only PCM WAV duration probe from any [`Read`] stream: reads RIFF/chunk headers
/// up to the 8-byte `data` chunk header (bounded by [`MAX_WAV_HEADER_SCAN_BYTES`]) and returns
/// immediately without reading any PCM sample payload.
pub fn probe_wav_duration_ms_from_reader<R: Read>(reader: &mut R) -> Option<f64> {
    let mut riff = [0u8; 12];
    reader.read_exact(&mut riff).ok()?;
    if &riff[0..4] != b"RIFF" || &riff[8..12] != b"WAVE" {
        return None;
    }
    let mut scanned = riff.len();
    let mut fmt = None;
    let mut skip_buf = [0u8; 256];

    loop {
        scanned = scanned.checked_add(8)?;
        if scanned > MAX_WAV_HEADER_SCAN_BYTES {
            return None;
        }
        let mut hdr = [0u8; 8];
        reader.read_exact(&mut hdr).ok()?;
        let id = &hdr[0..4];
        let len = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
        if id == b"data" {
            let (channels, sample_rate, bits) = fmt?;
            return pcm_wav_duration_ms(channels, sample_rate, bits, len);
        }
        let padded = len.checked_add(len & 1)?;
        scanned = scanned.checked_add(padded)?;
        if scanned > MAX_WAV_HEADER_SCAN_BYTES {
            return None;
        }
        if id == b"fmt " {
            if len < 16 {
                return None;
            }
            let mut fmt_buf = [0u8; 16];
            reader.read_exact(&mut fmt_buf).ok()?;
            let format = u16::from_le_bytes([fmt_buf[0], fmt_buf[1]]);
            let channels = u16::from_le_bytes([fmt_buf[2], fmt_buf[3]]);
            let sample_rate = u32::from_le_bytes([fmt_buf[4], fmt_buf[5], fmt_buf[6], fmt_buf[7]]);
            let bits = u16::from_le_bytes([fmt_buf[14], fmt_buf[15]]);
            if format != 1 || !(1..=2).contains(&channels) || !matches!(bits, 8 | 16) {
                return None;
            }
            fmt = Some((channels, sample_rate, bits));
            let mut rem = padded - 16;
            while rem > 0 {
                let take = rem.min(skip_buf.len());
                reader.read_exact(&mut skip_buf[..take]).ok()?;
                rem -= take;
            }
        } else {
            let mut rem = padded;
            while rem > 0 {
                let take = rem.min(skip_buf.len());
                reader.read_exact(&mut skip_buf[..take]).ok()?;
                rem -= take;
            }
        }
    }
}
