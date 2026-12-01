//! Background music player: applies [`MusicCommand`]s through the [`MusicState`] machine,
//! plays the main-menu loop, and drives the music / global fades.

use std::num::NonZeroU32;

use bevy::prelude::*;
use bevy_seedling::prelude::{AudioSample, SamplePlayer};

use super::energy_tap::tap_vfs_wav;
use crate::audio::buses::{AudioBus, AudioBusEnergyTracker, AudioBusVolumes, AudioMixGains};
use crate::audio::cache::AudioVfs;
use crate::audio::music::{MusicAction, MusicCommand, MusicState};
use crate::audio::playback::{
    ClearLoopingSoundsEvent, SampleStreamer, SoundLoader, despawn_sound, spawn_global_player,
};
use crate::cmd::LocalCommandEvent;
use crate::ui::UiScreen;

/// Stock W:ET main menu / server browser background music track
/// (`ui/global.menu`: `playlooped "sound/music/menu_server.wav"`).
pub const MENU_MUSIC_TRACK: &str = "sound/music/menu_server.wav";

/// Returns `true` when `screen` should play the main-menu background music loop.
#[must_use]
pub const fn is_menu_music_screen(screen: UiScreen) -> bool {
    matches!(screen, UiScreen::MainMenu | UiScreen::ServerBrowser)
}

/// Background track player.
#[derive(Resource, Debug, Default)]
pub struct MusicPlayer {
    /// State machine.
    pub state: MusicState,
    pub(super) entity: Option<Entity>,
    seen_alive: bool,
    cached: Option<(String, NonZeroU32, Handle<AudioSample>)>,
    pub(super) pending_play: Option<String>,
    menu_music_active: bool,
}

