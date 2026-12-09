//! W:ET skies and sky portals.
//!
//! - [`SkyMaterial`] (`q3_sky.wgsl`) renders the map's sky shader analytically from the view
//!   direction: `skyParms` farbox (6 faces packed into a 3×2 atlas), curved cloud-dome stages
//!   with their `tcMod scale/scroll/transform`, `blendFunc` and `rgbGen`, `skyfogvars` fog and
//!   `r_fastsky`. A huge inward-facing cube follows the camera, so world geometry always
//!   occludes it; sky BSP faces of the map's main sky shader stay skipped. The main view's sky
//!   idles while no sky cluster is in its PVS (ET only draws the sky for visible sky polygons).
//! - Per-surface skies: every other sky shader is drawn on its own BSP sky faces (e.g. a
//!   skybox room's sky next to the world sky), with the same material. Their vertices are
//!   pushed out along the view rays ([`SKY_FLAG_RADIAL`]), so like ET's `glDepthRange(1, 1)`
//!   sky they never hide geometry in front of the face, yet win over the cube where visible.
//!   ET draws the sky at the far plane, so sky brushes do not occlude geometry behind them
//!   either (`tr_sky.c`).
//! - Multiview PIPs draw a view-centred cube ([`SKY_FLAG_VIEW_CENTRED`],
//!   [`SKY_MULTIVIEW_LAYER`]) with the plain sky shader instead of the main view's (portal) sky.
//! - Sky portals: a `props_skyportal` entity (offline) or `CS_SKYBOXORG` (server) enables a
//!   [`SkyPortalCamera`] rendering the portal scene from the portal origin with the main view's
//!   rotation into a half-resolution image (HDR unless the preset is SDR), which the main sky
//!   samples in screen space. The portal camera only renders [`SKY_PORTAL_SCENE_LAYER`] (the
//!   world content its own PVS reaches, see `pvs_visibility_system`), casts no sun shadow
//!   cascades and idles while no sky surface is in the main view's PVS.
//!
//! Bridge API: the [`SkyPortalState`] resource —
//! [`SkyPortalState::set_from_configstring`] for `CS_SKYBOXORG` (= 19), and
//! [`SkyPortalState::clear_server`] on disconnect.

use std::sync::Arc;

use bevy::asset::uuid_handle;
use bevy::camera::visibility::{NoFrustumCulling, RenderLayers};
use bevy::light::{NotShadowCaster, NotShadowReceiver};
use bevy::prelude::*;
use etgold_shader::{AlphaGen, RgbGen, ShaderDef, ShaderStage};

use super::bsp_loader::{LoadedMapAssets, MapVfsResource, TextureCache};
use super::image_quality::RenderCvarState;
use super::lighting::MapEntity;
use super::material::{Q3_LAYER_ACTIVE, is_cpu_wave, stage_color_mod};

mod material;
mod ocean_material;
mod portal;
#[cfg(test)]
mod tests;

use material::{
    BuiltSky, build_sky_material, inward_cube_mesh, remap_sky_shader, secondary_sky_faces,
    sky_faces_mesh,
};
pub use material::{
    PrefetchedSkyFarbox, SkyMaterial, SkyUniform, prefetch_sky_farbox, select_sky_shader,
    sky_cloud_stages,
};
pub use ocean_material::{
    SKY_OCEAN_SHADER_HANDLE, SKY_OCEAN_SHADER_SOURCE, SkyOceanExtension, SkyOceanMaterial,
    SkyOceanMaterialPlugin, SkyOceanUniform, is_skybox_ocean_material_name,
    register_sky_ocean_shader, spawn_sky_portal_ocean_mesh, sync_sky_ocean_materials_system,
};
pub use portal::{
    DEFAULT_SKYBOX_3D_CLIP_FAR, DEFAULT_SKYBOX_3D_CLIP_NEAR, EgwSkybox3dVista,
    SKY_PORTAL_VISTA_TARGET_MAX, SkyPortal, SkyPortalCamera, SkyPortalFog, SkyPortalState,
    SkyPortalSunLight, SkyPortalVistaMesh, Skybox3dVistaState, apply_portal_clip_overrides,
    compute_portal_camera_pos_et, compute_portal_camera_transform, portal_target_size_scaled,
    sanitize_portal_scale, sky_portal_target_scale, spawn_or_sync_sky_portal_sun,
    spawn_sky_portal_vista_mesh, update_sky_portal_camera_system,
};

/// Stable handle of the embedded `q3_sky.wgsl` shader.
pub const Q3_SKY_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-000000001102");

/// Embedded sky shader source (WESL).
pub const Q3_SKY_SHADER_SOURCE: &str = include_str!("../../assets/shaders/q3_sky.wgsl");

