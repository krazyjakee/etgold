//! Batch scene renderer (`--scene <file.toml>`) state machine, cvar baseline restore, and
//! latched/reload cvar detection (#41).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use bevy::render::view::window::screenshot::{Screenshot, ScreenshotCaptured};
use bevy::window::PrimaryWindow;
use etgold_cgame::{SceneManifest, SceneManifestEntry, ScenePlan, SceneRenderItem};
use etgold_cvar::{CvarFlags, CvarRegistry};
use tracing::{error, info, warn};

use crate::config::ConfigState;
use crate::render::image_quality::LATCHED_RENDER_CVARS;
use crate::render::visual_lab::{GRADUATED_VISUAL_LAB_CVARS, ReloadOnlySnapshot, VisualLabConfig};
use crate::render::{
    self, LoadMapRequest, LoadedMapAssets, MapLoadState, MapVfsResource, RenderSettings,
};
use crate::screenshot::{ScreenshotFormat, write_image};
use crate::ui::video::{VIDEO_CVAR_NAMES, VidRestartEvent};
use crate::ui::{CvarStore, UiScreen};

use super::super::LaunchArgs;
use super::synthetic::SyntheticSceneState;
use super::{PipelinesIdle, SCREENSHOT_IDLE_FRAMES, SCREENSHOT_MAX_FRAMES};

/// Maximum frames to wait for a background map load to start before reporting failure.
const MAP_LOAD_START_TIMEOUT_FRAMES: u32 = 20;
/// Maximum frames to wait for a single GPU screenshot readback + PNG write before failing.
const CAPTURE_WRITE_TIMEOUT_FRAMES: u32 = 300;

/// Visual Lab / preset cvars that are baked at map load time and require a map reload when
/// toggled between shots or variants on the same map.
const MAP_RELOAD_CVARS: &[&str] = &[
    "r_expMultiScaleNormals",
    "r_expPatchSubdivisions",
    "r_expPbrSidecars",
    "r_expWaterTessellation",
    "r_expDeluxemaps",
    "r_expPom",
    "r_visualPreset",
];

/// Latched renderer cvars handled cleanly by `VidRestartEvent` (`apply_latched_render_cvars` +
/// active map reload).
const RENDER_RELOAD_CVARS: &[&str] = &["r_textureAnisotropy"];

/// Display / window cvars that cannot safely be changed mid-session in a batch render.
const UNSUPPORTED_VIDEO_CVARS: &[&str] = &[
    "r_mode",
    "r_customwidth",
    "r_customheight",
    "r_fullscreen",
    "r_noborder",
    "r_displayRefresh",
];

/// Granular graphics cvars overwritten by `write_preset_graphics_cvars` when `r_visualPreset`
/// changes, snapshotted alongside `r_visualPreset` to guarantee zero bleed-through.
const PRESET_CONTROLLED_CVARS: &[&str] = &[
    "r_shadowQuality",
    "r_ssao",
    "r_bloomIntensity",
    "r_antialiasing",
    "r_waterQuality",
    "r_particleQuality",
    "r_textureStreaming",
    "r_textureVramBudgetMb",
];

/// Validated `--scene` launch payload stored on [`LaunchArgs`].
#[derive(Debug, Clone)]
pub(crate) struct SceneLaunchConfig {
    pub source_path: PathBuf,
    pub out_dir: PathBuf,
    pub plan: ScenePlan,
}

/// Active camera pose & FOV override for the current scene shot (ET Z-up coordinates).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct ActiveScenePose {
    pub pos: glam::Vec3,
    pub look: Option<glam::Vec3>,
    pub angles: Option<glam::Vec3>,
    pub fov_deg: Option<f32>,
}

/// How changing a cvar between two shots/variants must be handled by the batch runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CvarReloadPolicy {
    /// Applies live with no map reload required.
    Live,
    /// Requires reloading the active map so load-time meshes/lightmaps/textures rebuild.
    MapReload,
    /// Requires `VidRestartEvent` latched-render refresh + active map reload.
    VidRestartRenderReload,
    /// Cannot change mid-session (ROM, INIT, display mode, filesystem, network, audio device,
    /// or other non-renderer `CvarFlags::LATCH` cvars).
    Unsupported(&'static str),
}

