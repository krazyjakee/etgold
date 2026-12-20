//! Batch scene runner state machine (`SceneRunnerState`, `scene_batch_system`) and pose
//! helpers.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use bevy::render::view::window::screenshot::{Screenshot, ScreenshotCaptured};
use bevy::window::PrimaryWindow;
use etgold_cgame::{SceneManifest, SceneManifestEntry, ScenePlan, ScenePreset, SceneRenderItem};
use tracing::{info, warn};

use super::super::super::LaunchArgs;
use super::super::event_state::LiveEventState;
use super::super::synthetic::SyntheticSceneState;
use super::super::watch::{
    LastRenderStatus, ReplySink, SceneFileWatcher, WatchPollResult, format_reply_batch,
    format_reply_ok, format_reply_shot,
};
use super::super::{PipelinesIdle, SCREENSHOT_IDLE_FRAMES, SCREENSHOT_MAX_FRAMES};
use super::baseline::{CvarApplyOutcome, SceneCvarBaseline};
use super::{ActiveScenePose, SceneLaunchConfig};
use crate::cmd::home_game_dir;
use crate::config::ConfigState;
use crate::render::visual_lab::{ReloadOnlySnapshot, VisualLabConfig};
use crate::render::{
    self, LoadMapRequest, LoadedMapAssets, MapLoadState, MapVfsResource, RenderSettings,
};
use crate::screenshot::{ScreenshotFormat, write_image};
use crate::ui::video::VidRestartEvent;
use crate::ui::{CvarStore, UiScreen};

/// Maximum frames to wait for a background map load to start before reporting failure.
const MAP_LOAD_START_TIMEOUT_FRAMES: u32 = 20;
/// Maximum frames to wait for a single GPU screenshot readback + PNG write before failing.
const CAPTURE_WRITE_TIMEOUT_FRAMES: u32 = 300;

pub(super) enum ScenePhase {
    WaitingForStartup,
    SyncingCvars {
        sync_frames_left: u8,
        needs_map_load: bool,
        needs_vid_restart: bool,
        reloaded_for_cvars: bool,
    },
    WaitingForMapLoad {
        target_map: String,
        prev_bsp_ptr: Option<usize>,
        idle_frames_without_task: u32,
        reloaded_for_cvars: bool,
    },
    Settling {
        frames: u32,
        elapsed_secs: f64,
        idle_frames: u32,
        stepping_started: bool,
        stepped_frames: u32,
        warnings: Vec<String>,
    },
    Capturing {
        output_path: PathBuf,
        frames_waited: u32,
        settled_frames: u32,
        capture_secs: f64,
        warnings: Vec<String>,
        result: Arc<Mutex<Option<Result<(), String>>>>,
    },
    /// Idle `--watch` state waiting for file edits or scriptable control-channel commands.
    Watching,
    Finished,
}

/// Snapshot of the last known good scene plan restored if a watch reload fails mid-flight.
pub(super) struct SceneRollback {
    pub(super) source_path: PathBuf,
    pub(super) out_dir: PathBuf,
    pub(super) plan: ScenePlan,
}

/// Distinguishes a full scene batch render from a single ad-hoc / targeted control-channel `shot`.
pub(super) enum ActiveBatchKind {
    FullScene {
        reply: Option<ReplySink>,
        rollback: Option<Box<SceneRollback>>,
    },
    ControlShot {
        output_path: PathBuf,
        reply: ReplySink,
        preserve_live_state: bool,
    },
}

/// Resource driving the `--scene` batch render queue (and persistent `--watch` session) across
/// one or more maps.
#[derive(Resource)]
pub(in crate::capture) struct SceneRunnerState {
    pub(super) source_path: PathBuf,
    pub(super) out_dir: PathBuf,
    pub(super) plan: ScenePlan,
    pub(super) active_queue: Vec<SceneRenderItem>,
    pub(super) active_batch: ActiveBatchKind,
    current_index: usize,
    pub(super) phase: ScenePhase,
    pub(super) baseline: SceneCvarBaseline,
    pub(super) top_level_originals: BTreeMap<String, Option<String>>,
    loaded_reload_snapshot: Option<ReloadOnlySnapshot>,
    pub(super) map_loads: u32,
    pub(super) batch_start_map_loads: u32,
    pub(super) entries: Vec<SceneManifestEntry>,
    pub(super) batch_warnings: Vec<String>,
    pub(super) watch_mode: bool,
    pub(super) generation: u64,
    last_pose: Option<ActiveScenePose>,
    pub(super) manual_cam_override: Option<ActiveScenePose>,
    pub(super) watcher: Option<SceneFileWatcher>,
    pub(super) pending_force_map_reload: bool,
    pub(super) pending_force_vid_restart: bool,
    pub(super) pending_force_sync_frames: u8,
    processed_control_this_frame: bool,
}

