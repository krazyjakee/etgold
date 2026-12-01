//! Diagnostic PCM energy tap: decodes the sounds routed to each bus and accumulates the
//! resulting peak / RMS so tests can verify every bus produces audible output.

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::Arc;

use bevy::prelude::*;
use bevy_seedling::firewheel::sample_resource::{SampleResource, SampleResourceInfo};

use super::{AudioBus, AudioBusVolumes, AudioMixGains, SILENCE_EPSILON};
use crate::audio::stream::StreamedWav;

/// Maximum resampled PCM frames analyzed per tap invocation (keeps runtime overhead bounded).
const MAX_TAP_FRAMES: usize = 4096;

/// Measured PCM output energy for a single mixing bus.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AudioBusEnergy {
    /// Maximum absolute sample amplitude observed on this bus (`0.0..`).
    pub peak: f32,
    /// Root-mean-square amplitude across all observed samples on this bus.
    pub rms: f32,
    /// Total PCM sample values mixed through this bus.
    pub samples: u64,
    /// Total playback events routed into this bus.
    pub events: u64,
    sum_squares: f64,
}

impl AudioBusEnergy {
    /// Returns `true` when non-silent PCM energy has reached this bus.
    #[must_use]
    pub fn is_audible(&self) -> bool {
        self.samples > 0 && self.rms > SILENCE_EPSILON && self.peak > SILENCE_EPSILON
    }

    fn accumulate(&mut self, stats: WavStats, gain: f32) {
        self.events += 1;
        if stats.samples == 0 {
            return;
        }
        let g = if gain.is_finite() && gain > 0.0 {
            gain
        } else {
            0.0
        };
        self.peak = self.peak.max(stats.peak * g);
        let g64 = f64::from(g);
        self.samples += stats.samples;
        self.sum_squares += stats.sum_squares * g64 * g64;
        self.rms = (self.sum_squares / self.samples as f64).sqrt() as f32;
    }
}

/// Unit-gain PCM statistics of the first [`MAX_TAP_FRAMES`] of a decoded WAV.
#[derive(Debug, Clone, Copy)]
struct WavStats {
    peak: f32,
    sum_squares: f64,
    samples: u64,
}

impl WavStats {
    /// Decodes and resamples PCM WAV bytes through [`StreamedWav`] at `out_rate`.
    fn decode(wav_bytes: Arc<[u8]>, out_rate: NonZeroU32) -> Option<Self> {
        let res = StreamedWav::new(wav_bytes, out_rate)?;
        let frames = (res.len_frames() as usize).min(MAX_TAP_FRAMES);
        if frames == 0 {
            return None;
        }
        let channels = res.num_channels().get().clamp(1, 2);
        let mut ch0 = vec![0.0f32; frames];
        let mut ch1 = vec![0.0f32; frames];
        let filled = if channels == 1 {
            res.fill_buffers(&mut [&mut ch0[..]], 0..frames, 0)
        } else {
            res.fill_buffers(&mut [&mut ch0[..], &mut ch1[..]], 0..frames, 0)
        };
        if filled == 0 {
            return None;
        }
        let mut peak = 0.0f32;
        let mut sum_squares = 0.0f64;
        let second: &[f32] = if channels == 2 { &ch1[..filled] } else { &[] };
        for &s in ch0[..filled].iter().chain(second) {
            let s = if s.is_finite() { s } else { 0.0 };
            peak = peak.max(s.abs());
            sum_squares += f64::from(s) * f64::from(s);
        }
        Some(Self {
            peak,
            sum_squares,
            samples: (filled * channels) as u64,
        })
    }
}

/// Diagnostic energy tap verifying non-silent PCM frames reach `Music`, `Effects`, `Voice`, `Ui`,
/// and `Master` buses through [`StreamedWav`], [`AudioBusVolumes`], and [`AudioMixGains`].
#[derive(Resource, Debug, Clone, Default)]
pub struct AudioBusEnergyTracker {
    pub master: AudioBusEnergy,
    pub effects: AudioBusEnergy,
    pub music: AudioBusEnergy,
    pub voice: AudioBusEnergy,
    pub ui: AudioBusEnergy,
    /// Decoded stats per WAV path at [`Self::stats_rate`] (`None` = undecodable).
    wav_stats: HashMap<String, Option<WavStats>>,
    stats_rate: u32,
}

impl AudioBusEnergyTracker {
    /// Computes the cascaded linear output gain for `bus` matching the live Firewheel graph.
    #[must_use]
    pub fn effective_bus_gain(
        bus: AudioBus,
        volumes: &AudioBusVolumes,
        gains: &AudioMixGains,
    ) -> f32 {
        let master = volumes.get(AudioBus::Master) * gains.master_factor();
        match bus {
            AudioBus::Master => master.clamp(0.0, 1.0),
            AudioBus::Music => {
                (master * volumes.get(AudioBus::Music) * gains.music_fade.clamp(0.0, 1.0))
                    .clamp(0.0, 1.0)
            }
            sub => (master * volumes.get(sub)).clamp(0.0, 1.0),
        }
    }

