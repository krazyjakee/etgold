//! Inline brush submodel (`*1`, `*2`, ...) spawning and initial placement helpers.

use bevy::asset::RenderAssetUsages;
use bevy::camera::visibility::NoAutoAabb;
use bevy::light::NotShadowCaster;
use bevy::pbr::Lightmap;
use bevy::prelude::*;
use etgold_bsp::BspMap;
use etgold_physics::{CONTENTS_LAVA, CONTENTS_SLIME, CONTENTS_WATER};
use etgold_shader::DeformVertexes;
use std::collections::{BTreeSet, HashMap};

use super::prepare::{
    BatchContext, PreparedPart, PreparedPlacement, parallel_map_chunks, should_skip_shadow_caster,
    take_deform,
};
use super::{
    BatchLightmap, InlineLiquidVolume, MeshBatchBuilder, OfflineSpin, PvsCluster,
    ShadowCasterBuilder, SubmodelMeshPart, SunShadowCasterBatch, all_scene_layers,
    face_lightmap_key, should_skip_face, sun_shadow_caster_layers,
};
use crate::render::coords::{bevy_to_et_pos, et_angles_to_bevy_quat, et_to_bevy_pos};
use crate::render::lighting::MapEntity;
use crate::render::map_script::MapScriptInitialState;
use crate::render::material::map_alpha_mode;

/// Spawns one [`SubmodelMeshPart`] of inline brush model `*model_idx` at `transform` (Bevy
/// space): mesh (a private copy for CPU-deformed parts), material, lightmap, deform state,
/// shadow flag and every scene layer. Callers add their own marker (BSP placements carry
/// [`InlineBrushModel`]; live-only instances their own).
pub fn spawn_inline_model_part<'a>(
    commands: &'a mut Commands,
    meshes: &mut Assets<Mesh>,
    model_idx: usize,
    part_idx: usize,
    part: &SubmodelMeshPart,
    transform: Transform,
) -> EntityCommands<'a> {
    if let Some(shadow_mat) = &part.shadow_only_material {
        return commands.spawn((
            Name::new(format!("InlineModel_{model_idx}_shadow_{part_idx}")),
            MapEntity,
            SunShadowCasterBatch,
            Mesh3d(part.mesh.clone()),
            MeshMaterial3d(shadow_mat.clone()),
            transform,
            Visibility::Inherited,
            sun_shadow_caster_layers(true),
        ));
    }
    let mesh_handle = if part.deform.is_some() {
        meshes
            .get(&part.mesh)
            .cloned()
            .map_or_else(|| part.mesh.clone(), |cloned| meshes.add(cloned))
    } else {
        part.mesh.clone()
    };
    let mut ec = commands.spawn((
        Name::new(format!("InlineModel_{model_idx}_p{part_idx}")),
        MapEntity,
        Mesh3d(mesh_handle),
        MeshMaterial3d(part.material.clone()),
        transform,
        Visibility::Inherited,
        all_scene_layers(),
    ));
    if !part.casts_shadows {
        ec.insert(NotShadowCaster);
    }
    if let Some(lm_image) = &part.lightmap {
        ec.insert(Lightmap {
            image: lm_image.clone(),
            uv_rect: part.lightmap_uv_rect,
            ..default()
        });
    }
    if let Some(deform) = &part.deform {
        ec.insert(deform.clone());
        if let Some(aabb) = part.deform_aabb {
            ec.insert((aabb, NoAutoAabb));
        }
    }
    if part.is_liquid_submodel {
        ec.insert(InlineLiquidVolume {
            model_index: model_idx,
        });
    }
    ec
}

/// Bevy rotation of an inline brush submodel (`*N`) whose mesh is authored in ET world space:
/// identity at `angles = (0, 0, 0)` (cgame `AnglesToAxis(cent->lerpAngles)` on the model).
#[must_use]
pub fn inline_brush_rotation(angles_deg: glam::Vec3) -> Quat {
    // `et_angles_to_bevy_quat` faces the camera's `-Z`; ET model forward `+X` stays on `+X`.
    et_angles_to_bevy_quat(angles_deg) * Quat::from_rotation_y(std::f32::consts::FRAC_PI_2)
}

