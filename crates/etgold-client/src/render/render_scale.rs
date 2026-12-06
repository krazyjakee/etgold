//! Physical 3D render-resolution scaling (`r_scale`).
//!
//! Bevy's [`WindowResolution::set_scale_factor_override`](bevy::window::WindowResolution::set_scale_factor_override)
//! only adjusts *logical* UI coordinates and never reduces physical framebuffer pixel count. On
//! HiDPI / Retina displays (e.g. 3072×1920 MacBook Pro), leaving the 3D world camera targeting the
//! full physical swapchain shades ~5.9M pixels even when `r_scale` is set to `0.75`.
//!
//! When `r_scale` differs from `1.0`, this module redirects the primary 3D world [`Camera3d`] into
//! a scaled off-screen [`RenderTarget::Image`] (`round(physical_size * r_scale)`) and blits it
//! full-screen to the primary window via a lightweight opaque [`WorldUpscaleCamera`] (`Camera2d`,
//! bilinearly filtered) before [`UiOverlayCamera`](super::occlusion::UiOverlayCamera) composites
//! `bevy_ui` and `bevy_egui` at native HiDPI sharpness.
//!
//! At `r_scale == 1.0` (within `0.005`), the primary world camera renders directly to the primary
//! window with zero intermediate render target or blit overhead.

use bevy::asset::RenderAssetUsages;
use bevy::camera::visibility::{NoFrustumCulling, RenderLayers};
use bevy::camera::{CameraOutputMode, RenderTarget};
use bevy::core_pipeline::tonemapping::{DebandDither, Tonemapping};
use bevy::image::{ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat, TextureUsages};
use bevy::sprite_render::{AlphaMode2d, ColorMaterial, MeshMaterial2d};
use bevy::window::{PrimaryWindow, WindowRef};

use super::freecam::FreeCamController;
use super::multiview::MultiviewCamera;
use super::occlusion::{UiOverlayCamera, WorldViewOcclusion};
use super::presets::RenderSettings;
use super::sky::SkyPortalCamera;

/// Render order of [`WorldUpscaleCamera`]: after the primary 3D camera (`0`) and before
/// [`UiOverlayCamera`](super::occlusion::UiOverlayCamera) (`100`).
pub const WORLD_UPSCALE_CAMERA_ORDER: isize = 50;

/// Exclusive render layer for the full-screen 3D upscale quad.
pub const WORLD_UPSCALE_LAYER: usize = 30;

/// Minimum physical width / height (pixels) for a scaled 3D render target.
const MIN_SCALED_WIDTH: u32 = 320;
const MIN_SCALED_HEIGHT: u32 = 240;

/// Maximum physical width / height (pixels) for a supersampled 3D render target.
const MAX_SCALED_WIDTH: u32 = 7680;
const MAX_SCALED_HEIGHT: u32 = 4320;

/// Tolerance around `1.0` treated as native 100% resolution (no off-screen target).
const NATIVE_SCALE_EPSILON: f32 = 0.005;

/// Debounce delay (seconds) before reallocating the off-screen target during a live window resize
/// drag. Explicit `r_scale` changes reallocate immediately.
const RESIZE_DEBOUNCE_SECS: f64 = 0.12;

/// Marker on the dedicated 2D camera that bilinearly upscales the scaled 3D world image onto the
/// primary window.
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct WorldUpscaleCamera;

/// Marker on the unit quad drawn by [`WorldUpscaleCamera`].
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct WorldUpscaleQuad;

/// Tracks the active off-screen 3D render target for `r_scale != 1.0`.
#[derive(Resource, Debug, Default)]
pub struct WorldRenderScaleState {
    target_image: Option<Handle<Image>>,
    target_size: UVec2,
    applied_scale: f32,
    upscale_camera: Option<Entity>,
    upscale_quad: Option<Entity>,
    quad_mesh: Option<Handle<Mesh>>,
    quad_material: Option<Handle<ColorMaterial>>,
    resize_pending: Option<(UVec2, f64)>,
}

