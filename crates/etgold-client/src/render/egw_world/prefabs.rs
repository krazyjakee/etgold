//! IBSP interior prefab parsing/meshing and glTF `.glb` scene loading for ETGold World (`.egw`)
//! maps.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::mesh::PrimitiveTopology;
use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;
use bevy::tasks::ComputeTaskPool;
use etgold_bsp::{BspMap, DEFAULT_PATCH_SUBDIVISIONS, FaceType, tessellate_patch};

use super::materials::{build_egw_image, build_egw_normal_image, build_egw_orm_image};
use super::{props, stock};
use crate::render::bsp_loader::{decode_rgba, decode_rgba_from_vfs};
use crate::render::coords::{et_to_bevy_normal, et_to_bevy_pos};
use crate::render::image_quality::{MAX_TEXTURE_DIM, TextureQuality};
use crate::render::models::{
    GlbTextureRole, build_compact_indices, build_glb_standard_material, glb_embedded_mime_hint,
};

fn parse_single_bsp_prefab(
    vfs: &etgold_vfs::Vfs,
    map_name: &str,
    path: &str,
) -> Option<(String, Arc<BspMap>)> {
    match vfs.read_bytes(path) {
        Ok(bytes) => match BspMap::parse(&bytes) {
            Ok(bsp) => Some((path.to_owned(), Arc::new(bsp))),
            Err(err) => {
                tracing::warn!(
                    map = %map_name,
                    %path,
                    %err,
                    "failed to parse egw bsp prefab"
                );
                None
            }
        },
        Err(err) => {
            tracing::debug!(
                map = %map_name,
                %path,
                %err,
                "skipping missing egw bsp prefab"
            );
            None
        }
    }
}

pub(super) fn parse_unique_bsp_prefabs_off_thread(
    vfs: &etgold_vfs::Vfs,
    map_name: &str,
    prefabs: &[etgold_bsp::EgwBspPrefab],
) -> HashMap<String, Arc<BspMap>> {
    let mut unique_paths: Vec<&str> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for prefab in prefabs {
        if seen.insert(prefab.bsp_path.as_str()) {
            unique_paths.push(prefab.bsp_path.as_str());
        }
    }
    if unique_paths.is_empty() {
        return HashMap::new();
    }
    if unique_paths.len() > 1
        && let Some(pool) = ComputeTaskPool::try_get().filter(|p| p.thread_num() > 1)
    {
        let parsed: Vec<Option<(String, Arc<BspMap>)>> = pool.scope(|scope| {
            for path in unique_paths {
                scope.spawn(async move { parse_single_bsp_prefab(vfs, map_name, path) });
            }
        });
        return parsed.into_iter().flatten().collect();
    }
    unique_paths
        .into_iter()
        .filter_map(|path| parse_single_bsp_prefab(vfs, map_name, path))
        .collect()
}

#[derive(Default)]
struct PrefabMeshAcc {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    indices: Vec<u32>,
}

