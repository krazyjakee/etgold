//! Stock id Tech 3 assets in ETGold Worlds.
//!
//! `.egw` worlds may reference the mounted game data (`pak0.pk3`) directly instead of bundling
//! their own art:
//!
//! - **`.md3` / `.mdc` instances:** an [`etgold_bsp::EgwInstance`] `model_path` (or LOD path)
//!   ending in `.md3` / `.mdc` renders through the game-model pipeline
//!   ([`load_static_model_parts`] + Q3 shader materials: alpha-tested foliage, two-sided
//!   `cull none`, `tcMod`, …). Each path's full-detail mesh is one EGW LOD level; list `_1.md3`
//!   style files in `lod_models` for distance switching.
//! - **`.glb` props (Q3-shaded and embedded PBR):** glTF materials whose *name* is a Q3 shader
//!   or texture path (`textures/town_wall/town_c38a`,
//!   `models/mapobjects/tree_temperate_sd/leaves_temperate1`) render with that shader / stock
//!   texture (UVs from the glTF), so original geometry can wear the stock art. Ordinary glTF PBR
//!   materials render with their embedded `baseColor`, `normal`, `metallicRoughness`, `occlusion`,
//!   and `emissive` textures and factors.
//! - **Textured brushes:** faces listed in the `maps/<name>.egwsurf` companion
//!   ([`EgwSurfaceTable`]) draw with their Q3 shader and `.map` texture projection, merged per
//!   shader and 4096-unit cell.
//! - **Terrain layers:** [`shader_image_path`] resolves an [`etgold_bsp::EgwMaterialRef`]
//!   naming a Q3 shader to its first image stage.
//!
//! [`prepare_egw_stock_assets_system`] runs right before
//! [`super::spawn_egw_world_system`], which takes the prepared models and skips the brushes
//! drawn here.

mod brushes;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bevy::prelude::*;
use etgold_bsp::EgwSurfaceTable;
use etgold_models::{
    GlbAlphaMode, GlbImage, GlbMaterial, GlbPrimitive, GlbScene, Md3LodSet, SkinMapping,
};
use etgold_shader::ShaderLibrary;

pub use brushes::BRUSH_BATCH_CELL;
pub(crate) use brushes::build_egw_inline_models;
use brushes::{spawn_egw_inline_model_placements, spawn_textured_brushes};

use super::props::{EgwPropModel, EgwPropModelInfo};
use crate::render::bsp_loader::decode_rgba;
use crate::render::coords::et_to_bevy_pos;
use crate::render::image_quality::{
    PendingStreamRegistration, StreamSurfaceBound, TextureStreamingState,
};
use crate::render::material::{
    ModelMaterialCache, Q3_FLAG_VERTEX_LIGHT, Q3_FLAG_VERTEX_TINT, Q3_META_ALLOW_FOLIAGE_BACKLIGHT,
    Q3_META_ALLOW_FOLIAGE_SWAY, Q3_SURF_FOLIAGE, Q3EnhancedMaterial, plain_q3_material,
};
use crate::render::models::{
    GlbTextureRole, ModelMaterial, Q3ModelAssetCtx, Q3ModelAssetParams,
    build_glb_standard_material, decode_glb_texture, ensure_valid_mesh_tangents,
    glb_embedded_mime_hint, glb_parts_q3, glb_primitive_to_bevy_mesh_with_tangents,
    load_static_model_parts, model_material_q3,
};

/// Averaged colour (sRGB) given to stock models for impostors and HLOD proxy boxes.
const STOCK_MODEL_AVERAGE_SRGB: Vec3 = Vec3::new(0.42, 0.40, 0.34);

/// Cell size (Quake/Bevy units) used to cluster per-instance HD texture streaming bounds across
/// large `.egw` worlds so hundreds of scattered props sharing one texture collapse into compact
/// regional bounding spheres.
const EGW_STREAM_BOUND_CELL: f32 = 2048.0;

/// Conservative fallback bounding radius (Quake units) for an instance whose model lacks finite
/// local bounds.
const EGW_STREAM_FALLBACK_RADIUS: f32 = 128.0;

#[derive(Default)]
struct EgwStreamBoundsBuilder {
    /// `(normalized_key, cell_x, cell_z) -> (aabb_min_bevy, aabb_max_bevy)`.
    cells: HashMap<(String, i32, i32), (Vec3, Vec3)>,
}

