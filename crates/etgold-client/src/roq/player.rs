//! Full-screen RoQ cinematic player: the startup intro (`video/etintro.roq`, gated by
//! `com_introplayed`), the `cinematic` / `stopcinematic` commands, synchronized DPCM audio, and
//! the letterboxed egui overlay.

use std::sync::Arc;

use bevy::prelude::*;
use bevy::tasks::futures::check_ready;
use bevy::tasks::{IoTaskPool, Task};
use bevy_egui::{EguiContexts, egui};
use bevy_seedling::context::SampleRate;
use bevy_seedling::prelude::{AudioSample, SamplePlayer, Volume as SeedlingVolume};
use etgold_cvar::CvarRegistry;
use etgold_vfs::Vfs;
use tracing::{debug, info};

use super::audio::{RoqPcmAudio, extract_roq_audio};
use super::decoder::RoqDecoder;
use super::{create_roq_bevy_image, load_roq_bytes, upload_roq_frame};
use crate::audio::buses::EffectsBusPool;
use crate::audio::{MENU_MUSIC_TRACK, MusicCommand, is_menu_music_screen};
use crate::cmd::{CommandRegistry, LocalCommandEvent};
use crate::config::ConfigState;
use crate::demo_play::{DemoPhase, DemoPlayback, VideoCapture};
use crate::render::MapVfsResource;
use crate::ui::menu_backdrop::MenuFadeTrigger;
use crate::ui::vfs_assets::register_egui_image;
use crate::ui::{ConsoleState, CvarStore, UiOverlays, UiScreen};

/// Stock Wolfenstein: Enemy Territory startup intro cinematic path.
const DEFAULT_INTRO_CINEMATIC: &str = "video/etintro.roq";

/// Launch flags governing whether the startup intro cinematic is suppressed (`--screenshot`,
/// `--map`, or direct `+map` / `+devmap` / `+connect` / `+demo` / `+democlip`).
#[derive(Resource, Debug, Clone, Copy)]
pub struct CinematicLaunchConfig {
    /// When `true`, skip the automatic `com_introplayed` startup intro.
    pub suppress_intro: bool,
}

impl Default for CinematicLaunchConfig {
    fn default() -> Self {
        let suppress = crate::ui::wizard::is_screenshot_launch()
            || std::env::args_os().any(|a| {
                a == "--map"
                    || a.eq_ignore_ascii_case("+map")
                    || a.eq_ignore_ascii_case("+devmap")
                    || a.eq_ignore_ascii_case("+connect")
                    || a.eq_ignore_ascii_case("+demo")
                    || a.eq_ignore_ascii_case("+democlip")
            });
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
    /// Decoded audio waiting for the audio device to report its sample rate.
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
    /// Cinematic being read / decoded off the main thread (#211).
    pending: Option<PendingCinematic>,
    /// Error of a `cinematic` command's background load, reported on the console.
    load_error: Option<String>,
    /// A `cinematic` command's playback started (closes the console).
    command_started: bool,
    /// The startup intro started playing (`com_introplayed 1`).
    intro_played: bool,
}

impl CinematicPlayerState {
    /// Returns `true` while a full-screen cinematic is playing (or starting).
    #[must_use]
    pub fn is_playing(&self) -> bool {
        self.active.is_some() || self.pending.is_some()
    }
}

#[cfg(test)]
impl CinematicPlayerState {
    pub(super) fn seed_active_for_test(
        &mut self,
        decoder: RoqDecoder,
        image_handle: Handle<Image>,
        audio_entity: Option<Entity>,
        from_startup_intro: bool,
        paused_menu_music: bool,
    ) {
        self.active = Some(ActiveCinematic {
            name: DEFAULT_INTRO_CINEMATIC.to_owned(),
            next_frame_time: decoder.frame_step(),
            decoder,
            image_handle,
            elapsed_secs: 0.0,
            frames_presented: 1,
            audio_pcm: None,
            audio_entity,
            from_startup_intro,
        });
        self.paused_menu_music = paused_menu_music;
    }

    pub(super) fn seed_pending_for_test(&mut self, decoder: RoqDecoder, from_startup_intro: bool) {
        self.pending = Some(PendingCinematic {
            task: None,
            ready: Some(Ok(PreparedCinematic {
                name: DEFAULT_INTRO_CINEMATIC.to_owned(),
                decoder,
                audio_pcm: None,
            })),
            from_startup_intro,
        });
    }

