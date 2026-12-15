//! Main + Render schedule phase timings for `com_speeds` hitch logs and `--benchmark-frames`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use bevy::platform::time::Instant;
use bevy::prelude::*;
use bevy::render::{Render, RenderApp, RenderSystems};
use bevy::time::TimeSystems;

use super::{lock, ms_between};

/// Latest per-phase timings recorded by the `RenderApp` schedule (in milliseconds).
#[derive(Debug, Clone, Copy, Default)]
pub struct RenderPhaseTimings {
    /// `ExtractCommands` + `PrepareAssets` + `PrepareMeshes` + `CreateViews` + `Specialize` +
    /// `PrepareViews`.
    pub prep_assets_ms: f32,
    /// Subset of preparation spanning window configuration and drawable acquisition.
    /// Includes parallel work between the schedule marks, not a GPU timestamp.
    pub window_ms: f32,
    /// `Queue` + `QueueMeshes` + `QueueSweep` + `PhaseSort`.
    pub queue_sort_ms: f32,
    /// `Prepare` (`PrepareResources*` + `PrepareBindGroups`).
    pub prepare_gpu_ms: f32,
    /// Sub-split of `Prepare`: `PrepareResources*` before `PrepareBindGroups`.
    pub prepare_res_ms: f32,
    /// Sub-split of `Prepare`: `PrepareBindGroups`.
    pub prepare_bg_ms: f32,
    /// `Render` (render graph execution, `wgpu` command submission, swapchain present).
    pub draw_present_ms: f32,
    /// Sub-split of `Render` (`Core3d` schedule): `Prepass` (depth/normal/SSAO).
    pub c3d_prepass_ms: f32,
    /// Sub-split of `Render` (`Core3d` schedule): `MainPass` (opaque/alpha/transparent).
    pub c3d_main_ms: f32,
    /// Sub-split of `Render` (`Core3d` schedule): `EarlyPostProcess` + `PostProcess`.
    pub c3d_post_ms: f32,
    /// Sub-split of `Render`: `RenderGraph::Begin..Render` (Core3d + Core2d + Hanabi).
    pub rg_render_ms: f32,
    /// Sub-split of `Render`: `RenderGraph::Submit` (`wgpu::Queue::submit`).
    pub rg_submit_ms: f32,
    /// Sub-split of `Render`: post-`RenderGraph` (`window.present()`).
    pub present_ms: f32,
    /// `Cleanup` + `PostCleanup`.
    pub cleanup_ms: f32,
    /// Total `Render` schedule duration.
    pub total_ms: f32,
}

/// Instants marked by the `RenderApp` systems during one render frame.
#[derive(Debug, Default)]
struct RenderPhaseMarks {
    t_start: Option<Instant>,
    t_window_start: Option<Instant>,
    t_window_end: Option<Instant>,
    t_queue: Option<Instant>,
    t_prepare: Option<Instant>,
    t_prep_bg: Option<Instant>,
    t_render: Option<Instant>,
    t_rg_submit_start: Option<Instant>,
    t_rg_submit_end: Option<Instant>,
    t_after_render: Option<Instant>,
    c3d_t0: Option<Instant>,
    c3d_t1: Option<Instant>,
    c3d_t2: Option<Instant>,
    c3d_prepass_ms: f32,
    c3d_main_ms: f32,
    c3d_post_ms: f32,
    last: RenderPhaseTimings,
}

/// Marks shared between the main world and the `RenderApp` sub-app.
#[derive(Resource, Debug, Clone)]
struct RenderPhaseShared {
    marks: Arc<Mutex<RenderPhaseMarks>>,
    enabled: Arc<AtomicBool>,
}

