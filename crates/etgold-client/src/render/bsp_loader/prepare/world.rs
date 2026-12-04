//! Worldspawn (`*0`) face batching by `(cell, shader, lightmap)`, merged sun shadow casters
//! (#213) and parallel world batch mesh building.

use std::collections::{BTreeSet, HashMap};

use bevy::asset::RenderAssetUsages;
use bevy::prelude::*;
use etgold_bsp::{BspFace, BspMap, FaceType};
use etgold_shader::{DeformVertexes, normalize_shader_name};

use super::{
    BatchContext, PreparedBatch, PreparedShadowCaster, parallel_map_chunks,
    should_skip_shadow_caster, take_deform,
};
use crate::render::bsp_loader::{
    BatchLightmap, MeshBatchBuilder, PvsCluster, ShadowCasterBuilder, face_lightmap_key,
    is_sky_face, should_skip_face,
};
use crate::render::coords::et_to_bevy_pos;
use crate::render::material::{Q3_META_ALLOW_FOLIAGE_SWAY, compute_exp_meta_flags, map_alpha_mode};
use crate::render::visual_lab::alpha_shadows::{
    AlphaCutoutShadowBatch, compute_batch_bounds_sphere, is_alpha_cutout_shadow_eligible,
};
use crate::render::visual_lab::water_waves::{
    MAX_ADAPTIVE_WATER_VERTICES, VisualLabWaterWaves, WaterSubdivGeometry,
    subdivide_horizontal_water_mesh,
};
use crate::render::visual_lab::{ATTRIBUTE_FOLIAGE_SWAY_WEIGHT, VisualLabFoliageSway};

/// Batches worldspawn faces and builds their meshes (see [`batch_worldspawn`]).
pub(super) fn prepare_world(
    ctx: &BatchContext,
    face_clusters: &[BTreeSet<i32>],
    foliage_scale: f32,
    water_tessellation_tier: u8,
) -> WorldBatches {
    let faces = batch_worldspawn(ctx, face_clusters, foliage_scale);
    build_world_batches(ctx, faces, water_tessellation_tier)
}

/// Spatial cell of foliage, transparent/blended, water and CPU-deformed world batches.
const WORLD_BATCH_CELL_SIZE: f32 = 4096.0;
/// Localized spatial cells per shader for distance/PVS HD texture streaming (#18).
const STREAM_BOUND_CELL_SIZE: f32 = 1024.0;

/// [`WORLD_BATCH_CELL_SIZE`] cell of `face`'s bounds centre (foliage: of its instance origins).
fn face_spatial_cell(bsp: &BspMap, face: &BspFace) -> [i32; 3] {
    let center = if let Some(verts) = bsp.face_vertices(face)
        && !verts.is_empty()
    {
        let sample_verts = if face.face_type == FaceType::Foliage {
            let num_verts = usize::try_from(face.patch_height).unwrap_or(0);
            if num_verts < verts.len() {
                &verts[num_verts..]
            } else {
                verts
            }
        } else {
            verts
        };
        let mut mins = glam::Vec3::splat(f32::INFINITY);
        let mut maxs = glam::Vec3::splat(f32::NEG_INFINITY);
        let mut any_finite = false;
        for v in sample_verts {
            if v.position.is_finite() {
                mins = mins.min(v.position);
                maxs = maxs.max(v.position);
                any_finite = true;
            }
        }
        if any_finite {
            (mins + maxs) * 0.5
        } else {
            glam::Vec3::ZERO
        }
    } else if face.lightmap_origin.is_finite() {
        face.lightmap_origin
    } else {
        glam::Vec3::ZERO
    };
    if !center.is_finite() {
        return [0, 0, 0];
    }
    [
        (center.x / WORLD_BATCH_CELL_SIZE).floor() as i32,
        (center.y / WORLD_BATCH_CELL_SIZE).floor() as i32,
        (center.z / WORLD_BATCH_CELL_SIZE).floor() as i32,
    ]
}

/// Bevy-space bounds and PVS clusters of one shader's faces within a [`STREAM_BOUND_CELL_SIZE`]
/// cell, keyed by `(shader_idx, cell)`.
pub(super) type StreamCells = HashMap<(usize, [i32; 3]), (Vec3, Vec3, BTreeSet<i32>)>;

