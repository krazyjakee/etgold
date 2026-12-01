//! Bevy systems driving sound scripts, map speakers, voice chats, music and the announcer.

use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use bevy_egui::{EguiContext, egui};
use bevy_seedling::context::SampleRate;
use bevy_seedling::prelude::{AudioSample, SamplePlayer, SpatialListener3D};
use etgold_cgame::{Team, VoiceChatMode};

use crate::audio::announcer::{AnnouncerCue, AnnouncerEvent, AnnouncerInput, AnnouncerState};
use crate::audio::buses::{AudioBus, AudioBusEnergyTracker, AudioBusVolumes, AudioMixGains};
use crate::audio::cache::{AudioVfs, SoundCache, normalize_sound_path};
use crate::audio::channels::{LOCAL_SOUND_ENTITY, SOUND_RANGE_DEFAULT, SoundChannel, SoundFlags};
use crate::audio::et_pos_to_bevy;
use crate::audio::music::{MusicAction, MusicCommand, MusicState};
use crate::audio::playback::{
    BufferedSoundScripts, ChannelRequest, ChannelSounds, ClearLoopingSoundsEvent,
    LoopingEntitySounds, PlaySoundEvent, SoundLoader, despawn_sound, resolve_sound,
    resolve_vsay_sound_path, spawn_ambient_spatial_player, spawn_global_player,
    spawn_spatial_player, start_channel_sound,
};
use crate::audio::scripts::{AudioRng, SoundScripts};
use crate::audio::settings::voice_cvars;
use crate::audio::speakers::{
    ScriptSpeakerCommand, ScriptSpeakers, SpeakerCue, SpeakerListener, SpeakerScriptLoad,
    parse_speaker_script,
};
use crate::audio::stream::StreamedWav;
use crate::audio::voice::{
    VOICE_POSITIONAL_RANGE, VoiceChatEvent, VoiceChatLists, VoiceSpriteTimers,
    positional_voice_origin, resolve_voice_chat, say_player_class_id,
};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::cmd::LocalCommandEvent;
use crate::input::ConsoleCommandEvent;
use crate::render::{LoadMapRequest, LoadedMapAssets};
use crate::ui::console::ConsolePrintEvent;
use crate::ui::{ChatChannel, ChatEntry, CvarStore, HudViewModel, UiScreen};

/// Fallback output rate used by [`AudioEnergyTap`] when `SampleRate` is absent (headless tests).
const DEFAULT_TAP_SAMPLE_RATE: NonZeroU32 = NonZeroU32::new(48_000).unwrap();

/// Optional diagnostic energy-tap resources bundled into a single [`SystemParam`].
#[derive(SystemParam)]
pub struct AudioEnergyTap<'w> {
    vfs: Option<Res<'w, AudioVfs>>,
    sample_rate: Option<Res<'w, SampleRate>>,
    volumes: Option<Res<'w, AudioBusVolumes>>,
    gains: Option<Res<'w, AudioMixGains>>,
    tracker: Option<ResMut<'w, AudioBusEnergyTracker>>,
}