impl Default for RenderPhaseShared {
    fn default() -> Self {
        Self {
            marks: Arc::new(Mutex::new(RenderPhaseMarks::default())),
            enabled: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl RenderPhaseShared {
    #[inline]
    fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }
}

/// Aggregated mean/max phase timings over a telemetry window.
#[derive(Debug, Clone, Copy, Default)]
pub struct FramePhaseSummary {
    pub samples: u32,
    pub total_ms: f64,
    pub main_ms: f64,
    pub pre_ms: f64,
    pub update_ms: f64,
    pub post_ms: f64,
    pub post_pre_xform_ms: f64,
    pub post_xform_vis_ms: f64,
    pub post_after_vis_ms: f64,
    pub gap_ms: f64,
    pub render_total_ms: f64,
    pub render_prep_assets_ms: f64,
    pub render_window_ms: f64,
    pub render_queue_ms: f64,
    pub render_prepare_gpu_ms: f64,
    pub render_prep_res_ms: f64,
    pub render_prep_bg_ms: f64,
    pub render_draw_present_ms: f64,
    pub render_c3d_prepass_ms: f64,
    pub render_c3d_main_ms: f64,
    pub render_c3d_post_ms: f64,
    pub render_rg_render_ms: f64,
    pub render_rg_submit_ms: f64,
    pub render_present_ms: f64,
    pub render_cleanup_ms: f64,
    pub max_total_ms: f32,
    pub max_gap_ms: f32,
    pub max_render_ms: f32,
    /// Break down the same slowest render frame, not unrelated per-phase maxima.
    pub slowest_render: RenderPhaseTimings,
}

/// One main-world frame split at the phase marks (ms).
struct MainFrameTimings {
    total: f32,
    main: f32,
    pre: f32,
    update: f32,
    post: f32,
    post_pre_xform: f32,
    post_xform_vis: f32,
    post_after_vis: f32,
    gap: f32,
}

impl FramePhaseSummary {
    /// Adds one frame to these running sums and peaks.
    fn accumulate(&mut self, m: &MainFrameTimings, r: &RenderPhaseTimings) {
        let add = |sum: &mut f64, v: f32| *sum += f64::from(v);
        self.samples = self.samples.saturating_add(1);
        add(&mut self.total_ms, m.total);
        add(&mut self.main_ms, m.main);
        add(&mut self.pre_ms, m.pre);
        add(&mut self.update_ms, m.update);
        add(&mut self.post_ms, m.post);
        add(&mut self.post_pre_xform_ms, m.post_pre_xform);
        add(&mut self.post_xform_vis_ms, m.post_xform_vis);
        add(&mut self.post_after_vis_ms, m.post_after_vis);
        add(&mut self.gap_ms, m.gap);
        add(&mut self.render_total_ms, r.total_ms);
        add(&mut self.render_prep_assets_ms, r.prep_assets_ms);
        add(&mut self.render_window_ms, r.window_ms);
        add(&mut self.render_queue_ms, r.queue_sort_ms);
        add(&mut self.render_prepare_gpu_ms, r.prepare_gpu_ms);
        add(&mut self.render_prep_res_ms, r.prepare_res_ms);
        add(&mut self.render_prep_bg_ms, r.prepare_bg_ms);
        add(&mut self.render_draw_present_ms, r.draw_present_ms);
        add(&mut self.render_c3d_prepass_ms, r.c3d_prepass_ms);
        add(&mut self.render_c3d_main_ms, r.c3d_main_ms);
        add(&mut self.render_c3d_post_ms, r.c3d_post_ms);
        add(&mut self.render_rg_render_ms, r.rg_render_ms);
        add(&mut self.render_rg_submit_ms, r.rg_submit_ms);
        add(&mut self.render_present_ms, r.present_ms);
        add(&mut self.render_cleanup_ms, r.cleanup_ms);
        self.max_total_ms = self.max_total_ms.max(m.total);
        self.max_gap_ms = self.max_gap_ms.max(m.gap);
        if r.total_ms > self.max_render_ms {
            self.max_render_ms = r.total_ms;
            self.slowest_render = *r;
        }
    }

    /// These sums divided by the sample count (peaks unchanged).
    fn mean(&self) -> Self {
        let n = f64::from(self.samples.max(1));
        Self {
            samples: self.samples,
            total_ms: self.total_ms / n,
            main_ms: self.main_ms / n,
            pre_ms: self.pre_ms / n,
            update_ms: self.update_ms / n,
            post_ms: self.post_ms / n,
            post_pre_xform_ms: self.post_pre_xform_ms / n,
            post_xform_vis_ms: self.post_xform_vis_ms / n,
            post_after_vis_ms: self.post_after_vis_ms / n,
            gap_ms: self.gap_ms / n,
            render_total_ms: self.render_total_ms / n,
            render_prep_assets_ms: self.render_prep_assets_ms / n,
            render_window_ms: self.render_window_ms / n,
            render_queue_ms: self.render_queue_ms / n,
            render_prepare_gpu_ms: self.render_prepare_gpu_ms / n,
            render_prep_res_ms: self.render_prep_res_ms / n,
            render_prep_bg_ms: self.render_prep_bg_ms / n,
            render_draw_present_ms: self.render_draw_present_ms / n,
            render_c3d_prepass_ms: self.render_c3d_prepass_ms / n,
            render_c3d_main_ms: self.render_c3d_main_ms / n,
            render_c3d_post_ms: self.render_c3d_post_ms / n,
            render_rg_render_ms: self.render_rg_render_ms / n,
            render_rg_submit_ms: self.render_rg_submit_ms / n,
            render_present_ms: self.render_present_ms / n,
            render_cleanup_ms: self.render_cleanup_ms / n,
            ..*self
        }
    }
}

/// Running Main + Render phase timing breakdown for `com_speeds` and `--benchmark-frames`.
#[derive(Resource, Debug, Clone, Default)]
pub struct FramePhaseTelemetry {
    render_shared: RenderPhaseShared,
    prev_last_at: Option<Instant>,
    first_at: Option<Instant>,
    update_at: Option<Instant>,
    post_update_at: Option<Instant>,
    post_xform_at: Option<Instant>,
    post_vis_at: Option<Instant>,
    /// Latest frame (ms).
    pub(super) last_total_ms: f32,
    pub(super) last_main_ms: f32,
    pub(super) last_pre_ms: f32,
    pub(super) last_update_ms: f32,
    pub(super) last_post_ms: f32,
    pub(super) last_gap_ms: f32,
    pub(super) last_render: RenderPhaseTimings,
    /// Sums and peaks over the current window (benchmark or 1 s `com_speeds` window).
    window: FramePhaseSummary,
    pub(super) last_hitch_log_at: Option<Instant>,
}

impl FramePhaseTelemetry {
    /// Enables or disables per-frame phase timing marks across Main and Render worlds.
    /// Disabled by default in normal play so normal gameplay pays zero `Instant::now()` / `Mutex`
    /// overhead; enabled automatically for `--benchmark-frames` and `com_speeds != 0`.
    pub fn set_enabled(&self, enabled: bool) {
        self.render_shared.enabled.store(enabled, Ordering::Relaxed);
    }

    /// Returns `true` when phase timing capture is currently active.
    #[inline]
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.render_shared.is_enabled()
    }

    /// Resets the running averages/peaks (called when benchmark warmup completes).
    pub fn reset_window(&mut self) {
        self.window = FramePhaseSummary::default();
    }

    /// Mean/max breakdown across all samples recorded since [`Self::reset_window`].
    #[must_use]
    pub fn summary(&self) -> FramePhaseSummary {
        self.window.mean()
    }

    /// Closes the main-world frame at `now` (`Last`) and folds in the latest render frame.
    pub(super) fn finish_main_frame(&mut self, now: Instant) {
        if !self.is_enabled() {
            return;
        }
        let r = lock(&self.render_shared.marks).last;
        self.last_render = r;
        let Some(first) = self.first_at else {
            self.prev_last_at = Some(now);
            return;
        };
        let pre_end = self.update_at.unwrap_or(now);
        let post_start = self.post_update_at.unwrap_or(now);
        let post_xform = self.post_xform_at.unwrap_or(now);
        let post_vis = self.post_vis_at.unwrap_or(now);
        let main = ms_between(first, now);
        let m = MainFrameTimings {
            total: self.prev_last_at.map_or(main, |p| ms_between(p, now)),
            main,
            pre: ms_between(first, pre_end),
            update: ms_between(pre_end, post_start),
            post: ms_between(post_start, now),
            post_pre_xform: ms_between(post_start, post_xform),
            post_xform_vis: ms_between(post_xform, post_vis),
            post_after_vis: ms_between(post_vis, now),
            gap: self.prev_last_at.map_or(0.0, |p| ms_between(p, first)),
        };

        self.prev_last_at = Some(now);
        self.last_total_ms = m.total;
        self.last_main_ms = m.main;
        self.last_pre_ms = m.pre;
        self.last_update_ms = m.update;
        self.last_post_ms = m.post;
        self.last_gap_ms = m.gap;
        self.window.accumulate(&m, &r);
    }
}

/// Registers the Main and Render schedule phase marks feeding `telemetry`.
pub(super) fn add_phase_mark_systems(app: &mut App, telemetry: &FramePhaseTelemetry) {
    use bevy::camera::visibility::VisibilitySystems;
    use bevy::core_pipeline::schedule::{Core3d, Core3dSystems};
    use bevy::render::renderer::{RenderGraph, RenderGraphSystems};
    use bevy::transform::TransformSystems;

    app.add_systems(First, phase_mark_first_system.before(TimeSystems))
        .add_systems(Update, phase_mark_update_start_system)
        .add_systems(
            PostUpdate,
            (
                phase_mark_post_update_start_system
                    .before(crate::bridge::net_loop::net_frame_system)
                    .before(TransformSystems::Propagate),
                phase_mark_post_xform_system
                    .after(TransformSystems::Propagate)
                    .before(VisibilitySystems::VisibilityPropagate),
                phase_mark_post_vis_system.after(VisibilitySystems::CheckVisibility),
            ),
        );

    let Some(render_app) = app.get_sub_app_mut(RenderApp) else {
        return;
    };
    render_app
        .insert_resource(telemetry.render_shared.clone())
        .add_systems(
            Render,
            (
                render_phase_mark_start.before(RenderSystems::ExtractCommands),
                mark(|m| &mut m.t_window_start)
                    .in_set(RenderSystems::PrepareViews)
                    .before(bevy::render::view::window::prepare_windows),
                mark(|m| &mut m.t_window_end)
                    .in_set(RenderSystems::PrepareViews)
                    .after(bevy::render::view::window::prepare_windows),
                mark(|m| &mut m.t_queue)
                    .after(RenderSystems::PrepareViews)
                    .before(RenderSystems::Queue),
                mark(|m| &mut m.t_prepare)
                    .after(RenderSystems::PhaseSort)
                    .before(RenderSystems::Prepare),
                mark(|m| &mut m.t_prep_bg)
                    .after(RenderSystems::PrepareResourcesFlush)
                    .before(RenderSystems::PrepareBindGroups),
                mark(|m| &mut m.t_render)
                    .after(RenderSystems::Prepare)
                    .before(RenderSystems::Render),
                mark(|m| &mut m.t_after_render)
                    .after(RenderSystems::Render)
                    .before(RenderSystems::Cleanup),
                render_phase_mark_end.after(RenderSystems::Cleanup),
            ),
        )
        .add_systems(
            RenderGraph,
            (
                mark(|m| &mut m.t_rg_submit_start)
                    .after(RenderGraphSystems::Render)
                    .before(RenderGraphSystems::Submit),
                mark(|m| &mut m.t_rg_submit_end)
                    .after(RenderGraphSystems::Submit)
                    .before(RenderGraphSystems::Finish),
            ),
        )
        .add_systems(
            Core3d,
            (
                mark(|m| &mut m.c3d_t0).before(Core3dSystems::Prepass),
                c3d_mark_main
                    .after(Core3dSystems::Prepass)
                    .before(Core3dSystems::MainPass),
                c3d_mark_post
                    .after(Core3dSystems::MainPass)
                    .before(Core3dSystems::EarlyPostProcess),
                c3d_mark_end.after(Core3dSystems::PostProcess),
            ),
        );
}

/// A render system stamping `Instant::now()` into one [`RenderPhaseMarks`] slot.
fn mark(
    slot: fn(&mut RenderPhaseMarks) -> &mut Option<Instant>,
) -> impl FnMut(Res<RenderPhaseShared>) {
    move |shared: Res<RenderPhaseShared>| {
        if !shared.is_enabled() {
            return;
        }
        *slot(&mut lock(&shared.marks)) = Some(Instant::now());
    }
}

fn phase_mark_first_system(mut telemetry: ResMut<FramePhaseTelemetry>) {
    if !telemetry.is_enabled() {
        return;
    }
    telemetry.first_at = Some(Instant::now());
    telemetry.update_at = None;
    telemetry.post_update_at = None;
    telemetry.post_xform_at = None;
    telemetry.post_vis_at = None;
}

fn phase_mark_update_start_system(mut telemetry: ResMut<FramePhaseTelemetry>) {
    if !telemetry.is_enabled() || telemetry.update_at.is_some() {
        return;
    }
    telemetry.update_at = Some(Instant::now());
}

fn phase_mark_post_update_start_system(mut telemetry: ResMut<FramePhaseTelemetry>) {
    if !telemetry.is_enabled() || telemetry.post_update_at.is_some() {
        return;
    }
    telemetry.post_update_at = Some(Instant::now());
}

fn phase_mark_post_xform_system(mut telemetry: ResMut<FramePhaseTelemetry>) {
    if !telemetry.is_enabled() {
        return;
    }
    telemetry.post_xform_at = Some(Instant::now());
}

fn phase_mark_post_vis_system(mut telemetry: ResMut<FramePhaseTelemetry>) {
    if !telemetry.is_enabled() {
        return;
    }
    telemetry.post_vis_at = Some(Instant::now());
}

fn render_phase_mark_start(shared: Res<RenderPhaseShared>) {
    if !shared.is_enabled() {
        return;
    }
    let mut m = lock(&shared.marks);
    m.t_start = Some(Instant::now());
    m.c3d_prepass_ms = 0.0;
    m.c3d_main_ms = 0.0;
    m.c3d_post_ms = 0.0;
}

fn c3d_mark_main(shared: Res<RenderPhaseShared>) {
    if !shared.is_enabled() {
        return;
    }
    let now = Instant::now();
    let mut m = lock(&shared.marks);
    if let Some(t0) = m.c3d_t0.take() {
        m.c3d_prepass_ms += ms_between(t0, now);
    }
    m.c3d_t1 = Some(now);
}

fn c3d_mark_post(shared: Res<RenderPhaseShared>) {
    if !shared.is_enabled() {
        return;
    }
    let now = Instant::now();
    let mut m = lock(&shared.marks);
    if let Some(t1) = m.c3d_t1.take() {
        m.c3d_main_ms += ms_between(t1, now);
    }
    m.c3d_t2 = Some(now);
}

fn c3d_mark_end(shared: Res<RenderPhaseShared>) {
    if !shared.is_enabled() {
        return;
    }
    let now = Instant::now();
    let mut m = lock(&shared.marks);
    if let Some(t2) = m.c3d_t2.take() {
        m.c3d_post_ms += ms_between(t2, now);
    }
}

fn render_phase_mark_end(shared: Res<RenderPhaseShared>) {
    if !shared.is_enabled() {
        return;
    }
    let now = Instant::now();
    let mut m = lock(&shared.marks);
    let Some(t0) = m.t_start.take() else {
        return;
    };
    let window_start = m.t_window_start.take();
    let window_end = m.t_window_end.take();
    let t1 = m.t_queue.take().unwrap_or(now);
    let t2 = m.t_prepare.take().unwrap_or(now);
    let t2b = m.t_prep_bg.take().unwrap_or(t2);
    let t3 = m.t_render.take().unwrap_or(now);
    let t3a = m.t_rg_submit_start.take().unwrap_or(t3);
    let t3b = m.t_rg_submit_end.take().unwrap_or(t3a);
    let t4 = m.t_after_render.take().unwrap_or(now);
    m.last = RenderPhaseTimings {
        prep_assets_ms: ms_between(t0, t1),
        window_ms: window_start
            .zip(window_end)
            .map_or(0.0, |(a, b)| ms_between(a, b)),
        queue_sort_ms: ms_between(t1, t2),
        prepare_gpu_ms: ms_between(t2, t3),
        prepare_res_ms: ms_between(t2, t2b),
        prepare_bg_ms: ms_between(t2b, t3),
        draw_present_ms: ms_between(t3, t4),
        c3d_prepass_ms: m.c3d_prepass_ms,
        c3d_main_ms: m.c3d_main_ms,
        c3d_post_ms: m.c3d_post_ms,
        rg_render_ms: ms_between(t3, t3a),
        rg_submit_ms: ms_between(t3a, t3b),
        present_ms: ms_between(t3b, t4),
        cleanup_ms: ms_between(t4, now),
        total_ms: ms_between(t0, now),
    };
}