impl EgwStreamBoundsBuilder {
    fn add_aabb(&mut self, key: &str, lo_bevy: Vec3, hi_bevy: Vec3) {
        if !lo_bevy.is_finite() || !hi_bevy.is_finite() {
            return;
        }
        let center = (lo_bevy + hi_bevy) * 0.5;
        let cx = (center.x / EGW_STREAM_BOUND_CELL).floor() as i32;
        let cz = (center.z / EGW_STREAM_BOUND_CELL).floor() as i32;
        match self.cells.entry((key.to_owned(), cx, cz)) {
            std::collections::hash_map::Entry::Occupied(mut slot) => {
                let (cur_lo, cur_hi) = slot.get_mut();
                *cur_lo = cur_lo.min(lo_bevy);
                *cur_hi = cur_hi.max(hi_bevy);
            }
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert((lo_bevy, hi_bevy));
            }
        }
    }

    fn add_sphere(&mut self, key: &str, center_bevy: Vec3, radius: f32) {
        if !center_bevy.is_finite() || !radius.is_finite() {
            return;
        }
        let r = radius.max(16.0);
        self.add_aabb(
            key,
            center_bevy - Vec3::splat(r),
            center_bevy + Vec3::splat(r),
        );
    }

    fn finish(self) -> HashMap<String, Vec<StreamSurfaceBound>> {
        let mut out: HashMap<String, Vec<StreamSurfaceBound>> = HashMap::new();
        for ((key, _, _), (lo, hi)) in self.cells {
            let center = (lo + hi) * 0.5;
            let radius = ((hi - lo) * 0.5).length().max(16.0);
            out.entry(key).or_default().push(StreamSurfaceBound {
                center,
                radius,
                clusters: Vec::new(),
            });
        }
        out
    }
}

fn collect_material_image_ids(
    material: &ModelMaterial,
    q3_materials: &Assets<Q3EnhancedMaterial>,
    std_materials: &Assets<StandardMaterial>,
    out: &mut Vec<AssetId<Image>>,
) {
    match material {
        ModelMaterial::Enhanced(h) => {
            if let Some(mat) = q3_materials.get(h) {
                for tex in [
                    mat.base.base_color_texture.as_ref(),
                    mat.base.normal_map_texture.as_ref(),
                    mat.base.metallic_roughness_texture.as_ref(),
                    mat.base.occlusion_texture.as_ref(),
                    mat.extension.layer0_texture.as_ref(),
                    mat.extension.layer1_texture.as_ref(),
                    mat.extension.layer2_texture.as_ref(),
                    mat.extension.height_texture.as_ref(),
                ]
                .into_iter()
                .flatten()
                {
                    let id = tex.id();
                    if !out.contains(&id) {
                        out.push(id);
                    }
                }
            }
        }
        ModelMaterial::Standard(h) => {
            if let Some(mat) = std_materials.get(h) {
                for tex in [
                    mat.base_color_texture.as_ref(),
                    mat.normal_map_texture.as_ref(),
                    mat.metallic_roughness_texture.as_ref(),
                    mat.occlusion_texture.as_ref(),
                ]
                .into_iter()
                .flatten()
                {
                    let id = tex.id();
                    if !out.contains(&id) {
                        out.push(id);
                    }
                }
            }
        }
    }
}

/// Whether `path` names an id Tech 3 `.md3` / `.mdc` model.
#[must_use]
pub fn is_q3_model_path(path: &str) -> bool {
    let bytes = path.trim().as_bytes();
    bytes.len() > 4 && {
        let ext = &bytes[bytes.len() - 4..];
        ext.eq_ignore_ascii_case(b".md3") || ext.eq_ignore_ascii_case(b".mdc")
    }
}

/// Whether a glTF material name is a Q3 shader / texture reference (`textures/...`,
/// `models/...`) rather than a plain material label.
#[must_use]
pub fn is_q3_material_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    (lower.starts_with("textures/") || lower.starts_with("models/"))
        && lower.len() <= etgold_bsp::MAX_EGW_SHADER_NAME_LEN
        && !lower.contains("..")
        && !lower.contains(char::is_whitespace)
}

/// First image stage (or editor image) of Q3 shader `name`, when it is scripted.
#[must_use]
pub fn shader_image_path(shaders: &ShaderLibrary, name: &str) -> Option<String> {
    shaders
        .get(name.trim())
        .and_then(|def| def.primary_diffuse_texture())
        .map(str::to_owned)
}

/// Stock assets prepared for the loaded ETGold World.
#[derive(Resource, Debug, Default)]
pub struct EgwStockAssets {
    /// Prepared prop models by VFS path, taken by [`super::spawn_egw_world_system`].
    models: HashMap<String, EgwPropModel>,
    /// World brush indices drawn textured here (skipped by the default brush pass).
    textured_brushes: HashSet<usize>,
}

impl EgwStockAssets {
    /// Take the prepared model of `path` (`None`: not a stock / Q3-shaded model).
    pub fn take_model(&mut self, path: &str) -> Option<EgwPropModel> {
        self.models.remove(path)
    }

    /// Whether world brush `index` is drawn by the textured brush pass.
    #[must_use]
    pub fn is_textured_brush(&self, index: usize) -> bool {
        self.textured_brushes.contains(&index)
    }
}