fn is_non_drawing_bsp_shader(name: &str, surface_flags: i32) -> bool {
    let flags = surface_flags as u32;
    let skip_flags = etgold_physics::SURF_NODRAW
        | etgold_physics::SURF_SKIP
        | etgold_physics::SURF_HINT
        | etgold_physics::SURF_SKY;
    if (flags & skip_flags) != 0 {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    lower.is_empty()
        || lower == "noshader"
        || lower.contains("caulk")
        || lower.contains("clip")
        || lower.contains("nodraw")
        || lower.contains("trigger")
        || lower.contains("hint")
        || lower.contains("skip")
}

pub(super) fn load_bsp_prefab_parts(
    vfs: &etgold_vfs::Vfs,
    path: &str,
    preparsed_bsp: Option<&BspMap>,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
    images: &mut Assets<Image>,
    mat_cache: &mut HashMap<String, Handle<StandardMaterial>>,
) -> Vec<(Handle<Mesh>, Handle<StandardMaterial>)> {
    let owned_bsp;
    let bsp = if let Some(parsed) = preparsed_bsp {
        parsed
    } else {
        let bytes = match vfs.read_bytes(path) {
            Ok(bytes) => bytes,
            Err(err) => {
                tracing::debug!(%path, %err, "egw bsp prefab not found");
                return Vec::new();
            }
        };
        owned_bsp = match BspMap::parse(&bytes) {
            Ok(bsp) => bsp,
            Err(err) => {
                tracing::warn!(%path, %err, "failed to parse egw bsp prefab");
                return Vec::new();
            }
        };
        &owned_bsp
    };

    let faces = bsp.model_faces(0).unwrap_or(&bsp.faces);
    let mut batches: BTreeMap<i32, PrefabMeshAcc> = BTreeMap::new();

    for face in faces {
        if let Ok(sh_idx) = usize::try_from(face.shader_num)
            && let Some(sh) = bsp.shaders.get(sh_idx)
            && is_non_drawing_bsp_shader(&sh.name, sh.surface_flags)
        {
            continue;
        }

        match face.face_type {
            FaceType::Planar | FaceType::Mesh => {
                let (Some(verts), Some(face_indices)) =
                    (bsp.face_vertices(face), bsp.face_indices(face))
                else {
                    continue;
                };
                if verts.is_empty() || face_indices.len() < 3 {
                    continue;
                }
                let acc = batches.entry(face.shader_num).or_default();
                let Ok(base) = u32::try_from(acc.positions.len()) else {
                    continue;
                };
                for v in verts {
                    if !v.position.is_finite() {
                        acc.positions.push([0.0; 3]);
                    } else {
                        acc.positions.push(et_to_bevy_pos(v.position).to_array());
                    }
                    let n = if v.normal.is_finite() && v.normal.length_squared() > 1e-8 {
                        et_to_bevy_normal(v.normal).to_array()
                    } else {
                        [0.0, 1.0, 0.0]
                    };
                    acc.normals.push(n);
                    acc.uvs.push(if v.uv0.is_finite() {
                        v.uv0.to_array()
                    } else {
                        [0.0, 0.0]
                    });
                }
                for tri in face_indices.as_chunks::<3>().0 {
                    let (Ok(i0), Ok(i1), Ok(i2)) = (
                        usize::try_from(tri[0]),
                        usize::try_from(tri[1]),
                        usize::try_from(tri[2]),
                    ) else {
                        continue;
                    };
                    if i0 >= verts.len() || i1 >= verts.len() || i2 >= verts.len() {
                        continue;
                    }
                    let (p0, p1, p2) = (verts[i0].position, verts[i1].position, verts[i2].position);
                    if !p0.is_finite() || !p1.is_finite() || !p2.is_finite() {
                        continue;
                    }
                    let (Some(v0), Some(v1), Some(v2)) = (
                        base.checked_add(i0 as u32),
                        base.checked_add(i1 as u32),
                        base.checked_add(i2 as u32),
                    ) else {
                        continue;
                    };
                    let avg_n = verts[i0].normal + verts[i1].normal + verts[i2].normal;
                    let geom_n = (p1 - p0).cross(p2 - p0);
                    if avg_n.is_finite() && avg_n.length_squared() > 1e-8 && geom_n.dot(avg_n) < 0.0
                    {
                        acc.indices.extend_from_slice(&[v0, v2, v1]);
                    } else {
                        acc.indices.extend_from_slice(&[v0, v1, v2]);
                    }
                }
            }
            FaceType::Patch => {
                let Some(verts) = bsp.face_vertices(face) else {
                    continue;
                };
                let (Ok(w), Ok(h)) = (
                    usize::try_from(face.patch_width),
                    usize::try_from(face.patch_height),
                ) else {
                    continue;
                };
                if let Ok(patch) = tessellate_patch(verts, w, h, DEFAULT_PATCH_SUBDIVISIONS) {
                    let acc = batches.entry(face.shader_num).or_default();
                    let Ok(base) = u32::try_from(acc.positions.len()) else {
                        continue;
                    };
                    for v in &patch.vertices {
                        acc.positions.push(et_to_bevy_pos(v.position).to_array());
                        acc.normals.push(et_to_bevy_normal(v.normal).to_array());
                        acc.uvs.push(v.uv0.to_array());
                    }
                    for &idx in &patch.indices {
                        if let Some(v) = base.checked_add(idx) {
                            acc.indices.push(v);
                        }
                    }
                }
            }
            FaceType::Foliage | FaceType::Flare => {}
        }
    }

    let default_mat = materials.add(StandardMaterial {
        base_color: Color::srgb(0.72, 0.70, 0.66),
        perceptual_roughness: 0.85,
        ..default()
    });
    let mut parts = Vec::with_capacity(batches.len());
    for (shader_num, acc) in batches {
        if acc.positions.is_empty() || acc.indices.is_empty() {
            continue;
        }
        let vertex_count = acc.positions.len();
        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::RENDER_WORLD,
        );
        mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, acc.positions);
        mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, acc.normals);
        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, acc.uvs);
        mesh.insert_indices(build_compact_indices(acc.indices, vertex_count));

        let mat = if let Ok(idx) = usize::try_from(shader_num)
            && let Some(sh) = bsp.shaders.get(idx)
            && !sh.name.trim().is_empty()
        {
            if let Some(cached) = mat_cache.get(&sh.name) {
                cached.clone()
            } else {
                let handle = if let Some(rgba) = decode_rgba_from_vfs(vfs, &sh.name) {
                    let tex =
                        images.add(build_egw_image(rgba, TextureFormat::Rgba8UnormSrgb, true));
                    materials.add(StandardMaterial {
                        base_color: Color::WHITE,
                        base_color_texture: Some(tex),
                        perceptual_roughness: 0.85,
                        ..default()
                    })
                } else {
                    default_mat.clone()
                };
                mat_cache.insert(sh.name.clone(), handle.clone());
                handle
            }
        } else {
            default_mat.clone()
        };
        parts.push((meshes.add(mesh), mat));
    }
    parts
}

