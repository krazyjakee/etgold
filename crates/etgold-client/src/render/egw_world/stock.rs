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
use etgold_models::{GlbImage, GlbScene, SkinMapping};
use etgold_shader::ShaderLibrary;

pub use brushes::BRUSH_BATCH_CELL;
pub(crate) use brushes::build_egw_inline_models;
use brushes::{spawn_egw_inline_model_placements, spawn_textured_brushes};

use super::props::{EgwPropModel, EgwPropModelInfo};
use crate::render::bsp_loader::decode_rgba;
use crate::render::material::ModelMaterialCache;
use crate::render::models::{
    ModelMaterial, Q3ModelAssetCtx, Q3ModelAssetParams, glb_embedded_mime_hint, glb_parts_q3,
    load_static_model_parts,
};

/// Averaged colour (sRGB) given to stock models for impostors and HLOD proxy boxes.
const STOCK_MODEL_AVERAGE_SRGB: Vec3 = Vec3::new(0.42, 0.40, 0.34);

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

    let mut stock_models = 0usize;
    if vfs_ref.is_some() {
        let mut seen: HashSet<&str> = HashSet::new();
        let mut texture_averages = Q3TextureAverageCache::default();
        for inst in &manifest.instances {
            let paths = std::iter::once(inst.model_path.as_str())
                .chain(inst.lod_models.iter().map(|l| l.model_path.as_str()));
            for path in paths {
                if !seen.insert(path) {
                    continue;
                }
                if let Some(model) = load_stock_model(&mut ctx, path, &mut texture_averages) {
                    stock_models += 1;
                    stock.models.insert(path.to_owned(), model);
                }
            }
        }
    }

    let surface_table =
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
                Some(Ok(table)) => Some(table),
            },
        );

    let mut textured = HashSet::new();
    let brush_batches = match (vfs_ref, surface_table.as_ref()) {
        (Some(vfs), Some(table)) => spawn_textured_brushes(
            &mut commands,
            &mut ctx,
            &vfs.shaders,
            manifest,
            table,
            &mut textured,
        ),
        _ => 0,
    };
    stock.textured_brushes = textured;

    let inline_models = build_egw_inline_models(
        &mut ctx,
        vfs_ref.map(|v| &*v.shaders),
        manifest,
        surface_table.as_ref(),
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
        textured_brushes = stock.textured_brushes.len(),
        brush_batches,
        inline_models = inline_model_count,
        inline_placements,
        "prepared ETGold World stock assets"
    );
}

/// Prepare `path` when it is a stock `.md3` / `.mdc`, or a `.glb` (Q3-named materials render
/// through their shaders; other glTF materials render with their embedded PBR textures and
/// factors). `None` when it is neither or fails to load (logged by the loaders).
fn load_stock_model(
    ctx: &mut Q3ModelAssetCtx<'_>,
    path: &str,
    texture_averages: &mut Q3TextureAverageCache,
) -> Option<EgwPropModel> {
    if is_q3_model_path(path) {
        let resolved = load_static_model_parts(path, None, None, None, false, ctx)?;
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
    let vfs = ctx.vfs?;
    let scene = super::read_glb_scene(vfs, path)?;
    Some(build_stock_glb_model(ctx, scene, texture_averages))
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
fn average_rgba_linear_rgb(rgba: &image::RgbaImage) -> Option<Vec3> {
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
    if scene.images.is_empty() {
        return;
    }
    let mut image_averages: HashMap<usize, Option<Vec3>> = HashMap::new();
    for mat in &mut scene.materials {
        let Some(tex) = mat.base_color_texture else {
            continue;
        };
        let avg_lin = *image_averages.entry(tex.image).or_insert_with(|| {
            scene
                .images
                .get(tex.image)
                .and_then(average_embedded_image_linear_rgb)
        });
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

/// Build drawable parts and far-representation metadata for a parsed id Tech 3 Z-up `.glb`
/// scene: materials matching Q3 shader names resolve through the Q3 shader pipeline, while
/// ordinary glTF PBR materials render with their embedded textures.
fn build_stock_glb_model(
    ctx: &mut Q3ModelAssetCtx<'_>,
    mut scene: GlbScene,
    texture_averages: &mut Q3TextureAverageCache,
) -> EgwPropModel {
    let skin = q3_material_skin(&scene);
    let parts = glb_parts_q3(&scene, skin.as_ref(), None, ctx);
    bake_embedded_base_color_averages(&mut scene);
    bake_q3_texture_base_color_averages(&mut scene, ctx.vfs, ctx.shaders, texture_averages);
    let info = EgwPropModelInfo::from_scene(&scene);
    scene.images = Vec::new();
    EgwPropModel {
        parts,
        info,
        scene: Some(Arc::new(scene)),
    }
}
