//! Persistent `--watch` hot-reload session, scriptable stdin / Unix-socket control channel,
//! `<out>/last.json` atomic status writer, and idle frame pacing.

use std::time::Duration;

use bevy::prelude::*;
use etgold_cgame::SceneBrushOverride;
use etgold_cgame::scene_plan::MAX_SCENE_FILE_BYTES;
use etgold_vfs::VfsConfig;
use tracing::info;

use self::control::{
    BrushControlAction, ControlCommand, StateControlCmd, WatchConsoleParams,
    execute_console_control_line, parse_control_command,
};
use self::status::format_reply_ok_output;
use super::event_state::{
    format_map_state_inventory, loaded_scenario_definition, resolve_brush_model_indices,
    resolve_cutscene_camera, resolve_train_distance,
};
use super::scene::{SceneBatchCtx, SceneRunnerState};
use crate::cmd::home_game_dir;
use crate::render;

mod control;
mod status;
#[cfg(test)]
mod tests;
mod watcher;

pub use self::control::WatchControlChannel;
pub(super) use self::status::{
    LastRenderStatus, ReplySink, format_reply_batch, format_reply_error, format_reply_ok,
    format_reply_shot,
};
pub(super) use self::watcher::{SceneFileWatcher, WatchPollResult, diff_scene_plans};

/// Idle frame sleep (~25 FPS) while `--watch` waits for edits or control commands so an
/// xvfb/headless session does not spin a CPU core at 100%.
const WATCH_IDLE_SLEEP: Duration = Duration::from_millis(40);

