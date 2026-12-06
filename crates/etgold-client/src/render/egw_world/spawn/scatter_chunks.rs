//! GPU-culled static scatter chunk accumulation and finalization for `.egw` maps.

use std::collections::BTreeMap;

use bevy::prelude::*;
use etgold_bsp::EgwInstance;

use super::super::{EgwWorldEntity, gpu_culling, props};
use crate::render::lighting::MapEntity;
use crate::render::models::ModelMaterial;
use crate::render::visual_lab::VisualLabFoliageSway;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct ScatterBatchKey {
    pub(super) model_path: String,
    pub(super) chunk: (i32, i32),
    pub(super) lod_level: u8,
    pub(super) part_index: usize,
}

pub(super) struct ScatterBatchAccum {
    pub(super) builder: props::StaticScatterBatchBuilder,
    pub(super) material: ModelMaterial,
    pub(super) visibility_range: bevy::camera::visibility::VisibilityRange,
    /// The range's far end hands the props over to impostors / the cull distance (not to a
    /// coarser mesh LOD of the same chunk), see [`pad_scatter_far_end`].
    pub(super) ends_at_far_cutoff: bool,
    pub(super) casts_shadows: bool,
    pub(super) receives_shadows: bool,
}

/// Push the far end of a scatter chunk's `range` out by the chunk's bounding `radius`.
///
/// Bevy measures a `use_aabb` [`VisibilityRange`](bevy::camera::visibility::VisibilityRange) to
/// the chunk AABB's *centre*, while impostors fade in per prop by that prop's own distance. With
/// an unpadded far end, a chunk whose centre is beyond the cutoff disappears together with the
/// props at its near edge, which are still far too close to have an impostor: whenever the
/// cutoff is shorter than the chunk half-diagonal (`Low` tier with Classic's tightened LOD
/// distances, or a low `r_lodDistanceScale`), trees next to the player vanished near chunk
/// corners. Padding keeps the mesh until every prop in it is past the cutoff.
pub(super) fn pad_scatter_far_end(
    range: &mut bevy::camera::visibility::VisibilityRange,
    aabb: &bevy::camera::primitives::Aabb,
) {
    let radius = aabb.half_extents.length();
    if radius.is_finite() && radius > 0.0 {
        range.end_margin = (range.end_margin.start + radius)..(range.end_margin.end + radius);
    }
}

/// Resolves the optional single LOD1 `(model_path, lod0_cutoff_distance)` for scatter batching.
///
/// Accepts both `.egw` manifest conventions:
/// - `[]` or `[primary @ near]` -> `Ok(None)` (single distinct model)
/// - `[lod1 @ switch]` -> `Ok(Some((lod1, switch)))` (shorthand `lod1_model`)
/// - `[primary @ near, lod1 @ far]` -> `Ok(Some((lod1, near)))` (explicit two-tier `lod_models`,
///   e.g. `showcase::prop_lods`)
///
/// Returns `Err(())` when the instance defines 2+ distinct LOD models beyond `inst.model_path`.
pub(super) fn scatter_lod1_spec(inst: &EgwInstance) -> Result<Option<(&str, f32)>, ()> {
    match inst.lod_models.as_slice() {
        [] => Ok(None),
        [only] if only.model_path == inst.model_path => Ok(None),
        [lod1] => Ok(Some((lod1.model_path.as_str(), lod1.max_distance))),
        [near, lod1]
            if near.model_path == inst.model_path && lod1.model_path != inst.model_path =>
        {
            Ok(Some((lod1.model_path.as_str(), near.max_distance)))
        }
        _ => Err(()),
    }
}

pub(super) fn scatter_chunk_visibility_ranges(
    has_lod1: bool,
    lod0_cutoff: f32,
    lod_fade_half: f32,
    far_cutoff: f32,
    far_fade_half: f32,
) -> (
    bevy::camera::visibility::VisibilityRange,
    Option<bevy::camera::visibility::VisibilityRange>,
) {
    if has_lod1 {
        let lod0_end_lo = (lod0_cutoff - lod_fade_half).max(0.0);
        let lod0_end_hi = (lod0_cutoff + lod_fade_half)
            .min(far_cutoff)
            .max(lod0_end_lo);
        let far_lo = (far_cutoff - far_fade_half).max(lod0_end_hi);
        let lod0_range = bevy::camera::visibility::VisibilityRange {
            start_margin: 0.0..0.0,
            end_margin: lod0_end_lo..lod0_end_hi,
            use_aabb: true,
        };
        let lod1_range = bevy::camera::visibility::VisibilityRange {
            start_margin: lod0_end_lo..lod0_end_hi,
            end_margin: far_lo..far_cutoff.max(far_lo),
            use_aabb: true,
        };
        (lod0_range, Some(lod1_range))
    } else {
        let far_lo = (far_cutoff - far_fade_half).max(0.0);
        let lod0_range = bevy::camera::visibility::VisibilityRange {
            start_margin: 0.0..0.0,
            end_margin: far_lo..far_cutoff.max(far_lo),
            use_aabb: true,
        };
        (lod0_range, None)
    }
}

pub(super) fn finalize_scatter_batches(
    commands: &mut Commands,
    scatter_batches: BTreeMap<ScatterBatchKey, ScatterBatchAccum>,
    meshes: &mut Assets<Mesh>,
) -> usize {
    let mut scatter_chunk_entities = 0usize;
    for (key, accum) in scatter_batches {
        for chunk in accum.builder.build() {
            let sway = VisualLabFoliageSway::from_mesh(&chunk.mesh);
            let aabb = sway.map_or(chunk.aabb, |s| s.padded_aabb());
            let mesh_handle = meshes.add(chunk.mesh);
            let mut visibility_range = accum.visibility_range.clone();
            if accum.ends_at_far_cutoff {
                pad_scatter_far_end(&mut visibility_range, &aabb);
            }
            let (cx, cy) = key.chunk;
            let marker = gpu_culling::EgwScatterChunkEntity {
                chunk: key.chunk,
                lod_level: u16::from(key.lod_level),
                instance_count: chunk.instance_count,
            };
            let name = Name::new(format!("egw_scatter_{cx}_{cy}_lod{}", key.lod_level));
            let mut ec = match &accum.material {
                ModelMaterial::Standard(h) => commands.spawn((
                    Mesh3d(mesh_handle),
                    MeshMaterial3d(h.clone()),
                    Transform::IDENTITY,
                    Visibility::Inherited,
                    visibility_range,
                    aabb,
                    bevy::camera::visibility::NoAutoAabb,
                    marker,
                    MapEntity,
                    EgwWorldEntity,
                    name,
                )),
                ModelMaterial::Enhanced(h) => commands.spawn((
                    Mesh3d(mesh_handle),
                    MeshMaterial3d(h.clone()),
                    Transform::IDENTITY,
                    Visibility::Inherited,
                    visibility_range,
                    aabb,
                    bevy::camera::visibility::NoAutoAabb,
                    marker,
                    MapEntity,
                    EgwWorldEntity,
                    name,
                )),
            };
            if !accum.casts_shadows {
                ec.insert(bevy::light::NotShadowCaster);
            }
            if !accum.receives_shadows {
                ec.insert(bevy::light::NotShadowReceiver);
            }
            if let Some(sway) = sway {
                ec.insert(sway);
            }
            scatter_chunk_entities += 1;
        }
    }
    scatter_chunk_entities
}