/// Number of sky shader stages composited on the cloud dome.
const SKY_MAX_LAYERS: usize = 3;
/// Sky flag: a farbox atlas is bound.
const SKY_FLAG_FARBOX: u32 = 1 << 0;
/// Sky flag: show the sky-portal render instead of the sky.
const SKY_FLAG_PORTAL: u32 = 1 << 1;
/// Sky flag: `r_fastsky` flat colour.
const SKY_FLAG_FAST: u32 = 1 << 2;
/// Sky flag: `skyfogvars` fog.
const SKY_FLAG_FOG: u32 = 1 << 3;
/// Sky flag: opt-in Visual Lab atmospheric horizon blending & `q3map_sun` halo.
pub const SKY_FLAG_EXP_ATMOSPHERE: u32 = 1 << 4;
/// Sky flag: in-shader `r_gamma` / `r_intensity` grading for SDR (Classic) cameras, matching
/// `Q3_FLAG_SDR_GRADING` on world surfaces ([`RenderSettings::sdr_shader_grading`]).
///
/// [`RenderSettings::sdr_shader_grading`]: super::presets::RenderSettings::sdr_shader_grading
const SKY_FLAG_SDR_GRADING: u32 = 1 << 5;
/// `skyParms` nearbox (inner box) composited over the cloud layers (`DrawSkyBoxInner`).
const SKY_FLAG_NEARBOX: u32 = 1 << 6;
/// Vertex placement of BSP sky faces: vertices are pushed out along their view rays to at
/// least [`SKY_FACE_RADIUS`], keeping the face's screen coverage while never drawing nearer than
/// the face (ET's sky never occludes, `glDepthRange(1, 1)`) and staying in front of the cube.
const SKY_FLAG_RADIAL: u32 = 1 << 7;
/// Vertex placement of the multiview sky cube: the unit cube is centred on the current
/// view at [`SKY_VIEW_RADIUS`], so one cube serves every PIP camera.
const SKY_FLAG_VIEW_CENTRED: u32 = 1 << 8;
/// Sky flag: initialize sky colour to `sky.fog.rgb` instead of black when the sky shader has
/// no farbox, nearbox, active cloud stages, or `skyfogvars` (e.g. stock `railgun`'s
/// `textures/mp_railgun/sky`), matching W:ET's `RB_BeginDrawingView` clearing to the active
/// global fog colour.
const SKY_FLAG_CLEAR_FOG: u32 = 1 << 9;
/// Sky flag: render a detailed procedural lunar disc (maria, craters, limb darkening, star
/// occlusion, and cool lunar corona) instead of a flat solar halo on night/moonlit maps.
const SKY_FLAG_MOON: u32 = 1 << 10;

/// Render layer of `.egw` / `sky_camera` standalone 3D vista meshes and portal sunlight,
/// isolated from [`SKY_PORTAL_SCENE_LAYER`] so playable `.egw` brushes, cabinets, and flags
/// (which have no BSP PVS to cull them from layer 23) never leak into the 3D skybox vista.
pub const SKY_PORTAL_VISTA_LAYER: usize = 19;
/// Render layer of the main view's sky (seen only by non-portal cameras).
pub const SKY_MAIN_LAYER: usize = 21;
/// Render layer of the portal scene's sky (seen only by the portal camera).
const SKY_PORTAL_LAYER: usize = 22;
/// Render layer of world content inside a classic BSP `props_skyportal` camera's PVS.
pub const SKY_PORTAL_SCENE_LAYER: usize = 23;
/// Render layer of the multiview PIP cameras' sky.
pub const SKY_MULTIVIEW_LAYER: usize = 25;

/// Half extent of the camera-following sky cube on stock IBSP maps (inside the infinite reverse-Z
/// frustum and beyond any stock map's playable distance).
const SKY_CUBE_HALF_EXTENT: f32 = 24_000.0;

/// Minimum half extent of the camera-following sky cube on `.egw` open-world maps (#139).
/// Exceeds [`super::freecam::MAX_WORLD_CAMERA_FAR`] (`131_072`) so elevated overview cameras
/// on 49k+ maps (e.g. Iron Valley `(-24000, -20000, 6000) -> (0, 0, 0)`) never have distant
/// terrain occluded by the sky cube inside Bevy's infinite reverse-Z frustum.
pub(crate) const EGW_SKY_CUBE_HALF_EXTENT: f32 = 140_000.0;

/// Minimum view distance of [`SKY_FLAG_RADIAL`] sky-face vertices (inside the sky cube, whose
/// nearest point is at least [`SKY_CUBE_HALF_EXTENT`] away). Mirrored in `q3_sky.wgsl`.
pub const SKY_FACE_RADIUS: f32 = SKY_CUBE_HALF_EXTENT * 0.95;

/// View distance of [`SKY_FLAG_VIEW_CENTRED`] cube corners (its face centres stay beyond any
/// stock map's extent). Mirrored in `q3_sky.wgsl`.
const SKY_VIEW_RADIUS: f32 = 200_000.0;

// Face skies stay in front of the cube; the `.egw` sky cube stays behind the max camera far
// clip plane; the view-centred cube's face centres (`SKY_VIEW_RADIUS / sqrt(3)`) stay beyond
// any stock map coordinate.
const _: () = assert!(SKY_FACE_RADIUS < SKY_CUBE_HALF_EXTENT);
const _: () = assert!(EGW_SKY_CUBE_HALF_EXTENT > super::freecam::MAX_WORLD_CAMERA_FAR);
const _: () = assert!(SKY_VIEW_RADIUS * 0.57 > 65_536.0);