/// Grows the [`StreamCells`] entry of `face` by its finite vertices.
fn add_stream_cell(
    cells: &mut StreamCells,
    bsp: &BspMap,
    face: &BspFace,
    shader_idx: usize,
    clusters: &BTreeSet<i32>,
) {
    let Some(verts) = bsp.face_vertices(face) else {
        return;
    };
    let mut fmin = Vec3::splat(f32::INFINITY);
    let mut fmax = Vec3::splat(f32::NEG_INFINITY);
    let mut any = false;
    for v in verts {
        if v.position.is_finite() {
            let bp = et_to_bevy_pos(v.position);
            fmin = fmin.min(bp);
            fmax = fmax.max(bp);
            any = true;
        }
    }
    if !any {
        return;
    }
    let mid = (fmin + fmax) * 0.5;
    let scell = [
        (mid.x / STREAM_BOUND_CELL_SIZE).floor() as i32,
        (mid.y / STREAM_BOUND_CELL_SIZE).floor() as i32,
        (mid.z / STREAM_BOUND_CELL_SIZE).floor() as i32,
    ];
    let slot = cells.entry((shader_idx, scell)).or_insert((
        Vec3::splat(f32::INFINITY),
        Vec3::splat(f32::NEG_INFINITY),
        BTreeSet::new(),
    ));
    slot.0 = slot.0.min(fmin);
    slot.1 = slot.1.max(fmax);
    slot.2.extend(clusters.iter().copied());
}

/// World batch key: `(cell, shader, lightmap binding, unclustered, foliage)`.
type WorldBatchKey = ([i32; 3], usize, BatchLightmap, bool, bool);

/// Worldspawn faces grouped into batches, before mesh building.
struct WorldFaces {
    batches: HashMap<WorldBatchKey, MeshBatchBuilder>,
    sky_clusters: BTreeSet<i32>,
    stream_cells: StreamCells,
}

/// Batches worldspawn (`*0`) faces by `(spatial_cell, shader_idx, lightmap_num)`, unioning all
/// leaves' PVS clusters per batch so draw-call / entity count drops substantially while retaining
/// spatial frustum & PVS bounds.
///
/// Static opaque and alpha-masked non-deformed non-foliage geometry coalesces map-wide into
/// `[0, 0, 0]` (ET BSPs are ~30k–100k triangles total, so halving draw calls and shadow casters
/// beats cell splitting on both CPU submission and GPU preprocessing). Foliage,
/// transparent/blended, water, and CPU-deformed faces keep [`WORLD_BATCH_CELL_SIZE`] spatial
/// cells for back-to-front sorting, frustum culling, and localized vertex updates.
///
/// Faces referenced by no clustered leaf get their own always-visible batch instead of poisoning
/// a clustered batch with `-1` (which `BspVisData` treats as visible from everywhere, #214).
/// Foliage faces batch apart so `r_drawfoliage` can toggle them live (#285).
fn batch_worldspawn(
    ctx: &BatchContext,
    face_clusters: &[BTreeSet<i32>],
    foliage_scale: f32,
) -> WorldFaces {
    let bsp = ctx.bsp;
    let mut out = WorldFaces {
        batches: HashMap::new(),
        sky_clusters: BTreeSet::new(),
        stream_cells: HashMap::new(),
    };
    let Some(ws_model) = bsp.worldspawn_model() else {
        return out;
    };
    for face_idx in ws_model.face_range {
        let face = &bsp.faces[face_idx];
        let Some((shader_idx, shader_def)) = ctx.face_shader(face) else {
            continue;
        };
        let clusters_for_face = &face_clusters[face_idx];
        if is_sky_face(bsp, face, shader_def) {
            out.sky_clusters.extend(clusters_for_face.iter().copied());
        }
        if should_skip_face(bsp, face, shader_def) {
            continue;
        }
        add_stream_cell(
            &mut out.stream_cells,
            bsp,
            face,
            shader_idx,
            clusters_for_face,
        );
        let foliage = face.face_type == FaceType::Foliage;
        let needs_spatial_cell = foliage
            || !shader_def.deform_vertexes.is_empty()
            || shader_def.pbr_hint.is_water
            || !matches!(
                map_alpha_mode(shader_def),
                AlphaMode::Opaque | AlphaMode::Mask(_)
            );
        let cell = if needs_spatial_cell {
            face_spatial_cell(bsp, face)
        } else {
            [0, 0, 0]
        };
        let (lm_key, lm_tile) = face_lightmap_key(ctx.lightmaps, face, shader_def);
        let unclustered = clusters_for_face.is_empty();
        let batch = out
            .batches
            .entry((cell, shader_idx, lm_key, unclustered, foliage))
            .or_insert_with(|| {
                let mut builder = ctx.new_builder(shader_def, lm_key.has_lightmap());
                builder.foliage_height_scale = Some(foliage_scale);
                builder
            });
        batch.clusters.extend(clusters_for_face.iter().copied());
        batch.uv1_tile = lm_tile;
        batch.append_face(bsp, face_idx, face);
    }
    out
}

