//! IBSP interior prefab parsing/meshing and glTF `.glb` scene loading for ETGold World (`.egw`)
//! maps.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::mesh::PrimitiveTopology;
use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;
use etgold_bsp::{BspMap, DEFAULT_PATCH_SUBDIVISIONS, FaceType, tessellate_patch};

use super::materials::{build_egw_image, build_egw_normal_image, build_egw_orm_image};
use super::{props, stock};
use crate::render::bsp_loader::{
    decode_rgba, decode_rgba_from_vfs, load_worker_threads, parallel_map_chunks,
};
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
    parallel_map_chunks(unique_paths, load_worker_threads(), |chunk| {
        chunk
            .into_iter()
            .filter_map(|path| parse_single_bsp_prefab(vfs, map_name, path))
            .collect()
    })
    .into_iter()
    .collect()
}

/// Pre-decodes and BCn-compresses every drawing texture referenced by parsed `.egw` IBSP
/// interior prefabs off the main thread so `spawn_bsp_prefabs` never stalls on image decoding.
pub(super) fn prepare_bsp_prefab_textures_off_thread(
    vfs: &etgold_vfs::Vfs,
    prefab_bsps: &HashMap<String, Arc<BspMap>>,
) -> HashMap<String, Image> {
    if prefab_bsps.is_empty() {
        return HashMap::new();
    }
    let mut seen: HashSet<String> = HashSet::new();
    let mut shader_names: Vec<String> = Vec::new();
    for bsp in prefab_bsps.values() {
        let faces = bsp.model_faces(0).unwrap_or(&bsp.faces);
        for face in faces {
            if let Ok(sh_idx) = usize::try_from(face.shader_num)
                && let Some(sh) = bsp.shaders.get(sh_idx)
                && !sh.name.trim().is_empty()
                && !is_non_drawing_bsp_shader(&sh.name, sh.surface_flags)
                && seen.insert(sh.name.clone())
            {
                shader_names.push(sh.name.clone());
            }
        }
    }
    if shader_names.is_empty() {
        return HashMap::new();
    }
    parallel_map_chunks(shader_names, load_worker_threads(), |chunk| {
        chunk
            .into_iter()
            .filter_map(|name| {
                let rgba = decode_rgba_from_vfs(vfs, &name)?;
                Some((
                    name,
                    build_egw_image(rgba, TextureFormat::Rgba8UnormSrgb, true),
                ))
            })
            .collect()
    })
    .into_iter()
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

#[allow(clippy::too_many_arguments)]
pub(super) fn load_bsp_prefab_parts(
    vfs: &etgold_vfs::Vfs,
    path: &str,
    preparsed_bsp: Option<&BspMap>,
    mut prepared_textures: Option<&mut HashMap<String, Image>>,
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
                let handle = if let Some(img) = prepared_textures
                    .as_deref_mut()
                    .and_then(|map| map.remove(&sh.name))
                {
                    let tex = images.add(img);
                    materials.add(StandardMaterial {
                        base_color: Color::WHITE,
                        base_color_texture: Some(tex),
                        perceptual_roughness: 0.85,
                        ..default()
                    })
                } else if let Some(rgba) = decode_rgba_from_vfs(vfs, &sh.name) {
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

/// Off-thread pre-decoded scaled 3D skybox vista `.glb`: decoded/compressed embedded images
/// and prebuilt Bevy meshes (including tangents and linear vertex colours) ready for O(1)
/// main-thread upload in `spawn_skybox_vista`.
pub(super) struct PreparedVistaGlb {
    pub(super) model_path: String,
    scene: etgold_models::GlbScene,
    decoded_images: HashMap<(usize, u8), Image>,
    meshes: Vec<Mesh>,
}

fn vista_role_key(role: GlbTextureRole) -> u8 {
    match role {
        GlbTextureRole::BaseColor | GlbTextureRole::Emissive => 0u8,
        GlbTextureRole::Normal => 1u8,
        GlbTextureRole::MetallicRoughness | GlbTextureRole::Occlusion => 2u8,
    }
}

fn build_vista_primitive_mesh(prim: &etgold_models::GlbPrimitive, has_normal: bool) -> Mesh {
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
    mesh
}

/// Parses a scaled 3D skybox vista `.glb`, decodes & BC-compresses all embedded textures, and
/// builds primitive meshes (with tangents) off the main thread.
pub(super) fn prepare_vista_glb_off_thread(
    vfs: &etgold_vfs::Vfs,
    model_path: &str,
) -> Option<PreparedVistaGlb> {
    let mut scene = read_glb_scene(vfs, model_path)?;
    if scene.primitives.is_empty() {
        return None;
    }
    let mut seen_slots: HashSet<(usize, u8)> = HashSet::new();
    let mut slots: Vec<(usize, u8)> = Vec::new();
    for m in &scene.materials {
        for (tex, role) in [
            (m.base_color_texture, GlbTextureRole::BaseColor),
            (
                m.metallic_roughness_texture,
                GlbTextureRole::MetallicRoughness,
            ),
            (m.normal_texture, GlbTextureRole::Normal),
            (m.occlusion_texture, GlbTextureRole::Occlusion),
            (m.emissive_texture, GlbTextureRole::Emissive),
        ] {
            if let Some(t) = tex {
                let key = (t.image, vista_role_key(role));
                if seen_slots.insert(key) {
                    slots.push(key);
                }
            }
        }
    }
    let scene_images = &scene.images;
    let decoded_images: HashMap<(usize, u8), Image> =
        parallel_map_chunks(slots, load_worker_threads(), |chunk| {
            chunk
                .into_iter()
                .filter_map(|(idx, role_key)| {
                    let img = scene_images.get(idx)?;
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
                    Some(((idx, role_key), built))
                })
                .collect()
        })
        .into_iter()
        .collect();

    let mat_has_normal: Vec<bool> = scene
        .materials
        .iter()
        .map(|m| {
            m.normal_texture
                .is_some_and(|t| decoded_images.contains_key(&(t.image, 1u8)))
        })
        .collect();
    let meshes: Vec<Mesh> = scene
        .primitives
        .iter()
        .map(|prim| {
            let has_normal = prim
                .material
                .and_then(|i| mat_has_normal.get(i).copied())
                .unwrap_or(false);
            build_vista_primitive_mesh(prim, has_normal)
        })
        .collect();
    scene.images.clear();
    Some(PreparedVistaGlb {
        model_path: model_path.to_owned(),
        scene,
        decoded_images,
        meshes,
    })
}

/// Uploads an off-thread [`PreparedVistaGlb`] into Bevy asset stores on the main thread.
pub(super) fn upload_prepared_vista_glb_parts(
    prepared: PreparedVistaGlb,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
    images: &mut Assets<Image>,
) -> Vec<(Handle<Mesh>, Handle<StandardMaterial>, String)> {
    let PreparedVistaGlb {
        scene,
        decoded_images,
        meshes: prebuilt_meshes,
        ..
    } = prepared;
    let uploaded: HashMap<(usize, u8), Handle<Image>> = decoded_images
        .into_iter()
        .map(|(key, img)| (key, images.add(img)))
        .collect();
    let mats: Vec<(Handle<StandardMaterial>, String)> = scene
        .materials
        .iter()
        .map(|m| {
            let (std_mat, _) = build_glb_standard_material(m, |tex, role| {
                let idx = tex?.image;
                uploaded.get(&(idx, vista_role_key(role))).cloned()
            });
            (materials.add(std_mat), m.name.clone().unwrap_or_default())
        })
        .collect();
    let default_mat = materials.add(StandardMaterial::default());
    scene
        .primitives
        .iter()
        .zip(prebuilt_meshes)
        .map(|(prim, mesh)| {
            let (mat, mat_name) = prim.material.and_then(|i| mats.get(i)).map_or_else(
                || (default_mat.clone(), String::new()),
                |(h, name)| (h.clone(), name.clone()),
            );
            (meshes.add(mesh), mat, mat_name)
        })
        .collect()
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
    let mut decode_tex = |tex: Option<etgold_models::GlbTextureRef>,
                          role: GlbTextureRole|
     -> Option<Handle<Image>> {
        let idx = tex?.image;
        let role_key = vista_role_key(role);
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
                    _ => {
                        build_egw_orm_image(rgba, true, TextureQuality::default(), MAX_TEXTURE_DIM)
                    }
                };
                Some(images.add(built))
            })
            .clone()
    };

    let mats: Vec<(Handle<StandardMaterial>, bool, String)> = scene
        .materials
        .iter()
        .map(|m| {
            let (std_mat, has_normal) = build_glb_standard_material(m, &mut decode_tex);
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
            let mesh = build_vista_primitive_mesh(prim, has_normal);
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
