//! IBSP v47 Bevy scene loader: VFS texture decoding with magenta/charcoal checkerboard fallback,
//! worldspawn batching by `(cell, shader, lightmap atlas page)`, curvature-adaptive Bezier patch
//! tessellation (`r_subdivisions = 6` on curved directions), inline brush submodel extraction
//! (`*1`, `*2`, ...), per-view PVS visibility culling, live map loading, shader-driven vertex
//! colour encoding (`rgbGen`/`alphaGen vertex`, vertex-lit faces), multi-stage layer texture
//! loading (`animMap`), and CPU `deformVertexes` (`wave`/`move`/`bulge`/`autosprite`).

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use bevy::camera::primitives::Aabb;
use bevy::camera::visibility::RenderLayers;
use bevy::prelude::*;
use etgold_bsp::BspMap;
use etgold_physics::ClipMap;
use etgold_shader::ShaderLibrary;
use etgold_vfs::Vfs;

mod deforms;
mod mesh_builder;
mod pipeline;
mod pvs;
mod raycast;
mod shader_material;
mod texture_cache;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod world_parity_tests;

pub use crate::render::visual_lab::alpha_shadows::AlphaCutoutShadowBatch;
pub use deforms::{
    EtViewAxes, Q3DeformScratch, Q3DeformedSurface, Q3ModelDeform, deform_clock_secs,
    update_q3_deforms_system,
};
pub use mesh_builder::{foliage_radix, inline_brush_rotation, spawn_inline_model_part};
pub(crate) use pipeline::should_skip_shadow_caster;
pub use pipeline::{
    MapLoadState, MapLoaderParams, PreparedMap, apply_latched_render_cvars,
    handle_load_map_requests_system, handle_vid_restart_system,
};
pub use pvs::{
    AreaMask, ClusterAreas, PvsCluster, PvsCullByLayers, PvsScratch, all_scene_layers,
    pvs_visibility_system, resolve_pvs_cluster, scene_layers,
};
pub use raycast::{raycast_bsp_shader, update_crosshair_shader_system};
pub use shader_material::{
    ShaderTextures, build_model_shader_material, build_shader_material, load_shader_textures,
};
pub(crate) use texture_cache::decode_rgba_from_vfs;
pub use texture_cache::{
    ImageSink, StagedImages, TextureCache, create_missing_texture_image,
    evict_stale_map_textures_system,
};

use crate::render::coords::{et_angles_to_bevy_quat, et_to_bevy_pos};
use crate::render::image_quality::RenderCvarState;
use crate::render::lighting::{MapLightmaps, SUN_SHADOW_CASTER_LAYER};
use crate::render::material::Q3EnhancedMaterial;

/// Resource holding the mounted [`Vfs`] and parsed [`ShaderLibrary`] used for loading BSP maps
/// and textures on demand.
#[derive(Resource, Clone)]
pub struct MapVfsResource {
    pub vfs: Arc<Vfs>,
    pub shaders: Arc<ShaderLibrary>,
}

impl MapVfsResource {
    /// Wrap an already-mounted [`Vfs`] and load all `scripts/*.shader` scripts from it.
    #[must_use]
    pub fn new(vfs: Vfs) -> Self {
        let shaders = ShaderLibrary::load_from_vfs(&vfs);
        Self {
            vfs: Arc::new(vfs),
            shaders: Arc::new(shaders),
        }
    }
}

/// Message requesting that the renderer load or hot-switch to a new IBSP v47 map.
#[derive(Message, Debug, Clone)]
pub struct LoadMapRequest {
    /// Bare map name (e.g. `"oasis"`) or VFS path (e.g. `"maps/oasis.bsp"`).
    pub map_name: String,
}

impl LoadMapRequest {
    /// Create a new [`LoadMapRequest`] for `map_name`.
    #[must_use]
    pub fn new(map_name: impl Into<String>) -> Self {
        Self {
            map_name: map_name.into(),
        }
    }
}

/// Merged depth-only sun shadow caster of one world cell: every static opaque
/// shadow-casting worldspawn surface of the cell in one position-only mesh with a shared plain
/// material, drawn only by the sun's CSM cascades ([`SUN_SHADOW_CASTER_LAYER`]). The
/// per-material world batches it replaces in the shadow passes carry `NotShadowCaster`;
/// alpha-tested, deformed and swaying surfaces keep casting from their own batches.
/// [`pvs_visibility_system`] keeps it on the caster layer only while the main view's PVS
/// reaches one of its clusters, like the batches it stands in for.
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct SunShadowCasterBatch;

