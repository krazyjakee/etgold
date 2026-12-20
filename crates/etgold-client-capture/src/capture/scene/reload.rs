//! Watch-mode scene reload, cvar diffing, rollback, and control-channel ad-hoc shot triggers.

use std::collections::BTreeMap;
use std::path::PathBuf;

use etgold_cgame::{ScenePlan, ScenePreset, SceneRenderItem};
use etgold_cvar::CvarFlags;
use tracing::{error, info, warn};

use super::super::watch::{
    LastRenderStatus, ReplySink, SceneFileWatcher, diff_scene_plans, format_reply_error,
};
use super::ActiveScenePose;
use super::runner::{ActiveBatchKind, SceneBatchCtx, ScenePhase, SceneRollback, SceneRunnerState};
use crate::cmd::home_game_dir;
use crate::render;
use bevy::app::AppExit;
use bevy::prelude::DetectChangesMut;

impl SceneRunnerState {
    /// Starts a single `shot <name> [variant]` capture from the control channel.
    pub(in crate::capture) fn start_control_shot(
        &mut self,
        name: String,
        variant: Option<String>,
        reply: ReplySink,
        fallback_pos_et: Option<glam::Vec3>,
        ctx: &mut SceneBatchCtx<'_, '_>,
    ) {
        let file_name = match &variant {
            Some(v) => format!("{name}_{v}.png"),
            None => format!("{name}.png"),
        };
        if let Err(err) = std::fs::create_dir_all(&self.out_dir) {
            let msg = format!(
                "failed to create output directory '{}': {err}",
                self.out_dir.display()
            );
            reply.send_json_line(&format_reply_error(&msg, None));
            return;
        }
        let output_path = self.out_dir.join(&file_name);

        let matched = self
            .plan
            .render_queue
            .iter()
            .find(|item| item.shot_name == name && item.variant_name == variant)
            .cloned();

        let (item, preserve_live_state) = if let Some(mut matched) = matched {
            if let Some(manual) = self.manual_cam_override {
                matched.pos = manual.pos;
                matched.look = manual.look;
                matched.angles = manual.angles;
                matched.fov = manual.fov_deg;
            }
            (matched, false)
        } else {
            let pose = self.current_watch_pose().unwrap_or(ActiveScenePose {
                pos: fallback_pos_et.unwrap_or(glam::Vec3::ZERO),
                look: None,
                angles: None,
                fov_deg: None,
            });
            let map = ctx
                .loaded
                .map_name
                .clone()
                .or_else(|| self.plan.map_order.first().cloned())
                .unwrap_or_default();
            let adhoc = SceneRenderItem {
                shot_index: 0,
                shot_name: name,
                variant_name: variant,
                map,
                pos: pose.pos,
                look: pose.look,
                angles: pose.angles,
                fov: pose.fov_deg,
                overrides: BTreeMap::new(),
                effective_cvars: BTreeMap::new(),
                weather: None,
                entities: Vec::new(),
                state: etgold_cgame::SceneEventState::default(),
                file_name,
            };
            (adhoc, true)
        };

        self.batch_start_map_loads = self.map_loads;
        self.pending_force_map_reload = false;
        self.pending_force_vid_restart = false;
        self.pending_force_sync_frames = 2;
        self.active_queue = vec![item];
        self.active_batch = ActiveBatchKind::ControlShot {
            output_path,
            reply,
            preserve_live_state,
        };
        self.begin_item(0, ctx);
    }