/// Spawn one mesh part under `parent` with optional shadow-caster suppression,
/// [`bevy::camera::visibility::VisibilityRange`] dithered LOD cross-fading, and padded
/// wind-sway culling bounds when the mesh carries `ATTRIBUTE_FOLIAGE_SWAY_WEIGHT`.
pub fn spawn_part_with_options(
    parent: &mut ChildSpawnerCommands,
    mesh: &Handle<Mesh>,
    material: &ModelMaterial,
    cast_shadows: bool,
    receive_shadows: bool,
    visibility_range: Option<&bevy::camera::visibility::VisibilityRange>,
    sway: Option<crate::render::visual_lab::VisualLabFoliageSway>,
) {
    let mut ec = match material {
        ModelMaterial::Standard(h) => {
            parent.spawn((Mesh3d(mesh.clone()), MeshMaterial3d(h.clone())))
        }
        ModelMaterial::Enhanced(h) => {
            parent.spawn((Mesh3d(mesh.clone()), MeshMaterial3d(h.clone())))
        }
    };
    if !cast_shadows {
        ec.insert(bevy::light::NotShadowCaster);
    }
    if !receive_shadows {
        ec.insert(bevy::light::NotShadowReceiver);
    }
    if let Some(range) = visibility_range {
        ec.insert(range.clone());
    }
    if let Some(sway) = sway {
        ec.insert((
            sway.padded_aabb(),
            bevy::camera::visibility::NoAutoAabb,
            sway,
        ));
    }
}

/// Read-only `.run_if(...)` predicate for [`prepare_egw_stock_assets_system`]: avoids taking
/// exclusive `ResMut<Assets<*>>` / `ResMut<TextureCache>` / `ResMut<LoadedMapAssets>` locks on
/// steady-state gameplay frames when [`crate::render::LoadedMapAssets`] did not change.
pub fn should_run_prepare_egw_stock_assets(loaded: Res<crate::render::LoadedMapAssets>) -> bool {
    loaded.is_changed()
}

/// Prepare stock models, textured brushes, and inline brush submodels (`*1..N`) for a newly
/// loaded ETGold World (runs before [`super::spawn_egw_world_system`], after the model material
/// cache is cleared for the map).
#[allow(clippy::too_many_arguments)]
pub fn prepare_egw_stock_assets_system(
    mut commands: Commands,
    mut loaded: ResMut<crate::render::LoadedMapAssets>,
    vfs_res: Option<Res<crate::render::MapVfsResource>>,
    mut assets: Q3ModelAssetParams,
    mut material_cache: ResMut<ModelMaterialCache>,
    mut stock: ResMut<EgwStockAssets>,
    mut texture_streaming: Option<ResMut<TextureStreamingState>>,
    mut last: Local<Option<usize>>,
) {
    if !loaded.is_changed() {
        return;
    }
    let Some(egw) = loaded.egw.as_ref().map(Arc::clone) else {
        if last.is_some() {
            *stock = EgwStockAssets::default();
            *last = None;
        }
        return;
    };
    let key = Arc::as_ptr(&egw) as usize;
    if *last == Some(key) {
        return;
    }
    *last = Some(key);
    *stock = EgwStockAssets::default();
    let vfs_ref = vfs_res.as_deref();
    let manifest = &egw.manifest;
    let map_name = loaded
        .map_name
        .clone()
        .unwrap_or_else(|| manifest.name.clone());
    let bsp = loaded.bsp.clone();
    let mut ctx = assets.ctx(vfs_ref, Some(&mut material_cache));
    // Allow static `.egw` world props, textured brushes, and inline submodels to start HD
    // textures at reduced distant base mips and stream by distance instead of pinning full-res
    // textures across a 49k world.
    ctx.textures.set_static_model_streaming(true);

    let started = std::time::Instant::now();
    let fingerprint = super::egw_manifest_fingerprint(manifest, egw.tiles.len());
    let mut prepared_stock = super::take_prepared_stock_payload(fingerprint);
    let mut parsed_glb_scenes = prepared_stock
        .as_mut()
        .map(|p| std::mem::take(&mut p.parsed_glb_scenes))
        .unwrap_or_default();
    let mut prepared_glb_meshes = prepared_stock
        .as_mut()
        .map(|p| std::mem::take(&mut p.prepared_glb_meshes))
        .unwrap_or_default();
    let mut prefetched_q3_models = prepared_stock
        .as_mut()
        .map(|p| std::mem::take(&mut p.prefetched_q3_models))
        .unwrap_or_default();
    let mut texture_averages = prepared_stock
        .as_mut()
        .map(|p| std::mem::take(&mut p.q3_texture_averages))
        .unwrap_or_default();

    let mut stock_models = 0usize;
    if vfs_ref.is_some() {
        let mut seen: HashSet<&str> = HashSet::new();
        for inst in &manifest.instances {
            let paths = std::iter::once(inst.model_path.as_str())
                .chain(inst.lod_models.iter().map(|l| l.model_path.as_str()));
            for path in paths {
                if !seen.insert(path) {
                    continue;
                }
                if let Some(model) = load_stock_model(
                    &mut ctx,
                    path,
                    &mut parsed_glb_scenes,
                    &mut prepared_glb_meshes,
                    &mut prefetched_q3_models,
                    &mut texture_averages,
                ) {
                    stock_models += 1;
                    stock.models.insert(path.to_owned(), model);
                }
            }
        }
    }

    ctx.textures.staged_embedded.clear();
    let models_ms = started.elapsed().as_millis();
    let surface_table = prepared_stock
        .and_then(|p| p.surface_table)
        .or_else(|| {
            vfs_ref.and_then(
                |vfs| match EgwSurfaceTable::load_from_vfs(&vfs.vfs, &map_name) {
                    None => None,
                    Some(Err(err)) => {
                        tracing::warn!(
                            map = %map_name,
                            %err,
                            "invalid .egwsurf brush surfaces; using defaults"
                        );
                        None
                    }
                    Some(Ok(table)) => Some(Arc::new(table)),
                },
            )
        });

    let mut textured = HashSet::new();
    let mut brush_stream_bounds: Vec<(ModelMaterial, Vec3, Vec3)> = Vec::new();
    let brush_batches = match (vfs_ref, surface_table.as_deref()) {
        (Some(vfs), Some(table)) => spawn_textured_brushes(
            &mut commands,
            &mut ctx,
            &vfs.shaders,
            manifest,
            table,
            &mut textured,
            &mut brush_stream_bounds,
        ),
        _ => 0,
    };
    stock.textured_brushes = textured;

    let inline_models = build_egw_inline_models(
        &mut ctx,
        vfs_ref.map(|v| &*v.shaders),
        manifest,
        surface_table.as_deref(),
    );
    ctx.textures.set_static_model_streaming(false);

    let streamed_textures = register_egw_stock_streaming_bounds(
        &mut ctx,
        texture_streaming.as_deref_mut(),
        manifest,
        bsp.as_deref(),
        &stock.models,
        &brush_stream_bounds,
        &inline_models,
    );

    let inline_placements = spawn_egw_inline_model_placements(
        &mut commands,
        ctx.meshes,
        bsp.as_deref(),
        &inline_models,
    );
    let inline_model_count = inline_models.len();
    loaded.inline_models = inline_models;

    tracing::info!(
        map = %map_name,
        stock_models,
        models_ms,
        total_ms = started.elapsed().as_millis(),
        textured_brushes = stock.textured_brushes.len(),
        brush_batches,
        inline_models = inline_model_count,
        inline_placements,
        streamed_textures,
        "prepared ETGold World stock assets"
    );
}

