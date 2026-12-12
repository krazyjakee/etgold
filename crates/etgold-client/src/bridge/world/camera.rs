//! Main 3D camera, zoom overlay flags and the `CS_SCREENFADE` overlay.

use bevy::prelude::*;
use etgold_cgame::CGameRenderEvent;
use etgold_cgame::bg_public::{EF_MG42_ACTIVE, EF_MOUNTEDTANK};

use super::{FirstPersonViewModel, LiveEntity};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::render::viewmodel::{ET_CAMERA_NEAR, LIVE_CAMERA_NEAR};
use crate::render::{
    DEFAULT_CAMERA_NEAR, FreeCamController, SkyPortalCamera, et_angles_to_bevy_quat, et_to_bevy_pos,
};

/// Zoom / view flags from the latest `CameraUpdate`, for HUD overlays (scope, binoculars).
#[derive(Resource, Debug, Clone, Copy, PartialEq, Default)]
pub struct ZoomOverlayState {
    /// Sniper scope overlay active (`cg.zoomed`).
    pub scoped: bool,
    /// Binocular overlay active (`cg.zoomedBinoc`).
    pub binoculars: bool,
    /// Third-person or death camera (`cg.renderingThirdPerson`).
    pub third_person: bool,
    /// Mouse sensitivity multiplier (`cg.zoomSensitivity`).
    pub zoom_sensitivity: f32,
}

/// Marks the full-screen `CS_SCREENFADE` overlay (`CG_DrawFlashFade`).
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct ScreenFadeOverlay;

/// Vertical FOV (radians) for a horizontal FOV (degrees) at `aspect` (width / height).
#[must_use]
pub fn vertical_fov_rad(fov_x_deg: f32, aspect: f32) -> f32 {
    let half_x = (fov_x_deg.clamp(1.0, 179.0) * 0.5).to_radians();
    2.0 * (half_x.tan() / aspect.max(0.01)).atan()
}

/// The stationary MG is drawn at world scale. Using the compressed rig's near plane
/// lets its rear geometry fill the bottom of the screen as the view pitches down.
pub(super) fn live_camera_near(e_flags: i32, third_person: bool) -> f32 {
    if !third_person && e_flags & (EF_MG42_ACTIVE | EF_MOUNTEDTANK) == EF_MG42_ACTIVE {
        ET_CAMERA_NEAR
    } else {
        LIVE_CAMERA_NEAR
    }
}

/// Third-person flag of the latest `CameraUpdate` in `render`.
#[must_use]
pub fn frame_third_person(render: &[CGameRenderEvent]) -> bool {
    render.iter().rev().find_map(|ev| match ev {
        CGameRenderEvent::CameraUpdate { third_person, .. } => Some(*third_person),
        _ => None,
    }) == Some(true)
}

/// Alpha of the latest `CGameRenderEvent::ScreenFade` in `render` (`CS_SCREENFADE`), `0.0`
/// without one.
#[must_use]
pub fn frame_screen_fade(render: &[CGameRenderEvent]) -> f32 {
    render
        .iter()
        .rev()
        .find_map(|ev| match ev {
            CGameRenderEvent::ScreenFade { alpha } => Some(*alpha),
            _ => None,
        })
        .unwrap_or(0.0)
}

/// The `CS_SCREENFADE` overlay (disjoint from the viewmodel visibility query).
pub(super) type ScreenFadeQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut BackgroundColor, &'static mut Visibility),
    (With<ScreenFadeOverlay>, Without<FirstPersonViewModel>),
>;

/// Show the black `CS_SCREENFADE` overlay at `alpha` (spawned on first use, behind the HUD).
pub(super) fn sync_screen_fade(
    commands: &mut Commands,
    overlay: &mut ScreenFadeQuery<'_, '_>,
    alpha: f32,
) {
    let alpha = alpha.clamp(0.0, 1.0);
    let color = BackgroundColor(Color::srgba(0.0, 0.0, 0.0, alpha));
    let visibility = if alpha > 0.0 {
        Visibility::Inherited
    } else {
        Visibility::Hidden
    };
    if overlay.is_empty() {
        if alpha > 0.0 {
            commands.spawn((
                ScreenFadeOverlay,
                Node {
                    position_type: PositionType::Absolute,
                    width: Val::Percent(100.0),
                    height: Val::Percent(100.0),
                    ..default()
                },
                color,
                visibility,
                GlobalZIndex(-1),
            ));
        }
        return;
    }
    for (mut bg, mut vis) in overlay.iter_mut() {
        bg.set_if_neq(color);
        vis.set_if_neq(visibility);
    }
}

