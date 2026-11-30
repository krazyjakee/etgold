//! Demo playback with ET:Legacy controls (#99) and video capture from demos (#105).
//!
//! - [`player`]: `demo`, the playback clock (`timescale`, `pausedemo`, `timedemo`), seeking
//!   (`seek`, `seekservertime`, `seekend`, `seeknext`, `seekprev`, `rewind`, `fastforward`) on
//!   top of [`etgold_net::DemoReader`] rewind keyframes (`cl_maxRewindBackups`), and the demo
//!   `freecam`. Playback replaces the live connection and drives the same cgame and
//!   presentation systems.
//! - [`ui`]: the timeline / control bar, demo keys and the demo browser (`demobrowser`).
//! - [`video`]: `cl_avidemo`, `video`, `video-pipe`, `stopvideo`, `wav_record`,
//!   `wav_stoprecord`, and `democlip`.

pub mod player;
pub mod ui;
pub mod video;

use bevy::ecs::system::SystemChangeTick;
use bevy::prelude::*;
use bevy_egui::EguiPrimaryContextPass;
use bevy_seedling::prelude::RegisterNode;
use etgold_cvar::{CmdArgs, CvarFlags, CvarRegistry};
use etgold_net::{DemoReader, demo_extension, demo_relative_path, read_demo_messages};

use etgold_vfs::normalize_map_name;

use crate::audio::{AudioVfs, ClearLoopingSoundsEvent, MusicCommand};
use crate::bridge::cgame_cmds::register_cgame_commands_system;
use crate::bridge::net_loop;
use crate::bridge::{ClientGameSession, world};
use crate::cmd::{CmdSystems, CommandRegistry, LocalCommandEvent, home_game_dir};
use crate::render::{
    FreeCamController, LoadMapRequest, MapVfsResource, bevy_to_et_pos, et_to_bevy_pos,
};
use crate::ui::{ConsoleState, CvarStore, UiScreen};

pub use player::{DemoClock, DemoPhase, DemoPlayback, EffectStamp, clamp_timescale};
pub use ui::DemoUiState;
pub use video::{AudioTap, CaptureTapNode, FrameStepper, VideoCapture, wav_header};

/// Commands owned by this module (`cl_demo.c`, `cl_main.c`, `cg_consolecmds.c`).
pub const DEMO_COMMANDS: &[(&str, &str)] = &[
    ("demo", "Plays a demo: demo <demoname>"),
    ("stopdemo", "Stops demo playback."),
    ("pausedemo", "Pauses / resumes demo playback."),
    ("demo_pause", "Pauses / resumes demo playback."),
    ("seek", "Seeks to <seconds> from the start of the demo."),
    (
        "demo_seek",
        "Seeks to <seconds> from the start of the demo.",
    ),
    ("seekservertime", "Seeks to server time <milliseconds>."),
    ("seekend", "Seeks to <seconds> before the end of the demo."),
    ("seeknext", "Seeks to the next snapshot."),
    ("seekprev", "Seeks to the previous snapshot."),
    ("rewind", "Rewinds the demo by <seconds>."),
    ("fastforward", "Fast-forwards the demo by <seconds>."),
    ("ffwd", "Fast-forwards the demo by <seconds>."),
    ("freecam", "Toggles the free camera during demo playback."),
    (
        "freecamsetpos",
        "Moves the free camera: freecamsetpos <x> <y> <z>",
    ),
    ("freecamgetpos", "Prints the camera position."),
    ("demobrowser", "Opens the demo browser."),
    (
        "video",
        "Records a video from the demo: video [name|$demo] [fps]",
    ),
    (
        "video-pipe",
        "Records a video through ffmpeg: video-pipe [name|$demo] [fps]",
    ),
    ("stopvideo", "Stops video recording."),
    (
        "wav_record",
        "Records the game audio to wav/<name>.wav: wav_record [name]",
    ),
    ("wav_stoprecord", "Stops wav recording."),
    (
        "democlip",
        "Records part of a demo: democlip <demo> <start> <length> <name> [fps] [avi|dm]",
    ),
];

/// Bevy plugin for demo playback, the demo UI and video capture.
pub struct EtDemoPlaybackPlugin;