/// Registers HD textures loaded during `.egw` stock prop, textured brush, and inline submodel
/// preparation with spatial world-space bounding spheres so distant props stay at reduced mips
/// instead of registering with empty bounds (which pins them at full resolution and thrashes the
/// VRAM budget).
fn register_egw_stock_streaming_bounds(
    ctx: &mut Q3ModelAssetCtx<'_>,
    streaming: Option<&mut TextureStreamingState>,
    manifest: &etgold_bsp::EgwManifest,
    bsp: Option<&etgold_bsp::BspMap>,
    models: &HashMap<String, EgwPropModel>,
    brush_bounds: &[(ModelMaterial, Vec3, Vec3)],
    inline_models: &HashMap<usize, Vec<crate::render::bsp_loader::SubmodelMeshPart>>,
) -> usize {
    let mut seen_ids: HashSet<AssetId<Image>> = HashSet::new();
    let pending: Vec<PendingStreamRegistration> = ctx
        .textures
        .take_pending_stream_entries()
        .into_iter()
        .filter(|reg| seen_ids.insert(reg.handle.id()))
        .collect();
    let Some(streaming) = streaming else {
        return 0;
    };
    streaming.set_fixed_pbr_vram_bytes(ctx.textures.fixed_pbr_vram_bytes());
    if pending.is_empty() {
        return 0;
    }

    let id_to_key: HashMap<AssetId<Image>, String> = pending
        .iter()
        .map(|reg| (reg.handle.id(), reg.normalized_key.clone()))
        .collect();
    let mut builder = EgwStreamBoundsBuilder::default();
    let mut img_ids: Vec<AssetId<Image>> = Vec::new();

    let mut model_keys: HashMap<&str, Vec<String>> = HashMap::new();
    for (path, model) in models {
        img_ids.clear();
        for (_, mat) in &model.parts {
            collect_material_image_ids(mat, ctx.q3_materials, ctx.materials, &mut img_ids);
        }
        let mut keys: Vec<String> = img_ids
            .iter()
            .filter_map(|id| id_to_key.get(id).cloned())
            .collect();
        keys.sort();
        keys.dedup();
        if !keys.is_empty() {
            model_keys.insert(path.as_str(), keys);
        }
    }

    for inst in &manifest.instances {
        let origin_et = Vec3::from_array(inst.origin);
        if !origin_et.is_finite() {
            continue;
        }
        let center_bevy = et_to_bevy_pos(origin_et);
        let scale = if inst.scale.is_finite() && inst.scale > 0.0 {
            inst.scale
        } else {
            1.0
        };
        let paths = std::iter::once(inst.model_path.as_str())
            .chain(inst.lod_models.iter().map(|l| l.model_path.as_str()));
        for path in paths {
            let Some(keys) = model_keys.get(path) else {
                continue;
            };
            let radius = models
                .get(path)
                .and_then(|m| m.info)
                .map_or(EGW_STREAM_FALLBACK_RADIUS * scale, |info| {
                    (info.bounds_min.length().max(info.bounds_max.length()) * scale).max(32.0)
                });
            for k in keys {
                builder.add_sphere(k, center_bevy, radius);
            }
        }
    }

    for (mat, lo_bevy, hi_bevy) in brush_bounds {
        img_ids.clear();
        collect_material_image_ids(mat, ctx.q3_materials, ctx.materials, &mut img_ids);
        for id in &img_ids {
            if let Some(k) = id_to_key.get(id) {
                builder.add_aabb(k, *lo_bevy, *hi_bevy);
            }
        }
    }

    for (model_idx, parts) in inline_models {
        let Some(inline) = manifest.inline_models.get(model_idx.saturating_sub(1)) else {
            continue;
        };
        let local_lo = Vec3::from_array(inline.mins);
        let local_hi = Vec3::from_array(inline.maxs);
        if !local_lo.is_finite() || !local_hi.is_finite() {
            continue;
        }
        img_ids.clear();
        for part in parts {
            collect_material_image_ids(
                &ModelMaterial::Enhanced(part.material.clone()),
                ctx.q3_materials,
                ctx.materials,
                &mut img_ids,
            );
        }
        if img_ids.is_empty() {
            continue;
        }
        let mut placement_origins: Vec<Vec3> = Vec::new();
        if let Some(bsp_map) = bsp {
            for ent in &bsp_map.entities {
                if ent.inline_model_index() == Some(*model_idx) {
                    let o = ent.origin().filter(|v| v.is_finite()).unwrap_or(Vec3::ZERO);
                    placement_origins.push(o);
                }
            }
        }
        if placement_origins.is_empty() {
            placement_origins.push(Vec3::ZERO);
        }
        for origin_et in placement_origins {
            let p0 = et_to_bevy_pos(origin_et + local_lo);
            let p1 = et_to_bevy_pos(origin_et + local_hi);
            let lo_bevy = p0.min(p1);
            let hi_bevy = p0.max(p1);
            for id in &img_ids {
                if let Some(k) = id_to_key.get(id) {
                    builder.add_aabb(k, lo_bevy, hi_bevy);
                }
            }
        }
    }

    let count = pending.len();
    let bounds_by_key = builder.finish();
    streaming.register_pending(pending, &bounds_by_key);
    count
}