    /// Re-parses the current scene file (or switches to `new_source` for `scene <path>`), diffs it
    /// against the active plan, reloads the BSP only if the map or load-time cvars changed, and
    /// re-renders the shot queue. Malformed or invalid scenes log a warning, keep the last good
    /// scene on screen, and record the error in `<out>/last.json` with an incremented `generation`.
    pub(in crate::capture) fn start_watch_reload(
        &mut self,
        new_source: Option<PathBuf>,
        reply: Option<ReplySink>,
        ctx: &mut SceneBatchCtx<'_, '_>,
    ) {
        let target_path = new_source.unwrap_or_else(|| self.source_path.clone());
        let new_plan = match ScenePlan::from_file(&target_path) {
            Ok(plan) => plan,
            Err(err) => {
                let msg = err.to_string();
                self.record_watch_reload_error(&msg, reply);
                return;
            }
        };

        let diff = match diff_scene_plans(
            &self.plan,
            &new_plan,
            &ctx.cvars.0,
            ctx.loaded.map_name.as_deref(),
            ctx.launch.preset_explicit,
        ) {
            Ok(diff) => diff,
            Err(msg) => {
                self.record_watch_reload_error(&msg, reply);
                return;
            }
        };

        let new_out_dir =
            crate::resolve_scene_out_dir(&target_path, &new_plan, ctx.launch.scene_out.as_deref());
        if let Err(err) = std::fs::create_dir_all(&new_out_dir) {
            let msg = format!(
                "failed to create scene output directory '{}': {err}",
                new_out_dir.display()
            );
            self.record_watch_reload_error(&msg, reply);
            return;
        }

        // Restore any active per-shot overrides before applying the new plan's top-level cvars.
        let restore_outcome = match self
            .baseline
            .apply_item_overrides(&mut ctx.cvars.bypass_change_detection().0, &BTreeMap::new())
        {
            Ok(outcome) => outcome,
            Err(msg) => {
                self.record_watch_reload_error(&msg, reply);
                return;
            }
        };
        let top_changed = match self.apply_top_level_cvar_diff(
            &self.plan.cvars.clone(),
            &new_plan,
            ctx,
            diff.preset_changed,
        ) {
            Ok(changed) => changed,
            Err(msg) => {
                self.record_watch_reload_error(&msg, reply);
                return;
            }
        };
        if restore_outcome.any_changed || top_changed {
            ctx.cvars.set_changed();
        }

        // Update PresentationClock when `[time]` changed (CLI flags still take precedence).
        let desired_clock =
            crate::resolve_presentation_clock_config(&ctx.launch, Some(new_plan.time));
        if let Some(clock) = ctx.clock.as_deref_mut()
            && clock.to_scene_time() != desired_clock
        {
            let old_epoch = clock.epoch();
            *clock = render::PresentationClock::from_scene_time(desired_clock);
            if clock.is_deterministic() || clock.seed().is_some() {
                if old_epoch == 1 {
                    clock.reset();
                }
            } else if clock.epoch() == old_epoch {
                clock.reset();
            }
            if clock.is_fixed_step() {
                clock.set_paused(true);
            }
        }

        let rollback = SceneRollback {
            source_path: self.source_path.clone(),
            out_dir: self.out_dir.clone(),
            plan: self.plan.clone(),
        };
        self.source_path = target_path;
        self.out_dir = new_out_dir;
        self.plan = new_plan;
        self.manual_cam_override = None;

        let home_game = home_game_dir(&ctx.cvars.0);
        if let Some(watcher) = self.watcher.as_mut() {
            watcher.sync_after_reload(
                self.source_path.clone(),
                &self.plan,
                &ctx.launch.console_lines,
                home_game.as_deref(),
            );
        } else {
            self.watcher = Some(SceneFileWatcher::new(
                self.source_path.clone(),
                &self.plan,
                &ctx.launch.console_lines,
                home_game.as_deref(),
            ));
        }

        info!(
            path = %self.source_path.display(),
            map_changed = diff.map_changed,
            needs_map_reload = diff.needs_map_reload,
            "Reloading watched scene"
        );

        self.entries.clear();
        self.batch_warnings.clear();
        self.batch_start_map_loads = self.map_loads;
        self.pending_force_map_reload = diff.needs_map_reload || restore_outcome.needs_map_reload;
        self.pending_force_vid_restart =
            diff.needs_vid_restart || restore_outcome.needs_vid_restart;
        self.pending_force_sync_frames = if diff.preset_changed
            || diff.top_level_cvars_changed
            || top_changed
            || restore_outcome.any_changed
        {
            2
        } else {
            1
        };
        self.active_queue = self.plan.render_queue.clone();
        self.active_batch = ActiveBatchKind::FullScene {
            reply,
            rollback: Some(Box::new(rollback)),
        };
        self.begin_item(0, ctx);
    }