impl Plugin for EtDemoPlaybackPlugin {
    fn build(&self, app: &mut App) {
        // The `wav_record` / video audio tap needs the Firewheel graph (`EtAudioPlugin`, added
        // first); without an audio backend (headless apps) there is no main bus to tap.
        if app.is_plugin_added::<bevy_seedling::SeedlingCorePlugin>() {
            app.register_simple_node::<CaptureTapNode>();
        }
        // Captured frames wait for the render world's pipeline cache (see
        // [`video::CapturePipelinesReady`]).
        let pipelines = video::CapturePipelinesReady::default();
        if let Some(render_app) = app.get_sub_app_mut(bevy::render::RenderApp) {
            render_app.insert_resource(pipelines.clone()).add_systems(
                bevy::render::Render,
                video::track_capture_pipelines_system.in_set(bevy::render::RenderSystems::Cleanup),
            );
        }
        app.insert_resource(pipelines)
            .init_resource::<DemoPlayback>()
            .init_resource::<VideoCapture>()
            .init_resource::<AudioTap>()
            .init_resource::<DemoUiState>()
            .add_systems(
                Startup,
                register_demo_commands_system.after(register_cgame_commands_system),
            )
            .add_systems(
                PreUpdate,
                player::demo_advance_system.after(net_loop::net_receive_system),
            )
            .add_systems(
                Update,
                (
                    ui::release_cursor_for_demo_bar_system
                        .after(crate::ui::ingame_menu::release_gameplay_input_system)
                        .after(crate::ui::debriefing::release_cursor_for_panels_system)
                        .after(crate::ui::hud_editor::release_cursor_while_editing_system)
                        .before(crate::input::InputSets::Gate),
                    ui::demo_keys_system.before(CmdSystems::Execute),
                    demo_command_system.after(CmdSystems::Execute),
                    player::demo_loading_system.after(demo_command_system),
                    player::demo_exit_cleanup_system
                        .after(demo_command_system)
                        .after(player::demo_loading_system)
                        .before(crate::audio::runtime::drive_music),
                    video::connect_audio_tap_system,
                ),
            )
            .add_systems(
                PostUpdate,
                (
                    player::demo_frame_system
                        .after(net_loop::net_frame_system)
                        .before(net_loop::route_cgame_output_system),
                    player::demo_freecam_system.after(world::sync_live_camera_system),
                    video::video_frame_system
                        .after(player::demo_frame_system)
                        .after(world::sync_live_camera_system),
                ),
            )
            .add_systems(
                EguiPrimaryContextPass,
                (ui::demo_timeline_system, ui::demo_browser_system),
            );
    }
}

/// Registers the commands and the `cl_demo.c` / `cl_main.c` cvars.
fn register_demo_commands_system(
    registry: Option<ResMut<CommandRegistry>>,
    mut cvars: ResMut<CvarStore>,
) {
    if let Some(mut registry) = registry {
        for (name, desc) in DEMO_COMMANDS {
            registry.remove(name);
            let completion: Option<crate::cmd::CompletionHook> = if *name == "demo" {
                Some(crate::cmd::complete::complete_demo_name)
            } else {
                None
            };
            registry.add_with_completion(
                name,
                desc,
                crate::cmd::registry::dispatch_local_command,
                completion,
            );
        }
    }
    register_demo_cvars(&mut cvars.0);
}

/// Demo and video cvars.
pub fn register_demo_cvars(reg: &mut CvarRegistry) {
    let _ = reg.register("timescale", "1", CvarFlags::TEMP | CvarFlags::CHEAT);
    let _ = reg.register("timedemo", "0", CvarFlags::TEMP);
    // Vanilla 2.60b `CVAR_TEMP`: classic `toggle cl_freezeDemo` binds pause playback.
    let _ = reg.register("cl_freezeDemo", "0", CvarFlags::TEMP);
    let backups = etgold_net::DEFAULT_MAX_REWIND_BACKUPS.to_string();
    let _ = reg.register("cl_maxRewindBackups", &backups, CvarFlags::ARCHIVE_ND);
    let _ = reg.register("demo_drawTimeline", "1", CvarFlags::ARCHIVE);
    let _ = reg.register("cl_avidemo", "0", CvarFlags::TEMP | CvarFlags::PROTECTED);
    let _ = reg.register(
        "cl_forceavidemo",
        "0",
        CvarFlags::TEMP | CvarFlags::PROTECTED,
    );
    let rate = video::DEFAULT_AVI_FRAME_RATE.to_string();
    let _ = reg.register("cl_aviFrameRate", &rate, CvarFlags::ARCHIVE);
    let _ = reg.register(
        "cl_aviPipeFormat",
        video::DEFAULT_PIPE_FORMAT,
        CvarFlags::ARCHIVE | CvarFlags::PROTECTED,
    );
    let _ = reg.register(
        "cl_aviPipeExtension",
        video::DEFAULT_PIPE_EXTENSION,
        CvarFlags::ARCHIVE | CvarFlags::PROTECTED,
    );
}