/// Prepare `path` when it is a stock `.md3` / `.mdc`, or a `.glb` (Q3-named materials render
/// through their shaders; other glTF materials render with their embedded PBR textures and
/// factors). `None` when it is neither or fails to load (logged by the loaders).
fn load_stock_model(
    ctx: &mut Q3ModelAssetCtx<'_>,
    path: &str,
    parsed_glb_scenes: &mut HashMap<String, Arc<GlbScene>>,
    prepared_glb_meshes: &mut HashMap<String, Vec<Option<(Mesh, bool)>>>,
    prefetched_q3_models: &mut HashMap<String, Arc<Md3LodSet>>,
    texture_averages: &mut Q3TextureAverageCache,
) -> Option<EgwPropModel> {
    if is_q3_model_path(path) {
        let prefetched = prefetched_q3_models.remove(path);
        let resolved = load_static_model_parts(path, prefetched, None, None, false, ctx)?;
        let info = resolved
            .md3_set
            .as_ref()
            .and_then(|set| set.lods.first())
            .and_then(|m| m.frames.first())
            .filter(|f| f.mins.is_finite() && f.maxs.is_finite() && f.mins.cmple(f.maxs).all())
            .map(|f| EgwPropModelInfo {
                bounds_min: f.mins,
                bounds_max: f.maxs,
                average_srgb: STOCK_MODEL_AVERAGE_SRGB,
            });
        let parts = resolved.lods.into_iter().next().unwrap_or_default();
        return Some(EgwPropModel {
            parts,
            info,
            scene: None,
        });
    }
    let scene = match parsed_glb_scenes.remove(path) {
        Some(arc) => Arc::try_unwrap(arc).unwrap_or_else(|shared| (*shared).clone()),
        None => super::read_glb_scene(ctx.vfs?, path)?,
    };
    let prebuilt_meshes = prepared_glb_meshes.remove(path);
    Some(build_stock_glb_model(
        ctx,
        scene,
        prebuilt_meshes,
        texture_averages,
    ))
}