/// Resolves the half extent of the camera-following sky cube for the active map and camera far
/// plane (#139).
///
/// Stock IBSP maps keep [`SKY_CUBE_HALF_EXTENT`] (`24_000`). Large `.egw` worlds (and any view
/// whose far clip plane exceeds [`super::freecam::DEFAULT_CAMERA_FAR`]) expand the sky cube
/// behind the farthest visible world geometry so distant terrain is never clipped.
#[must_use]
pub(crate) fn sky_cube_half_extent(
    loaded_map: Option<&LoadedMapAssets>,
    camera_far: Option<f32>,
) -> f32 {
    let is_egw = loaded_map.is_some_and(|m| m.egw.is_some());
    let far_margin = camera_far
        .filter(|f| f.is_finite() && *f > 0.0)
        .map_or(0.0, |f| f * 1.1);
    if is_egw {
        let world_diag_margin = loaded_map
            .and_then(|m| m.egw.as_deref())
            .map_or(0.0, |egw| {
                let mins = glam::Vec3::from_array(egw.manifest.world_mins);
                let maxs = glam::Vec3::from_array(egw.manifest.world_maxs);
                let span = (maxs - mins).abs();
                if span.is_finite() {
                    span.length() * 1.15
                } else {
                    0.0
                }
            });
        EGW_SKY_CUBE_HALF_EXTENT
            .max(far_margin)
            .max(world_diag_margin)
    } else if camera_far.is_some_and(|f| f.is_finite() && f > super::freecam::DEFAULT_CAMERA_FAR) {
        SKY_CUBE_HALF_EXTENT.max(far_margin)
    } else {
        SKY_CUBE_HALF_EXTENT
    }
}

/// Which camera draws a [`SkySurface`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkyView {
    /// Main view ([`SKY_MAIN_LAYER`]; shows the sky-portal render in portal mode).
    Main,
    /// Sky-portal camera ([`SKY_PORTAL_LAYER`]): the portal scene's own sky.
    Portal,
    /// Multiview PIP cameras ([`SKY_MULTIVIEW_LAYER`]): the plain sky shader.
    Multiview,
}

/// A sky mesh: a sky cube or the BSP sky faces of a secondary sky shader.
#[derive(Component, Debug, Clone)]
pub struct SkySurface {
    /// Camera drawing this sky.
    pub view: SkyView,
    /// `true` for the cubes following their camera ([`SkyView::Main`] / [`SkyView::Portal`]);
    /// BSP sky faces stay in place and the multiview cube is centred in the vertex shader.
    pub follow_camera: bool,
    /// Cloud stages, for per-frame CPU `rgbGen` / `alphaGen` `noise` evaluation (other waves
    /// run on the GPU).
    pub stages: Vec<ShaderStage>,
    /// `animMap` cloud layers and their frames, swapped by [`update_sky_system`].
    pub anim_frames: Vec<SkyAnimLayer>,
}

/// One `animMap` cloud layer of a [`SkySurface`].
#[derive(Debug, Clone)]
pub struct SkyAnimLayer {
    /// Cloud layer index (`0..SKY_MAX_LAYERS`).
    pub layer: usize,
    /// `animMap` frames per second.
    pub frequency: f32,
    /// Loaded frames.
    pub frames: Vec<Handle<Image>>,
}

/// Runtime sky resources of the loaded map.
#[derive(Resource, Debug, Default)]
pub struct SkyRenderState {
    /// Sky material of the main view.
    pub main_material: Option<Handle<SkyMaterial>>,
    /// Sky material of the portal view.
    pub portal_material: Option<Handle<SkyMaterial>>,
    /// HDR render target of the portal camera.
    pub portal_target: Option<Handle<Image>>,
    /// Size of [`Self::portal_target`].
    pub portal_target_size: UVec2,
    /// Portal camera entity.
    pub portal_camera: Option<Entity>,
    /// Portal fog last applied to the portal camera.
    portal_fog_applied: Option<Option<SkyPortalFog>>,
    /// Whether [`Self::portal_target`] is an HDR (`Rgba16Float`) target.
    portal_target_hdr: bool,
    /// Pending window-resized portal target `(size, first_seen_secs)` for resize debouncing.
    portal_resize_pending: Option<(UVec2, f64)>,
    /// Set by `pvs_visibility_system` while no sky surface is potentially visible from the main
    /// view; the portal camera idles (`Camera::is_active = false`) meanwhile.
    pub sky_pvs_culled: bool,
}

/// Current frame of an `animMap` stage at `time_sec` (`RB_BindAnimatedImage`:
/// `floor(time * frequency) % frames`).
#[must_use]
pub fn anim_map_frame(time_sec: f32, frequency: f32, frames: usize) -> usize {
    if frames == 0 {
        return 0;
    }
    let index = (time_sec * frequency).floor();
    if !index.is_finite() || index < 0.0 {
        return 0;
    }
    (index as u64 % frames as u64) as usize
}

