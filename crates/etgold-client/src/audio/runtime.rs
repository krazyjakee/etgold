//! Bevy systems driving sound scripts, map speakers, voice chats, music and the announcer.

mod energy_tap;
mod music_player;
#[cfg(test)]
mod tests;
mod ui_audio;

use std::sync::Arc;

use bevy::asset::io::embedded::EmbeddedAssetRegistry;
use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use bevy::tasks::{AsyncComputeTaskPool, Task};
use bevy_seedling::context::SampleRate;
use bevy_seedling::prelude::{AudioSample, SamplePlayer, SamplePriority, SpatialListener3D};
use etgold_cgame::{Team, VoiceChatMode};

use energy_tap::AudioEnergyTap;
pub use energy_tap::track_play_sound_bus_energy;
pub use music_player::{MENU_MUSIC_TRACK, MusicPlayer, drive_music, is_menu_music_screen};
pub use ui_audio::{
    PendingUiAudio, UiAudioCue, drain_egui_ui_audio, flush_pending_ui_audio, queue_egui_ui_audio,
};

use crate::audio::announcer::{AnnouncerCue, AnnouncerEvent, AnnouncerInput, AnnouncerState};
use crate::audio::buses::{AudioBus, spatial_sample_priority};
use crate::audio::cache::{
    AudioVfs, PrefetchedSounds, SoundCache, collect_map_precache_sound_paths,
    collect_weapon_script_sound_paths, prefetch_sounds_from_vfs,
};
use crate::audio::channels::{LOCAL_SOUND_ENTITY, SOUND_RANGE_DEFAULT, SoundChannel, SoundFlags};
use crate::audio::playback::{
    BufferedSoundScripts, ChannelRequest, ChannelSounds, PlaySoundEvent, SoundLoader,
    despawn_sound, spawn_ambient_spatial_player, spawn_global_player, spawn_spatial_player,
    start_channel_sound,
};
use crate::audio::scripts::{AudioRng, SoundScripts};
use crate::audio::settings::voice_cvars;
use crate::audio::speakers::{
    ScriptSpeakerCommand, ScriptSpeakers, SpeakerCue, SpeakerListener, SpeakerScriptLoad,
    parse_speaker_script,
};
use crate::audio::voice::{
    VOICE_POSITIONAL_RANGE, VoiceChatEvent, VoiceChatLists, VoiceSpriteTimers,
    positional_voice_origin, resolve_voice_chat, say_player_class_id,
};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::net_loop::raw_map_name;
use crate::cmd::LocalCommandEvent;
use crate::input::ConsoleCommandEvent;
use crate::render::coords::{bevy_to_et_pos, et_to_bevy_pos};
use crate::render::{LoadMapRequest, LoadedMapAssets, MapLoadState};
use crate::ui::console::ConsolePrintEvent;
use crate::ui::{ChatChannel, ChatEntry, CvarStore, HudViewModel};

/// Seconds a voice chat line stays in the HUD chat.
const VOICE_CHAT_TTL_SECS: f32 = 10.0;

/// Routine spatial update interval for `.sps` map speakers (~15 Hz).
const SPEAKER_TICK_INTERVAL_MS: f64 = 66.0;

/// Squared listener displacement (Quake units²) that wakes [`tick_script_speakers`] immediately.
const SPEAKER_WAKE_MOVE_DIST_SQ: f32 = 32.0 * 32.0;

/// Reaps finished temporary [`EmbeddedAssetRegistry`] staging buffers and clears [`SoundCache`]
/// whenever [`AudioVfs`] is mounted or remounted so sounds requested before VFS initialization
/// or `.pk3` downloads are never permanently tombstoned or leaked across server switches.
pub fn clear_sound_cache_on_vfs_change(
    vfs: Option<Res<AudioVfs>>,
    mut cache: ResMut<SoundCache>,
    embedded: Option<Res<EmbeddedAssetRegistry>>,
    asset_server: Option<Res<AssetServer>>,
) {
    if let (Some(embedded), Some(asset_server)) = (embedded.as_deref(), asset_server.as_deref()) {
        cache.reap_loaded_embedded(embedded, asset_server);
    }
    if let Some(vfs) = vfs
        && vfs.is_changed()
    {
        cache.on_vfs_changed(&vfs.0, embedded.as_deref());
    }
}

