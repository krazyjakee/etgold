//! Prop/scatter/HLOD/impostor/prefab spawning layers for `.egw` maps.

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap, HashSet};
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
use super::scatter_chunks::{
    ScatterBatchAccum, ScatterBatchKey, finalize_scatter_batches, scatter_chunk_visibility_ranges,
    scatter_lod1_spec,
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

fn spawn_bsp_prefabs(
    commands: &mut Commands,
    manifest: &EgwManifest,
    mut prepared: Option<&mut PreparedEgwAssets>,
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
    let mut prepared_textures = prepared
        .as_deref_mut()
        .map(|p| std::mem::take(&mut p.prefab_textures));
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
                    .as_deref()
                    .and_then(|p| p.prefab_bsps.get(&prefab.bsp_path))
                    .map(Arc::as_ref);
                load_bsp_prefab_parts(
                    &vfs.vfs,
                    &prefab.bsp_path,
                    preparsed,
                    prepared_textures.as_mut(),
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

/// Tree foliage canopies (`!gameplay_occluder`, `prop_radius >= 128.0`, double-sided
/// `AlphaMode::Mask`) still cast full dappled shadows onto terrain, trunks, buildings, and
/// players, but skip CSM self-shadow receiving (`NotShadowReceiver`) so overlapping double-sided
/// leaf cards never band into dark shadow stripes or jump brightness across LOD0 -> LOD1 ->
/// Impostor and CSM cascade edges.
fn part_receives_shadows(
    mat: &crate::render::models::ModelMaterial,
    gameplay_occluder: bool,
    prop_radius: f32,
    q3_materials: Option<&Assets<crate::render::material::Q3EnhancedMaterial>>,
    materials: &Assets<StandardMaterial>,
) -> bool {
    if gameplay_occluder || prop_radius < 128.0 {
        return true;
    }
    let is_double_sided_mask = match mat {
        crate::render::models::ModelMaterial::Enhanced(h) => q3_materials
            .and_then(|assets| assets.get(h))
            .is_some_and(|m| {
                m.base.double_sided && matches!(m.base.alpha_mode, AlphaMode::Mask(_))
            }),
        crate::render::models::ModelMaterial::Standard(h) => materials
            .get(h)
            .is_some_and(|m| m.double_sided && matches!(m.alpha_mode, AlphaMode::Mask(_))),
    };
    !is_double_sided_mask
}

/// Spawn one hidden-or-shown LOD group (a [`EgwLodMeshPart`]) under an `.egw` instance root.
/// Single-part LODs spawn directly as the `EgwLodMeshPart` entity without an extra wrapper node.
#[allow(clippy::too_many_arguments)]
fn spawn_lod_group(
    parent: &mut ChildSpawnerCommands,
    parts: &[(Handle<Mesh>, crate::render::models::ModelMaterial)],
    meshes: &Assets<Mesh>,
    materials: &Assets<StandardMaterial>,
    q3_materials: Option<&Assets<crate::render::material::Q3EnhancedMaterial>>,
    gameplay_occluder: bool,
    prop_radius: f32,
    visibility: Visibility,
    cast_shadows: bool,
    visibility_range: Option<&bevy::camera::visibility::VisibilityRange>,
    probe_lit: bool,
) -> Entity {
    if let [(mesh, mat)] = parts {
        let receive_shadows =
            part_receives_shadows(mat, gameplay_occluder, prop_radius, q3_materials, materials);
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
        if !receive_shadows {
            ec.insert(bevy::light::NotShadowReceiver);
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
                let receive_shadows = part_receives_shadows(
                    mat,
                    gameplay_occluder,
                    prop_radius,
                    q3_materials,
                    materials,
                );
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
                } else {
                    stock::spawn_part_with_options(
                        group,
                        mesh,
                        mat,
                        cast_shadows,
                        receive_shadows,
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
    mut prepared: Option<&mut PreparedEgwAssets>,
    vfs_res: Option<&crate::render::MapVfsResource>,
    loaded_probe_grid: Option<&etgold_bsp::EgwProbeGrid>,
    mut stock_assets: Option<&mut stock::EgwStockAssets>,
    state: &mut EgwWorldRenderState,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
    images: &mut Assets<Image>,
    impostor_materials: Option<&mut Assets<impostor::EgwImpostorMaterial>>,
    q3_materials: Option<&Assets<crate::render::material::Q3EnhancedMaterial>>,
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

    if use_octahedral && let Some(imp_mats) = impostor_materials {
        let mut seen_imp: HashSet<&str> = HashSet::new();
        type ImpostorBakeItem<'a> = (
            &'a str,
            &'a str,
            Arc<etgold_models::GlbScene>,
            Option<props::EgwPropModelInfo>,
        );
        let mut to_bake: Vec<ImpostorBakeItem<'_>> = Vec::new();
        for inst in &manifest.instances {
            if inst.gameplay_occluder
                || inst.hlod_cluster.is_some()
                || stock::is_q3_model_path(&inst.model_path)
            {
                continue;
            }
            if !seen_imp.insert(inst.model_path.as_str()) {
                continue;
            }
            let Some(primary) = models.get(&inst.model_path).filter(|m| !m.parts.is_empty()) else {
                continue;
            };
            if let Some(prebaked) = prepared
                .as_deref_mut()
                .and_then(|p| p.baked_impostors.remove(&inst.model_path))
            {
                let archetype = prebaked.map(|atlas| {
                    let sphere_center_bevy = atlas.sphere_center_bevy;
                    let sphere_radius = atlas.sphere_radius;
                    let material = impostor::create_impostor_material_owned(
                        atlas,
                        chunk_fade_range,
                        images,
                        imp_mats,
                    );
                    BakedArchetype {
                        sphere_center_bevy,
                        sphere_radius,
                        material,
                    }
                });
                baked_impostors.insert(inst.model_path.clone(), archetype);
                continue;
            }
            let coarsest_path = instance_level_model_path(inst, lod::coarsest_lod_level(inst));
            // Prefer LOD0 (`inst.model_path`) when baking the archetype atlas once at load so
            // distant foliage/tree impostors preserve the full canopy silhouette rather than
            // baking a sparser LOD1 approximation.
            let Some((chosen_path, scene)) = [inst.model_path.as_str(), coarsest_path]
                .into_iter()
                .filter_map(|p| models.get(p).and_then(|m| m.scene.as_ref()).map(|s| (p, s)))
                .next()
            else {
                baked_impostors.insert(inst.model_path.clone(), None);
                continue;
            };
            to_bake.push((
                inst.model_path.as_str(),
                chosen_path,
                Arc::clone(scene),
                primary.info,
            ));
        }

        let vfs_shaders = vfs_res.map(|v| (v.vfs.as_ref(), v.shaders.as_ref()));
        let bake_one = |chosen_path: &str,
                        scene: &etgold_models::GlbScene,
                        info: Option<props::EgwPropModelInfo>| {
            let reloaded_scene = if scene_needs_embedded_alpha_images(scene) {
                vfs_res.and_then(|v| read_glb_scene(&v.vfs, chosen_path))
            } else {
                None
            };
            let bake_scene = reloaded_scene.as_ref().unwrap_or(scene);
            impostor::bake_hemi_octahedral_atlas_from_vfs(
                bake_scene,
                info.as_ref(),
                impostor::IMPOSTOR_ATLAS_GRID,
                impostor::IMPOSTOR_CELL_PIXELS,
                vfs_shaders,
            )
        };
        let bake_one_ref = &bake_one;
        let baked_results: Vec<(&str, Option<impostor::BakedImpostorAtlas>)> = if to_bake.len() <= 1
        {
            to_bake
                .iter()
                .map(|(model_path, chosen_path, scene, info)| {
                    (*model_path, bake_one_ref(chosen_path, scene, *info))
                })
                .collect()
        } else {
            let worker_count = std::thread::available_parallelism()
                .map_or(2, usize::from)
                .min(to_bake.len())
                .max(1);
            let chunk_size = to_bake.len().div_ceil(worker_count);
            std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(worker_count);
                for chunk in to_bake.chunks(chunk_size) {
                    handles.push(scope.spawn(move || {
                        let mut local = Vec::with_capacity(chunk.len());
                        for (model_path, chosen_path, scene, info) in chunk {
                            local.push((*model_path, bake_one_ref(chosen_path, scene, *info)));
                        }
                        local
                    }));
                }
                let mut out = Vec::with_capacity(to_bake.len());
                for handle in handles {
                    if let Ok(local) = handle.join() {
                        out.extend(local);
                    }
                }
                out
            })
        };
        for (model_path, opt_atlas) in baked_results {
            let archetype = opt_atlas.map(|atlas| {
                let sphere_center_bevy = atlas.sphere_center_bevy;
                let sphere_radius = atlas.sphere_radius;
                let material = impostor::create_impostor_material_owned(
                    atlas,
                    chunk_fade_range,
                    images,
                    imp_mats,
                );
                BakedArchetype {
                    sphere_center_bevy,
                    sphere_radius,
                    material,
                }
            });
            baked_impostors.insert(model_path.to_owned(), archetype);
        }
    }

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
        if use_octahedral
            && !inst.gameplay_occluder
            && inst.hlod_cluster.is_none()
            && !stock_md3
            && let Some(Some(baked)) = baked_impostors.get(&inst.model_path)
        {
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
                    let receives_shadows = part_receives_shadows(
                        mat,
                        inst.gameplay_occluder,
                        prop_radius,
                        q3_materials,
                        materials,
                    );
                    let entry = scatter_batches
                        .entry(key)
                        .or_insert_with(|| ScatterBatchAccum {
                            builder: props::StaticScatterBatchBuilder::default(),
                            material: mat.clone(),
                            visibility_range: s_lod0_range.clone(),
                            ends_at_far_cutoff: lod0_ends_at_far_cutoff,
                            casts_shadows: primary_casts_shadows,
                            receives_shadows,
                        });
                    entry.casts_shadows |= primary_casts_shadows;
                    entry.receives_shadows &= receives_shadows;
                    if entry.builder.push_mesh(src_mesh, &root_tf) {
                        merged_any = true;
                    }
                }
            }
            if let (Some(m1), Some(lod1_range)) = (lod1_model, s_lod1_range) {
                // Distant LOD1 scatter chunks only cast shadows for large structures/trees
                // (`>= 128u` radius) to slash CSM shadow-view entity count on large `.egw` maps.
                let lod1_shadows = prop_radius >= 128.0
                    && props::prop_should_cast_shadow(1, false, false, prop_radius);
                for (part_index, (mesh_handle, mat)) in m1.parts.iter().enumerate() {
                    if let Some(src_mesh) = meshes.get(mesh_handle) {
                        let key = ScatterBatchKey {
                            model_path: inst.model_path.clone(),
                            chunk: scatter_chunk,
                            lod_level: 1,
                            part_index,
                        };
                        let receives_shadows = part_receives_shadows(
                            mat,
                            inst.gameplay_occluder,
                            prop_radius,
                            q3_materials,
                            materials,
                        );
                        let entry =
                            scatter_batches
                                .entry(key)
                                .or_insert_with(|| ScatterBatchAccum {
                                    builder: props::StaticScatterBatchBuilder::default(),
                                    material: mat.clone(),
                                    visibility_range: lod1_range.clone(),
                                    ends_at_far_cutoff: true,
                                    casts_shadows: lod1_shadows,
                                    receives_shadows,
                                });
                        entry.casts_shadows |= lod1_shadows;
                        entry.receives_shadows &= receives_shadows;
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
        // swap is a single-frame pop on fog-free worlds. Props without a baked impostor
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
                    materials,
                    q3_materials,
                    inst.gameplay_occluder,
                    prop_radius,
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
                            materials,
                            q3_materials,
                            inst.gameplay_occluder,
                            prop_radius,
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
    // Like the shader, leave the far end open if the fade-out band is disabled.
    let impostor_far = if chunk_fade_range.w > chunk_fade_range.z {
        chunk_fade_range.w
    } else {
        f32::MAX
    };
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
            gpu_culling::chunk_visibility_range(&aabb, imp_fade_start, impostor_far),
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
        commands,
        manifest,
        prepared.as_deref_mut(),
        vfs_res,
        meshes,
        materials,
        images,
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