/// Spawns the sky whenever a new BSP is loaded, and rebuilds it when a shader remap
/// (`CS_SHADERSTATE` / `remapShader`) swaps a sky shader:
///
/// - the map's main sky shader ([`select_sky_shader`]) on camera-following cubes for the main
///   and portal views, plus a view-centred cube for the multiview PIPs;
/// - every other sky shader on its own BSP sky faces, per view, so maps mixing sky
///   shaders draw each one where its sky polygons are.
#[allow(clippy::too_many_arguments)]
pub fn spawn_map_sky_system(
    mut commands: Commands,
    loaded_map: Res<LoadedMapAssets>,
    remaps: Option<Res<crate::render::shader_remap::ShaderRemapState>>,
    existing: Query<Entity, With<SkySurface>>,
    mut sky_shader: Local<Option<String>>,
    mut map_sky: Local<Option<(ShaderDef, Vec<(ShaderDef, Vec<usize>)>)>>,
    vfs_res: Option<Res<MapVfsResource>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut images: ResMut<Assets<Image>>,
    mut sky_materials: ResMut<Assets<SkyMaterial>>,
    mut texture_cache: ResMut<TextureCache>,
    mut sky_state: ResMut<SkyRenderState>,
    mut portal_state: ResMut<SkyPortalState>,
    mut prefetched: Option<ResMut<PrefetchedSkyFarbox>>,
    mut last_bsp: Local<Option<usize>>,
) {
    let remaps_changed = remaps.as_ref().is_some_and(|r| r.is_changed());
    if !loaded_map.is_changed() && !remaps_changed {
        return;
    }
    let (Some(bsp), Some(vfs_res)) = (loaded_map.bsp.as_ref(), vfs_res) else {
        return;
    };
    let ptr = Arc::as_ptr(bsp) as usize;
    let new_map = *last_bsp != Some(ptr);
    if new_map {
        // ETGold Worlds have no sky faces: their worldspawn `sky` key names the shader (#138).
        let egw_sky = || {
            loaded_map
                .egw
                .is_some()
                .then(|| egw_worldspawn_sky_shader(bsp, &vfs_res.shaders))
                .flatten()
        };
        *map_sky = select_sky_shader(bsp, &vfs_res.shaders)
            .or_else(egw_sky)
            .map(|primary| {
                let secondary = secondary_sky_faces(bsp, &vfs_res.shaders, &primary.name);
                (primary, secondary)
            });
    }
    // The sky shaders actually drawn: the map's skies, through active remaps.
    let remaps_ref = remaps.as_deref();
    let resolved = map_sky.clone().map(|(primary, secondary)| {
        let primary = remap_sky_shader(primary, remaps_ref, &vfs_res.shaders);
        let secondary: Vec<(ShaderDef, Vec<usize>)> = secondary
            .into_iter()
            .map(|(def, faces)| (remap_sky_shader(def, remaps_ref, &vfs_res.shaders), faces))
            .collect();
        (primary, secondary)
    });
    let resolved_name = resolved.as_ref().map(|(primary, secondary)| {
        let mut key = primary.name.to_ascii_lowercase();
        for (def, _) in secondary {
            key.push('|');
            key.push_str(&def.name.to_ascii_lowercase());
        }
        key
    });
    if !new_map && *sky_shader == resolved_name {
        return;
    }
    *last_bsp = Some(ptr);
    *sky_shader = resolved_name;
    if !new_map {
        // A remap swapped a sky: replace the skies (map entities go with the map anyway).
        for entity in &existing {
            commands.entity(entity).try_despawn();
        }
    }

    portal_state.map = bsp
        .entities
        .iter()
        .find(|e| {
            e.classname()
                .is_some_and(|c| c.eq_ignore_ascii_case("props_skyportal"))
        })
        .and_then(SkyPortal::from_entity);
    sky_state.main_material = None;
    sky_state.portal_material = None;

    let Some((def, secondary)) = resolved else {
        tracing::info!("map has no sky shader; keeping clear colour");
        return;
    };

    let BuiltSky {
        material,
        stages,
        anim_frames,
    } = build_sky_material(
        &def,
        &vfs_res.vfs,
        &mut images,
        &mut texture_cache,
        prefetched.as_deref_mut(),
    );
    let params = material.params;
    let mut multiview_material = material.clone();
    multiview_material.params.flags |= SKY_FLAG_VIEW_CENTRED;
    let main = sky_materials.add(material.clone());
    let portal = sky_materials.add(material);
    let multiview = sky_materials.add(multiview_material);
    let mesh = meshes.add(inward_cube_mesh());

    let cube_half_extent = sky_cube_half_extent(Some(&loaded_map), None);
    for (view, handle, layer) in [
        (SkyView::Main, main.clone(), SKY_MAIN_LAYER),
        (SkyView::Portal, portal.clone(), SKY_PORTAL_LAYER),
        (SkyView::Multiview, multiview, SKY_MULTIVIEW_LAYER),
    ] {
        // The multiview cube is placed around each PIP view by the vertex shader.
        let scale = if view == SkyView::Multiview {
            1.0
        } else {
            cube_half_extent
        };
        commands.spawn((
            Name::new(match view {
                SkyView::Main => "Sky",
                SkyView::Portal => "SkyPortalViewSky",
                SkyView::Multiview => "SkyMultiviewSky",
            }),
            MapEntity,
            SkySurface {
                view,
                follow_camera: view != SkyView::Multiview,
                stages: stages.clone(),
                anim_frames: anim_frames.clone(),
            },
            Mesh3d(mesh.clone()),
            MeshMaterial3d(handle),
            Transform::from_scale(Vec3::splat(scale)),
            Visibility::Inherited,
            RenderLayers::layer(layer),
            NoFrustumCulling,
            NotShadowCaster,
            NotShadowReceiver,
        ));
    }

    // Other sky shaders: drawn on their own BSP sky faces.
    let mut secondary_names = Vec::new();
    for (sec_def, faces) in &secondary {
        let Some(face_mesh) = sky_faces_mesh(bsp, faces) else {
            continue;
        };
        let face_mesh = meshes.add(face_mesh);
        let built =
            build_sky_material(sec_def, &vfs_res.vfs, &mut images, &mut texture_cache, None);
        let mut material = built.material;
        material.params.flags |= SKY_FLAG_RADIAL;
        for (view, layer) in [
            (SkyView::Main, SKY_MAIN_LAYER),
            (SkyView::Portal, SKY_PORTAL_LAYER),
            (SkyView::Multiview, SKY_MULTIVIEW_LAYER),
        ] {
            commands.spawn((
                Name::new(format!("SkyFaces {}", sec_def.name)),
                MapEntity,
                SkySurface {
                    view,
                    follow_camera: false,
                    stages: built.stages.clone(),
                    anim_frames: built.anim_frames.clone(),
                },
                Mesh3d(face_mesh.clone()),
                MeshMaterial3d(sky_materials.add(material.clone())),
                Transform::IDENTITY,
                Visibility::Inherited,
                RenderLayers::layer(layer),
                NotShadowCaster,
                NotShadowReceiver,
            ));
        }
        secondary_names.push(sec_def.name.clone());
    }

    sky_state.main_material = Some(main);
    sky_state.portal_material = Some(portal);
    tracing::info!(
        sky = %def.name,
        farbox = (params.flags & SKY_FLAG_FARBOX) != 0,
        cloud_layers = stages.len(),
        cloud_height = params.params.y,
        sky_fog = (params.flags & SKY_FLAG_FOG) != 0,
        portal = portal_state.effective().is_some(),
        face_skies = ?secondary_names,
        "spawned map sky"
    );
}

