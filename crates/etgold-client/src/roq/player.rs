//! Bevy full-screen RoQ cinematic player, `bevy_seedling` PCM resampler, and startup intro.

use std::num::{NonZeroU32, NonZeroUsize};
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use bevy::prelude::*;
use bevy::tasks::futures::check_ready;
use bevy::tasks::{IoTaskPool, Task};
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};
use bevy_seedling::context::SampleRate;
use bevy_seedling::firewheel::sample_resource::{SampleResource, SampleResourceInfo};
use bevy_seedling::prelude::{AudioSample, SamplePlayer, Volume as SeedlingVolume};
use etgold_cvar::CvarRegistry;
use etgold_vfs::Vfs;
use tracing::{debug, info};

use super::decoder::{ROQ_AUDIO_SAMPLE_RATE, RoqDecoder, extract_roq_audio};
use super::video_map::{
    VideoMapStreams, create_roq_bevy_image, update_video_map_streams_system, upload_roq_frame,
};
use crate::audio::buses::EffectsBusPool;
use crate::audio::{MENU_MUSIC_TRACK, MusicCommand, is_menu_music_screen};
use crate::cmd::{CmdSystems, CommandRegistry, LocalCommandEvent};
use crate::config::ConfigState;
use crate::render::MapVfsResource;
use crate::ui::menu_backdrop::MenuFadeTrigger;
use crate::ui::vfs_assets::register_egui_image;
use crate::ui::{ConsoleState, CvarStore, UiOverlays, UiScreen};

/// Stock Wolfenstein: Enemy Territory startup intro cinematic path.
pub const DEFAULT_INTRO_CINEMATIC: &str = "video/etintro.roq";

/// Linearly resampled 22050 Hz RoQ DPCM audio resource for `bevy_seedling` / Firewheel playback.
#[derive(Debug, Clone)]
pub struct RoqPcmAudio {
    samples: Arc<[i16]>,
    channels: u16,
    src_rate: u32,
    out_rate: u32,
    src_frames: u64,
    out_frames: u64,
}