/// Shader set and cull metadata of a merged [`SunShadowCasterBatch`], allowing runtime shader
/// remaps to suspend only the affected cell caster when a baked shader turns `nodraw` or
/// translucent while sibling world batches seamlessly take over shadow casting.
#[derive(Component, Debug, Clone)]
pub struct SunShadowCasterMeta {
    /// Normalized BSP shader names whose faces were merged into this caster.
    pub shaders: BTreeSet<String>,
    /// `(cull_mode, double_sided)` shared by every merged surface.
    pub cull: (Option<bevy::render::render_resource::Face>, bool),
    /// Mesh restored when remaps affecting this caster revert.
    pub mesh: Handle<Mesh>,
}

/// Marks a static opaque world batch whose sun-shadow geometry was merged into a
/// [`SunShadowCasterBatch`].
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct MergedSunShadowSource {
    /// Merged [`SunShadowCasterBatch`] entity covering this world batch.
    pub caster: Entity,
}

/// Render layers of a [`SunShadowCasterBatch`]: the sun caster layer when the main view's PVS
/// reaches it, `RenderLayers::none()` otherwise.
#[must_use]
pub fn sun_shadow_caster_layers(main: bool) -> RenderLayers {
    if main {
        RenderLayers::layer(SUN_SHADOW_CASTER_LAYER)
    } else {
        RenderLayers::none()
    }
}

/// World batch of BSP foliage surfaces (`MST_FOLIAGE`): `r_drawfoliage 0` removes its
/// [`Mesh3d`] live (ET `R_CullSurface` skips `SF_FOLIAGE` every frame).
#[derive(Component, Debug, Clone)]
pub struct FoliageBatch {
    /// Mesh restored when foliage is re-enabled.
    pub mesh: Handle<Mesh>,
}

/// `r_drawfoliage` live toggle of [`FoliageBatch`] meshes (the height scale stays baked at map
/// load, like ET's `R_LoadFoliage`).
pub fn apply_draw_foliage_system(
    mut commands: Commands,
    cvars: Res<RenderCvarState>,
    batches: Query<(Entity, &FoliageBatch, Has<Mesh3d>)>,
    added: Query<(), Added<FoliageBatch>>,
) {
    if !cvars.is_changed() && added.is_empty() {
        return;
    }
    let show = cvars.draw_foliage > 0.0;
    for (entity, batch, has_mesh) in &batches {
        if show && !has_mesh {
            commands.entity(entity).insert(Mesh3d(batch.mesh.clone()));
        } else if !show && has_mesh {
            commands.entity(entity).remove::<Mesh3d>();
        }
    }
}

/// Component tagging a spawned inline brush submodel entity (`*1`, `*2`, ...) so gameplay
/// systems can locate and animate doors, tanks, bridges, and func_explosive movers.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct InlineBrushModel {
    pub model_index: usize,
}

/// A single batched `(shader, lightmap)` mesh part belonging to an inline brush submodel.
#[derive(Debug, Clone)]
pub struct SubmodelMeshPart {
    pub mesh: Handle<Mesh>,
    pub material: Handle<Q3EnhancedMaterial>,
    pub lightmap: Option<Handle<Image>>,
    /// [`Lightmap::uv_rect`] of [`Self::lightmap`] (full page unless the part keeps its own
    /// lightmap coordinates for `tcGen lightmap` stages).
    pub lightmap_uv_rect: Rect,
    /// Optional CPU `deformVertexes` capture for deformed inline brush submodel surfaces.
    pub deform: Option<Q3DeformedSurface>,
    /// Conservative mesh-space bounds of [`Self::deform`] (max deform amplitude / sprite radius).
    pub deform_aabb: Option<Aabb>,
    /// `false` for glass / water / blended / decal / fullbright / foliage parts.
    pub casts_shadows: bool,
    /// When `Some`, this part is a merged depth-only shadow caster for the inline submodel's
    /// opaque parts: spawned on [`SUN_SHADOW_CASTER_LAYER`] with [`SunShadowCasterBatch`] so
    /// main/prepass cameras skip it while sun cascades draw one merged mesh instead of one per
    /// shader.
    pub shadow_only_material: Option<Handle<StandardMaterial>>,
}

/// Center-ray BSP surface readout populated while Dev Tools' Shader Overlay is enabled.
#[derive(Resource, Debug, Clone, Default, PartialEq)]
pub struct CrosshairShaderInfo {
    /// Shader name of the BSP face under the camera crosshair (`None` if no hit).
    pub shader_name: Option<String>,
    /// Distance in Quake units from the camera to the hit surface.
    pub distance: f32,
    /// `SURF_*` surface flags from ClipMap or BSP shader lump.
    pub surface_flags: u32,
    /// `CONTENTS_*` content flags from ClipMap or BSP shader lump.
    pub contents: u32,
    /// BSP face geometry kind (`"Planar"`, `"Patch"`, `"Mesh"`, `"Foliage"`).
    pub face_type: Option<&'static str>,
    /// BSP lightmap index of the hit face, if any.
    pub lightmap_num: Option<i32>,
    /// Current camera BSP PVS cluster (`-1` if outside world).
    pub cluster: i32,
}