/// Classifies what reload action (if any) changing `name` mid-session requires.
#[must_use]
pub(super) fn classify_cvar_change(reg: &CvarRegistry, name: &str) -> CvarReloadPolicy {
    if name
        .get(..3)
        .is_some_and(|p| p.eq_ignore_ascii_case("fs_"))
    {
        return CvarReloadPolicy::Unsupported("filesystem cvars cannot change mid-session");
    }
    if name
        .get(..4)
        .is_some_and(|p| p.eq_ignore_ascii_case("net_"))
    {
        return CvarReloadPolicy::Unsupported("network cvars cannot change mid-session");
    }
    if name.eq_ignore_ascii_case("s_device") {
        return CvarReloadPolicy::Unsupported("audio device cvar cannot change mid-session");
    }
    if UNSUPPORTED_VIDEO_CVARS
        .iter()
        .any(|v| v.eq_ignore_ascii_case(name))
    {
        return CvarReloadPolicy::Unsupported(
            "latched display/window cvars cannot change mid-session; set top-level width/height",
        );
    }
    if LATCHED_RENDER_CVARS
        .iter()
        .chain(RENDER_RELOAD_CVARS.iter())
        .any(|v| v.eq_ignore_ascii_case(name))
    {
        return CvarReloadPolicy::VidRestartRenderReload;
    }
    if MAP_RELOAD_CVARS
        .iter()
        .any(|v| v.eq_ignore_ascii_case(name))
    {
        return CvarReloadPolicy::MapReload;
    }
    if let Some(cvar) = reg.get(name) {
        let flags = cvar.flags();
        if flags.contains(CvarFlags::ROM) {
            return CvarReloadPolicy::Unsupported("read-only (ROM) cvar cannot be changed");
        }
        if flags.contains(CvarFlags::INIT) {
            return CvarReloadPolicy::Unsupported("startup-only (INIT) cvar cannot be changed");
        }
        if flags.contains(CvarFlags::LATCH) {
            if VIDEO_CVAR_NAMES
                .iter()
                .any(|v| v.eq_ignore_ascii_case(name))
            {
                return CvarReloadPolicy::Unsupported(
                    "latched display cvar requires vid_restart and cannot change mid-session",
                );
            }
            return CvarReloadPolicy::Unsupported(
                "latched cvar requires a subsystem restart and cannot change mid-session",
            );
        }
    }
    CvarReloadPolicy::Live
}

/// Summary of applying one render item's cvar overrides (plus restoring prior item overrides).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct CvarApplyOutcome {
    pub any_changed: bool,
    pub needs_map_reload: bool,
    pub needs_vid_restart: bool,
    pub preset_changed: bool,
}

/// Records pre-shot cvar values before any per-shot/per-variant override mutates them so every
/// transition restores unmodified cvars cleanly with zero bleed-through.
#[derive(Debug, Default)]
pub(super) struct SceneCvarBaseline {
    /// Original active value before any per-shot override (`None` = cvar did not exist before).
    originals: BTreeMap<String, Option<String>>,
    /// Lowercase cvar keys currently overridden by the active render item.
    active_keys: BTreeSet<String>,
}

impl SceneCvarBaseline {
    fn snapshot_if_unseen(&mut self, reg: &CvarRegistry, name: &str) {
        let key = name.to_ascii_lowercase();
        self.originals
            .entry(key)
            .or_insert_with(|| reg.get_str(name).map(str::to_owned));
    }

    fn snapshot_preset_dependents(
        &mut self,
        reg: &CvarRegistry,
        extra_keys: &mut BTreeSet<String>,
    ) {
        for &name in PRESET_CONTROLLED_CVARS {
            self.snapshot_if_unseen(reg, name);
            extra_keys.insert(name.to_ascii_lowercase());
        }
        for &(name, _, _) in GRADUATED_VISUAL_LAB_CVARS {
            self.snapshot_if_unseen(reg, name);
            extra_keys.insert(name.to_ascii_lowercase());
        }
    }

