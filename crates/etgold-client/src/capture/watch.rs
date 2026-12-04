//! Persistent `--watch` hot-reload session, scriptable stdin / Unix-socket control channel,
//! `<out>/last.json` atomic status writer, and idle frame pacing.

use std::time::Duration;

use bevy::prelude::*;
use etgold_cgame::scene_plan::MAX_SCENE_FILE_BYTES;
use etgold_vfs::VfsConfig;
use tracing::info;

use self::control::{
    ControlCommand, WatchConsoleParams, execute_console_control_line, parse_control_command,
};
use self::status::format_reply_ok_output;
use super::scene::{SceneBatchCtx, SceneRunnerState};
use crate::cmd::home_game_dir;
use crate::render;

mod control;
mod status;
#[cfg(test)]
mod tests;
mod watcher;

pub(crate) use self::control::WatchControlChannel;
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