impl WorldRenderScaleState {
    /// `true` while the primary 3D world camera is rendering into a scaled off-screen image
    /// instead of directly to the primary window.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.target_image.is_some()
    }

    /// Physical dimensions of the active scaled 3D render target, if any.
    #[must_use]
    pub const fn target_size(&self) -> Option<UVec2> {
        if self.target_image.is_some() {
            Some(self.target_size)
        } else {
            None
        }
    }
}

/// Returns `true` when `render_scale` should use an off-screen scaled 3D target rather than
/// rendering directly to the primary window at native physical resolution.
#[must_use]
pub fn is_scaled_render(render_scale: f32) -> bool {
    render_scale.is_finite() && (render_scale.clamp(0.2, 4.0) - 1.0).abs() >= NATIVE_SCALE_EPSILON
}

/// Computes the physical off-screen 3D render target dimensions for a primary window of
/// `(window_width, window_height)` physical pixels at `render_scale`.
///
/// Returns `None` when `render_scale` is effectively `1.0` or window dimensions are zero.
#[must_use]
pub fn scaled_target_size(
    window_width: u32,
    window_height: u32,
    render_scale: f32,
) -> Option<UVec2> {
    if window_width == 0 || window_height == 0 || !is_scaled_render(render_scale) {
        return None;
    }
    let scale = render_scale.clamp(0.2, 4.0);
    let max_w = MAX_SCALED_WIDTH.min(window_width.saturating_mul(2).max(MIN_SCALED_WIDTH));
    let max_h = MAX_SCALED_HEIGHT.min(window_height.saturating_mul(2).max(MIN_SCALED_HEIGHT));
    let w = ((window_width as f32 * scale).round() as u32).clamp(MIN_SCALED_WIDTH, max_w);
    let h = ((window_height as f32 * scale).round() as u32).clamp(MIN_SCALED_HEIGHT, max_h);
    if w == window_width && h == window_height {
        return None;
    }
    Some(UVec2::new(w, h))
}

/// Preferred sRGB target format matching the platform swapchain so switching `r_scale` does not
/// introduce extra SDR render pipeline format permutations.
#[must_use]
const fn scaled_target_format() -> TextureFormat {
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "windows"))]
    {
        TextureFormat::Bgra8UnormSrgb
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "windows")))]
    {
        TextureFormat::Rgba8UnormSrgb
    }
}

fn allocate_scaled_target(images: &mut Assets<Image>, size: UVec2) -> Handle<Image> {
    let mut image = Image::new_uninit(
        Extent3d {
            width: size.x,
            height: size.y,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        scaled_target_format(),
        RenderAssetUsages::RENDER_WORLD,
    );
    image.texture_descriptor.usage = TextureUsages::TEXTURE_BINDING
        | TextureUsages::RENDER_ATTACHMENT
        | TextureUsages::COPY_SRC
        | TextureUsages::COPY_DST;
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        label: Some("world_render_scale_linear".to_owned()),
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        ..default()
    });
    images.add(image)
}