/// Resource storing the currently loaded [`BspMap`], decoded lightmap handles, and extracted
/// inline brush submodel meshes (`*1`, `*2`, ...) for dynamic movers.
#[derive(Resource, Default)]
pub struct LoadedMapAssets {
    /// Normalized name of the currently loaded map, if any.
    pub map_name: Option<String>,
    /// Shared parsed [`BspMap`] used for PVS culling, lightgrid sampling, and collision sync.
    pub bsp: Option<Arc<BspMap>>,
    /// Lightmap atlas pages and per-`lightmap_num` placements (`Rgba8UnormSrgb`).
    pub lightmaps: MapLightmaps,
    /// Inline brush submodel parts keyed by model index (`1` = `*1`, `2` = `*2`, ...).
    pub inline_models: HashMap<usize, Vec<SubmodelMeshPart>>,
    /// Recommended initial camera / viewer spawn transform in Bevy Y-up space.
    pub spawn_transform: Transform,
    /// Number of foliage instances expanded from BSP foliage surfaces (sum of `patchWidth`).
    pub foliage_instances: usize,
    /// Sorted PVS clusters containing sky surfaces; the sky portal camera idles while none of
    /// them is potentially visible from the main view.
    pub sky_clusters: Vec<i32>,
    /// Collision model of [`Self::bsp`], built by the background map load.
    pub clip: Option<Arc<ClipMap>>,
    /// Client-side `misc_gamemodel` `.md3`/`.mdc` LOD sets prefetched by the background map load,
    /// keyed by lowercase VFS path so [`crate::render::gamemodels::spawn_misc_gamemodels_system`] avoids
    /// re-reading and re-parsing them on the main thread.
    pub prefetched_gamemodels: HashMap<String, Arc<etgold_models::Md3LodSet>>,
}

/// Choose a sensible initial viewer camera [`Transform`] in Bevy Y-up space from map spawn entities.
#[must_use]
pub fn find_map_spawn_transform(bsp: &BspMap) -> Transform {
    const PREFERRED_CLASSES: [&str; 6] = [
        "info_player_intermission",
        "info_player_deathmatch",
        "team_CTF_bluespawn",
        "team_CTF_redspawn",
        "info_player_start",
        "team_WOLF_objective",
    ];

    for preferred in PREFERRED_CLASSES {
        if let Some(ent) = bsp.entities.iter().find(|e| {
            e.classname()
                .is_some_and(|c| c.eq_ignore_ascii_case(preferred))
        }) && let Some(origin_et) = ent.origin().filter(|o| o.is_finite())
        {
            // Raise eye height slightly above player spawn feet (+48 Quake units).
            let eye_et = origin_et + glam::Vec3::new(0.0, 0.0, 48.0);
            let pos_bevy = et_to_bevy_pos(eye_et);
            if !pos_bevy.is_finite() {
                continue;
            }

            // Intermission cameras in W:ET usually aim at a `target` -> `targetname` entity.
            if let Some(target_name) = ent.get("target")
                && let Some(target_ent) = bsp.entities.iter().find(|e| {
                    e.get("targetname")
                        .is_some_and(|tn| tn.eq_ignore_ascii_case(target_name))
                })
                && let Some(target_et) = target_ent.origin().filter(|t| t.is_finite())
            {
                let look_bevy = et_to_bevy_pos(target_et);
                if look_bevy.is_finite() && (look_bevy - pos_bevy).length_squared() > 1e-6 {
                    let tf = Transform::from_translation(pos_bevy).looking_at(look_bevy, Vec3::Y);
                    if tf.rotation.is_finite() {
                        return tf;
                    }
                }
            }

            let rot_bevy = ent
                .angles()
                .filter(|a| a.is_finite())
                .map(et_angles_to_bevy_quat)
                .filter(|q| q.is_finite())
                .unwrap_or(Quat::IDENTITY);
            return Transform::from_translation(pos_bevy).with_rotation(rot_bevy);
        }
    }

    // Fallback: center of worldspawn bounds slightly elevated.
    if let Some(ws) = bsp.worldspawn_model()
        && ws.mins.is_finite()
        && ws.maxs.is_finite()
    {
        let center_et = (ws.mins + ws.maxs) * 0.5;
        let center_bevy = et_to_bevy_pos(center_et);
        if center_bevy.is_finite() {
            return Transform::from_translation(center_bevy);
        }
    }

    Transform::from_xyz(0.0, 96.0, 256.0).looking_at(Vec3::ZERO, Vec3::Y)
}