/// Build a [`SkinMapping`] routing any Q3-named glTF material (`textures/...`, `models/...`)
/// in `scene` through the Q3 shader pipeline, or `None` when the scene uses only standard glTF
/// PBR materials.
pub(crate) fn q3_material_skin(scene: &GlbScene) -> Option<SkinMapping> {
    let skin_text: String = scene
        .materials
        .iter()
        .filter_map(|m| m.name.as_deref())
        .filter(|n| is_q3_material_name(n))
        .map(|n| format!("{n},{n}\n"))
        .collect();
    if skin_text.is_empty() {
        None
    } else {
        SkinMapping::parse(&skin_text).ok()
    }
}

/// Alpha-weighted average linear RGB of an sRGB-encoded embedded base-color image (`None` when
/// decoding fails or every pixel is fully transparent).
fn average_embedded_image_linear_rgb(image: &GlbImage) -> Option<Vec3> {
    let rgba = decode_rgba(&image.bytes, glb_embedded_mime_hint(&image.mime_type))?;
    average_rgba_linear_rgb(&rgba)
}

/// Alpha-weighted average linear RGB of a decoded sRGB RGBA8 image (`None` when every pixel is
/// fully transparent).
pub(in crate::render) fn average_rgba_linear_rgb(rgba: &image::RgbaImage) -> Option<Vec3> {
    let srgb_to_linear: [f64; 256] = std::array::from_fn(|i| {
        let lin = Color::srgb(i as f32 / 255.0, 0.0, 0.0).to_linear();
        f64::from(lin.red)
    });
    let mut r_sum = 0.0_f64;
    let mut g_sum = 0.0_f64;
    let mut b_sum = 0.0_f64;
    let mut weight_sum = 0.0_f64;
    for pixel in rgba.pixels() {
        let alpha = f64::from(pixel[3]) / 255.0;
        if alpha <= 0.0 {
            continue;
        }
        r_sum += srgb_to_linear[usize::from(pixel[0])] * alpha;
        g_sum += srgb_to_linear[usize::from(pixel[1])] * alpha;
        b_sum += srgb_to_linear[usize::from(pixel[2])] * alpha;
        weight_sum += alpha;
    }
    if weight_sum <= 0.0 {
        return None;
    }
    let avg = Vec3::new(
        (r_sum / weight_sum) as f32,
        (g_sum / weight_sum) as f32,
        (b_sum / weight_sum) as f32,
    );
    avg.is_finite().then(|| avg.clamp(Vec3::ZERO, Vec3::ONE))
}

/// Bake each textured glTF material's embedded base-color image average into `base_color_factor`
/// (sRGB-encoded, matching [`EgwPropModelInfo::from_scene`], [`super::props::HlodProxyBuilder`],
/// and [`super::impostor::bake_hemi_octahedral_atlas`]) before `scene.images` is cleared.
///
/// Must run *after* [`glb_parts_q3`] has uploaded the full-resolution textures and original
/// linear factors to GPU materials. Materials without a `base_color_texture`, or whose embedded
/// image is missing, malformed, or fully transparent, keep their existing factor unchanged.
pub fn bake_embedded_base_color_averages(scene: &mut GlbScene) {
    bake_averages(scene, average_embedded_image_linear_rgb);
}

fn bake_averages(scene: &mut GlbScene, average: impl Fn(&GlbImage) -> Option<Vec3>) {
    if scene.images.is_empty() {
        return;
    }
    let mut image_averages: HashMap<usize, Option<Vec3>> = HashMap::new();
    for mat in &mut scene.materials {
        let Some(tex) = mat.base_color_texture else {
            continue;
        };
        let avg_lin = *image_averages
            .entry(tex.image)
            .or_insert_with(|| scene.images.get(tex.image).and_then(&average));
        let Some(avg_lin) = avg_lin else {
            continue;
        };
        let [fr, fg, fb, _] = mat.base_color_factor;
        let factor = Vec3::new(fr, fg, fb);
        let factor = if factor.is_finite() {
            factor.clamp(Vec3::ZERO, Vec3::ONE)
        } else {
            Vec3::ONE
        };
        let lin = avg_lin * factor;
        let srgb = Color::linear_rgb(lin.x, lin.y, lin.z).to_srgba();
        let rgb = Vec3::new(srgb.red, srgb.green, srgb.blue);
        if rgb.is_finite() {
            let clamped = rgb.clamp(Vec3::ZERO, Vec3::ONE);
            mat.base_color_factor[0] = clamped.x;
            mat.base_color_factor[1] = clamped.y;
            mat.base_color_factor[2] = clamped.z;
            mat.base_color_texture = None;
        }
    }
}

