//! Multiview (ET:Legacy `cg_multiview.c`): `mv*` commands, merged-client window
//! bookkeeping, picture-in-picture viewport cameras and their overlays.
//!
//! - The server merges the snapshots of every `mvadd`ed player and lists them in
//!   `ps.powerups[PW_MVCLIENTLIST]`; [`etgold_cgame::MultiviewState`] turns that into windows.
//! - The main window drives the main 3D camera from the merged player's interpolated entity
//!   pose (`CG_mvDraw` for `cg.mvCurrentMainview`), applied after `sync_live_camera_system`.
//! - Every picture-in-picture window renders through its own [`MultiviewCamera`] into an
//!   image target that is composited by egui with the `CG_mvWindowOverlay` text and border.
//!   Single-camera queries elsewhere must exclude [`MultiviewCamera`] (like `SkyPortalCamera`).
//! - Secondary views: PIP cameras render [`MULTIVIEW_SCENE_LAYER`] and the sky portal
//!   camera `SKY_PORTAL_SCENE_LAYER`, never layer `0`, so the shadow-casting map sun (layer
//!   `0`) builds CSM cascades for the main view only; an unshadowed mirror of the sun lights
//!   the secondary layers. While a secondary camera exists, untagged renderables get every
//!   scene layer, and `pvs_visibility_system` narrows PVS-culled entities per view. PIPs are
//!   capped ([`MAX_PIP_CAMERAS`], 512×384), untonemapped, rendered round-robin
//!   ([`PIP_RENDERS_PER_FRAME`]) and resized in place after a debounce.

use std::collections::HashMap;

use bevy::camera::RenderTarget;
use bevy::camera::visibility::RenderLayers;
use bevy::core_pipeline::tonemapping::{DebandDither, Tonemapping};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureFormat};
use bevy::window::PrimaryWindow;
use bevy_egui::{EguiPrimaryContextPass, egui};
use etgold_cgame::multiview::{MV_PIP_HEIGHT, MV_PIP_WIDTH, mv_fov_x, mv_fov_y, mv_view_origin};
use etgold_cgame::{CGameRenderEvent, MultiviewState, MvClientInfo};
use etgold_net::Snapshot;

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::world::{FirstPersonViewModel, LiveEntity};
use crate::cmd::CmdSystems;
use crate::render::sky::SKY_MULTIVIEW_LAYER;
use crate::render::{
    DEFAULT_CAMERA_FAR, DEFAULT_CAMERA_NEAR, SkyPortalCamera, et_angles_to_bevy_quat,
    et_to_bevy_pos,
};
use crate::ui::CvarStore;
use crate::ui::virtual_screen::VirtualScreen;
use etgold_cgame::bg_public::ET_PLAYER;

mod commands;
mod layers;
mod overlay;
#[cfg(test)]
mod tests;

use commands::{handle_mv_commands_system, process_client_list_system, register_multiview_system};
use layers::{
    hide_viewed_bodies_system, sync_pvs_hierarchy_layers_system, sync_secondary_view_sun_system,
    tag_secondary_view_layers_system,
};
use overlay::render_multiview_overlay_system;

/// Marker of a multiview picture-in-picture camera (viewed client `pid`).
///
/// Negative sentinel `pid` values are reserved for isolated UI offscreen preview cameras
/// (e.g. the HUD 3D head and Limbo character turntable) so main-camera queries skip them without
/// polling them as world-space PIP viewpoints.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct MultiviewCamera {
    /// Viewed client (`>= 0` for world-space multiview PIPs, `< 0` for isolated UI previews).
    pub pid: i32,
}

impl MultiviewCamera {
    /// Whether this camera is a world-space multiview PIP (as opposed to an isolated UI preview).
    #[must_use]
    pub const fn is_world_pip(self) -> bool {
        self.pid >= 0
    }
}

/// Render order of PIP cameras (before the sky portal at `-1` and the main view at `0`).
const MULTIVIEW_CAMERA_ORDER: isize = -2;