    /// Restores cvars touched by previous shots that are not in `desired`, then applies `desired`
    /// overrides. Validates all changes before mutating `reg` so unsupported latched/ROM/INIT
    /// cvars fail cleanly without partially mutating state.
    pub(super) fn apply_item_overrides(
        &mut self,
        reg: &mut CvarRegistry,
        desired: &BTreeMap<String, String>,
    ) -> Result<CvarApplyOutcome, String> {
        let mut desired_lower: BTreeMap<String, (&str, &str)> = BTreeMap::new();
        for (name, val) in desired {
            desired_lower.insert(name.to_ascii_lowercase(), (name.as_str(), val.as_str()));
        }

        let mut outcome = CvarApplyOutcome::default();

        // Phase 1: Validate every planned restore and override before mutating the registry.
        for key in &self.active_keys {
            if desired_lower.contains_key(key) {
                continue;
            }
            let orig = self.originals.get(key).and_then(Option::as_deref);
            let current = reg.get_str(key);
            if current != orig {
                match classify_cvar_change(reg, key) {
                    CvarReloadPolicy::Live => {}
                    CvarReloadPolicy::MapReload => outcome.needs_map_reload = true,
                    CvarReloadPolicy::VidRestartRenderReload => outcome.needs_vid_restart = true,
                    CvarReloadPolicy::Unsupported(reason) => {
                        return Err(format!("cannot restore cvar '{key}': {reason}"));
                    }
                }
                if key == "r_visualpreset" {
                    outcome.preset_changed = true;
                }
            }
        }

        for (key, &(orig_name, val)) in &desired_lower {
            let current = reg.get_str(orig_name);
            if current != Some(val) {
                match classify_cvar_change(reg, orig_name) {
                    CvarReloadPolicy::Live => {}
                    CvarReloadPolicy::MapReload => outcome.needs_map_reload = true,
                    CvarReloadPolicy::VidRestartRenderReload => outcome.needs_vid_restart = true,
                    CvarReloadPolicy::Unsupported(reason) => {
                        return Err(format!("cannot override cvar '{orig_name}': {reason}"));
                    }
                }
                if key == "r_visualpreset" {
                    outcome.preset_changed = true;
                }
            }
        }

        // Phase 2: Snapshot originals for new overrides (plus preset-driven cvars if needed).
        let mut next_active: BTreeSet<String> = desired_lower.keys().cloned().collect();
        if desired_lower.contains_key("r_visualpreset") {
            self.snapshot_preset_dependents(reg, &mut next_active);
        }
        for &(orig_name, _) in desired_lower.values() {
            self.snapshot_if_unseen(reg, orig_name);
        }

        // Phase 3: Restore cvars from previous shots that are no longer overridden.
        let keys_to_restore: Vec<String> = self
            .active_keys
            .iter()
            .filter(|k| !desired_lower.contains_key(*k))
            .cloned()
            .collect();
        for key in keys_to_restore {
            let orig = self.originals.get(&key).cloned().flatten();
            let current = reg.get_str(&key);
            match orig {
                Some(ref val) => {
                    if current != Some(val.as_str()) {
                        reg.force_set(&key, val)
                            .map_err(|e| format!("failed to restore cvar '{key}': {e}"))?;
                        outcome.any_changed = true;
                    }
                }
                None => {
                    if reg.remove(&key).is_some() {
                        outcome.any_changed = true;
                    }
                }
            }
        }

        // Phase 4: Apply desired overrides for the current render item.
        for &(orig_name, val) in desired_lower.values() {
            if reg.get_str(orig_name) != Some(val) {
                reg.force_set(orig_name, val)
                    .map_err(|e| format!("failed to set cvar '{orig_name}': {e}"))?;
                outcome.any_changed = true;
            }
        }

        self.active_keys = next_active;
        Ok(outcome)
    }
}

enum ScenePhase {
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
    Finished,
}