    fn apply_top_level_cvar_diff(
        &mut self,
        old_cvars: &BTreeMap<String, String>,
        new_plan: &ScenePlan,
        ctx: &mut SceneBatchCtx<'_, '_>,
        preset_changed: bool,
    ) -> Result<bool, String> {
        let reg = &mut ctx.cvars.bypass_change_detection().0;
        let mut old_lower: BTreeMap<String, (&str, &str)> = BTreeMap::new();
        for (k, v) in old_cvars {
            old_lower.insert(k.to_ascii_lowercase(), (k.as_str(), v.as_str()));
        }
        let mut new_lower: BTreeMap<String, (&str, &str)> = BTreeMap::new();
        for (k, v) in &new_plan.cvars {
            new_lower.insert(k.to_ascii_lowercase(), (k.as_str(), v.as_str()));
        }

        let mut any_changed = false;
        for (key, &(orig_name, _)) in &old_lower {
            if !new_lower.contains_key(key) {
                match self.top_level_originals.get(key).cloned() {
                    Some(Some(val)) => {
                        if reg.get_str(orig_name) != Some(val.as_str()) {
                            reg.force_set(orig_name, &val).map_err(|e| {
                                format!("failed to restore cvar '{orig_name}': {e}")
                            })?;
                            any_changed = true;
                        }
                    }
                    Some(None) => {
                        if reg.remove(orig_name).is_some() {
                            any_changed = true;
                        }
                    }
                    None => {
                        if reg
                            .get(orig_name)
                            .is_some_and(|c| c.flags().contains(CvarFlags::USER_CREATED))
                        {
                            if reg.remove(orig_name).is_some() {
                                any_changed = true;
                            }
                        } else if reg.reset(orig_name).is_ok() {
                            any_changed = true;
                        }
                    }
                }
            }
        }

        for (key, &(orig_name, new_val)) in &new_lower {
            if !old_lower.contains_key(key) {
                self.top_level_originals
                    .entry(key.clone())
                    .or_insert_with(|| reg.get_str(orig_name).map(str::to_owned));
            }
            if reg.get_str(orig_name) != Some(new_val) {
                reg.force_set(orig_name, new_val)
                    .map_err(|e| format!("failed to set top-level cvar '{orig_name}': {e}"))?;
                any_changed = true;
            }
        }

        if preset_changed && !ctx.launch.preset_explicit {
            let preset_str = new_plan.preset.unwrap_or(ScenePreset::EtGold).as_str();
            if reg.get_str("r_visualPreset") != Some(preset_str) {
                reg.force_set("r_visualPreset", preset_str)
                    .map_err(|e| format!("failed to update visual preset: {e}"))?;
                any_changed = true;
            }
        }

        Ok(any_changed)
    }

    fn record_watch_reload_error(&mut self, msg: &str, reply: Option<ReplySink>) {
        warn!(error = %msg, "Watch reload failed; keeping last good scene");
        self.generation = self.generation.saturating_add(1);
        let status = LastRenderStatus {
            generation: self.generation,
            ok: false,
            map_reloaded: false,
            files: Vec::new(),
            error: Some(msg.to_owned()),
        };
        if let Err(write_err) = status.write_atomic(&self.out_dir) {
            warn!(error = %write_err, "Failed to write watch error status to last.json");
        }
        if let Some(sink) = reply {
            sink.send_json_line(&format_reply_error(msg, Some(self.generation)));
        }
        self.phase = ScenePhase::Watching;
    }

    pub(super) fn abort_with_error(&mut self, ctx: &mut SceneBatchCtx<'_, '_>, msg: &str) {
        if !self.watch_mode || ctx.map_vfs.is_none() {
            error!("{msg}");
            self.phase = ScenePhase::Finished;
            ctx.exit_writer.write(AppExit::from_code(1));
            return;
        }

        warn!(error = %msg, "Watch render failed; keeping last good scene");
        self.generation = self.generation.saturating_add(1);
        self.pending_force_map_reload = false;
        self.pending_force_vid_restart = false;
        self.pending_force_sync_frames = 0;

        let batch = std::mem::replace(
            &mut self.active_batch,
            ActiveBatchKind::FullScene {
                reply: None,
                rollback: None,
            },
        );
        let reply = match batch {
            ActiveBatchKind::FullScene { reply, rollback } => {
                if let Some(rb) = rollback {
                    self.source_path = rb.source_path;
                    self.out_dir = rb.out_dir;
                    self.plan = rb.plan;
                    self.active_queue = self.plan.render_queue.clone();
                }
                reply
            }
            ActiveBatchKind::ControlShot { reply, .. } => Some(reply),
        };

        let status = LastRenderStatus {
            generation: self.generation,
            ok: false,
            map_reloaded: false,
            files: Vec::new(),
            error: Some(msg.to_owned()),
        };
        if let Err(write_err) = status.write_atomic(&self.out_dir) {
            warn!(error = %write_err, "Failed to write watch error status to last.json");
        }
        if let Some(sink) = reply {
            sink.send_json_line(&format_reply_error(msg, Some(self.generation)));
        }
        self.phase = ScenePhase::Watching;
    }
}
