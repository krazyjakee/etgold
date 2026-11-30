//! Sky portal (`props_skyportal` / `CS_SKYBOXORG`): portal state, offscreen render-target
//! camera management, portal fog, and PVS-gated sky/portal visibility.

use bevy::asset::RenderAssetUsages;
use bevy::camera::visibility::RenderLayers;
use bevy::camera::{Hdr, RenderTarget};
use bevy::core_pipeline::tonemapping::{DebandDither, Tonemapping};
use bevy::image::{ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::pbr::{DistanceFog, FogFalloff};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat, TextureUsages};
use bevy::window::PrimaryWindow;
use etgold_bsp::BspEntity;

use super::{
    SKY_MAIN_LAYER, SKY_PORTAL_LAYER, SKY_PORTAL_SCENE_LAYER, SKY_PORTAL_TARGET_MAX,
    SKY_PORTAL_TARGET_SCALE, SkyRenderState, SkySurface, SkyView,
};
use crate::render::coords::et_to_bevy_pos;
use crate::render::image_quality::RenderCvarState;

/// so drag-resizing doesn't reallocate GPU targets and despawn/respawn the camera every frame.
pub(super) const SKY_PORTAL_RESIZE_DEBOUNCE_SECS: f64 = 0.15;

/// Fog of the sky-portal view (`FOG_PORTALVIEW`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SkyPortalFog {
    /// Fog colour (`0..1`).
    pub color: Vec3,
    /// Linear fog start.
    pub near: f32,
    /// Linear fog end.
    pub far: f32,
}

/// One sky portal (`CS_SKYBOXORG` / `props_skyportal`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SkyPortal {
    /// Portal view origin in ET Z-up space.
    pub origin: Vec3,
    /// Portal horizontal FOV in degrees (informational: ET uses the player's FOV).
    pub fov: f32,
    /// Optional portal view fog.
    pub fog: Option<SkyPortalFog>,
}

impl SkyPortal {
    /// Parses `CS_SKYBOXORG` (`"x y z fov isfog r g b near far"`, `CG_ParseSkyBox`). An empty
    /// string disables the portal.
    #[must_use]
    pub fn parse_configstring(configstring: &str) -> Option<Self> {
        let tokens: Vec<&str> = configstring.split_whitespace().collect();
        if tokens.len() < 3 {
            return None;
        }
        let f = |i: usize| -> f32 {
            tokens
                .get(i)
                .and_then(|t| t.parse::<f32>().ok())
                .filter(|v| v.is_finite())
                .unwrap_or(0.0)
        };
        let fov = f(3).trunc();
        let fog = (f(4) as i32 != 0).then(|| SkyPortalFog {
            color: Vec3::new(f(5), f(6), f(7)),
            near: f(8).trunc(),
            far: f(9).trunc(),
        });
        Some(Self {
            origin: Vec3::new(f(0), f(1), f(2)),
            fov: if fov == 0.0 { 90.0 } else { fov },
            fog: fog.filter(|fog| fog.far > fog.near),
        })
    }

    /// Builds the portal from a `props_skyportal` entity (`SP_skyportal` semantics). Rejects
    /// non-finite origins and sanitizes non-finite `fov` / fog parameters.
    #[must_use]
    pub fn from_entity(ent: &BspEntity) -> Option<Self> {
        let origin = ent.origin()?;
        if !origin.is_finite() {
            return None;
        }
        let raw_fov = ent.get_f32("fov").filter(|v| v.is_finite()).unwrap_or(90.0);
        let fov = if raw_fov <= 0.0 {
            90.0
        } else {
            raw_fov.clamp(1.0, 179.0)
        };
        let has_fog = ent.get("fogcolor").is_some()
            || ent.get("fognear").is_some()
            || ent.get("fogfar").is_some();
        let fog = if has_fog {
            let color = if ent.get("fogcolor").is_some() {
                ent.get_vec3("fogcolor")
                    .filter(|c| c.is_finite())
                    .map(|c| c.clamp(Vec3::ZERO, Vec3::ONE))
            } else {
                Some(Vec3::ZERO)
            };
            let near = if ent.get("fognear").is_some() {
                ent.get_f32("fognear")
                    .filter(|v| v.is_finite())
                    .map(|v| v.max(0.0))
            } else {
                Some(0.0)
            };
            let far = if ent.get("fogfar").is_some() {
                ent.get_f32("fogfar").filter(|v| v.is_finite())
            } else {
                Some(300.0)
            };
            match (color, near, far) {
                (Some(color), Some(near), Some(far)) if far > near => {
                    Some(SkyPortalFog { color, near, far })
                }
                _ => None,
            }
        } else {
            None
        };
        Some(Self { origin, fov, fog })
    }
}

