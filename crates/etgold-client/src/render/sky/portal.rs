//! Sky portals (`props_skyportal` / `CS_SKYBOXORG`) and the [`SkyPortalCamera`] rendering the
//! portal scene into the image the main view's sky samples.

use bevy::asset::RenderAssetUsages;
use bevy::camera::visibility::{NoFrustumCulling, RenderLayers};
use bevy::camera::{Hdr, RenderTarget};
use bevy::core_pipeline::tonemapping::{DebandDither, Tonemapping};
use bevy::image::{ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::light::{NotShadowCaster, NotShadowReceiver};
use bevy::pbr::{DistanceFog, FogFalloff};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat, TextureUsages};
use bevy::window::PrimaryWindow;
use etgold_bsp::{BspEntity, EgwSkybox3d, EgwSunLight};

use super::{SKY_PORTAL_LAYER, SKY_PORTAL_SCENE_LAYER, SkyRenderState};
use crate::render::coords::{bevy_to_et_pos, et_angles_to_bevy_quat, et_to_bevy_pos};
use crate::render::image_quality::RenderCvarState;
use crate::render::lighting::{MapEntity, sun_transform_from_zup_dir};
use crate::render::presets::{RenderSettings, VisualPreset};

/// Portal render target scale relative to the window's physical size for classic `props_skyportal`.
pub(super) const SKY_PORTAL_TARGET_SCALE: f32 = 0.5;
/// Largest classic portal render target (`1920×1080`, i.e. a 4K window renders at 1080p).
pub(super) const SKY_PORTAL_TARGET_MAX: UVec2 = UVec2::new(1920, 1080);
/// Largest scaled 3D skybox vista render target (`2560×1440`) so high-tier horizon silhouettes
/// stay sharp without uncapped 4K+ memory cost (#147).
pub const SKY_PORTAL_VISTA_TARGET_MAX: UVec2 = UVec2::new(2560, 1440);
/// Default miniature near clip plane (Quake units) when a 3D skybox vista does not specify one.
pub const DEFAULT_SKYBOX_3D_CLIP_NEAR: f32 = 1.0;
/// Default miniature far clip plane (Quake units) when a 3D skybox vista does not specify one.
pub const DEFAULT_SKYBOX_3D_CLIP_FAR: f32 = 16_384.0;