/// Render layer of world content inside the PIP cameras' PVS.
pub const MULTIVIEW_SCENE_LAYER: usize = 24;
/// First private render layer of a PIP camera slot ([`pip_slot_layer`]).
const PIP_SLOT_LAYER_BASE: usize = 26;
/// Most PIP windows rendered through a camera at once (further windows show a black frame).
const MAX_PIP_CAMERAS: usize = 4;
/// Largest PIP render target (physical pixels).
const PIP_MAX_SIZE: UVec2 = UVec2::new(512, 384);
/// PIP cameras rendered per frame (round-robin; 4 PIPs at 144 FPS refresh at 72 Hz each).
const PIP_RENDERS_PER_FRAME: usize = 2;
/// Seconds a new window size must stay stable before PIP targets are resized.
const PIP_RESIZE_DEBOUNCE_SECS: f64 = 0.25;

/// Multiview state of the live session.
#[derive(Resource, Debug, Default)]
pub struct MultiviewViews {
    /// Window bookkeeping.
    pub state: MultiviewState,
    /// PIP render targets by client.
    targets: HashMap<i32, PipTarget>,
}

#[derive(Debug)]
struct PipTarget {
    camera: Entity,
    /// Private render layer slot (`0..MAX_PIP_CAMERAS`, [`pip_slot_layer`]).
    slot: usize,
    image: Handle<Image>,
    size: UVec2,
    texture: Option<egui::TextureId>,
}

/// Pose of a merged player this frame (ET space).
#[derive(Debug, Clone, Copy, PartialEq)]
struct MvPose {
    /// Eye origin.
    pub origin: glam::Vec3,
    /// View angles (degrees).
    pub angles: glam::Vec3,
    /// Horizontal FOV (degrees).
    pub fov_x: f32,
}

/// Private render layer of PIP camera slot `slot`: the viewed player's own body leaves
/// [`MULTIVIEW_SCENE_LAYER`] for the other slots' layers, so each PIP hides only its own
/// player (ET draws the window's client `RF_THIRD_PERSON`, `CG_mvDraw`).
#[must_use]
pub const fn pip_slot_layer(slot: usize) -> usize {
    PIP_SLOT_LAYER_BASE + slot
}

/// Default render layers of dynamic world entities: main view (`0`) and multiview PIPs
/// ([`MULTIVIEW_SCENE_LAYER`]), never the 3D skybox portal camera (`SKY_PORTAL_SCENE_LAYER`).
#[must_use]
pub fn dynamic_scene_layers() -> RenderLayers {
    RenderLayers::from_layers(&[0, MULTIVIEW_SCENE_LAYER])
}

/// Physical pixel size of a full-size PIP for a `width x height` (logical) window.
#[must_use]
fn pip_pixel_size(width: f32, height: f32, scale_factor: f32) -> UVec2 {
    let vs = VirtualScreen::new(width, height, 1.0);
    let px = vs.scale * scale_factor.max(0.1);
    UVec2::new(
        ((MV_PIP_WIDTH * px).round() as u32).clamp(32, PIP_MAX_SIZE.x),
        ((MV_PIP_HEIGHT * px).round() as u32).clamp(24, PIP_MAX_SIZE.y),
    )
}

/// Indices (into `0..count`) of the PIP cameras rendered on `frame` (round-robin, at most
/// `budget` per frame).
#[must_use]
fn pip_round_robin_active(frame: u64, count: usize, budget: usize, index: usize) -> bool {
    if count == 0 || index >= count {
        return false;
    }
    let budget = budget.clamp(1, count);
    let start = ((frame % count as u64) as usize * budget) % count;
    (index + count - start) % count < budget
}

fn now_ms(time: &Time<Real>) -> i64 {
    (time.elapsed_secs_f64() * 1000.0) as i64
}

/// Per-frame index of merged players' entity sync poses and `eFlags`, built once per frame
/// instead of scanning the render events / snapshot entities for every PIP.
#[derive(Debug, Default)]
struct MvPoseIndex {
    poses: HashMap<i32, (glam::Vec3, glam::Vec3)>,
    e_flags: HashMap<i32, i32>,
}