/// Load a `.glb` from `vfs` with embedded PBR textures (`baseColor`, `normal`,
/// `metallicRoughness`, `occlusion`, `emissive`) and `col_*` collision primitives stripped,
/// returning `(mesh, material, material_name)` tuples suitable for visual-only scaled 3D skybox
/// vista meshes (allowing ocean primitives to receive [`crate::render::sky::SkyOceanMaterial`]).
pub(super) fn load_glb_textured_parts(
    vfs: &etgold_vfs::Vfs,
    path: &str,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
    images: &mut Assets<Image>,
) -> Vec<(Handle<Mesh>, Handle<StandardMaterial>, String)> {
    let Some(scene) = read_glb_scene(vfs, path) else {
        return Vec::new();
    };
    if scene.primitives.is_empty() {
        return Vec::new();
    }
    let mut decoded: HashMap<(usize, u8), Option<Handle<Image>>> = HashMap::new();
    let mut decode_tex =
        |tex: Option<etgold_models::GlbTextureRef>, role: GlbTextureRole| -> Option<Handle<Image>> {
            let idx = tex?.image;
            let role_key = match role {
                GlbTextureRole::BaseColor | GlbTextureRole::Emissive => 0u8,
                GlbTextureRole::Normal => 1u8,
                GlbTextureRole::MetallicRoughness | GlbTextureRole::Occlusion => 2u8,
            };
            decoded
                .entry((idx, role_key))
                .or_insert_with(|| {
                    let img = scene.images.get(idx)?;
                    let rgba = decode_rgba(&img.bytes, glb_embedded_mime_hint(&img.mime_type))?;
                    let built = match role_key {
                        0 => build_egw_image(rgba, TextureFormat::Rgba8UnormSrgb, true),
                        1 => build_egw_normal_image(
                            rgba,
                            true,
                            TextureQuality::default(),
                            MAX_TEXTURE_DIM,
                        ),
                        _ => build_egw_orm_image(
                            rgba,
                            true,
                            TextureQuality::default(),
                            MAX_TEXTURE_DIM,
                        ),
                    };
                    Some(images.add(built))
                })
                .clone()
        };

    let mats: Vec<(Handle<StandardMaterial>, bool, String)> = scene
        .materials
        .iter()
        .map(|m| {
            let (std_mat, has_normal) =
                build_glb_standard_material(m, |tex, role| decode_tex(tex, role));
            (
                materials.add(std_mat),
                has_normal,
                m.name.clone().unwrap_or_default(),
            )
        })
        .collect();
    let default_mat = materials.add(StandardMaterial::default());
    scene
        .primitives
        .iter()
        .map(|prim| {
            let (mat, has_normal, mat_name) = prim.material.and_then(|i| mats.get(i)).map_or_else(
                || (default_mat.clone(), false, String::new()),
                |(h, n, name)| (h.clone(), *n, name.clone()),
            );
            let mut mesh =
                crate::render::models::glb_primitive_to_bevy_mesh_with_tangents(prim, has_normal);
            // `StandardMaterial` vista meshes (`.egwsky` horizon oceans, distant islands, ships)
            // use glTF `COLOR_0` as linear vertex colours rather than foliage wind-sway weights.
            if let Some(cols) = prim.colors.as_ref()
                && cols.len() == prim.positions.len()
            {
                let sanitized: Vec<[f32; 4]> = cols
                    .iter()
                    .map(|c| {
                        [
                            if c[0].is_finite() {
                                c[0].clamp(0.0, 1.0)
                            } else {
                                1.0
                            },
                            if c[1].is_finite() {
                                c[1].clamp(0.0, 1.0)
                            } else {
                                1.0
                            },
                            if c[2].is_finite() {
                                c[2].clamp(0.0, 1.0)
                            } else {
                                1.0
                            },
                            if c[3].is_finite() {
                                c[3].clamp(0.0, 1.0)
                            } else {
                                1.0
                            },
                        ]
                    })
                    .collect();
                mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, sanitized);
            }
            mesh.asset_usage = RenderAssetUsages::RENDER_WORLD;
            (meshes.add(mesh), mat, mat_name)
        })
        .collect()
}