impl SceneRunnerState {
    pub(in crate::capture) fn new(cfg: SceneLaunchConfig, watch_mode: bool) -> Self {
        let active_queue = cfg.plan.render_queue.clone();
        Self {
            source_path: cfg.source_path,
            out_dir: cfg.out_dir,
            plan: cfg.plan,
            active_queue,
            active_batch: ActiveBatchKind::FullScene {
                reply: None,
                rollback: None,
            },
            current_index: 0,
            phase: ScenePhase::WaitingForStartup,
            baseline: SceneCvarBaseline::default(),
            top_level_originals: BTreeMap::new(),
            loaded_reload_snapshot: None,
            map_loads: 0,
            batch_start_map_loads: 0,
            entries: Vec::new(),
            batch_warnings: Vec::new(),
            watch_mode,
            generation: 0,
            last_pose: None,
            manual_cam_override: None,
            watcher: None,
            pending_force_map_reload: false,
            pending_force_vid_restart: false,
            pending_force_sync_frames: 0,
            processed_control_this_frame: false,
        }
    }

    /// Returns the active camera pose & FOV while a render item is staged, settling, capturing,
    /// or held live in `--watch` mode.
    #[must_use]
    pub(in crate::capture) fn active_pose(&self) -> Option<ActiveScenePose> {
        match self.phase {
            ScenePhase::WaitingForStartup | ScenePhase::Finished => None,
            ScenePhase::Watching => self.manual_cam_override.or(self.last_pose),
            ScenePhase::SyncingCvars { .. }
            | ScenePhase::WaitingForMapLoad { .. }
            | ScenePhase::Settling { .. }
            | ScenePhase::Capturing { .. } => self.current_item().map(|item| ActiveScenePose {
                pos: item.pos,
                look: item.look,
                angles: item.angles,
                fov_deg: item.fov,
            }),
        }
    }

    /// Returns `true` while a `--watch` session is ready to accept control commands or file edits.
    #[must_use]
    pub(in crate::capture) fn is_watching(&self) -> bool {
        self.watch_mode && matches!(self.phase, ScenePhase::Watching)
    }

    /// Returns `true` when `--watch` is completely idle this frame and should cap its frame rate.
    #[must_use]
    pub(in crate::capture) fn is_watch_idle(&self) -> bool {
        self.is_watching() && !self.processed_control_this_frame
    }

    pub(in crate::capture) fn set_processed_control_this_frame(&mut self, processed: bool) {
        self.processed_control_this_frame = processed;
    }

    /// Updates the camera pose override in ET Z-up coordinates (`cam <x y z> <lx ly lz> [fov]`).
    pub(in crate::capture) fn apply_cam_look(
        &mut self,
        pos: glam::Vec3,
        look: glam::Vec3,
        fov_deg: Option<f32>,
    ) {
        let fov_deg = fov_deg.or_else(|| self.current_watch_pose().and_then(|p| p.fov_deg));
        self.manual_cam_override = Some(ActiveScenePose {
            pos,
            look: Some(look),
            angles: None,
            fov_deg,
        });
    }

    /// Updates the camera position and Euler angles in ET Z-up coordinates
    /// (`cam pos <x y z> <pitch yaw roll> [fov]` or `cam cutscene ...`).
    pub(in crate::capture) fn apply_cam_pos_angles(
        &mut self,
        pos: glam::Vec3,
        angles: glam::Vec3,
        fov_deg: Option<f32>,
    ) {
        let fov_deg = fov_deg.or_else(|| self.current_watch_pose().and_then(|p| p.fov_deg));
        self.manual_cam_override = Some(ActiveScenePose {
            pos,
            look: None,
            angles: Some(angles),
            fov_deg,
        });
    }