/// Seconds argument: a number, or a cvar name holding one (`CL_Rewind_f`).
#[must_use]
pub fn parse_seconds(arg: &str, cvars: &CvarRegistry) -> Option<f64> {
    arg.trim()
        .parse::<f64>()
        .ok()
        .or_else(|| cvars.get_f32(arg).map(f64::from))
        .filter(|v| v.is_finite())
}

/// `CL_DemoClipTimeToMs`: seconds, or ticks with a leading `t` at `sv_fps`.
#[must_use]
pub fn clip_time_to_ms(arg: &str, sv_fps: i32) -> Option<i32> {
    let (value, scale) = match arg.strip_prefix(['t', 'T']) {
        Some(ticks) => (
            ticks,
            1000.0 / f64::from(if sv_fps > 0 { sv_fps } else { 20 }),
        ),
        None => (arg, 1000.0),
    };
    let v = value.trim().parse::<f64>().ok().filter(|v| v.is_finite())?;
    Some(
        (v * scale + 0.5)
            .floor()
            .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32,
    )
}

/// Strips a trailing `.dm_84` from a user-typed demo name.
#[must_use]
pub fn bare_demo_name(name: &str) -> &str {
    let ext = format!(".{}", demo_extension());
    let n = name.trim();
    if n.len() > ext.len() && n[n.len() - ext.len()..].eq_ignore_ascii_case(&ext) {
        &n[..n.len() - ext.len()]
    } else {
        n
    }
}

/// Finds and scans `demos/<name>.dm_84`: the homepath first, then the VFS.
pub fn open_demo(
    session: &ClientGameSession,
    cvars: &CvarRegistry,
    name: &str,
) -> Result<DemoReader, String> {
    let name = bare_demo_name(name);
    let rel = demo_relative_path(name).map_err(|e| format!("^1demo: {e}"))?;
    let rel_str = rel.to_string_lossy().replace('\\', "/");
    let home = home_game_dir(cvars)
        .map(|d| d.join(&rel))
        .filter(|p| p.is_file());
    let bytes = match home {
        Some(path) => {
            std::fs::read(&path).map_err(|e| format!("^1demo: {}: {e}", path.display()))?
        }
        None => session
            .vfs
            .as_deref()
            .and_then(|vfs| vfs.read_bytes(&rel_str).ok())
            .ok_or_else(|| format!("^1Can't find {rel_str}"))?,
    };
    let records = read_demo_messages(&bytes);
    // Vanilla 2.60b and ET:Legacy demos differ in high-ASCII string handling.
    let profile = DemoReader::detect_profile(&records);
    DemoReader::from_records(records, profile, rewind_backups(cvars))
        .map_err(|e| format!("^1demo: {rel_str}: {e}"))
}

/// `cl_maxRewindBackups`: `<= 0` means the default (`CL_PlayDemo_f`), capped at
/// [`etgold_net::MAX_REWIND_BACKUPS`].
#[must_use]
pub fn rewind_backups(cvars: &CvarRegistry) -> usize {
    cvars
        .get_i32("cl_maxRewindBackups")
        .and_then(|v| usize::try_from(v).ok())
        .filter(|&v| v > 0)
        .unwrap_or(etgold_net::DEFAULT_MAX_REWIND_BACKUPS)
        .min(etgold_net::MAX_REWIND_BACKUPS)
}

/// Writers and resources the command handlers need.
struct Outputs<'a, 'w, 's, 'wm, 'wa, 'w1, 'w2, 'w3> {
    stamp: player::EffectStamp,
    commands: &'a mut Commands<'w, 's>,
    map_vfs: Option<&'a mut ResMut<'wm, MapVfsResource>>,
    audio_vfs: Option<&'a mut ResMut<'wa, AudioVfs>>,
    music: &'a mut MessageWriter<'w1, MusicCommand>,
    load_map: &'a mut MessageWriter<'w2, LoadMapRequest>,
    clear_sounds: &'a mut MessageWriter<'w3, ClearLoopingSoundsEvent>,
}