/// Whether `scene` had its embedded glTF images stripped (and `base_color_texture` cleared by
/// [`stock::bake_embedded_base_color_averages`]) while still referencing non-Q3 materials on
/// drawable primitives, so the original `.glb` must be reloaded from VFS before baking a
/// hemi-octahedral impostor atlas.
pub(super) fn scene_needs_embedded_alpha_images(scene: &etgold_models::GlbScene) -> bool {
    scene.images.is_empty()
        && scene.primitives.iter().any(|prim| {
            prim.material
                .and_then(|idx| scene.materials.get(idx))
                .is_some_and(|m| !m.name.as_deref().is_some_and(stock::is_q3_material_name))
        })
}

/// Bevy meshes + PBR materials for every primitive of an id Tech 3-axis `scene`.
pub fn glb_scene_parts(
    scene: &etgold_models::GlbScene,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
) -> Vec<(Handle<Mesh>, Handle<StandardMaterial>)> {
    if scene.primitives.is_empty() {
        return Vec::new();
    }
    let mats: Vec<Handle<StandardMaterial>> = scene
        .materials
        .iter()
        .map(|m| materials.add(build_glb_standard_material(m, |_, _| None).0))
        .collect();
    let default_mat = materials.add(StandardMaterial::default());
    scene
        .primitives
        .iter()
        .map(|prim| {
            let mut mesh = crate::render::models::glb_primitive_to_bevy_mesh(prim);
            mesh.asset_usage = RenderAssetUsages::RENDER_WORLD;
            let mat = prim
                .material
                .and_then(|i| mats.get(i).cloned())
                .unwrap_or_else(|| default_mat.clone());
            (meshes.add(mesh), mat)
        })
        .collect()
}

/// Parse a `.glb` from the VFS and convert it to id Tech 3 axes (`None`, logged, on error).
///
/// Primitives of collision-only `col_*` nodes (compiled into collision brushes at build time)
/// are stripped, so nothing rendered from the scene ever draws them.
#[must_use]
pub fn read_glb_scene(vfs: &etgold_vfs::Vfs, path: &str) -> Option<etgold_models::GlbScene> {
    let bytes = match vfs.read_bytes(path) {
        Ok(bytes) => bytes,
        Err(err) => {
            tracing::debug!(%path, %err, "glb not found");
            return None;
        }
    };
    match etgold_models::GlbScene::from_bytes(&bytes, &etgold_models::GlbLimits::default()) {
        Ok(mut scene) => {
            scene.convert_to_id_tech_axes();
            let stripped = props::strip_collision_only_primitives(&mut scene);
            if stripped > 0 {
                tracing::trace!(%path, stripped, "skipped collision-only glb nodes");
            }
            Some(scene)
        }
        Err(err) => {
            tracing::warn!(%path, %err, "failed to parse glb");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use etgold_models::{
        GlbAlphaMode, GlbImage, GlbMaterial, GlbPrimitive, GlbScene, GlbTextureRef,
    };

    use super::*;

    fn dummy_prim(material: Option<usize>) -> GlbPrimitive {
        GlbPrimitive {
            node_name: None,
            mesh_name: None,
            material,
            positions: Vec::new(),
            normals: Vec::new(),
            uvs: Vec::new(),
            colors: None,
            indices: Vec::new(),
        }
    }

    #[test]
    fn scene_needs_embedded_alpha_images_stays_true_after_base_color_average_bake() {
        let mut img = image::RgbaImage::new(2, 2);
        for p in img.pixels_mut() {
            *p = image::Rgba([45, 70, 30, 255]);
        }
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .expect("encode png");

        let mut scene = GlbScene {
            primitives: vec![dummy_prim(Some(0))],
            materials: vec![GlbMaterial {
                name: Some("iv_oak_foliage".to_owned()),
                alpha_mode: GlbAlphaMode::Mask,
                double_sided: true,
                base_color_texture: Some(GlbTextureRef {
                    image: 0,
                    tex_coord: 0,
                }),
                ..GlbMaterial::default()
            }],
            images: vec![GlbImage {
                name: Some("oak".to_owned()),
                mime_type: "image/png".to_owned(),
                bytes: png,
            }],
            ..GlbScene::default()
        };

        stock::bake_embedded_base_color_averages(&mut scene);
        scene.images.clear();

        assert!(
            scene_needs_embedded_alpha_images(&scene),
            "masked embedded-texture GLBs must reload from VFS for impostor baking even after bake_embedded_base_color_averages clears base_color_texture"
        );
    }

    #[test]
    fn scene_needs_embedded_alpha_images_is_false_for_q3_shader_only_scenes() {
        let scene = GlbScene {
            primitives: vec![dummy_prim(Some(0))],
            materials: vec![GlbMaterial {
                name: Some("models/mapobjects/tree_temperate_sd/leaves_temperate2".to_owned()),
                alpha_mode: GlbAlphaMode::Mask,
                ..GlbMaterial::default()
            }],
            images: Vec::new(),
            ..GlbScene::default()
        };

        assert!(!scene_needs_embedded_alpha_images(&scene));
    }
}