impl AudioEnergyTap<'_> {
    /// Decodes `path` from VFS via [`StreamedWav`] and records output energy on `bus`.
    pub fn tap_sound(&mut self, bus: AudioBus, path: &str, source_gain: f32) {
        let Some(tracker) = self.tracker.as_deref_mut() else {
            return;
        };
        let rate = self
            .sample_rate
            .as_deref()
            .map_or(DEFAULT_TAP_SAMPLE_RATE, SampleRate::get);
        let volumes = self.volumes.as_deref().copied().unwrap_or_default();
        let gains = self.gains.as_deref().copied().unwrap_or_default();
        tap_vfs_wav(
            tracker,
            self.vfs.as_deref(),
            path,
            rate,
            bus,
            source_gain,
            &volumes,
            &gains,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn tap_vfs_wav(
    tracker: &mut AudioBusEnergyTracker,
    vfs: Option<&AudioVfs>,
    path: &str,
    out_rate: NonZeroU32,
    bus: AudioBus,
    source_gain: f32,
    volumes: &AudioBusVolumes,
    gains: &AudioMixGains,
) {
    let Some(vfs) = vfs else {
        return;
    };
    let norm = normalize_sound_path(path);
    if norm.is_empty() {
        return;
    }
    let wav = if norm.ends_with(".wav") {
        norm
    } else if crate::audio::scripts::has_sound_extension(&norm) {
        return;
    } else {
        format!("{norm}.wav")
    };
    let base_only = crate::audio::cache::is_menu_sound_path(&wav);
    tracker.tap_cached_or_decode_wav(&wav, bus, out_rate, source_gain, volumes, gains, || {
        let bytes = if base_only {
            vfs.0.read_base_bytes(&wav)
        } else {
            vfs.0.read_bytes(&wav)
        };
        bytes.ok().map(Arc::from)
    });
}

/// Observes [`PlaySoundEvent`] messages and records real decoded PCM bus energy into
/// [`AudioBusEnergyTracker`] across `Effects`, `Voice`, `Ui`, and `Music` buses.
pub fn track_play_sound_bus_energy(
    mut events: MessageReader<PlaySoundEvent>,
    scripts: Res<SoundScripts>,
    voices: Res<VoiceChatLists>,
    loops: Option<Res<LoopingEntitySounds>>,
    mut tap: AudioEnergyTap<'_>,
) {
    if events.is_empty() {
        return;
    }
    for ev in events.read() {
        match ev {
            PlaySoundEvent::Global { path, volume, bus } => {
                if crate::audio::cache::is_menu_sound_path(path) {
                    tap.tap_sound(*bus, path, *volume);
                } else {
                    let resolved = resolve_sound(&scripts, path, 0);
                    tap.tap_sound(*bus, &resolved.file, *volume);
                }
            }
            PlaySoundEvent::Spatial {
                path, volume, bus, ..
            } => {
                let resolved = resolve_sound(&scripts, path, 0);
                tap.tap_sound(*bus, &resolved.file, *volume);
            }
            PlaySoundEvent::Entity {
                path, volume, bus, ..
            } => {
                let resolved = resolve_sound(&scripts, path, 0);
                tap.tap_sound(*bus, &resolved.file, *volume);
            }
            PlaySoundEvent::LoopingEntity {
                entity_num,
                path,
                volume,
                active: true,
                ..
            } => {
                let norm = normalize_sound_path(path);
                if loops
                    .as_deref()
                    .and_then(|l| l.get_sound(*entity_num, &norm))
                    .is_some()
                {
                    continue;
                }
                let resolved = resolve_sound(&scripts, &norm, 0);
                tap.tap_sound(AudioBus::Effects, &resolved.file, *volume);
            }
            PlaySoundEvent::Vsay { voice_id, .. } => {
                let path = voices
                    .allies
                    .lookup(voice_id, 0.0, -1)
                    .map(|v| v.sound.clone())
                    .unwrap_or_else(|| resolve_vsay_sound_path(voice_id));
                tap.tap_sound(AudioBus::Voice, &path, 1.0);
            }
            PlaySoundEvent::LoopingEntity { active: false, .. }
            | PlaySoundEvent::StopEntity { .. } => {}
        }
    }
}

/// Seconds a voice chat line stays in the HUD chat.
const VOICE_CHAT_TTL_SECS: f32 = 10.0;

/// Stock W:ET main menu / server browser background music track
/// (`ui/global.menu`: `playlooped "sound/music/menu_server.wav"`).
pub const MENU_MUSIC_TRACK: &str = "sound/music/menu_server.wav";

/// Key in `egui::Context` temporary storage for UI sound cues queued by widget helpers.
const EGUI_PENDING_UI_AUDIO_KEY: &str = "etgold_pending_ui_audio";

/// Returns `true` when `screen` should play the main-menu background music loop.
#[must_use]
pub const fn is_menu_music_screen(screen: UiScreen) -> bool {
    matches!(screen, UiScreen::MainMenu | UiScreen::ServerBrowser)
}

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

/// Clears [`SoundCache`] whenever [`AudioVfs`] is mounted or remounted so sounds requested before
/// VFS initialization or `.pk3` downloads are never permanently tombstoned.
pub fn clear_sound_cache_on_vfs_change(vfs: Option<Res<AudioVfs>>, mut cache: ResMut<SoundCache>) {
    if let Some(vfs) = vfs
        && vfs.is_changed()
    {
        cache.clear();
    }
}

/// Bare map name (`maps/Oasis.bsp` -> `oasis`).
#[must_use]
pub fn bare_map_name(name: &str) -> String {
    let lower = normalize_sound_path(name);
    let base = lower.rsplit('/').next().unwrap_or(&lower);
    base.strip_suffix(".bsp").unwrap_or(base).to_owned()
}

/// Loads the team `.voice` lists whenever the VFS is (re)mounted.
pub fn load_voice_lists(vfs: Option<Res<AudioVfs>>, mut lists: ResMut<VoiceChatLists>) {
    if let Some(vfs) = vfs
        && vfs.is_changed()
    {
        lists.load(&vfs.0);
    }
}

/// Map load: `.sounds` scripts and `.sps` speakers (`CG_SoundInit`, `BG_LoadSpeakerScript`).
#[allow(clippy::too_many_arguments)]
pub fn load_map_audio_scripts(
    mut commands: Commands,
    mut map_requests: MessageReader<LoadMapRequest>,
    mut speaker_loads: MessageReader<SpeakerScriptLoad>,
    vfs: Option<Res<AudioVfs>>,
    mut scripts: ResMut<SoundScripts>,
    mut speakers: ResMut<ScriptSpeakers>,
) {
    let mut map = None;
    for req in map_requests.read() {
        map = Some(bare_map_name(&req.map_name));
    }
    for req in speaker_loads.read() {
        map = Some(bare_map_name(&req.map));
    }
    let Some(map) = map else { return };
    speakers.clear(&mut commands);
    let Some(vfs) = vfs else { return };
    scripts.load_for_map(&vfs.0, &map);
    let path = format!("sound/maps/{map}.sps");
    match vfs.0.read_string(&path) {
        Ok(text) => match parse_speaker_script(&text) {
            Ok(defs) => {
                speakers.load(defs);
                tracing::info!(
                    %path,
                    speakers = speakers.speakers.len(),
                    ambient_emitters = speakers.initial_ambient_count(),
                    "speaker script loaded"
                );
            }
            Err(err) => tracing::warn!(%path, %err, "invalid speaker script"),
        },
        Err(_) => tracing::debug!(%path, "no speaker script for map"),
    }
}

/// `CG_RegisterWeapon`: feeds the mounted `weapons/*.weap` scripts' sounds (`flashSound`
/// variants, `flashEchoSound`, `lastShotSound`, `reloadFastSound`, ...) to the cgame when the
/// VFS changes or a map loads (#291).
pub fn load_weapon_scripts(
    mut map_requests: MessageReader<LoadMapRequest>,
    vfs: Option<Res<AudioVfs>>,
    mut session: ResMut<ClientGameSession>,
    mut loaded_for: Local<Option<usize>>,
) {
    let map_loaded = map_requests.read().count() > 0;
    let Some(vfs) = vfs else {
        *loaded_for = None;
        return;
    };
    let key = Arc::as_ptr(&vfs.0) as usize;
    if !map_loaded && *loaded_for == Some(key) {
        return;
    }
    *loaded_for = Some(key);
    let count = session
        .cgame
        .load_weapon_scripts(|path| vfs.0.read_string(path).ok());
    tracing::debug!(count, "weapon scripts loaded");
}

/// `CG_AddScriptSpeakers`: spawns / stops looping emitters and fires timed one-shots, culling
/// positional speakers by listener distance, BSP PVS (`broadcast "no"`), and voice budget.
#[allow(clippy::too_many_arguments)]
pub fn tick_script_speakers(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut triggers: MessageReader<ScriptSpeakerCommand>,
    mut speakers: ResMut<ScriptSpeakers>,
    mut loader: SoundLoader<'_>,
    mut rng: ResMut<AudioRng>,
    players: Query<(), With<SamplePlayer>>,
    listeners: Query<&GlobalTransform, With<SpatialListener3D>>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    mut tap: AudioEnergyTap<'_>,
) {
    if triggers.is_empty() && speakers.speakers.is_empty() {
        return;
    }
    for t in triggers.read() {
        speakers.command(*t);
    }
    if speakers.speakers.is_empty() {
        return;
    }
    // Emitters whose sample failed to load or was cleared are respawned on demand.
    for s in &mut speakers.speakers {
        if s.emitter.is_some_and(|e| !players.contains(e)) {
            s.emitter = None;
        }
    }
    let bsp = loaded_map.as_deref().and_then(|m| m.bsp.as_deref());
    let listener = listeners.iter().next().map(|tf| {
        let p = tf.translation();
        let origin_et = glam::Vec3::new(p.x, -p.z, p.y);
        SpeakerListener::new(origin_et, bsp)
    });
    let now_ms = time.elapsed_secs_f64() * 1000.0;
    for cue in speakers.tick_for_listener(now_ms, listener, || rng.crandom()) {
        let (SpeakerCue::StartLoop(i) | SpeakerCue::StopLoop(i) | SpeakerCue::PlayOnce(i)) = cue;
        let def = speakers.speakers[i].def.clone();
        match cue {
            SpeakerCue::StopLoop(_) => {
                if let Some(e) = speakers.speakers[i].emitter.take() {
                    despawn_sound(&mut commands, e);
                }
            }
            SpeakerCue::StartLoop(_) | SpeakerCue::PlayOnce(_) => {
                let looping = matches!(cue, SpeakerCue::StartLoop(_));
                let Some(handle) = loader.load(&def.noise) else {
                    // Missing sound: deactivate so it is not retried every frame.
                    speakers.speakers[i].active = false;
                    continue;
                };
                tap.tap_sound(AudioBus::Effects, &def.noise, def.gain());
                let range = def.playback_range();
                let entity = if def.is_global() {
                    spawn_global_player(
                        &mut commands,
                        handle,
                        def.gain(),
                        AudioBus::Effects,
                        looping,
                    )
                } else if looping {
                    spawn_ambient_spatial_player(
                        &mut commands,
                        handle,
                        et_pos_to_bevy(def.origin),
                        def.gain(),
                        range,
                    )
                } else {
                    spawn_spatial_player(
                        &mut commands,
                        handle,
                        et_pos_to_bevy(def.origin),
                        def.gain(),
                        range,
                        AudioBus::Effects,
                        false,
                    )
                };
                if looping {
                    speakers.speakers[i].emitter = Some(entity);
                }
            }
        }
    }
}

/// Received voice chats: team `.voice` sound, chat text, and voice sprite timer. Voice chats
/// from a nearby visible sender come from their body ([`positional_voice_origin`]), others
/// play at once (`CG_AddBufferedVoiceChat` overwrites its one-slot buffer and calls
/// `CG_PlayVoiceChat`: `trap_S_StartLocalSound(snd, CHAN_VOICE)`); HQ `vschat` scripts are
/// buffered (`CG_SoundPlaySoundScript(wav, NULL, -1, qtrue)`, see [`BufferedSoundScripts`]).
#[allow(clippy::too_many_arguments)]
pub fn handle_voice_chats(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut events: MessageReader<VoiceChatEvent>,
    lists: Res<VoiceChatLists>,
    cvars: Res<CvarStore>,
    mut channels: ResMut<ChannelSounds>,
    mut buffered: ResMut<BufferedSoundScripts>,
    mut loader: SoundLoader<'_>,
    mut sprites: ResMut<VoiceSpriteTimers>,
    mut hud: ResMut<HudViewModel>,
    mut console: MessageWriter<ConsolePrintEvent>,
    mut tap: AudioEnergyTap<'_>,
    mut frame: Local<u64>,
) {
    *frame += 1;
    if events.is_empty() {
        return;
    }
    let cv = voice_cvars(&cvars.0);
    for ev in events.read() {
        // HQ messages (`vschat`) are `.sounds` script names; their text comes from the cgame.
        let sound = if ev.chat.mode == VoiceChatMode::Hq {
            if cv.voice_chats {
                buffered.push(&ev.chat.voice_id);
            }
            continue;
        } else {
            let Some(out) = resolve_voice_chat(ev, &lists, cv) else {
                continue;
            };
            if let Some(ms) = out.sprite_ms {
                sprites.until_secs.insert(
                    ev.chat.client_num,
                    time.elapsed_secs_f64() + f64::from(ms) / 1000.0,
                );
            }
            if let Some(line) = out.text {
                console.write(ConsolePrintEvent(format!("[skipnotify]{line}")));
                hud.chat_log.push(ChatEntry {
                    channel: match ev.chat.mode {
                        VoiceChatMode::Team => ChatChannel::Team,
                        VoiceChatMode::Fireteam => ChatChannel::Fireteam,
                        _ => ChatChannel::Global,
                    },
                    sender: String::new(),
                    message: line,
                    ttl_secs: VOICE_CHAT_TTL_SECS,
                });
            }
            out.sound
        };
        // `trap_S_StartLocalSound(snd, CHAN_VOICE)`: unpositioned on the listener's voice slot;
        // a different line overlaps the playing one, the same line restarts it (`SND_NORMAL`).
        // A nearby visible sender instead speaks from their body (`cg_voiceChatsPositional`),
        // on their own voice slot so the sound follows them.
        if let Some(sound) = sound {
            tap.tap_sound(AudioBus::Voice, &sound, 1.0);
            let origin = positional_voice_origin(ev, cv);
            let (entity_num, range) = match origin {
                Some(_) => (ev.chat.client_num, VOICE_POSITIONAL_RANGE),
                None => (LOCAL_SOUND_ENTITY, SOUND_RANGE_DEFAULT),
            };
            start_channel_sound(
                &mut commands,
                &mut channels.0,
                &mut loader,
                ChannelRequest {
                    entity_num,
                    channel: SoundChannel::Voice,
                    flags: SoundFlags::NONE,
                    file: &sound,
                    origin,
                    volume: 1.0,
                    range,
                    bus: AudioBus::Voice,
                    looping: false,
                    frame: *frame,
                    handle: None,
                    listener_reverb: false,
                },
            );
        }
    }
}

/// Background track player.
#[derive(Resource, Debug, Default)]
pub struct MusicPlayer {
    /// State machine.
    pub state: MusicState,
    entity: Option<Entity>,
    seen_alive: bool,
    cached: Option<(String, NonZeroU32, Handle<AudioSample>)>,
    pending_play: Option<String>,
    menu_music_active: bool,
}

/// Wraps PCM WAV bytes in a [`StreamedWav`] resampled to `out_rate` and builds an [`AudioSample`]
/// advertising that exact output sample rate so Firewheel plays at native pitch/tempo.
#[must_use]
pub(crate) fn build_streamed_music_sample(
    bytes: Arc<[u8]>,
    out_rate: NonZeroU32,
) -> Option<AudioSample> {
    let res = StreamedWav::new(bytes, out_rate)?;
    Some(AudioSample::new(res, out_rate))
}

/// Loads a music track: PCM WAV is streamed ([`StreamedWav`]); other formats use the cache.
fn load_music_track(
    path: &str,
    vfs: Option<&AudioVfs>,
    assets: &mut Assets<AudioSample>,
    rate: NonZeroU32,
    loader: &mut SoundLoader<'_>,
) -> Option<Handle<AudioSample>> {
    let path = normalize_sound_path(path);
    let base_only = crate::audio::cache::is_menu_sound_path(&path);
    if let Some(vfs) = vfs {
        let wav = if path.ends_with(".wav") {
            path.clone()
        } else if crate::audio::scripts::has_sound_extension(&path) {
            String::new()
        } else {
            format!("{path}.wav")
        };
        if !wav.is_empty() {
            let bytes = if base_only {
                vfs.0.read_base_bytes(&wav)
            } else {
                vfs.0.read_bytes(&wav)
            };
            if let Ok(bytes) = bytes
                && let Some(sample) = build_streamed_music_sample(Arc::from(bytes), rate)
            {
                return Some(assets.add(sample));
            }
        }
    }
    loader.load(&path)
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
    mut assets: Option<ResMut<Assets<AudioSample>>>,
    sample_rate: Option<Res<SampleRate>>,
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
    let rate = sample_rate.as_deref().map(SampleRate::get);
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
                    _ => assets.as_deref_mut().and_then(|assets| {
                        load_music_track(&path, vfs.as_deref(), assets, rate, &mut loader)
                    }),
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

/// Feeds the announcer from the live cgame state.
pub fn run_announcer(
    frame: Option<Res<LiveFrame>>,
    session: Option<Res<ClientGameSession>>,
    cvars: Res<CvarStore>,
    mut state: ResMut<AnnouncerState>,
    mut out: MessageWriter<AnnouncerEvent>,
    mut was_connected: Local<bool>,
) {
    let (Some(frame), Some(session)) = (frame, session) else {
        return;
    };
    if !session.is_connected() {
        if *was_connected {
            *was_connected = false;
            state.reset();
        }
        return;
    }
    *was_connected = true;
    if !frame.active {
        return;
    }
    let st = &session.cgame.state;
    let mi = &st.match_info;
    let team = st
        .players
        .get(&frame.local_client_num)
        .map_or(Team::Spectator, |p| p.team);
    let (interval, offset) = if team == Team::Axis {
        (mi.axis_reinforce_interval_ms, mi.axis_reinforce_offset_ms)
    } else {
        (
            mi.allies_reinforce_interval_ms,
            mi.allies_reinforce_offset_ms,
        )
    };
    let reg = &cvars.0;
    let input = AnnouncerInput {
        game_state: mi.game_state,
        warmup_end_ms: mi.warmup_end_time_ms,
        cg_time_ms: frame.cg_time_ms,
        local_team: team,
        level_start_ms: mi.level_start_time_ms,
        reinforce_interval_ms: interval,
        reinforce_offset_ms: offset,
        announcer: reg.get_bool("cg_announcer").unwrap_or(true),
        warning_audio: reg.get_bool("cg_reinforceWarningAudio").unwrap_or(false),
        warning_time_s: reg.get_i32("cg_reinforceWarningTime").unwrap_or(0),
    };
    for cue in state.step(&input) {
        out.write(AnnouncerEvent(cue));
    }
}

/// Plays announcer cues locally (`CHAN_ANNOUNCER` / `CHAN_LOCAL_SOUND`).
pub fn play_announcer_events(
    mut events: MessageReader<AnnouncerEvent>,
    mut sounds: MessageWriter<PlaySoundEvent>,
) {
    for AnnouncerEvent(cue) in events.read() {
        let (channel, bus) = match cue {
            AnnouncerCue::ReinforceWarning => (SoundChannel::LocalSound, AudioBus::Effects),
            _ => (SoundChannel::Announcer, AudioBus::Voice),
        };
        sounds.write(PlaySoundEvent::Entity {
            entity_num: LOCAL_SOUND_ENTITY,
            channel,
            flags: SoundFlags::NONE,
            path: cue.sound().to_owned(),
            origin: None,
            volume: 1.0,
            range: SOUND_RANGE_DEFAULT,
            bus,
        });
    }
}

/// `wm_sayPlayerClass` / `wm_ftsayPlayerClass` (`CG_SayPlayerClass_f`).
pub fn handle_say_player_class(
    mut local_cmds: MessageReader<LocalCommandEvent>,
    session: Option<Res<ClientGameSession>>,
    mut console: MessageWriter<ConsolePrintEvent>,
    mut out: MessageWriter<ConsoleCommandEvent>,
) {
    for ev in local_cmds.read() {
        let verb = match ev.name().as_str() {
            "wm_sayplayerclass" => "VoiceTeamChat",
            "wm_ftsayplayerclass" => "VoiceFireTeamChat",
            _ => continue,
        };
        let player = session.as_deref().and_then(|s| {
            let st = &s.cgame.state;
            st.players.get(&st.local_client_num)
        });
        match player {
            Some(p) if matches!(p.team, Team::Axis | Team::Allies) => {
                out.write(ConsoleCommandEvent(format!(
                    "{verb} {}",
                    say_player_class_id(p.class)
                )));
            }
            _ => {
                console.write(ConsolePrintEvent(
                    "Can't team voice chat as a spectator.".to_owned(),
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use etgold_vfs::{Vfs, VfsConfig};

    fn test_pcm_wav(channels: u16, rate: u32, samples: &[i16]) -> Vec<u8> {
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

    fn temp_vfs_dir(label: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "etgold-audio-runtime-{label}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn map_names_are_bare() {
        assert_eq!(bare_map_name("maps/Oasis.bsp"), "oasis");
        assert_eq!(bare_map_name("goldrush"), "goldrush");
    }

    #[test]
    fn streamed_wav_audio_sample_matches_output_sample_rate() {
        let wav_bytes = test_pcm_wav(1, 22_050, &[0i16; 441]);
        for raw_rate in [44_100u32, 48_000u32] {
            let out_rate = NonZeroU32::new(raw_rate).unwrap();
            let sample = build_streamed_music_sample(Arc::from(wav_bytes.clone()), out_rate)
                .expect("valid PCM WAV should construct streamed AudioSample");
            let resource = sample.get();
            assert_eq!(
                resource.sample_rate(),
                Some(out_rate),
                "StreamedWav must report resampled output rate"
            );
            assert_eq!(
                sample.original_sample_rate(),
                out_rate,
                "AudioSample must report StreamedWav output rate to avoid double resampling"
            );
            assert_eq!(resource.len_frames(), 441 * u64::from(raw_rate) / 22_050);
        }
    }

    #[test]
    fn sound_cache_clears_automatically_when_audio_vfs_changes() {
        let root = temp_vfs_dir("cache-reset");
        let base = root.join("base");
        let home = root.join("home");
        std::fs::create_dir_all(base.join("etmain")).unwrap();
        std::fs::create_dir_all(home.join("etmain")).unwrap();

        let mut app = App::new();
        app.init_resource::<SoundCache>()
            .add_systems(Update, clear_sound_cache_on_vfs_change);

        // Sound requested before VFS mount is tombstoned.
        assert!(
            app.world_mut()
                .resource_mut::<SoundCache>()
                .load_or_get("sound/menu/select.wav", None, None, None)
                .is_none()
        );
        assert!(
            app.world()
                .resource::<SoundCache>()
                .is_missing("sound/menu/select.wav")
        );
        app.update();
        assert_eq!(app.world().resource::<SoundCache>().missing_count(), 1);

        // Mounting AudioVfs triggers is_changed() and clears tombstones.
        let vfs1 = Arc::new(Vfs::mount(VfsConfig::new(&base, &home, "etmain")).unwrap());
        app.insert_resource(AudioVfs::new(vfs1));
        app.update();
        assert_eq!(app.world().resource::<SoundCache>().missing_count(), 0);
        assert!(
            !app.world()
                .resource::<SoundCache>()
                .is_missing("sound/menu/select.wav")
        );

        // Unchanged AudioVfs preserves tombstones across frames.
        assert!(
            app.world_mut()
                .resource_mut::<SoundCache>()
                .load_or_get("sound/custom/downloaded.wav", None, None, None)
                .is_none()
        );
        app.update();
        assert_eq!(app.world().resource::<SoundCache>().missing_count(), 1);

        // Remounting AudioVfs clears tombstones again.
        let vfs2 = Arc::new(Vfs::mount(VfsConfig::new(&base, &home, "etmain")).unwrap());
        app.insert_resource(AudioVfs::new(vfs2));
        app.update();
        assert_eq!(app.world().resource::<SoundCache>().missing_count(), 0);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn drive_music_waits_for_sample_rate_and_tracks_menu_screen_lifecycle() {
        let root = temp_vfs_dir("menu-music");
        let base = root.join("base");
        let home = root.join("home");
        std::fs::create_dir_all(base.join("etmain/sound/music")).unwrap();
        std::fs::create_dir_all(home.join("etmain")).unwrap();
        std::fs::write(
            base.join("etmain/sound/music/menu_server.wav"),
            test_pcm_wav(2, 22_050, &[0i16; 2 * 220]),
        )
        .unwrap();
        let vfs = Arc::new(Vfs::mount(VfsConfig::new(&base, &home, "etmain")).unwrap());

        let mut app = App::new();
        app.add_plugins(bevy::state::app::StatesPlugin)
            .init_state::<UiScreen>()
            .init_resource::<Time<Real>>()
            .init_resource::<Assets<AudioSample>>()
            .init_resource::<SoundCache>()
            .init_resource::<AudioMixGains>()
            .init_resource::<MusicPlayer>()
            .insert_resource(AudioVfs::new(vfs))
            .add_message::<MusicCommand>()
            .add_message::<LocalCommandEvent>()
            .add_message::<ClearLoopingSoundsEvent>()
            .add_systems(Update, drive_music);

        // Before SampleRate exists: menu music must wait rather than fall back to 48_000 Hz.
        app.update();
        assert!(app.world().resource::<MusicPlayer>().entity.is_none());
        assert!(
            app.world()
                .resource::<MusicPlayer>()
                .state
                .current
                .is_none()
        );

        // Explicit start command before SampleRate is deferred, not initialized at a guessed rate.
        app.world_mut().write_message(MusicCommand::Start {
            intro: MENU_MUSIC_TRACK.to_owned(),
            loop_track: MENU_MUSIC_TRACK.to_owned(),
            fade_in_ms: 0,
        });
        app.update();
        assert!(app.world().resource::<MusicPlayer>().entity.is_none());
        assert_eq!(
            app.world()
                .resource::<MusicPlayer>()
                .pending_play
                .as_deref(),
            Some(MENU_MUSIC_TRACK)
        );

        // Once the real SampleRate resource arrives, StreamedWav uses that exact rate.
        let out_rate = NonZeroU32::new(44_100).unwrap();
        app.insert_resource(SampleRate::new(out_rate));
        app.update();
        let menu_entity = app
            .world()
            .resource::<MusicPlayer>()
            .entity
            .expect("music should spawn once SampleRate is ready");
        assert!(app.world().resource::<MusicPlayer>().pending_play.is_none());
        let assets = app.world().resource::<Assets<AudioSample>>();
        assert_eq!(assets.len(), 1);
        let (_, sample) = assets.iter().next().unwrap();
        assert_eq!(sample.original_sample_rate(), out_rate);
        assert_eq!(sample.get().sample_rate(), Some(out_rate));

        // Transitioning MainMenu -> ServerBrowser keeps the same music stream playing.
        app.world_mut()
            .resource_mut::<NextState<UiScreen>>()
            .set(UiScreen::ServerBrowser);
        app.update();
        assert_eq!(
            app.world().resource::<MusicPlayer>().entity,
            Some(menu_entity)
        );

        // Entering Connecting stops menu music cleanly.
        app.world_mut()
            .resource_mut::<NextState<UiScreen>>()
            .set(UiScreen::Connecting);
        app.update();
        assert!(app.world().resource::<MusicPlayer>().entity.is_none());
        assert!(
            app.world()
                .resource::<MusicPlayer>()
                .state
                .current
                .is_none()
        );

        // Returning to MainMenu (disconnect) restores looping menu music.
        app.world_mut()
            .resource_mut::<NextState<UiScreen>>()
            .set(UiScreen::MainMenu);
        app.update();
        let player = app.world().resource::<MusicPlayer>();
        assert!(player.entity.is_some());
        assert_eq!(player.state.current.as_deref(), Some(MENU_MUSIC_TRACK));
        assert_eq!(player.state.loop_track.as_deref(), Some(MENU_MUSIC_TRACK));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pending_ui_audio_emits_deduplicated_ui_bus_sounds() {
        #[derive(Resource, Default)]
        struct Collected(Vec<(String, f32, AudioBus)>);

        fn collect(mut reader: MessageReader<PlaySoundEvent>, mut out: ResMut<Collected>) {
            for ev in reader.read() {
                if let PlaySoundEvent::Global { path, volume, bus } = ev {
                    out.0.push((path.clone(), *volume, *bus));
                }
            }
        }

        let mut app = App::new();
        app.init_resource::<PendingUiAudio>()
            .init_resource::<Collected>()
            .add_message::<PlaySoundEvent>()
            .add_systems(Update, (flush_pending_ui_audio, collect).chain());

        {
            let mut pending = app.world_mut().resource_mut::<PendingUiAudio>();
            pending.push(UiAudioCue::Hover);
            pending.push(UiAudioCue::Hover);
            pending.push(UiAudioCue::Select);
            pending.push(UiAudioCue::Cancel);
        }
        app.update();

        let emitted = &app.world().resource::<Collected>().0;
        assert_eq!(
            emitted.as_slice(),
            &[
                (
                    "sound/menu/filter.wav".to_owned(),
                    UiAudioCue::HOVER_VOLUME,
                    AudioBus::Ui
                ),
                ("sound/menu/select.wav".to_owned(), 1.0, AudioBus::Ui),
                ("sound/menu/cancel.wav".to_owned(), 1.0, AudioBus::Ui),
            ]
        );
        assert!(UiAudioCue::Hover.volume() < 0.5);
        assert!(UiAudioCue::Hover.volume() < UiAudioCue::Select.volume());
    }

    fn sine_samples(channels: u16, rate: u32, frames: usize, freq_hz: f32) -> Vec<i16> {
        let mut out = Vec::with_capacity(frames * usize::from(channels));
        for i in 0..frames {
            let t = i as f32 / rate as f32;
            let sample = ((2.0 * std::f32::consts::PI * freq_hz * t).sin() * 18_000.0) as i16;
            for _ in 0..channels {
                out.push(sample);
            }
        }
        out
    }

    #[test]
    fn audio_output_energy_reaches_all_four_buses() {
        use crate::audio::playback::play_sound_from_cgame;
        use etgold_cgame::{CGameAudioEvent, CGameVoiceChat, PlayerClass as CgPlayerClass};

        let root = temp_vfs_dir("bus-energy-smoke");
        let base = root.join("base");
        let home = root.join("home");
        for dir in [
            "etmain/sound/music",
            "etmain/sound/maps",
            "etmain/sound/world",
            "etmain/sound/weapons/mp40",
            "etmain/sound/chat/allies",
            "etmain/sound/menu",
            "etmain/scripts",
        ] {
            std::fs::create_dir_all(base.join(dir)).unwrap();
        }
        std::fs::create_dir_all(home.join("etmain")).unwrap();

        let music_wav = test_pcm_wav(2, 22_050, &sine_samples(2, 22_050, 441, 220.0));
        let wind_wav = test_pcm_wav(1, 22_050, &sine_samples(1, 22_050, 441, 330.0));
        let fire_wav = test_pcm_wav(1, 22_050, &sine_samples(1, 22_050, 441, 440.0));
        let voice_wav = test_pcm_wav(1, 22_050, &sine_samples(1, 22_050, 441, 550.0));
        let click_wav = test_pcm_wav(1, 22_050, &sine_samples(1, 22_050, 441, 880.0));

        std::fs::write(base.join("etmain/sound/music/menu_server.wav"), &music_wav).unwrap();
        std::fs::write(base.join("etmain/sound/world/wind.wav"), &wind_wav).unwrap();
        std::fs::write(
            base.join("etmain/sound/weapons/mp40/mp40_fire.wav"),
            &fire_wav,
        )
        .unwrap();
        std::fs::write(base.join("etmain/sound/chat/allies/medic.wav"), &voice_wav).unwrap();
        std::fs::write(base.join("etmain/sound/menu/select.wav"), &click_wav).unwrap();
        std::fs::write(
            base.join("etmain/sound/maps/oasis.sps"),
            r#"speakerScript {
                speakerDef {
                    noise "sound/world/wind.wav"
                    origin 0 0 64
                    looped "on"
                    broadcast "global"
                    volume 127
                }
            }"#,
        )
        .unwrap();
        std::fs::write(
            base.join("etmain/scripts/wm_allies_chat.voice"),
            r#"male
            Medic {
                sound/chat/allies/medic.wav "I need a Medic!"
            }"#,
        )
        .unwrap();

        let vfs = Arc::new(Vfs::mount(VfsConfig::new(&base, &home, "etmain")).unwrap());
        let out_rate = NonZeroU32::new(48_000).unwrap();

        let mut app = App::new();
        app.add_plugins(bevy::state::app::StatesPlugin)
            .init_state::<UiScreen>()
            .init_resource::<Time<Real>>()
            .init_resource::<Assets<AudioSample>>()
            .init_resource::<SoundCache>()
            .init_resource::<AudioBusVolumes>()
            .init_resource::<AudioMixGains>()
            .init_resource::<AudioBusEnergyTracker>()
            .init_resource::<MusicPlayer>()
            .init_resource::<PendingUiAudio>()
            .init_resource::<SoundScripts>()
            .init_resource::<ScriptSpeakers>()
            .init_resource::<VoiceChatLists>()
            .init_resource::<VoiceSpriteTimers>()
            .init_resource::<ChannelSounds>()
            .init_resource::<BufferedSoundScripts>()
            .init_resource::<AudioRng>()
            .init_resource::<CvarStore>()
            .init_resource::<HudViewModel>()
            .insert_resource(SampleRate::new(out_rate))
            .insert_resource(AudioVfs::new(vfs))
            .add_message::<MusicCommand>()
            .add_message::<LocalCommandEvent>()
            .add_message::<ClearLoopingSoundsEvent>()
            .add_message::<PlaySoundEvent>()
            .add_message::<LoadMapRequest>()
            .add_message::<SpeakerScriptLoad>()
            .add_message::<ScriptSpeakerCommand>()
            .add_message::<VoiceChatEvent>()
            .add_message::<ConsolePrintEvent>()
            .add_systems(
                Update,
                (
                    load_voice_lists,
                    load_map_audio_scripts,
                    flush_pending_ui_audio,
                    track_play_sound_bus_energy,
                    tick_script_speakers,
                    handle_voice_chats,
                    drive_music,
                )
                    .chain(),
            );

        // Pre-populate handle stubs so headless test systems (without AssetServer) spawn emitters.
        {
            let mut cache = app.world_mut().resource_mut::<SoundCache>();
            cache.insert_preloaded("sound/world/wind.wav", Handle::default());
            cache.insert_preloaded("sound/chat/allies/medic.wav", Handle::default());
        }

        // (a) Main Menu automatically starts `sound/music/menu_server.wav` -> Music bus.
        app.update();
        let music = app.world().resource::<AudioBusEnergyTracker>().music;
        assert!(
            music.is_audible(),
            "Main Menu music must produce non-silent PCM energy on Music bus: {music:?}"
        );

        // (b) Offline map loads `sound/maps/oasis.sps` ambient speaker -> Effects bus.
        app.world_mut().write_message(LoadMapRequest::new("oasis"));
        app.update();
        let fx_after_sps = app.world().resource::<AudioBusEnergyTracker>().effects;
        assert!(
            fx_after_sps.is_audible() && fx_after_sps.events >= 1,
            "Map .sps ambient speaker must produce non-silent PCM energy on Effects bus: {fx_after_sps:?}"
        );

        // (c) Weapon fire, voice chat, and UI click -> Effects, Voice, and Ui buses.
        let weapon_ev = play_sound_from_cgame(&CGameAudioEvent::Spatial {
            sound_path: "sound/weapons/mp40/mp40_fire.wav".to_owned(),
            origin: glam::Vec3::new(10.0, 20.0, 30.0),
            entity_num: Some(1),
            volume: 1.0,
            max_distance: 2048.0,
        })
        .expect("weapon fire must map to PlaySoundEvent");
        app.world_mut().write_message(weapon_ev);
        app.world_mut().write_message(VoiceChatEvent {
            chat: CGameVoiceChat {
                mode: VoiceChatMode::Team,
                client_num: 1,
                voice_id: "Medic".to_owned(),
                voice_only: false,
                origin: None,
                random: 0.0,
                vsay_num: 0,
                custom_message: String::new(),
            },
            sender_team: Team::Allies,
            sender_name: "Miller".to_owned(),
            sender_class: (CgPlayerClass::Soldier, CgPlayerClass::Soldier),
            local_team: Team::Allies,
            sender_pos: None,
            sender_location: None,
            sender_body: None,
        });
        app.world_mut()
            .resource_mut::<PendingUiAudio>()
            .push(UiAudioCue::Select);
        app.update();

        let tracker = app.world().resource::<AudioBusEnergyTracker>();
        assert!(
            tracker.effects.events >= 2 && tracker.effects.is_audible(),
            "Effects bus must receive both .sps speaker and weapon fire energy: {:?}",
            tracker.effects
        );
        assert!(
            tracker.voice.is_audible(),
            "Voice bus must receive non-silent PCM energy from voice chat: {:?}",
            tracker.voice
        );
        assert!(
            tracker.ui.is_audible(),
            "Ui bus must receive non-silent PCM energy from UI click: {:?}",
            tracker.ui
        );
        assert!(
            tracker.all_sub_buses_audible(),
            "All four audio buses (Music, Effects, Voice, Ui) + Master must be audible"
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
