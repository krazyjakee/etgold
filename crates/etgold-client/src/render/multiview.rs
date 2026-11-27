//! Multiview (#106, ET:Legacy `cg_multiview.c`): `mv*` commands, merged-client window
//! bookkeeping, picture-in-picture viewport cameras and their overlays.
//!
//! - The server merges the snapshots of every `mvadd`ed player and lists them in
//!   `ps.powerups[PW_MVCLIENTLIST]`; [`etgold_cgame::MultiviewState`] turns that into windows.
//! - The main window drives the main 3D camera from the merged player's interpolated entity
//!   pose (`CG_mvDraw` for `cg.mvCurrentMainview`), applied after `sync_live_camera_system`.
//! - Every picture-in-picture window renders through its own [`MultiviewCamera`] into an
//!   image target that is composited by egui with the `CG_mvWindowOverlay` text and border.
//!   Single-camera queries elsewhere must exclude [`MultiviewCamera`] (like `SkyPortalCamera`).
//! - Secondary views (#207): PIP cameras render [`MULTIVIEW_SCENE_LAYER`] and the sky portal
//!   camera [`SKY_PORTAL_SCENE_LAYER`], never layer `0`, so the shadow-casting map sun (layer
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
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, EguiTextureHandle, egui};
use etgold_cgame::multiview::{
    MV_PIP_HEIGHT, MV_PIP_WIDTH, MV_WSTATE_FIRE, MvRect, MvWindowPhase, find_client_num, mv_fov_x,
    mv_fov_y, mv_view_origin,
};
use etgold_cgame::shoutcast::class_tag;
use etgold_cgame::{
    CGameRenderEvent, MultiviewState, MvClientInfo, PlayerClass, Team as CgTeam, mv_client_list,
};
use etgold_cvar::{CmdArgs, CvarFlags};
use etgold_net::Snapshot;

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::world::{ET_PLAYER, FirstPersonViewModel, LiveEntity};
use crate::cmd::{
    CmdContext, CmdSystems, CommandRegistry, ForwardToServerCommand, LocalCommandEvent,
};
use crate::render::flares::FlareBillboard;
use crate::render::gamemodels::MiscGameModel;
use crate::render::lighting::{MapEntity, MapSunLight};
use crate::render::overhead::OverheadSpriteBillboard;
use crate::render::sky::{SKY_MULTIVIEW_LAYER, SKY_PORTAL_SCENE_LAYER};
use crate::render::{
    DEFAULT_CAMERA_FAR, DEFAULT_CAMERA_NEAR, SkyPortalCamera, et_angles_to_bevy_quat,
    et_to_bevy_pos,
};
use crate::ui::CvarStore;
use crate::ui::command_map::register_local_command;
use crate::ui::console::ConsolePrintEvent;
use crate::ui::theme::quake_colored_layout_job;
use crate::ui::virtual_screen::{HAnchor, VAnchor, VRect, VirtualScreen};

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
pub const MULTIVIEW_CAMERA_ORDER: isize = -2;

/// Render layer of world content inside the PIP cameras' PVS (#207).
pub const MULTIVIEW_SCENE_LAYER: usize = 24;
/// First private render layer of a PIP camera slot ([`pip_slot_layer`]).
pub const PIP_SLOT_LAYER_BASE: usize = 26;
/// Most PIP windows rendered through a camera at once (further windows show a black frame).
pub const MAX_PIP_CAMERAS: usize = 4;
/// Largest PIP render target (physical pixels).
pub const PIP_MAX_SIZE: UVec2 = UVec2::new(512, 384);
/// PIP cameras rendered per frame (round-robin; 4 PIPs at 144 FPS refresh at 72 Hz each).
pub const PIP_RENDERS_PER_FRAME: usize = 2;
/// Seconds a new window size must stay stable before PIP targets are resized.
pub const PIP_RESIZE_DEBOUNCE_SECS: f64 = 0.25;

/// Unshadowed mirror of the map sun lighting the secondary-view layers (#207).
#[derive(Component, Debug, Clone, Copy)]
pub struct SecondaryViewSunLight;

/// Server-side multiview commands forwarded verbatim (`G_smvAdd*_cmd`, `G_smvDisable_cmd`).
pub const MV_SERVER_COMMANDS: &[(&str, &str)] = &[
    ("mvadd", "Adds a player to multiview: mvadd <client>"),
    ("mvall", "Adds every player of both teams to multiview."),
    ("mvallies", "Adds every Allied player to multiview."),
    ("mvaxis", "Adds every Axis player to multiview."),
    ("mvnone", "Removes every multiview view."),
];

/// Client-side multiview commands (`cg_multiview.c`).
pub const MV_LOCAL_COMMANDS: &[(&str, &str)] = &[
    ("mvactivate", "Toggles multiview mode (mvall / mvnone)."),
    ("mvnew", "Adds a player view: mvnew <client number or name>"),
    (
        "mvdel",
        "Removes a player view: mvdel [client number or name] (default: selected)",
    ),
    ("mvhide", "Closes the selected multiview window."),
    (
        "mvshow",
        "Opens a window for the next merged player without one.",
    ),
    (
        "mvswap",
        "Swaps the selected multiview window with the main view.",
    ),
    (
        "mvtoggle",
        "Shows the next hidden view or hides the selected window.",
    ),
    ("mvselect", "Selects the next multiview window."),
];