fn seek_to(
    demo: &mut DemoPlayback,
    session: &mut ClientGameSession,
    cvars: &CvarRegistry,
    target: i32,
    out: &mut Outputs<'_, '_, '_, '_, '_, '_, '_, '_>,
) -> Option<String> {
    if demo.phase != DemoPhase::Playing {
        return Some("not playing demo can't seek".to_owned());
    }
    match demo.seek(session, cvars, target) {
        Ok(mut effects) => {
            player::emit_effects(
                &mut effects,
                demo,
                out.stamp,
                player::DemoVfsTargets {
                    commands: out.commands,
                    vfs_slot: &mut session.vfs,
                    map_vfs: out.map_vfs.as_deref_mut(),
                    audio_vfs: out.audio_vfs.as_deref_mut(),
                },
                out.music,
                out.load_map,
            );
            out.clear_sounds.write(ClearLoopingSoundsEvent);
            effects.ended.map(|_| "demo: reached the end".to_owned())
        }
        Err(err) => Some(format!("^1seek: {err}")),
    }
}

/// `democlip <demo> <start> <length> <name> [fps] [avi|dm]`.
#[allow(clippy::too_many_arguments)]
fn democlip_command(
    args: &CmdArgs,
    demo: &mut DemoPlayback,
    session: &mut ClientGameSession,
    cvars: &mut CvarRegistry,
    capture: &mut VideoCapture,
    now: f64,
    out: &mut Outputs<'_, '_, '_, '_, '_, '_, '_, '_>,
) -> Vec<String> {
    let argc = args.argc();
    if !(5..=7).contains(&argc) {
        return vec![
            "usage: democlip <demo> <start> <length> <name> [fps] [avi|dm]".to_owned(),
            "  start and length are in seconds, or in ticks with a leading t (t1200)".to_owned(),
            "  fps defaults to cl_aviFrameRate; avi writes images + wav, dm writes a .dm_84"
                .to_owned(),
        ];
    }
    let mut fps = cvars
        .get_i32("cl_aviFrameRate")
        .unwrap_or(video::DEFAULT_AVI_FRAME_RATE);
    let (mut images, mut export) = (false, false);
    for i in 5..argc {
        match args.argv(i).to_ascii_lowercase().as_str() {
            "avi" => images = true,
            "dm" | "demo" => export = true,
            n => fps = n.parse().unwrap_or(0),
        }
    }
    if !(1..=1000).contains(&fps) {
        return vec!["^1democlip: fps must be 1 to 1000".to_owned()];
    }
    let demo_name = args.argv(1).to_owned();
    let clip_name = args.argv(4).to_owned();
    let reader = match open_demo(session, cvars, &demo_name) {
        Ok(r) => r,
        Err(e) => return vec![e],
    };
    let info = reader.info().clone();
    let (Some(start_ms), Some(length_ms)) = (
        clip_time_to_ms(args.argv(2), info.sv_fps),
        clip_time_to_ms(args.argv(3), info.sv_fps),
    ) else {
        return vec!["^1democlip: bad start or length".to_owned()];
    };
    let start = info.first_server_time.saturating_add(start_ms);
    if start_ms < 0 || length_ms <= 0 || start >= info.last_server_time {
        return vec![format!(
            "^1democlip: the clip must start inside the demo ({:.1} s long) and have a length",
            f64::from(info.duration_ms()) / 1000.0
        )];
    }
    if export {
        let Some(game_dir) = home_game_dir(cvars) else {
            return vec!["^1democlip: fs_homepath is not set".to_owned()];
        };
        let rel = match demo_relative_path(bare_demo_name(&clip_name)) {
            Ok(rel) => rel,
            Err(e) => return vec![format!("^1democlip: {e}")],
        };
        let bytes = match reader.clip(start, start.saturating_add(length_ms)) {
            Ok(b) => b,
            Err(e) => return vec![format!("^1democlip: {e}")],
        };
        let path = game_dir.join(&rel);
        let written = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&path, &bytes));
        return vec![match written {
            Ok(()) => format!("democlip: wrote {} ({} bytes)", rel.display(), bytes.len()),
            Err(e) => format!("^1democlip: {e}"),
        }];
    }
    // Demo playback is a local cheat session (`timescale`, freecam) like `devmap`.
    crate::cmd::exec::set_local_cheats(cvars, true);
    let _ = cvars.set("timescale", "1");
    let _ = cvars.force_set("cl_freezeDemo", "0");
    let _ = cvars.set("cl_aviFrameRate", &fps.to_string());
    match demo.start(session, cvars, reader, bare_demo_name(&demo_name), now) {
        Ok(mut effects) => {
            player::emit_effects(
                &mut effects,
                demo,
                out.stamp,
                player::DemoVfsTargets {
                    commands: out.commands,
                    vfs_slot: &mut session.vfs,
                    map_vfs: out.map_vfs.as_deref_mut(),
                    audio_vfs: out.audio_vfs.as_deref_mut(),
                },
                out.music,
                out.load_map,
            );
        }
        Err(e) => return vec![e],
    }
    let frames = ((f64::from(length_ms) * f64::from(fps) / 1000.0 + 0.5).floor() as u64).max(1);
    capture.clip = Some(video::ClipJob {
        start_time: Some(start),
        start_ms,
        frames,
        name: clip_name,
        fps,
        images,
        recording: false,
    });
    Vec::new()
}