/// Initial (pre-snapshot) rotation of a BSP brush entity in offline / Explore Map mode.
///
/// The game only seeds `s.apos` from the spawn `angles` / `angle` key for `script_mover`
/// (`G_SetAngle`), `func_pendulum` and `func_train_rotating`. Every other mover keeps a zero
/// `apos`: `func_door` / `func_button` / `func_plat` / `func_secret` turn `angle` into a
/// movement direction (`G_SetMovedir` clears `s.angles`), `func_door_rotating` swings from
/// zero, and static brushes ignore it.
pub(super) fn initial_inline_brush_rotation(ent: &etgold_bsp::BspEntity) -> Quat {
    const ANGLED_CLASSES: [&str; 3] = ["script_mover", "func_pendulum", "func_train_rotating"];
    let angled = ent
        .classname()
        .is_some_and(|c| ANGLED_CLASSES.iter().any(|a| a.eq_ignore_ascii_case(c)));
    ent.angles()
        .filter(|a| angled && a.is_finite())
        .map(inline_brush_rotation)
        .filter(|q| q.is_finite())
        .unwrap_or(Quat::IDENTITY)
}

/// Inline brush classes the server never moves (only shows / hides), so their placed bounds
/// give stable PVS clusters (#214).
pub(super) fn is_static_brush_class(classname: &str) -> bool {
    const STATIC_CLASSES: [&str; 5] = [
        "func_static",
        "func_explosive",
        "func_constructible",
        "func_fakebrush",
        "func_brushmodel",
    ];
    STATIC_CLASSES
        .iter()
        .any(|c| c.eq_ignore_ascii_case(classname))
}

/// Z-up world bounds of a submodel's local `mins..maxs` placed with `transform` (Bevy space),
/// padded by one unit.
pub(super) fn placed_bounds_et(
    mins: glam::Vec3,
    maxs: glam::Vec3,
    transform: &Transform,
) -> (glam::Vec3, glam::Vec3) {
    let mut lo = glam::Vec3::splat(f32::INFINITY);
    let mut hi = glam::Vec3::splat(f32::NEG_INFINITY);
    for i in 0..8 {
        let corner = glam::Vec3::new(
            if i & 1 == 0 { mins.x } else { maxs.x },
            if i & 2 == 0 { mins.y } else { maxs.y },
            if i & 4 == 0 { mins.z } else { maxs.z },
        );
        let placed = bevy_to_et_pos(transform.transform_point(et_to_bevy_pos(corner)));
        lo = lo.min(placed);
        hi = hi.max(placed);
    }
    (lo - glam::Vec3::ONE, hi + glam::Vec3::ONE)
}

/// One inline submodel part between face batching and its parallel mesh build.
struct InlinePartWork {
    model_idx: usize,
    shader_idx: usize,
    has_lightmap: bool,
    deluxemap_page: Option<usize>,
    lightmap: Option<Handle<Image>>,
    lightmap_uv_rect: Rect,
    builder: MeshBatchBuilder,
    deform_vertexes: Option<Vec<DeformVertexes>>,
    casts_shadows: bool,
    is_liquid_submodel: bool,
}

/// `true` when a brush of `sub` carries `CONTENTS_WATER | CONTENTS_SLIME | CONTENTS_LAVA`.
fn submodel_has_liquid(bsp: &BspMap, sub: &etgold_bsp::SubmodelInfo) -> bool {
    bsp.brushes
        .get(sub.brush_range.clone())
        .is_some_and(|brushes| {
            brushes.iter().any(|brush| {
                usize::try_from(brush.shader_num)
                    .ok()
                    .and_then(|idx| bsp.shaders.get(idx))
                    .is_some_and(|sh| {
                        (sh.content_flags.cast_unsigned()
                            & (CONTENTS_WATER | CONTENTS_SLIME | CONTENTS_LAVA))
                            != 0
                    })
            })
        })
}