    /// Updates the camera orientation override in ET Z-up Euler degrees
    /// (`cam angles <pitch yaw roll> [fov]`), keeping the current eye position.
    pub(in crate::capture) fn apply_cam_angles(
        &mut self,
        angles: glam::Vec3,
        fov_deg: Option<f32>,
        fallback_pos_et: Option<glam::Vec3>,
    ) {
        let current = self.current_watch_pose();
        let pos = current
            .map(|p| p.pos)
            .or(fallback_pos_et)
            .unwrap_or(glam::Vec3::ZERO);
        let fov_deg = fov_deg.or_else(|| current.and_then(|p| p.fov_deg));
        self.manual_cam_override = Some(ActiveScenePose {
            pos,
            look: None,
            angles: Some(angles),
            fov_deg,
        });
    }

    /// Replies `{"ok":true}` immediately (flushed) and exits the `--watch` session cleanly.
    pub(in crate::capture) fn handle_quit_command(
        &mut self,
        reply: ReplySink,
        exit_writer: &mut MessageWriter<AppExit>,
    ) {
        reply.send_json_line(&format_reply_ok());
        self.phase = ScenePhase::Finished;
        exit_writer.write(AppExit::Success);
    }

    /// Polls the scene file and any referenced `.cfg` / `.etgfx` files every ~200 ms.
    pub(in crate::capture) fn poll_watched_files(
        &mut self,
        home_game: Option<&Path>,
    ) -> Option<WatchPollResult> {
        if !self.watch_mode {
            return None;
        }
        let watcher = self.watcher.get_or_insert_with(|| {
            SceneFileWatcher::new(self.source_path.clone(), &self.plan, &[], home_game)
        });
        watcher.poll()
    }

    pub(super) fn current_watch_pose(&self) -> Option<ActiveScenePose> {
        self.manual_cam_override.or(self.last_pose)
    }

    fn current_item(&self) -> Option<&SceneRenderItem> {
        self.active_queue.get(self.current_index)
    }

    pub(super) fn begin_item(&mut self, index: usize, ctx: &mut SceneBatchCtx<'_, '_>) {
        if index >= self.active_queue.len() {
            self.finish_and_write_manifests(ctx);
            return;
        }
        self.current_index = index;
        let item = self.active_queue[index].clone();
        self.last_pose = Some(ActiveScenePose {
            pos: item.pos,
            look: item.look,
            angles: item.angles,
            fov_deg: item.fov,
        });

        let preserve_live_state = matches!(
            self.active_batch,
            ActiveBatchKind::ControlShot {
                preserve_live_state: true,
                ..
            }
        );

        let outcome = if preserve_live_state {
            CvarApplyOutcome::default()
        } else {
            let outcome = match self
                .baseline
                .apply_item_overrides(&mut ctx.cvars.bypass_change_detection().0, &item.overrides)
            {
                Ok(outcome) => outcome,
                Err(err) => {
                    let msg = format!(
                        "scene shot '{}' (variant {:?}) cvar error: {err}",
                        item.shot_name, item.variant_name
                    );
                    self.abort_with_error(ctx, &msg);
                    return;
                }
            };
            if outcome.any_changed {
                ctx.cvars.set_changed();
            }

            // Clear transient decals from any previous shot so blast scorch / blood marks never
            // bleed between shots or A/B variants on the same map.
            if let Some(pool) = ctx.decals.as_deref_mut() {
                for slot in pool.clear() {
                    if let Some(entity) = slot.entity {
                        ctx.commands.entity(entity).try_despawn();
                    }
                }
                for entity in pool.take_free_entities() {
                    ctx.commands.entity(entity).try_despawn();
                }
            }
            if let Some(synthetic) = ctx.synthetic.as_deref_mut() {
                synthetic.activate(&item.entities, item.weather);
            }
            if let Some(event_state) = ctx.event_state.as_deref_mut() {
                event_state.activate(&item.state);
            }
            outcome
        };

        let force_map_reload = std::mem::take(&mut self.pending_force_map_reload);
        let force_vid_restart = std::mem::take(&mut self.pending_force_vid_restart);
        let force_sync_frames = std::mem::take(&mut self.pending_force_sync_frames);

        let same_map = ctx.loaded.bsp.is_some()
            && ctx
                .loaded
                .map_name
                .as_deref()
                .is_some_and(|m| m.eq_ignore_ascii_case(&item.map));
        let needs_vid_restart = outcome.needs_vid_restart || force_vid_restart;
        let needs_map_reload = outcome.needs_map_reload || force_map_reload;
        let needs_map_load = !same_map || needs_map_reload || needs_vid_restart;
        let reloaded_for_cvars = same_map && (needs_map_reload || needs_vid_restart);
        let base_sync = if outcome.preset_changed {
            2
        } else if outcome.any_changed {
            1
        } else {
            0
        };
        let sync_frames_left = base_sync.max(force_sync_frames);

        self.phase = ScenePhase::SyncingCvars {
            sync_frames_left,
            needs_map_load,
            needs_vid_restart: same_map && needs_vid_restart,
            reloaded_for_cvars,
        };
    }