/// `(name, default)` multiview cvars. `cg_mvAutoWindows` (ETGold): PIP windows opened
/// automatically for newly merged players (`0` = ET:Legacy, main view only).
pub const MV_CVARS: &[(&str, &str)] = &[("cg_mvAutoWindows", "4")];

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
pub struct MvPose {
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
/// ([`MULTIVIEW_SCENE_LAYER`]), never the 3D skybox portal camera ([`SKY_PORTAL_SCENE_LAYER`],
/// #357).
#[must_use]
pub fn dynamic_scene_layers() -> RenderLayers {
    RenderLayers::from_layers(&[0, MULTIVIEW_SCENE_LAYER])
}

/// Render layers of a player body mesh while multiview shows that player: hidden from the main
/// view when it is the main window's player, and from its own PIP slot `own_pip`.
#[must_use]
pub fn viewed_body_layers(main_view: bool, own_pip: Option<usize>) -> RenderLayers {
    let mut layers = dynamic_scene_layers();
    if main_view {
        layers = layers.without(0);
    }
    if let Some(own) = own_pip {
        layers = layers.without(MULTIVIEW_SCENE_LAYER);
        for slot in (0..MAX_PIP_CAMERAS).filter(|&s| s != own) {
            layers = layers.with(pip_slot_layer(slot));
        }
    }
    layers
}

/// Physical pixel size of a full-size PIP for a `width x height` (logical) window.
#[must_use]
pub fn pip_pixel_size(width: f32, height: f32, scale_factor: f32) -> UVec2 {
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
pub fn pip_round_robin_active(frame: u64, count: usize, budget: usize, index: usize) -> bool {
    if count == 0 || index >= count {
        return false;
    }
    let budget = budget.clamp(1, count);
    let start = ((frame % count as u64) as usize * budget) % count;
    (index + count - start) % count < budget
}

/// Screen rectangle (egui points, relative to the content origin) of a window rect: PIPs keep
/// their distance to the left / bottom edge, the main view fills the screen.
#[must_use]
pub fn window_screen_rect(vs: &VirtualScreen, rect: MvRect, main: bool) -> egui::Rect {
    if main {
        return egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(vs.width, vs.height));
    }
    let r = vs.to_screen(
        VRect::new(rect.x, rect.y, rect.w, rect.h),
        HAnchor::Left,
        VAnchor::Bottom,
    );
    egui::Rect::from_min_size(egui::pos2(r.x, r.y), egui::vec2(r.w, r.h))
}

fn now_ms(time: &Time<Real>) -> i64 {
    (time.elapsed_secs_f64() * 1000.0) as i64
}

fn cmd_mv_server(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    if ctx.connected {
        ctx.forwarded.push(args.raw().trim().to_owned());
    } else {
        ctx.print(format!("Unknown command \"{}\"", args.argv(0)));
    }
}

fn register_multiview_system(
    registry: Option<ResMut<CommandRegistry>>,
    cvars: Option<ResMut<CvarStore>>,
) {
    if let Some(mut reg) = registry {
        for (name, desc) in MV_SERVER_COMMANDS {
            reg.remove(name);
            reg.add(name, desc, cmd_mv_server);
        }
        for (name, desc) in MV_LOCAL_COMMANDS {
            register_local_command(&mut reg, name, desc);
        }
    }
    if let Some(mut cvars) = cvars {
        for &(name, default) in MV_CVARS {
            let _ = cvars.0.register(name, default, CvarFlags::ARCHIVE);
        }
    }
}

/// Result of a client-side `mv*` command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MvCommandResult {
    /// Reliable command for the server.
    Send(String),
    /// Console message.
    Print(String),
    /// Handled locally (or nothing to do).
    Done,
}

/// Runs a client-side `mv*` command against the window state (`CG_mv*_f`).
pub fn run_mv_command(
    mv: &mut MultiviewState,
    session: &ClientGameSession,
    args: &CmdArgs,
    now_ms: i64,
) -> MvCommandResult {
    let state = &session.cgame.state;
    if !state.cast.mv_allowed {
        return MvCommandResult::Print("Info: Multiview is disabled by server.".to_owned());
    }
    let name = args.argv(0).to_ascii_lowercase();
    let send = |text: Option<String>| text.map_or(MvCommandResult::Done, MvCommandResult::Send);
    match name.as_str() {
        "mvactivate" => MvCommandResult::Send(mv.toggle_all_command().to_owned()),
        "mvnew" => {
            if args.argc() < 2 {
                return MvCommandResult::Done;
            }
            send(find_client_num(&state.players, &args.args()).and_then(|p| mv.add_command(p)))
        }
        "mvdel" => {
            let pid = if args.argc() > 1 {
                match find_client_num(&state.players, &args.args()) {
                    Some(p) => Some(p),
                    None => return MvCommandResult::Done,
                }
            } else {
                None
            };
            send(mv.del_command(pid))
        }
        "mvhide" => {
            mv.hide_active(now_ms);
            MvCommandResult::Done
        }
        "mvshow" => {
            mv.show_next(now_ms);
            MvCommandResult::Done
        }
        "mvtoggle" => {
            mv.toggle(now_ms);
            MvCommandResult::Done
        }
        "mvswap" => {
            mv.swap();
            MvCommandResult::Done
        }
        "mvselect" => {
            mv.select_next();
            MvCommandResult::Done
        }
        _ => MvCommandResult::Done,
    }
}

fn handle_mv_commands_system(
    mut reader: MessageReader<LocalCommandEvent>,
    session: Res<ClientGameSession>,
    time: Res<Time<Real>>,
    mut views: ResMut<MultiviewViews>,
    mut forward: MessageWriter<ForwardToServerCommand>,
    mut console: MessageWriter<ConsolePrintEvent>,
) {
    let now = now_ms(&time);
    for ev in reader.read() {
        if !MV_LOCAL_COMMANDS
            .iter()
            .any(|(n, _)| n.eq_ignore_ascii_case(&ev.name()))
        {
            continue;
        }
        match run_mv_command(&mut views.state, &session, &ev.0, now) {
            MvCommandResult::Send(text) => {
                if session.is_connected() {
                    forward.write(ForwardToServerCommand(text));
                }
            }
            MvCommandResult::Print(text) => {
                console.write(ConsolePrintEvent(text));
            }
            MvCommandResult::Done => {}
        }
    }
}