/// Optional resources used by [`load_weapon_scripts`] to install background-precached weapon
/// sound clips into [`SoundCache`] without stalling on first fire.
#[derive(SystemParam)]
pub struct SoundInstallParams<'w> {
    cache: Option<ResMut<'w, SoundCache>>,
    audio_samples: Option<ResMut<'w, Assets<AudioSample>>>,
    sample_rate: Option<Res<'w, SampleRate>>,
    embedded: Option<Res<'w, EmbeddedAssetRegistry>>,
    asset_server: Option<Res<'w, AssetServer>>,
}

/// Per-system throttling and reusable cue scratch state for [`tick_script_speakers`].
#[derive(Default)]
pub struct SpeakerTickState {
    last_tick_ms: Option<f64>,
    last_listener_et: Option<glam::Vec3>,
    last_speakers_gen: u64,
    last_has_bsp: bool,
    cues_scratch: Vec<SpeakerCue>,
}

/// Optional resources used by [`load_map_audio_scripts`] to precache `CS_SOUNDS` and `.sps`
/// speaker sounds off the main thread when the BSP map loader is not already handling the map
/// load (#111).
#[derive(SystemParam)]
pub struct SoundPrecacheParams<'w> {
    session: Option<Res<'w, ClientGameSession>>,
    cache: Option<ResMut<'w, SoundCache>>,
    audio_samples: Option<ResMut<'w, Assets<AudioSample>>>,
    sample_rate: Option<Res<'w, SampleRate>>,
    embedded: Option<Res<'w, EmbeddedAssetRegistry>>,
    asset_server: Option<Res<'w, AssetServer>>,
    map_load: Option<Res<'w, MapLoadState>>,
}

/// Loads the team `.voice` lists whenever the active VFS layer set changes (#108).
pub fn load_voice_lists(
    vfs: Option<Res<AudioVfs>>,
    mut lists: ResMut<VoiceChatLists>,
    mut last_vfs_sig: Local<u64>,
) {
    if let Some(vfs) = vfs
        && vfs.is_changed()
    {
        let sig = vfs.0.active_layer_signature();
        if *last_vfs_sig != sig {
            lists.load(&vfs.0);
            *last_vfs_sig = sig;
        }
    }
}