    fn finish_and_write_manifests(&mut self, ctx: &mut SceneBatchCtx<'_, '_>) {
        let batch = std::mem::replace(
            &mut self.active_batch,
            ActiveBatchKind::FullScene {
                reply: None,
                rollback: None,
            },
        );
        if let ActiveBatchKind::ControlShot {
            output_path, reply, ..
        } = batch
        {
            self.generation = self.generation.saturating_add(1);
            let map_reloaded = self.map_loads > self.batch_start_map_loads;
            let status = LastRenderStatus {
                generation: self.generation,
                ok: true,
                map_reloaded,
                files: vec![output_path.display().to_string()],
                error: None,
            };
            if let Err(err) = status.write_atomic(&self.out_dir) {
                warn!(error = %err, "Failed to update last.json after control shot");
            }
            reply.send_json_line(&format_reply_shot(&output_path, self.generation));
            self.phase = ScenePhase::Watching;
            return;
        }

        let ActiveBatchKind::FullScene { reply, rollback } = batch else {
            return;
        };

        if !self.watch_mode {
            if let Some(synthetic) = ctx.synthetic.as_deref_mut() {
                synthetic.deactivate();
            }
            if let Some(event_state) = ctx.event_state.as_deref_mut() {
                event_state.reset();
            }
        }
        let (width, height) = ctx
            .windows
            .single()
            .map(|w| (w.physical_width(), w.physical_height()))
            .unwrap_or((1280, 720));
        let preset_name = if ctx.launch.preset_explicit {
            ctx.launch.preset.cvar_value()
        } else {
            self.plan
                .preset
                .map_or(ctx.launch.preset.cvar_value(), ScenePreset::as_str)
        };
        let manifest = SceneManifest {
            scene_file: Some(self.source_path.display().to_string()),
            out_dir: self.out_dir.display().to_string(),
            preset: preset_name.to_owned(),
            width,
            height,
            map_loads: self.map_loads,
            time: ctx
                .clock
                .as_deref()
                .map_or(self.plan.time, render::PresentationClock::to_scene_time),
            entries: self.entries.clone(),
            warnings: self.batch_warnings.clone(),
        };

        let json_path = self.out_dir.join("manifest.json");
        if let Err(err) = std::fs::write(&json_path, manifest.to_json()) {
            let msg = format!("failed to write '{}': {err}", json_path.display());
            self.active_batch = ActiveBatchKind::FullScene { reply, rollback };
            self.abort_with_error(ctx, &msg);
            return;
        }
        let tsv_path = self.out_dir.join("manifest.tsv");
        let tsv = self.plan.format_ab_diff_manifest_tsv(&self.out_dir);
        if let Err(err) = std::fs::write(&tsv_path, tsv) {
            let msg = format!("failed to write '{}': {err}", tsv_path.display());
            self.active_batch = ActiveBatchKind::FullScene { reply, rollback };
            self.abort_with_error(ctx, &msg);
            return;
        }

        if self.watch_mode {
            self.generation = self.generation.saturating_add(1);
            let map_reloaded = self.map_loads > self.batch_start_map_loads;
            let files: Vec<String> = self.entries.iter().map(|e| e.file.clone()).collect();
            let status = LastRenderStatus {
                generation: self.generation,
                ok: true,
                map_reloaded,
                files: files.clone(),
                error: None,
            };
            if let Err(err) = status.write_atomic(&self.out_dir) {
                warn!(error = %err, "Failed to write last.json");
            }
            if let Some(sink) = reply {
                sink.send_json_line(&format_reply_batch(self.generation, map_reloaded, &files));
            }
            info!(
                generation = self.generation,
                renders = self.entries.len(),
                map_reloaded,
                out = %self.out_dir.display(),
                "Watch render complete; updated manifest.json, manifest.tsv, and last.json"
            );
            self.phase = ScenePhase::Watching;
        } else {
            info!(
                renders = self.entries.len(),
                map_loads = self.map_loads,
                out = %self.out_dir.display(),
                "Scene batch complete; wrote manifest.json and manifest.tsv"
            );
            self.phase = ScenePhase::Finished;
            ctx.exit_writer.write(AppExit::Success);
        }
    }
}