/// Builds inline brush submodels (`*1`, `*2`, ...) as separate `(shader, lightmap)` mesh parts,
/// recording every material they need in `material_keys`.
///
/// Tiny non-structural submodels (switches / buttons) cast no shadows; the opaque non-deformed
/// parts of the others merge into one two-sided depth-only shadow caster part, like worldspawn's
/// [`super::SunShadowCasterBatch`].
pub(super) fn prepare_inline_models(
    ctx: &BatchContext,
    material_keys: &mut BTreeSet<(usize, bool)>,
) -> Vec<(usize, Vec<PreparedPart>)> {
    let bsp = ctx.bsp;
    let mut inline_work: Vec<InlinePartWork> = Vec::new();
    let mut inline_shadow_parts: Vec<(usize, PreparedPart)> = Vec::new();
    for sub in bsp.inline_models() {
        let sub_has_liquid = submodel_has_liquid(bsp, &sub);
        let mut liquid_tagged = false;
        let mut sub_batches: HashMap<(usize, BatchLightmap), MeshBatchBuilder> = HashMap::new();
        for face_idx in sub.face_range.clone() {
            let face = &bsp.faces[face_idx];
            let Some((shader_idx, shader_def)) = ctx.face_shader(face) else {
                continue;
            };
            if should_skip_face(bsp, face, shader_def) {
                continue;
            }
            let (lm_key, lm_tile) = face_lightmap_key(ctx.lightmaps, face, shader_def);
            let batch = sub_batches
                .entry((shader_idx, lm_key))
                .or_insert_with(|| ctx.new_builder(shader_def, lm_key.has_lightmap()));
            batch.uv1_tile = lm_tile;
            batch.append_face(bsp, face_idx, face);
        }

        let sub_extent = (sub.maxs - sub.mins).abs().max_element();
        let sub_casts_shadows = sub_extent.is_finite() && sub_extent >= 16.0;
        let mut merged_shadow_builder: Option<ShadowCasterBuilder> = None;

        for ((shader_idx, lm_key), builder) in sub_batches {
            if builder.is_empty() {
                continue;
            }
            let lm_binding = lm_key.resolve(ctx.lightmaps);
            let has_lightmap = lm_binding.is_some();
            let deluxemap_page = has_lightmap
                .then(|| lm_key.page_index(ctx.lightmaps))
                .flatten();
            material_keys.insert((shader_idx, has_lightmap));
            let def = ctx.shader_defs.get(shader_idx).map(|d| &**d);
            let deform_vertexes = if builder.deform.is_some() {
                def.map(|d| d.deform_vertexes.clone())
            } else {
                None
            };
            let mut casts_shadows = sub_casts_shadows
                && builder.solid_faces > 0
                && !def.is_some_and(|def| should_skip_shadow_caster(def, has_lightmap));
            if casts_shadows
                && deform_vertexes.is_none()
                && let Some(def) = def
                && map_alpha_mode(def) == AlphaMode::Opaque
            {
                merged_shadow_builder
                    .get_or_insert_default()
                    .append_batch(&builder);
                casts_shadows = false;
            }
            let (lightmap, lightmap_uv_rect) = match lm_binding {
                Some((image, rect)) => (Some(image), rect),
                None => (None, Rect::new(0.0, 0.0, 1.0, 1.0)),
            };
            let is_liquid_submodel = sub_has_liquid && !liquid_tagged;
            liquid_tagged |= is_liquid_submodel;
            inline_work.push(InlinePartWork {
                model_idx: sub.index,
                shader_idx,
                has_lightmap,
                deluxemap_page,
                lightmap,
                lightmap_uv_rect,
                builder,
                deform_vertexes,
                casts_shadows,
                is_liquid_submodel,
            });
        }

        if let Some(sb) = merged_shadow_builder {
            inline_shadow_parts.push((
                sub.index,
                PreparedPart {
                    shader_idx: 0,
                    has_lightmap: false,
                    deluxemap_page: None,
                    lightmap: None,
                    lightmap_uv_rect: Rect::new(0.0, 0.0, 1.0, 1.0),
                    mesh: sb.build_mesh(),
                    deform: None,
                    deform_aabb: None,
                    casts_shadows: true,
                    shadow_only: true,
                    is_liquid_submodel: false,
                },
            ));
        }
    }

    let built_inline: Vec<(usize, PreparedPart)> =
        parallel_map_chunks(inline_work, ctx.parallel_workers, |chunk| {
            chunk
                .into_iter()
                .map(|mut work| {
                    let (deform, deform_aabb) =
                        take_deform(&mut work.builder, work.deform_vertexes);
                    let mut mesh = work.builder.build_mesh();
                    if deform.is_none() {
                        // Deformed parts clone per placement on CPU; static ones never (#204).
                        mesh.asset_usage = RenderAssetUsages::RENDER_WORLD;
                    }
                    (
                        work.model_idx,
                        PreparedPart {
                            shader_idx: work.shader_idx,
                            has_lightmap: work.has_lightmap,
                            deluxemap_page: work.deluxemap_page,
                            lightmap: work.lightmap,
                            lightmap_uv_rect: work.lightmap_uv_rect,
                            mesh,
                            deform,
                            deform_aabb,
                            casts_shadows: work.casts_shadows,
                            shadow_only: false,
                            is_liquid_submodel: work.is_liquid_submodel,
                        },
                    )
                })
                .collect()
        });
    let mut inline_by_model: HashMap<usize, Vec<PreparedPart>> = HashMap::new();
    for (model_idx, part) in built_inline.into_iter().chain(inline_shadow_parts) {
        inline_by_model.entry(model_idx).or_default().push(part);
    }
    inline_by_model.into_iter().collect()
}