/// Sky shader named by the worldspawn `sky` key of an ETGold World stand-in BSP (`.egw` maps
/// have no sky faces; e.g. `"sky" "textures/skies/sd_batterysky"`). Only scripted sky shaders
/// (`skyParms` / `surfaceparm sky`) qualify.
#[must_use]
pub fn egw_worldspawn_sky_shader(
    bsp: &etgold_bsp::BspMap,
    shaders: &etgold_shader::ShaderLibrary,
) -> Option<ShaderDef> {
    let name = bsp
        .entities
        .iter()
        .find(|e| {
            e.classname()
                .is_some_and(|c| c.eq_ignore_ascii_case("worldspawn"))
        })?
        .get("sky")?
        .trim();
    let def = shaders.get(name)?;
    if def.is_sky() {
        Some(def.clone())
    } else {
        tracing::warn!(sky = %name, "worldspawn sky key does not name a sky shader");
        None
    }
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

/// `PostUpdate` (after [`super::bsp_loader::pvs_visibility_system`] and
/// [`super::occlusion::update_world_view_occlusion_system`], before
/// `VisibilitySystems::VisibilityPropagate`): applies this frame's PVS and occlusion state to
/// main-view sky [`Visibility`] and [`SkyPortalCamera`] activation, eliminating the 1-frame
/// black-sky flash when stepping out of an indoor cluster.
pub fn sync_sky_visibility_and_portal_system(
    state: Res<SkyRenderState>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    occlusion: Option<Res<super::occlusion::WorldViewOcclusion>>,
    warmup: Option<Res<super::pipeline_warmup::PipelineWarmupState>>,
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
    let bsp_ptr = loaded_map
        .as_deref()
        .and_then(|m| m.bsp.as_ref())
        .map(|b| std::sync::Arc::as_ptr(b) as usize);
    let portal_warmup = warmup
        .as_deref()
        .is_some_and(|w| w.needs_sky_portal_camera(bsp_ptr));
    let wanted_active = portal_warmup || (!state.sky_pvs_culled && !occluded);
    if let Some(entity) = state.portal_camera
        && let Ok(mut camera) = portal_cameras.get_mut(entity)
        && camera.is_active != wanted_active
    {
        camera.is_active = wanted_active;
    }
}

/// Per-frame sky update: follow cameras, CPU `noise` wave stages, `r_fastsky`, portal mode,
/// SDR grading and opt-in Visual Lab horizon blending & `q3map_sun` halo.
///
/// `PostUpdate`, after the portal camera update and before transform propagation: the
/// sky cubes follow the cameras' current-frame `Transform`s (main and portal cameras are root
/// entities).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_sky_system(
    (time, clock): (Res<Time>, Option<Res<super::PresentationClock>>),
    cvars: Res<RenderCvarState>,
    state: Res<SkyRenderState>,
    (portal_state, vista_state): (Option<Res<SkyPortalState>>, Option<Res<Skybox3dVistaState>>),
    visual_lab: Option<Res<super::visual_lab::VisualLabConfig>>,
    cached_vl: Option<Res<super::visual_lab::CachedEffectiveVisualLab>>,
    vl_runtime: Option<Res<super::visual_lab::VisualLabRuntimeAssets>>,
    settings: Option<Res<super::presets::RenderSettings>>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    map_fog: Option<Res<crate::vfx::MapFogSettings>>,
    fog_state: Option<Res<super::fog::GlobalFogState>>,
    main_cameras: Query<
        (&Transform, Option<&Projection>),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    portal_cameras: Query<&Transform, (With<SkyPortalCamera>, With<Camera3d>)>,
    mut skies: Query<
        (&SkySurface, &mut Transform, &MeshMaterial3d<SkyMaterial>),
        Without<Camera3d>,
    >,
    mut materials: ResMut<Assets<SkyMaterial>>,
) {
    let elapsed = super::PresentationClock::resolve_elapsed_secs(clock.as_deref(), &time);
    let (main_pos, main_far) = main_cameras
        .iter()
        .next()
        .map_or((None, None), |(t, proj)| {
            (
                Some(t.translation),
                proj.and_then(super::freecam::perspective_far),
            )
        });
    let main_cube_scale = Vec3::splat(sky_cube_half_extent(loaded_map.as_deref(), main_far));
    let portal_pos = portal_cameras.iter().next().map(|t| t.translation);
    let portal_active = state.portal_camera.is_some() && state.portal_target.is_some();

    let sdr_grading = settings
        .as_deref()
        .is_some_and(super::presets::RenderSettings::sdr_shader_grading);
    let eff = cached_vl.as_deref().map_or_else(
        || {
            let preset = settings
                .as_deref()
                .map_or(super::presets::VisualPreset::EtGold, |s| s.preset);
            let map_name = loaded_map.as_deref().and_then(|m| m.map_name.as_deref());
            visual_lab
                .as_deref()
                .map_or_else(Default::default, |cfg| cfg.effective(preset, map_name))
        },
        |c| c.0,
    );
    let sky_atmo_on = eff.sky_atmosphere;
    let mood = eff.mood_preset;
    let mood_on = mood != super::visual_lab::VisualLabMoodPreset::Map;

    // Active global fog colour in linear space (for stageless/boxless skies like `railgun`
    // and `r_fastsky 1`, matching W:ET `RB_BeginDrawingView` `glClearColor(fog)`).
    let main_fog_linear = map_fog
        .as_deref()
        .and_then(|m| m.fog.as_ref())
        .map(|f| {
            let c = f.color.to_linear();
            Vec4::new(c.red, c.green, c.blue, 1.0)
        })
        .or_else(|| {
            fog_state.as_deref().and_then(|fs| {
                let mut spec = fs.effective()?;
                if !(fs.underwater && fs.water.is_some()) && mood_on {
                    spec.color = super::visual_lab::mood::apply_mood_to_fog_color(spec.color, mood);
                }
                Some(srgb_to_linear_rgba(spec.color))
            })
        });
    let server_has_portal = portal_state
        .as_deref()
        .is_some_and(|p| matches!(p.server, Some(Some(_))));
    let portal_fog_linear = portal_state
        .as_deref()
        .and_then(SkyPortalState::effective)
        .or_else(|| {
            (!server_has_portal)
                .then(|| vista_state.as_deref().and_then(|v| v.active.as_ref()))
                .flatten()
                .map(EgwSkybox3dVista::as_sky_portal)
        })
        .and_then(|p| p.fog)
        .map(|f| srgb_to_linear_rgba(f.color));

    for (surface, mut transform, material) in &mut skies {
        let portal_view = surface.view == SkyView::Portal;
        let main_view = surface.view == SkyView::Main;
        if portal_view && !portal_active {
            continue;
        }
        let follow = match surface.view {
            _ if !surface.follow_camera => None,
            SkyView::Portal => portal_pos,
            _ => main_pos,
        };
        if let Some(pos) = follow
            && transform.translation != pos
        {
            transform.translation = pos;
        }
        if main_view && surface.follow_camera && transform.scale != main_cube_scale {
            transform.scale = main_cube_scale;
        }

        let Some(mat_ref) = materials.get(&material.0) else {
            continue;
        };
        let p_ref = &mat_ref.params;
        let mut new_flags = p_ref.flags;
        set_flag(&mut new_flags, SKY_FLAG_FAST, cvars.fast_sky);
        let portal_mode = main_view && portal_active && !cvars.fast_sky;
        set_flag(&mut new_flags, SKY_FLAG_PORTAL, portal_mode);
        let atmo_active = sky_atmo_on && !portal_mode && !cvars.fast_sky && main_view;
        let mood_horizon_active = mood_on && !portal_mode && !cvars.fast_sky && main_view;
        set_flag(
            &mut new_flags,
            SKY_FLAG_EXP_ATMOSPHERE,
            atmo_active || mood_horizon_active,
        );
        let is_moon_sky = atmo_active
            && (mood == super::visual_lab::VisualLabMoodPreset::Moonlit
                || vl_runtime.as_deref().is_some_and(|r| r.sun_is_moon));
        set_flag(&mut new_flags, SKY_FLAG_MOON, is_moon_sky);
        set_flag(&mut new_flags, SKY_FLAG_SDR_GRADING, sdr_grading);

        let view_fog_linear = if portal_view {
            portal_fog_linear
        } else {
            main_fog_linear
        };
        let has_sky_fog = (p_ref.flags & SKY_FLAG_FOG) != 0;
        let has_sky_content = (p_ref.flags & (SKY_FLAG_FARBOX | SKY_FLAG_NEARBOX)) != 0
            || (p_ref.params.w > 0.5
                && p_ref
                    .layers
                    .iter()
                    .any(|l| (l.modes.z & Q3_LAYER_ACTIVE) != 0));
        let clear_fog = !has_sky_fog
            && !has_sky_content
            && !portal_mode
            && !cvars.fast_sky
            && view_fog_linear.is_some();
        set_flag(&mut new_flags, SKY_FLAG_CLEAR_FOG, clear_fog);

        let new_fog = if has_sky_fog {
            p_ref.fog
        } else if clear_fog || cvars.fast_sky {
            view_fog_linear.unwrap_or(Vec4::ZERO)
        } else {
            Vec4::ZERO
        };
        let (new_exp_sun, new_exp_horizon, new_exp_sun_col) = if atmo_active || mood_horizon_active
        {
            let rt = vl_runtime.as_deref();
            let map_fog = fog_state
                .as_deref()
                .and_then(super::fog::GlobalFogState::effective);
            // Derive horizon haze from map fogvars / skyfogvars / farbox edge — never hardcoded blue.
            let base_horizon_rgb = map_fog
                .map(|f| {
                    let lin = Color::srgb(f.color.x, f.color.y, f.color.z).to_linear();
                    Vec3::new(lin.red, lin.green, lin.blue)
                })
                .or_else(|| {
                    ((p_ref.flags & SKY_FLAG_FOG) != 0).then_some(Vec3::new(
                        p_ref.fog.x,
                        p_ref.fog.y,
                        p_ref.fog.z,
                    ))
                })
                .or_else(|| rt.map(|r| r.sky_horizon_tint))
                .unwrap_or(Vec3::splat(0.25));
            let horizon_rgb =
                super::visual_lab::mood::apply_mood_to_sky_horizon(base_horizon_rgb, mood);

            if atmo_active {
                let (sun_dir, sun_w, base_sun_col) = match rt {
                    Some(r) if r.has_sun => (r.sun_dir_et, 1.0_f32, r.sun_color_linear),
                    Some(r) => (r.sun_dir_et, 0.0_f32, r.sun_color_linear),
                    None => (Vec3::new(0.45, 0.35, 0.82), 0.0_f32, Vec3::ONE),
                };
                let sun_col = super::visual_lab::mood::mood_params(mood)
                    .map_or(base_sun_col, |p| base_sun_col * p.sun_color_tint);
                let horizon_strength = if map_fog.is_some() { 0.78 } else { 0.38 };
                (
                    Vec4::new(sun_dir.x, sun_dir.y, sun_dir.z, sun_w),
                    Vec4::new(
                        horizon_rgb.x,
                        horizon_rgb.y,
                        horizon_rgb.z,
                        horizon_strength,
                    ),
                    Vec4::new(sun_col.x, sun_col.y, sun_col.z, p_ref.exp_sun_color.w),
                )
            } else {
                // Mood horizon tint active without `r_expSkyAtmosphere` (no sun halo).
                let horizon_strength = if map_fog.is_some() { 0.52 } else { 0.42 };
                (
                    Vec4::new(p_ref.exp_sun.x, p_ref.exp_sun.y, p_ref.exp_sun.z, 0.0),
                    Vec4::new(
                        horizon_rgb.x,
                        horizon_rgb.y,
                        horizon_rgb.z,
                        horizon_strength,
                    ),
                    p_ref.exp_sun_color,
                )
            }
        } else {
            (
                Vec4::new(p_ref.exp_sun.x, p_ref.exp_sun.y, p_ref.exp_sun.z, 0.0),
                Vec4::ZERO,
                p_ref.exp_sun_color,
            )
        };

        let portal_tex = if portal_mode {
            state.portal_target.as_ref()
        } else {
            None
        };
        let portal_changed = mat_ref.portal.as_ref() != portal_tex;

        let mut new_colors: [Option<Vec4>; SKY_MAX_LAYERS] = [None; SKY_MAX_LAYERS];
        let mut color_changed = false;
        for (i, stage) in surface.stages.iter().enumerate().take(SKY_MAX_LAYERS) {
            // Only `noise` waves stay on the CPU; the others run in `q3_sky.wgsl`.
            if matches!(stage.rgb_gen, RgbGen::Wave(w) if is_cpu_wave(&w))
                || matches!(stage.alpha_gen, AlphaGen::Wave(w) if is_cpu_wave(&w))
            {
                let c = stage_color_mod(stage, elapsed);
                if c != p_ref.layers[i].color {
                    new_colors[i] = Some(c);
                    color_changed = true;
                }
            }
        }

        let layer_slot = |m: &SkyMaterial, layer: usize| match layer {
            0 => m.layer0.clone(),
            1 => m.layer1.clone(),
            _ => m.layer2.clone(),
        };
        let mut new_frames: [Option<Handle<Image>>; SKY_MAX_LAYERS] = Default::default();
        let mut frames_changed = false;
        for anim in &surface.anim_frames {
            let frame = &anim.frames[anim_map_frame(elapsed, anim.frequency, anim.frames.len())];
            if anim.layer < SKY_MAX_LAYERS
                && layer_slot(mat_ref, anim.layer).as_ref() != Some(frame)
            {
                new_frames[anim.layer] = Some(frame.clone());
                frames_changed = true;
            }
        }

        if new_flags == p_ref.flags
            && new_fog == p_ref.fog
            && new_exp_sun == p_ref.exp_sun
            && new_exp_horizon == p_ref.exp_horizon
            && new_exp_sun_col == p_ref.exp_sun_color
            && !portal_changed
            && !color_changed
            && !frames_changed
        {
            continue;
        }

        let Some(mut mat) = materials.get_mut(&material.0) else {
            continue;
        };
        mat.params.flags = new_flags;
        mat.params.fog = new_fog;
        mat.params.exp_sun = new_exp_sun;
        mat.params.exp_horizon = new_exp_horizon;
        mat.params.exp_sun_color = new_exp_sun_col;
        for (slot, c) in mat.params.layers.iter_mut().zip(new_colors) {
            if let Some(c) = c {
                slot.color = c;
            }
        }
        if portal_changed {
            mat.portal = portal_tex.cloned();
        }
        let [f0, f1, f2] = new_frames;
        if let Some(f) = f0 {
            mat.layer0 = Some(f);
        }
        if let Some(f) = f1 {
            mat.layer1 = Some(f);
        }
        if let Some(f) = f2 {
            mat.layer2 = Some(f);
        }
    }
}

