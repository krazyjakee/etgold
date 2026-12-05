//! Prop/scatter/HLOD/impostor/prefab spawning layers for `.egw` maps.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use bevy::prelude::*;
use etgold_bsp::{EgwInstance, EgwManifest};

use super::super::prefabs::{
    load_bsp_prefab_parts, read_glb_scene, scene_needs_embedded_alpha_images,
};
use super::super::{
    EgwBspPrefabEntity, EgwHlodClusterEntity, EgwImpostorChunkEntity, EgwImpostorQuad,
    EgwInstanceEntity, EgwInstanceLodTable, EgwLodMeshPart, EgwWorldEntity, EgwWorldRenderState,
    PreparedEgwAssets, gpu_culling, impostor, instance_level_model_path, lod, probes, props, stock,
};
use crate::hardware_profile::HardwareTier;
use crate::render::coords::et_to_bevy_pos;
use crate::render::lighting::{LightgridTemplate, MapEntity};
use crate::render::visual_lab::VisualLabFoliageSway;

pub(super) struct SpawnedLayerStats {
    pub(super) hlod_clusters: usize,
    pub(super) batched_scatter_instances: usize,
    pub(super) scatter_chunk_entities: usize,
    pub(super) impostor_chunk_entities: usize,
    pub(super) prop_count: usize,
    pub(super) prefabs: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct ScatterBatchKey {
    model_path: String,
    chunk: (i32, i32),
    lod_level: u8,
    part_index: usize,
}

struct ScatterBatchAccum {
    builder: props::StaticScatterBatchBuilder,
    material: crate::render::models::ModelMaterial,
    visibility_range: bevy::camera::visibility::VisibilityRange,
    /// The range's far end hands the props over to impostors / the cull distance (not to a
    /// coarser mesh LOD of the same chunk), see [`pad_scatter_far_end`].
    ends_at_far_cutoff: bool,
    casts_shadows: bool,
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
fn pad_scatter_far_end(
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
fn scatter_lod1_spec(inst: &EgwInstance) -> Result<Option<(&str, f32)>, ()> {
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

fn scatter_chunk_visibility_ranges(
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

fn spawn_hlod_clusters(
    commands: &mut Commands,
    instances: &[EgwInstance],
    models: &HashMap<String, props::EgwPropModel>,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
) -> usize {
    let mut cluster_members: BTreeMap<u32, Vec<&EgwInstance>> = BTreeMap::new();
    for inst in instances {
        if let Some(cluster_id) = inst.hlod_cluster {
            cluster_members.entry(cluster_id).or_default().push(inst);
        }
    }
    if cluster_members.is_empty() {
        return 0;
    }
    let hlod_mat = materials.add(StandardMaterial {
        base_color: Color::WHITE,
        perceptual_roughness: 0.94,
        reflectance: 0.08,
        ..default()
    });
    let mut hlod_clusters = 0usize;
    for (cluster_id, members) in cluster_members {
        let mut builder = props::HlodProxyBuilder::default();
        for inst in members {
            let Some(tf) = props::instance_transform(inst) else {
                continue;
            };
            let coarsest = instance_level_model_path(inst, lod::coarsest_lod_level(inst));
            let scene = [coarsest, inst.model_path.as_str()]
                .into_iter()
                .filter_map(|path| models.get(path))
                .find(|m| !m.parts.is_empty())
                .and_then(|m| m.scene.clone());
            let merged = scene.is_some_and(|scene| builder.add_scene(&scene, &tf));
            if !merged {
                match models.get(&inst.model_path).and_then(|m| m.info) {
                    Some(info) => {
                        builder.add_box(info.bounds_min, info.bounds_max, &tf, info.average_srgb);
                    }
                    None => builder.add_fallback_box(&tf),
                }
            }
        }
        let Some(mesh) = builder.build() else {
            continue;
        };
        hlod_clusters += 1;
        commands.spawn((
            Mesh3d(meshes.add(mesh)),
            MeshMaterial3d(hlod_mat.clone()),
            Transform::IDENTITY,
            Visibility::Hidden,
            // Distant HLOD cluster proxies sit beyond CSM shadow range.
            bevy::light::NotShadowCaster,
            EgwHlodClusterEntity { cluster_id },
            MapEntity,
            EgwWorldEntity,
            Name::new(format!("egw_hlod_{cluster_id}")),
        ));
    }
    hlod_clusters
}

fn finalize_scatter_batches(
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
                crate::render::models::ModelMaterial::Standard(h) => commands.spawn((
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
                crate::render::models::ModelMaterial::Enhanced(h) => commands.spawn((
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
            if let Some(sway) = sway {
                ec.insert(sway);
            }
            scatter_chunk_entities += 1;
        }
    }
    scatter_chunk_entities
}

fn spawn_bsp_prefabs(
    commands: &mut Commands,
    manifest: &EgwManifest,
    prepared: Option<&PreparedEgwAssets>,
    vfs_res: Option<&crate::render::MapVfsResource>,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
    images: &mut Assets<Image>,
) -> usize {
    let Some(vfs) = vfs_res else {
        return 0;
    };
    let mut prefabs = 0usize;
    let mut prefab_cache: HashMap<String, Vec<(Handle<Mesh>, Handle<StandardMaterial>)>> =
        HashMap::new();
    let mut prefab_mat_cache: HashMap<String, Handle<StandardMaterial>> = HashMap::new();
    for (idx, prefab) in manifest.bsp_prefabs.iter().enumerate() {
        let origin = Vec3::from_array(prefab.origin);
        let angles = Vec3::from_array(prefab.angles_deg);
        if !origin.is_finite() || !angles.is_finite() {
            continue;
        }
        let parts = prefab_cache
            .entry(prefab.bsp_path.clone())
            .or_insert_with(|| {
                let preparsed = prepared
                    .and_then(|p| p.prefab_bsps.get(&prefab.bsp_path))
                    .map(Arc::as_ref);
                load_bsp_prefab_parts(
                    &vfs.vfs,
                    &prefab.bsp_path,
                    preparsed,
                    meshes,
                    materials,
                    images,
                    &mut prefab_mat_cache,
                )
            })
            .clone();
        if parts.is_empty() {
            continue;
        }
        prefabs += 1;
        commands
            .spawn((
                Transform {
                    translation: et_to_bevy_pos(origin),
                    rotation: crate::render::vehicles::et_model_angles_to_bevy_quat(angles),
                    scale: Vec3::ONE,
                },
                Visibility::Inherited,
                EgwBspPrefabEntity {
                    prefab_index: idx,
                    portal_area: prefab.portal_area,
                },
                MapEntity,
                EgwWorldEntity,
                Name::new(format!("egw_prefab_{idx}")),
            ))
            .with_children(|parent| {
                for (mesh, mat) in &parts {
                    parent.spawn((Mesh3d(mesh.clone()), MeshMaterial3d(mat.clone())));
                }
            });
    }
    prefabs
}

/// Spawn one hidden-or-shown LOD group (a [`EgwLodMeshPart`]) under an `.egw` instance root.
/// Single-part LODs spawn directly as the `EgwLodMeshPart` entity without an extra wrapper node.
fn spawn_lod_group(
    parent: &mut ChildSpawnerCommands,
    parts: &[(Handle<Mesh>, crate::render::models::ModelMaterial)],
    meshes: &Assets<Mesh>,
    visibility: Visibility,
    cast_shadows: bool,
    visibility_range: Option<&bevy::camera::visibility::VisibilityRange>,
    probe_lit: bool,
) -> Entity {
    if let [(mesh, mat)] = parts {
        let mut ec = match mat {
            crate::render::models::ModelMaterial::Standard(h) => parent.spawn((
                Mesh3d(mesh.clone()),
                MeshMaterial3d(h.clone()),
                Transform::IDENTITY,
                visibility,
                EgwLodMeshPart,
            )),
            crate::render::models::ModelMaterial::Enhanced(h) => parent.spawn((
                Mesh3d(mesh.clone()),
                MeshMaterial3d(h.clone()),
                Transform::IDENTITY,
                visibility,
                EgwLodMeshPart,
            )),
        };
        if !cast_shadows {
            ec.insert(bevy::light::NotShadowCaster);
        }
        if let Some(range) = visibility_range {
            ec.insert(range.clone());
        }
        if probe_lit {
            ec.insert(LightgridTemplate(mat.clone()));
        }
        if let Some(sway) = meshes.get(mesh).and_then(VisualLabFoliageSway::from_mesh) {
            ec.insert((
                sway.padded_aabb(),
                bevy::camera::visibility::NoAutoAabb,
                sway,
            ));
        }
        return ec.id();
    }
    parent
        .spawn((Transform::IDENTITY, visibility, EgwLodMeshPart))
        .with_children(|group| {
            for (mesh, mat) in parts {
                let sway = meshes.get(mesh).and_then(VisualLabFoliageSway::from_mesh);
                if probe_lit {
                    let mut ec = match mat {
                        crate::render::models::ModelMaterial::Standard(h) => {
                            group.spawn((Mesh3d(mesh.clone()), MeshMaterial3d(h.clone())))
                        }
                        crate::render::models::ModelMaterial::Enhanced(h) => {
                            group.spawn((Mesh3d(mesh.clone()), MeshMaterial3d(h.clone())))
                        }
                    };
                    ec.insert(LightgridTemplate(mat.clone()));
                    if !cast_shadows {
                        ec.insert(bevy::light::NotShadowCaster);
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
                } else {
                    stock::spawn_part_with_options(
                        group,
                        mesh,
                        mat,
                        cast_shadows,
                        visibility_range,
                        sway,
                    );
                }
            }
        })
        .id()
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub(super) fn spawn_instances_and_layers(
    commands: &mut Commands,
    manifest: &EgwManifest,
    tier: Option<HardwareTier>,
    prepared: Option<&PreparedEgwAssets>,
    vfs_res: Option<&crate::render::MapVfsResource>,
    loaded_probe_grid: Option<&etgold_bsp::EgwProbeGrid>,
    mut stock_assets: Option<&mut stock::EgwStockAssets>,
    state: &mut EgwWorldRenderState,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
    images: &mut Assets<Image>,
    mut impostor_materials: Option<&mut Assets<impostor::EgwImpostorMaterial>>,
) -> SpawnedLayerStats {
    let mut models: HashMap<String, props::EgwPropModel> = HashMap::new();
    if let Some(vfs) = vfs_res {
        for inst in &manifest.instances {
            let paths = std::iter::once(&inst.model_path)
                .chain(inst.lod_models.iter().map(|lod| &lod.model_path));
            for path in paths {
                if !models.contains_key(path) {
                    let model = stock_assets
                        .as_deref_mut()
                        .and_then(|s| s.take_model(path))
                        .unwrap_or_else(|| {
                            props::load_prop_model(&vfs.vfs, path, meshes, materials)
                        });
                    models.insert(path.clone(), model);
                }
            }
        }
    }
    // One mesh per material instead of one per glTF primitive: fewer entities to cull and
    // extract, and fewer draws per view and shadow cascade (see `merge_parts_by_material`).
    for (path, model) in &mut models {
        if model.parts.len() > 1 && !stock::is_q3_model_path(path) {
            model.parts = props::merge_parts_by_material(std::mem::take(&mut model.parts), meshes);
        }
    }
    state.instance_table = Some(EgwInstanceLodTable::build(&manifest.instances, |path| {
        models.get(path).and_then(|m| m.info).map(|i| i.radius())
    }));

    let hlod_clusters =
        spawn_hlod_clusters(commands, &manifest.instances, &models, meshes, materials);

    let use_octahedral = impostor_materials.is_some()
        && impostor::octahedral_impostors_enabled(
            tier,
            std::env::var(impostor::EGW_OCTAHEDRAL_IMPOSTORS_ENV)
                .ok()
                .as_deref(),
        );
    if !use_octahedral {
        state.budget.octahedral_impostors = false;
        state.base_budget.octahedral_impostors = false;
    }

    struct BakedArchetype {
        sphere_center_bevy: Vec3,
        sphere_radius: f32,
        material: Handle<impostor::EgwImpostorMaterial>,
    }
    let mut baked_impostors: HashMap<String, Option<BakedArchetype>> = HashMap::new();
    let mut impostor_chunks: BTreeMap<(String, (i32, i32)), impostor::ImpostorChunkBuilder> =
        BTreeMap::new();

    let imp_dist = state.budget.impostor_switch_distance;
    // Align impostor fade-in with the lower edge of the `Impostor -> Mesh` hysteresis deadband
    // (`imp_dist * (1 - LOD_HYSTERESIS_FRACTION)`) so an approaching prop is always 100% opaque
    // as an impostor until the exact distance where its 3D mesh root becomes visible again (no
    // invisible gap between fade-in and hysteresis switch).
    let imp_fade_end = imp_dist * (1.0 - lod::LOD_HYSTERESIS_FRACTION);
    let fade_half = impostor::IMPOSTOR_FADE_HALF_WIDTH;
    let imp_fade_start = (imp_fade_end - fade_half).max(0.0);
    let lod_fade_half = 384.0_f32;
    // `r_lodDistanceScale` applied to the manifest's own per-prop LOD hand-over distances, so the
    // GPU dither bands stay aligned with the CPU pass (`EgwRenderBudget::prop_lod_distance`).
    let lod_scale = state.budget.effective_lod_distance_scale();
    let max_prop_cull = state
        .budget
        .cosmetic_cull_distance
        .max(state.budget.lod_prop_cull_distance);
    let chunk_fade_range = Vec4::new(
        imp_fade_start,
        imp_fade_end,
        (max_prop_cull - fade_half * 1.5).max(imp_dist),
        max_prop_cull,
    );

    // Pre-count qualifying outdoor scatter props per `(archetype, chunk)` so dense foliage/rock
    // clusters collapse into GPU-culled, `VisibilityRange`-switched chunk batches.
    let mut scatter_chunk_counts: HashMap<(&str, (i32, i32)), usize> = HashMap::new();
    for inst in &manifest.instances {
        if inst.gameplay_occluder
            || inst.hlod_cluster.is_some()
            || inst.portal_area >= 0
            || stock::is_q3_model_path(&inst.model_path)
            || props::instance_transform(inst).is_none()
        {
            continue;
        }
        let Ok(lod1_spec) = scatter_lod1_spec(inst) else {
            continue;
        };
        let Some(primary) = models.get(&inst.model_path).filter(|m| !m.parts.is_empty()) else {
            continue;
        };
        if !primary.parts.iter().all(|(h, _)| meshes.get(h).is_some()) {
            continue;
        }
        if let Some((lod1_path, _)) = lod1_spec
            && let Some(m1) = models.get(lod1_path).filter(|m| !m.parts.is_empty())
            && !m1.parts.iter().all(|(h, _)| meshes.get(h).is_some())
        {
            continue;
        }
        let probe_lit = loaded_probe_grid.is_some_and(|grid| {
            probes::is_position_sheltered_or_lit(
                grid,
                Vec3::from_array(inst.origin) + Vec3::new(0.0, 0.0, 32.0),
            )
        });
        if probe_lit {
            continue;
        }
        let chunk_key = props::scatter_chunk_key([inst.origin[0], inst.origin[1]]);
        *scatter_chunk_counts
            .entry((inst.model_path.as_str(), chunk_key))
            .or_insert(0) += 1;
    }

    let mut scatter_batches: BTreeMap<ScatterBatchKey, ScatterBatchAccum> = BTreeMap::new();
    let mut batched_scatter_instances = 0usize;
    let mut prop_count = 0usize;
    let mut impostors: HashMap<String, (Handle<Mesh>, Handle<StandardMaterial>, Vec3)> =
        HashMap::new();
    for (idx, inst) in manifest.instances.iter().enumerate() {
        let Some(primary) = models.get(&inst.model_path).filter(|m| !m.parts.is_empty()) else {
            continue;
        };
        let Some(root_tf) = props::instance_transform(inst) else {
            continue;
        };
        let prop_radius = primary
            .info
            .map_or(lod::DEFAULT_PROP_BOUND_RADIUS, |i| i.radius())
            * root_tf.scale.x;
        let primary_casts_shadows =
            inst.gameplay_occluder || props::prop_should_cast_shadow(0, false, false, prop_radius);

        let stock_md3 = stock::is_q3_model_path(&inst.model_path);
        let mut chunked_impostor = false;
        if use_octahedral && !inst.gameplay_occluder && inst.hlod_cluster.is_none() && !stock_md3 {
            let entry = baked_impostors
                .entry(inst.model_path.clone())
                .or_insert_with(|| {
                    let coarsest_path =
                        instance_level_model_path(inst, lod::coarsest_lod_level(inst));
                    // Prefer LOD0 (`inst.model_path`) when baking the archetype atlas once at load
                    // so distant foliage/tree impostors preserve the full canopy silhouette rather
                    // than baking a sparser LOD1 approximation.
                    let (chosen_path, scene) = [inst.model_path.as_str(), coarsest_path]
                        .into_iter()
                        .filter_map(|p| {
                            models.get(p).and_then(|m| m.scene.as_ref()).map(|s| (p, s))
                        })
                        .next()?;
                    // Re-read embedded glTF images once per masked archetype when stripped.
                    let reloaded_scene = if scene_needs_embedded_alpha_images(scene) {
                        vfs_res.and_then(|v| read_glb_scene(&v.vfs, chosen_path))
                    } else {
                        None
                    };
                    let bake_scene = reloaded_scene.as_ref().unwrap_or(scene.as_ref());
                    let vfs_shaders = vfs_res.map(|v| (v.vfs.as_ref(), v.shaders.as_ref()));
                    let atlas = impostor::bake_hemi_octahedral_atlas_from_vfs(
                        bake_scene,
                        primary.info.as_ref(),
                        impostor::IMPOSTOR_ATLAS_GRID,
                        impostor::IMPOSTOR_CELL_PIXELS,
                        vfs_shaders,
                    )?;
                    let imp_mats = impostor_materials.as_deref_mut()?;
                    let material = impostor::create_impostor_material(
                        &atlas,
                        chunk_fade_range,
                        images,
                        imp_mats,
                    );
                    Some(BakedArchetype {
                        sphere_center_bevy: atlas.sphere_center_bevy,
                        sphere_radius: atlas.sphere_radius,
                        material,
                    })
                });
            if let Some(baked) = entry {
                let center_world = root_tf.transform_point(baked.sphere_center_bevy);
                let world_radius = baked.sphere_radius * root_tf.scale.x;
                let yaw_rad = inst.angles_deg[1].to_radians();
                let chunk_key = impostor::impostor_chunk_key([inst.origin[0], inst.origin[1]]);
                impostor_chunks
                    .entry((inst.model_path.clone(), chunk_key))
                    .or_default()
                    .push(center_world, world_radius, yaw_rad, [1.0, 1.0, 1.0, 1.0]);
                chunked_impostor = true;
            }
        }

        let probe_lit = loaded_probe_grid.is_some_and(|grid| {
            probes::is_position_sheltered_or_lit(
                grid,
                Vec3::from_array(inst.origin) + Vec3::new(0.0, 0.0, 32.0),
            )
        });

        let scatter_chunk = props::scatter_chunk_key([inst.origin[0], inst.origin[1]]);
        let scatter_lod1 = scatter_lod1_spec(inst);
        let qualifies_scatter = !inst.gameplay_occluder
            && inst.hlod_cluster.is_none()
            && inst.portal_area < 0
            && scatter_lod1.is_ok()
            && !stock_md3
            && !probe_lit
            && scatter_chunk_counts
                .get(&(inst.model_path.as_str(), scatter_chunk))
                .copied()
                .unwrap_or(0)
                >= props::SCATTER_BATCH_MIN_INSTANCES;
        if qualifies_scatter {
            let lod1_spec = scatter_lod1.ok().flatten();
            let lod1_model = lod1_spec
                .and_then(|(path, _)| models.get(path))
                .filter(|m| !m.parts.is_empty());
            let far_cutoff = if chunked_impostor {
                imp_fade_end
            } else if lod1_model.is_some() {
                max_prop_cull
            } else {
                state.budget.cosmetic_cull_distance
            };
            let lod1_cutoff = lod1_spec.map(|(_, d)| d * lod_scale);
            let lod0_cutoff = lod1_cutoff.map_or(far_cutoff, |d| d.min(far_cutoff));
            let (s_lod0_range, s_lod1_range) = scatter_chunk_visibility_ranges(
                lod1_model.is_some(),
                lod0_cutoff,
                lod_fade_half,
                far_cutoff,
                fade_half,
            );
            // Without a LOD1 batch the LOD0 range itself ends at the far cutoff.
            let lod0_ends_at_far_cutoff = s_lod1_range.is_none();
            let mut merged_any = false;
            for (part_index, (mesh_handle, mat)) in primary.parts.iter().enumerate() {
                if let Some(src_mesh) = meshes.get(mesh_handle) {
                    let key = ScatterBatchKey {
                        model_path: inst.model_path.clone(),
                        chunk: scatter_chunk,
                        lod_level: 0,
                        part_index,
                    };
                    let entry = scatter_batches
                        .entry(key)
                        .or_insert_with(|| ScatterBatchAccum {
                            builder: props::StaticScatterBatchBuilder::default(),
                            material: mat.clone(),
                            visibility_range: s_lod0_range.clone(),
                            ends_at_far_cutoff: lod0_ends_at_far_cutoff,
                            casts_shadows: primary_casts_shadows,
                        });
                    entry.casts_shadows |= primary_casts_shadows;
                    if entry.builder.push_mesh(src_mesh, &root_tf) {
                        merged_any = true;
                    }
                }
            }
            if let (Some(m1), Some(lod1_range)) = (lod1_model, s_lod1_range) {
                let lod1_shadows = props::prop_should_cast_shadow(1, false, false, prop_radius);
                for (part_index, (mesh_handle, mat)) in m1.parts.iter().enumerate() {
                    if let Some(src_mesh) = meshes.get(mesh_handle) {
                        let key = ScatterBatchKey {
                            model_path: inst.model_path.clone(),
                            chunk: scatter_chunk,
                            lod_level: 1,
                            part_index,
                        };
                        let entry =
                            scatter_batches
                                .entry(key)
                                .or_insert_with(|| ScatterBatchAccum {
                                    builder: props::StaticScatterBatchBuilder::default(),
                                    material: mat.clone(),
                                    visibility_range: lod1_range.clone(),
                                    ends_at_far_cutoff: true,
                                    casts_shadows: lod1_shadows,
                                });
                        entry.casts_shadows |= lod1_shadows;
                        let _ = entry.builder.push_mesh(src_mesh, &root_tf);
                    }
                }
            }
            if merged_any {
                batched_scatter_instances += 1;
                continue;
            }
        }

        // Flat fallback quad impostor when octahedral baking isn't active/available (e.g. Software
        // tier or headless tests without `EgwImpostorMaterialPlugin`).
        let collapsible = !chunked_impostor
            && !inst.gameplay_occluder
            && inst.lod_models.is_empty()
            && !stock_md3;
        let impostor = collapsible.then(|| {
            impostors
                .entry(inst.model_path.clone())
                .or_insert_with(|| {
                    let info = primary.info.as_ref();
                    let (mesh, offset) = props::build_prop_impostor(info);
                    (
                        meshes.add(mesh),
                        materials.add(props::prop_impostor_material(info)),
                        offset,
                    )
                })
                .clone()
        });

        // Native GPU `VisibilityRange` dithered cross-fade along the whole LOD chain
        // (`LOD0 <-> LOD1 <-> ... <-> Impostor`) for every prop that has LOD models, so no mesh
        // swap is a single-frame pop on fog-free worlds (#139). Props without a baked impostor
        // (occluders, HLOD cluster members, tiers without octahedral impostors) keep their
        // coarsest model until the CPU pass hides the root.
        //
        // `lod_chain` holds the prop's distinct drawable models, finest first.
        // `lod_models[j].max_distance` is hand-over `j` under both manifest conventions:
        // `[primary @ near, lod1 @ far]` and the `lod1_model` shorthand `[lod1 @ switch]`.
        let mut lod_chain: Vec<&str> = vec![inst.model_path.as_str()];
        for lod in &inst.lod_models {
            let path = lod.model_path.as_str();
            if !lod_chain.contains(&path) && models.get(path).is_some_and(|m| !m.parts.is_empty()) {
                lod_chain.push(path);
            }
        }
        let dithered_lods = lod_chain.len() > 1;
        let lod_ranges = if dithered_lods {
            let boundaries: Vec<f32> = inst
                .lod_models
                .iter()
                .take(lod_chain.len() - 1)
                .map(|lod| lod.max_distance * lod_scale)
                .collect();
            dithered_lod_chain_ranges(
                &boundaries,
                lod_fade_half,
                chunked_impostor.then_some((imp_fade_start, imp_fade_end)),
            )
        } else {
            Vec::new()
        };
        let lod_range_for = |path: &str| {
            lod_chain
                .iter()
                .position(|p| *p == path)
                .and_then(|level| lod_ranges.get(level))
        };

        prop_count += 1;

        // Flatten single-LOD single-part props directly onto their root entity (zero
        // `EgwLodMeshPart` child entities and zero `Transform` hierarchy traversal overhead).
        if inst.lod_models.is_empty()
            && primary.parts.len() == 1
            && impostor.is_none()
            && !dithered_lods
            && let [(mesh, mat)] = primary.parts.as_slice()
        {
            let mut ent = EgwInstanceEntity::new(idx, Vec::new(), None);
            ent.chunked_impostor = chunked_impostor;
            ent.flat_root_mesh = true;

            let mut root_cmd = match mat {
                crate::render::models::ModelMaterial::Standard(h) => commands.spawn((
                    Mesh3d(mesh.clone()),
                    MeshMaterial3d(h.clone()),
                    root_tf,
                    Visibility::Inherited,
                    MapEntity,
                    EgwWorldEntity,
                    ent,
                )),
                crate::render::models::ModelMaterial::Enhanced(h) => commands.spawn((
                    Mesh3d(mesh.clone()),
                    MeshMaterial3d(h.clone()),
                    root_tf,
                    Visibility::Inherited,
                    MapEntity,
                    EgwWorldEntity,
                    ent,
                )),
            };
            if !primary_casts_shadows {
                root_cmd.insert(bevy::light::NotShadowCaster);
            }
            if probe_lit {
                root_cmd.insert((probes::EgwProbeLit, LightgridTemplate(mat.clone())));
            }
            if let Some(sway) = meshes.get(mesh).and_then(VisualLabFoliageSway::from_mesh) {
                root_cmd.insert((
                    sway.padded_aabb(),
                    bevy::camera::visibility::NoAutoAabb,
                    sway,
                ));
            }
            continue;
        }

        let mut lod_levels: Vec<Entity> = Vec::with_capacity(1 + inst.lod_models.len());
        let mut impostor_entity = None;
        let root_entity = commands
            .spawn((root_tf, Visibility::default(), MapEntity, EgwWorldEntity))
            .with_children(|parent| {
                let primary_root = spawn_lod_group(
                    parent,
                    &primary.parts,
                    meshes,
                    Visibility::Inherited,
                    primary_casts_shadows,
                    lod_range_for(inst.model_path.as_str()),
                    probe_lit,
                );
                lod_levels.push(primary_root);
                let mut spawned: Vec<(&str, Entity)> =
                    vec![(inst.model_path.as_str(), primary_root)];
                for (lod_idx, lod) in inst.lod_models.iter().enumerate() {
                    let path = lod.model_path.as_str();
                    let entity = if let Some(&(_, e)) = spawned.iter().find(|(p, _)| *p == path) {
                        e
                    } else if let Some(model) = models.get(path).filter(|m| !m.parts.is_empty()) {
                        let vis = if dithered_lods {
                            Visibility::Inherited
                        } else {
                            Visibility::Hidden
                        };
                        let lod_casts_shadows = inst.gameplay_occluder
                            || props::prop_should_cast_shadow(
                                lod_idx + 1,
                                false,
                                false,
                                prop_radius,
                            );
                        let e = spawn_lod_group(
                            parent,
                            &model.parts,
                            meshes,
                            vis,
                            lod_casts_shadows,
                            lod_range_for(path),
                            probe_lit,
                        );
                        spawned.push((path, e));
                        e
                    } else {
                        // Missing LOD model: keep drawing the next finer level.
                        lod_levels.last().copied().unwrap_or(primary_root)
                    };
                    lod_levels.push(entity);
                }
                impostor_entity = impostor.map(|(imp_mesh, imp_mat, imp_offset)| {
                    parent
                        .spawn((
                            Mesh3d(imp_mesh),
                            MeshMaterial3d(imp_mat),
                            Transform::from_translation(imp_offset),
                            Visibility::Hidden,
                            // Camera-facing quads would cast view-dependent shadows.
                            bevy::light::NotShadowCaster,
                            EgwImpostorQuad,
                        ))
                        .id()
                });
            })
            .id();
        let mut ent = EgwInstanceEntity::new(idx, lod_levels, impostor_entity);
        ent.dithered_lods = dithered_lods;
        ent.chunked_impostor = chunked_impostor;
        let mut root_cmd = commands.entity(root_entity);
        root_cmd.insert(ent);
        if probe_lit {
            root_cmd.insert(probes::EgwProbeLit);
        }
    }

    let scatter_chunk_entities = finalize_scatter_batches(commands, scatter_batches, meshes);
    state.scatter_stats = gpu_culling::EgwScatterStats {
        batched_instances: batched_scatter_instances,
        scatter_chunk_entities,
    };

    let mut impostor_chunk_entities = 0usize;
    for ((model_path, (cx, cy)), builder) in impostor_chunks {
        let Some(Some(baked)) = baked_impostors.get(&model_path) else {
            continue;
        };
        let Some((mesh, aabb)) = builder.build() else {
            continue;
        };
        impostor_chunk_entities += 1;
        commands.spawn((
            Mesh3d(meshes.add(mesh)),
            MeshMaterial3d(baked.material.clone()),
            Transform::IDENTITY,
            aabb,
            bevy::camera::visibility::NoAutoAabb,
            Visibility::Inherited,
            bevy::light::NotShadowCaster,
            EgwImpostorChunkEntity,
            MapEntity,
            EgwWorldEntity,
            Name::new(format!("egw_impostor_chunk_{cx}_{cy}")),
        ));
    }
    drop(models);

    let prefabs = spawn_bsp_prefabs(
        commands, manifest, prepared, vfs_res, meshes, materials, images,
    );

    SpawnedLayerStats {
        hlod_clusters,
        batched_scatter_instances,
        scatter_chunk_entities,
        impostor_chunk_entities,
        prop_count,
        prefabs,
    }
}

/// Far end (Quake units) of a dithered LOD range that the GPU never closes: the prop stays drawn
/// until [`super::super::update_egw_world_instance_lod_system`] hides its root (cull or HLOD
/// hand-over).
const LOD_RANGE_NO_END: f32 = 1.0e9;

/// Dithered [`bevy::camera::visibility::VisibilityRange`] for each distinct model of one prop's
/// LOD chain, finest first (`boundaries.len() + 1` ranges).
///
/// `boundaries[j]` is the camera distance at which model `j` hands over to model `j + 1`; the two
/// cross-dither over `fade_half` either side of it, so a LOD swap is never a single-frame pop.
/// `far_fade` is the `(start, end)` band over which the coarsest model dithers out into the prop's
/// baked impostor (`None`: it has no impostor and is drawn until the CPU pass hides the prop).
/// Out-of-order boundaries are clamped so the ranges always stay ordered and gap-free.
fn dithered_lod_chain_ranges(
    boundaries: &[f32],
    fade_half: f32,
    far_fade: Option<(f32, f32)>,
) -> Vec<bevy::camera::visibility::VisibilityRange> {
    let far_limit = far_fade.map_or(LOD_RANGE_NO_END, |(_, end)| end.max(0.0));
    let mut ranges = Vec::with_capacity(boundaries.len() + 1);
    let mut start = 0.0_f32..0.0_f32;
    let mut previous = 0.0_f32;
    for &boundary in boundaries {
        // `f32::max` / `f32::min` ignore NaN, so a bad distance degrades to the previous one.
        let boundary = boundary.max(previous).min(far_limit);
        let lo = (boundary - fade_half).max(start.end);
        let hi = (boundary + fade_half).min(far_limit).max(lo);
        ranges.push(bevy::camera::visibility::VisibilityRange {
            start_margin: start,
            end_margin: lo..hi,
            use_aabb: false,
        });
        start = lo..hi;
        previous = boundary;
    }
    let end_margin = match far_fade {
        Some((fade_start, fade_end)) => {
            let lo = fade_start.max(start.end);
            lo..(fade_end + 64.0).max(lo)
        }
        None => LOD_RANGE_NO_END..LOD_RANGE_NO_END,
    };
    ranges.push(bevy::camera::visibility::VisibilityRange {
        start_margin: start,
        end_margin,
        use_aabb: false,
    });
    ranges
}

#[cfg(test)]
mod tests {
    use etgold_bsp::EgwLodEntry;

    use super::*;

    fn instance_with_lods(model: &str, lods: &[(&str, f32)]) -> EgwInstance {
        EgwInstance {
            model_path: model.to_owned(),
            origin: [0.0, 0.0, 0.0],
            angles_deg: [0.0, 0.0, 0.0],
            scale: 1.0,
            portal_area: -1,
            hlod_cluster: None,
            gameplay_occluder: false,
            lod_models: lods
                .iter()
                .map(|&(p, d)| EgwLodEntry {
                    model_path: p.to_owned(),
                    max_distance: d,
                })
                .collect(),
        }
    }

    #[test]
    fn scatter_lod1_spec_accepts_both_single_and_explicit_two_tier_conventions() {
        let single = instance_with_lods("props/tree.glb", &[]);
        assert_eq!(scatter_lod1_spec(&single), Ok(None));

        let same_only = instance_with_lods("props/tree.glb", &[("props/tree.glb", 2000.0)]);
        assert_eq!(scatter_lod1_spec(&same_only), Ok(None));

        let shorthand = instance_with_lods("props/tree.glb", &[("props/tree_lod1.glb", 2500.0)]);
        assert_eq!(
            scatter_lod1_spec(&shorthand),
            Ok(Some(("props/tree_lod1.glb", 2500.0)))
        );

        // `showcase::prop_lods` convention: `[primary @ near, lod1 @ far]`.
        let explicit_two_tier = instance_with_lods(
            "props/tree.glb",
            &[
                ("props/tree.glb", 1800.0),
                ("props/tree_lod1.glb", 40_000.0),
            ],
        );
        assert_eq!(
            scatter_lod1_spec(&explicit_two_tier),
            Ok(Some(("props/tree_lod1.glb", 1800.0)))
        );

        let three_tier = instance_with_lods(
            "props/tree.glb",
            &[
                ("props/tree.glb", 1000.0),
                ("props/tree_lod1.glb", 2500.0),
                ("props/tree_lod2.glb", 40_000.0),
            ],
        );
        assert_eq!(scatter_lod1_spec(&three_tier), Err(()));
    }
}
