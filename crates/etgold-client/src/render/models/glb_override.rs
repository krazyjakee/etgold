//! Optional etgold-only `.glb` visual overrides beside `.md3`/`.mdc` static props.
//!
//! When `cl_modelOverrides` is enabled (`1`, default), a sibling `foo.glb` in an active VFS layer
//! at the same or higher search priority than the resolved `foo.md3`/`foo.mdc` (respecting
//! `sv_pure 1`) replaces the rendered mesh and PBR materials of single-frame static props while
//! leaving ET:Legacy / 2.60b clients on the `.md3`/`.mdc`.
//!
//! - **Presentation only:** physics, bounding radii, and gameplay tags still come from the
//!   `.md3`/`.mdc` whenever one exists.
//! - **Static props only:** multi-frame animated `.md3`/`.mdc` models (`frames.len() > 1`) and
//!   skeletal characters (`.mdm`/`.mdx`/`.mds`) are never overridden.
//! - **Materials, `.skin`, `customShader`, and `remapShader`:**
//!   - glTF PBR materials (`baseColor`, `metallicRoughness`, `normal`, `occlusion`, `emissive`,
//!     `alphaMode`, `doubleSided`) are wrapped in [`plain_q3_material`] so they participate in
//!     BSP directional lightgrid lighting, global fog, and Classic SDR grading.
//!   - `.skin` entries whose surface name matches a primitive's glTF material, mesh, or node name
//!     (in that order) route through [`model_material_q3`] (including `nodraw` hiding).
//!   - `customShader` overrides (e.g. `textures/sfx/construction`) replace surface materials.
//!   - Named glTF materials register their name with
//!     [`crate::render::material::ModelMaterialCache::register_q3_remap_source`] so `remapShader`
//!     commands targeting that shader name swap the GLB surface cleanly.
//!   - Q3 multi-stage `.shader` effects (`tcMod`, `rgbGen`, `animMap`, `deformVertexes`) do not
//!     apply to GLB-native PBR materials unless overridden via `.skin`, `customShader`, or
//!     `remapShader`.

use std::collections::HashMap;
use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::mesh::PrimitiveTopology;
use bevy::prelude::*;
use bevy::render::render_resource::Face;
use etgold_models::{
    GlbAlphaMode, GlbLimits, GlbMaterial, GlbPrimitive, GlbScene, GlbTextureRef, Md3LodSet,
    SkinMapping, glb_override_path, mesh_path_candidates, radius_from_bounds,
};
use etgold_vfs::Vfs;
use sha2::{Digest, Sha256};
use tracing::{debug, warn};

use super::{
    ModelMaterial, Q3ModelAssetCtx, build_compact_indices, ensure_valid_mesh_tangents,
    md3_parts_q3_or_custom, model_material_q3,
};
use crate::render::bsp_loader::{ImageSink, TextureCache, decode_rgba};
use crate::render::coords::{et_to_bevy_normal, et_to_bevy_pos};
use crate::render::material::{
    Q3_FLAG_VERTEX_LIGHT, Q3_FLAG_VERTEX_TINT, Q3_META_ALLOW_FOLIAGE_BACKLIGHT,
    Q3_META_ALLOW_FOLIAGE_SWAY, Q3_SURF_FOLIAGE, plain_q3_material,
};
use crate::render::visual_lab::ATTRIBUTE_FOLIAGE_SWAY_WEIGHT;

/// Resolved static prop parts (either an `.md3`/`.mdc` LOD chain or a single-LOD `.glb`
/// presentation override).
pub struct ResolvedStaticModel {
    /// Drawable parts per LOD (`lods[0]` = full detail). A `.glb` override produces one LOD.
    pub lods: Vec<Vec<(Handle<Mesh>, ModelMaterial)>>,
    /// Underlying `.md3`/`.mdc` LOD set when present (authoritative source of bounds/radii).
    pub md3_set: Option<Arc<Md3LodSet>>,
    /// Fallback `(mins, maxs)` bounds in ET Z-up space when no `.md3`/`.mdc` exists (GLB-only).
    pub fallback_bounds: Option<(glam::Vec3, glam::Vec3)>,
    /// `true` when the rendered geometry came from a `.glb` override rather than `.md3`/`.mdc`.
    pub used_glb_override: bool,
}