#[derive(SystemParam)]
pub(in crate::capture) struct SceneBatchCtx<'w, 's> {
    pub(in crate::capture) commands: Commands<'w, 's>,
    time: Res<'w, Time<Real>>,
    pub(super) clock: Option<ResMut<'w, render::PresentationClock>>,
    pub(in crate::capture) launch: Res<'w, LaunchArgs>,
    config: Option<Res<'w, ConfigState>>,
    pub(super) map_vfs: Option<Res<'w, MapVfsResource>>,
    pub(in crate::capture) loaded: Res<'w, LoadedMapAssets>,
    map_load: Res<'w, MapLoadState>,
    pipelines_idle: Res<'w, PipelinesIdle>,
    pub(in crate::capture) cvars: ResMut<'w, CvarStore>,
    settings: Res<'w, RenderSettings>,
    visual_lab: Option<Res<'w, VisualLabConfig>>,
    next_screen: ResMut<'w, NextState<UiScreen>>,
    windows: Query<'w, 's, &'static Window, With<PrimaryWindow>>,
    pub(in crate::capture) synthetic: Option<ResMut<'w, SyntheticSceneState>>,
    pub(in crate::capture) event_state: Option<ResMut<'w, LiveEventState>>,
    decals: Option<ResMut<'w, crate::vfx::DecalPool>>,
    load_map: MessageWriter<'w, LoadMapRequest>,
    vid_restart: MessageWriter<'w, VidRestartEvent>,
    pub(in crate::capture) exit_writer: MessageWriter<'w, AppExit>,
}

fn prepare_shot_clock(clock: Option<&mut render::PresentationClock>) {
    let Some(clock) = clock else {
        return;
    };
    if clock.is_deterministic() || clock.seed().is_some() {
        clock.reset();
    }
    if clock.is_fixed_step() {
        clock.set_paused(true);
    }
}

fn current_reload_snapshot(
    visual_lab: Option<&VisualLabConfig>,
    settings: &RenderSettings,
    map_name: &str,
) -> ReloadOnlySnapshot {
    let eff = visual_lab
        .map(|cfg| cfg.effective(settings.preset, Some(map_name)))
        .unwrap_or_default();
    ReloadOnlySnapshot::from_effective(&eff)
}