/// Settle delay (seconds) before recreating the sky-portal render target after a window resize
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
    pub(super) fn from_entity(ent: &BspEntity) -> Option<Self> {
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

/// Marker of the unshadowed directional sun mirrored onto [`SKY_PORTAL_SCENE_LAYER`] for scaled
/// 3D skybox vistas (#147).
#[derive(Component, Debug, Clone, Copy)]
pub struct SkyPortalSunLight;

/// Marker of visual-only miniature 3D skybox vista mesh entities rendered strictly on
/// [`SKY_PORTAL_SCENE_LAYER`] (#147).
#[derive(Component, Debug, Clone, Copy)]
pub struct SkyPortalVistaMesh;

/// Runtime configuration for a scaled 3D skybox vista (`[world.skybox_3d]` / `sky_camera`, #147).
///
/// All positions and angles are stored in native id Tech 3 **right-handed Z-up** space and
/// converted to Bevy Y-up strictly via [`crate::render::coords`].
#[derive(Debug, Clone, PartialEq)]
pub struct EgwSkybox3dVista {
    /// VFS path of the visual-only miniature `.glb` vista mesh (empty for brush-only skyboxes).
    pub model_path: String,
    /// Center of the miniature vista in ET Z-up portal space.
    pub portal_origin: Vec3,
    /// Reference center in playable ET Z-up world space.
    pub world_origin: Vec3,
    /// Camera parallax ratio (`0.0..=1.0`; `0.0` = classic rotation-only, `0.0625` = 1:16,
    /// `0.015625` = 1:64).
    pub scale: f32,
    /// Optional Euler orientation offset `[pitch, yaw, roll]` in ET degrees.
    pub rotation_deg: Vec3,
    /// Optional linear distance haze applied inside the miniature vista camera.
    pub fog: Option<SkyPortalFog>,
    /// Optional miniature near clip plane override (`> 0.0`).
    pub clip_near: Option<f32>,
    /// Optional miniature far clip plane override (`> near`).
    pub clip_far: Option<f32>,
    /// Optional incoming sunlight direction in ET Z-up (matches [`EgwSunLight::direction`]).
    pub sun_direction_et: Option<Vec3>,
    /// Linear directional sun colour mirrored onto [`SKY_PORTAL_SCENE_LAYER`].
    pub sun_color: Color,
    /// Unshadowed directional sun illuminance (lux) on [`SKY_PORTAL_SCENE_LAYER`].
    pub sun_illuminance: f32,
    /// Ambient fill colour applied to [`SkyPortalCamera`] while this 3D vista is active.
    pub ambient_color: Color,
    /// Ambient fill brightness applied to [`SkyPortalCamera`].
    pub ambient_brightness: f32,
}

impl EgwSkybox3dVista {
    /// Build a scaled 3D vista configuration with lighting mirrored from [`EgwSunLight`].
    #[must_use]
    pub fn from_sun(
        model_path: impl Into<String>,
        portal_origin: Vec3,
        world_origin: Vec3,
        scale: f32,
        sun: &EgwSunLight,
        profile_sun_scale: f32,
        profile_ambient_brightness: f32,
    ) -> Self {
        let sanitize_rgb = |rgb: [f32; 3], fallback: [f32; 3]| -> [f32; 3] {
            [
                if rgb[0].is_finite() {
                    rgb[0].clamp(0.0, 4.0)
                } else {
                    fallback[0]
                },
                if rgb[1].is_finite() {
                    rgb[1].clamp(0.0, 4.0)
                } else {
                    fallback[1]
                },
                if rgb[2].is_finite() {
                    rgb[2].clamp(0.0, 4.0)
                } else {
                    fallback[2]
                },
            ]
        };
        let default_sun = EgwSunLight::default();
        let sc = sanitize_rgb(sun.color, default_sun.color);
        let ac = sanitize_rgb(sun.ambient, default_sun.ambient);
        let intensity = if sun.intensity.is_finite() && sun.intensity >= 0.0 {
            sun.intensity
        } else {
            default_sun.intensity
        };
        let raw_dir = Vec3::from_array(sun.direction);
        let sun_dir = if raw_dir.is_finite() && raw_dir.length_squared() > 1e-12 {
            raw_dir.normalize()
        } else {
            Vec3::from_array(default_sun.direction).normalize()
        };
        Self {
            model_path: model_path.into(),
            portal_origin,
            world_origin,
            scale: sanitize_portal_scale(scale),
            rotation_deg: Vec3::ZERO,
            fog: None,
            clip_near: Some(DEFAULT_SKYBOX_3D_CLIP_NEAR),
            clip_far: Some(DEFAULT_SKYBOX_3D_CLIP_FAR),
            sun_direction_et: Some(sun_dir),
            sun_color: Color::linear_rgb(sc[0], sc[1], sc[2]),
            sun_illuminance: intensity * 1_600.0 * profile_sun_scale.max(0.0),
            ambient_color: Color::linear_rgb(ac[0], ac[1], ac[2]),
            ambient_brightness: profile_ambient_brightness.max(0.0),
        }
    }

    /// Build a scaled 3D vista configuration from a parsed `.egwsky` companion ([`EgwSkybox3d`])
    /// with directional sun and ambient lighting mirrored from [`EgwSunLight`] (#147).
    #[must_use]
    pub fn from_egw_skybox(
        skybox: &EgwSkybox3d,
        sun: &EgwSunLight,
        profile_sun_scale: f32,
        profile_ambient_brightness: f32,
    ) -> Self {
        let mut vista = Self::from_sun(
            skybox.model.trim(),
            Vec3::from_array(skybox.portal_origin),
            Vec3::from_array(skybox.world_origin),
            skybox.scale,
            sun,
            profile_sun_scale,
            profile_ambient_brightness,
        );
        let rot = Vec3::from_array(skybox.rotation_deg);
        if rot.is_finite() {
            vista.rotation_deg = rot;
        }
        if let Some(near) = skybox.clip_near.filter(|v| v.is_finite() && *v > 0.0) {
            vista.clip_near = Some(near);
        }
        if let Some(far) = skybox
            .clip_far
            .filter(|v| v.is_finite() && *v > vista.clip_near.unwrap_or(0.0))
        {
            vista.clip_far = Some(far);
        }
        vista.fog = skybox.fog.and_then(|f| {
            let color = Vec3::from_array(f.color);
            (color.is_finite()
                && f.near.is_finite()
                && f.far.is_finite()
                && f.near >= 0.0
                && f.far > f.near)
                .then(|| SkyPortalFog {
                    color: color.clamp(Vec3::ZERO, Vec3::ONE),
                    near: f.near,
                    far: f.far,
                })
        });
        vista
    }

    /// Convert to a classic [`SkyPortal`] descriptor so [`SkyPortalState::map`] activates the
    /// sky-portal shader path cleanly.
    #[must_use]
    pub fn as_sky_portal(&self) -> SkyPortal {
        SkyPortal {
            origin: self.portal_origin,
            fov: 90.0,
            fog: self.fog,
        }
    }
}

/// Active `.egw` / `sky_camera` scaled 3D skybox vista state (#147).
#[derive(Resource, Debug, Clone, Default, PartialEq)]
pub struct Skybox3dVistaState {
    /// Currently loaded 3D skybox vista, if any.
    pub active: Option<EgwSkybox3dVista>,
}

impl Skybox3dVistaState {
    /// Activate a scaled 3D skybox vista for the current map.
    pub fn set(&mut self, vista: EgwSkybox3dVista) {
        self.active = Some(vista);
    }

    /// Clear the active 3D skybox vista (map unload / classic BSP load).
    pub fn clear(&mut self) {
        self.active = None;
    }
}

/// Sanitize a 3D skybox parallax scale into `0.0..=1.0` (`0.0` = classic rotation-only).
#[inline]
#[must_use]
pub fn sanitize_portal_scale(scale: f32) -> f32 {
    if scale.is_finite() {
        scale.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Compute the sky-portal camera position in native id Tech 3 Z-up space using exact Source-style
/// parallax math (#147):
///
/// `portal_cam_et = portal_origin + (main_cam_et - world_origin) * scale`
///
/// When `scale == 0.0` (classic W:ET `props_skyportal` / `CS_SKYBOXORG`), returns `portal_origin`
/// bit-identically with zero translation parallax.
#[inline]
#[must_use]
pub fn compute_portal_camera_pos_et(
    portal_origin: Vec3,
    world_origin: Vec3,
    scale: f32,
    main_cam_et: Vec3,
) -> Vec3 {
    let s = sanitize_portal_scale(scale);
    if s == 0.0 || !main_cam_et.is_finite() || !world_origin.is_finite() {
        return portal_origin;
    }
    portal_origin + (main_cam_et - world_origin) * s
}

/// Compute the Bevy Y-up [`Transform`] for [`SkyPortalCamera`] from the main camera's transform,
/// applying optional parallax translation and optional ET Euler `rotation_deg` offset (#147).
#[must_use]
pub fn compute_portal_camera_transform(
    portal_origin: Vec3,
    world_origin: Vec3,
    scale: f32,
    rotation_deg: Vec3,
    main_transform: &Transform,
) -> Transform {
    let main_cam_et = bevy_to_et_pos(main_transform.translation);
    let portal_pos_et =
        compute_portal_camera_pos_et(portal_origin, world_origin, scale, main_cam_et);
    let rotation = if rotation_deg.is_finite() && rotation_deg.length_squared() > 1e-8 {
        et_angles_to_bevy_quat(rotation_deg) * main_transform.rotation
    } else {
        main_transform.rotation
    };
    Transform::from_translation(et_to_bevy_pos(portal_pos_et)).with_rotation(rotation)
}

/// Quality-scaled render target scale for [`SkyPortalCamera`] (#147).
///
/// Classic W:ET `props_skyportal` maps (`!has_3d_vista`) always use [`SKY_PORTAL_TARGET_SCALE`]
/// (`0.5`). Scaled 3D skybox vistas step up resolution on higher presets (`0.5` Classic/Off ->
/// `0.65` Low -> `0.75` High/ET Gold -> `1.0` Ultra) so distant mountain silhouettes stay crisp.
#[must_use]
pub fn sky_portal_target_scale(settings: Option<&RenderSettings>, has_3d_vista: bool) -> f32 {
    if !has_3d_vista {
        return SKY_PORTAL_TARGET_SCALE;
    }
    let Some(settings) = settings else {
        return 0.75;
    };
    if settings.preset == VisualPreset::Classic {
        return SKY_PORTAL_TARGET_SCALE;
    }
    match settings.overrides.shadow_quality {
        Some(0) => SKY_PORTAL_TARGET_SCALE,
        Some(1) => 0.65,
        Some(3..) => 1.0,
        None | Some(2) => 0.75,
    }
}

/// Physical size of the sky-portal render target for a window of physical size `window` at
/// `target_scale`, aspect-preserving and capped at `max_size`.
#[must_use]
pub fn portal_target_size_scaled(window: UVec2, target_scale: f32, max_size: UVec2) -> UVec2 {
    let w = window.x.max(1) as f32;
    let h = window.y.max(1) as f32;
    let desired = if target_scale.is_finite() {
        target_scale.clamp(0.25, 1.0)
    } else {
        SKY_PORTAL_TARGET_SCALE
    };
    let scale = desired
        .min(max_size.x.max(1) as f32 / w)
        .min(max_size.y.max(1) as f32 / h);
    UVec2::new(
        ((w * scale).round() as u32).max(1),
        ((h * scale).round() as u32).max(1),
    )
}

/// Physical size of the sky-portal render target for a `window` of physical size `window`:
/// [`SKY_PORTAL_TARGET_SCALE`] of it, aspect-preserving, capped at [`SKY_PORTAL_TARGET_MAX`].
#[cfg(test)]
#[must_use]
pub(super) fn portal_target_size(window: UVec2) -> UVec2 {
    portal_target_size_scaled(window, SKY_PORTAL_TARGET_SCALE, SKY_PORTAL_TARGET_MAX)
}

/// Clone `main_projection` and apply optional finite miniature clip-plane overrides (`clip_near`,
/// `clip_far`) for a 3D skybox vista camera (#147).
#[must_use]
pub fn apply_portal_clip_overrides(
    main_projection: &Projection,
    clip_near: Option<f32>,
    clip_far: Option<f32>,
) -> Projection {
    let mut proj = main_projection.clone();
    if let Projection::Perspective(persp) = &mut proj {
        if let Some(near) = clip_near
            && near.is_finite()
            && near > 0.0
        {
            persp.near = near;
        }
        if let Some(far) = clip_far
            && far.is_finite()
            && far > persp.near
        {
            persp.far = far;
        }
    }
    proj
}

/// Spawn or update an unshadowed directional sunlight on [`SKY_PORTAL_SCENE_LAYER`] matching the
/// playable map's [`EgwSunLight`] so miniature 3D skybox vistas receive consistent illumination
/// without touching layer 0 or allocating CSM shadow cascades (#147).
pub fn spawn_or_sync_sky_portal_sun<F: bevy::ecs::query::QueryFilter>(
    commands: &mut Commands,
    existing: &mut Query<(Entity, &mut DirectionalLight, &mut Transform), F>,
    sun_direction_et: Vec3,
    sun_color: Color,
    illuminance: f32,
) {
    let toward_sun_et = if sun_direction_et.is_finite() && sun_direction_et.length_squared() > 1e-12
    {
        -sun_direction_et.normalize()
    } else {
        -Vec3::from_array(EgwSunLight::default().direction).normalize()
    };
    let transform = sun_transform_from_zup_dir(toward_sun_et);
    let safe_lux = if illuminance.is_finite() {
        illuminance.max(0.0)
    } else {
        1_600.0
    };

    if let Some((_, mut light, mut tf)) = existing.iter_mut().next() {
        light.color = sun_color;
        light.illuminance = safe_lux;
        light.shadow_maps_enabled = false;
        light.affects_lightmapped_mesh_diffuse = false;
        *tf = transform;
    } else {
        commands.spawn((
            Name::new("SkyPortalSunLight"),
            MapEntity,
            SkyPortalSunLight,
            DirectionalLight {
                color: sun_color,
                illuminance: safe_lux,
                shadow_maps_enabled: false,
                affects_lightmapped_mesh_diffuse: false,
                ..default()
            },
            transform,
            RenderLayers::layer(SKY_PORTAL_SCENE_LAYER),
        ));
    }
}

/// Spawn one visual-only miniature 3D skybox vista mesh strictly on [`SKY_PORTAL_SCENE_LAYER`]
/// with shadow casting/receiving disabled so it never interacts with playable terrain shadows or
/// collision (#147).
pub fn spawn_sky_portal_vista_mesh(
    commands: &mut Commands,
    mesh: Handle<Mesh>,
    material: Handle<StandardMaterial>,
    transform: Transform,
) -> Entity {
    commands
        .spawn((
            Name::new("SkyPortalVistaMesh"),
            MapEntity,
            SkyPortalVistaMesh,
            Mesh3d(mesh),
            MeshMaterial3d(material),
            transform,
            NotShadowCaster,
            NotShadowReceiver,
            NoFrustumCulling,
            RenderLayers::layer(SKY_PORTAL_SCENE_LAYER),
        ))
        .id()
}

pub(super) fn portal_distance_fog(fog: SkyPortalFog) -> DistanceFog {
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
    vista_state: Option<Res<Skybox3dVistaState>>,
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
    let active_vista = portal_state
        .server
        .is_none()
        .then(|| vista_state.as_deref().and_then(|v| v.active.as_ref()))
        .flatten();
    let portal = portal_state
        .effective()
        .or_else(|| active_vista.map(EgwSkybox3dVista::as_sky_portal))
        .filter(|_| cvars.sky_portal && !cvars.fast_sky && state.main_material.is_some());
    let Some(portal) = portal else {
        if let Some(entity) = state.portal_camera.take() {
            commands.entity(entity).try_despawn();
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

    // (Re)create the render target: classic portals stay at half window size; scaled 3D skybox
    // vistas scale with graphics quality so distant horizon mountain silhouettes remain crisp.
    let window = windows.iter().next().map_or(UVec2::new(1280, 720), |w| {
        UVec2::new(w.physical_width().max(1), w.physical_height().max(1))
    });
    let has_3d_vista = active_vista.is_some();
    let target_scale = sky_portal_target_scale(settings.as_deref(), has_3d_vista);
    let target_max = if has_3d_vista {
        SKY_PORTAL_VISTA_TARGET_MAX
    } else {
        SKY_PORTAL_TARGET_MAX
    };
    let size = portal_target_size_scaled(window, target_scale, target_max);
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
            commands.entity(entity).try_despawn();
        }
    }
    if state.portal_target.is_none() {
        return;
    }

    let (world_origin, parallax_scale, rotation_deg, clip_near, clip_far) = match active_vista {
        Some(v) => (
            v.world_origin,
            v.scale,
            v.rotation_deg,
            v.clip_near,
            v.clip_far,
        ),
        None => (Vec3::ZERO, 0.0, Vec3::ZERO, None, None),
    };
    let transform = compute_portal_camera_transform(
        portal.origin,
        world_origin,
        parallax_scale,
        rotation_deg,
        main_transform,
    );
    let desired_projection = apply_portal_clip_overrides(main_projection, clip_near, clip_far);

    if let Some(entity) = state.portal_camera
        && let Ok((mut cam_tf, mut projection)) = portal_cameras.get_mut(entity)
    {
        if *cam_tf != transform {
            *cam_tf = transform;
        }
        // Follow the main view's FOV and effective clip planes; the aspect ratio is the portal
        // target's own (Bevy derives it from the scaled target). Compare before writing so steady
        // state never trips change detection.
        let stale = match (&*projection, &desired_projection) {
            (Projection::Perspective(cur), Projection::Perspective(want)) => {
                cur.fov != want.fov || cur.near != want.near || cur.far != want.far
            }
            (cur, want) => !projections_equal(cur, want),
        };
        if stale {
            match (&mut *projection, &desired_projection) {
                (Projection::Perspective(cur), Projection::Perspective(want)) => {
                    cur.fov = want.fov;
                    cur.near = want.near;
                    cur.far = want.far;
                }
                (cur, want) => *cur = want.clone(),
            }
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
        if vista_state.as_ref().is_some_and(|v| v.is_changed()) {
            match active_vista {
                Some(v) => {
                    commands.entity(entity).insert(AmbientLight {
                        color: v.ambient_color,
                        brightness: v.ambient_brightness,
                        affects_lightmapped_meshes: false,
                    });
                }
                None => {
                    commands.entity(entity).remove::<AmbientLight>();
                }
            }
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
        desired_projection,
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
    if let Some(v) = active_vista {
        ec.insert(AmbientLight {
            color: v.ambient_color,
            brightness: v.ambient_brightness,
            affects_lightmapped_meshes: false,
        });
    }
    state.portal_fog_applied = Some(portal.fog);
    state.portal_camera = Some(ec.id());
    tracing::info!(
        origin = ?portal.origin,
        scale = parallax_scale,
        "sky portal camera enabled"
    );
}

pub(super) fn projections_equal(a: &Projection, b: &Projection) -> bool {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::presets::GraphicsOverrides;

    #[test]
    fn classic_zero_scale_portal_has_zero_parallax() {
        let portal_origin = Vec3::new(128.0, -256.0, 512.0);
        let world_origin = Vec3::new(1000.0, 2000.0, 0.0);
        let main_cam_et = Vec3::new(16_384.0, -8_192.0, 640.0);

        let pos = compute_portal_camera_pos_et(portal_origin, world_origin, 0.0, main_cam_et);
        assert_eq!(pos, portal_origin);

        let main_tf = Transform::from_translation(et_to_bevy_pos(main_cam_et))
            .with_rotation(Quat::from_rotation_y(0.75));
        let portal_tf =
            compute_portal_camera_transform(portal_origin, world_origin, 0.0, Vec3::ZERO, &main_tf);
        assert_eq!(portal_tf.translation, et_to_bevy_pos(portal_origin));
        assert_eq!(portal_tf.rotation, main_tf.rotation);
    }

    #[test]
    fn scaled_3d_skybox_applies_source_parallax_and_zup_conversion() {
        let portal_origin = Vec3::new(10.0, 20.0, 30.0);
        let world_origin = Vec3::new(1600.0, -3200.0, 0.0);
        let main_cam_et = Vec3::new(3200.0, -1600.0, 320.0);

        // 1:16 scale (0.0625): delta (1600, 1600, 320) * 0.0625 = (100, 100, 20).
        let pos_16 = compute_portal_camera_pos_et(portal_origin, world_origin, 0.0625, main_cam_et);
        assert!((pos_16 - Vec3::new(110.0, 120.0, 50.0)).length() < 1e-4);

        // 1:64 scale (0.015625): delta (1600, 1600, 320) * 0.015625 = (25, 25, 5).
        let pos_64 =
            compute_portal_camera_pos_et(portal_origin, world_origin, 0.015_625, main_cam_et);
        assert!((pos_64 - Vec3::new(35.0, 45.0, 35.0)).length() < 1e-4);

        // Verify round-trip Bevy Y-up transform matches ET Z-up parallax position.
        let main_tf = Transform::from_translation(et_to_bevy_pos(main_cam_et));
        let portal_tf = compute_portal_camera_transform(
            portal_origin,
            world_origin,
            0.0625,
            Vec3::ZERO,
            &main_tf,
        );
        assert!((portal_tf.translation - et_to_bevy_pos(pos_16)).length() < 1e-4);

        // Non-finite scale degrades safely to 0.0 (rotation-only).
        assert_eq!(
            compute_portal_camera_pos_et(portal_origin, world_origin, f32::NAN, main_cam_et),
            portal_origin
        );
    }

    #[test]
    fn portal_clip_overrides_apply_only_valid_miniature_bounds() {
        let base = Projection::Perspective(PerspectiveProjection {
            near: 4.0,
            far: 65_536.0,
            ..default()
        });

        let overridden = apply_portal_clip_overrides(&base, Some(0.5), Some(8_192.0));
        match overridden {
            Projection::Perspective(p) => {
                assert!((p.near - 0.5).abs() < 1e-6);
                assert!((p.far - 8_192.0).abs() < 1e-6);
            }
            _ => panic!("expected perspective projection"),
        }

        // Invalid negative/inverted bounds are ignored gracefully.
        let invalid = apply_portal_clip_overrides(&base, Some(-2.0), Some(2.0));
        match invalid {
            Projection::Perspective(p) => {
                assert!((p.near - 4.0).abs() < 1e-6);
                assert!((p.far - 65_536.0).abs() < 1e-6);
            }
            _ => panic!("expected perspective projection"),
        }
    }

    #[test]
    fn sky_portal_target_scale_scales_with_quality_for_3d_vista_only() {
        let classic = RenderSettings {
            preset: VisualPreset::Classic,
            ..default()
        };
        let low = RenderSettings {
            preset: VisualPreset::EtGold,
            overrides: GraphicsOverrides {
                shadow_quality: Some(1),
                ..default()
            },
            ..default()
        };
        let high = RenderSettings::default();
        let ultra = RenderSettings {
            preset: VisualPreset::EtGold,
            overrides: GraphicsOverrides {
                shadow_quality: Some(3),
                ..default()
            },
            ..default()
        };

        // Classic props_skyportal always remains at 0.5 regardless of preset.
        assert_eq!(sky_portal_target_scale(Some(&ultra), false), 0.5);

        // 3D skybox vistas step up resolution on higher quality tiers.
        assert_eq!(sky_portal_target_scale(Some(&classic), true), 0.5);
        assert_eq!(sky_portal_target_scale(Some(&low), true), 0.65);
        assert_eq!(sky_portal_target_scale(Some(&high), true), 0.75);
        assert_eq!(sky_portal_target_scale(Some(&ultra), true), 1.0);

        let win = UVec2::new(1920, 1080);
        assert_eq!(
            portal_target_size_scaled(win, 1.0, SKY_PORTAL_VISTA_TARGET_MAX),
            UVec2::new(1920, 1080)
        );
        assert_eq!(
            portal_target_size_scaled(UVec2::new(3840, 2160), 1.0, SKY_PORTAL_VISTA_TARGET_MAX),
            UVec2::new(2560, 1440)
        );
    }

    #[test]
    fn egw_skybox_3d_companion_populates_vista_and_sky_portal() {
        let companion = EgwSkybox3d {
            version: etgold_bsp::EGW_SKYBOX_3D_FORMAT_VERSION,
            model: "models/valley/vista_ring.glb".to_owned(),
            scale: 0.0625,
            world_origin: [512.0, -256.0, 0.0],
            portal_origin: [16.0, 32.0, 8.0],
            rotation_deg: [0.0, 45.0, 0.0],
            clip_near: Some(0.5),
            clip_far: Some(12_000.0),
            fog: Some(etgold_bsp::EgwSkybox3dFog {
                color: [0.55, 0.65, 0.78],
                near: 128.0,
                far: 4_096.0,
            }),
        };
        let sun = EgwSunLight {
            direction: [0.0, 0.0, -1.0],
            color: [1.0, 0.9, 0.8],
            intensity: 2.0,
            ambient: [0.2, 0.25, 0.35],
        };
        let vista = EgwSkybox3dVista::from_egw_skybox(&companion, &sun, 1.5, 900.0);
        assert_eq!(vista.model_path, "models/valley/vista_ring.glb");
        assert_eq!(vista.scale, 0.0625);
        assert_eq!(vista.world_origin, Vec3::new(512.0, -256.0, 0.0));
        assert_eq!(vista.portal_origin, Vec3::new(16.0, 32.0, 8.0));
        assert_eq!(vista.rotation_deg, Vec3::new(0.0, 45.0, 0.0));
        assert_eq!(vista.clip_near, Some(0.5));
        assert_eq!(vista.clip_far, Some(12_000.0));
        assert!((vista.sun_illuminance - 4_800.0).abs() < 1e-3);
        assert_eq!(vista.ambient_brightness, 900.0);

        let portal = vista.as_sky_portal();
        assert_eq!(portal.origin, Vec3::new(16.0, 32.0, 8.0));
        let fog = portal.fog.expect("portal fog preserved");
        assert_eq!(fog.near, 128.0);
        assert_eq!(fog.far, 4_096.0);
    }
}
