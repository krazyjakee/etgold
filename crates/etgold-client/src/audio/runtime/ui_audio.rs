//! Stock W:ET menu sound cues queued by UI widgets and flushed onto [`AudioBus::Ui`].

use std::sync::atomic::{AtomicBool, Ordering};

use bevy::prelude::*;
use bevy_egui::{EguiContext, egui};

use crate::audio::buses::AudioBus;
use crate::audio::playback::PlaySoundEvent;

/// Key in `egui::Context` temporary storage for UI sound cues queued by widget helpers.
const EGUI_PENDING_UI_AUDIO_KEY: &str = "etgold_pending_ui_audio";

/// Stock W:ET UI menu sound cues played on [`AudioBus::Ui`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UiAudioCue {
    /// Hover / focus tick (`sound/menu/filter.wav`).
    Hover,
    /// Button click / selection (`sound/menu/select.wav`).
    Select,
    /// Cancel / back / close action (`sound/menu/cancel.wav`).
    Cancel,
}

impl UiAudioCue {
    /// Relative linear gain for the hover tick (`sound/menu/filter.wav`).
    ///
    /// Stock `filter.wav` peaks near 0 dBFS (`~0.99`), so attenuating it keeps pointer
    /// hover ticks subtle compared to deliberate click/cancel cues.
    pub const HOVER_VOLUME: f32 = 0.25;

    /// Canonical stock W:ET VFS path for this UI sound cue.
    #[must_use]
    pub const fn sound_path(self) -> &'static str {
        match self {
            Self::Hover => "sound/menu/filter.wav",
            Self::Select => "sound/menu/select.wav",
            Self::Cancel => "sound/menu/cancel.wav",
        }
    }

    /// Relative linear gain on [`AudioBus::Ui`] for this cue.
    #[must_use]
    pub const fn volume(self) -> f32 {
        match self {
            Self::Hover => Self::HOVER_VOLUME,
            Self::Select | Self::Cancel => 1.0,
        }
    }
}

/// Queue of pending UI audio cues flushed into [`PlaySoundEvent`] on [`AudioBus::Ui`] each frame.
#[derive(Resource, Debug, Default, Clone)]
pub struct PendingUiAudio {
    cues: Vec<UiAudioCue>,
}

impl PendingUiAudio {
    /// Queues a UI sound cue to be played on the next audio flush.
    pub fn push(&mut self, cue: UiAudioCue) {
        self.cues.push(cue);
    }

    /// Drains all queued UI sound cues.
    pub fn drain(&mut self) -> std::vec::Drain<'_, UiAudioCue> {
        self.cues.drain(..)
    }

    /// Returns `true` if no UI sound cues are queued.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.cues.is_empty()
    }

    /// Number of queued UI sound cues.
    #[must_use]
    pub fn len(&self) -> usize {
        self.cues.len()
    }
}

/// Flag set by [`queue_egui_ui_audio`] so [`flush_pending_ui_audio`] skips locking/mutating
/// `EguiContext` data storage on frames where no egui widget queued a sound cue.
static EGUI_UI_AUDIO_QUEUED: AtomicBool = AtomicBool::new(false);

/// Queues a [`UiAudioCue`] inside an `egui::Context` so UI widgets in `ui/theme.rs` can play
/// authentic W:ET menu sounds without every caller injecting `MessageWriter<PlaySoundEvent>`.
pub fn queue_egui_ui_audio(ctx: &egui::Context, cue: UiAudioCue) {
    let key = egui::Id::new(EGUI_PENDING_UI_AUDIO_KEY);
    ctx.data_mut(|data| {
        data.get_temp_mut_or_default::<Vec<UiAudioCue>>(key)
            .push(cue);
    });
    EGUI_UI_AUDIO_QUEUED.store(true, Ordering::Release);
}

/// Drains all [`UiAudioCue`]s queued inside `ctx`.
#[must_use]
pub fn drain_egui_ui_audio(ctx: &egui::Context) -> Vec<UiAudioCue> {
    let key = egui::Id::new(EGUI_PENDING_UI_AUDIO_KEY);
    ctx.data_mut(|data| {
        let queue = data.get_temp_mut_or_default::<Vec<UiAudioCue>>(key);
        std::mem::take(queue)
    })
}

/// Flushes UI audio cues from [`PendingUiAudio`] and active `egui` contexts into
/// [`PlaySoundEvent`]s on [`AudioBus::Ui`], deduplicating identical cues within a single frame.
pub fn flush_pending_ui_audio(
    mut pending: ResMut<PendingUiAudio>,
    mut egui_contexts: Query<&mut EguiContext>,
    mut sounds: MessageWriter<PlaySoundEvent>,
) {
    if EGUI_UI_AUDIO_QUEUED.swap(false, Ordering::AcqRel) {
        for mut ctx in &mut egui_contexts {
            for cue in drain_egui_ui_audio(ctx.get_mut()) {
                pending.push(cue);
            }
        }
    }
    if pending.is_empty() {
        return;
    }
    let mut emitted = [false; 3];
    for cue in pending.drain() {
        let slot = match cue {
            UiAudioCue::Hover => 0,
            UiAudioCue::Select => 1,
            UiAudioCue::Cancel => 2,
        };
        if emitted[slot] {
            continue;
        }
        emitted[slot] = true;
        sounds.write(PlaySoundEvent::Global {
            path: cue.sound_path().to_owned(),
            volume: cue.volume(),
            bus: AudioBus::Ui,
        });
    }
}