/// Opaque linear RGBA of an sRGB `0..1` colour (clamped).
fn srgb_to_linear_rgba(srgb: Vec3) -> Vec4 {
    let rgb = srgb.clamp(Vec3::ZERO, Vec3::ONE);
    let c = Color::srgb(rgb.x, rgb.y, rgb.z).to_linear();
    Vec4::new(c.red, c.green, c.blue, 1.0)
}

fn set_flag(flags: &mut u32, flag: u32, on: bool) {
    if on {
        *flags |= flag;
    } else {
        *flags &= !flag;
    }
}

#[cfg(test)]
mod egw_sky_extent_tests {
    use etgold_bsp::{EGW_FORMAT_VERSION, EgwManifest, EgwSunLight};

    use super::*;
    use crate::render::coords::et_to_bevy_pos;
    use crate::render::egw_world::EgwWorldAssets;
    use crate::render::freecam::{DEFAULT_CAMERA_FAR, world_camera_far};

    fn iron_valley_loaded_map() -> LoadedMapAssets {
        let egw = Arc::new(EgwWorldAssets {
            manifest: EgwManifest {
                version: EGW_FORMAT_VERSION,
                name: "ironvalley".to_owned(),
                world_mins: [-24_576.0, -24_576.0, -1_024.0],
                world_maxs: [24_576.0, 24_576.0, 4_096.0],
                navmesh_path: None,
                grass_mask_path: None,
                entity_string: String::new(),
                territory_links: Vec::new(),
                interior_lightmaps: Vec::new(),
                sun: EgwSunLight::default(),
                probe_volume: None,
                command_map: None,
                tiles: Vec::new(),
                instances: Vec::new(),
                collision_brushes: Vec::new(),
                inline_models: Vec::new(),
                portal_areas: Vec::new(),
                bsp_prefabs: Vec::new(),
                territories: Vec::new(),
                materials: Vec::new(),
                grass_layers: Vec::new(),
            },
            tiles: Vec::new(),
        });
        LoadedMapAssets {
            map_name: Some("ironvalley".to_owned()),
            egw: Some(egw),
            ..default()
        }
    }