/// `PostUpdate` (after `update_world_view_occlusion_system`, before
/// `sync_classic_sdr_ui_camera_system`, `CameraUpdateSystems`, and `TransformSystems::Propagate`):
/// keeps the primary 3D world camera's [`RenderTarget`] and [`WorldUpscaleCamera`] synchronized
/// with [`RenderSettings::render_scale`] and the primary window's physical size.
///
/// Running before `CameraUpdateSystems` (and mutating existing [`RenderTarget`]s in place)
/// guarantees Bevy recomputes `Camera::computed.target_info.physical_size` on the same frame the
/// target changes, preventing a 1-frame mismatch between depth and color attachment extents.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn sync_world_render_scale_system(
    mut commands: Commands,
    time: Res<Time<Real>>,
    settings: Res<RenderSettings>,
    occlusion: Option<Res<WorldViewOcclusion>>,
    mut state: ResMut<WorldRenderScaleState>,
    mut images: Option<ResMut<Assets<Image>>>,
    mut meshes: Option<ResMut<Assets<Mesh>>>,
    mut materials: Option<ResMut<Assets<ColorMaterial>>>,
    windows: Query<&Window, With<PrimaryWindow>>,
    mut primary_cameras: Query<
        (
            Entity,
            &Camera,
            Option<&mut RenderTarget>,
            Option<&mut Projection>,
        ),
        (
            With<Camera3d>,
            With<FreeCamController>,
            Without<SkyPortalCamera>,
            Without<MultiviewCamera>,
            Without<UiOverlayCamera>,
            Without<WorldUpscaleCamera>,
        ),
    >,
    mut upscale_cameras: Query<&mut Camera, With<WorldUpscaleCamera>>,
    mut upscale_quads: Query<&mut Transform, With<WorldUpscaleQuad>>,
) {
    let Ok(window) = windows.single() else {
        return;
    };
    let (Some(images), Some(meshes), Some(materials)) = (
        images.as_deref_mut(),
        meshes.as_deref_mut(),
        materials.as_deref_mut(),
    ) else {
        return;
    };

    let phys_w = window.physical_width();
    let phys_h = window.physical_height();
    let desired_size = scaled_target_size(phys_w, phys_h, settings.render_scale);

    let Some(wanted_size) = desired_size else {
        // Native 100% scale: restore direct primary-window rendering and release off-screen target.
        if state.target_image.is_some() {
            for (cam_ent, _, target, proj) in &mut primary_cameras {
                let mut changed_target = false;
                match target {
                    Some(mut rt) => {
                        if !matches!(*rt, RenderTarget::Window(WindowRef::Primary)) {
                            *rt = RenderTarget::Window(WindowRef::Primary);
                            changed_target = true;
                        }
                    }
                    None => {
                        commands
                            .entity(cam_ent)
                            .insert(RenderTarget::Window(WindowRef::Primary));
                        changed_target = true;
                    }
                }
                // Work around a Bevy 0.20 `camera_system` gap: it only recomputes
                // `Camera::computed.target_info` on `WindowResized` / `AssetEvent<Image>` /
                // `Projection` change, NOT on `RenderTarget` replacement (`Image -> Window`).
                // Without marking `Projection` changed, `physical_target_size` stays stuck at the
                // old scaled image extent and wgpu aborts on depth/color attachment size mismatch.
                if changed_target && let Some(mut proj) = proj {
                    proj.set_changed();
                }
            }
            if let Some(old_handle) = state.target_image.take() {
                images.remove(&old_handle);
            }
            if let Some(cam_ent) = state.upscale_camera.take() {
                commands.entity(cam_ent).try_despawn();
            }
            if let Some(quad_ent) = state.upscale_quad.take() {
                commands.entity(quad_ent).try_despawn();
            }
            if let Some(mat_handle) = state.quad_material.take() {
                materials.remove(&mat_handle);
            }
            state.target_size = UVec2::ZERO;
            state.applied_scale = 1.0;
            state.resize_pending = None;
            tracing::info!("render scale restored to native 100% primary-window target");
        }
        return;
    };

    let now = time.elapsed_secs_f64();
    let scale_changed = (state.applied_scale - settings.render_scale).abs() > 1e-4;
    let needs_allocate = if state.target_image.is_none() || scale_changed {
        true
    } else if state.target_size != wanted_size {
        match state.resize_pending {
            Some((pending_size, since)) if pending_size == wanted_size => {
                now - since >= RESIZE_DEBOUNCE_SECS
            }
            _ => {
                state.resize_pending = Some((wanted_size, now));
                false
            }
        }
    } else {
        state.resize_pending = None;
        false
    };

    if needs_allocate {
        let new_handle = allocate_scaled_target(images, wanted_size);
        let old_handle = state.target_image.replace(new_handle.clone());
        state.target_size = wanted_size;
        state.applied_scale = settings.render_scale;
        state.resize_pending = None;
        if let Some(mat_handle) = &state.quad_material
            && let Some(mut mat) = materials.get_mut(mat_handle)
        {
            mat.texture = Some(new_handle);
        }
        if let Some(old) = old_handle {
            images.remove(&old);
        }
        tracing::info!(
            render_scale = settings.render_scale,
            target_w = wanted_size.x,
            target_h = wanted_size.y,
            window_w = phys_w,
            window_h = phys_h,
            "updated scaled 3D render target"
        );
    }

    let Some(target_handle) = state.target_image.clone() else {
        return;
    };

    // Route every primary 3D camera into the scaled off-screen image.
    let mut any_primary_active = false;
    for (cam_ent, cam, current_target, proj) in &mut primary_cameras {
        any_primary_active |= cam.is_active;
        let mut changed_target = false;
        match current_target {
            Some(mut rt) => {
                let matches_target = matches!(
                    &*rt,
                    RenderTarget::Image(img_ref) if img_ref.handle == target_handle
                );
                if !matches_target {
                    *rt = RenderTarget::Image(target_handle.clone().into());
                    changed_target = true;
                }
            }
            None => {
                commands
                    .entity(cam_ent)
                    .insert(RenderTarget::Image(target_handle.clone().into()));
                changed_target = true;
            }
        }
        if changed_target && let Some(mut proj) = proj {
            proj.set_changed();
        }
    }

    let occluded = occlusion
        .as_deref()
        .is_some_and(WorldViewOcclusion::is_occluded);
    let upscale_active = !occluded && any_primary_active;

    let logical_w = window.width().max(1.0);
    let logical_h = window.height().max(1.0);

    // Ensure the upscale quad and camera exist and track window logical size / occlusion.
    if state.upscale_quad.is_none() {
        let mesh = state
            .quad_mesh
            .get_or_insert_with(|| meshes.add(Mesh::from(Rectangle::new(1.0, 1.0))))
            .clone();
        let mat = materials.add(ColorMaterial {
            color: Color::WHITE,
            alpha_mode: AlphaMode2d::Opaque,
            texture: Some(target_handle),
            ..default()
        });
        state.quad_material = Some(mat.clone());
        let quad_ent = commands
            .spawn((
                Name::new("WorldUpscaleQuad"),
                WorldUpscaleQuad,
                Mesh2d(mesh),
                MeshMaterial2d(mat),
                Transform::from_scale(Vec3::new(logical_w, logical_h, 1.0)),
                Visibility::Inherited,
                NoFrustumCulling,
                RenderLayers::layer(WORLD_UPSCALE_LAYER),
            ))
            .id();
        state.upscale_quad = Some(quad_ent);
    } else if let Some(quad_ent) = state.upscale_quad
        && let Ok(mut tf) = upscale_quads.get_mut(quad_ent)
    {
        let desired_scale = Vec3::new(logical_w, logical_h, 1.0);
        if (tf.scale - desired_scale).length_squared() > 1e-4 {
            tf.scale = desired_scale;
        }
    }

    if state.upscale_camera.is_none() {
        let cam_ent = commands
            .spawn((
                Name::new("WorldUpscaleCamera"),
                WorldUpscaleCamera,
                Camera2d,
                Camera {
                    order: WORLD_UPSCALE_CAMERA_ORDER,
                    is_active: upscale_active,
                    output_mode: CameraOutputMode::Write {
                        blend_state: None,
                        clear_color: ClearColorConfig::Default,
                    },
                    ..default()
                },
                RenderLayers::layer(WORLD_UPSCALE_LAYER),
                Msaa::Off,
                Tonemapping::None,
                DebandDither::Disabled,
                bevy::render::view::NoIndirectDrawing,
            ))
            .id();
        state.upscale_camera = Some(cam_ent);
    } else if let Some(cam_ent) = state.upscale_camera
        && let Ok(mut cam) = upscale_cameras.get_mut(cam_ent)
        && cam.is_active != upscale_active
    {
        cam.is_active = upscale_active;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaled_target_size_skips_native_and_scales_hidpi() {
        assert_eq!(scaled_target_size(3072, 1920, 1.0), None);
        assert_eq!(scaled_target_size(3072, 1920, 0.998), None);
        assert_eq!(scaled_target_size(0, 1920, 0.75), None);
        assert_eq!(scaled_target_size(3072, 1920, f32::NAN), None);

        assert_eq!(
            scaled_target_size(3072, 1920, 0.75),
            Some(UVec2::new(2304, 1440))
        );
        assert_eq!(
            scaled_target_size(3072, 1920, 0.5),
            Some(UVec2::new(1536, 960))
        );
        assert_eq!(
            scaled_target_size(640, 480, 0.2),
            Some(UVec2::new(MIN_SCALED_WIDTH, MIN_SCALED_HEIGHT))
        );
    }
}