/// `CG_mvProcessClientList` once per frame from the latest snapshot.
fn process_client_list_system(
    frame: Res<LiveFrame>,
    session: Res<ClientGameSession>,
    cvars: Res<CvarStore>,
    time: Res<Time<Real>>,
    mut views: ResMut<MultiviewViews>,
    mut cached_auto: Local<(Option<u64>, usize)>,
) {
    let snap = session.cgame.interpolator.snap();
    let Some(snap) = snap.filter(|_| frame.active && session.is_connected()) else {
        if views.state.is_active() || views.state.client_list != 0 {
            views.state = MultiviewState::default();
        }
        return;
    };
    let list = mv_client_list(&snap.player_state);
    if list == 0 && !views.state.is_active() && views.state.client_list == 0 {
        return;
    }
    let cvar_gen = cvars.0.generation();
    if cached_auto.0 != Some(cvar_gen) {
        cached_auto.1 = cvars.0.get_i32("cg_mvAutoWindows").unwrap_or(4).max(0) as usize;
        cached_auto.0 = Some(cvar_gen);
    }
    let now = now_ms(&time);
    let state = &mut views.state;
    state.process_client_list(list, now, cached_auto.1);
    state.tick(now);
}

/// Interpolated pose of merged player `pid` from this frame's entity sync events.
#[must_use]
pub fn player_pose(
    frame: &LiveFrame,
    snap: Option<&Snapshot>,
    pid: i32,
    cg_fov: f32,
    binoc_zoom: f32,
) -> Option<MvPose> {
    let mut index = MvPoseIndex::default();
    index.rebuild(frame, snap);
    index.pose(snap, pid, cg_fov, binoc_zoom)
}

/// Per-frame index of merged players' entity sync poses and `eFlags`, built once per frame
/// instead of scanning the render events / snapshot entities for every PIP (#207).
#[derive(Debug, Default)]
pub struct MvPoseIndex {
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