/// Initial placement of inline brush entities (doors, bridges, movers, constructibles), applying
/// BSP spawnflags and `maps/<map>.script` `spawn` poses for offline Map Explore.
pub(super) fn inline_placements(
    bsp: &BspMap,
    script_initial_state: &MapScriptInitialState,
    inline_parts: &[(usize, Vec<PreparedPart>)],
) -> Vec<PreparedPlacement> {
    let mut placements = Vec::new();
    for (ent_idx, ent) in bsp.entities.iter().enumerate() {
        let Some(model_idx) = ent.inline_model_index() else {
            continue;
        };
        if model_idx == 0 {
            continue;
        }
        if ent
            .classname()
            .is_some_and(|c| c.starts_with("trigger_") || c == "func_invisible_user")
        {
            continue;
        }
        if !inline_parts.iter().any(|(idx, _)| *idx == model_idx) {
            continue;
        }
        let resolved = script_initial_state.entity(ent_idx);
        let origin_bevy = resolved
            .map(|r| r.origin)
            .or_else(|| ent.origin())
            .filter(|o| o.is_finite())
            .map(et_to_bevy_pos)
            .filter(|p| p.is_finite())
            .unwrap_or(Vec3::ZERO);
        let rot_bevy = resolved
            .filter(|r| r.has_angles && r.angles.is_finite())
            .map(|r| inline_brush_rotation(r.angles))
            .filter(|q| q.is_finite())
            .unwrap_or_else(|| initial_inline_brush_rotation(ent));
        let initially_visible = resolved.is_none_or(|r| r.visible);
        let transform = Transform::from_translation(origin_bevy).with_rotation(rot_bevy);
        // Static brush models (never moved by the server) get PVS clusters from their placed
        // bounds (#214); movers keep being drawn from everywhere.
        let static_pvs = ent
            .classname()
            .filter(|c| is_static_brush_class(c))
            .and_then(|_| bsp.submodel_info(model_idx))
            .filter(|info| info.mins.is_finite() && info.maxs.is_finite())
            .map(|info| {
                let (mins, maxs) = placed_bounds_et(info.mins, info.maxs, &transform);
                PvsCluster::from_clusters(bsp.box_clusters(mins, maxs))
            });
        let spin = resolved
            .filter(|r| {
                r.angular_velocity != glam::Vec3::ZERO
                    && r.angular_velocity.is_finite()
                    && r.angles.is_finite()
            })
            .map(|r| OfflineSpin {
                base_angles: if r.has_angles {
                    r.angles
                } else {
                    glam::Vec3::ZERO
                },
                angular_velocity: r.angular_velocity,
            });
        placements.push(PreparedPlacement {
            model_idx,
            transform,
            static_pvs,
            initially_visible,
            spin,
        });
    }
    placements
}