/// Resource driving the `--scene` batch render queue across one or more maps.
#[derive(Resource)]
pub(super) struct SceneRunnerState {
    source_path: PathBuf,
    out_dir: PathBuf,
    plan: ScenePlan,
    current_index: usize,
    phase: ScenePhase,
    baseline: SceneCvarBaseline,
    loaded_reload_snapshot: Option<ReloadOnlySnapshot>,
    map_loads: u32,
    entries: Vec<SceneManifestEntry>,
    batch_warnings: Vec<String>,
}

impl SceneRunnerState {
    pub(super) fn new(cfg: SceneLaunchConfig) -> Self {
        Self {
            source_path: cfg.source_path,
            out_dir: cfg.out_dir,
            plan: cfg.plan,
            current_index: 0,
            phase: ScenePhase::WaitingForStartup,
            baseline: SceneCvarBaseline::default(),
            loaded_reload_snapshot: None,
            map_loads: 0,
            entries: Vec::new(),
            batch_warnings: Vec::new(),
        }
    }

    /// Returns the active camera pose & FOV while a render item is staged, settling, or capturing.
    #[must_use]
    pub(super) fn active_pose(&self) -> Option<ActiveScenePose> {
        match self.phase {
            ScenePhase::WaitingForStartup | ScenePhase::Finished => None,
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

    fn current_item(&self) -> Option<&SceneRenderItem> {
        self.plan.render_queue.get(self.current_index)
    }

    fn abort_with_error(&mut self, exit_writer: &mut MessageWriter<AppExit>, msg: &str) {
        error!("{msg}");
        self.phase = ScenePhase::Finished;
        exit_writer.write(AppExit::from_code(1));
    }

    fn begin_item(&mut self, index: usize, ctx: &mut SceneBatchCtx<'_, '_>) {
        if index >= self.plan.render_queue.len() {
            self.finish_and_write_manifests(ctx);
            return;
        }
        self.current_index = index;
        let item = self.plan.render_queue[index].clone();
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
                self.abort_with_error(&mut ctx.exit_writer, &msg);
                return;
            }
        };
        if outcome.any_changed {
            ctx.cvars.set_changed();
        }

        // Clear transient decals from any previous shot so blast scorch / blood marks never
        // bleed between shots or A/B variants on the same map (#43).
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

        let same_map = ctx.loaded.bsp.is_some()
            && ctx
                .loaded
                .map_name
                .as_deref()
                .is_some_and(|m| m.eq_ignore_ascii_case(&item.map));
        let needs_map_load = !same_map || outcome.needs_map_reload || outcome.needs_vid_restart;
        let reloaded_for_cvars =
            same_map && (outcome.needs_map_reload || outcome.needs_vid_restart);
        let sync_frames_left = if outcome.preset_changed {
            2
        } else if outcome.any_changed {
            1
        } else {
            0
        };

        self.phase = ScenePhase::SyncingCvars {
            sync_frames_left,
            needs_map_load,
            needs_vid_restart: same_map && outcome.needs_vid_restart,
            reloaded_for_cvars,
        };
    }