/// `Update` system driving the `--scene <file.toml>` batch capture queue.
pub(in crate::capture) fn scene_batch_system(
    runner: Option<ResMut<SceneRunnerState>>,
    mut ctx: SceneBatchCtx<'_, '_>,
) {
    let Some(mut runner) = runner else {
        return;
    };
    let runner = &mut *runner;
    let phase = std::mem::replace(&mut runner.phase, ScenePhase::Finished);

    match phase {
        ScenePhase::Finished => {
            runner.phase = ScenePhase::Finished;
        }
        ScenePhase::Watching => {
            runner.phase = ScenePhase::Watching;
        }
        ScenePhase::WaitingForStartup => {
            if ctx.config.as_deref().is_some_and(|c| !c.is_loaded()) {
                runner.phase = ScenePhase::WaitingForStartup;
                return;
            }
            if ctx.map_vfs.is_none() {
                runner.abort_with_error(
                    &mut ctx,
                    "cannot run --scene: ET data directory is not mounted (pass --et-dir <DIR>)",
                );
                return;
            }
            if let Err(err) = std::fs::create_dir_all(&runner.out_dir) {
                let msg = format!(
                    "failed to create scene output directory '{}': {err}",
                    runner.out_dir.display()
                );
                runner.abort_with_error(&mut ctx, &msg);
                return;
            }
            if runner.watch_mode && runner.watcher.is_none() {
                let home_game = home_game_dir(&ctx.cvars.0);
                runner.watcher = Some(SceneFileWatcher::new(
                    runner.source_path.clone(),
                    &runner.plan,
                    &ctx.launch.console_lines,
                    home_game.as_deref(),
                ));
            }
            runner.begin_item(0, &mut ctx);
        }
        ScenePhase::SyncingCvars {
            sync_frames_left,
            needs_map_load,
            needs_vid_restart,
            reloaded_for_cvars,
        } => {
            if sync_frames_left > 0 {
                runner.phase = ScenePhase::SyncingCvars {
                    sync_frames_left: sync_frames_left - 1,
                    needs_map_load,
                    needs_vid_restart,
                    reloaded_for_cvars,
                };
                return;
            }
            let Some(item) = runner.current_item().cloned() else {
                runner.finish_and_write_manifests(&mut ctx);
                return;
            };
            let same_map = ctx.loaded.bsp.is_some()
                && ctx
                    .loaded
                    .map_name
                    .as_deref()
                    .is_some_and(|m| m.eq_ignore_ascii_case(&item.map));
            let mut need_load = needs_map_load || !same_map;
            let need_vid = needs_vid_restart && same_map;
            let mut reload_for_cvars = reloaded_for_cvars;

            if same_map && !need_load {
                let snap =
                    current_reload_snapshot(ctx.visual_lab.as_deref(), &ctx.settings, &item.map);
                if runner.loaded_reload_snapshot != Some(snap) {
                    need_load = true;
                    reload_for_cvars = true;
                }
            }

            if need_vid {
                let prev_bsp_ptr = ctx.loaded.bsp.as_ref().map(|b| Arc::as_ptr(b) as usize);
                info!(
                    map = %item.map,
                    shot = %item.shot_name,
                    variant = ?item.variant_name,
                    "Triggering vid_restart map reload for latched renderer cvar"
                );
                ctx.vid_restart.write(VidRestartEvent);
                runner.phase = ScenePhase::WaitingForMapLoad {
                    target_map: item.map,
                    prev_bsp_ptr,
                    idle_frames_without_task: 0,
                    reloaded_for_cvars: true,
                };
            } else if need_load {
                let prev_bsp_ptr = ctx.loaded.bsp.as_ref().map(|b| Arc::as_ptr(b) as usize);
                info!(
                    map = %item.map,
                    shot = %item.shot_name,
                    variant = ?item.variant_name,
                    reloaded_for_cvars = reload_for_cvars,
                    "Loading map for scene batch"
                );
                ctx.next_screen.set(UiScreen::InGame);
                ctx.load_map.write(LoadMapRequest::new(item.map.clone()));
                runner.phase = ScenePhase::WaitingForMapLoad {
                    target_map: item.map,
                    prev_bsp_ptr,
                    idle_frames_without_task: 0,
                    reloaded_for_cvars: reload_for_cvars,
                };
            } else {
                prepare_shot_clock(ctx.clock.as_deref_mut());
                runner.phase = ScenePhase::Settling {
                    frames: 0,
                    elapsed_secs: 0.0,
                    idle_frames: 0,
                    stepping_started: false,
                    stepped_frames: 0,
                    warnings: Vec::new(),
                };
            }
        }
        ScenePhase::WaitingForMapLoad {
            target_map,
            prev_bsp_ptr,
            mut idle_frames_without_task,
            reloaded_for_cvars,
        } => {
            let cur_bsp_ptr = ctx.loaded.bsp.as_ref().map(|b| Arc::as_ptr(b) as usize);
            let loaded_matches = cur_bsp_ptr.is_some()
                && cur_bsp_ptr != prev_bsp_ptr
                && !ctx.map_load.is_loading()
                && ctx
                    .loaded
                    .map_name
                    .as_deref()
                    .is_some_and(|m| m.eq_ignore_ascii_case(&target_map));
            if loaded_matches {
                let snap =
                    current_reload_snapshot(ctx.visual_lab.as_deref(), &ctx.settings, &target_map);
                let mut warnings = Vec::new();
                if reloaded_for_cvars {
                    warnings.push(
                        "reloaded active map to apply latched or load-time cvar override"
                            .to_owned(),
                    );
                }
                runner.map_loads = runner.map_loads.saturating_add(1);
                runner.loaded_reload_snapshot = Some(snap);
                ctx.next_screen.set(UiScreen::InGame);
                prepare_shot_clock(ctx.clock.as_deref_mut());
                runner.phase = ScenePhase::Settling {
                    frames: 0,
                    elapsed_secs: 0.0,
                    idle_frames: 0,
                    stepping_started: false,
                    stepped_frames: 0,
                    warnings,
                };
            } else if ctx.map_load.is_loading() {
                runner.phase = ScenePhase::WaitingForMapLoad {
                    target_map,
                    prev_bsp_ptr,
                    idle_frames_without_task: 0,
                    reloaded_for_cvars,
                };
            } else {
                idle_frames_without_task += 1;
                if idle_frames_without_task >= MAP_LOAD_START_TIMEOUT_FRAMES {
                    let msg = format!(
                        "failed to load map '{target_map}' for --scene (verify map exists)"
                    );
                    runner.abort_with_error(&mut ctx, &msg);
                } else {
                    runner.phase = ScenePhase::WaitingForMapLoad {
                        target_map,
                        prev_bsp_ptr,
                        idle_frames_without_task,
                        reloaded_for_cvars,
                    };
                }
            }
        }
        ScenePhase::Settling {
            mut frames,
            mut elapsed_secs,
            mut idle_frames,
            mut stepping_started,
            mut stepped_frames,
            mut warnings,
        } => {
            frames += 1;
            elapsed_secs += ctx.time.delta_secs_f64();
            if let Some(synthetic) = ctx.synthetic.as_deref_mut() {
                synthetic.drain_warnings(&mut warnings);
            }
            if let Some(event_state) = ctx.event_state.as_deref_mut() {
                event_state.drain_warnings(&mut warnings);
            }
            if ctx.pipelines_idle.0.load(Ordering::Relaxed) {
                idle_frames += 1;
            } else {
                idle_frames = 0;
            }
            let min_frames = runner.plan.settle.frames;
            let min_delay_secs = runner.plan.settle.delay_secs;
            let delay_met = elapsed_secs >= min_delay_secs;
            let is_fixed_step = ctx
                .clock
                .as_deref()
                .is_some_and(render::PresentationClock::is_fixed_step);
            let ready = if is_fixed_step {
                if !stepping_started {
                    if idle_frames >= SCREENSHOT_IDLE_FRAMES {
                        if let Some(clock) = ctx.clock.as_deref_mut() {
                            clock.reset();
                            clock.set_paused(false);
                        }
                        stepping_started = true;
                        stepped_frames = 0;
                    }
                    false
                } else {
                    stepped_frames += 1;
                    stepped_frames >= min_frames && delay_met
                }
            } else {
                frames >= min_frames && idle_frames >= SCREENSHOT_IDLE_FRAMES && delay_met
            };
            let max_frames = SCREENSHOT_MAX_FRAMES.max(min_frames.saturating_add(600));
            if ready || (delay_met && frames >= max_frames) {
                if let Some(clock) = ctx.clock.as_deref_mut()
                    && clock.is_fixed_step()
                {
                    clock.set_paused(true);
                }
                let Some(item) = runner.current_item().cloned() else {
                    runner.finish_and_write_manifests(&mut ctx);
                    return;
                };
                if !ready {
                    warn!(
                        shot = %item.shot_name,
                        variant = ?item.variant_name,
                        "render pipelines still compiling; capturing scene shot anyway"
                    );
                    warnings.push(
                        "render pipelines still compiling; captured after max_frames timeout"
                            .to_owned(),
                    );
                }
                let output_path = runner.out_dir.join(&item.file_name);
                let result_slot: Arc<Mutex<Option<Result<(), String>>>> =
                    Arc::new(Mutex::new(None));
                let slot_for_cb = Arc::clone(&result_slot);
                let path_for_cb = output_path.clone();

                info!(
                    shot = %item.shot_name,
                    variant = ?item.variant_name,
                    path = %output_path.display(),
                    "Capturing scene shot"
                );
                ctx.commands.spawn(Screenshot::primary_window()).observe(
                    move |mut captured: On<ScreenshotCaptured>| {
                        let image = std::mem::replace(
                            &mut captured.event_mut().image,
                            Image::default_uninit(),
                        );
                        let path = path_for_cb.clone();
                        let slot = Arc::clone(&slot_for_cb);
                        std::thread::spawn(move || {
                            let res = image
                                .try_into_dynamic()
                                .map_err(|e| e.to_string())
                                .and_then(|img| {
                                    write_image(&img, &path, ScreenshotFormat::Png, 90, false)
                                });
                            if let Ok(mut guard) = slot.lock() {
                                *guard = Some(res);
                            }
                        });
                    },
                );

                runner.phase = ScenePhase::Capturing {
                    output_path,
                    frames_waited: 0,
                    settled_frames: if is_fixed_step && stepping_started {
                        stepped_frames
                    } else {
                        frames
                    },
                    capture_secs: elapsed_secs,
                    warnings,
                    result: result_slot,
                };
            } else {
                runner.phase = ScenePhase::Settling {
                    frames,
                    elapsed_secs,
                    idle_frames,
                    stepping_started,
                    stepped_frames,
                    warnings,
                };
            }
        }
        ScenePhase::Capturing {
            output_path,
            mut frames_waited,
            settled_frames,
            capture_secs,
            mut warnings,
            result,
        } => {
            frames_waited += 1;
            if let Some(synthetic) = ctx.synthetic.as_deref_mut() {
                synthetic.drain_warnings(&mut warnings);
            }
            if let Some(event_state) = ctx.event_state.as_deref_mut() {
                event_state.drain_warnings(&mut warnings);
            }
            let done = result.lock().ok().and_then(|mut g| g.take());
            match done {
                Some(Ok(())) => {
                    let Some(item) = runner.current_item().cloned() else {
                        runner.finish_and_write_manifests(&mut ctx);
                        return;
                    };
                    let entry = SceneManifestEntry {
                        shot: item.shot_name.clone(),
                        variant: item.variant_name.clone(),
                        map: item.map.clone(),
                        file: output_path.display().to_string(),
                        pos: item.pos.to_array(),
                        look: item.look.map(|v| v.to_array()),
                        angles: item.angles.map(|v| v.to_array()),
                        fov: item.fov,
                        effective_cvars: item.effective_cvars.clone(),
                        frames: settled_frames,
                        capture_secs,
                        warnings,
                    };
                    info!(
                        shot = %item.shot_name,
                        variant = ?item.variant_name,
                        path = %output_path.display(),
                        frames = entry.frames,
                        "Saved scene shot"
                    );
                    if matches!(runner.active_batch, ActiveBatchKind::FullScene { .. }) {
                        runner.entries.push(entry);
                    }
                    let next_index = runner.current_index + 1;
                    runner.begin_item(next_index, &mut ctx);
                }
                Some(Err(err)) => {
                    let msg = format!(
                        "failed to write scene shot '{}': {err}",
                        output_path.display()
                    );
                    runner.abort_with_error(&mut ctx, &msg);
                }
                None if frames_waited >= CAPTURE_WRITE_TIMEOUT_FRAMES => {
                    let msg = format!(
                        "timed out waiting for scene screenshot '{}'",
                        output_path.display()
                    );
                    runner.abort_with_error(&mut ctx, &msg);
                }
                None => {
                    runner.phase = ScenePhase::Capturing {
                        output_path,
                        frames_waited,
                        settled_frames,
                        capture_secs,
                        warnings,
                        result,
                    };
                }
            }
        }
    }
}

/// Computes the Bevy [`Transform`] for a scene shot pose (ET Z-up `pos`, optional `angles` or
/// `look`).
#[must_use]
pub(in crate::capture) fn scene_pose_transform(pose: ActiveScenePose) -> Transform {
    if let Some(angles_deg) = pose.angles {
        Transform::from_translation(render::et_to_bevy_pos(pose.pos))
            .with_rotation(render::et_angles_to_bevy_quat(angles_deg))
    } else {
        render::launch_view_transform(pose.pos, pose.look)
    }
}