    #[test]
    fn sky_cube_half_extent_preserves_bsp_and_clears_iron_valley_overview() {
        // Classic IBSP maps keep the original 24,000-unit half extent.
        let bsp_loaded = LoadedMapAssets::default();
        assert_eq!(
            sky_cube_half_extent(Some(&bsp_loaded), Some(DEFAULT_CAMERA_FAR)),
            SKY_CUBE_HALF_EXTENT
        );

        // Iron Valley 49k map viewed from overview camera (-24000, -20000, 6000) -> (0, 0, 0).
        let loaded = iron_valley_loaded_map();
        let mins = glam::Vec3::new(-24_576.0, -24_576.0, -1_024.0);
        let maxs = glam::Vec3::new(24_576.0, 24_576.0, 4_096.0);
        let far = world_camera_far(mins, maxs);
        let half_extent = sky_cube_half_extent(Some(&loaded), Some(far));

        let overview_cam = glam::Vec3::new(-24_000.0, -20_000.0, 6_000.0);
        let farthest_corner = glam::Vec3::new(24_576.0, 24_576.0, -1_024.0);
        let dist_to_far_corner = (farthest_corner - overview_cam).length();
        assert!(
            half_extent > dist_to_far_corner,
            "sky cube half extent {half_extent} <= far corner distance {dist_to_far_corner}"
        );
        assert!(
            half_extent > far,
            "sky cube half extent {half_extent} must stay behind camera far plane {far}"
        );
    }