    fn finish_and_write_manifests(&mut self, ctx: &mut SceneBatchCtx<'_, '_>) {
        if let Some(synthetic) = ctx.synthetic.as_deref_mut() {
            synthetic.deactivate();
        }
        let (width, height) = ctx
            .windows
            .single()
            .map(|w| (w.physical_width(), w.physical_height()))
            .unwrap_or((1280, 720));
        let manifest = SceneManifest {
            scene_file: Some(self.source_path.display().to_string()),
            out_dir: self.out_dir.display().to_string(),
            preset: ctx.launch.preset.cvar_value().to_owned(),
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
            self.abort_with_error(&mut ctx.exit_writer, &msg);
            return;
        }
        let tsv_path = self.out_dir.join("manifest.tsv");
        let tsv = self.plan.format_ab_diff_manifest_tsv(&self.out_dir);
        if let Err(err) = std::fs::write(&tsv_path, tsv) {
            let msg = format!("failed to write '{}': {err}", tsv_path.display());
            self.abort_with_error(&mut ctx.exit_writer, &msg);
            return;
        }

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

#[derive(SystemParam)]
pub(super) struct SceneBatchCtx<'w, 's> {
    commands: Commands<'w, 's>,
    time: Res<'w, Time<Real>>,
    clock: Option<ResMut<'w, render::PresentationClock>>,
    launch: Res<'w, LaunchArgs>,
    config: Option<Res<'w, ConfigState>>,
    map_vfs: Option<Res<'w, MapVfsResource>>,
    loaded: Res<'w, LoadedMapAssets>,
    map_load: Res<'w, MapLoadState>,
    pipelines_idle: Res<'w, PipelinesIdle>,
    cvars: ResMut<'w, CvarStore>,
    settings: Res<'w, RenderSettings>,
    visual_lab: Option<Res<'w, VisualLabConfig>>,
    next_screen: ResMut<'w, NextState<UiScreen>>,
    windows: Query<'w, 's, &'static Window, With<PrimaryWindow>>,
    synthetic: Option<ResMut<'w, SyntheticSceneState>>,
    decals: Option<ResMut<'w, crate::vfx::DecalPool>>,
    load_map: MessageWriter<'w, LoadMapRequest>,
    vid_restart: MessageWriter<'w, VidRestartEvent>,
    exit_writer: MessageWriter<'w, AppExit>,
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
pub(super) fn scene_batch_system(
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
        ScenePhase::WaitingForStartup => {
            if ctx.config.as_deref().is_some_and(|c| !c.is_loaded()) {
                runner.phase = ScenePhase::WaitingForStartup;
                return;
            }
            if ctx.map_vfs.is_none() {
                runner.abort_with_error(
                    &mut ctx.exit_writer,
                    "cannot run --scene: ET data directory is not mounted (pass --et-dir <DIR>)",
                );
                return;
            }
            if let Err(err) = std::fs::create_dir_all(&runner.out_dir) {
                let msg = format!(
                    "failed to create scene output directory '{}': {err}",
                    runner.out_dir.display()
                );
                runner.abort_with_error(&mut ctx.exit_writer, &msg);
                return;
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
                    runner.abort_with_error(&mut ctx.exit_writer, &msg);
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
                        look: item.look.map(glam::Vec3::to_array),
                        angles: item.angles.map(glam::Vec3::to_array),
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
                    runner.entries.push(entry);
                    let next_index = runner.current_index + 1;
                    runner.begin_item(next_index, &mut ctx);
                }
                Some(Err(err)) => {
                    let msg = format!(
                        "failed to write scene shot '{}': {err}",
                        output_path.display()
                    );
                    runner.abort_with_error(&mut ctx.exit_writer, &msg);
                }
                None if frames_waited >= CAPTURE_WRITE_TIMEOUT_FRAMES => {
                    let msg = format!(
                        "timed out waiting for scene screenshot '{}'",
                        output_path.display()
                    );
                    runner.abort_with_error(&mut ctx.exit_writer, &msg);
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
pub(super) fn scene_pose_transform(pose: ActiveScenePose) -> Transform {
    if let Some(angles_deg) = pose.angles {
        Transform::from_translation(render::et_to_bevy_pos(pose.pos))
            .with_rotation(render::et_angles_to_bevy_quat(angles_deg))
    } else {
        render::launch_view_transform(pose.pos, pose.look)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cvar_baseline_restores_between_shots_without_bleed_through() {
        let mut reg = CvarRegistry::new();
        reg.register("r_expDirLightgrid", "1", CvarFlags::ARCHIVE)
            .unwrap();
        reg.register("r_expSoftParticles", "0", CvarFlags::ARCHIVE)
            .unwrap();
        reg.register("r_gamma", "1.3", CvarFlags::ARCHIVE).unwrap();

        let mut baseline = SceneCvarBaseline::default();

        // Shot 1, variant "off": override r_expDirLightgrid=0 and custom user cvar.
        let mut s1_off = BTreeMap::new();
        s1_off.insert("r_expDirLightgrid".to_owned(), "0".to_owned());
        s1_off.insert("r_expSoftParticles".to_owned(), "0".to_owned());
        s1_off.insert("custom_temp_flag".to_owned(), "42".to_owned());
        let out = baseline.apply_item_overrides(&mut reg, &s1_off).unwrap();
        assert!(out.any_changed);
        assert!(!out.needs_map_reload);
        assert!(!out.needs_vid_restart);
        assert_eq!(reg.get_str("r_expDirLightgrid"), Some("0"));
        assert_eq!(reg.get_str("custom_temp_flag"), Some("42"));

        // Shot 1, variant "on": flips r_expSoftParticles=1, drops custom_temp_flag.
        let mut s1_on = BTreeMap::new();
        s1_on.insert("r_expDirLightgrid".to_owned(), "0".to_owned());
        s1_on.insert("r_expSoftParticles".to_owned(), "1".to_owned());
        let out = baseline.apply_item_overrides(&mut reg, &s1_on).unwrap();
        assert!(out.any_changed);
        assert_eq!(reg.get_str("r_expDirLightgrid"), Some("0"));
        assert_eq!(reg.get_str("r_expSoftParticles"), Some("1"));
        assert_eq!(reg.get_str("custom_temp_flag"), None);

        // Shot 2 (no overrides): everything restores cleanly to pre-shot baseline.
        let empty = BTreeMap::new();
        let out = baseline.apply_item_overrides(&mut reg, &empty).unwrap();
        assert!(out.any_changed);
        assert_eq!(reg.get_str("r_expDirLightgrid"), Some("1"));
        assert_eq!(reg.get_str("r_expSoftParticles"), Some("0"));
        assert_eq!(reg.get_str("r_gamma"), Some("1.3"));
    }

    #[test]
    fn classifies_latched_and_reload_cvars_cleanly() {
        let mut reg = CvarRegistry::new();
        reg.register("r_mode", "-1", CvarFlags::ARCHIVE | CvarFlags::LATCH)
            .unwrap();
        reg.register("r_picmip", "0", CvarFlags::ARCHIVE | CvarFlags::LATCH)
            .unwrap();
        reg.register("r_expWaterTessellation", "0", CvarFlags::ARCHIVE)
            .unwrap();
        reg.register("com_pid", "123", CvarFlags::ROM).unwrap();
        reg.register("custom_latched", "0", CvarFlags::LATCH)
            .unwrap();

        assert!(matches!(
            classify_cvar_change(&reg, "r_mode"),
            CvarReloadPolicy::Unsupported(_)
        ));
        assert!(matches!(
            classify_cvar_change(&reg, "com_pid"),
            CvarReloadPolicy::Unsupported(_)
        ));
        assert!(matches!(
            classify_cvar_change(&reg, "custom_latched"),
            CvarReloadPolicy::Unsupported(_)
        ));
        assert_eq!(
            classify_cvar_change(&reg, "r_picmip"),
            CvarReloadPolicy::VidRestartRenderReload
        );
        assert_eq!(
            classify_cvar_change(&reg, "r_expWaterTessellation"),
            CvarReloadPolicy::MapReload
        );

        // Applying an unsupported latched video cvar fails fast without mutating the registry.
        let mut baseline = SceneCvarBaseline::default();
        let mut bad = BTreeMap::new();
        bad.insert("r_mode".to_owned(), "4".to_owned());
        let err = baseline.apply_item_overrides(&mut reg, &bad).unwrap_err();
        assert!(err.contains("r_mode"));
        assert_eq!(reg.get_str("r_mode"), Some("-1"));

        // Applying a latched render cvar flags needs_vid_restart, and restoring it does too.
        let mut picmip = BTreeMap::new();
        picmip.insert("r_picmip".to_owned(), "2".to_owned());
        let out = baseline.apply_item_overrides(&mut reg, &picmip).unwrap();
        assert!(out.needs_vid_restart);
        assert_eq!(reg.get_str("r_picmip"), Some("2"));

        let out_restore = baseline
            .apply_item_overrides(&mut reg, &BTreeMap::new())
            .unwrap();
        assert!(out_restore.needs_vid_restart);
        assert_eq!(reg.get_str("r_picmip"), Some("0"));
    }
}
