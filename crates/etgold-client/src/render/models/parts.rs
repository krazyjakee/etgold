use bevy::asset::RenderAssetUsages;
use bevy::camera::visibility::NoAutoAabb;
use bevy::prelude::*;
use etgold_models::{EvaluatedMesh, Md3Model, MdsModel, SkinMapping};

use super::materials::{ModelMaterial, Q3ModelAssetCtx, model_material_q3};
use super::mesh_convert::{evaluated_mesh_to_bevy_mesh, evaluated_mesh_to_bevy_mesh_with_options};
use crate::render::bsp_loader::Q3DeformedSurface;
use crate::render::material::{ModelMaterialCache, Q3MaterialAnimations};

/// Static meshes + [`ModelMaterial`]s for every drawable surface of `model` at `frame`, routing
/// scripted shaders through [`crate::render::material::Q3EnhancedMaterial`].
pub fn md3_parts_q3(
    model: &Md3Model,
    frame: usize,
    skin: Option<&SkinMapping>,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> Vec<(Handle<Mesh>, ModelMaterial)> {
    md3_parts_q3_custom(model, frame, skin, None, ctx)
        .into_iter()
        .map(|(_, mesh, material)| (mesh, material))
        .collect()
}

/// [`md3_parts_q3`] with an optional `customShader` override, falling back to the model's own
/// surface shaders when the override resolves nothing.
pub fn md3_parts_q3_or_custom(
    model: &Md3Model,
    frame: usize,
    skin: Option<&SkinMapping>,
    custom_shader: Option<&str>,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> Vec<(Handle<Mesh>, ModelMaterial)> {
    if custom_shader.is_some() {
        let custom: Vec<_> = md3_parts_q3_custom(model, frame, skin, custom_shader, ctx)
            .into_iter()
            .map(|(_, mesh, material)| (mesh, material))
            .collect();
        if !custom.is_empty() {
            return custom;
        }
    }
    md3_parts_q3(model, frame, skin, ctx)
}

/// [`md3_parts_q3`] with an optional `customShader` replacing every surface shader (e.g. the
/// `textures/sfx/construction` blueprint stage), returning each part's surface index too.
/// Custom-shader surfaces carry no `deformVertexes` of their own model shader.
///
/// Meshes are GPU-only (`RENDER_WORLD`) unless their shader deforms vertexes; use
/// [`md3_parts_q3_animated`] for surfaces re-posed on the CPU every frame.
pub fn md3_parts_q3_custom(
    model: &Md3Model,
    frame: usize,
    skin: Option<&SkinMapping>,
    custom_shader: Option<&str>,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> Vec<(usize, Handle<Mesh>, ModelMaterial)> {
    md3_parts_q3_inner(model, frame, skin, custom_shader, false, ctx)
}

/// [`md3_parts_q3_custom`] for vertex-animated surfaces: every mesh keeps its `MAIN_WORLD` copy so
/// [`super::update_bevy_mesh_in_place`] can rewrite positions/normals after render-world extraction.
pub fn md3_parts_q3_animated(
    model: &Md3Model,
    frame: usize,
    skin: Option<&SkinMapping>,
    custom_shader: Option<&str>,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> Vec<(usize, Handle<Mesh>, ModelMaterial)> {
    md3_parts_q3_inner(model, frame, skin, custom_shader, true, ctx)
}

fn md3_parts_q3_inner(
    model: &Md3Model,
    frame: usize,
    skin: Option<&SkinMapping>,
    custom_shader: Option<&str>,
    cpu_mutable: bool,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> Vec<(usize, Handle<Mesh>, ModelMaterial)> {
    let mut parts = Vec::new();
    for idx in 0..model.surfaces.len() {
        let frame = frame.min(model.surfaces[idx].num_frames.saturating_sub(1));
        let Ok(eval) = model.evaluate_surface(idx, frame, frame, 0.0) else {
            continue;
        };
        // `nodraw` surfaces stay hidden under a custom shader too.
        let Some(shader) = model.resolve_shader(idx, skin) else {
            continue;
        };
        let shader = custom_shader.unwrap_or(shader);
        let Some(material) = model_material_q3(ctx, shader) else {
            continue;
        };
        let has_deform = ctx
            .shaders
            .and_then(|lib| lib.get(shader))
            .is_some_and(|def| !def.deform_vertexes.is_empty());
        let usage = if has_deform || cpu_mutable {
            RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD
        } else {
            RenderAssetUsages::RENDER_WORLD
        };
        let needs_tangents = material.needs_tangents(ctx.materials, ctx.q3_materials);
        let mesh = ctx.meshes.add(evaluated_mesh_to_bevy_mesh_with_options(
            &eval,
            usage,
            true,
            needs_tangents,
        ));
        register_model_deform(ctx, Some(shader), &mesh, &eval);
        parts.push((idx, mesh, material));
    }
    parts
}

/// Marker component attached to mesh entities whose [`Mesh3d`] asset has registered CPU
/// `deformVertexes` in [`Q3MaterialAnimations::model_deforms`], so
/// [`crate::render::bsp_loader::update_q3_deforms_system`] only checks deformed model entities
/// instead of scanning every `Mesh3d` in the world.
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct HasModelDeform;

/// Attaches [`HasModelDeform`] (plus conservative [`bevy::camera::primitives::Aabb`] and
/// [`NoAutoAabb`]) to `entity` when `mesh` has registered CPU `deformVertexes` in `animations`.
pub fn tag_model_deform_entity(
    commands: &mut Commands,
    entity: Entity,
    mesh: &Handle<Mesh>,
    animations: &Q3MaterialAnimations,
) {
    if let Some(deform) = animations.model_deforms.get(&mesh.id()) {
        let mut ec = commands.entity(entity);
        ec.insert(HasModelDeform);
        if let Some(aabb) = deform.surface.conservative_aabb() {
            ec.insert((aabb, NoAutoAabb));
        }
    }
}

/// Registers CPU `deformVertexes` for a model surface mesh whose shader animates its
/// vertices (e.g. `models/mapobjects/cmarker/cflag_*` checkpoint flags).
fn register_model_deform(
    ctx: &mut Q3ModelAssetCtx<'_>,
    shader: Option<&str>,
    mesh: &Handle<Mesh>,
    eval: &EvaluatedMesh,
) {
    let Some(def) = shader.and_then(|name| ctx.shaders.and_then(|lib| lib.get(name))) else {
        return;
    };
    if let Some(surface) = Q3DeformedSurface::for_model(
        &def.deform_vertexes,
        &eval.positions,
        &eval.normals,
        &eval.uvs,
    ) {
        ctx.material_animations.register_model_deform(mesh, surface);
    }
}

/// Evaluates an `.mds` skeletal model at `frame` into Bevy meshes + [`ModelMaterial`]s.
pub fn mds_parts_q3(
    model: &MdsModel,
    frame: usize,
    skin: Option<&SkinMapping>,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> Vec<(usize, Handle<Mesh>, ModelMaterial)> {
    if model.frames.is_empty() || model.surfaces.is_empty() {
        return Vec::new();
    }
    let f = frame.min(model.frames.len().saturating_sub(1));
    let Ok(pose) = model.evaluate_pose(f, f, 0.0, f, f, 0.0, glam::Vec3::ZERO) else {
        return Vec::new();
    };
    let mut parts = Vec::new();
    for idx in 0..model.surfaces.len() {
        let Ok(eval) = model.skin_surface(idx, &pose) else {
            continue;
        };
        let Some(material) = model
            .resolve_shader(idx, skin)
            .and_then(|shader| model_material_q3(ctx, shader))
        else {
            continue;
        };
        parts.push((
            idx,
            ctx.meshes.add(evaluated_mesh_to_bevy_mesh(&eval)),
            material,
        ));
    }
    parts
}

/// The "ERROR" marker quad + material for models that failed to load: the single shared
/// [`ModelMaterialCache::placeholder`] when the context carries the cache. Spawn it with
/// [`crate::render::missing_model::spawn_missing_model_marker`].
pub fn missing_model_placeholder(
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> (Handle<Mesh>, Handle<StandardMaterial>) {
    if let Some(cache) = ctx.material_cache.as_deref_mut() {
        return cache.placeholder(ctx.meshes, ctx.materials, ctx.images);
    }
    ModelMaterialCache::default().placeholder(ctx.meshes, ctx.materials, ctx.images)
}