/// Map load: `.sounds` scripts and `.sps` speakers (`CG_SoundInit`, `BG_LoadSpeakerScript`), plus
/// background sound precaching when not already owned by an active BSP map load (#111).
#[allow(clippy::too_many_arguments)]
pub fn load_map_audio_scripts(
    mut commands: Commands,
    mut map_requests: MessageReader<LoadMapRequest>,
    mut speaker_loads: MessageReader<SpeakerScriptLoad>,
    vfs: Option<Res<AudioVfs>>,
    mut scripts: ResMut<SoundScripts>,
    mut speakers: ResMut<ScriptSpeakers>,
    mut precache: SoundPrecacheParams<'_>,
    mut precache_task: Local<Option<Task<PrefetchedSounds>>>,
) {
    if let Some(task) = precache_task.as_mut()
        && let Some(prefetched) = bevy::tasks::futures::check_ready(task)
    {
        *precache_task = None;
        if let Some(cache) = precache.cache.as_deref_mut() {
            let installed = cache.install_prefetched(
                prefetched,
                precache.audio_samples.as_deref_mut(),
                precache.sample_rate.as_deref().map(SampleRate::get),
                precache.embedded.as_deref(),
                precache.asset_server.as_deref(),
            );
            if installed > 0 {
                tracing::debug!(installed, "installed background-precached map sounds");
            }
        }
    }

    let mut had_map_request = false;
    let mut map = None;
    for req in map_requests.read() {
        had_map_request = true;
        map = Some(raw_map_name(&req.map_name));
    }
    for req in speaker_loads.read() {
        map = Some(raw_map_name(&req.map));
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

    // When `MapLoadState` is present, `bsp_loader::prepare_map` already prefetches `CS_SOUNDS`
    // and `.sps` speakers off-thread during the loading screen; avoid duplicate VFS work.
    if had_map_request && precache.map_load.is_some() {
        *precache_task = None;
        return;
    }
    if precache.cache.is_none() {
        return;
    }
    let cs_sounds: Vec<String> = if had_map_request {
        precache
            .session
            .as_deref()
            .map(|s| {
                s.cgame
                    .state
                    .sounds
                    .iter()
                    .skip(1)
                    .flatten()
                    .map(|p| p.trim())
                    .filter(|p| !p.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let paths = collect_map_precache_sound_paths(&vfs.0, &map, &cs_sounds, Some(&scripts));
    if paths.is_empty() {
        *precache_task = None;
        return;
    }
    if let Some(pool) = AsyncComputeTaskPool::try_get() {
        let vfs_arc = Arc::clone(&vfs.0);
        *precache_task =
            Some(pool.spawn(async move { prefetch_sounds_from_vfs(&vfs_arc, &paths) }));
    } else {
        let prefetched = prefetch_sounds_from_vfs(&vfs.0, &paths);
        if let Some(cache) = precache.cache.as_deref_mut() {
            cache.install_prefetched(
                prefetched,
                precache.audio_samples.as_deref_mut(),
                precache.sample_rate.as_deref().map(SampleRate::get),
                precache.embedded.as_deref(),
                precache.asset_server.as_deref(),
            );
        }
    }
}

/// Tracks which `(vfs_sig, game_profile)` weapon scripts have been loaded for, and whether a
/// background weapon-sound prefetch task is in flight, so [`weapon_scripts_need_sync`] can gate
/// [`load_weapon_scripts`] without taking `ResMut<ClientGameSession>` on steady frames.
#[derive(Resource, Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct WeaponScriptsLoadState {
    pub loaded_for: Option<(u64, etgold_physics::GameProfile)>,
    pub prefetch_pending: bool,
}

/// Read-only run condition for [`load_weapon_scripts`]: returns `true` only when the VFS active
/// layer signature or game profile changed, a new [`ClientGameSession`] was added, or a
/// background weapon-sound prefetch task needs polling.
pub fn weapon_scripts_need_sync(
    vfs: Option<Res<AudioVfs>>,
    session: Option<Res<ClientGameSession>>,
    state: Res<WeaponScriptsLoadState>,
) -> bool {
    let Some(session) = session else {
        return false;
    };
    if state.prefetch_pending || session.is_added() {
        return true;
    }
    match vfs {
        Some(vfs) => {
            let key = (vfs.0.active_layer_signature(), session.cgame.game_profile());
            state.loaded_for != Some(key)
        }
        None => state.loaded_for.is_some(),
    }
}

/// `CG_RegisterWeapon`: feeds the mounted `weapons/*.weap` scripts' sounds (`flashSound`
/// variants, `flashEchoSound`, `lastShotSound`, `reloadFastSound`, ...) to the cgame whenever
/// the VFS active-layer signature or game profile changes, and prefetches their clips off-thread
/// so first weapon fire/reload/switch never stalls the main thread.
pub fn load_weapon_scripts(
    vfs: Option<Res<AudioVfs>>,
    mut session: ResMut<ClientGameSession>,
    mut install: SoundInstallParams<'_>,
    mut state: Option<ResMut<WeaponScriptsLoadState>>,
    mut loaded_for: Local<Option<(u64, etgold_physics::GameProfile)>>,
    mut prefetch_task: Local<Option<Task<PrefetchedSounds>>>,
) {
    if let Some(task) = prefetch_task.as_mut()
        && let Some(prefetched) = bevy::tasks::futures::check_ready(task)
    {
        *prefetch_task = None;
        if let Some(cache) = install.cache.as_deref_mut() {
            let installed = cache.install_prefetched(
                prefetched,
                install.audio_samples.as_deref_mut(),
                install.sample_rate.as_deref().map(SampleRate::get),
                install.embedded.as_deref(),
                install.asset_server.as_deref(),
            );
            if installed > 0 {
                tracing::debug!(installed, "installed background-precached weapon sounds");
            }
        }
    }

    if let Some(vfs) = vfs {
        let key = (vfs.0.active_layer_signature(), session.cgame.game_profile());
        if *loaded_for != Some(key) || session.is_added() {
            *loaded_for = Some(key);
            let count = session
                .cgame
                .load_weapon_scripts(|path| vfs.0.read_string(path).ok());
            tracing::debug!(count, game = ?key.1, "weapon scripts loaded");

            if install.cache.is_none() {
                *prefetch_task = None;
            } else {
                let mut paths = collect_weapon_script_sound_paths(&session.cgame.weapon_assets);
                if let Some(cache) = install.cache.as_deref() {
                    paths.retain(|p| !cache.is_warm(p));
                }
                if paths.is_empty() {
                    *prefetch_task = None;
                } else if let Some(pool) = AsyncComputeTaskPool::try_get() {
                    let vfs_arc = Arc::clone(&vfs.0);
                    *prefetch_task = Some(
                        pool.spawn(async move { prefetch_sounds_from_vfs(&vfs_arc, &paths) }),
                    );
                } else {
                    let prefetched = prefetch_sounds_from_vfs(&vfs.0, &paths);
                    if let Some(cache) = install.cache.as_deref_mut() {
                        cache.install_prefetched(
                            prefetched,
                            install.audio_samples.as_deref_mut(),
                            install.sample_rate.as_deref().map(SampleRate::get),
                            install.embedded.as_deref(),
                            install.asset_server.as_deref(),
                        );
                    }
                }
            }
        }
    } else {
        *loaded_for = None;
        *prefetch_task = None;
    }

    if let Some(state) = state.as_deref_mut() {
        let next = WeaponScriptsLoadState {
            loaded_for: *loaded_for,
            prefetch_pending: prefetch_task.is_some(),
        };
        if *state != next {
            *state = next;
        }
    }
}

/// `CG_AddScriptSpeakers`: spawns / stops looping emitters and fires timed one-shots, culling
/// positional speakers by listener distance, BSP PVS (`broadcast "no"`), and voice budget.
/// Routine spatial updates are throttled to ~15 Hz while triggers, significant listener movement,
/// due one-shot timers, and map/speaker changes wake immediately.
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
    mut tick_state: Local<SpeakerTickState>,
) {
    if speakers.speakers.is_empty() {
        for _ in triggers.read() {}
        tick_state.last_tick_ms = None;
        return;
    }

    let has_triggers = !triggers.is_empty();
    let now_ms = time.elapsed_secs_f64() * 1000.0;
    let listener_origin = listeners
        .iter()
        .next()
        .map(|tf| bevy_to_et_pos(tf.translation()));
    let has_bsp = loaded_map.as_deref().is_some_and(|m| m.bsp.is_some());
    let map_changed =
        loaded_map.as_ref().is_some_and(|m| m.is_changed()) || has_bsp != tick_state.last_has_bsp;
    let speakers_changed = speakers.generation() != tick_state.last_speakers_gen;
    let due_oneshot = speakers
        .next_due_oneshot_ms()
        .is_some_and(|due_ms| now_ms >= due_ms);
    let listener_moved = match (tick_state.last_listener_et, listener_origin) {
        (Some(prev), Some(curr)) => prev.distance_squared(curr) > SPEAKER_WAKE_MOVE_DIST_SQ,
        (None, None) => false,
        _ => true,
    };
    let interval_elapsed = tick_state
        .last_tick_ms
        .is_none_or(|prev| now_ms < prev || now_ms - prev >= SPEAKER_TICK_INTERVAL_MS);

    if !has_triggers
        && !map_changed
        && !speakers_changed
        && !due_oneshot
        && !listener_moved
        && !interval_elapsed
    {
        return;
    }

    for t in triggers.read() {
        speakers.command(*t);
    }
    tick_state.last_tick_ms = Some(now_ms);
    tick_state.last_listener_et = listener_origin;
    tick_state.last_speakers_gen = speakers.generation();
    tick_state.last_has_bsp = has_bsp;

    // Emitters whose sample failed to load or was cleared are respawned on demand.
    for s in &mut speakers.speakers {
        if s.emitter.is_some_and(|e| !players.contains(e)) {
            s.emitter = None;
        }
    }
    let bsp = loaded_map.as_deref().and_then(|m| m.bsp.as_deref());
    let listener = listener_origin.map(|origin| SpeakerListener::new(origin, bsp));
    speakers.tick_for_listener_into(
        now_ms,
        listener,
        || rng.crandom(),
        &mut tick_state.cues_scratch,
    );
    for &cue in &tick_state.cues_scratch {
        let (SpeakerCue::StartLoop(i) | SpeakerCue::StopLoop(i) | SpeakerCue::PlayOnce(i)) = cue;
        let speaker = &mut speakers.speakers[i];
        let def = &speaker.def;
        match cue {
            SpeakerCue::StopLoop(_) => {
                if let Some(e) = speaker.emitter.take() {
                    despawn_sound(&mut commands, e);
                }
            }
            SpeakerCue::StartLoop(_) | SpeakerCue::PlayOnce(_) => {
                let looping = matches!(cue, SpeakerCue::StartLoop(_));
                let Some(handle) = loader.load(&def.noise) else {
                    // Missing sound: deactivate so it is not retried every frame.
                    speaker.active = false;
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
                    let phase = loader
                        .duration_ms(&def.noise)
                        .filter(|ms| ms.is_finite() && *ms > 50.0)
                        .map_or(0.0, |ms| {
                            ms * 0.001 * 0.9 * f64::from(rng.next_u32() % 10_000) / 10_000.0
                        });
                    spawn_ambient_spatial_player(
                        &mut commands,
                        handle,
                        et_to_bevy_pos(def.origin),
                        def.gain(),
                        range,
                        phase,
                    )
                } else {
                    let priority = listener
                        .map(|l| {
                            spatial_sample_priority(
                                l.origin_et.distance(def.origin),
                                range,
                                def.gain(),
                            )
                        })
                        .unwrap_or_default();
                    spawn_spatial_player(
                        &mut commands,
                        handle,
                        et_to_bevy_pos(def.origin),
                        def.gain(),
                        range,
                        AudioBus::Effects,
                        false,
                        priority,
                    )
                };
                if looping {
                    speaker.emitter = Some(entity);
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
                    priority: SamplePriority::default(),
                },
            );
        }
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
    mut briefing: ResMut<ObjectiveRadio>,
) {
    let (Some(frame), Some(session)) = (frame, session) else {
        return;
    };
    if !session.is_connected() {
        if *was_connected {
            *was_connected = false;
            state.reset();
            *briefing = ObjectiveRadio::default();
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
    if let Some(cue) = briefing.step(&session, &input) {
        out.write(AnnouncerEvent(cue));
    }
}

#[derive(Resource, Default)]
pub struct ObjectiveRadio {
    director: super::hq::Director,
    last: Option<(i32, i16, &'static str)>,
    play_at: Option<i32>,
}

impl ObjectiveRadio {
    pub(crate) fn on_air(&self) -> Option<&super::hq::Call> {
        self.director.on_air()
    }

    fn step(
        &mut self,
        session: &ClientGameSession,
        input: &AnnouncerInput,
    ) -> Option<AnnouncerCue> {
        use etgold_cgame::bg_public::PERS_SPAWN_COUNT;
        use etgold_physics::pmove::STAT_HEALTH;

        if let Some(cue) = self.director.step(session, input) {
            self.last = None;
            self.play_at = None;
            return cue;
        }
        if !input.announcer || input.game_state != etgold_cgame::GameStateKind::Playing {
            *self = Self::default();
            return None;
        }
        let ps = &session.cgame.interpolator.snap()?.player_state;
        if ps.client_num != session.cgame.state.local_client_num || ps.stats[STAT_HEALTH] <= 0 {
            self.play_at = None;
            return None;
        }
        let st = &session.cgame.state;
        let mission = crate::bridge::mission::Mission::from_state(st)?;
        let task = mission.briefing(input.local_team, st.server_time_ms)?;
        let path = mission.cfg.labels.get(&format!("brief_{task}"))?;
        let key = (input.level_start_ms, ps.persistant[PERS_SPAWN_COUNT], task);
        let now = input.cg_time_ms;
        if self.last != Some(key) {
            // Allow the opening fight cue to finish. Replace stale orders if the phase
            // changes while waiting. The avalanche warning always takes precedence.
            let delay = if task == "slide" {
                0
            } else if self.last.is_none_or(|k| (k.0, k.1) != (key.0, key.1)) {
                1500
            } else {
                250
            };
            self.play_at = Some(now.saturating_add(delay));
            self.last = Some(key);
        }
        if now < self.play_at? {
            return None;
        }
        self.play_at = None;
        Some(AnnouncerCue::Objective(path.clone()))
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
            flags: if matches!(cue, AnnouncerCue::Objective(_)) {
                SoundFlags::CUTOFF_ALL
            } else {
                SoundFlags::NONE
            },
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