/// Worldspawn batches, merged sun shadow casters and their load statistics.
pub(super) struct WorldBatches {
    pub(super) batches: Vec<PreparedBatch>,
    pub(super) shadow_casters: Vec<PreparedShadowCaster>,
    /// Every `(shader, has_lightmap)` material the batches need.
    pub(super) material_keys: BTreeSet<(usize, bool)>,
    pub(super) sky_clusters: Vec<i32>,
    pub(super) stream_cells: StreamCells,
    pub(super) foliage_instances: usize,
    pub(super) water_batches: usize,
    /// Every water-shaded batch, including `deformVertexes` oceans (Battery `ocean_*`) and angled
    /// surfaces that never get wave geometry: these still need the depth prepass for shorelines.
    pub(super) water_surface_batches: usize,
    pub(super) water_subdivided_vertices: usize,
    pub(super) alpha_shadow_batches: usize,
}

/// One world batch between face batching and its parallel mesh build.
struct WorldBatchWork {
    name: String,
    shader_idx: usize,
    has_lightmap: bool,
    deluxemap_page: Option<usize>,
    lightmap: Option<(Handle<Image>, Rect)>,
    pvs: PvsCluster,
    builder: MeshBatchBuilder,
    allow_sway: bool,
    is_water: bool,
    alpha_cutout_eligible: bool,
    deform_vertexes: Option<Vec<DeformVertexes>>,
    casts_shadows: bool,
    shadow_caster_group: Option<usize>,
    foliage: bool,
}

/// Classifies every worldspawn batch (sway, water, shadow casting), merges static opaque casters
/// into per-cell [`SunShadowCasterBatch`]es (#213) and builds all meshes in parallel.
fn build_world_batches(
    ctx: &BatchContext,
    faces: WorldFaces,
    water_tessellation_tier: u8,
) -> WorldBatches {
    let mut material_keys = BTreeSet::new();
    let mut shadow_group_indices: HashMap<[i32; 3], usize> = HashMap::new();
    let mut shadow_group_builders: Vec<([i32; 3], ShadowCasterBuilder)> = Vec::new();
    let mut foliage_instances = 0usize;
    let mut remaining_water_verts = MAX_ADAPTIVE_WATER_VERTICES;
    let mut water_subdivided_vertices = 0usize;
    let mut water_surface_batches = 0usize;
    let mut world_work = Vec::with_capacity(faces.batches.len());
    for ((cell, shader_idx, lm_key, _unclustered, foliage), mut builder) in faces.batches {
        foliage_instances += builder.foliage_instances;
        if builder.is_empty() {
            continue;
        }
        // Empty = unclustered batch: potentially visible from every cluster.
        let pvs = PvsCluster::from_clusters(builder.clusters.iter().copied().collect());
        let lightmap = lm_key.resolve(ctx.lightmaps);
        let has_lightmap = lightmap.is_some();
        let deluxemap_page = has_lightmap
            .then(|| lm_key.page_index(ctx.lightmaps))
            .flatten();
        material_keys.insert((shader_idx, has_lightmap));
        let def = ctx.shader_defs.get(shader_idx).map(|d| &**d);
        let has_deform = builder.deform.is_some() && def.is_some();
        let allow_sway = !has_deform
            && def.is_some_and(|def| {
                (compute_exp_meta_flags(def, has_lightmap, None) & Q3_META_ALLOW_FOLIAGE_SWAY) != 0
            });
        let shades_as_water = def.is_some_and(|def| def.pbr_hint.is_water);
        water_surface_batches += usize::from(shades_as_water);
        let is_water = !has_deform && shades_as_water;
        if is_water && water_tessellation_tier > 0 && remaining_water_verts >= 3 {
            // Visual-only horizontal water subdivision (#308); ClipMap is never touched.
            let added = subdivide_horizontal_water_mesh(
                &mut WaterSubdivGeometry {
                    positions: &mut builder.positions,
                    normals: &mut builder.normals,
                    uv0s: &mut builder.uv0s,
                    uv1s: &mut builder.uv1s,
                    colors: &mut builder.colors,
                    tangents: &mut builder.tangents,
                    indices: &mut builder.indices,
                },
                water_tessellation_tier,
                &mut remaining_water_verts,
            );
            water_subdivided_vertices += added;
        }
        let alpha_cutout_eligible = def.is_some_and(is_alpha_cutout_shadow_eligible);
        let deform_vertexes = if has_deform {
            def.map(|d| d.deform_vertexes.clone())
        } else {
            None
        };
        // Foliage-only batches (grass / bushes) skip the alpha-tested CSM passes (#213).
        let foliage_only = builder.solid_faces == 0;
        let mut casts_shadows =
            !foliage_only && !def.is_some_and(|def| should_skip_shadow_caster(def, has_lightmap));
        let mut shadow_caster_group = None;
        // Static opaque casters merge into their cell's depth-only sun caster (#213); alpha-tested
        // (cut-out), deformed and swaying batches keep casting with their own material.
        if casts_shadows
            && !has_deform
            && !allow_sway
            && let Some(def) = def
            && map_alpha_mode(def) == AlphaMode::Opaque
        {
            let group_idx = *shadow_group_indices.entry(cell).or_insert_with(|| {
                let idx = shadow_group_builders.len();
                shadow_group_builders.push((cell, ShadowCasterBuilder::default()));
                idx
            });
            let bsp_shader_name = ctx
                .bsp
                .shaders
                .get(shader_idx)
                .map_or(def.name.as_str(), |s| s.name.as_str());
            let group = &mut shadow_group_builders[group_idx].1;
            group.append_batch(&builder);
            group.shaders.insert(normalize_shader_name(bsp_shader_name));
            casts_shadows = false;
            shadow_caster_group = Some(group_idx);
        }
        world_work.push(WorldBatchWork {
            name: format!(
                "WorldBatch_{}_{}_{}_s{shader_idx}_lm{}",
                cell[0],
                cell[1],
                cell[2],
                lm_key.label()
            ),
            shader_idx,
            has_lightmap,
            deluxemap_page,
            lightmap,
            pvs,
            builder,
            allow_sway,
            is_water,
            alpha_cutout_eligible,
            deform_vertexes,
            casts_shadows,
            shadow_caster_group,
            foliage,
        });
    }

    // Build all world batch meshes (including MikkTSpace tangent generation) in parallel.
    let batches: Vec<PreparedBatch> =
        parallel_map_chunks(world_work, ctx.parallel_workers, |chunk| {
            chunk.into_iter().map(build_world_batch).collect()
        });
    let water_batches = batches.iter().filter(|b| b.water_waves.is_some()).count();
    let alpha_shadow_batches = batches.iter().filter(|b| b.alpha_cutout.is_some()).count();
    let shadow_casters = shadow_group_builders
        .into_iter()
        .map(|(cell, mut group)| PreparedShadowCaster {
            name: format!("SunShadowCasterBatch_{}_{}_{}", cell[0], cell[1], cell[2]),
            shaders: std::mem::take(&mut group.shaders),
            mesh: group.build_mesh(),
        })
        .collect();
    WorldBatches {
        batches,
        shadow_casters,
        material_keys,
        sky_clusters: faces.sky_clusters.into_iter().collect(),
        stream_cells: faces.stream_cells,
        foliage_instances,
        water_batches,
        water_surface_batches,
        water_subdivided_vertices,
        alpha_shadow_batches,
    }
}