impl RoqPcmAudio {
    /// Wraps decoded interleaved 22050 Hz `i16` PCM samples for playback at `out_rate`.
    #[must_use]
    pub fn new(samples: Arc<[i16]>, channels: u16, out_rate: NonZeroU32) -> Option<Self> {
        if !(1..=2).contains(&channels) || samples.is_empty() {
            return None;
        }
        let src_frames = (samples.len() / usize::from(channels)) as u64;
        if src_frames == 0 {
            return None;
        }
        let out_rate_u32 = out_rate.get();
        let out_frames = src_frames * u64::from(out_rate_u32) / u64::from(ROQ_AUDIO_SAMPLE_RATE);
        Some(Self {
            samples,
            channels,
            src_rate: ROQ_AUDIO_SAMPLE_RATE,
            out_rate: out_rate_u32,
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
        let ratio = f64::from(self.src_rate) / f64::from(self.out_rate);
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

/// Candidate VFS / filesystem relative paths for a `.roq` cinematic request.
#[must_use]
pub fn resolve_roq_candidates(raw: &str) -> Vec<String> {
    let trimmed = raw.trim().replace('\\', "/");
    let clean = trimmed.trim_start_matches('/');
    if clean.is_empty() {
        return Vec::new();
    }
    let with_ext = if clean.to_ascii_lowercase().ends_with(".roq") {
        clean.to_owned()
    } else {
        format!("{clean}.roq")
    };
    let mut out = vec![with_ext.clone()];
    if !with_ext.to_ascii_lowercase().starts_with("video/") {
        out.push(format!("video/{with_ext}"));
    }
    out
}

/// Loads `.roq` bytes from the mounted VFS first, then `<fs_basepath>/<fs_game>/` and
/// `<fs_basepath>/etmain/`.
#[must_use]
pub fn load_roq_bytes(
    raw: &str,
    vfs: Option<&Vfs>,
    cvars: &CvarRegistry,
) -> Option<(String, Vec<u8>)> {
    load_roq_bytes_with(raw, vfs, cvars, false)
}

fn load_roq_bytes_with(
    raw: &str,
    vfs: Option<&Vfs>,
    cvars: &CvarRegistry,
    base_only: bool,
) -> Option<(String, Vec<u8>)> {
    let candidates = resolve_roq_candidates(raw);
    if candidates.is_empty() {
        return None;
    }

    if let Some(vfs) = vfs {
        for cand in &candidates {
            let read = if base_only {
                vfs.read_base_bytes(cand)
            } else {
                vfs.read_bytes(cand)
            };
            if let Ok(bytes) = read {
                return Some((cand.clone(), bytes));
            }
        }
    }

    let base_path = cvars
        .get_str("fs_basepath")
        .map(str::trim)
        .filter(|p| !p.is_empty())?;
    let fs_game = if base_only {
        "etmain"
    } else {
        cvars
            .get_str("fs_game")
            .map(str::trim)
            .filter(|g| !g.is_empty())
            .unwrap_or("etmain")
    };

    let mut game_dirs = vec![fs_game];
    if !fs_game.eq_ignore_ascii_case("etmain") {
        game_dirs.push("etmain");
    }

    for cand in &candidates {
        if etgold_vfs::normalize_vfs_path(cand).is_err() {
            continue;
        }
        for game in &game_dirs {
            if etgold_vfs::normalize_vfs_path(game).is_err() {
                continue;
            }
            let disk_path = Path::new(base_path).join(game).join(cand);
            if let Ok(bytes) = std::fs::read(&disk_path) {
                return Some((cand.clone(), bytes));
            }
        }
    }

    None
}

/// Returns `true` when the startup intro cinematic (`video/etintro.roq`) should play.
#[must_use]
pub fn should_play_startup_intro(
    cvars: &CvarRegistry,
    suppress_intro: bool,
    already_checked: bool,
) -> bool {
    if already_checked || suppress_intro {
        return false;
    }
    cvars.get_i32("com_introplayed").unwrap_or(0) == 0
}

/// Returns `true` when user input should immediately skip the active full-screen cinematic.
///
/// Requires at least two presented frames so the Enter key used to run `cinematic <file>` in the
/// console cannot instantaneously skip frame 0.
#[must_use]
pub const fn should_skip_cinematic(
    frames_presented: u32,
    any_key_pressed: bool,
    any_mouse_pressed: bool,
) -> bool {
    frames_presented >= 2 && (any_key_pressed || any_mouse_pressed)
}

/// Display aspect ratio (`w / h`) for a RoQ frame.
///
/// Classic id Tech 3 cinematics (`etintro.roq`, `512×512`) are packed into square power-of-2
/// textures mastered for 4:3 (`640×480`) presentation.
#[must_use]
pub fn cinematic_display_aspect(width: usize, height: usize) -> f32 {
    if width == 0 || height == 0 {
        return 4.0 / 3.0;
    }
    if width == height && width >= 256 {
        4.0 / 3.0
    } else {
        width as f32 / height as f32
    }
}

/// Fits a rectangle of `aspect` (`w / h`) centered inside `container` without cropping.
#[must_use]
pub fn fit_aspect_rect(container: egui::Rect, aspect: f32) -> egui::Rect {
    let aspect = if aspect.is_finite() && aspect > 0.0 {
        aspect
    } else {
        4.0 / 3.0
    };
    let cw = container.width().max(1.0);
    let ch = container.height().max(1.0);
    let (w, h) = if cw / ch > aspect {
        (ch * aspect, ch)
    } else {
        (cw, cw / aspect)
    };
    egui::Rect::from_center_size(container.center(), egui::vec2(w, h))
}

/// Launch flags governing whether the startup intro cinematic is suppressed (`--screenshot`,
/// `--map`, or direct `+map` / `+connect`).
#[derive(Resource, Debug, Clone, Copy)]
pub struct CinematicLaunchConfig {
    /// When `true`, skip the automatic `com_introplayed` startup intro.
    pub suppress_intro: bool,
}

impl Default for CinematicLaunchConfig {
    fn default() -> Self {
        let suppress = crate::ui::wizard::is_screenshot_launch()
            || std::env::args_os().any(|a| a == "--map" || a == "+map" || a == "+devmap");
        Self {
            suppress_intro: suppress,
        }
    }
}

struct ActiveCinematic {
    name: String,
    decoder: RoqDecoder,
    image_handle: Handle<Image>,
    elapsed_secs: f32,
    next_frame_time: f32,
    frames_presented: u32,
    audio_pcm: Option<(u16, Arc<[i16]>)>,
    audio_entity: Option<Entity>,
    from_startup_intro: bool,
}

/// State of the full-screen RoQ cinematic player.
#[derive(Resource, Default)]
pub struct CinematicPlayerState {
    intro_checked: bool,
    active: Option<ActiveCinematic>,
    paused_menu_music: bool,
    /// Cinematic being read / decoded off the main thread.
    pending: Option<PendingCinematic>,
    /// Error of a `cinematic` command's background load, reported on the console.
    load_error: Option<String>,
    /// A `cinematic` command's playback started (closes the console).
    command_started: bool,
    /// The startup intro started playing (`com_introplayed 1`).
    intro_played: bool,
}

/// `.roq` read, all audio decoded and the first video frame decoded.
struct PreparedCinematic {
    name: String,
    decoder: RoqDecoder,
    audio_pcm: Option<(u16, Arc<[i16]>)>,
}

type CinematicLoadResult = Result<PreparedCinematic, String>;

/// Background start of a cinematic.
struct PendingCinematic {
    task: Option<Task<CinematicLoadResult>>,
    ready: Option<CinematicLoadResult>,
    from_startup_intro: bool,
}

impl CinematicPlayerState {
    /// Returns `true` while a full-screen cinematic is currently playing (or starting).
    #[must_use]
    pub fn is_playing(&self) -> bool {
        self.active.is_some() || self.pending.is_some()
    }
}

/// Bevy plugin wiring the RoQ startup intro (`etintro.roq`), `cinematic` console command,
/// full-screen video/audio player, and `videoMap` shader texture streaming.
#[derive(Debug, Default, Clone, Copy)]
pub struct EtCinematicPlugin;

impl Plugin for EtCinematicPlugin {
    fn build(&self, app: &mut App) {
        if !app.world().contains_resource::<CinematicLaunchConfig>() {
            app.init_resource::<CinematicLaunchConfig>();
        }
        app.init_resource::<CinematicPlayerState>()
            .init_resource::<VideoMapStreams>()
            .init_resource::<MenuFadeTrigger>()
            .add_systems(Startup, register_cinematic_commands_system)
            .add_systems(
                Update,
                (
                    handle_cinematic_commands_system.after(CmdSystems::Execute),
                    startup_intro_cinematic_system.after(handle_cinematic_commands_system),
                    update_cinematic_playback_system.after(startup_intro_cinematic_system),
                    update_video_map_streams_system,
                ),
            )
            .add_systems(EguiPrimaryContextPass, render_cinematic_overlay_system);
    }
}

fn register_cinematic_commands_system(registry: Option<ResMut<CommandRegistry>>) {
    if let Some(mut registry) = registry {
        registry.register_cinematic_commands();
    }
}

/// Reads `raw_name`, decodes all of its audio and its first video frame (worker side).
fn prepare_cinematic(
    raw_name: &str,
    vfs: Option<&Vfs>,
    cvars: &CvarRegistry,
    base_only: bool,
) -> CinematicLoadResult {
    let (resolved, bytes) = load_roq_bytes_with(raw_name, vfs, cvars, base_only)
        .ok_or_else(|| format!("Couldn't find cinematic \"{raw_name}\""))?;
    let data: Arc<[u8]> = Arc::from(bytes);
    let audio_pcm = extract_roq_audio(&data).map(|(ch, pcm)| (ch, Arc::from(pcm)));
    let mut decoder =
        RoqDecoder::new(data).map_err(|err| format!("Failed to decode \"{resolved}\": {err}"))?;
    if !decoder.advance_to_next_video_frame() || decoder.width() == 0 || decoder.height() == 0 {
        return Err(format!("Cinematic \"{resolved}\" contains no video frames"));
    }
    Ok(PreparedCinematic {
        name: resolved,
        decoder,
        audio_pcm,
    })
}

/// Starts reading / decoding `raw_name` on the [`IoTaskPool`] (inline without one); playback
/// begins in [`update_cinematic_playback_system`] once it is ready, so multi-megabyte `.roq`
/// files never stall the main thread.
fn start_cinematic(
    raw_name: &str,
    from_startup_intro: bool,
    state: &mut CinematicPlayerState,
    vfs: Option<Arc<Vfs>>,
    cvars: &CvarRegistry,
) {
    let name = raw_name.to_owned();
    let cvars = cvars.clone();
    let job = move || prepare_cinematic(&name, vfs.as_deref(), &cvars, from_startup_intro);
    let (task, ready) = match IoTaskPool::try_get() {
        Some(pool) => (Some(pool.spawn(async move { job() })), None),
        None => (None, Some(job())),
    };
    state.pending = Some(PendingCinematic {
        task,
        ready,
        from_startup_intro,
    });
}

/// Begins playback of a [`PreparedCinematic`].
fn begin_cinematic(
    prepared: PreparedCinematic,
    from_startup_intro: bool,
    commands: &mut Commands,
    state: &mut CinematicPlayerState,
    images: &mut Assets<Image>,
    music_writer: &mut MessageWriter<MusicCommand>,
    screen: Option<UiScreen>,
) {
    let PreparedCinematic {
        name: resolved,
        decoder,
        audio_pcm,
    } = prepared;

    stop_active_cinematic(commands, state, music_writer, screen, false, None);

    let image_handle = create_roq_bevy_image(
        images,
        decoder.width() as u32,
        decoder.height() as u32,
        decoder.current_frame_rgba(),
        false,
    );
    let frame_step = 1.0 / f32::from(decoder.frame_rate().max(1));

    if screen.is_some_and(is_menu_music_screen) {
        music_writer.write(MusicCommand::Stop { fade_out_ms: 0 });
        state.paused_menu_music = true;
    }

    info!(
        file = %resolved,
        width = decoder.width(),
        height = decoder.height(),
        fps = decoder.frame_rate(),
        has_audio = audio_pcm.is_some(),
        "Starting RoQ cinematic playback"
    );

    state.active = Some(ActiveCinematic {
        name: resolved,
        decoder,
        image_handle,
        elapsed_secs: 0.0,
        next_frame_time: frame_step,
        frames_presented: 1,
        audio_pcm,
        audio_entity: None,
        from_startup_intro,
    });
}

/// Polls the background cinematic load and starts playback (or reports the error).
fn poll_pending_cinematic(
    commands: &mut Commands,
    state: &mut CinematicPlayerState,
    images: &mut Assets<Image>,
    music_writer: &mut MessageWriter<MusicCommand>,
    screen: Option<UiScreen>,
) {
    let Some(pending) = state.pending.as_mut() else {
        return;
    };
    let result = match pending.ready.take() {
        Some(result) => result,
        None => match pending.task.as_mut().and_then(check_ready) {
            Some(result) => result,
            None => return,
        },
    };
    let from_startup_intro = pending.from_startup_intro;
    state.pending = None;
    match result {
        Ok(prepared) => {
            begin_cinematic(
                prepared,
                from_startup_intro,
                commands,
                state,
                images,
                music_writer,
                screen,
            );
            if from_startup_intro {
                state.intro_played = true;
            } else {
                state.command_started = true;
            }
        }
        Err(err) if from_startup_intro => {
            debug!(reason = %err, "Startup intro cinematic unavailable; proceeding to menu");
        }
        Err(err) => state.load_error = Some(err),
    }
}

fn stop_active_cinematic(
    commands: &mut Commands,
    state: &mut CinematicPlayerState,
    music_writer: &mut MessageWriter<MusicCommand>,
    screen: Option<UiScreen>,
    trigger_fade: bool,
    fade_trigger: Option<&mut MenuFadeTrigger>,
) {
    // Stopping also abandons a cinematic still loading in the background.
    if trigger_fade {
        state.pending = None;
    }
    let Some(active) = state.active.take() else {
        return;
    };
    if let Some(entity) = active.audio_entity
        && let Ok(mut ec) = commands.get_entity(entity)
    {
        ec.try_despawn();
    }
    if trigger_fade && let Some(trigger) = fade_trigger {
        trigger.pending = true;
    }
    if state.paused_menu_music {
        state.paused_menu_music = false;
        if screen.is_some_and(is_menu_music_screen) {
            music_writer.write(MusicCommand::Start {
                intro: MENU_MUSIC_TRACK.to_owned(),
                loop_track: MENU_MUSIC_TRACK.to_owned(),
                fade_in_ms: 400,
            });
        }
    }
    debug!(
        file = %active.name,
        frames = active.frames_presented,
        startup_intro = active.from_startup_intro,
        "Stopped RoQ cinematic playback"
    );
}

#[allow(clippy::too_many_arguments)]
fn handle_cinematic_commands_system(
    mut commands: Commands,
    mut local_cmds: MessageReader<LocalCommandEvent>,
    mut state: ResMut<CinematicPlayerState>,
    vfs: Option<Res<MapVfsResource>>,
    cvars: Res<CvarStore>,
    mut overlays: ResMut<UiOverlays>,
    mut console: ResMut<ConsoleState>,
    screen: Option<Res<State<UiScreen>>>,
    mut music_writer: MessageWriter<MusicCommand>,
    mut fade_trigger: Option<ResMut<MenuFadeTrigger>>,
) {
    let cur_screen = screen.as_deref().map(|s| *s.get());
    if state.command_started {
        state.command_started = false;
        overlays.show_console = false;
    }
    if state.load_error.is_some()
        && let Some(err) = state.load_error.take()
    {
        console.push_line(format!("^1{err}"));
    }
    for ev in local_cmds.read() {
        match ev.name().as_str() {
            "cinematic" => {
                if ev.0.argc() < 2 {
                    console.push_line("usage: cinematic <file.roq>");
                    continue;
                }
                let file = ev.0.argv(1);
                start_cinematic(
                    file,
                    false,
                    &mut state,
                    vfs.as_deref().map(|v| Arc::clone(&v.vfs)),
                    &cvars.0,
                );
            }
            "stopcinematic" => {
                stop_active_cinematic(
                    &mut commands,
                    &mut state,
                    &mut music_writer,
                    cur_screen,
                    true,
                    fade_trigger.as_deref_mut(),
                );
            }
            _ => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn startup_intro_cinematic_system(
    launch_cfg: Res<CinematicLaunchConfig>,
    mut state: ResMut<CinematicPlayerState>,
    mut cvars: ResMut<CvarStore>,
    vfs: Option<Res<MapVfsResource>>,
    config_state: Option<Res<ConfigState>>,
) {
    if state.intro_played {
        state.intro_played = false;
        let _ = cvars.0.set("com_introplayed", "1");
    }
    if state.intro_checked || state.is_playing() {
        return;
    }
    if launch_cfg.suppress_intro {
        state.intro_checked = true;
        return;
    }

    // Wait until game data is mounted and either configs finished loading (so archived
    // `com_introplayed` is restored) or initial profile setup is waiting on a fresh install.
    let data_ready = vfs.is_some()
        || cvars
            .0
            .get_str("fs_basepath")
            .is_some_and(|p| !p.trim().is_empty());
    if !data_ready {
        return;
    }
    if let Some(cfg) = config_state.as_deref()
        && !cfg.is_loaded()
        && !cfg.is_awaiting_initial_profile()
    {
        return;
    }

    let play = should_play_startup_intro(&cvars.0, launch_cfg.suppress_intro, state.intro_checked);
    state.intro_checked = true;
    if !play {
        return;
    }

    start_cinematic(
        DEFAULT_INTRO_CINEMATIC,
        true,
        &mut state,
        vfs.as_deref().map(|v| Arc::clone(&v.vfs)),
        &cvars.0,
    );
}

#[allow(clippy::too_many_arguments)]
fn update_cinematic_playback_system(
    mut commands: Commands,
    time: Res<Time<Real>>,
    keys: Option<Res<ButtonInput<KeyCode>>>,
    mouse: Option<Res<ButtonInput<MouseButton>>>,
    mut state: ResMut<CinematicPlayerState>,
    mut images: ResMut<Assets<Image>>,
    mut audio_samples: Option<ResMut<Assets<AudioSample>>>,
    sample_rate: Option<Res<SampleRate>>,
    screen: Option<Res<State<UiScreen>>>,
    mut music_writer: MessageWriter<MusicCommand>,
    mut fade_trigger: Option<ResMut<MenuFadeTrigger>>,
) {
    let cur_screen = screen.as_deref().map(|s| *s.get());
    let any_key = keys
        .as_deref()
        .is_some_and(|k| k.get_just_pressed().next().is_some());
    let any_mouse = mouse
        .as_deref()
        .is_some_and(|m| m.get_just_pressed().next().is_some());

    if state.pending.is_some() {
        poll_pending_cinematic(
            &mut commands,
            &mut state,
            &mut images,
            &mut music_writer,
            cur_screen,
        );
    }

    let mut finish = false;
    if let Some(active) = state.active.as_mut() {
        if should_skip_cinematic(active.frames_presented, any_key, any_mouse) {
            finish = true;
        } else {
            // Attach synchronized DPCM audio once Firewheel reports the output sample rate.
            if active.audio_entity.is_none()
                && let Some((channels, pcm)) = active.audio_pcm.take()
            {
                if let (Some(rate), Some(samples)) =
                    (sample_rate.as_deref(), audio_samples.as_deref_mut())
                {
                    let out_rate = rate.get();
                    if let Some(res) = RoqPcmAudio::new(pcm, channels, out_rate) {
                        let handle = samples.add(AudioSample::new(res, out_rate));
                        let entity = commands
                            .spawn((
                                EffectsBusPool,
                                SamplePlayer::new(handle).with_volume(SeedlingVolume::UNITY_GAIN),
                            ))
                            .id();
                        active.audio_entity = Some(entity);
                    }
                } else if active.elapsed_secs < 0.5 {
                    // Put back while waiting briefly for audio device startup.
                    active.audio_pcm = Some((channels, pcm));
                }
            }

            let dt = time.delta_secs().min(0.1);
            active.elapsed_secs += dt;
            let frame_step = 1.0 / f32::from(active.decoder.frame_rate().max(1));
            let mut decoded_any = false;
            let mut catchup = 0u32;
            while active.elapsed_secs >= active.next_frame_time && catchup < 4 {
                if active.decoder.advance_to_next_video_frame() {
                    active.next_frame_time += frame_step;
                    decoded_any = true;
                    catchup += 1;
                } else {
                    finish = true;
                    break;
                }
            }
            if !finish && catchup == 4 && active.elapsed_secs > active.next_frame_time {
                active.next_frame_time = active.elapsed_secs + frame_step;
            }
            if decoded_any {
                upload_roq_frame(
                    &mut images,
                    &active.image_handle,
                    active.decoder.width() as u32,
                    active.decoder.height() as u32,
                    active.decoder.current_frame_rgba(),
                );
            }
            active.frames_presented = active.frames_presented.saturating_add(1);
        }
    }

    if finish {
        stop_active_cinematic(
            &mut commands,
            &mut state,
            &mut music_writer,
            cur_screen,
            true,
            fade_trigger.as_deref_mut(),
        );
    }
}

/// Renders the active full-screen RoQ cinematic above all menu/egui windows with aspect-preserving
/// framing and black letterbox/pillarbox bars.
fn render_cinematic_overlay_system(mut contexts: EguiContexts, state: Res<CinematicPlayerState>) {
    let Some(active) = state.active.as_ref() else {
        return;
    };
    let tex_id = register_egui_image(&mut contexts, &active.image_handle);
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };

    let screen = ctx.content_rect();
    let aspect = cinematic_display_aspect(active.decoder.width(), active.decoder.height());
    let video_rect = fit_aspect_rect(screen, aspect);
    let elapsed = active.elapsed_secs;

    egui::Area::new(egui::Id::new("etgold_cinematic_overlay"))
        .fixed_pos(screen.min)
        .order(egui::Order::Foreground)
        .interactable(true)
        .show(ctx, |ui| {
            ui.allocate_rect(screen, egui::Sense::click());
            let painter = ui.painter();
            painter.rect_filled(screen, 0.0, egui::Color32::BLACK);
            painter.image(
                tex_id,
                video_rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );

            // Subtle skip hint that fades away after 3.5 seconds.
            if elapsed < 3.5 {
                let alpha = ((1.0 - (elapsed - 2.0).max(0.0) / 1.5).clamp(0.0, 1.0) * 175.0) as u8;
                if alpha > 4 {
                    painter.text(
                        egui::pos2(screen.right() - 18.0, screen.bottom() - 16.0),
                        egui::Align2::RIGHT_BOTTOM,
                        "Press any key or click to skip",
                        egui::FontId::proportional(13.0),
                        egui::Color32::from_rgba_unmultiplied(220, 212, 192, alpha),
                    );
                }
            }
        });
}
