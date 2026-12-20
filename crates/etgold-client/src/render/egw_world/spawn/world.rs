//! World-level `.egw` spawning: directional sun, scaled 3D skybox vista, CDLOD terrain tiles,
//! translucent water volumes, and chunked cover brushes.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;
use etgold_bsp::{EgwManifest, EgwSkybox3d, EgwSunLight, EgwSurfaceTable};

use super::super::materials::{
    TerrainGpuContext, TileMaterial, build_egw_detail_texture, build_egw_image, load_egw_materials,
    load_egw_rgba_image, resolve_tile_material, resolve_water_textures,
};
use super::super::prefabs::{load_glb_textured_parts, upload_prepared_vista_glb_parts};
use super::super::terrain_mesh::{build_styled_terrain_tile_mesh, empty_placeholder_mesh};
use super::super::{
    EgwTerrainTileEntity, EgwWorldAssets, EgwWorldEntity, EgwWorldRenderState, MAX_CDLOD_LEVEL,
    PreparedEgwAssets, SpawnedTerrainTile, load_tile_cutout_mask, lod, props, stock,
    terrain_material, terrain_quadtree, water,
};
use super::{EgwSpawnCompanionState, sanitize_linear_rgb};
use crate::hardware_profile::HardwareTier;
use crate::render::lighting::{
    MapEntity, MapSunLight, sun_render_layers, sun_transform_from_zup_dir,
};
use crate::render::presets::RenderSettings;

pub(super) fn apply_egw_sun_light(
    commands: &mut Commands,
    sun: &EgwSunLight,
    render_settings: Option<&RenderSettings>,
    ambient: Option<&mut GlobalAmbientLight>,
    existing_suns: &mut Query<
        (&mut DirectionalLight, &mut Transform, &mut MapSunLight),
        Without<crate::render::sky::SkyPortalSunLight>,
    >,
) {
    // Large-world sun: longer 4-cascade CSM on High / Ultra shadows (#183).
    let profile = render_settings.map_or_else(
        || RenderSettings::default().profile_for_world(true),
        |settings| settings.profile_for_world(true),
    );

    let incoming_raw = Vec3::from_array(sun.direction);
    let toward_sun_et = if incoming_raw.is_finite() && incoming_raw.length_squared() > 1e-12 {
        -incoming_raw.normalize()
    } else {
        -Vec3::from_array(EgwSunLight::default().direction).normalize()
    };
    let sun_transform = sun_transform_from_zup_dir(toward_sun_et);

    let c = sanitize_linear_rgb(sun.color, EgwSunLight::default().color);
    let sun_color = Color::linear_rgb(c[0], c[1], c[2]);
    let intensity = if sun.intensity.is_finite() && sun.intensity >= 0.0 {
        sun.intensity
    } else {
        EgwSunLight::default().intensity
    };
    let base_illuminance = intensity * 1_600.0;
    let illuminance = base_illuminance * profile.sun_illuminance_scale;

    if let Some(amb) = ambient {
        let ac = sanitize_linear_rgb(sun.ambient, EgwSunLight::default().ambient);
        amb.color = Color::linear_rgb(ac[0], ac[1], ac[2]);
        amb.brightness = if profile.hdr_enabled {
            crate::render::presets::EGW_IBL_AMBIENT_BRIGHTNESS
        } else {
            crate::render::presets::EGW_FLAT_AMBIENT_BRIGHTNESS
        };
        amb.affects_lightmapped_meshes = false;
    }

    // Tighter shadow biases on `.egw` worlds prevent detached shadows on small grounded props
    // across far CSM cascades.
    const EGW_SHADOW_DEPTH_BIAS: f32 = 0.15;
    const EGW_SHADOW_NORMAL_BIAS: f32 = 0.65;

    if let Some((mut dl, mut tf, mut meta)) = existing_suns.iter_mut().next() {
        dl.color = sun_color;
        dl.illuminance = illuminance;
        dl.shadow_maps_enabled = profile.directional_shadows;
        dl.shadow_depth_bias = EGW_SHADOW_DEPTH_BIAS;
        dl.shadow_normal_bias = EGW_SHADOW_NORMAL_BIAS;
        *tf = sun_transform;
        meta.base_illuminance = base_illuminance;
    } else {
        let cascade_config = crate::render::presets::sun_cascade_config(&profile);
        commands.spawn((
            Name::new("MapSunLight"),
            MapEntity,
            EgwWorldEntity,
            MapSunLight { base_illuminance },
            DirectionalLight {
                color: sun_color,
                illuminance,
                shadow_maps_enabled: profile.directional_shadows,
                affects_lightmapped_mesh_diffuse: false,
                shadow_depth_bias: EGW_SHADOW_DEPTH_BIAS,
                shadow_normal_bias: EGW_SHADOW_NORMAL_BIAS,
                ..default()
            },
            cascade_config,
            sun_transform,
            sun_render_layers(),
        ));
    }
}