    #[test]
    fn update_sky_system_centers_and_scales_cube_for_iron_valley_overview_camera() {
        let mut app = App::new();
        let loaded = iron_valley_loaded_map();
        let far = world_camera_far(
            glam::Vec3::new(-24_576.0, -24_576.0, -1_024.0),
            glam::Vec3::new(24_576.0, 24_576.0, 4_096.0),
        );
        app.init_resource::<Time>()
            .init_resource::<RenderCvarState>()
            .init_resource::<SkyRenderState>()
            .init_resource::<Assets<SkyMaterial>>()
            .insert_resource(loaded)
            .add_systems(Update, update_sky_system);

        let cam_pos = et_to_bevy_pos(glam::Vec3::new(-24_000.0, -20_000.0, 6_000.0));
        app.world_mut().spawn((
            Camera3d::default(),
            Transform::from_translation(cam_pos),
            Projection::Perspective(PerspectiveProjection { far, ..default() }),
        ));

        let mat = app
            .world_mut()
            .resource_mut::<Assets<SkyMaterial>>()
            .add(SkyMaterial::default());
        let sky_ent = app
            .world_mut()
            .spawn((
                SkySurface {
                    view: SkyView::Main,
                    follow_camera: true,
                    stages: Vec::new(),
                    anim_frames: Vec::new(),
                },
                Transform::from_scale(Vec3::splat(SKY_CUBE_HALF_EXTENT)),
                MeshMaterial3d(mat),
            ))
            .id();

        app.update();

        let tf = app
            .world()
            .get::<Transform>(sky_ent)
            .expect("sky transform");
        assert_eq!(tf.translation, cam_pos);
        assert!(
            tf.scale.x >= EGW_SKY_CUBE_HALF_EXTENT,
            "main sky cube scale {:?} must expand past Iron Valley overview bounds",
            tf.scale
        );
    }
}