/// Runs the demo / video commands, then starts a pending `democlip` once its demo plays.
#[allow(clippy::too_many_arguments)]
fn demo_command_system(
    time: Res<Time<Real>>,
    ticks: SystemChangeTick,
    mut local: MessageReader<LocalCommandEvent>,
    mut demo: ResMut<DemoPlayback>,
    mut session: ResMut<ClientGameSession>,
    mut cvars: ResMut<CvarStore>,
    mut console: ResMut<ConsoleState>,
    mut capture: ResMut<VideoCapture>,
    tap: Res<AudioTap>,
    mut ui_state: ResMut<DemoUiState>,
    (mut commands, mut map_vfs, mut audio_vfs): (
        Commands,
        Option<ResMut<MapVfsResource>>,
        Option<ResMut<AudioVfs>>,
    ),
    (mut music, mut load_map, mut clear_sounds): (
        MessageWriter<MusicCommand>,
        MessageWriter<LoadMapRequest>,
        MessageWriter<ClearLoopingSoundsEvent>,
    ),
    mut next_screen: ResMut<NextState<UiScreen>>,
    mut cameras: Query<&mut Transform, With<FreeCamController>>,
) {
    let now = time.elapsed_secs_f64();
    let demo = &mut *demo;
    let session = &mut *session;
    let capture = &mut *capture;
    let mut out = Outputs {
        stamp: player::EffectStamp {
            tick: ticks.this_run(),
            now_secs: now,
        },
        commands: &mut commands,
        map_vfs: map_vfs.as_mut(),
        audio_vfs: audio_vfs.as_mut(),
        music: &mut music,
        load_map: &mut load_map,
        clear_sounds: &mut clear_sounds,
    };

    for ev in local.read() {
        let args = &ev.0;
        let name = ev.name();
        let playing = demo.active();
        let not_playing = || vec![format!("not playing demo can't {name}")];
        let lines: Vec<String> = match name.as_str() {
            "demo" => {
                if args.argc() != 2 {
                    vec!["demo <demoname>".to_owned()]
                } else {
                    let demo_name = bare_demo_name(args.argv(1)).to_owned();
                    match open_demo(session, &cvars.0, &demo_name) {
                        Ok(reader) => {
                            let info = reader.info().clone();
                            // Demo speed controls (`timescale`) are cheat-protected.
                            crate::cmd::exec::set_local_cheats(&mut cvars.0, true);
                            let _ = cvars.0.force_set("cl_freezeDemo", "0");
                            match demo.start(session, &cvars.0, reader, &demo_name, now) {
                                Ok(mut effects) => {
                                    player::emit_effects(
                                        &mut effects,
                                        demo,
                                        out.stamp,
                                        player::DemoVfsTargets {
                                            commands: out.commands,
                                            vfs_slot: &mut session.vfs,
                                            map_vfs: out.map_vfs.as_deref_mut(),
                                            audio_vfs: out.audio_vfs.as_deref_mut(),
                                        },
                                        out.music,
                                        out.load_map,
                                    );
                                    out.clear_sounds.write(ClearLoopingSoundsEvent);
                                    vec![format!(
                                        "Playing demo {demo_name} ({}, {:.1} s)",
                                        normalize_map_name(&info.map),
                                        f64::from(info.duration_ms()) / 1000.0
                                    )]
                                }
                                Err(e) => vec![e],
                            }
                        }
                        Err(e) => vec![e],
                    }
                }
            }
            "disconnect" | "stopdemo" => {
                if playing {
                    player::finish_demo(demo, session, &mut console, &mut next_screen, "");
                }
                Vec::new()
            }
            "pausedemo" | "demo_pause" => {
                if playing {
                    demo.paused = !demo.paused;
                    let _ = cvars
                        .0
                        .force_set("cl_freezeDemo", if demo.paused { "1" } else { "0" });
                }
                Vec::new()
            }
            "seek" | "demo_seek" | "seekservertime" | "seekend" | "rewind" | "fastforward"
            | "ffwd" => {
                if !playing {
                    not_playing()
                } else if args.argc() < 2 {
                    vec![format!("usage: {name} <time in seconds>")]
                } else if let (Some(v), Some((first, last))) =
                    (parse_seconds(args.argv(1), &cvars.0), demo.timeline())
                {
                    // Relative to the map being played; each map change restarts the time.
                    let ms = (v * 1000.0).round() as i32;
                    let now_t = demo.clock.server_time();
                    let target = match name.as_str() {
                        "seekservertime" => v.round() as i32,
                        "seekend" => last.saturating_sub(ms),
                        "rewind" => now_t.saturating_sub(ms),
                        "fastforward" | "ffwd" => now_t.saturating_add(ms),
                        _ => first.saturating_add(ms),
                    };
                    seek_to(demo, session, &cvars.0, target, &mut out)
                        .into_iter()
                        .collect()
                } else {
                    vec![format!("usage: {name} <time in seconds>")]
                }
            }
            "seeknext" | "seekprev" => {
                if playing {
                    let now_t = demo.clock.server_time();
                    let fps = demo.info().map_or(20, |i| i.sv_fps.max(1));
                    let target = if name == "seeknext" {
                        demo.reader
                            .as_ref()
                            .and_then(DemoReader::snap_server_time)
                            .filter(|&t| t > now_t)
                            .unwrap_or(now_t.saturating_add(1000 / fps))
                    } else {
                        now_t.saturating_sub(1000 / fps)
                    };
                    seek_to(demo, session, &cvars.0, target, &mut out)
                        .into_iter()
                        .collect()
                } else {
                    not_playing()
                }
            }
            "freecam" => {
                if playing {
                    demo.freecam = !demo.freecam;
                    demo.freecam_toggled = demo.freecam;
                    vec![format!(
                        "freecam {}",
                        if demo.freecam { "ON" } else { "OFF" }
                    )]
                } else {
                    vec!["freecam is only available during demo playback".to_owned()]
                }
            }
            "freecamsetpos" => {
                let pos: Vec<f32> = (1..4).filter_map(|i| args.argv(i).parse().ok()).collect();
                if !playing {
                    vec!["freecam is only available during demo playback".to_owned()]
                } else if let &[x, y, z] = pos.as_slice() {
                    if !demo.freecam {
                        demo.freecam = true;
                        demo.freecam_toggled = true;
                    }
                    for mut t in &mut cameras {
                        t.translation = et_to_bevy_pos(glam::Vec3::new(x, y, z));
                    }
                    Vec::new()
                } else {
                    vec!["usage: freecamsetpos <x> <y> <z>".to_owned()]
                }
            }
            "freecamgetpos" => cameras
                .iter()
                .next()
                .map(|t| {
                    let p = bevy_to_et_pos(t.translation);
                    vec![format!("freecam origin: {:.0} {:.0} {:.0}", p.x, p.y, p.z)]
                })
                .unwrap_or_default(),
            "demobrowser" => {
                ui_state.show_browser = true;
                ui_state.dirty = true;
                Vec::new()
            }
            "video" | "video-pipe" => video::video_command(capture, demo, &tap, &mut cvars.0, args),
            "stopvideo" => {
                let _ = cvars.0.set("cl_avidemo", "0");
                if capture.stop_session(now) {
                    out.clear_sounds.write(ClearLoopingSoundsEvent);
                }
                Vec::new()
            }
            "wav_record" => vec![video::wav_record_command(capture, &tap, &cvars.0, args)],
            "wav_stoprecord" => vec![video::wav_stop(capture, &cvars.0)],
            "democlip" => {
                democlip_command(args, demo, session, &mut cvars.0, capture, now, &mut out)
            }
            _ => Vec::new(),
        };
        for line in lines {
            console.push_line(line);
        }
    }

    // `democlip`: once the demo plays, seek to the start and record.
    let pending = capture
        .clip
        .as_ref()
        .filter(|c| !c.recording && demo.phase == DemoPhase::Playing)
        .cloned();
    if let Some(clip) = pending {
        let target = demo
            .info()
            .map_or(0, |i| i.first_server_time)
            .saturating_add(clip.start_ms);
        if let Some(line) = seek_to(demo, session, &cvars.0, target, &mut out) {
            console.push_line(line);
        }
        match video::start_video(
            capture,
            demo,
            &tap,
            &cvars.0,
            Some(clip.name.as_str()),
            clip.fps,
            !clip.images,
        ) {
            Ok(line) => {
                console.push_line(format!("democlip: {line}"));
                if let Some(c) = capture.clip.as_mut() {
                    c.recording = true;
                }
            }
            Err(err) => {
                console.push_line(err);
                capture.clip = None;
            }
        }
    }
}