/// `Update` (after [`super::scene::scene_batch_system`]): drains the FIFO control channel and
/// polls watched files while a `--watch` session is idle in `ScenePhase::Watching`.
pub(super) fn watch_control_and_poll_system(
    runner: Option<ResMut<SceneRunnerState>>,
    channel: Option<Res<WatchControlChannel>>,
    mut batch_ctx: SceneBatchCtx<'_, '_>,
    mut cmd_ctx: WatchConsoleParams<'_, '_>,
) {
    let Some(mut runner) = runner else {
        return;
    };
    runner.set_processed_control_this_frame(false);
    if !runner.is_watching() {
        return;
    }

    // 1. Drain at most one control-channel command per frame in strict FIFO order so multi-frame
    //    commands (`shot`, `reload`, `scene`) complete before subsequent commands (like `quit`).
    if let Some(channel) = channel.as_deref() {
        while let Some(req) = channel.try_recv() {
            match parse_control_command(&req.line) {
                Ok(ControlCommand::Empty) => continue,
                Ok(ControlCommand::Quit) => {
                    runner.set_processed_control_this_frame(true);
                    runner.handle_quit_command(req.reply, &mut batch_ctx.exit_writer);
                    return;
                }
                Ok(ControlCommand::CamLook { pos, look, fov_deg }) => {
                    runner.set_processed_control_this_frame(true);
                    runner.apply_cam_look(pos, look, fov_deg);
                    req.reply.send_json_line(&format_reply_ok());
                    return;
                }
                Ok(ControlCommand::CamAngles { angles, fov_deg }) => {
                    runner.set_processed_control_this_frame(true);
                    let fallback_pos = cmd_ctx
                        .cameras
                        .single()
                        .ok()
                        .map(|tf| render::bevy_to_et_pos(tf.translation));
                    runner.apply_cam_angles(angles, fov_deg, fallback_pos);
                    req.reply.send_json_line(&format_reply_ok());
                    return;
                }
                Ok(ControlCommand::CamPosAngles {
                    pos,
                    angles,
                    fov_deg,
                }) => {
                    runner.set_processed_control_this_frame(true);
                    runner.apply_cam_pos_angles(pos, angles, fov_deg);
                    req.reply.send_json_line(&format_reply_ok());
                    return;
                }
                Ok(ControlCommand::CamCutscene {
                    team,
                    elapsed_secs,
                    fov_deg,
                }) => {
                    runner.set_processed_control_this_frame(true);
                    let resolved = loaded_scenario_definition(&batch_ctx.loaded)
                        .and_then(|def| {
                            let cfg = def.escort.as_ref()?;
                            let cur_dist = batch_ctx
                                .event_state
                                .as_deref()
                                .and_then(|s| s.current().train)
                                .map(|pos| resolve_train_distance(cfg, pos));
                            resolve_cutscene_camera(cfg, team, elapsed_secs, cur_dist)
                        });
                    if let Some((pos, angles)) = resolved {
                        runner.apply_cam_pos_angles(pos, angles, fov_deg);
                        req.reply.send_json_line(&format_reply_ok());
                    } else {
                        req.reply.send_json_line(&format_reply_error(
                            "loaded map has no matching scenario escort cutscene shot",
                            None,
                        ));
                    }
                    return;
                }
                Ok(ControlCommand::State(state_cmd)) => {
                    runner.set_processed_control_this_frame(true);
                    let reply_json = apply_watch_state_command(state_cmd, &mut batch_ctx);
                    req.reply.send_json_line(&reply_json);
                    return;
                }
                Ok(ControlCommand::Shot { name, variant }) => {
                    runner.set_processed_control_this_frame(true);
                    let fallback_pos = cmd_ctx
                        .cameras
                        .single()
                        .ok()
                        .map(|tf| render::bevy_to_et_pos(tf.translation));
                    runner.start_control_shot(
                        name,
                        variant,
                        req.reply,
                        fallback_pos,
                        &mut batch_ctx,
                    );
                    return;
                }
                Ok(ControlCommand::Reload) => {
                    runner.set_processed_control_this_frame(true);
                    runner.start_watch_reload(None, Some(req.reply), &mut batch_ctx);
                    return;
                }
                Ok(ControlCommand::Scene(path)) => {
                    runner.set_processed_control_this_frame(true);
                    runner.start_watch_reload(Some(path), Some(req.reply), &mut batch_ctx);
                    return;
                }
                Ok(ControlCommand::Console(line)) => {
                    runner.set_processed_control_this_frame(true);
                    let res =
                        execute_console_control_line(&line, &mut batch_ctx.cvars, &mut cmd_ctx);
                    let reply_json = match res {
                        Ok(Some(output)) => format_reply_ok_output(&output),
                        Ok(None) => format_reply_ok(),
                        Err(err) => format_reply_error(&err, None),
                    };
                    req.reply.send_json_line(&reply_json);
                    return;
                }
                Err(err) => {
                    runner.set_processed_control_this_frame(true);
                    req.reply.send_json_line(&format_reply_error(&err, None));
                    return;
                }
            }
        }
    }

    // 2. Poll the scene file and any referenced `.cfg` / `.etgfx` files every ~200 ms.
    let home_game = home_game_dir(&batch_ctx.cvars.0);
    if let Some(changes) = runner.poll_watched_files(home_game.as_deref()) {
        for cfg_path in &changes.changed_cfgs {
            if let Ok(meta) = std::fs::metadata(cfg_path)
                && meta.len() <= MAX_SCENE_FILE_BYTES as u64
                && let Ok(text) = std::fs::read_to_string(cfg_path)
            {
                info!(path = %cfg_path.display(), "Watched .cfg changed; re-executing");
                let _ = execute_console_control_line(&text, &mut batch_ctx.cvars, &mut cmd_ctx);
            }
        }
        if changes.etgfx_changed
            && let Some(et_dir) = batch_ctx.launch.et_dir.clone()
        {
            info!("Watched .etgfx changed; refreshing VFS mod scripts");
            let vfs_cfg = VfsConfig::new(
                &et_dir,
                &batch_ctx.launch.home_path,
                &batch_ctx.launch.fs_game,
            );
            crate::config::mount_vfs(&mut batch_ctx.commands, &mut cmd_ctx.session, &vfs_cfg);
        }
        runner.start_watch_reload(None, None, &mut batch_ctx);
    }
}

/// `Last`: caps idle `--watch` loop rate (~25 FPS) so headless / xvfb sessions never spin a CPU
/// core while waiting for edits or control commands.
pub(super) fn watch_idle_pacing_system(runner: Option<Res<SceneRunnerState>>) {
    if runner
        .as_deref()
        .is_some_and(SceneRunnerState::is_watch_idle)
    {
        std::thread::sleep(WATCH_IDLE_SLEEP);
    }
}