/// `PostUpdate`: drives the main 3D camera from `CGameRenderEvent::CameraUpdate` while live and
/// holds the free-cam (cursor grab is owned by `input/cursor.rs`).
#[allow(clippy::type_complexity)]
pub fn sync_live_camera_system(
    frame: Res<LiveFrame>,
    session: Res<ClientGameSession>,
    mut cameras: Query<
        (
            &mut Transform,
            &mut Projection,
            Option<&mut FreeCamController>,
        ),
        (
            With<Camera3d>,
            Without<LiveEntity>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
            Without<FirstPersonViewModel>,
        ),
    >,
    mut commands: Commands,
    mut fade_overlay: ScreenFadeQuery<'_, '_>,
    mut zoom: ResMut<ZoomOverlayState>,
    mut live_camera: Local<bool>,
) {
    // `CG_DrawFlashFade`: cleared whenever no cgame runs (disconnect, map change).
    let fade_alpha = if frame.active {
        frame_screen_fade(&frame.output.render)
    } else {
        0.0
    };
    sync_screen_fade(&mut commands, &mut fade_overlay, fade_alpha);

    if !frame.active || frame.synthetic {
        if *zoom != ZoomOverlayState::default() {
            *zoom = ZoomOverlayState::default();
        }
        if *live_camera {
            for (_, mut projection, controller) in &mut cameras {
                if let Some(mut controller) = controller
                    && !controller.enabled
                {
                    controller.enabled = true;
                }
                if let Projection::Perspective(perspective) = &*projection
                    && (perspective.near - DEFAULT_CAMERA_NEAR).abs() > 1e-6
                    && let Projection::Perspective(perspective) = &mut *projection
                {
                    perspective.near = DEFAULT_CAMERA_NEAR;
                }
            }
            *live_camera = false;
        }
        return;
    }
    *live_camera = true;

    let camera = frame.output.render.iter().rev().find_map(|ev| match ev {
        CGameRenderEvent::CameraUpdate {
            origin,
            angles_deg,
            fov_x_deg,
            fov_y_deg,
            scoped,
            binoculars,
            zoom_sensitivity,
            third_person,
            ..
        } => Some((
            *origin,
            *angles_deg,
            *fov_x_deg,
            *fov_y_deg,
            ZoomOverlayState {
                scoped: *scoped,
                binoculars: *binoculars,
                third_person: *third_person,
                zoom_sensitivity: *zoom_sensitivity,
            },
        )),
        _ => None,
    });
    // `FirstPersonViewModel` visibility (third person, scopes, death, limbo, `cg_drawGun`...)
    // is owned solely by `render::viewmodel::sync_viewmodel_system`: toggling it here as well
    // flip-flopped it every frame the viewmodel is hidden (#218).
    if let Some((.., state)) = camera
        && *zoom != state
    {
        *zoom = state;
    }
    for (mut transform, mut projection, controller) in &mut cameras {
        if let Some(mut controller) = controller
            && controller.enabled
        {
            controller.enabled = false;
        }
        let Some((origin, angles, fov_x, fov_y, state)) = camera else {
            continue;
        };
        let next_pos = et_to_bevy_pos(origin);
        let next_rot = et_angles_to_bevy_quat(angles);
        if transform.translation != next_pos || transform.rotation != next_rot {
            transform.translation = next_pos;
            transform.rotation = next_rot;
        }
        if let Projection::Perspective(perspective) = &*projection {
            let target_fov = projection_fov_y_rad(fov_x, fov_y, perspective.aspect_ratio);
            let ps = session.cgame.prediction.predicted_player_state();
            let target_near = live_camera_near(ps.e_flags, state.third_person);
            if ((perspective.fov - target_fov).abs() > 1e-6
                || (perspective.near - target_near).abs() > 1e-6)
                && let Projection::Perspective(perspective) = &mut *projection
            {
                perspective.fov = target_fov;
                perspective.near = target_near;
            }
        }
    }
}

/// Vertical projection FOV (radians): the cgame's `refdef.fov_y`, or the conversion of
/// `fov_x` at `aspect` when `fov_y` is unusable.
#[must_use]
pub fn projection_fov_y_rad(fov_x_deg: f32, fov_y_deg: f32, aspect: f32) -> f32 {
    if fov_y_deg.is_finite() && fov_y_deg > 0.0 && fov_y_deg < 180.0 {
        fov_y_deg.to_radians()
    } else {
        vertical_fov_rad(fov_x_deg, aspect)
    }
}