impl MvPoseIndex {
    /// Re-indexes `frame`'s player entity syncs and `snap`'s entity flags (reusing storage).
    pub fn rebuild(&mut self, frame: &LiveFrame, snap: Option<&Snapshot>) {
        self.poses.clear();
        self.e_flags.clear();
        for ev in &frame.output.render {
            if let CGameRenderEvent::EntitySync {
                entity_num,
                origin,
                angles_deg,
                e_type,
                ..
            } = ev
                && *e_type == ET_PLAYER
            {
                self.poses
                    .entry(*entity_num)
                    .or_insert((*origin, *angles_deg));
            }
        }
        if let Some(snap) = snap {
            for e in &snap.entities {
                self.e_flags.entry(e.number).or_insert(e.e_flags);
            }
        }
    }

    /// Interpolated pose of merged player `pid` from this frame's entity sync events.
    #[must_use]
    pub fn pose(
        &self,
        snap: Option<&Snapshot>,
        pid: i32,
        cg_fov: f32,
        binoc_zoom: f32,
    ) -> Option<MvPose> {
        let &(origin, angles) = self.poses.get(&pid)?;
        let e_flags = self.e_flags.get(&pid).copied().unwrap_or(0);
        let info = snap
            .and_then(|s| MvClientInfo::decode(&s.player_state, pid))
            .unwrap_or_default();
        Some(MvPose {
            origin: mv_view_origin(origin, e_flags),
            angles,
            fov_x: mv_fov_x(e_flags, &info, cg_fov, binoc_zoom),
        })
    }
}

/// Reusable per-frame state of [`sync_multiview_cameras_system`].
#[derive(Debug, Default)]
pub struct MultiviewScratch {
    poses: MvPoseIndex,
    wanted: Vec<i32>,
    stale: Vec<i32>,
    posed: Vec<Entity>,
    frame: u64,
    /// Applied PIP target size (`ZERO` until first measured).
    size: UVec2,
    /// Pending window-driven size and the time it was first seen.
    pending: Option<(UVec2, f64)>,
}

fn perspective(fov_x: f32, aspect: f32) -> Projection {
    Projection::Perspective(PerspectiveProjection {
        fov: mv_fov_y(fov_x, aspect.max(0.1), 1.0).to_radians(),
        aspect_ratio: aspect,
        near: DEFAULT_CAMERA_NEAR,
        far: DEFAULT_CAMERA_FAR,
        ..default()
    })
}

