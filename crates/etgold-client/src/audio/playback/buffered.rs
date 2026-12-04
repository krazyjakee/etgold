//! Buffered global sound scripts (`CG_AddBufferedSoundScript` / `CG_UpdateBufferedSoundScripts`).

use std::collections::VecDeque;

use bevy::prelude::*;
use bevy_seedling::prelude::SamplePriority;

use super::{
    ChannelRequest, ChannelSounds, SoundLoader, bus_for, resolve_sound, start_channel_sound,
};
use crate::audio::buses::AudioBus;
use crate::audio::channels::{LOCAL_SOUND_ENTITY, SOUND_RANGE_DEFAULT, SoundFlags};
use crate::audio::scripts::{AudioRng, SoundScripts};

/// `MAX_BUFFERED_SOUNDSCRIPTS`.
pub const MAX_BUFFERED_SOUND_SCRIPTS: usize = 16;

/// Length assumed for a buffered script sound whose duration cannot be read (non-PCM files).
pub const BUFFERED_SOUND_FALLBACK_MS: f64 = 2000.0;

/// Global sound scripts (HQ / objective announcements of `EV_GLOBAL_SOUND`, `vschat`) play one
/// after another, each once the previous one's length has elapsed, instead of talking over each
/// other.
#[derive(Resource, Debug, Default, Clone)]
pub struct BufferedSoundScripts {
    queue: VecDeque<String>,
    /// End time of the sound playing at the queue front (`bufferedSoundScriptEndTime`).
    until_ms: Option<f64>,
}

impl BufferedSoundScripts {
    /// Queues a script name; dropped when [`MAX_BUFFERED_SOUND_SCRIPTS`] are already queued.
    pub fn push(&mut self, name: &str) -> bool {
        if self.queue.len() >= MAX_BUFFERED_SOUND_SCRIPTS {
            return false;
        }
        self.queue.push_back(name.to_owned());
        true
    }

    /// The script to start now: the queue front when nothing plays yet, or the next one once
    /// the playing sound ended (`cg.time > bufferedSoundScriptEndTime`). Call
    /// [`Self::started`] after starting it.
    pub fn poll(&mut self, now_ms: f64) -> Option<String> {
        if let Some(until) = self.until_ms {
            if now_ms <= until {
                return None;
            }
            self.queue.pop_front();
            self.until_ms = None;
        }
        self.queue.front().cloned()
    }

    /// Records that the front script started at `now_ms` and lasts `length_ms`.
    pub fn started(&mut self, now_ms: f64, length_ms: f64) {
        self.until_ms = Some(now_ms + length_ms.max(0.0));
    }

    /// Queued scripts, including the playing one.
    #[must_use]
    pub fn len(&self) -> usize {
        self.queue.len()
    }

    /// Whether nothing is queued.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// Drops every queued script (`cg.numbufferedSoundScripts = 0` on map restart).
    pub fn clear(&mut self) {
        self.queue.clear();
        self.until_ms = None;
    }
}

/// `CG_UpdateBufferedSoundScripts`: starts the next buffered global sound script once the
/// previous one finished (`CG_SoundPickOldestRandomSound(sound, NULL, -1)`: unpositioned, on the
/// script's channel).
#[allow(clippy::too_many_arguments)]
pub fn play_buffered_sound_scripts(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut buffered: ResMut<BufferedSoundScripts>,
    mut channels: ResMut<ChannelSounds>,
    mut loader: SoundLoader<'_>,
    scripts: Res<SoundScripts>,
    mut rng: ResMut<AudioRng>,
    mut frame: Local<u64>,
) {
    *frame += 1;
    if buffered.is_empty() {
        return;
    }
    let now = time.elapsed_secs_f64() * 1000.0;
    let Some(name) = buffered.poll(now) else {
        return;
    };
    let r = resolve_sound(&scripts, &name, rng.next_u32());
    let channel = r.channel.unwrap_or_default();
    let (handle, streamed_duration_ms) = r
        .streaming
        .then(|| loader.load_streamed_with_duration(&r.file))
        .flatten()
        .map_or((None, None), |(h, dur)| (Some(h), dur));
    let played = start_channel_sound(
        &mut commands,
        &mut channels.0,
        &mut loader,
        ChannelRequest {
            entity_num: LOCAL_SOUND_ENTITY,
            channel,
            flags: SoundFlags::NONE,
            file: &r.file,
            origin: None,
            volume: 1.0,
            range: SOUND_RANGE_DEFAULT,
            bus: bus_for(channel, &r.file, AudioBus::Effects),
            looping: false,
            frame: *frame,
            handle,
            listener_reverb: false,
            priority: SamplePriority::default(),
        },
    );
    let length = match (played, streamed_duration_ms) {
        (None, _) => 0.0,
        (Some(_), Some(dur)) => {
            loader.insert_duration_ms(&r.file, dur);
            dur
        }
        (Some(_), None) => loader
            .duration_ms(&r.file)
            .unwrap_or(BUFFERED_SOUND_FALLBACK_MS),
    };
    buffered.started(now, length);
}
