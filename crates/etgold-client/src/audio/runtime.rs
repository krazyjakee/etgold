//! Bevy systems driving sound scripts, map speakers, voice chats, music and the announcer.

use std::num::NonZeroU32;
use std::sync::Arc;

use bevy::prelude::*;
use bevy_seedling::context::SampleRate;
use bevy_seedling::prelude::{AudioSample, SamplePlayer};
use etgold_cgame::{Team, VoiceChatMode};

use crate::audio::announcer::{AnnouncerCue, AnnouncerEvent, AnnouncerInput, AnnouncerState};
use crate::audio::buses::{AudioBus, AudioMixGains};
use crate::audio::cache::{AudioVfs, normalize_sound_path};
use crate::audio::channels::{LOCAL_SOUND_ENTITY, SOUND_RANGE_DEFAULT, SoundChannel, SoundFlags};
use crate::audio::et_pos_to_bevy;
use crate::audio::music::{MusicAction, MusicCommand, MusicState};
use crate::audio::playback::{
    ChannelRequest, ChannelSounds, ClearLoopingSoundsEvent, PlaySoundEvent, SoundLoader,
    despawn_sound, resolve_sound, spawn_global_player, spawn_spatial_player, start_channel_sound,
};
use crate::audio::scripts::{AudioRng, SoundScripts};
use crate::audio::settings::voice_cvars;
use crate::audio::speakers::{
    ScriptSpeakerCommand, ScriptSpeakers, SpeakerCue, SpeakerScriptLoad, parse_speaker_script,
};
use crate::audio::stream::StreamedWav;
use crate::audio::voice::{
    VoiceChatEvent, VoiceChatLists, VoiceSpriteTimers, resolve_voice_chat, say_player_class_id,
};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::cmd::LocalCommandEvent;
use crate::input::ConsoleCommandEvent;
use crate::render::LoadMapRequest;
use crate::ui::console::ConsolePrintEvent;
use crate::ui::{ChatChannel, ChatEntry, CvarStore, HudViewModel};

/// Seconds a voice chat line stays in the HUD chat.
const VOICE_CHAT_TTL_SECS: f32 = 10.0;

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
    for s in &mut speakers.speakers {
        if let Some(e) = s.emitter.take() {
            despawn_sound(&mut commands, e);
        }
    }
    speakers.speakers.clear();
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

/// `CG_AddScriptSpeakers`: spawns / stops looping emitters and fires timed one-shots.
pub fn tick_script_speakers(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut triggers: MessageReader<ScriptSpeakerCommand>,
    mut speakers: ResMut<ScriptSpeakers>,
    mut loader: SoundLoader<'_>,
    mut rng: ResMut<AudioRng>,
    players: Query<(), With<SamplePlayer>>,
) {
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
    let now_ms = time.elapsed_secs_f64() * 1000.0;
    for cue in speakers.tick(now_ms, || rng.crandom()) {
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
                let range = if looping {
                    def.range as f32
                } else {
                    SOUND_RANGE_DEFAULT
                };
                let entity = if def.is_global() {
                    spawn_global_player(
                        &mut commands,
                        handle,
                        def.gain(),
                        AudioBus::Effects,
                        looping,
                    )
                } else {
                    spawn_spatial_player(
                        &mut commands,
                        handle,
                        et_pos_to_bevy(def.origin),
                        def.gain(),
                        range,
                        AudioBus::Effects,
                        looping,
                    )
                };
                if looping {
                    speakers.speakers[i].emitter = Some(entity);
                }
            }
        }
    }
}