impl ResolvedStaticModel {
    /// Frame-0 bounding radius scaled by `scale` (`R_ComputeLOD`), preferring the `.md3`/`.mdc`
    /// bounds whenever one exists.
    #[must_use]
    pub fn radius(&self, scale: glam::Vec3) -> f32 {
        if let Some(set) = self.md3_set.as_ref() {
            return set.radius(0, scale);
        }
        self.fallback_bounds
            .map_or(0.0, |(lo, hi)| radius_from_bounds(lo * scale, hi * scale))
    }
}

/// Minimum per-vertex `COLOR_0.r` sway weight that opts a `.glb` primitive into GPU wind sway
/// (matches `FOLIAGE_SWAY_MIN_WEIGHT` in `q3_foliage_sway.wgsl`).
const GLB_SWAY_MIN_WEIGHT: f32 = 1e-4;

/// Static building shade baked by tools/bake_building_shade.py. The explicit node
/// convention keeps existing foliage masks and untagged community assets unchanged.
fn baked_shade(prim: &GlbPrimitive) -> Option<&[[f32; 4]]> {
    if !prim.node_name.as_deref()?.starts_with("etg_baked_") {
        return None;
    }
    prim.colors
        .as_deref()
        .filter(|c| c.len() == prim.positions.len())
}

/// Extracts per-vertex GPU wind-sway weights from `prim.colors` (`COLOR_0.r`), returning `None`
/// when absent, mismatched, or fully anchored (`<= GLB_SWAY_MIN_WEIGHT`).
fn glb_primitive_sway_weights(prim: &GlbPrimitive) -> Option<Vec<f32>> {
    if baked_shade(prim).is_some() {
        return None;
    }
    let cols = prim.colors.as_ref()?;
    if cols.len() != prim.positions.len() || cols.is_empty() {
        return None;
    }
    let weights: Vec<f32> = cols
        .iter()
        .map(|c| {
            if c[0].is_finite() {
                c[0].clamp(0.0, 1.0)
            } else {
                0.0
            }
        })
        .collect();
    weights
        .iter()
        .any(|&w| w > GLB_SWAY_MIN_WEIGHT)
        .then_some(weights)
}

/// Converts a single id Tech 3 Z-up [`GlbPrimitive`] (already transformed by
/// [`GlbScene::convert_to_id_tech_axes`]) into a GPU-only (`RENDER_WORLD`) Bevy Y-up [`Mesh`]
/// with compact `Indices::U16` when `verts <= 65535` and optional MikkTSpace tangents.
///
/// Unlike `.md3`/`.mdc` models (which are clockwise), glTF triangles are already counter-clockwise,
/// and both `gltf_to_id_tech` and [`et_to_bevy_pos`] have determinant `+1`, so indices are kept in
/// their original winding order.
#[must_use]
pub fn glb_primitive_to_bevy_mesh_with_tangents(prim: &GlbPrimitive, with_tangents: bool) -> Mesh {
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    );

    let positions: Vec<[f32; 3]> = prim
        .positions
        .iter()
        .map(|&p| et_to_bevy_pos(p).to_array())
        .collect();
    let normals: Vec<[f32; 3]> = prim
        .normals
        .iter()
        .map(|&n| et_to_bevy_normal(n).to_array())
        .collect();
    let uvs: Vec<[f32; 2]> = prim.uvs.iter().map(|&uv| [uv.x, uv.y]).collect();
    let vert_count = positions.len();
    let mut colors = vec![[1.0_f32; 4]; vert_count];
    if let Some(shade) = baked_shade(prim) {
        for (dst, src) in colors.iter_mut().zip(shade) {
            for i in 0..3 {
                if src[i].is_finite() {
                    dst[i] = src[i].clamp(0.0, 1.0);
                }
            }
        }
    }

    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
    // Unified `VERTEX_COLORS` attribute shares `q3_enhanced.wgsl` pipelines with world batches;
    // keep untagged meshes white so `COLOR_0` wind-sway masks never tint albedo shading.
    mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, colors);
    if let Some(weights) = glb_primitive_sway_weights(prim) {
        mesh.insert_attribute(ATTRIBUTE_FOLIAGE_SWAY_WEIGHT, weights);
    }
    let indices = build_compact_indices(prim.indices.clone(), vert_count);
    mesh.insert_indices(indices);
    if with_tangents {
        ensure_valid_mesh_tangents(&mut mesh);
    }
    mesh
}