/// Builds the mesh and per-batch Visual Lab state of one world batch.
fn build_world_batch(mut work: WorldBatchWork) -> PreparedBatch {
    let (deform, deform_aabb) = take_deform(&mut work.builder, work.deform_vertexes);
    // Per-vertex wind sway weights (#195); fully anchored batches stay static.
    let sway = work
        .allow_sway
        .then(|| VisualLabFoliageSway::from_geometry(&work.builder.positions, &work.builder.uv0s))
        .flatten();
    let water_waves = work
        .is_water
        .then(|| {
            VisualLabWaterWaves::from_geometry(
                &work.builder.positions,
                &work.builder.normals,
                &work.builder.indices,
            )
        })
        .flatten();
    let alpha_cutout = work.alpha_cutout_eligible.then(|| {
        let (center, radius) = compute_batch_bounds_sphere(&work.builder.positions);
        AlphaCutoutShadowBatch {
            default_casts_shadows: work.casts_shadows,
            center,
            radius,
        }
    });
    let mut mesh = work.builder.build_mesh();
    // Sway runs in the vertex stage (`q3_foliage_sway.wgsl`), selected by the weight attribute:
    // the mesh itself is static.
    let sway = sway.and_then(|(sway, weights)| {
        (mesh.count_vertices() == weights.len()).then(|| {
            mesh.insert_attribute(ATTRIBUTE_FOLIAGE_SWAY_WEIGHT, weights);
            sway
        })
    });
    // Visual Lab water waves run in the vertex stage (`Q3_WATER_WAVES_SHADER_HANDLE`), selected by
    // the damping attribute: the mesh itself stays static GPU-only (#95).
    if let Some(waves) = &water_waves {
        waves.insert_gpu_damping_attribute(&mut mesh);
    }
    if deform.is_none() {
        // Static geometry is never touched on the CPU again: GPU-only after upload (#204, #95).
        mesh.asset_usage = RenderAssetUsages::RENDER_WORLD;
    }
    PreparedBatch {
        name: work.name,
        shader_idx: work.shader_idx,
        has_lightmap: work.has_lightmap,
        deluxemap_page: work.deluxemap_page,
        lightmap: work.lightmap,
        pvs: work.pvs,
        mesh,
        sway,
        water_waves,
        alpha_cutout,
        deform,
        deform_aabb,
        casts_shadows: work.casts_shadows,
        shadow_caster_group: work.shadow_caster_group,
        foliage: work.foliage,
    }
}