/// Average linear RGB of resolved Q3 diffuse textures, keyed by VFS texture path (`None`: the
/// texture is missing or undecodable), shared by every model prepared for one world.
pub type Q3TextureAverageCache = HashMap<String, Option<Vec3>>;

/// Bake each Q3-named glTF material's (`textures/...` / `models/...`, drawn through the Q3 shader
/// pipeline) resolved diffuse-texture average into `base_color_factor`, sRGB-encoded like
/// [`bake_embedded_base_color_averages`].
///
/// Far representations ([`EgwPropModelInfo::from_scene`], [`super::props::HlodProxyBuilder`])
/// colour a model from its factors, but authoring tools store the stock texture's *linear*
/// average there as a glTF fallback (or leave it white), so without this bake HLOD cluster proxies
/// of stock-textured buildings read that small linear value as sRGB and draw almost black. The
/// shader pipeline ignores the factor of Q3 materials, so near rendering is unchanged. Materials
/// whose texture cannot be resolved (no VFS, missing file) keep their factor.
pub fn bake_q3_texture_base_color_averages(
    scene: &mut GlbScene,
    vfs: Option<&etgold_vfs::Vfs>,
    shaders: Option<&ShaderLibrary>,
    cache: &mut Q3TextureAverageCache,
) {
    let Some(vfs) = vfs else {
        return;
    };
    for mat in &mut scene.materials {
        if mat.base_color_texture.is_some() {
            continue;
        }
        let Some(name) = mat
            .name
            .as_deref()
            .map(str::trim)
            .filter(|n| is_q3_material_name(n))
        else {
            continue;
        };
        let tex_path = shaders
            .and_then(|lib| shader_image_path(lib, name))
            .unwrap_or_else(|| name.to_owned());
        let avg_lin = *cache.entry(tex_path).or_insert_with_key(|path| {
            super::load_egw_rgba_image(vfs, path).and_then(|rgba| average_rgba_linear_rgb(&rgba))
        });
        let Some(lin) = avg_lin else {
            continue;
        };
        let srgb = Color::linear_rgb(lin.x, lin.y, lin.z).to_srgba();
        let rgb = Vec3::new(srgb.red, srgb.green, srgb.blue);
        if rgb.is_finite() {
            let clamped = rgb.clamp(Vec3::ZERO, Vec3::ONE);
            mat.base_color_factor[0] = clamped.x;
            mat.base_color_factor[1] = clamped.y;
            mat.base_color_factor[2] = clamped.z;
        }
    }
}

fn prim_has_baked_shade(prim: &GlbPrimitive) -> bool {
    prim.node_name
        .as_deref()
        .is_some_and(|n| n.starts_with("etg_baked_"))
        && prim
            .colors
            .as_deref()
            .is_some_and(|c| c.len() == prim.positions.len())
}

fn prim_has_sway_weights(prim: &GlbPrimitive) -> bool {
    if prim_has_baked_shade(prim) {
        return false;
    }
    prim.colors.as_deref().is_some_and(|cols| {
        cols.len() == prim.positions.len()
            && cols
                .iter()
                .any(|c| c[0].is_finite() && c[0].clamp(0.0, 1.0) > 1e-4)
    })
}

fn glb_material_is_foliage_name(mat: &GlbMaterial) -> bool {
    if mat.alpha_mode != GlbAlphaMode::Mask || !mat.double_sided {
        return false;
    }
    let Some(name) = mat.name.as_deref() else {
        return false;
    };
    let lower = name.trim().to_ascii_lowercase();
    lower.contains("foliage")
        || lower.contains("leaf")
        || lower.contains("leaves")
        || lower.contains("bough")
        || lower.contains("needle")
        || lower.contains("spruce")
        || lower.contains("pine")
        || lower.contains("oak")
        || lower.contains("birch")
        || lower.contains("bush")
        || lower.contains("hedge")
        || lower.contains("fern")
        || lower.contains("reed")
        || lower.contains("grass")
}