/// Converts a single id Tech 3 Z-up [`GlbPrimitive`] into a GPU-only (`RENDER_WORLD`) Bevy Y-up
/// [`Mesh`] with tangents generated (use [`glb_primitive_to_bevy_mesh_with_tangents`] when the
/// caller knows whether the material uses a normal/POM map).
#[must_use]
pub fn glb_primitive_to_bevy_mesh(prim: &GlbPrimitive) -> Mesh {
    glb_primitive_to_bevy_mesh_with_tangents(prim, true)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum GlbTextureRole {
    BaseColor,
    MetallicRoughness,
    Normal,
    Occlusion,
    Emissive,
}

pub(crate) type EmbeddedKey = ([u8; 32], GlbTextureRole);

impl GlbTextureRole {
    pub(crate) fn key(self, bytes: &[u8]) -> EmbeddedKey {
        (Sha256::digest(bytes).into(), self)
    }

    pub(crate) fn build_image(self, textures: &TextureCache, rgba: image::RgbaImage) -> Image {
        match self {
            Self::BaseColor | Self::Emissive => textures.build_srgb_rgba_image(rgba),
            Self::MetallicRoughness | Self::Occlusion => textures.build_linear_orm_rgba_image(rgba),
            Self::Normal => textures.build_normal_rgba_image(rgba),
        }
    }

    pub(crate) fn load_or_decode_cached(
        self,
        key: EmbeddedKey,
        bytes: &[u8],
        mime_type: &str,
        textures: &TextureCache,
        images: &mut impl ImageSink,
    ) -> Option<(Handle<Image>, Option<Vec3>)> {
        if let Some(hit) = textures.load_cached_embedded_image(key, images) {
            return Some(hit);
        }
        let rgba = decode_rgba(bytes, glb_embedded_mime_hint(mime_type))?;
        let average = if self == Self::BaseColor {
            crate::render::egw_world::stock::average_rgba_linear_rgb(&rgba)
        } else {
            None
        };
        let built = self.build_image(textures, rgba);
        textures.persist_embedded_image(key, &built, average);
        Some((images.add_image(built), average))
    }
}

pub(crate) fn glb_embedded_mime_hint(mime_type: &str) -> &'static str {
    let lower = mime_type.trim();
    if lower.eq_ignore_ascii_case("image/png") {
        "embedded.png"
    } else if lower.eq_ignore_ascii_case("image/jpeg") || lower.eq_ignore_ascii_case("image/jpg") {
        "embedded.jpg"
    } else if lower.eq_ignore_ascii_case("image/webp") {
        "embedded.webp"
    } else {
        "embedded"
    }
}

pub(crate) fn decode_glb_texture(
    scene: &GlbScene,
    tex_ref: Option<GlbTextureRef>,
    role: GlbTextureRole,
    decoded: &mut HashMap<(usize, GlbTextureRole), Option<Handle<Image>>>,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> Option<Handle<Image>> {
    let tex = tex_ref?;
    if let Some(cached) = decoded.get(&(tex.image, role)) {
        return cached.clone();
    }
    let image = scene.images.get(tex.image)?;
    // Scene-local indices differ between models. Only share byte-identical images with
    // the same interpretation (sRGB, normal and packed linear channels are distinct).
    let key = role.key(&image.bytes);
    if let Some(strong) = ctx.textures.embedded.get(&key).and_then(|h| h.upgrade()) {
        let handle = Handle::Strong(strong);
        decoded.insert((tex.image, role), Some(handle.clone()));
        return Some(handle);
    }
    let handle = match role.load_or_decode_cached(
        key,
        &image.bytes,
        &image.mime_type,
        ctx.textures,
        ctx.images,
    ) {
        Some((handle, _)) => Some(handle),
        None => {
            warn!(
                image = tex.image,
                mime = %image.mime_type,
                "failed to decode embedded .glb texture; skipping texture slot"
            );
            None
        }
    };
    if let Some(Handle::Strong(strong)) = &handle
        && ctx.textures.embedded.len() < 4096
    {
        ctx.textures.embedded.insert(key, Arc::downgrade(strong));
    }
    decoded.insert((tex.image, role), handle.clone());
    handle
}

fn resolve_glb_skin_shader<'a>(
    prim: &GlbPrimitive,
    mat: Option<&GlbMaterial>,
    skin: &'a SkinMapping,
) -> Option<&'a str> {
    [
        mat.and_then(|m| m.name.as_deref()),
        prim.mesh_name.as_deref(),
        prim.node_name.as_deref(),
    ]
    .into_iter()
    .flatten()
    .find_map(|name| skin.get(name))
}