/// Sky-portal sources; the server configstring overrides the map entity once received.
#[derive(Resource, Debug, Clone, Default, PartialEq)]
pub struct SkyPortalState {
    /// Portal from the loaded BSP's `props_skyportal` entity.
    pub map: Option<SkyPortal>,
    /// Portal from `CS_SKYBOXORG` (`Some(None)` = server says "no portal").
    pub server: Option<Option<SkyPortal>>,
}

impl SkyPortalState {
    /// Applies a `CS_SKYBOXORG` configstring.
    pub fn set_from_configstring(&mut self, configstring: &str) {
        self.server = Some(SkyPortal::parse_configstring(configstring));
    }

    /// Forgets the server portal (disconnect).
    pub fn clear_server(&mut self) {
        self.server = None;
    }

    /// Active portal.
    #[must_use]
    pub fn effective(&self) -> Option<SkyPortal> {
        match self.server {
            Some(server) => server,
            None => self.map,
        }
    }
}

/// Marker of the sky-portal camera.
#[derive(Component, Debug, Clone, Copy)]
pub struct SkyPortalCamera;

/// [`SKY_PORTAL_TARGET_SCALE`] of it, aspect-preserving, capped at [`SKY_PORTAL_TARGET_MAX`].
#[must_use]
pub fn portal_target_size(window: UVec2) -> UVec2 {
    let w = window.x.max(1) as f32;
    let h = window.y.max(1) as f32;
    let scale = SKY_PORTAL_TARGET_SCALE
        .min(SKY_PORTAL_TARGET_MAX.x as f32 / w)
        .min(SKY_PORTAL_TARGET_MAX.y as f32 / h);
    UVec2::new(
        ((w * scale).round() as u32).max(1),
        ((h * scale).round() as u32).max(1),
    )
}

/// Gives main cameras the [`SKY_MAIN_LAYER`] (in addition to the default layer 0).
pub fn ensure_camera_sky_layers_system(
    mut commands: Commands,
    cameras: Query<
        Entity,
        (
            With<Camera3d>,
            Without<RenderLayers>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
) {
    for entity in &cameras {
        commands
            .entity(entity)
            .insert(RenderLayers::from_layers(&[0, SKY_MAIN_LAYER]));
    }
}

fn portal_distance_fog(fog: SkyPortalFog) -> DistanceFog {
    let unit = |v: f32| {
        if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        }
    };
    let near = if fog.near.is_finite() {
        fog.near.max(0.0)
    } else {
        0.0
    };
    let far = if fog.far.is_finite() {
        fog.far.max(near + 1.0)
    } else {
        near + 300.0
    };
    DistanceFog {
        color: Color::srgb(unit(fog.color.x), unit(fog.color.y), unit(fog.color.z)),
        directional_light_color: Color::NONE,
        directional_light_exponent: 8.0,
        falloff: FogFalloff::Linear {
            start: near,
            end: far,
        },
    }
}

