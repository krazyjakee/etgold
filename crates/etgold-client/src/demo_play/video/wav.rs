//! 16-bit stereo WAV output written on its own thread (`wav_record`, video soundtracks).

use std::fs::File;
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::JoinHandle;

use bevy::prelude::*;

/// Sample chunks queued to a WAV writer thread before the sender waits.
const WAV_QUEUE_CHUNKS: usize = 256;
/// Canonical 44-byte PCM WAV header (`CL_WriteWaveHeader`).
#[must_use]
pub fn wav_header(
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
    data_bytes: u32,
) -> [u8; 44] {
    let block_align = channels * (bits_per_sample / 8);
    let byte_rate = sample_rate * u32::from(block_align);
    let mut h = [0u8; 44];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&data_bytes.saturating_add(36).to_le_bytes());
    h[8..12].copy_from_slice(b"WAVE");
    h[12..16].copy_from_slice(b"fmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
    h[22..24].copy_from_slice(&channels.to_le_bytes());
    h[24..28].copy_from_slice(&sample_rate.to_le_bytes());
    h[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    h[32..34].copy_from_slice(&block_align.to_le_bytes());
    h[34..36].copy_from_slice(&bits_per_sample.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data_bytes.to_le_bytes());
    h
}

/// Streaming 16-bit PCM WAV writer; the header sizes are patched on [`Self::finish`].
#[derive(Debug)]
pub struct WavWriter<W: Write + Seek> {
    out: W,
    sample_rate: u32,
    channels: u16,
    data_bytes: u32,
    /// Reused PCM conversion buffer.
    scratch: Vec<u8>,
}

impl<W: Write + Seek> WavWriter<W> {
    /// Writes a placeholder header.
    pub fn new(mut out: W, sample_rate: u32, channels: u16) -> io::Result<Self> {
        out.write_all(&wav_header(sample_rate, channels, 16, 0))?;
        Ok(Self {
            out,
            sample_rate,
            channels,
            data_bytes: 0,
            scratch: Vec::new(),
        })
    }

    /// Appends interleaved `[-1, 1]` samples as 16-bit PCM.
    pub fn write_samples(&mut self, samples: &[f32]) -> io::Result<()> {
        self.scratch.clear();
        self.scratch.reserve(samples.len() * 2);
        for &s in samples {
            let v = (s.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16;
            self.scratch.extend_from_slice(&v.to_le_bytes());
        }
        self.out.write_all(&self.scratch)?;
        let added = u32::try_from(self.scratch.len()).unwrap_or(u32::MAX);
        self.data_bytes = self.data_bytes.saturating_add(added);
        Ok(())
    }

    /// Seconds of audio written.
    #[must_use]
    pub fn seconds(&self) -> f64 {
        let frame_bytes = f64::from(self.channels.max(1)) * 2.0;
        f64::from(self.data_bytes) / frame_bytes / f64::from(self.sample_rate.max(1))
    }

    /// Patches the header sizes and returns the sink.
    pub fn finish(mut self) -> io::Result<W> {
        self.out.seek(SeekFrom::Start(0))?;
        self.out.write_all(&wav_header(
            self.sample_rate,
            self.channels,
            16,
            self.data_bytes,
        ))?;
        self.out.seek(SeekFrom::End(0))?;
        self.out.flush()?;
        Ok(self.out)
    }
}

/// An open WAV file. Samples are converted and written on its own thread, so file I/O stays
/// off the main thread; chunk buffers are recycled, so steady-state recording doesn't allocate.
/// Dropping it without [`Self::close`] still finishes the file.
#[derive(Debug)]
pub struct WavFile {
    /// Path on disk.
    pub path: PathBuf,
    tx: Option<SyncSender<Vec<f32>>>,
    /// Emptied chunks coming back from the writer (`Mutex` only for `Sync`; never locked).
    recycled: Mutex<Receiver<Vec<f32>>>,
    thread: Option<JoinHandle<io::Result<f64>>>,
    sample_rate: u32,
    /// Stereo frames queued so far.
    frames: u64,
}

impl WavFile {
    /// Creates `path` (and parent folders).
    pub fn create(path: &Path, sample_rate: u32) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let writer = WavWriter::new(BufWriter::new(File::create(path)?), sample_rate, 2)?;
        let (tx, rx) = sync_channel(WAV_QUEUE_CHUNKS);
        let (recycle, recycled) = sync_channel(WAV_QUEUE_CHUNKS);
        let thread = std::thread::Builder::new()
            .name("etgold-wav".to_owned())
            .spawn(move || write_wav_chunks(writer, &rx, &recycle))?;
        Ok(Self {
            path: path.to_path_buf(),
            tx: Some(tx),
            recycled: Mutex::new(recycled),
            thread: Some(thread),
            sample_rate: sample_rate.max(1),
            frames: 0,
        })
    }

    /// Seconds of audio queued so far.
    #[must_use]
    pub fn seconds(&self) -> f64 {
        self.frames as f64 / f64::from(self.sample_rate)
    }

    /// Appends silence until the file lasts `secs`. A video's audio is cut when its last frame
    /// is requested, one frame (plus part of a mixer block) before that frame ends; padding
    /// the tail keeps the WAV as long as the frames without moving the start.
    pub fn pad_to(&mut self, secs: f64) {
        let target = (secs.max(0.0) * f64::from(self.sample_rate)).round() as u64;
        // At most a second of silence per chunk.
        let chunk = vec![0.0; self.sample_rate as usize * 2];
        while self.tx.is_some() && self.frames < target {
            let frames = (target - self.frames).min(u64::from(self.sample_rate));
            self.push(&chunk[..frames as usize * 2]);
        }
    }

    /// Queues interleaved stereo samples for the writer thread.
    pub fn push(&mut self, samples: &[f32]) {
        let Some(tx) = self.tx.as_ref() else {
            return;
        };
        if samples.is_empty() {
            return;
        }
        let mut chunk = match self.recycled.get_mut() {
            Ok(recycled) => recycled.try_recv().unwrap_or_default(),
            Err(_) => Vec::new(),
        };
        chunk.clear();
        chunk.extend_from_slice(samples);
        self.frames += (samples.len() / 2) as u64;
        let _ = tx.send(chunk);
    }

    /// Writes what is queued and closes the file; returns its length in seconds.
    pub fn close(mut self) -> io::Result<f64> {
        self.tx = None;
        match self.thread.take().map(JoinHandle::join) {
            Some(Ok(result)) => result,
            _ => Err(io::Error::other("WAV writer thread failed")),
        }
    }
}

/// WAV writer thread: writes chunks until the sender is dropped, then patches the header.
/// Returns the length in seconds.
fn write_wav_chunks<W: Write + Seek>(
    mut writer: WavWriter<W>,
    chunks: &Receiver<Vec<f32>>,
    recycle: &SyncSender<Vec<f32>>,
) -> io::Result<f64> {
    let mut result = Ok(());
    for chunk in chunks {
        if result.is_ok() {
            result = writer.write_samples(&chunk);
        }
        let _ = recycle.try_send(chunk);
    }
    result?;
    let secs = writer.seconds();
    writer.finish()?;
    Ok(secs)
}