fn egw_initial_spawn_anchor(manifest: &EgwManifest) -> Vec3 {
    let lo = Vec3::from_array(manifest.world_mins);
    let hi = Vec3::from_array(manifest.world_maxs);
    if lo.is_finite() && hi.is_finite() {
        (lo + hi) * 0.5
    } else {
        Vec3::ZERO
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_skybox_vista(
    commands: &mut Commands,
    manifest: &EgwManifest,
    map_name: &str,
    sun_illuminance_scale: f32,
    ambient_brightness: f32,
    mut prepared: Option<&mut PreparedEgwAssets>,
    vfs_res: Option<&crate::render::MapVfsResource>,
    companion: &mut EgwSpawnCompanionState,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
    images: &mut Assets<Image>,
    mut sky_ocean_materials: Option<&mut Assets<crate::render::sky::SkyOceanMaterial>>,
) -> usize {
    let mut vista_parts_spawned = 0usize;
    let mut prepared_vista = prepared.as_deref_mut().and_then(|p| p.vista_glb.take());
    let loaded_skybox = prepared.and_then(|p| p.skybox_3d.take()).or_else(|| {
        vfs_res.and_then(
            |vfs| match EgwSkybox3d::load_from_vfs(&vfs.vfs, map_name)? {
                Ok(sky) => Some(sky),
                Err(err) => {
                    tracing::warn!(
                        map = %map_name,
                        %err,
                        "invalid .egwsky scaled 3D skybox companion; skipping"
                    );
                    None
                }
            },
        )
    });
    if let Some(skybox) = loaded_skybox {
        let vista = crate::render::sky::EgwSkybox3dVista::from_egw_skybox(
            &skybox,
            &manifest.sun,
            sun_illuminance_scale,
            ambient_brightness,
        );
        if !vista.model_path.is_empty()
            && let Some(vfs) = vfs_res
        {
            let parts = match prepared_vista
                .take()
                .filter(|v| v.model_path == vista.model_path)
            {
                Some(pre) => upload_prepared_vista_glb_parts(pre, meshes, materials, images),
                None => {
                    load_glb_textured_parts(&vfs.vfs, &vista.model_path, meshes, materials, images)
                }
            };
            let portal_bevy = crate::render::coords::et_to_bevy_pos(vista.portal_origin);
            let world_bevy = crate::render::coords::et_to_bevy_pos(vista.world_origin);
            let vista_scale = vista.scale.max(1e-4);
            for (mesh, mat, mat_name) in parts {
                let entity = if crate::render::sky::is_skybox_ocean_material_name(&mat_name)
                    && let Some(ocean_mats) = sky_ocean_materials.as_deref_mut()
                {
                    let ocean_mat = ocean_mats.add(crate::render::sky::SkyOceanMaterial {
                        base: StandardMaterial {
                            base_color: Color::WHITE,
                            unlit: false,
                            fog_enabled: true,
                            ..default()
                        },
                        extension: crate::render::sky::SkyOceanExtension {
                            params: crate::render::sky::SkyOceanUniform {
                                scale_and_origin: Vec4::new(
                                    vista_scale,
                                    1.0,
                                    portal_bevy.x,
                                    portal_bevy.z,
                                ),
                                world_origin_and_fresnel: Vec4::new(
                                    world_bevy.x,
                                    world_bevy.z,
                                    1.0,
                                    1.0,
                                ),
                                ..default()
                            },
                            water_texture: None,
                        },
                    });
                    crate::render::sky::spawn_sky_portal_ocean_mesh(
                        commands,
                        mesh,
                        ocean_mat,
                        Transform::IDENTITY,
                    )
                } else {
                    crate::render::sky::spawn_sky_portal_vista_mesh(
                        commands,
                        mesh,
                        mat,
                        Transform::IDENTITY,
                    )
                };
                commands.entity(entity).insert(EgwWorldEntity);
                vista_parts_spawned += 1;
            }
        }
        if let Some(sun_dir) = vista.sun_direction_et {
            crate::render::sky::spawn_or_sync_sky_portal_sun(
                commands,
                &mut companion.portal_suns,
                sun_dir,
                vista.sun_color,
                vista.sun_illuminance,
            );
        }
        if let Some(ps) = companion.portal_state.as_deref_mut() {
            ps.map = Some(vista.as_sky_portal());
        }
        if let Some(vs) = companion.vista_state.as_deref_mut() {
            vs.set(vista);
        }
    }
    vista_parts_spawned
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_water_volumes(
    commands: &mut Commands,
    manifest: &EgwManifest,
    surface_table: Option<&EgwSurfaceTable>,
    vfs_res: Option<&crate::render::MapVfsResource>,
    render_settings: Option<&RenderSettings>,
    stock_assets: Option<&stock::EgwStockAssets>,
    companion: &mut EgwSpawnCompanionState,
    meshes: &mut Assets<Mesh>,
    images: &mut Assets<Image>,
    q3_materials: Option<&mut Assets<crate::render::material::Q3EnhancedMaterial>>,
) -> (usize, usize) {
    let mut egwsurf_water_shaders: HashMap<usize, String> = HashMap::new();
    if let Some(table) = surface_table {
        let default_shaders = etgold_shader::ShaderLibrary::default();
        let shader_lib = vfs_res.map_or(&default_shaders, |v| v.shaders.as_ref());
        let (_opaque_faces, water_faces) =
            water::partition_egw_brush_faces(&table.faces, shader_lib);
        for face in water_faces {
            egwsurf_water_shaders
                .entry(face.brush as usize)
                .or_insert_with(|| face.shader.clone());
        }
    }
    let water_volumes = water::collect_egw_water_volumes(manifest, surface_table);
    if let Some(ws) = companion.water_state.as_deref_mut() {
        ws.volumes.clone_from(&water_volumes);
        ws.last_sample = None;
    }
    if !water_volumes.is_empty()
        && let Some(fog) = companion.fog_state.as_deref_mut()
    {
        fog.has_liquid = true;
    }
    let mut water_surfaces = 0usize;
    if let Some(q3_mats) = q3_materials {
        let default_settings = RenderSettings::default();
        let active_settings = render_settings.unwrap_or(&default_settings);
        let mut vol_iter = water_volumes.iter();
        for (brush_index, brush) in manifest.collision_brushes.iter().enumerate() {
            if water::EgwWaterVolume::from_collision_brush(
                brush,
                water::DEFAULT_EGW_WATER_SHADER,
                water::DEFAULT_EGW_WATER_FOG_COLOR,
                water::DEFAULT_EGW_WATER_FOG_DENSITY,
            )
            .is_none()
            {
                continue;
            }
            let Some(vol) = vol_iter.next() else {
                break;
            };
            if stock_assets.is_some_and(|s| s.is_textured_brush(brush_index)) {
                // `egw_world::stock` already built the `.egwsurf` face geometry; its material is
                // upgraded to `EgwWaterSurface` by `upgrade_egw_water_brush_entities_system`.
                continue;
            }
            let shader_name = egwsurf_water_shaders
                .get(&brush_index)
                .map_or(vol.shader.as_str(), String::as_str);
            let shader_def = vfs_res.and_then(|v| v.shaders.get(shader_name));
            let (diffuse_tex, normal_tex) =
                resolve_water_textures(vfs_res, shader_name, vol.fog_color, images);
            let water_mat = water::build_egw_water_material(
                shader_name,
                shader_def,
                diffuse_tex,
                normal_tex,
                active_settings,
                Some(vol.fog_color),
            );
            let water_mesh = water::build_egw_water_mesh(
                [vol.mins.x, vol.mins.y],
                [vol.maxs.x, vol.maxs.y],
                vol.water_z,
                512.0,
                1.0,
            );
            let _ = water::spawn_egw_water_surface(
                commands,
                meshes.add(water_mesh),
                q3_mats.add(water_mat),
                format!("egw_water_{brush_index}"),
            );
            water_surfaces += 1;
        }
    }
    (water_volumes.len(), water_surfaces)
}

pub(super) fn spawn_cover_brushes(
    commands: &mut Commands,
    manifest: &EgwManifest,
    prepared: Option<&mut PreparedEgwAssets>,
    stock_assets: Option<&stock::EgwStockAssets>,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
    images: &mut Assets<Image>,
) -> (usize, usize) {
    let concrete_detail = images.add(build_egw_detail_texture(128, true));
    let brush_mat = materials.add(StandardMaterial {
        base_color: Color::srgb(0.56, 0.54, 0.50),
        base_color_texture: Some(concrete_detail),
        perceptual_roughness: 0.88,
        ..default()
    });
    let cover_chunks = prepared
        .and_then(|p| p.take_matching_cover_chunks(stock_assets, manifest.collision_brushes.len()))
        .unwrap_or_else(|| {
            props::build_chunked_cover_brush_meshes_filtered(
                &manifest.collision_brushes,
                props::DEFAULT_COVER_BRUSH_CHUNK_SIZE,
                |brush_index| stock_assets.is_some_and(|s| s.is_textured_brush(brush_index)),
            )
        });
    let mut brushes = 0usize;
    let cover_brush_chunks = cover_chunks.len();
    for chunk in cover_chunks {
        brushes += chunk.brush_count;
        let (cx, cy) = chunk.chunk;
        commands.spawn((
            Mesh3d(meshes.add(chunk.mesh)),
            MeshMaterial3d(brush_mat.clone()),
            Transform::IDENTITY,
            Visibility::Inherited,
            MapEntity,
            EgwWorldEntity,
            Name::new(format!("egw_cover_chunk_{cx}_{cy}")),
        ));
    }
    (brushes, cover_brush_chunks)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_terrain_tiles(
    commands: &mut Commands,
    egw: &EgwWorldAssets,
    map_name: &str,
    tier: Option<HardwareTier>,
    is_classic: bool,
    texture_quality: crate::render::image_quality::TextureQuality,
    mut prepared: Option<&mut PreparedEgwAssets>,
    vfs_res: Option<&crate::render::MapVfsResource>,
    state: &mut EgwWorldRenderState,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
    images: &mut Assets<Image>,
    terrain_materials: Option<&mut Assets<terrain_material::EgwTerrainMaterial>>,
) -> usize {
    let initial_lod = state.budget.min_cdlod_level.min(MAX_CDLOD_LEVEL);
    let terrain_detail = images.add(build_egw_detail_texture(128, false));
    let default_terrain_mat = materials.add(StandardMaterial {
        base_color: Color::WHITE,
        base_color_texture: Some(terrain_detail.clone()),
        perceptual_roughness: terrain_material::EGW_TERRAIN_DEFAULT_ROUGHNESS,
        reflectance: terrain_material::EGW_TERRAIN_DEFAULT_REFLECTANCE,
        // Outward-wound border skirts allow hardware backface culling on every terrain tile.
        double_sided: false,
        cull_mode: Some(bevy::render::render_resource::Face::Back),
        ..default()
    });
    let gpu_terrain = terrain_material::gpu_terrain_enabled(
        tier,
        std::env::var(terrain_material::EGW_TERRAIN_SHADER_ENV)
            .ok()
            .as_deref(),
    ) && terrain_materials.is_some();
    let loaded_materials = vfs_res
        .map(|vfs| {
            load_egw_materials(
                vfs,
                &egw.manifest.materials,
                prepared.as_deref_mut().map(|p| &mut p.decoded_materials),
                images,
                texture_quality,
                gpu_terrain,
            )
        })
        .unwrap_or_default();

    let pbr_maps = !is_classic && terrain_material::terrain_pbr_maps_enabled(tier);
    let coarse_mix =
        if is_classic || matches!(tier, Some(HardwareTier::Low | HardwareTier::Software)) {
            0.0
        } else {
            terrain_material::EGW_TERRAIN_COARSE_MIX
        };
    let mut gpu_ctx =
        terrain_materials
            .filter(|_| gpu_terrain)
            .map(|materials| TerrainGpuContext {
                materials,
                white: images.add(build_egw_image(
                    image::RgbaImage::from_pixel(1, 1, image::Rgba([255; 4])),
                    TextureFormat::Rgba8UnormSrgb,
                    true,
                )),
                flat_normal: images.add(terrain_material::build_flat_normal_image()),
                default_orm: images.add(terrain_material::build_default_orm_image(
                    terrain_material::EGW_TERRAIN_DEFAULT_ROUGHNESS,
                )),
                pbr_maps,
                coarse_mix,
            });
    let bake_max_dim = if tier == Some(HardwareTier::Software) {
        512
    } else {
        1024
    };
    let mut splat_tiles = 0usize;
    let mut unit_patch_mesh: Option<Handle<Mesh>> = None;
    let quadtree_split_scale = terrain_quadtree::quadtree_split_scale(&state.budget);
    state.quadtree_split_scale = quadtree_split_scale;

    // Share `Arc<EgwHeightfieldTileData>` across the renderer & async CDLOD rebuild queue so
    // streaming never clones heightfield samples.
    state.tile_data_arcs = egw
        .tiles
        .iter()
        .map(|(_, data)| Arc::clone(data))
        .collect();

    let spawn_anchor_et = egw_initial_spawn_anchor(&egw.manifest);
    let initial_resident: HashSet<usize> = lod::select_initial_resident_tiles(
        &egw.manifest.tiles,
        spawn_anchor_et,
        state.budget.max_resident_tiles.max(1),
    )
    .into_iter()
    .collect();
    let evicted_placeholder = state
        .evicted_tile_mesh
        .get_or_insert_with(|| meshes.add(empty_placeholder_mesh()))
        .clone();

    for (idx, (tile, data)) in egw.tiles.iter().enumerate() {
        let cutout_mask = prepared
            .as_deref_mut()
            .and_then(|p| p.tile_cutouts.remove(&idx))
            .or_else(|| {
                vfs_res
                    .and_then(|vfs| load_tile_cutout_mask(&vfs.vfs, map_name, tile, data))
                    .map(Arc::new)
            });
        let has_cutout = cutout_mask.is_some();
        if let Some(mask) = cutout_mask {
            state.tile_cutouts.insert(idx, mask);
        }
        let preloaded_splat = prepared
            .as_deref_mut()
            .and_then(|p| p.tile_splats.remove(&idx))
            .or_else(|| {
                vfs_res.and_then(|vfs| {
                    tile.splat_path
                        .as_deref()
                        .and_then(|p| load_egw_rgba_image(&vfs.vfs, p))
                        .map(Arc::new)
                })
            });
        if let Some(ref splat) = preloaded_splat {
            state.tile_splats.insert(idx, Arc::clone(splat));
        }
        let preloaded_height_data = if gpu_ctx.is_some() {
            prepared
                .as_deref_mut()
                .and_then(|p| p.tile_height_data_images.remove(&idx))
        } else {
            None
        };
        let (tile_mat, style) = resolve_tile_material(
            tile,
            data,
            &egw.tiles,
            &egw.manifest,
            vfs_res.map(|v| v.vfs.as_ref()),
            preloaded_splat.as_deref(),
            preloaded_height_data,
            &loaded_materials,
            &default_terrain_mat,
            &terrain_detail,
            materials,
            images,
            gpu_ctx.as_mut(),
            bake_max_dim,
            quadtree_split_scale,
            has_cutout,
        );
        state.tile_styles.insert(idx, style);
        let is_initial_resident = initial_resident.contains(&idx);
        if is_initial_resident {
            state.resident_tiles.insert(idx, initial_lod);
        }
        let tile_cutout = state.tile_cutouts.get(&idx).map(Arc::as_ref);
        match tile_mat {
            TileMaterial::Standard(mat) => {
                let (mesh_handle, vis, current_lod) = if is_initial_resident {
                    let mesh = build_styled_terrain_tile_mesh(
                        tile,
                        data,
                        initial_lod,
                        style,
                        &egw.tiles,
                        tile_cutout,
                    );
                    (meshes.add(mesh), Visibility::Inherited, initial_lod)
                } else {
                    (evicted_placeholder.clone(), Visibility::Hidden, u32::MAX)
                };
                commands.spawn((
                    Mesh3d(mesh_handle),
                    MeshMaterial3d(mat),
                    Transform::IDENTITY,
                    vis,
                    EgwTerrainTileEntity {
                        tile_index: idx,
                        current_lod,
                    },
                    MapEntity,
                    EgwWorldEntity,
                    Name::new(format!("egw_terrain_{idx}")),
                ));
            }
            TileMaterial::Splat(mat) => {
                splat_tiles += 1;
                if let Some(cutout) = tile_cutout {
                    let (mesh_handle, vis, current_lod) = if is_initial_resident {
                        let mesh = build_styled_terrain_tile_mesh(
                            tile,
                            data,
                            initial_lod,
                            style,
                            &egw.tiles,
                            Some(cutout),
                        );
                        (meshes.add(mesh), Visibility::Inherited, initial_lod)
                    } else {
                        (evicted_placeholder.clone(), Visibility::Hidden, u32::MAX)
                    };
                    commands.spawn((
                        Mesh3d(mesh_handle),
                        MeshMaterial3d(mat),
                        Transform::IDENTITY,
                        vis,
                        EgwTerrainTileEntity {
                            tile_index: idx,
                            current_lod,
                        },
                        MapEntity,
                        EgwWorldEntity,
                        Name::new(format!("egw_terrain_{idx}")),
                    ));
                } else {
                    let patch_mesh = unit_patch_mesh
                        .get_or_insert_with(|| {
                            meshes.add(terrain_quadtree::build_cdlod_unit_patch_mesh(
                                terrain_quadtree::PATCH_GRID_QUADS,
                            ))
                        })
                        .clone();
                    let qt = terrain_quadtree::TerrainTileQuadtree::build(
                        idx,
                        tile,
                        data,
                        terrain_quadtree::QUADTREE_MAX_DEPTH,
                    );
                    let mut patches = Vec::with_capacity(qt.nodes.len());
                    for node in &qt.nodes {
                        let visible = is_initial_resident && node.node_index == 0;
                        let patch = commands.spawn((
                            Mesh3d(patch_mesh.clone()),
                            MeshMaterial3d(mat.clone()),
                            node.patch_transform(),
                            node.local_aabb(),
                            bevy::camera::visibility::NoAutoAabb,
                            if visible {
                                Visibility::Inherited
                            } else {
                                Visibility::Hidden
                            },
                            terrain_quadtree::EgwTerrainPatchEntity {
                                tile_index: idx,
                                node_index: node.node_index,
                            },
                            MapEntity,
                            EgwWorldEntity,
                        ));
                        patches.push((patch.id(), visible));
                    }
                    state
                        .terrain_quadtrees
                        .push(SpawnedTerrainTile { tree: qt, patches });
                }
            }
        }
    }

    splat_tiles
}