/// Equivalent to [`glb_parts_q3`] (with `custom_shader = None`) reusing off-thread prebuilt
/// [`Mesh`]es + MikkTSpace tangents so main-thread model commit avoids vertex conversion and
/// MikkTSpace work.
fn glb_parts_q3_with_prebuilt_meshes(
    scene: &GlbScene,
    skin: Option<&SkinMapping>,
    mut prebuilt_meshes: Vec<Option<(Mesh, bool)>>,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> Vec<(Handle<Mesh>, ModelMaterial)> {
    let default_mat = GlbMaterial::default();
    let mut decoded_images: HashMap<(usize, GlbTextureRole), Option<Handle<Image>>> =
        HashMap::new();
    let mut built_materials: HashMap<(Option<usize>, bool), ModelMaterial> = HashMap::new();
    let mut tinted = HashMap::new();
    let mut parts = Vec::with_capacity(scene.primitives.len());

    for (prim_idx, prim) in scene.primitives.iter().enumerate() {
        let glb_mat = prim.material.and_then(|idx| scene.materials.get(idx));
        let skin_override = skin.and_then(|s| {
            [
                glb_mat.and_then(|m| m.name.as_deref()),
                prim.mesh_name.as_deref(),
                prim.node_name.as_deref(),
            ]
            .into_iter()
            .flatten()
            .find_map(|name| s.get(name))
        });
        let has_sway = prim_has_sway_weights(prim);

        let mut material = if let Some(override_shader) = skin_override {
            let Some(skin_mat) = model_material_q3(ctx, override_shader) else {
                continue;
            };
            skin_mat
        } else if let Some(existing) = built_materials.get(&(prim.material, has_sway)) {
            existing.clone()
        } else {
            let mat = glb_mat.unwrap_or(&default_mat);
            let (std_mat, _) = build_glb_standard_material(mat, |tex_ref, role| {
                decode_glb_texture(scene, tex_ref, role, &mut decoded_images, ctx)
            });
            let mut q3_mat = plain_q3_material(std_mat, ctx.settings);
            if glb_material_is_foliage_name(mat) {
                q3_mat.extension.params.exp_info.y = Q3_SURF_FOLIAGE;
                q3_mat.extension.params.exp_info.z |= Q3_META_ALLOW_FOLIAGE_BACKLIGHT;
            }
            let handle = ctx.q3_materials.add(q3_mat);
            if let Some(name) = mat.name.as_deref().map(str::trim).filter(|n| !n.is_empty())
                && let Some(cache) = ctx.material_cache.as_deref_mut()
            {
                cache.register_q3_remap_source(name, handle.clone());
            }
            let built = ModelMaterial::Enhanced(handle);
            built_materials.insert((prim.material, has_sway), built.clone());
            built
        };

        if prim_has_baked_shade(prim)
            && let ModelMaterial::Enhanced(handle) = &mut material
            && let Some(source) = ctx.q3_materials.get(&*handle)
            && source.extension.params.flags & (Q3_FLAG_VERTEX_LIGHT | Q3_FLAG_VERTEX_TINT) == 0
        {
            let mut copy = source.clone();
            copy.extension.params.flags |= Q3_FLAG_VERTEX_TINT;
            *handle = tinted
                .entry(handle.id())
                .or_insert_with(|| ctx.q3_materials.add(copy))
                .clone();
        }
        if has_sway
            && let ModelMaterial::Enhanced(ref handle) = material
            && let Some(mut q3_mat) = ctx.q3_materials.get_mut(handle)
        {
            q3_mat.extension.params.exp_info.z |= Q3_META_ALLOW_FOLIAGE_SWAY;
        }

        let needs_tangents = material.needs_tangents(ctx.materials, ctx.q3_materials);
        let bevy_mesh = match prebuilt_meshes.get_mut(prim_idx).and_then(Option::take) {
            Some((mut mesh, has_tangents)) => {
                if has_tangents && !needs_tangents {
                    mesh.remove_attribute(Mesh::ATTRIBUTE_TANGENT);
                } else if !has_tangents && needs_tangents {
                    ensure_valid_mesh_tangents(&mut mesh);
                }
                mesh
            }
            None => glb_primitive_to_bevy_mesh_with_tangents(prim, needs_tangents),
        };
        let mesh = ctx.meshes.add(bevy_mesh);
        parts.push((mesh, material));
    }
    parts
}

/// Build drawable parts and far-representation metadata for a parsed id Tech 3 Z-up `.glb`
/// scene: materials matching Q3 shader names resolve through the Q3 shader pipeline, while
/// ordinary glTF PBR materials render with their embedded textures.
fn build_stock_glb_model(
    ctx: &mut Q3ModelAssetCtx<'_>,
    mut scene: GlbScene,
    prebuilt_meshes: Option<Vec<Option<(Mesh, bool)>>>,
    texture_averages: &mut Q3TextureAverageCache,
) -> EgwPropModel {
    let skin = q3_material_skin(&scene);
    let parts = match prebuilt_meshes {
        Some(meshes) => glb_parts_q3_with_prebuilt_meshes(&scene, skin.as_ref(), meshes, ctx),
        None => glb_parts_q3(&scene, skin.as_ref(), None, ctx),
    };
    bake_averages(&mut scene, |image| {
        let key = crate::render::models::GlbTextureRole::BaseColor.key(&image.bytes);
        ctx.textures.staged_embedded.get(&key).map_or_else(
            || average_embedded_image_linear_rgb(image),
            |(_, average)| *average,
        )
    });
    bake_q3_texture_base_color_averages(&mut scene, ctx.vfs, ctx.shaders, texture_averages);
    let info = EgwPropModelInfo::from_scene(&scene);
    scene.images = Vec::new();
    EgwPropModel {
        parts,
        info,
        scene: Some(Arc::new(scene)),
    }
}