    /// Pose of merged player `pid` (see [`player_pose`]).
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
pub(crate) struct MultiviewScratch {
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
            commands.entity(t.camera).despawn();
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
        // Small SDR PIPs skip the tonemapping LUT and debanding passes (#207).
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

/// Mirrors per-view PVS [`RenderLayers`] from [`MiscGameModel`] and [`LiveEntity`] roots onto
/// their descendant renderables (`Mesh3d`, `SpotLight`, `PointLight`), excluding main-view-only
/// [`FlareBillboard`] / [`OverheadSpriteBillboard`] entities (#357).
///
/// Runs after [`crate::render::pvs_visibility_system`] and before
/// [`tag_secondary_view_layers_system`] / [`hide_viewed_bodies_system`]:
/// - Static [`MiscGameModel`] hierarchies keep `SKY_PORTAL_SCENE_LAYER` when inside a 3D skybox
///   portal room and get exact per-view PVS culling between the main view and PIPs.
/// - Dynamic [`LiveEntity`] hierarchies strip `SKY_PORTAL_SCENE_LAYER` so players and gameplay
///   entities are never exposed to `SkyPortalCamera`, while still respecting per-view PVS.
#[allow(clippy::type_complexity)]
fn sync_pvs_hierarchy_layers_system(
    mut commands: Commands,
    mut queries: ParamSet<(
        Query<
            (Entity, &RenderLayers, Has<LiveEntity>),
            (
                Or<(With<MiscGameModel>, With<LiveEntity>)>,
                Or<(Changed<RenderLayers>, Changed<Children>)>,
            ),
        >,
        Query<
            (Entity, &RenderLayers, Has<LiveEntity>),
            Or<(With<MiscGameModel>, With<LiveEntity>)>,
        >,
        Query<
            Option<&mut RenderLayers>,
            (
                Or<(With<Mesh3d>, With<SpotLight>, With<PointLight>)>,
                Without<FlareBillboard>,
                Without<OverheadSpriteBillboard>,
            ),
        >,
    )>,
    new_renderables: Query<
        Entity,
        (
            Or<(Added<Mesh3d>, Added<SpotLight>, Added<PointLight>)>,
            Without<FlareBillboard>,
            Without<OverheadSpriteBillboard>,
        ),
    >,
    children: Query<&Children>,
    parents: Query<&ChildOf>,
    mut root_layers_buf: Local<Vec<(Entity, RenderLayers)>>,
    mut targets: Local<Vec<(Entity, RenderLayers)>>,
) {
    root_layers_buf.clear();
    targets.clear();

    for (root, layers, is_live) in &queries.p0() {
        let child_layers = if is_live {
            layers.clone().without(SKY_PORTAL_SCENE_LAYER)
        } else {
            layers.clone()
        };
        root_layers_buf.push((root, child_layers));
    }

    for (root, child_layers) in root_layers_buf.iter() {
        for entity in children.iter_descendants(*root) {
            targets.push((entity, child_layers.clone()));
        }
    }

    // Catch newly spawned descendants added deeper in an existing tree (e.g., third-person
    // held weapon meshes attached under `CharacterRig::weapon_slot`).
    if !new_renderables.is_empty() {
        let all_roots = queries.p1();
        for entity in &new_renderables {
            for ancestor in parents.iter_ancestors(entity) {
                if let Ok((_, layers, is_live)) = all_roots.get(ancestor) {
                    let child_layers = if is_live {
                        layers.clone().without(SKY_PORTAL_SCENE_LAYER)
                    } else {
                        layers.clone()
                    };
                    targets.push((entity, child_layers));
                    break;
                }
            }
        }
    }

    if targets.is_empty() {
        return;
    }

    let mut renderables = queries.p2();
    for (entity, child_layers) in targets.drain(..) {
        if let Ok(existing) = renderables.get_mut(entity) {
            match existing {
                Some(mut layers) => {
                    layers.set_if_neq(child_layers);
                }
                None => {
                    commands.entity(entity).try_insert(child_layers);
                }
            }
        }
    }
}

/// Hides each multiview window's own player body from that window (`CG_mvDraw` sets
/// `cg.snap->ps.clientNum` to the window's client, whose model is then `RF_THIRD_PERSON`):
/// the main window's player leaves layer `0`, a PIP's player its PIP slot. Bodies no longer
/// viewed return to their root's PVS layers (or [`dynamic_scene_layers`]), never exposing
/// player bodies to `SkyPortalCamera` (#357).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn hide_viewed_bodies_system(
    mut commands: Commands,
    views: Res<MultiviewViews>,
    roots: Query<(Entity, &LiveEntity, Option<&RenderLayers>)>,
    children: Query<&Children>,
    meshes: Query<Option<&RenderLayers>, With<Mesh3d>>,
    changed_entities: Query<
        (),
        Or<(
            Added<Mesh3d>,
            Added<LiveEntity>,
            (With<LiveEntity>, Changed<RenderLayers>),
            (With<LiveEntity>, Changed<Children>),
        )>,
    >,
    mut hidden: Local<HashMap<Entity, (Entity, RenderLayers)>>,
    mut wanted: Local<HashMap<Entity, (Entity, RenderLayers)>>,
) {
    let main = views.state.main_pid().filter(|_| views.state.is_active());
    let active = main.is_some() || !views.targets.is_empty();
    if !active && hidden.is_empty() {
        return;
    }
    if active && !views.is_changed() && changed_entities.is_empty() {
        return;
    }
    wanted.clear();
    let pip_slot = |pid: i32| views.targets.get(&pid).map(|t| t.slot);
    if active {
        for (root, live, root_layers) in &roots {
            let pid = live.entity_num;
            let own_pip = pip_slot(pid);
            if main != Some(pid) && own_pip.is_none() {
                continue;
            }
            let mut layers = viewed_body_layers(main == Some(pid), own_pip);
            if let Some(pvs_layers) = root_layers {
                if !pvs_layers.intersects(&RenderLayers::layer(0)) {
                    layers = layers.without(0);
                }
                if !pvs_layers.intersects(&RenderLayers::layer(MULTIVIEW_SCENE_LAYER)) {
                    layers = layers.without(MULTIVIEW_SCENE_LAYER);
                    for slot in 0..MAX_PIP_CAMERAS {
                        layers = layers.without(pip_slot_layer(slot));
                    }
                }
            }
            for entity in std::iter::once(root).chain(children.iter_descendants(root)) {
                if meshes.contains(entity) {
                    wanted.insert(entity, (root, layers.clone()));
                }
            }
        }
    }
    for (&entity, (_, layers)) in wanted.iter() {
        if meshes.get(entity).ok().flatten() != Some(layers) {
            commands.entity(entity).try_insert(layers.clone());
        }
    }
    // Restore bodies no longer viewed (still carrying the layers written here).
    for (&entity, (root, layers)) in hidden.iter() {
        if !wanted.contains_key(&entity) && meshes.get(entity).ok().flatten() == Some(layers) {
            let restored = roots
                .get(*root)
                .ok()
                .and_then(|(_, _, rl)| rl)
                .map_or_else(dynamic_scene_layers, |rl| {
                    rl.clone().without(SKY_PORTAL_SCENE_LAYER)
                });
            commands.entity(entity).try_insert(restored);
        }
    }
    std::mem::swap(&mut *hidden, &mut *wanted);
}

/// Gives untagged dynamic renderables the multiview scene layer while a world-space PIP camera
/// exists, so PIP views (which never render layer `0`) still see dynamic entities, lights and
/// particles (#207). Sky-portal cameras only render skybox-room geometry via PVS and isolated UI
/// preview cameras (`!cam.is_world_pip()`) never trigger world layer tagging.
#[allow(clippy::type_complexity)]
fn tag_secondary_view_layers_system(
    mut commands: Commands,
    pip_cameras: Query<&MultiviewCamera>,
    untagged: Query<
        Entity,
        (
            Without<RenderLayers>,
            Without<Camera>,
            Without<DirectionalLight>,
            Or<(
                With<Mesh3d>,
                With<PointLight>,
                With<SpotLight>,
                With<bevy_hanabi::ParticleEffect>,
            )>,
        ),
    >,
) {
    if !pip_cameras.iter().any(|c| c.is_world_pip()) {
        return;
    }
    let layers = dynamic_scene_layers();
    for entity in &untagged {
        commands.entity(entity).try_insert(layers.clone());
    }
}

/// Keeps an unshadowed copy of the map sun on the secondary-view layers while a world-space
/// secondary camera (`SkyPortalCamera` or world PIP [`MultiviewCamera`]) exists: they render
/// without the main view's CSM cascades but with the same sun direction, colour and illuminance
/// (#207).
#[allow(clippy::type_complexity)]
fn sync_secondary_view_sun_system(
    mut commands: Commands,
    sky_portals: Query<(), With<SkyPortalCamera>>,
    pip_cameras: Query<&MultiviewCamera>,
    suns: Query<
        (&DirectionalLight, &Transform),
        (With<MapSunLight>, Without<SecondaryViewSunLight>),
    >,
    mut mirrors: Query<
        (Entity, &mut DirectionalLight, &mut Transform),
        (With<SecondaryViewSunLight>, Without<MapSunLight>),
    >,
) {
    let has_secondary = !sky_portals.is_empty() || pip_cameras.iter().any(|c| c.is_world_pip());
    let sun = suns.iter().next().filter(|_| has_secondary);
    let Some((sun_light, sun_transform)) = sun else {
        for (entity, ..) in &mirrors {
            commands.entity(entity).despawn();
        }
        return;
    };
    let mirrored = DirectionalLight {
        shadow_maps_enabled: false,
        ..*sun_light
    };
    let mut existing = mirrors.iter_mut();
    if let Some((_, mut light, mut transform)) = existing.next() {
        if light.color != mirrored.color
            || light.illuminance != mirrored.illuminance
            || light.affects_lightmapped_mesh_diffuse != mirrored.affects_lightmapped_mesh_diffuse
            || light.shadow_maps_enabled
        {
            *light = mirrored;
        }
        if *transform != *sun_transform {
            *transform = *sun_transform;
        }
        for (extra, ..) in existing {
            commands.entity(extra).despawn();
        }
        return;
    }
    commands.spawn((
        Name::new("SecondaryViewSunLight"),
        SecondaryViewSunLight,
        MapEntity,
        mirrored,
        *sun_transform,
        RenderLayers::from_layers(&[SKY_PORTAL_SCENE_LAYER, MULTIVIEW_SCENE_LAYER]),
    ));
}

fn class_border(class: PlayerClass) -> egui::Color32 {
    match class {
        PlayerClass::Soldier => egui::Color32::from_rgb(128, 0, 0),
        PlayerClass::Medic => egui::Color32::from_rgb(128, 128, 128),
        PlayerClass::Engineer => egui::Color32::from_rgb(0, 0, 128),
        PlayerClass::FieldOps => egui::Color32::from_rgb(0, 128, 0),
        PlayerClass::CovertOps => egui::Color32::from_rgb(128, 128, 0),
    }
}

/// Selected-window border pulse (`CG_mvWindowOverlay`): `0.5..=1.5` over ~2 s.
#[must_use]
pub fn border_pulse(ms: i64) -> f32 {
    let mut t = (ms & 0x07FF) as f32;
    if t > 1024.0 {
        t = 2047.0 - t;
    }
    t / 1137.38 + 0.5
}

fn pulse_color(base: egui::Color32, scale: f32) -> egui::Color32 {
    let f = |c: u8| {
        let c = f32::from(c) / 255.0;
        let v = if scale <= 1.0 {
            c * scale
        } else {
            (c + scale - 1.0).min(1.0)
        };
        (v * 255.0) as u8
    };
    egui::Color32::from_rgb(f(base.r()), f(base.g()), f(base.b()))
}

/// Text lines of a PIP overlay: `(bottom-left name, class, health, ammo, extra lines)`.
#[must_use]
pub fn window_overlay_lines(
    info: &MvClientInfo,
    class: PlayerClass,
    blink: bool,
) -> (String, String, Vec<String>) {
    let health = if info.health > 0 {
        format!("^7{}", info.health)
    } else if blink {
        "^7*^10".to_owned()
    } else {
        "^1*^70".to_owned()
    };
    let left = format!("{} {health}", class_tag(class));
    let ammo = format!("{}^1/^7{}", info.ammoclip, info.ammo);
    let mut extra = Vec::new();
    if info.sprint_time >= 0 {
        extra.push(format!("^2S^7{}%", info.sprint_time));
    }
    if info.charge_time >= 0 {
        extra.push(format!("^1C^7{}%", info.charge_time));
    }
    if info.hint_time >= 0 {
        extra.push(format!("^3W:^7{}%", info.hint_time));
    }
    (left, ammo, extra)
}

/// Draws PIP images with their overlays and the merged-client list (`CG_mvOverlayDisplay`).
fn render_multiview_overlay_system(
    mut contexts: EguiContexts,
    frame: Res<LiveFrame>,
    session: Res<ClientGameSession>,
    time: Res<Time<Real>>,
    mut views: ResMut<MultiviewViews>,
) {
    if !frame.active || !views.state.is_active() {
        return;
    }
    for t in views.targets.values_mut() {
        if t.texture.is_none() {
            // Weak: removing the image asset also frees the egui texture slot.
            t.texture = Some(contexts.add_image(EguiTextureHandle::Weak(t.image.id())));
        }
    }
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let now = now_ms(&time);
    let content = ctx.content_rect();
    let vs = VirtualScreen::new(content.width(), content.height(), 1.0);
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Background,
        egui::Id::new("etgold_multiview"),
    ));
    let state = &session.cgame.state;
    let ps = session.cgame.interpolator.snap().map(|s| &s.player_state);
    let font = egui::FontId::proportional(vs.px(9.0).max(8.0));
    let blink = now % 500 > 250;
    let text = |pos: egui::Pos2, align: egui::Align2, s: &str| {
        let galley = ctx.fonts_mut(|f| {
            f.layout_job(quake_colored_layout_job(
                s,
                font.clone(),
                egui::Color32::WHITE,
            ))
        });
        let rect = align.anchor_size(pos, galley.size());
        painter.galley(rect.min, galley, egui::Color32::WHITE);
    };

    for w in views.state.layout(now, vs.virtual_width) {
        if w.main || w.rect.w < 1.0 {
            continue;
        }
        let rect = window_screen_rect(&vs, w.rect, false).translate(content.min.to_vec2());
        if let Some(tex) = views.targets.get(&w.pid).and_then(|t| t.texture) {
            painter.image(
                tex,
                rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        } else {
            painter.rect_filled(rect, 0.0, egui::Color32::BLACK);
        }
        let player = state.players.get(&w.pid);
        let class = player.map_or(PlayerClass::Soldier, |p| p.class);
        let border = class_border(class);
        let border = if w.active && w.phase == MvWindowPhase::Open {
            pulse_color(border, border_pulse(now))
        } else {
            border
        };
        painter.rect_stroke(
            rect.expand(1.0),
            0.0,
            egui::Stroke::new(2.0, border),
            egui::StrokeKind::Outside,
        );
        if w.scale < 0.99 {
            continue;
        }
        let info = ps
            .and_then(|ps| MvClientInfo::decode(ps, w.pid))
            .unwrap_or_default();
        let (left, ammo, extra) = window_overlay_lines(&info, class, blink);
        let line = font.size * 1.1;
        let name = player.map_or_else(|| format!("#{}", w.pid), |p| p.name.clone());
        text(
            rect.left_bottom() + egui::vec2(2.0, -line * 2.0),
            egui::Align2::LEFT_BOTTOM,
            &name,
        );
        text(
            rect.left_bottom() + egui::vec2(2.0, -1.0),
            egui::Align2::LEFT_BOTTOM,
            &left,
        );
        let ammo_color = match info.weapon_state {
            MV_WSTATE_FIRE => "^1",
            1 | 3 => "^3",
            _ => "",
        };
        text(
            rect.right_bottom() + egui::vec2(-2.0, -1.0),
            egui::Align2::RIGHT_BOTTOM,
            &format!("{ammo_color}{ammo}"),
        );
        for (i, l) in extra.iter().enumerate() {
            text(
                rect.right_bottom() + egui::vec2(-2.0, -line * (i as f32 + 2.0)),
                egui::Align2::RIGHT_BOTTOM,
                l,
            );
        }
    }

    // CG_mvOverlayDisplay: merged clients per team, `*` marks the main view.
    let right = content.min.x + vs.px(vs.virtual_width - 6.0);
    let top = content.min.y + vs.px(8.0);
    let col = vs.px(32.0);
    let row = font.size * 1.6;
    for (ti, team) in [CgTeam::Axis, CgTeam::Allies].into_iter().enumerate() {
        let x = right - col * (1 - ti) as f32;
        let mut y = top + row;
        for pid in views.state.merged_clients() {
            let Some(p) = state.players.get(&pid).filter(|p| p.team == team) else {
                continue;
            };
            let windowed = views.state.window(pid).is_some();
            let main = views.state.main_pid() == Some(pid);
            let tag = class_tag(p.class);
            let label = format!(
                "{}{}{pid:2}",
                if windowed { &tag[..2] } else { "^9" },
                if main { "*" } else { "" }
            );
            text(egui::pos2(x, y), egui::Align2::RIGHT_TOP, &label);
            y += row;
        }
    }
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
                        .before(TransformSystems::Propagate),
                ),
            )
            .add_systems(EguiPrimaryContextPass, render_multiview_overlay_system);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pip_size_follows_the_virtual_scale() {
        // 1280x960 logical at scale 1 -> 2x virtual -> 256x192.
        assert_eq!(pip_pixel_size(1280.0, 960.0, 1.0), UVec2::new(256, 192));
        // Widescreen height-bound: 1920x1080 -> 2.25x.
        assert_eq!(pip_pixel_size(1920.0, 1080.0, 1.0), UVec2::new(288, 216));
        // HiDPI doubles the physical pixels.
        assert_eq!(pip_pixel_size(640.0, 480.0, 2.0), UVec2::new(256, 192));
    }

    #[test]
    fn pip_size_is_capped_and_round_robin_spreads_renders() {
        // A 4K HiDPI window would ask for 1152x864; PIPs stay within 512x384.
        assert_eq!(pip_pixel_size(1920.0, 1080.0, 2.0), PIP_MAX_SIZE);
        // 4 PIPs, 2 per frame: every PIP renders every other frame, two at a time.
        for frame in 0..8_u64 {
            let active: Vec<usize> = (0..4)
                .filter(|&i| pip_round_robin_active(frame, 4, PIP_RENDERS_PER_FRAME, i))
                .collect();
            assert_eq!(active.len(), 2, "frame {frame}");
        }
        let renders: usize = (0..4_u64)
            .map(|frame| usize::from(pip_round_robin_active(frame, 4, 2, 3)))
            .sum();
        assert_eq!(renders, 2);
        // Fewer PIPs than the budget all render; nothing renders without PIPs.
        assert!((0..1).all(|i| pip_round_robin_active(7, 1, 2, i)));
        assert!(!pip_round_robin_active(0, 0, 2, 0));
    }

    #[test]
    fn secondary_cameras_get_no_shadowed_sun_and_untonemapped_pips() {
        let mut app = App::new();
        app.add_systems(
            Update,
            (
                tag_secondary_view_layers_system,
                sync_secondary_view_sun_system,
            )
                .chain(),
        );
        let sun = app
            .world_mut()
            .spawn((
                MapSunLight {
                    base_illuminance: 1000.0,
                },
                DirectionalLight {
                    illuminance: 1000.0,
                    shadow_maps_enabled: true,
                    ..default()
                },
                Transform::from_xyz(0.0, 100.0, 0.0),
            ))
            .id();
        let mesh = app.world_mut().spawn(Mesh3d::default()).id();
        let main_only = app
            .world_mut()
            .spawn((Mesh3d::default(), RenderLayers::layer(0)))
            .id();
        // No secondary camera: nothing is tagged or mirrored.
        app.update();
        assert!(app.world().get::<RenderLayers>(mesh).is_none());

        let pip = app
            .world_mut()
            .spawn(pip_camera_bundle(
                1,
                2,
                Handle::default(),
                Transform::default(),
                perspective(90.0, 4.0 / 3.0),
                true,
            ))
            .id();
        app.update();
        app.update();
        assert_eq!(
            app.world().get::<Tonemapping>(pip),
            Some(&Tonemapping::None)
        );
        assert_eq!(
            app.world().get::<DebandDither>(pip),
            Some(&DebandDither::Disabled)
        );
        let pip_layers = app.world().get::<RenderLayers>(pip).expect("pip layers");
        assert!(!pip_layers.intersects(&RenderLayers::layer(0)));
        // Each PIP has a private slot layer (for hiding its own player's body).
        assert!(pip_layers.intersects(&RenderLayers::layer(pip_slot_layer(2))));
        assert!(!pip_layers.intersects(&RenderLayers::layer(pip_slot_layer(1))));
        // PIPs draw their own view-centred sky, never the main view's (portal) sky.
        assert!(pip_layers.intersects(&RenderLayers::layer(SKY_MULTIVIEW_LAYER)));
        assert!(!pip_layers.intersects(&RenderLayers::layer(crate::render::sky::SKY_MAIN_LAYER)));
        assert_eq!(
            app.world().get::<RenderLayers>(mesh),
            Some(&dynamic_scene_layers())
        );
        // Main-view-only meshes (viewmodels, flares, overhead sprites) keep layer 0 only (#357).
        assert_eq!(
            app.world().get::<RenderLayers>(main_only),
            Some(&RenderLayers::layer(0))
        );
        // The shadow-casting sun stays on layer 0 (main view only).
        assert!(app.world().get::<RenderLayers>(sun).is_none());
        let mut mirrors = app
            .world_mut()
            .query_filtered::<(&DirectionalLight, &RenderLayers), With<SecondaryViewSunLight>>();
        let mirrors: Vec<_> = mirrors.iter(app.world()).collect();
        assert_eq!(mirrors.len(), 1);
        let (light, layers) = mirrors[0];
        assert!(!light.shadow_maps_enabled);
        assert_eq!(light.illuminance, 1000.0);
        assert!(!layers.intersects(&RenderLayers::layer(0)));
        assert!(layers.intersects(&RenderLayers::layer(MULTIVIEW_SCENE_LAYER)));
        assert!(layers.intersects(&RenderLayers::layer(SKY_PORTAL_SCENE_LAYER)));
    }

    #[test]
    fn pip_rects_stick_to_the_bottom_left() {
        let vs = VirtualScreen::new(1280.0, 960.0, 1.0);
        let r = window_screen_rect(&vs, etgold_cgame::multiview::pip_rect(0), false);
        assert_eq!(
            r,
            egui::Rect::from_min_size(egui::pos2(8.0, 600.0), egui::vec2(256.0, 192.0))
        );
        // Taller canvas: the PIP keeps its distance to the bottom edge.
        let tall = VirtualScreen::new(1280.0, 1200.0, 1.0);
        let r = window_screen_rect(&tall, etgold_cgame::multiview::pip_rect(0), false);
        assert_eq!(r.max.y, 1200.0 - 2.0 * (480.0 - 396.0));
        let main = window_screen_rect(&vs, etgold_cgame::multiview::main_rect(640.0), true);
        assert_eq!(main.size(), egui::vec2(1280.0, 960.0));
    }

    #[test]
    fn overlay_lines_and_pulse() {
        let info = MvClientInfo {
            health: 80,
            ammo: 90,
            ammoclip: 30,
            sprint_time: 50,
            charge_time: -1,
            hint_time: 20,
            ..MvClientInfo::default()
        };
        let (left, ammo, extra) = window_overlay_lines(&info, PlayerClass::Engineer, false);
        assert_eq!(left, "^5E ^780");
        assert_eq!(ammo, "30^1/^790");
        assert_eq!(extra, ["^2S^750%", "^3W:^720%"]);
        let dead = MvClientInfo::default();
        assert_eq!(
            window_overlay_lines(&dead, PlayerClass::Medic, true).0,
            "^7M ^7*^10"
        );
        assert!((border_pulse(0) - 0.5).abs() < 1e-6);
        assert!(border_pulse(1024) > 1.3);
        assert!((border_pulse(2047) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn server_commands_are_registered_for_forwarding() {
        let names: Vec<&str> = MV_SERVER_COMMANDS.iter().map(|(n, _)| *n).collect();
        assert_eq!(names, ["mvadd", "mvall", "mvallies", "mvaxis", "mvnone"]);
        let local: Vec<&str> = MV_LOCAL_COMMANDS.iter().map(|(n, _)| *n).collect();
        for n in [
            "mvactivate",
            "mvnew",
            "mvdel",
            "mvhide",
            "mvshow",
            "mvswap",
            "mvtoggle",
        ] {
            assert!(local.contains(&n), "{n}");
        }
    }

    #[test]
    fn viewed_bodies_leave_their_own_window_only() {
        let main = viewed_body_layers(true, None);
        assert!(!main.intersects(&RenderLayers::layer(0)));
        assert!(main.intersects(&RenderLayers::layer(MULTIVIEW_SCENE_LAYER)));
        assert!(!main.intersects(&RenderLayers::layer(SKY_PORTAL_SCENE_LAYER)));
        let pip1 = viewed_body_layers(false, Some(1));
        assert!(pip1.intersects(&RenderLayers::layer(0)));
        assert!(!pip1.intersects(&RenderLayers::layer(MULTIVIEW_SCENE_LAYER)));
        assert!(!pip1.intersects(&RenderLayers::layer(SKY_PORTAL_SCENE_LAYER)));
        assert!(!pip1.intersects(&RenderLayers::layer(pip_slot_layer(1))));
        for other in [0, 2, 3] {
            assert!(pip1.intersects(&RenderLayers::layer(pip_slot_layer(other))));
        }
        assert_eq!(viewed_body_layers(false, None), dynamic_scene_layers());
        assert!(
            !viewed_body_layers(false, None)
                .intersects(&RenderLayers::layer(SKY_PORTAL_SCENE_LAYER))
        );
        // Slot layers stay clear of the sky / UI layers.
        assert!(
            pip_slot_layer(MAX_PIP_CAMERAS - 1) < crate::render::occlusion::UI_CAMERA_RENDER_LAYER
        );
        assert!(pip_slot_layer(0) > crate::render::sky::SKY_MULTIVIEW_LAYER);
    }

    #[test]
    fn multiview_hides_the_main_players_body_from_the_main_view_and_restores_it() {
        let mut app = App::new();
        app.init_resource::<MultiviewViews>()
            .add_systems(Update, hide_viewed_bodies_system);
        let root = app
            .world_mut()
            .spawn((LiveEntity { entity_num: 3 }, Transform::default()))
            .id();
        let body = app
            .world_mut()
            .spawn((Mesh3d(Handle::default()), ChildOf(root)))
            .id();
        let other = app
            .world_mut()
            .spawn((LiveEntity { entity_num: 4 }, Mesh3d(Handle::default())))
            .id();
        let now = 0;
        {
            let mut views = app.world_mut().resource_mut::<MultiviewViews>();
            views.state.process_client_list(1 << 3, now, 0);
            views.state.tick(now + 10_000);
        }
        assert_eq!(
            app.world().resource::<MultiviewViews>().state.main_pid(),
            Some(3)
        );
        app.update();
        let layers = |app: &App, e: Entity| app.world().get::<RenderLayers>(e).cloned();
        assert_eq!(layers(&app, body), Some(viewed_body_layers(true, None)));
        assert_eq!(layers(&app, other), None);

        app.world_mut().resource_mut::<MultiviewViews>().state = MultiviewState::default();
        app.update();
        assert_eq!(layers(&app, body), Some(dynamic_scene_layers()));
    }

    #[test]
    fn pvs_hierarchy_layers_propagate_per_view_culling_and_exclude_sky_portal_and_flares() {
        use crate::render::flares::{FlareFade, FlareKind, FlareSource};

        let mut app = App::new();
        app.add_systems(Update, sync_pvs_hierarchy_layers_system);

        // Skybox-room `MiscGameModel` keeps `SKY_PORTAL_SCENE_LAYER` on its child meshes.
        let sky_prop_root = app
            .world_mut()
            .spawn((
                MiscGameModel {
                    model: "models/sky_tower.md3".to_owned(),
                },
                RenderLayers::layer(SKY_PORTAL_SCENE_LAYER),
            ))
            .id();
        let sky_prop_mesh = app
            .world_mut()
            .spawn((
                Mesh3d(Handle::default()),
                RenderLayers::layer(0),
                ChildOf(sky_prop_root),
            ))
            .id();

        // Main-only `MiscGameModel` does not render in PIPs.
        let main_prop_root = app
            .world_mut()
            .spawn((
                MiscGameModel {
                    model: "models/crate.md3".to_owned(),
                },
                RenderLayers::layer(0),
            ))
            .id();
        let main_prop_mesh = app
            .world_mut()
            .spawn((
                Mesh3d(Handle::default()),
                RenderLayers::layer(0),
                ChildOf(main_prop_root),
            ))
            .id();

        // `LiveEntity` strips `SKY_PORTAL_SCENE_LAYER` and leaves `FlareBillboard` on layer 0.
        let live_root = app
            .world_mut()
            .spawn((
                LiveEntity { entity_num: 10 },
                RenderLayers::from_layers(&[SKY_PORTAL_SCENE_LAYER, MULTIVIEW_SCENE_LAYER]),
            ))
            .id();
        let live_mesh = app
            .world_mut()
            .spawn((Mesh3d(Handle::default()), ChildOf(live_root)))
            .id();
        let corona = app
            .world_mut()
            .spawn((
                Mesh3d(Handle::default()),
                RenderLayers::layer(0),
                FlareBillboard {
                    source: FlareSource {
                        origin: Vec3::ZERO,
                        color: Vec3::ONE,
                        scale: 1.0,
                        kind: FlareKind::Corona,
                    },
                    fade: FlareFade::default(),
                    material: Handle::default(),
                    applied: 0.0,
                    shared: None,
                    last_trace: None,
                },
                ChildOf(live_root),
            ))
            .id();

        app.update();
        let layers = |app: &App, e: Entity| app.world().get::<RenderLayers>(e).cloned();
        assert_eq!(
            layers(&app, sky_prop_mesh),
            Some(RenderLayers::layer(SKY_PORTAL_SCENE_LAYER))
        );
        assert_eq!(layers(&app, main_prop_mesh), Some(RenderLayers::layer(0)));
        assert_eq!(
            layers(&app, live_mesh),
            Some(RenderLayers::layer(MULTIVIEW_SCENE_LAYER))
        );
        assert_eq!(layers(&app, corona), Some(RenderLayers::layer(0)));

        // Adding a deeply nested weapon mesh after spawn still inherits the root's PVS layers.
        let slot = app.world_mut().spawn(ChildOf(live_root)).id();
        let weapon_mesh = app
            .world_mut()
            .spawn((Mesh3d(Handle::default()), ChildOf(slot)))
            .id();
        app.update();
        assert_eq!(
            layers(&app, weapon_mesh),
            Some(RenderLayers::layer(MULTIVIEW_SCENE_LAYER))
        );
    }
}