/// Applies music commands, manages main-menu background music, restarts loops / queued tracks,
/// and drives music fades.
#[allow(clippy::too_many_arguments)]
pub fn drive_music(
    mut commands: Commands,
    time: Res<Time<Real>>,
    screen: Option<Res<State<UiScreen>>>,
    mut music_cmds: MessageReader<MusicCommand>,
    mut local_cmds: MessageReader<LocalCommandEvent>,
    mut player: ResMut<MusicPlayer>,
    mut gains: ResMut<AudioMixGains>,
    volumes: Option<Res<AudioBusVolumes>>,
    mut tracker: Option<ResMut<AudioBusEnergyTracker>>,
    mut streamer: SampleStreamer<'_>,
    vfs: Option<Res<AudioVfs>>,
    mut loader: SoundLoader<'_>,
    players: Query<(), With<SamplePlayer>>,
    mut clear: MessageWriter<ClearLoopingSoundsEvent>,
) {
    let now = time.elapsed_secs_f64() * 1000.0;
    let mut cmds: Vec<MusicCommand> = Vec::new();
    if !music_cmds.is_empty() {
        cmds.extend(music_cmds.read().cloned());
    }
    if !local_cmds.is_empty() {
        for ev in local_cmds.read() {
            match ev.name().as_str() {
                // `music <intro> [loop]` (`S_Music_f`).
                "music" => cmds.push(MusicCommand::Start {
                    intro: ev.0.argv(1).to_owned(),
                    loop_track: if ev.0.argc() > 2 {
                        ev.0.argv(2).to_owned()
                    } else {
                        ev.0.argv(1).to_owned()
                    },
                    fade_in_ms: 0,
                }),
                "stopmusic" => cmds.push(MusicCommand::Stop { fade_out_ms: 0 }),
                _ => {}
            }
        }
    }

    let vfs_changed = vfs.as_ref().is_some_and(|v| v.is_changed());
    let rate = streamer.rate();
    let menu_transition = screen.as_deref().is_some_and(|s| {
        if is_menu_music_screen(*s.get()) {
            !player.menu_music_active && vfs.is_some() && rate.is_some()
        } else {
            player.menu_music_active
        }
    });
    let entity_changed = player.entity.is_some_and(|e| {
        let alive = players.contains(e);
        (!player.seen_alive && alive) || (player.seen_alive && !alive)
    });
    let pending_ready = rate.is_some() && player.pending_play.is_some();
    let music_fade = player.state.fade.value(now);
    let all_fade = player.state.all_fade.value(now);
    let fade_needs_update = (gains.music_fade - music_fade).abs() > 1e-4
        || (gains.all_fade - all_fade).abs() > 1e-4
        || (player.state.fade.faded_out(now) && player.state.current.is_some())
        || (player.state.all_fade.faded_out(now) && gains.all_fade > 1e-4);

    if cmds.is_empty()
        && !vfs_changed
        && !menu_transition
        && !entity_changed
        && !pending_ready
        && !fade_needs_update
    {
        return;
    }

    let mut actions = Vec::new();
    let p = &mut *player;
    if vfs_changed {
        p.cached = None;
        if p.menu_music_active && p.state.current.is_none() {
            p.menu_music_active = false;
        }
    }

    if let Some(screen) = screen.as_deref() {
        if is_menu_music_screen(*screen.get()) {
            if !p.menu_music_active && vfs.is_some() && rate.is_some() {
                p.menu_music_active = true;
                actions.extend(p.state.apply(
                    &MusicCommand::Start {
                        intro: MENU_MUSIC_TRACK.to_owned(),
                        loop_track: MENU_MUSIC_TRACK.to_owned(),
                        fade_in_ms: 0,
                    },
                    now,
                ));
            }
        } else if p.menu_music_active {
            p.menu_music_active = false;
            actions.extend(p.state.apply(&MusicCommand::Stop { fade_out_ms: 0 }, now));
        }
    }

    for cmd in &cmds {
        actions.extend(p.state.apply(cmd, now));
    }
    if let Some(e) = p.entity {
        if players.contains(e) {
            p.seen_alive = true;
        } else if p.seen_alive {
            p.entity = None;
            p.seen_alive = false;
            actions.extend(p.state.on_track_finished());
        }
    }
    actions.extend(p.state.tick(now));

    if actions.is_empty()
        && rate.is_some()
        && let Some(path) = p.pending_play.take()
    {
        actions.push(MusicAction::Play { path });
    }

    for action in actions {
        match action {
            MusicAction::Play { path } => {
                if let Some(e) = p.entity.take() {
                    despawn_sound(&mut commands, e);
                }
                p.seen_alive = false;
                let Some(rate) = rate else {
                    // Defer StreamedWav initialization until bevy_seedling inserts SampleRate.
                    p.pending_play = Some(path);
                    continue;
                };
                p.pending_play = None;
                let handle = match &p.cached {
                    Some((cached, cached_rate, h)) if *cached == path && *cached_rate == rate => {
                        Some(h.clone())
                    }
                    // PCM WAV is streamed; other formats go through the cache.
                    _ => streamer
                        .load(vfs.as_deref(), &path)
                        .or_else(|| loader.load(&path)),
                };
                let Some(handle) = handle else {
                    p.state.current = None;
                    continue;
                };
                if let Some(tracker) = tracker.as_deref_mut() {
                    let vols = volumes.as_deref().copied().unwrap_or_default();
                    tap_vfs_wav(
                        tracker,
                        vfs.as_deref(),
                        &path,
                        rate,
                        AudioBus::Music,
                        1.0,
                        &vols,
                        &gains,
                    );
                }
                p.cached = Some((path, rate, handle.clone()));
                p.entity = Some(spawn_global_player(
                    &mut commands,
                    handle,
                    1.0,
                    AudioBus::Music,
                    false,
                ));
            }
            MusicAction::Stop => {
                p.pending_play = None;
                if let Some(e) = p.entity.take() {
                    despawn_sound(&mut commands, e);
                }
                p.seen_alive = false;
            }
            MusicAction::StopAll => {
                clear.write(ClearLoopingSoundsEvent);
            }
        }
    }

    let music_fade = p.state.fade.value(now);
    let all_fade = p.state.all_fade.value(now);
    if (gains.music_fade - music_fade).abs() > 1e-4 || (gains.all_fade - all_fade).abs() > 1e-4 {
        gains.music_fade = music_fade;
        gains.all_fade = all_fade;
    }
}