/// Roughness-calibrated dielectric reflectance for glTF materials (vehicles, props, tarps,
/// foliage, painted military steel). Prevents Bevy's unshadowed HDR Sky IBL grazing Fresnel from
/// overwhelming dark shadowed matte albedos while keeping smooth dielectrics and metals responsive.
///
/// When a `metallicRoughnessTexture` (ORM) is bound, glTF 2.0 defaults `metallicFactor = 1.0` so
/// the texture's blue channel selects per-texel metallic (`0.0` for dielectrics, `1.0` for
/// metals). Genuine metallic texels ignore `reflectance` (`F0 = mix(0.16 * r^2, base_color, m)`),
/// so ORM-textured materials must stay on the matte dielectric reflectance curve instead of
/// returning `0.50` (which otherwise coats matte foliage canopies in milky white Sky IBL haze).
#[must_use]
fn glb_dielectric_reflectance(
    metallic_factor: f32,
    roughness_factor: f32,
    has_mr_texture: bool,
    is_foliage: bool,
) -> f32 {
    if is_foliage {
        0.08
    } else if has_mr_texture {
        let t = ((roughness_factor - 0.35) / (0.85 - 0.35)).clamp(0.0, 1.0);
        let smooth = t * t * (3.0 - 2.0 * t);
        (0.32 + (0.14 - 0.32) * smooth).min(0.18)
    } else if metallic_factor >= 0.5 {
        0.50
    } else {
        let t = ((roughness_factor - 0.35) / (0.85 - 0.35)).clamp(0.0, 1.0);
        let smooth = t * t * (3.0 - 2.0 * t);
        0.38 + (0.10 - 0.38) * smooth
    }
}

pub(crate) fn build_glb_standard_material(
    mat: &GlbMaterial,
    mut decode_tex: impl FnMut(Option<GlbTextureRef>, GlbTextureRole) -> Option<Handle<Image>>,
) -> (StandardMaterial, bool) {
    let base_color_texture = decode_tex(mat.base_color_texture, GlbTextureRole::BaseColor);
    let metallic_roughness_texture = decode_tex(
        mat.metallic_roughness_texture,
        GlbTextureRole::MetallicRoughness,
    );
    let normal_map_texture = decode_tex(mat.normal_texture, GlbTextureRole::Normal);
    let occlusion_texture = decode_tex(mat.occlusion_texture, GlbTextureRole::Occlusion);
    let emissive_texture = decode_tex(mat.emissive_texture, GlbTextureRole::Emissive);
    let has_normal = normal_map_texture.is_some();

    let [r, g, b, a] = mat.base_color_factor;
    let [er, eg, eb] = mat.emissive_factor;
    let alpha_mode = match mat.alpha_mode {
        GlbAlphaMode::Opaque => AlphaMode::Opaque,
        GlbAlphaMode::Mask => AlphaMode::Mask(mat.alpha_cutoff),
        GlbAlphaMode::Blend => AlphaMode::Blend,
    };
    let cull_mode = if mat.double_sided {
        None
    } else {
        Some(Face::Back)
    };

    let reflectance = glb_dielectric_reflectance(
        mat.metallic_factor,
        mat.roughness_factor,
        metallic_roughness_texture.is_some(),
        glb_material_is_foliage(mat),
    );

    let std_mat = StandardMaterial {
        base_color: Color::linear_rgba(r, g, b, a),
        base_color_texture,
        metallic: mat.metallic_factor,
        perceptual_roughness: mat.roughness_factor,
        reflectance,
        metallic_roughness_texture,
        normal_map_texture,
        occlusion_texture,
        emissive: LinearRgba::rgb(er, eg, eb),
        emissive_texture,
        alpha_mode,
        double_sided: mat.double_sided,
        cull_mode,
        ..default()
    };
    (std_mat, has_normal)
}