/// Received voice chats: team `.voice` sound, chat text, and voice sprite timer.
#[allow(clippy::too_many_arguments)]
pub fn handle_voice_chats(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut events: MessageReader<VoiceChatEvent>,
    lists: Res<VoiceChatLists>,
    scripts: Res<SoundScripts>,
    cvars: Res<CvarStore>,
    mut channels: ResMut<ChannelSounds>,
    mut loader: SoundLoader<'_>,
    mut rng: ResMut<AudioRng>,
    mut sprites: ResMut<VoiceSpriteTimers>,
    mut hud: ResMut<HudViewModel>,
    mut console: MessageWriter<ConsolePrintEvent>,
    mut frame: Local<u64>,
) {
    *frame += 1;
    let cv = voice_cvars(&cvars.0);
    for ev in events.read() {
        // HQ messages (`vschat`) are `.sounds` script names; their text comes from the cgame.
        let (sound, origin) = if ev.chat.mode == VoiceChatMode::Hq {
            if !cv.voice_chats {
                continue;
            }
            let r = resolve_sound(&scripts, &ev.chat.voice_id, rng.next_u32());
            (Some(r.file), None)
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
                console.write(ConsolePrintEvent(line.clone()));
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
            let origin = (ev.chat.mode == VoiceChatMode::All)
                .then_some(ev.sender_pos)
                .flatten();
            (out.sound, origin)
        };
        // New voice chats replace the previous one (`CG_AddBufferedVoiceChat` on CHAN_VOICE).
        if let Some(sound) = sound {
            start_channel_sound(
                &mut commands,
                &mut channels.0,
                &mut loader,
                ChannelRequest {
                    entity_num: LOCAL_SOUND_ENTITY,
                    channel: SoundChannel::Voice,
                    flags: SoundFlags::NONE,
                    file: &sound,
                    origin,
                    volume: 1.0,
                    range: SOUND_RANGE_DEFAULT,
                    bus: AudioBus::Voice,
                    looping: false,
                    frame: *frame,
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
    cached: Option<(String, Handle<AudioSample>)>,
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
    if let Some(vfs) = vfs {
        let wav = if path.ends_with(".wav") {
            path.clone()
        } else if crate::audio::scripts::has_sound_extension(&path) {
            String::new()
        } else {
            format!("{path}.wav")
        };
        if !wav.is_empty()
            && let Ok(bytes) = vfs.0.read_bytes(&wav)
            && let Some(res) = StreamedWav::new(Arc::from(bytes), rate)
        {
            let src_rate = NonZeroU32::new(res.info().sample_rate).unwrap_or(rate);
            return Some(assets.add(AudioSample::new(res, src_rate)));
        }
    }
    loader.load(&path)
}

/// Applies music commands, restarts loops / queued tracks, and drives the music fades.
#[allow(clippy::too_many_arguments)]
pub fn drive_music(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut music_cmds: MessageReader<MusicCommand>,
    mut local_cmds: MessageReader<LocalCommandEvent>,
    mut player: ResMut<MusicPlayer>,
    mut gains: ResMut<AudioMixGains>,
    mut assets: Option<ResMut<Assets<AudioSample>>>,
    sample_rate: Option<Res<SampleRate>>,
    vfs: Option<Res<AudioVfs>>,
    mut loader: SoundLoader<'_>,
    players: Query<(), With<SamplePlayer>>,
    mut clear: MessageWriter<ClearLoopingSoundsEvent>,
) {
    let now = time.elapsed_secs_f64() * 1000.0;
    let mut actions = Vec::new();
    let mut cmds: Vec<MusicCommand> = music_cmds.read().cloned().collect();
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
    let p = &mut *player;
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

    let rate = sample_rate.map_or(NonZeroU32::new(48_000).unwrap_or(NonZeroU32::MIN), |r| {
        r.get()
    });
    for action in actions {
        match action {
            MusicAction::Play { path } => {
                if let Some(e) = p.entity.take() {
                    despawn_sound(&mut commands, e);
                }
                p.seen_alive = false;
                let handle = match &p.cached {
                    Some((cached, h)) if *cached == path => Some(h.clone()),
                    _ => assets.as_deref_mut().and_then(|assets| {
                        load_music_track(&path, vfs.as_deref(), assets, rate, &mut loader)
                    }),
                };
                let Some(handle) = handle else {
                    p.state.current = None;
                    continue;
                };
                p.cached = Some((path, handle.clone()));
                p.entity = Some(spawn_global_player(
                    &mut commands,
                    handle,
                    1.0,
                    AudioBus::Music,
                    false,
                ));
            }
            MusicAction::Stop => {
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
) {
    let (Some(frame), Some(session)) = (frame, session) else {
        return;
    };
    if !session.is_connected() {
        state.reset();
        return;
    }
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

    #[test]
    fn map_names_are_bare() {
        assert_eq!(bare_map_name("maps/Oasis.bsp"), "oasis");
        assert_eq!(bare_map_name("goldrush"), "goldrush");
    }
}