    pub(super) fn intro_checked(&self) -> bool {
        self.intro_checked
    }

    pub(super) fn intro_played(&self) -> bool {
        self.intro_played
    }
}

/// `.roq` read, all audio decoded and the first video frame decoded (#211).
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

/// Returns `true` when the startup intro cinematic (`video/etintro.roq`) should play.
pub(super) fn should_play_startup_intro(
    cvars: &CvarRegistry,
    suppress_intro: bool,
    already_checked: bool,
) -> bool {
    if already_checked || suppress_intro {
        return false;
    }
    cvars.get_i32("com_introplayed").unwrap_or(0) == 0
}

/// Returns `true` when demo playback (`Loading` / `Playing`) or video capture (`recording` or a
/// queued `democlip`) should suppress or abort the startup intro cinematic.
pub(super) fn demo_or_capture_suppresses_intro(
    demo: Option<&DemoPlayback>,
    capture: Option<&VideoCapture>,
) -> bool {
    let demo_active = matches!(
        demo.map(|d| &d.phase),
        Some(DemoPhase::Loading { .. } | DemoPhase::Playing)
    );
    let capture_active = capture.is_some_and(|c| c.recording() || c.clip.is_some());
    demo_active || capture_active
}

/// Returns `true` when the active cinematic should be painted over the 3D scene and UI.
pub(super) fn should_render_active_cinematic(
    state: &CinematicPlayerState,
    demo: Option<&DemoPlayback>,
    capture: Option<&VideoCapture>,
) -> bool {
    state.active.as_ref().is_some_and(|active| {
        !(active.from_startup_intro && demo_or_capture_suppresses_intro(demo, capture))
    })
}

/// Returns `true` when user input should skip the active cinematic.
///
/// Requires at least two presented frames so the Enter key used to run `cinematic <file>` in the
/// console cannot instantaneously skip frame 0.
pub(super) const fn should_skip_cinematic(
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
fn cinematic_display_aspect(width: usize, height: usize) -> f32 {
    if width == 0 || height == 0 || (width == height && width >= 256) {
        4.0 / 3.0
    } else {
        width as f32 / height as f32
    }
}

/// Fits a rectangle of `aspect` (`w / h`) centered inside `container` without cropping.
fn fit_aspect_rect(container: egui::Rect, aspect: f32) -> egui::Rect {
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

pub(super) fn register_cinematic_commands_system(registry: Option<ResMut<CommandRegistry>>) {
    if let Some(mut registry) = registry {
        registry.add_local(
            "cinematic",
            "Plays a RoQ cinematic video: cinematic <file.roq>",
        );
        registry.add_local("stopcinematic", "Stops the currently playing cinematic.");
    }
}

/// Reads `raw_name`, decodes all of its audio and its first video frame (worker side, #211).
/// The startup intro loads from base `etmain` only so mods cannot override it.
fn prepare_cinematic(
    raw_name: &str,
    vfs: Option<&Vfs>,
    cvars: &CvarRegistry,
    base_only: bool,
) -> CinematicLoadResult {
    let (resolved, bytes) = load_roq_bytes(raw_name, vfs, cvars, base_only)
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
        name,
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

    if screen.is_some_and(is_menu_music_screen) {
        music_writer.write(MusicCommand::Stop { fade_out_ms: 0 });
        state.paused_menu_music = true;
    }

    info!(
        file = %name,
        width = decoder.width(),
        height = decoder.height(),
        fps = decoder.frame_rate(),
        has_audio = audio_pcm.is_some(),
        "Starting RoQ cinematic playback"
    );

    state.active = Some(ActiveCinematic {
        name,
        image_handle,
        elapsed_secs: 0.0,
        next_frame_time: decoder.frame_step(),
        decoder,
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
    let Some(result) = pending
        .ready
        .take()
        .or_else(|| pending.task.as_mut().and_then(check_ready))
    else {
        return;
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

/// Stops the active cinematic, restoring paused menu music. A user-facing stop
/// (`trigger_fade`) also abandons a cinematic still loading and fades the menu in.
fn stop_active_cinematic(
    commands: &mut Commands,
    state: &mut CinematicPlayerState,
    music_writer: &mut MessageWriter<MusicCommand>,
    screen: Option<UiScreen>,
    trigger_fade: bool,
    fade_trigger: Option<&mut MenuFadeTrigger>,
) {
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

/// Aborts any pending or active startup intro cinematic without fading in the menu or restarting
/// menu music (used when demo playback or video capture takes over).
fn stop_startup_intro_cinematic(
    commands: &mut Commands,
    state: &mut CinematicPlayerState,
    music_writer: &mut MessageWriter<MusicCommand>,
) {
    if state.pending.as_ref().is_some_and(|p| p.from_startup_intro) {
        state.pending = None;
    }
    if state.active.as_ref().is_some_and(|a| a.from_startup_intro) {
        state.paused_menu_music = false;
        stop_active_cinematic(commands, state, music_writer, None, false, None);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn handle_cinematic_commands_system(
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
    if let Some(err) = state.load_error.take() {
        console.push_line(format!("^1{err}"));
    }
    for ev in local_cmds.read() {
        match ev.name().as_str() {
            "cinematic" => {
                if ev.0.argc() < 2 {
                    console.push_line("usage: cinematic <file.roq>");
                    continue;
                }
                start_cinematic(
                    ev.0.argv(1),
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

pub(super) fn startup_intro_cinematic_system(
    launch_cfg: Res<CinematicLaunchConfig>,
    mut state: ResMut<CinematicPlayerState>,
    mut cvars: ResMut<CvarStore>,
    vfs: Option<Res<MapVfsResource>>,
    config_state: Option<Res<ConfigState>>,
    demo: Option<Res<DemoPlayback>>,
    capture: Option<Res<VideoCapture>>,
) {
    if state.intro_played {
        state.intro_played = false;
        let _ = cvars.0.set("com_introplayed", "1");
    }
    if state.intro_checked || state.is_playing() {
        return;
    }
    if launch_cfg.suppress_intro
        || demo_or_capture_suppresses_intro(demo.as_deref(), capture.as_deref())
    {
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
    if config_state.as_deref().is_some_and(|cfg| !cfg.is_loaded()) {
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
pub(super) fn update_cinematic_playback_system(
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
    demo: Option<Res<DemoPlayback>>,
    capture: Option<Res<VideoCapture>>,
) {
    let cur_screen = screen.as_deref().map(|s| *s.get());
    if demo_or_capture_suppresses_intro(demo.as_deref(), capture.as_deref()) {
        state.intro_checked = true;
        stop_startup_intro_cinematic(&mut commands, &mut state, &mut music_writer);
    }
    if state.pending.is_some() {
        poll_pending_cinematic(
            &mut commands,
            &mut state,
            &mut images,
            &mut music_writer,
            cur_screen,
        );
    }
    let Some(active) = state.active.as_mut() else {
        return;
    };

    let any_key = keys
        .as_deref()
        .is_some_and(|k| k.get_just_pressed().next().is_some());
    let any_mouse = mouse
        .as_deref()
        .is_some_and(|m| m.get_just_pressed().next().is_some());
    let mut finish = should_skip_cinematic(active.frames_presented, any_key, any_mouse);
    if !finish {
        // Attach the DPCM audio once Firewheel reports the output sample rate.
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
                // Keep waiting briefly for audio device startup.
                active.audio_pcm = Some((channels, pcm));
            }
        }

        active.elapsed_secs += time.delta_secs().min(0.1);
        let frame_step = active.decoder.frame_step();
        let mut catchup = 0u32;
        while active.elapsed_secs >= active.next_frame_time && catchup < 4 {
            if !active.decoder.advance_to_next_video_frame() {
                finish = true;
                break;
            }
            active.next_frame_time += frame_step;
            catchup += 1;
        }
        if !finish && catchup == 4 && active.elapsed_secs > active.next_frame_time {
            active.next_frame_time = active.elapsed_secs + frame_step;
        }
        if catchup > 0 {
            upload_roq_frame(&mut images, &active.image_handle, &active.decoder);
        }
        active.frames_presented = active.frames_presented.saturating_add(1);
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

/// Renders the active cinematic above all menu/egui windows with aspect-preserving framing and
/// black letterbox/pillarbox bars.
pub(super) fn render_cinematic_overlay_system(
    mut contexts: EguiContexts,
    state: Res<CinematicPlayerState>,
    demo: Option<Res<DemoPlayback>>,
    capture: Option<Res<VideoCapture>>,
) {
    if !should_render_active_cinematic(&state, demo.as_deref(), capture.as_deref()) {
        return;
    }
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

            // Skip hint, fading out between 2.0 s and 3.5 s.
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