    /// Returns a copy of the measured energy statistics for `bus`.
    #[must_use]
    pub const fn energy(&self, bus: AudioBus) -> AudioBusEnergy {
        match bus {
            AudioBus::Master => self.master,
            AudioBus::Effects => self.effects,
            AudioBus::Music => self.music,
            AudioBus::Voice => self.voice,
            AudioBus::Ui => self.ui,
        }
    }

    /// Returns `true` when all four sub-buses (`Effects`, `Music`, `Voice`, `Ui`) and `Master`
    /// have received non-silent PCM frames.
    #[must_use]
    pub fn all_sub_buses_audible(&self) -> bool {
        self.master.is_audible()
            && self.effects.is_audible()
            && self.music.is_audible()
            && self.voice.is_audible()
            && self.ui.is_audible()
    }

    /// Resets all accumulated bus energy metrics.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Records the energy of the WAV at `path` on `bus` (and [`AudioBus::Master`]), decoding it
    /// through [`StreamedWav`] from `read_bytes` only the first time `path` is tapped at
    /// `out_rate`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn tap_cached_or_decode_wav<F>(
        &mut self,
        path: &str,
        bus: AudioBus,
        out_rate: NonZeroU32,
        source_gain: f32,
        volumes: &AudioBusVolumes,
        gains: &AudioMixGains,
        read_bytes: F,
    ) -> Option<AudioBusEnergy>
    where
        F: FnOnce() -> Option<Arc<[u8]>>,
    {
        if self.stats_rate != out_rate.get() {
            self.stats_rate = out_rate.get();
            self.wav_stats.clear();
        }
        let stats = match self.wav_stats.get(path) {
            Some(&cached) => cached?,
            None => {
                let computed = read_bytes().and_then(|bytes| WavStats::decode(bytes, out_rate));
                self.wav_stats.insert(path.to_owned(), computed);
                computed?
            }
        };
        let src = if source_gain.is_finite() {
            source_gain.clamp(0.0, 4.0)
        } else {
            0.0
        };
        let total_gain = src * Self::effective_bus_gain(bus, volumes, gains);
        let slot = match bus {
            AudioBus::Master => &mut self.master,
            AudioBus::Effects => &mut self.effects,
            AudioBus::Music => &mut self.music,
            AudioBus::Voice => &mut self.voice,
            AudioBus::Ui => &mut self.ui,
        };
        slot.accumulate(stats, total_gain);
        let measured = *slot;
        if bus != AudioBus::Master {
            self.master.accumulate(stats, total_gain);
        }
        Some(measured)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::stream::test_pcm_wav;

    #[test]
    fn audio_bus_energy_tracker_verifies_all_four_buses_and_respects_mute() {
        let samples: Vec<i16> = (0..441)
            .flat_map(|i| {
                let t = i as f32 / 22_050.0;
                let s = ((2.0 * std::f32::consts::PI * 440.0 * t).sin() * 0.5 * 32767.0) as i16;
                [s, s]
            })
            .collect();
        let wav: Arc<[u8]> = test_pcm_wav(2, 22_050, &samples).into();
        let vols = AudioBusVolumes::default();
        let out_rate = NonZeroU32::new(48_000).unwrap();
        let tap = |tracker: &mut AudioBusEnergyTracker, bus, gains: &AudioMixGains| {
            let read = || Some(Arc::clone(&wav));
            let path = "sound/sine.wav";
            tracker.tap_cached_or_decode_wav(path, bus, out_rate, 1.0, &vols, gains, read)
        };

        let gains = AudioMixGains::default();
        let mut tracker = AudioBusEnergyTracker::default();
        assert!(!tracker.all_sub_buses_audible());
        for bus in [
            AudioBus::Music,
            AudioBus::Effects,
            AudioBus::Voice,
            AudioBus::Ui,
        ] {
            let energy = tap(&mut tracker, bus, &gains).expect("valid sine wav should decode");
            assert!(
                energy.is_audible(),
                "bus {bus:?} should have non-zero energy"
            );
            assert!(energy.peak > 0.1 && energy.rms > 0.05);
        }
        assert!(tracker.all_sub_buses_audible());
        assert_eq!(tracker.energy(AudioBus::Master).events, 4);

        // Muting the master bus must result in zero PCM energy.
        let muted = AudioMixGains {
            muted: true,
            ..AudioMixGains::default()
        };
        let energy = tap(
            &mut AudioBusEnergyTracker::default(),
            AudioBus::Music,
            &muted,
        )
        .expect("valid sine wav should decode when muted");
        assert!(!energy.is_audible());
        assert_eq!(energy.peak, 0.0);
        assert_eq!(energy.rms, 0.0);
    }
}