/// Spawns / updates / despawns the sky-portal camera and its render target.
///
/// `PostUpdate`, after every camera writer and before transform propagation: reads the
/// (root) main camera's current-frame `Transform`. Window resize recreation is debounced by
/// [`SKY_PORTAL_RESIZE_DEBOUNCE_SECS`], and final `Camera::is_active` toggling runs in
/// [`sync_sky_visibility_and_portal_system`] after both PVS and occlusion complete.
#[allow(clippy::too_many_arguments)]
pub fn update_sky_portal_camera_system(
    mut commands: Commands,
    time: Option<Res<Time>>,
    portal_state: Res<SkyPortalState>,
    cvars: Res<RenderCvarState>,
    settings: Option<Res<crate::render::presets::RenderSettings>>,
    map_fog: Option<Res<crate::vfx::MapFogSettings>>,
    occlusion: Option<Res<crate::render::occlusion::WorldViewOcclusion>>,
    windows: Query<&Window, With<PrimaryWindow>>,
    main_cameras: Query<
        (&Transform, &Projection),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut portal_cameras: Query<
        (&mut Transform, &mut Projection),
        (With<SkyPortalCamera>, With<Camera3d>),
    >,
    mut images: ResMut<Assets<Image>>,
    mut state: ResMut<SkyRenderState>,
) {
    let portal = portal_state
        .effective()
        .filter(|_| cvars.sky_portal && !cvars.fast_sky && state.main_material.is_some());
    let Some(portal) = portal else {
        if let Some(entity) = state.portal_camera.take() {
            commands.entity(entity).despawn();
        }
        // Release the (up to 64 MiB) portal render target when leaving a sky-portal map or
        // disabling the portal; it is recreated on demand.
        if state.portal_target.is_some() {
            state.portal_target = None;
            state.portal_target_size = UVec2::ZERO;
        }
        state.portal_resize_pending = None;
        return;
    };
    let Some((main_transform, main_projection)) = main_cameras.iter().next() else {
        return;
    };

    // (Re)create the render target at half the window's physical size. SDR presets
    // (Classic, no colour grading) render the portal straight into an sRGB target. Initial
    // allocation and HDR/SDR switches happen immediately; window drag-resizes debounce.
    let window = windows.iter().next().map_or(UVec2::new(1280, 720), |w| {
        UVec2::new(w.physical_width().max(1), w.physical_height().max(1))
    });
    let size = portal_target_size(window);
    let hdr = settings.as_deref().is_none_or(|s| s.profile().hdr_enabled);
    let needs_immediate_target = state.portal_target.is_none() || state.portal_target_hdr != hdr;
    let needs_resized_target = if needs_immediate_target || state.portal_target_size == size {
        state.portal_resize_pending = None;
        false
    } else if let Some(time) = time.as_deref() {
        let now = time.elapsed_secs_f64();
        match state.portal_resize_pending {
            Some((pending_size, since)) if pending_size == size => {
                if now - since >= SKY_PORTAL_RESIZE_DEBOUNCE_SECS {
                    state.portal_resize_pending = None;
                    true
                } else {
                    false
                }
            }
            _ => {
                state.portal_resize_pending = Some((size, now));
                false
            }
        }
    } else {
        true
    };
    if needs_immediate_target || needs_resized_target {
        let format = if hdr {
            TextureFormat::Rgba16Float
        } else {
            TextureFormat::Rgba8UnormSrgb
        };
        let mut image = Image::new_uninit(
            Extent3d {
                width: size.x,
                height: size.y,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            format,
            RenderAssetUsages::RENDER_WORLD,
        );
        image.texture_descriptor.usage =
            TextureUsages::TEXTURE_BINDING | TextureUsages::RENDER_ATTACHMENT;
        image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
            label: None,
            mag_filter: ImageFilterMode::Linear,
            min_filter: ImageFilterMode::Linear,
            ..default()
        });
        let handle = images.add(image);
        state.portal_target = Some(handle);
        state.portal_target_size = size;
        state.portal_target_hdr = hdr;
        state.portal_resize_pending = None;
        if let Some(entity) = state.portal_camera.take() {
            commands.entity(entity).despawn();
        }
    }
    if state.portal_target.is_none() {
        return;
    }

    let transform = Transform::from_translation(et_to_bevy_pos(portal.origin))
        .with_rotation(main_transform.rotation);

    if let Some(entity) = state.portal_camera
        && let Ok((mut cam_tf, mut projection)) = portal_cameras.get_mut(entity)
    {
        if *cam_tf != transform {
            *cam_tf = transform;
        }
        // Follow the main view's FOV / clip planes; the aspect ratio is the portal target's own
        // (Bevy derives it from the scaled target). Compare fields directly without cloning
        // `main_projection` in steady state.
        if let Projection::Perspective(main) = main_projection {
            let needs_update = match &*projection {
                Projection::Perspective(current) => Some(
                    current.fov != main.fov || current.near != main.near || current.far != main.far,
                ),
                _ => None,
            };
            match needs_update {
                Some(false) => {}
                Some(true) => {
                    if let Projection::Perspective(cur_mut) = &mut *projection {
                        cur_mut.fov = main.fov;
                        cur_mut.near = main.near;
                        cur_mut.far = main.far;
                    }
                }
                None => *projection = main_projection.clone(),
            }
        } else if !projections_equal(&projection, main_projection) {
            *projection = main_projection.clone();
        }
        // Keep the portal's own fog (`FOG_PORTALVIEW`), re-applying it after the map fog sync
        // (which targets every camera) changed.
        let map_fog_changed = map_fog.as_ref().is_some_and(|f| f.is_changed());
        if state.portal_fog_applied != Some(portal.fog) || map_fog_changed {
            match portal.fog {
                Some(f) => {
                    commands.entity(entity).insert(portal_distance_fog(f));
                }
                None => {
                    commands.entity(entity).remove::<DistanceFog>();
                }
            }
            state.portal_fog_applied = Some(portal.fog);
        }
        return;
    }

    let Some(target) = state.portal_target.clone() else {
        return;
    };
    let occluded = occlusion.as_deref().is_some_and(|o| o.is_occluded());
    let wanted_active = !state.sky_pvs_culled && !occluded;
    let mut ec = commands.spawn((
        Name::new("SkyPortalCamera"),
        SkyPortalCamera,
        Camera3d::default(),
        Camera {
            order: -1,
            is_active: wanted_active,
            clear_color: ClearColorConfig::Custom(Color::BLACK),
            ..default()
        },
        RenderTarget::Image(target.into()),
        Tonemapping::None,
        DebandDither::Disabled,
        Msaa::Off,
        bevy::render::view::NoIndirectDrawing,
        bevy::light::cluster::ClusterConfig::Single,
        main_projection.clone(),
        transform,
        // Only the portal PVS' world content + the portal sky: no layer 0, so the main map sun
        // (and its CSM cascades) never runs for this view; `multiview` mirrors it unshadowed.
        RenderLayers::from_layers(&[SKY_PORTAL_SCENE_LAYER, SKY_PORTAL_LAYER]),
    ));
    if hdr {
        ec.insert(Hdr);
    }
    if let Some(f) = portal.fog {
        ec.insert(portal_distance_fog(f));
    }
    state.portal_fog_applied = Some(portal.fog);
    state.portal_camera = Some(ec.id());
    tracing::info!(origin = ?portal.origin, "sky portal camera enabled");
}