/// `PostUpdate`: main view override and PIP camera spawn / update / despawn.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) fn sync_multiview_cameras_system(
    mut commands: Commands,
    frame: Res<LiveFrame>,
    session: Res<ClientGameSession>,
    cvars: Res<CvarStore>,
    time: Res<Time<Real>>,
    mut views: ResMut<MultiviewViews>,
    mut images: ResMut<Assets<Image>>,
    windows: Query<&Window, With<PrimaryWindow>>,
    mut pip_cameras: Query<(&mut Transform, &mut Projection, &mut Camera), With<MultiviewCamera>>,
    mut main_cameras: Query<
        (&mut Transform, &mut Projection),
        (
            With<Camera3d>,
            Without<MultiviewCamera>,
            Without<SkyPortalCamera>,
            Without<LiveEntity>,
            Without<FirstPersonViewModel>,
        ),
    >,
    mut viewmodels: Query<&mut Visibility, With<FirstPersonViewModel>>,
    mut scratch: Local<MultiviewScratch>,
) {
    let scratch = &mut *scratch;
    if !views.state.is_active() && views.targets.is_empty() {
        return;
    }
    let snap = session.cgame.interpolator.snap();
    let cg_fov = cvars
        .0
        .get_f32("cg_fov")
        .filter(|f| f.is_finite() && *f > 1.0)
        .unwrap_or(90.0);
    let binoc = cvars
        .0
        .get_f32("cg_zoomDefaultSniper")
        .unwrap_or(20.0)
        .clamp(4.0, 20.0);
    scratch.poses.rebuild(&frame, snap);

    // Main view: the merged player's eyes drive the main camera.
    if frame.active
        && let Some(pid) = views.state.main_pid()
        && let Some(pose) = scratch.poses.pose(snap, pid, cg_fov, binoc)
    {
        for (mut transform, mut projection) in &mut main_cameras {
            transform.translation = et_to_bevy_pos(pose.origin);
            transform.rotation = et_angles_to_bevy_quat(pose.angles);
            if let Projection::Perspective(p) = &*projection {
                let target_fov = mv_fov_y(pose.fov_x, p.aspect_ratio.max(0.1), 1.0).to_radians();
                if (p.fov - target_fov).abs() > 1e-5
                    && let Projection::Perspective(p_mut) = &mut *projection
                {
                    p_mut.fov = target_fov;
                }
            }
        }
        // Hide the local first-person viewmodel while watching another player's multiview feed.
        for mut vis in &mut viewmodels {
            vis.set_if_neq(Visibility::Hidden);
        }
    }

    // PIP cameras (at most `MAX_PIP_CAMERAS`).
    scratch.wanted.clear();
    if frame.active {
        scratch
            .wanted
            .extend(views.state.pips.iter().map(|w| w.pid).take(MAX_PIP_CAMERAS));
    }
    scratch.stale.clear();
    scratch.stale.extend(
        views
            .targets
            .keys()
            .copied()
            .filter(|pid| !scratch.wanted.contains(pid)),
    );
    for pid in &scratch.stale {
        if let Some(t) = views.targets.remove(pid) {
            commands.entity(t.camera).try_despawn();
            images.remove(&t.image);
        }
    }
    if scratch.wanted.is_empty() {
        return;
    }

    // Debounced window-driven target size: resizes reuse the cameras and images in place.
    let measured = windows.single().map_or(UVec2::new(256, 192), |w| {
        pip_pixel_size(w.width(), w.height(), w.scale_factor())
    });
    let now = time.elapsed_secs_f64();
    if scratch.size == UVec2::ZERO {
        scratch.size = measured;
    } else if measured == scratch.size {
        scratch.pending = None;
    } else {
        match scratch.pending {
            Some((pending, since)) if pending == measured => {
                if now - since >= PIP_RESIZE_DEBOUNCE_SECS {
                    scratch.size = measured;
                    scratch.pending = None;
                }
            }
            _ => scratch.pending = Some((measured, now)),
        }
    }
    let size = scratch.size;
    let aspect = size.x as f32 / size.y.max(1) as f32;

    scratch.posed.clear();
    for &pid in &scratch.wanted {
        let pose = scratch.poses.pose(snap, pid, cg_fov, binoc);
        if let Some(t) = views.targets.get(&pid) {
            let camera_entity = t.camera;
            let needs_resize = t.size != size;
            if needs_resize && let Some(t_mut) = views.targets.get_mut(&pid) {
                if let Some(mut image) = images.get_mut(&t_mut.image) {
                    image.resize(Extent3d {
                        width: size.x,
                        height: size.y,
                        depth_or_array_layers: 1,
                    });
                }
                t_mut.size = size;
            }
            if let Ok((mut transform, mut projection, mut camera)) =
                pip_cameras.get_mut(camera_entity)
            {
                if let Some(pose) = pose {
                    scratch.posed.push(camera_entity);
                    let next_pos = et_to_bevy_pos(pose.origin);
                    let next_rot = et_angles_to_bevy_quat(pose.angles);
                    if transform.translation != next_pos || transform.rotation != next_rot {
                        transform.translation = next_pos;
                        transform.rotation = next_rot;
                    }
                    let target_fov = mv_fov_y(pose.fov_x, aspect.max(0.1), 1.0).to_radians();
                    let proj_needs_update = match &*projection {
                        Projection::Perspective(p) => {
                            (p.fov - target_fov).abs() > 1e-5
                                || (p.aspect_ratio - aspect).abs() > 1e-5
                        }
                        _ => true,
                    };
                    if proj_needs_update {
                        *projection = perspective(pose.fov_x, aspect);
                    }
                } else if camera.is_active {
                    camera.is_active = false;
                }
            }
            continue;
        }
        let image = images.add(Image::new_target_texture(
            size.x,
            size.y,
            TextureFormat::Rgba8UnormSrgb,
            None,
        ));
        let (transform, fov_x) = pose.map_or((Transform::default(), cg_fov), |p| {
            (
                Transform::from_translation(et_to_bevy_pos(p.origin))
                    .with_rotation(et_angles_to_bevy_quat(p.angles)),
                p.fov_x,
            )
        });
        let slot = (0..MAX_PIP_CAMERAS)
            .find(|s| views.targets.values().all(|t| t.slot != *s))
            .unwrap_or(0);
        let camera = commands
            .spawn(pip_camera_bundle(
                pid,
                slot,
                image.clone(),
                transform,
                perspective(fov_x, aspect),
                pose.is_some(),
            ))
            .id();
        views.targets.insert(
            pid,
            PipTarget {
                camera,
                slot,
                image,
                size,
                texture: None,
            },
        );
    }

    // Round-robin: only `PIP_RENDERS_PER_FRAME` posed PIPs render each frame; the others keep
    // their last image.
    let count = scratch.posed.len();
    for (index, &entity) in scratch.posed.iter().enumerate() {
        let active = pip_round_robin_active(scratch.frame, count, PIP_RENDERS_PER_FRAME, index);
        if let Ok((_, _, mut camera)) = pip_cameras.get_mut(entity)
            && camera.is_active != active
        {
            camera.is_active = active;
        }
    }
    scratch.frame = scratch.frame.wrapping_add(1);
}