/// Where `demo <name>` looks in the homepath.
#[must_use]
pub fn home_demo_path(cvars: &CvarRegistry, name: &str) -> Option<std::path::PathBuf> {
    let rel = demo_relative_path(bare_demo_name(name)).ok()?;
    home_game_dir(cvars).map(|d| d.join(rel))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_arguments() {
        let mut cvars = CvarRegistry::new();
        let _ = cvars.register("myjump", "12.5", CvarFlags::TEMP);
        assert_eq!(parse_seconds("10", &cvars), Some(10.0));
        assert_eq!(parse_seconds("myjump", &cvars), Some(12.5));
        assert_eq!(parse_seconds("nope", &cvars), None);
        assert_eq!(clip_time_to_ms("2.5", 20), Some(2500));
        assert_eq!(clip_time_to_ms("t1200", 20), Some(60_000));
        assert_eq!(clip_time_to_ms("T30", 0), Some(1500));
        assert_eq!(clip_time_to_ms("x", 20), None);
    }

    #[test]
    fn demo_names() {
        assert_eq!(bare_demo_name("demo0001.dm_84"), "demo0001");
        assert_eq!(bare_demo_name("2026-11/a.DM_84"), "2026-11/a");
        assert_eq!(bare_demo_name(" x "), "x");
        let mut cvars = CvarRegistry::new();
        assert!(home_demo_path(&cvars, "a").is_none());
        let _ = cvars.register("fs_homepath", "/tmp/h", CvarFlags::TEMP);
        assert_eq!(
            home_demo_path(&cvars, "a.dm_84"),
            Some(std::path::PathBuf::from("/tmp/h/etmain/demos/a.dm_84"))
        );
        assert!(home_demo_path(&cvars, "../../x").is_none());
    }

    #[test]
    fn cvars_register_with_etlegacy_defaults() {
        let mut reg = CvarRegistry::new();
        register_demo_cvars(&mut reg);
        assert_eq!(reg.get_f32("timescale"), Some(1.0));
        assert_eq!(reg.get_i32("cl_aviFrameRate"), Some(25));
        assert_eq!(reg.get_str("cl_aviPipeExtension"), Some("mp4"));
        assert_eq!(reg.get_i32("cl_maxRewindBackups"), Some(12));
        // Vanilla `CVAR_TEMP`: `toggle cl_freezeDemo` binds must be able to write it.
        assert!(reg.set("cl_freezeDemo", "1").is_ok());
        assert_eq!(reg.get_i32("cl_freezeDemo"), Some(1));
        assert_eq!(rewind_backups(&reg), 12);
        let _ = reg.set("cl_maxRewindBackups", "0");
        assert_eq!(rewind_backups(&reg), etgold_net::DEFAULT_MAX_REWIND_BACKUPS);
        let _ = reg.set("cl_maxRewindBackups", "1000000");
        assert_eq!(rewind_backups(&reg), etgold_net::MAX_REWIND_BACKUPS);
    }
}