/// `PostUpdate` (after [`crate::render::bsp_loader::pvs_visibility_system`] and
/// [`crate::render::occlusion::update_world_view_occlusion_system`], before
/// `VisibilitySystems::VisibilityPropagate`): applies this frame's PVS and occlusion state to
/// main-view sky [`Visibility`] and [`SkyPortalCamera`] activation, eliminating the 1-frame
/// black-sky flash when stepping out of an indoor cluster.
pub fn sync_sky_visibility_and_portal_system(
    state: Res<SkyRenderState>,
    occlusion: Option<Res<crate::render::occlusion::WorldViewOcclusion>>,
    mut skies: Query<(&SkySurface, &mut Visibility), Without<Camera3d>>,
    mut portal_cameras: Query<&mut Camera, (With<SkyPortalCamera>, With<Camera3d>)>,
) {
    let wanted_vis = if state.sky_pvs_culled {
        Visibility::Hidden
    } else {
        Visibility::Inherited
    };
    for (surface, mut visibility) in &mut skies {
        if surface.view == SkyView::Main {
            visibility.set_if_neq(wanted_vis);
        }
    }

    let occluded = occlusion.as_deref().is_some_and(|o| o.is_occluded());
    let wanted_active = !state.sky_pvs_culled && !occluded;
    if let Some(entity) = state.portal_camera
        && let Ok(mut camera) = portal_cameras.get_mut(entity)
        && camera.is_active != wanted_active
    {
        camera.is_active = wanted_active;
    }
}

fn projections_equal(a: &Projection, b: &Projection) -> bool {
    match (a, b) {
        (Projection::Perspective(pa), Projection::Perspective(pb)) => {
            pa.fov == pb.fov
                && pa.aspect_ratio == pb.aspect_ratio
                && pa.near == pb.near
                && pa.far == pb.far
        }
        (Projection::Orthographic(oa), Projection::Orthographic(ob)) => {
            oa.near == ob.near && oa.far == ob.far && oa.scale == ob.scale && oa.area == ob.area
        }
        _ => false,
    }
}