/// Components of a PIP camera rendering client `pid` into `image`.
fn pip_camera_bundle(
    pid: i32,
    slot: usize,
    image: Handle<Image>,
    transform: Transform,
    projection: Projection,
    is_active: bool,
) -> impl Bundle {
    (
        Name::new(format!("MultiviewCamera {pid}")),
        MultiviewCamera { pid },
        Camera3d::default(),
        Camera {
            order: MULTIVIEW_CAMERA_ORDER,
            is_active,
            clear_color: ClearColorConfig::Custom(Color::BLACK),
            ..default()
        },
        RenderTarget::Image(image.into()),
        Msaa::Off,
        // Small SDR PIPs skip the tonemapping LUT and debanding passes.
        Tonemapping::None,
        DebandDither::Disabled,
        bevy::render::view::NoIndirectDrawing,
        bevy::light::cluster::ClusterConfig::Single,
        projection,
        transform,
        // World through the PIP scene layer (so the shadow-casting map sun stays main-view
        // only) plus the view-centred multiview sky (the main view's sky cube follows the main
        // camera and may show the sky-portal render in main-view screen space).
        RenderLayers::from_layers(&[
            MULTIVIEW_SCENE_LAYER,
            SKY_MULTIVIEW_LAYER,
            pip_slot_layer(slot),
        ]),
    )
}

/// Multiview plugin (commands, window state, cameras, overlay).
pub struct MultiviewPlugin;

impl Plugin for MultiviewPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<MultiviewViews>()
            .add_systems(Startup, register_multiview_system)
            .add_systems(
                Update,
                (handle_mv_commands_system, process_client_list_system)
                    .chain()
                    .after(CmdSystems::Execute),
            )
            .add_systems(
                PostUpdate,
                (
                    sync_multiview_cameras_system
                        .after(crate::bridge::world::sync_live_camera_system)
                        .before(crate::render::occlusion::update_world_view_occlusion_system)
                        .before(TransformSystems::Propagate),
                    sync_pvs_hierarchy_layers_system
                        .after(crate::render::pvs_visibility_system)
                        .before(bevy::camera::visibility::VisibilitySystems::CheckVisibility),
                    tag_secondary_view_layers_system
                        .after(sync_multiview_cameras_system)
                        .after(sync_pvs_hierarchy_layers_system)
                        .before(bevy::camera::visibility::VisibilitySystems::CheckVisibility),
                    hide_viewed_bodies_system
                        .after(tag_secondary_view_layers_system)
                        .before(bevy::camera::visibility::VisibilitySystems::CheckVisibility),
                    sync_secondary_view_sun_system
                        .after(sync_multiview_cameras_system)
                        .after(crate::render::occlusion::unload_world_on_menu_return_system)
                        .before(TransformSystems::Propagate),
                ),
            )
            .add_systems(EguiPrimaryContextPass, render_multiview_overlay_system);
    }
}