fn apply_watch_state_command(
    cmd: StateControlCmd,
    batch_ctx: &mut SceneBatchCtx<'_, '_>,
) -> String {
    let Some(event_state) = batch_ctx.event_state.as_deref_mut() else {
        return format_reply_error("live event state resource unavailable", None);
    };

    match cmd {
        StateControlCmd::List => {
            let output = format_map_state_inventory(&batch_ctx.loaded, event_state.current());
            format_reply_ok_output(&output)
        }
        StateControlCmd::Reset => {
            event_state.reset();
            if let Some(synthetic) = batch_ctx.synthetic.as_deref_mut() {
                synthetic.set_weather(None);
            }
            format_reply_ok()
        }
        StateControlCmd::Brush { target, action } => {
            let Some(bsp) = batch_ctx.loaded.bsp.as_deref() else {
                return format_reply_error("no map is loaded", None);
            };
            let indices = resolve_brush_model_indices(bsp, &target);
            if indices.is_empty() {
                return format_reply_error(
                    &format!("no inline brush model matching '{target}' on loaded map"),
                    None,
                );
            }
            match action {
                BrushControlAction::Reset => {
                    event_state.mutate(|s| {
                        s.remove_brush(&target);
                    });
                }
                BrushControlAction::Show => {
                    event_state.mutate(|s| {
                        s.upsert_brush(SceneBrushOverride {
                            target,
                            visible: Some(true),
                            pos: None,
                            offset: None,
                            angles: None,
                        });
                    });
                }
                BrushControlAction::Hide => {
                    event_state.mutate(|s| {
                        s.upsert_brush(SceneBrushOverride {
                            target,
                            visible: Some(false),
                            pos: None,
                            offset: None,
                            angles: None,
                        });
                    });
                }
                BrushControlAction::Toggle => {
                    let prev_vis = event_state
                        .current()
                        .brushes
                        .iter()
                        .find(|b| b.target.eq_ignore_ascii_case(&target))
                        .and_then(|b| b.visible)
                        .unwrap_or_else(|| {
                            let first_idx = indices[0];
                            let start_hidden = bsp.entities.iter().any(|ent| {
                                ent.inline_model_index() == Some(first_idx)
                                    && ent
                                        .classname()
                                        .is_some_and(|c| c.eq_ignore_ascii_case("func_static"))
                                    && ent
                                        .get("spawnflags")
                                        .and_then(|s| s.trim().parse::<u32>().ok())
                                        .is_some_and(|flags| (flags & 1) != 0)
                            });
                            !start_hidden
                        });
                    event_state.mutate(|s| {
                        s.upsert_brush(SceneBrushOverride {
                            target,
                            visible: Some(!prev_vis),
                            pos: None,
                            offset: None,
                            angles: None,
                        });
                    });
                }
                BrushControlAction::Pos { pos, angles } => {
                    event_state.mutate(|s| {
                        s.upsert_brush(SceneBrushOverride {
                            target,
                            visible: None,
                            pos: Some(pos),
                            offset: None,
                            angles,
                        });
                    });
                }
                BrushControlAction::Offset { offset, angles } => {
                    event_state.mutate(|s| {
                        s.upsert_brush(SceneBrushOverride {
                            target,
                            visible: None,
                            pos: None,
                            offset: Some(offset),
                            angles,
                        });
                    });
                }
            }
            format_reply_ok()
        }
        StateControlCmd::Train(pos) => {
            event_state.mutate(|s| s.train = Some(pos));
            format_reply_ok()
        }
        StateControlCmd::Avalanche(av) => {
            event_state.mutate(|s| s.avalanche = Some(av));
            format_reply_ok()
        }
        StateControlCmd::Storm(strength) => {
            event_state.mutate(|s| s.storm = Some(strength));
            format_reply_ok()
        }
        StateControlCmd::Fog(fog) => {
            event_state.mutate(|s| s.fog = Some(fog));
            format_reply_ok()
        }
        StateControlCmd::Fire(active) => {
            event_state.mutate(|s| s.fire = Some(active));
            format_reply_ok()
        }
        StateControlCmd::Countdown(secs) => {
            event_state.mutate(|s| s.countdown_secs = Some(secs));
            format_reply_ok()
        }
        StateControlCmd::Span(span) => {
            event_state.mutate(|s| s.span = Some(span));
            format_reply_ok()
        }
        StateControlCmd::Pickup(pickup) => {
            event_state.mutate(|s| s.pickup = Some(pickup));
            format_reply_ok()
        }
        StateControlCmd::Winner(winner) => {
            event_state.mutate(|s| s.winner = Some(winner));
            format_reply_ok()
        }
        StateControlCmd::Cutscene { team, elapsed_secs } => {
            event_state.mutate(|s| s.apply_cutscene(team, elapsed_secs));
            format_reply_ok()
        }
        StateControlCmd::Weather(weather) => {
            if let Some(synthetic) = batch_ctx.synthetic.as_deref_mut() {
                synthetic.set_weather(weather);
            }
            format_reply_ok()
        }
    }
}