/// Returns `true` when an embedded glTF PBR material represents double-sided alpha-masked foliage
/// (tree canopies, boughs, shrubs) so it receives coherent crown-dome backface lighting and sun
/// backlight wrap across both LOD0 and LOD1.
#[must_use]
fn glb_material_is_foliage(mat: &GlbMaterial) -> bool {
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

fn build_glb_pbr_material(
    scene: &GlbScene,
    mat: &GlbMaterial,
    decoded: &mut HashMap<(usize, GlbTextureRole), Option<Handle<Image>>>,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> ModelMaterial {
    let (std_mat, _) = build_glb_standard_material(mat, |tex_ref, role| {
        decode_glb_texture(scene, tex_ref, role, decoded, ctx)
    });
    let mut q3_mat = plain_q3_material(std_mat, ctx.settings);
    if glb_material_is_foliage(mat) {
        q3_mat.extension.params.exp_info.y = Q3_SURF_FOLIAGE;
        q3_mat.extension.params.exp_info.z |= Q3_META_ALLOW_FOLIAGE_BACKLIGHT;
    }
    let handle = ctx.q3_materials.add(q3_mat);
    if let Some(name) = mat.name.as_deref().map(str::trim).filter(|n| !n.is_empty())
        && let Some(cache) = ctx.material_cache.as_deref_mut()
    {
        cache.register_q3_remap_source(name, handle.clone());
    }
    ModelMaterial::Enhanced(handle)
}

/// Builds Bevy meshes and [`ModelMaterial`]s for every drawable primitive of an id Tech 3 Z-up
/// [`GlbScene`], honouring optional `.skin` and `customShader` overrides.
pub fn glb_parts_q3(
    scene: &GlbScene,
    skin: Option<&SkinMapping>,
    custom_shader: Option<&str>,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> Vec<(Handle<Mesh>, ModelMaterial)> {
    let custom_mat = custom_shader.and_then(|shader| model_material_q3(ctx, shader));
    let default_mat = GlbMaterial::default();
    let mut decoded_images: HashMap<(usize, GlbTextureRole), Option<Handle<Image>>> =
        HashMap::new();
    let mut built_materials: HashMap<(Option<usize>, bool), ModelMaterial> = HashMap::new();
    let mut tinted = HashMap::new();
    let mut parts = Vec::with_capacity(scene.primitives.len());

    for prim in &scene.primitives {
        let glb_mat = prim.material.and_then(|idx| scene.materials.get(idx));
        let skin_override = skin.and_then(|s| resolve_glb_skin_shader(prim, glb_mat, s));
        let has_sway = glb_primitive_sway_weights(prim).is_some();

        let mut material = if let Some(override_shader) = skin_override {
            // Honour `nodraw` skin entries even when a custom shader is active.
            let Some(skin_mat) = model_material_q3(ctx, override_shader) else {
                continue;
            };
            custom_mat.clone().unwrap_or(skin_mat)
        } else if let Some(ref custom) = custom_mat {
            custom.clone()
        } else if let Some(existing) = built_materials.get(&(prim.material, has_sway)) {
            existing.clone()
        } else {
            let mat = glb_mat.unwrap_or(&default_mat);
            let built = build_glb_pbr_material(scene, mat, &mut decoded_images, ctx);
            built_materials.insert((prim.material, has_sway), built.clone());
            built
        };

        // The same stock material can also be used by untinted scenery or actors.
        // Keep those handles intact, and avoid applying vertex lighting twice.
        if baked_shade(prim).is_some()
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
        let bevy_mesh = glb_primitive_to_bevy_mesh_with_tangents(prim, needs_tangents);
        let mesh = ctx.meshes.add(bevy_mesh);
        parts.push((mesh, material));
    }
    parts
}

/// O(1) VFS priority check for whether `model_path` (`.md3`/`.mdc`) has a priority-eligible
/// sibling `.glb` override in `vfs`, avoiding disk/archive reads when none exists.
#[must_use]
pub fn glb_override_available_in_vfs(vfs: &Vfs, model_path: &str) -> bool {
    let Some(glb_path) = glb_override_path(model_path) else {
        return false;
    };
    let Some([md3_path, mdc_path]) = mesh_path_candidates(model_path) else {
        return false;
    };
    let Some(override_prio) = vfs.priority(&glb_path) else {
        return false;
    };
    let highest_base = [md3_path.as_str(), mdc_path.as_str()]
        .into_iter()
        .filter_map(|p| vfs.priority(p))
        .min_by_key(|p| p.rank());
    !highest_base.is_some_and(|base| !override_prio.is_at_least(base))
}

/// Loads a static prop model (`path`) with optional priority-aware `.glb` override and
/// graceful fallback chain:
///
/// 1. If `model_overrides` is `true` and the model is not a multi-frame animated `.md3`/`.mdc`,
///    try a sibling `.glb` at the same or higher VFS search priority (respecting `sv_pure 1`).
/// 2. If the `.glb` is absent, shadowed by a higher-priority `.md3`/`.mdc`, or fails to parse
///    (logged via `tracing::warn!`), fall back to the `.md3`/`.mdc` LOD chain.
/// 3. If neither succeeds, return `None` so callers draw the "ERROR" marker.
pub fn load_static_model_parts(
    path: &str,
    prefetched_md3: Option<Arc<Md3LodSet>>,
    skin: Option<&SkinMapping>,
    custom_shader: Option<&str>,
    model_overrides: bool,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> Option<ResolvedStaticModel> {
    let vfs = ctx.vfs?;
    // A `.glb` / `.gltf` path itself (Native `.egw` objective models networked through
    // `CS_MODELS`): load it directly, `col_*` collision nodes stripped.
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".glb") || lower.ends_with(".gltf") {
        let scene = crate::render::egw_world::read_glb_scene(vfs, path)?;
        // Route Q3-named materials (`textures/...`, `models/...`) through the stock shader
        // pipeline exactly like `.egw` world instances do; otherwise they draw untextured.
        let stock_skin = if skin.is_none() {
            crate::render::egw_world::stock::q3_material_skin(&scene)
        } else {
            None
        };
        let parts = glb_parts_q3(&scene, skin.or(stock_skin.as_ref()), custom_shader, ctx);
        return Some(ResolvedStaticModel {
            lods: vec![parts],
            md3_set: None,
            fallback_bounds: scene.bounds(),
            used_glb_override: true,
        });
    }
    let md3_res = match prefetched_md3 {
        Some(set) => Ok(set),
        None => Md3LodSet::load_from_vfs(vfs, path).map(Arc::new),
    };
    let md3_is_animated = md3_res
        .as_ref()
        .is_ok_and(|set| set.lods.first().is_some_and(|m| m.frames.len() > 1));

    if model_overrides && !md3_is_animated {
        match GlbScene::load_override_from_vfs(vfs, path, &GlbLimits::runtime_prop()) {
            Ok(Some(scene)) => {
                let parts = glb_parts_q3(&scene, skin, custom_shader, ctx);
                let md3_set = md3_res.ok();
                let fallback_bounds = md3_set.is_none().then(|| scene.bounds()).flatten();
                return Some(ResolvedStaticModel {
                    lods: vec![parts],
                    md3_set,
                    fallback_bounds,
                    used_glb_override: true,
                });
            }
            Ok(None) => {}
            Err(err) => {
                warn!(
                    path,
                    %err,
                    "failed to load .glb model override; falling back to .md3/.mdc"
                );
            }
        }
    } else if model_overrides && md3_is_animated {
        debug!(
            path,
            "skipping .glb override for multi-frame animated .md3/.mdc"
        );
    }

    let set = match md3_res {
        Ok(set) => set,
        Err(err) => {
            warn!(path, %err, "failed to load static model");
            return None;
        }
    };
    let mut lods: Vec<_> = set
        .lods
        .iter()
        .map(|model| md3_parts_q3_or_custom(model, 0, skin, custom_shader, ctx))
        .collect();
    // A LOD without drawable surfaces would make the model vanish at that distance.
    if let Some(empty) = lods.iter().skip(1).position(Vec::is_empty) {
        lods.truncate(empty + 1);
    }
    Some(ResolvedStaticModel {
        lods,
        md3_set: Some(set),
        fallback_bounds: None,
        used_glb_override: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orm_foliage_and_dielectrics_keep_matte_reflectance_with_default_metallic_factor() {
        // glTF 2.0 defaults metallicFactor = 1.0 and roughnessFactor = 1.0 whenever an ORM
        // texture is bound; foliage and ORM-textured dielectrics must not receive 0.50
        // reflectance (which causes white Sky IBL haze on dark matte canopies).
        assert!(glb_dielectric_reflectance(1.0, 1.0, true, true) <= 0.10);
        assert!(glb_dielectric_reflectance(1.0, 1.0, true, false) <= 0.18);
        // Untextured metallic materials keep full 0.50 dielectric fallback.
        assert!((glb_dielectric_reflectance(1.0, 0.4, false, false) - 0.50).abs() < 1e-6);
        // Untextured matte dielectrics stay low-reflectance.
        assert!(glb_dielectric_reflectance(0.0, 0.9, false, false) <= 0.12);
    }
}
