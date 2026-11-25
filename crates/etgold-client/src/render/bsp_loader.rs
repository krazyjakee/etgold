//! IBSP v47 Bevy scene loader: VFS texture decoding with magenta/charcoal checkerboard fallback,
//! worldspawn batching by `(cluster, shader, lightmap)`, Bezier patch tessellation (`r_subdivisions = 6`),
//! inline brush submodel extraction (`*1`, `*2`, ...), PVS visibility culling, and live map loading.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::ecs::system::SystemParam;
use bevy::light::DirectionalLightShadowMap;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::pbr::Lightmap;
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use etgold_bsp::{BspFace, BspMap, DEFAULT_PATCH_SUBDIVISIONS, FaceType};
use etgold_shader::{MapSource, ShaderDef, ShaderLibrary, normalize_shader_name};
use etgold_vfs::{Vfs, VfsConfig, VfsError};
use image::{ImageFormat, RgbaImage};

use super::coords::{
    bevy_to_et_pos, et_angles_to_bevy_quat, et_to_bevy_normal, et_to_bevy_pos, et_to_bevy_tangent,
};
use super::freecam::FreeCamController;
use super::lighting::{MapEntity, decode_all_map_lightmaps, spawn_map_lighting};
use super::material::{
    Q3EnhancedMaterial, Q3MaterialBuildInputs, build_q3_enhanced_material, clamped_linear_sampler,
    generate_procedural_normal_map, generate_procedural_roughness_map, primary_diffuse_stage,
    repeating_linear_sampler,
};
use super::presets::RenderSettings;

/// Q3 `SURF_SKY` surface flag bit (`0x4`).
const SURF_SKY: i32 = 0x4;
/// Q3 `SURF_NODRAW` surface flag bit (`0x80`).
const SURF_NODRAW: i32 = 0x80;

/// Supported texture extensions searched in Q3/W:ET priority order.
const TEXTURE_EXTENSIONS: [&str; 5] = ["tga", "jpg", "jpeg", "png", "dds"];

/// Resource holding the mounted [`Vfs`] and parsed [`ShaderLibrary`] used for loading BSP maps
/// and textures on demand.
#[derive(Resource, Clone)]
pub struct MapVfsResource {
    pub vfs: Arc<Vfs>,
    pub shaders: Arc<ShaderLibrary>,
}

impl MapVfsResource {
    /// Wrap an already-mounted [`Vfs`] and load all `scripts/*.shader` scripts from it.
    #[must_use]
    pub fn new(vfs: Vfs) -> Self {
        let shaders = ShaderLibrary::load_from_vfs(&vfs);
        Self {
            vfs: Arc::new(vfs),
            shaders: Arc::new(shaders),
        }
    }

    /// Mount a [`Vfs`] from [`VfsConfig`] and load its [`ShaderLibrary`].
    pub fn from_config(config: VfsConfig) -> Result<Self, VfsError> {
        let vfs = Vfs::mount(config)?;
        Ok(Self::new(vfs))
    }
}

/// Message requesting that the renderer load or hot-switch to a new IBSP v47 map.
#[derive(Message, Debug, Clone)]
pub struct LoadMapRequest {
    /// Bare map name (e.g. `"oasis"`) or VFS path (e.g. `"maps/oasis.bsp"`).
    pub map_name: String,
}

impl LoadMapRequest {
    /// Create a new [`LoadMapRequest`] for `map_name`.
    #[must_use]
    pub fn new(map_name: impl Into<String>) -> Self {
        Self {
            map_name: map_name.into(),
        }
    }
}

/// PVS visibility cluster membership attached to each worldspawn geometry batch entity.
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct PvsCluster {
    /// Primary PVS cluster used as the batch grouping key (`-1` if outside/unclustered).
    pub primary: i32,
    /// Sorted unique list of all PVS clusters whose leaves reference a face in this batch.
    pub clusters: Vec<i32>,
}

impl PvsCluster {
    /// Create a [`PvsCluster`] belonging to a single cluster index.
    #[must_use]
    pub fn single(cluster: i32) -> Self {
        Self {
            primary: cluster,
            clusters: vec![cluster],
        }
    }

    /// Returns `true` if any cluster in this batch is potentially visible from `camera_cluster`.
    #[must_use]
    pub fn is_visible_from(&self, bsp: &BspMap, camera_cluster: i32) -> bool {
        if camera_cluster < 0 || self.clusters.is_empty() {
            return true;
        }
        self.clusters
            .iter()
            .any(|&c| bsp.is_cluster_visible(camera_cluster, c))
    }
}

/// Component tagging a spawned inline brush submodel entity (`*1`, `*2`, ...) so gameplay
/// systems can locate and animate doors, tanks, bridges, and func_explosive movers.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct InlineBrushModel {
    pub model_index: usize,
}

/// A single batched `(shader, lightmap)` mesh part belonging to an inline brush submodel.
#[derive(Debug, Clone)]
pub struct SubmodelMeshPart {
    pub mesh: Handle<Mesh>,
    pub material: Handle<Q3EnhancedMaterial>,
    pub lightmap: Option<Handle<Image>>,
}

/// Resource storing the currently loaded [`BspMap`], decoded lightmap handles, and extracted
/// inline brush submodel meshes (`*1`, `*2`, ...) for dynamic movers.
#[derive(Resource, Default)]
pub struct LoadedMapAssets {
    /// Normalized name of the currently loaded map, if any.
    pub map_name: Option<String>,
    /// Shared parsed [`BspMap`] used for PVS culling, lightgrid sampling, and collision sync.
    pub bsp: Option<Arc<BspMap>>,
    /// Decoded 128×128 linear HDR lightmap [`Image`] handles indexed by BSP `lightmap_num`.
    pub lightmaps: Vec<Handle<Image>>,
    /// Inline brush submodel parts keyed by model index (`1` = `*1`, `2` = `*2`, ...).
    pub inline_models: HashMap<usize, Vec<SubmodelMeshPart>>,
    /// Recommended initial camera / viewer spawn transform in Bevy Y-up space.
    pub spawn_transform: Transform,
}

#[derive(Clone)]
struct CachedDiffuse {
    handle: Handle<Image>,
    rgba: Option<Arc<RgbaImage>>,
}

/// Cache of decoded VFS diffuse textures, drop-in/procedural normal maps, roughness maps,
/// and the procedural missing-texture checkerboard fallback.
#[derive(Resource, Default)]
pub struct TextureCache {
    diffuse: HashMap<(String, bool), CachedDiffuse>,
    normals: HashMap<String, Handle<Image>>,
    roughness: HashMap<(String, u8, u8), Handle<Image>>,
    missing_fallback: Option<Handle<Image>>,
}

impl TextureCache {
    /// Clear cached handles (optional when switching mod directories).
    pub fn clear(&mut self) {
        self.diffuse.clear();
        self.normals.clear();
        self.roughness.clear();
    }

    /// Return (or lazily create) the high-contrast magenta/charcoal checkerboard fallback image.
    pub fn missing_fallback(&mut self, images: &mut Assets<Image>) -> Handle<Image> {
        self.missing_fallback
            .get_or_insert_with(|| images.add(create_missing_texture_image()))
            .clone()
    }

    /// Load and cache a diffuse texture from `Vfs`, returning `(Handle<Image>, Option<Arc<RgbaImage>>)`.
    /// Never panics on missing or malformed image files; falls back to the checkerboard image.
    pub fn load_diffuse(
        &mut self,
        vfs: &Vfs,
        images: &mut Assets<Image>,
        texture_path: &str,
        clamped: bool,
    ) -> (Handle<Image>, Option<Arc<RgbaImage>>) {
        let key = (normalize_shader_name(texture_path), clamped);
        if let Some(cached) = self.diffuse.get(&key) {
            return (cached.handle.clone(), cached.rgba.clone());
        }

        let entry = match decode_rgba_from_vfs(vfs, texture_path) {
            Some(rgba) => {
                let mut image = rgba_to_bevy_image(&rgba, TextureFormat::Rgba8UnormSrgb);
                image.sampler = if clamped {
                    clamped_linear_sampler(&key.0)
                } else {
                    repeating_linear_sampler(&key.0)
                };
                CachedDiffuse {
                    handle: images.add(image),
                    rgba: Some(Arc::new(rgba)),
                }
            }
            None => {
                tracing::debug!(
                    texture = texture_path,
                    "texture missing in VFS; using fallback checkerboard"
                );
                CachedDiffuse {
                    handle: self.missing_fallback(images),
                    rgba: None,
                }
            }
        };

        let result = (entry.handle.clone(), entry.rgba.clone());
        self.diffuse.insert(key, entry);
        result
    }

    /// Load a drop-in normal map override (`<base>_n.{tga,png,jpg,dds}`) from VFS, or generate
    /// and cache a procedural Sobel normal map from `diffuse_rgba`.
    pub fn load_or_generate_normal(
        &mut self,
        vfs: &Vfs,
        images: &mut Assets<Image>,
        texture_path: &str,
        diffuse_rgba: Option<&RgbaImage>,
    ) -> Option<Handle<Image>> {
        let base_key = normalize_shader_name(texture_path);
        if let Some(handle) = self.normals.get(&base_key) {
            return Some(handle.clone());
        }

        // Prefer artist drop-in override `<path>_n.<ext>` when present in VFS.
        let override_base = format!("{base_key}_n");
        let handle = if let Some(override_rgba) = decode_rgba_from_vfs(vfs, &override_base) {
            let mut img = rgba_to_bevy_image(&override_rgba, TextureFormat::Rgba8Unorm);
            img.sampler = repeating_linear_sampler(&override_base);
            images.add(img)
        } else {
            let rgba = diffuse_rgba?;
            images.add(generate_procedural_normal_map(rgba))
        };

        self.normals.insert(base_key, handle.clone());
        Some(handle)
    }

    /// Load a drop-in roughness map (`<base>_r.<ext>`) from VFS or generate and cache a procedural
    /// metallic-roughness texture from `diffuse_rgba` and PBR hints.
    pub fn load_or_generate_roughness(
        &mut self,
        vfs: &Vfs,
        images: &mut Assets<Image>,
        texture_path: &str,
        diffuse_rgba: Option<&RgbaImage>,
        base_roughness: f32,
        metallic: f32,
    ) -> Option<Handle<Image>> {
        let base_key = normalize_shader_name(texture_path);
        let r_q = (base_roughness.clamp(0.0, 1.0) * 100.0).round() as u8;
        let m_q = (metallic.clamp(0.0, 1.0) * 100.0).round() as u8;
        let cache_key = (base_key.clone(), r_q, m_q);

        if let Some(handle) = self.roughness.get(&cache_key) {
            return Some(handle.clone());
        }

        let override_base = format!("{base_key}_r");
        let handle = if let Some(override_rgba) = decode_rgba_from_vfs(vfs, &override_base) {
            let mut img = rgba_to_bevy_image(&override_rgba, TextureFormat::Rgba8Unorm);
            img.sampler = repeating_linear_sampler(&override_base);
            images.add(img)
        } else {
            let rgba = diffuse_rgba?;
            images.add(generate_procedural_roughness_map(
                rgba,
                base_roughness,
                metallic,
            ))
        };

        self.roughness.insert(cache_key, handle.clone());
        Some(handle)
    }
}

/// Procedurally generate a 64×64 high-contrast magenta / charcoal checkerboard fallback [`Image`].
#[must_use]
pub fn create_missing_texture_image() -> Image {
    const SIZE: u32 = 64;
    const CELL: u32 = 8;
    const MAGENTA: [u8; 4] = [255, 0, 220, 255];
    const CHARCOAL: [u8; 4] = [30, 30, 36, 255];

    let mut data = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let even = ((x / CELL) + (y / CELL)).is_multiple_of(2);
            data.extend_from_slice(if even { &MAGENTA } else { &CHARCOAL });
        }
    }

    let mut image = Image::new(
        Extent3d {
            width: SIZE,
            height: SIZE,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::default(),
    );
    image.sampler = repeating_linear_sampler("etgold_missing_checkerboard");
    image
}

fn rgba_to_bevy_image(rgba: &RgbaImage, format: TextureFormat) -> Image {
    Image::new(
        Extent3d {
            width: rgba.width().max(1),
            height: rgba.height().max(1),
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        rgba.as_raw().clone(),
        format,
        RenderAssetUsages::default(),
    )
}

fn decode_image_bytes(bytes: &[u8], path: &str) -> Option<RgbaImage> {
    // TGA has no magic header, so `image::load_from_memory` cannot auto-detect it; use the
    // filename extension first and fall back to magic-byte sniffing.
    if let Some(ext) = path.rsplit('.').next()
        && let Some(fmt) = ImageFormat::from_extension(ext)
        && let Ok(img) = image::load_from_memory_with_format(bytes, fmt)
    {
        return Some(img.to_rgba8());
    }
    image::load_from_memory(bytes)
        .ok()
        .map(|img| img.to_rgba8())
}

/// Attempt to read and decode an image (`.tga`, `.jpg`, `.jpeg`, `.png`, `.dds`) from `Vfs`.
fn decode_rgba_from_vfs(vfs: &Vfs, path: &str) -> Option<RgbaImage> {
    let trimmed = path.trim().replace('\\', "/");
    if trimmed.is_empty() || trimmed.starts_with('$') {
        return None;
    }

    // Try exact path first if it already has an extension.
    if trimmed.contains('.')
        && let Ok(bytes) = vfs.read_bytes(&trimmed)
        && let Some(rgba) = decode_image_bytes(&bytes, &trimmed)
    {
        return Some(rgba);
    }

    // Try standard W:ET texture extensions in precedence order.
    let stem = normalize_shader_name(&trimmed);
    for ext in TEXTURE_EXTENSIONS {
        let candidate = format!("{stem}.{ext}");
        if let Ok(bytes) = vfs.read_bytes(&candidate)
            && let Some(rgba) = decode_image_bytes(&bytes, &candidate)
        {
            return Some(rgba);
        }
    }

    None
}

/// Intermediate CPU vertex/index accumulator for a single `(cluster, shader, lightmap)` mesh batch.
#[derive(Default)]
struct MeshBatchBuilder {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uv0s: Vec<[f32; 2]>,
    uv1s: Vec<[f32; 2]>,
    colors: Vec<[f32; 4]>,
    tangents: Vec<[f32; 4]>,
    has_explicit_tangents: bool,
    indices: Vec<u32>,
    clusters: BTreeSet<i32>,
}

impl MeshBatchBuilder {
    fn is_empty(&self) -> bool {
        self.indices.is_empty() || self.positions.is_empty()
    }

    fn append_face(&mut self, bsp: &BspMap, face_idx: usize, face: &BspFace) {
        match face.face_type {
            FaceType::Planar | FaceType::Mesh | FaceType::Foliage => {
                self.append_indexed_face(bsp, face);
            }
            FaceType::Patch => {
                self.append_patch_face(bsp, face_idx);
            }
            FaceType::Flare => {}
        }
    }

    fn append_indexed_face(&mut self, bsp: &BspMap, face: &BspFace) {
        let (Some(verts), Some(face_indices)) = (bsp.face_vertices(face), bsp.face_indices(face))
        else {
            return;
        };
        if verts.is_empty() || face_indices.len() < 3 {
            return;
        }

        let base_vertex = self.positions.len() as u32;
        for v in verts {
            let p = et_to_bevy_pos(v.position);
            let n = et_to_bevy_normal(v.normal);
            self.positions.push(p.to_array());
            self.normals.push(if n.length_squared() > 1e-6 {
                n.to_array()
            } else {
                [0.0, 1.0, 0.0]
            });
            self.uv0s.push(v.uv0.to_array());
            self.uv1s.push(v.uv1.to_array());
            // Keep albedo vertex color neutral white; baked BSP vertex colors represent Q3
            // fallback `r_vertexLight` data and would crush PBR diffuse lighting if multiplied.
            self.colors.push([1.0, 1.0, 1.0, 1.0]);
        }

        // Convert triangle indices and normalize winding to CCW matching outward vertex normals.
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

            let p0 = verts[i0].position;
            let p1 = verts[i1].position;
            let p2 = verts[i2].position;
            let avg_n = verts[i0].normal + verts[i1].normal + verts[i2].normal;
            let geom_n = (p1 - p0).cross(p2 - p0);

            // Real Q3/W:ET IBSP faces are wound CW relative to `normal`; flip to CCW for Bevy.
            if avg_n.length_squared() > 1e-8 && geom_n.dot(avg_n) < 0.0 {
                self.indices.push(base_vertex + i0 as u32);
                self.indices.push(base_vertex + i2 as u32);
                self.indices.push(base_vertex + i1 as u32);
            } else {
                self.indices.push(base_vertex + i0 as u32);
                self.indices.push(base_vertex + i1 as u32);
                self.indices.push(base_vertex + i2 as u32);
            }
        }
    }

    fn append_patch_face(&mut self, bsp: &BspMap, face_idx: usize) {
        let Ok(patch) = bsp.tessellate_face(face_idx, DEFAULT_PATCH_SUBDIVISIONS) else {
            return;
        };
        if patch.vertices.is_empty() || patch.indices.is_empty() {
            return;
        }

        let base_vertex = self.positions.len() as u32;
        if self.positions.is_empty() {
            self.has_explicit_tangents = true;
        }

        for v in &patch.vertices {
            let p = et_to_bevy_pos(v.position);
            let n = et_to_bevy_normal(v.normal);
            self.positions.push(p.to_array());
            self.normals.push(if n.length_squared() > 1e-6 {
                n.to_array()
            } else {
                [0.0, 1.0, 0.0]
            });
            self.uv0s.push(v.uv0.to_array());
            self.uv1s.push(v.uv1.to_array());
            self.colors.push([1.0, 1.0, 1.0, 1.0]);
            if self.has_explicit_tangents {
                self.tangents.push(et_to_bevy_tangent(v.tangent));
            }
        }

        for tri in patch.indices.as_chunks::<3>().0 {
            self.indices.push(base_vertex + tri[0]);
            self.indices.push(base_vertex + tri[1]);
            self.indices.push(base_vertex + tri[2]);
        }
    }

    fn build_mesh(self) -> Mesh {
        let use_explicit_tangents =
            self.has_explicit_tangents && self.tangents.len() == self.positions.len();

        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::default(),
        )
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, self.positions)
        .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, self.normals)
        .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, self.uv0s)
        .with_inserted_attribute(Mesh::ATTRIBUTE_UV_1, self.uv1s)
        .with_inserted_attribute(Mesh::ATTRIBUTE_COLOR, self.colors)
        .with_inserted_indices(Indices::U32(self.indices));

        if use_explicit_tangents {
            mesh.insert_attribute(Mesh::ATTRIBUTE_TANGENT, self.tangents);
        } else {
            // Generate MikkTSpace tangents for procedural/drop-in normal mapping; tolerate
            // degenerate triangles without panicking.
            let _ = mesh.generate_tangents();
        }

        mesh
    }
}

/// Map each face index in `0..bsp.faces.len()` to the set of PVS clusters whose leaves reference it.
fn build_face_cluster_map(bsp: &BspMap) -> Vec<BTreeSet<i32>> {
    let mut face_clusters = vec![BTreeSet::new(); bsp.faces.len()];

    for leaf in &bsp.leaves {
        if leaf.cluster < 0 {
            continue;
        }
        let Ok(first) = usize::try_from(leaf.first_leaf_face) else {
            continue;
        };
        let Ok(count) = usize::try_from(leaf.num_leaf_faces) else {
            continue;
        };
        let Some(end) = first.checked_add(count) else {
            continue;
        };
        let Some(slice) = bsp.leaf_faces.get(first..end) else {
            continue;
        };

        for &face_num in slice {
            if let Ok(face_idx) = usize::try_from(face_num)
                && let Some(set) = face_clusters.get_mut(face_idx)
            {
                set.insert(leaf.cluster);
            }
        }
    }

    face_clusters
}

fn should_skip_face(bsp: &BspMap, face: &BspFace, shader_def: &ShaderDef) -> bool {
    if face.face_type == FaceType::Flare {
        return true;
    }
    if shader_def.is_nodraw() || shader_def.is_sky() {
        return true;
    }
    if let Ok(idx) = usize::try_from(face.shader_num)
        && let Some(bsp_shader) = bsp.shaders.get(idx)
        && (bsp_shader.surface_flags & (SURF_NODRAW | SURF_SKY)) != 0
    {
        return true;
    }
    false
}

/// Choose a sensible initial viewer camera [`Transform`] in Bevy Y-up space from map spawn entities.
#[must_use]
pub fn find_map_spawn_transform(bsp: &BspMap) -> Transform {
    const PREFERRED_CLASSES: [&str; 6] = [
        "info_player_intermission",
        "info_player_deathmatch",
        "team_CTF_bluespawn",
        "team_CTF_redspawn",
        "info_player_start",
        "team_WOLF_objective",
    ];

    for preferred in PREFERRED_CLASSES {
        if let Some(ent) = bsp.entities.iter().find(|e| {
            e.classname()
                .is_some_and(|c| c.eq_ignore_ascii_case(preferred))
        }) && let Some(origin_et) = ent.origin()
        {
            // Raise eye height slightly above player spawn feet (+48 Quake units).
            let eye_et = origin_et + glam::Vec3::new(0.0, 0.0, 48.0);
            let pos_bevy = et_to_bevy_pos(eye_et);

            // Intermission cameras in W:ET usually aim at a `target` -> `targetname` entity.
            if let Some(target_name) = ent.get("target")
                && let Some(target_ent) = bsp.entities.iter().find(|e| {
                    e.get("targetname")
                        .is_some_and(|tn| tn.eq_ignore_ascii_case(target_name))
                })
                && let Some(target_et) = target_ent.origin()
            {
                let look_bevy = et_to_bevy_pos(target_et);
                return Transform::from_translation(pos_bevy).looking_at(look_bevy, Vec3::Y);
            }

            let rot_bevy = ent
                .angles()
                .map(et_angles_to_bevy_quat)
                .unwrap_or(Quat::IDENTITY);
            return Transform::from_translation(pos_bevy).with_rotation(rot_bevy);
        }
    }

    // Fallback: center of worldspawn bounds slightly elevated.
    if let Some(ws) = bsp.worldspawn_model() {
        let center_et = (ws.mins + ws.maxs) * 0.5;
        return Transform::from_translation(et_to_bevy_pos(center_et));
    }

    Transform::from_xyz(0.0, 96.0, 256.0).looking_at(Vec3::ZERO, Vec3::Y)
}

/// Bundled ECS parameters for [`handle_load_map_requests_system`].
#[derive(SystemParam)]
pub struct MapLoaderParams<'w, 's> {
    pub commands: Commands<'w, 's>,
    pub vfs_res: Option<Res<'w, MapVfsResource>>,
    pub settings: Res<'w, RenderSettings>,
    pub meshes: ResMut<'w, Assets<Mesh>>,
    pub images: ResMut<'w, Assets<Image>>,
    pub materials: ResMut<'w, Assets<Q3EnhancedMaterial>>,
    pub texture_cache: ResMut<'w, TextureCache>,
    pub loaded_map: ResMut<'w, LoadedMapAssets>,
    pub ambient: ResMut<'w, GlobalAmbientLight>,
    pub shadow_map: ResMut<'w, DirectionalLightShadowMap>,
    pub existing_map_entities: Query<'w, 's, Entity, With<MapEntity>>,
    pub freecam_query:
        Query<'w, 's, (&'static mut Transform, &'static mut FreeCamController), With<Camera3d>>,
}

/// System listening for [`LoadMapRequest`] messages to load or switch IBSP v47 maps live.
pub fn handle_load_map_requests_system(
    mut requests: MessageReader<LoadMapRequest>,
    mut params: MapLoaderParams,
) {
    let Some(last_req) = requests.read().last().cloned() else {
        return;
    };

    let Some(vfs_res) = params.vfs_res.as_ref() else {
        tracing::warn!(
            map = %last_req.map_name,
            "cannot load map: MapVfsResource is not inserted"
        );
        return;
    };

    let bsp = match BspMap::load_from_vfs(&vfs_res.vfs, &last_req.map_name) {
        Ok(map) => Arc::new(map),
        Err(err) => {
            tracing::error!(map = %last_req.map_name, error = %err, "failed to load BSP map");
            return;
        }
    };

    // Despawn all entities belonging to the previously loaded map.
    for entity in &params.existing_map_entities {
        params.commands.entity(entity).despawn();
    }

    let vfs = Arc::clone(&vfs_res.vfs);
    let shaders = Arc::clone(&vfs_res.shaders);
    load_bsp_into_world(&last_req.map_name, bsp, &vfs, &shaders, &mut params);
}

fn load_bsp_into_world(
    map_name: &str,
    bsp: Arc<BspMap>,
    vfs: &Vfs,
    shaders: &ShaderLibrary,
    params: &mut MapLoaderParams,
) {
    let settings_snapshot = params.settings.clone();
    let lightmaps = decode_all_map_lightmaps(
        &bsp,
        vfs,
        map_name,
        &mut params.images,
        settings_snapshot.lightmap_overbright,
    );
    let profile = settings_snapshot.profile();

    // Resolve and cache one ShaderDef + Q3EnhancedMaterial per `(shader_index, has_lightmap)`.
    let shader_defs: Vec<ShaderDef> = bsp
        .shaders
        .iter()
        .map(|s| shaders.get_or_default(&s.name))
        .collect();

    let mut material_cache: HashMap<(usize, bool), Handle<Q3EnhancedMaterial>> = HashMap::new();
    let mut get_or_build_material = |shader_idx: usize,
                                     has_lightmap: bool,
                                     texture_cache: &mut TextureCache,
                                     images: &mut Assets<Image>,
                                     materials: &mut Assets<Q3EnhancedMaterial>|
     -> Handle<Q3EnhancedMaterial> {
        if let Some(handle) = material_cache.get(&(shader_idx, has_lightmap)) {
            return handle.clone();
        }
        let def = shader_defs
            .get(shader_idx)
            .cloned()
            .unwrap_or_else(|| ShaderLibrary::default_for_texture("missing"));

        let diffuse_path = def.primary_diffuse_texture().unwrap_or(def.name.as_str());
        let clamped = primary_diffuse_stage(&def)
            .is_some_and(|st| matches!(st.map, Some(MapSource::ClampMap(_))));

        let (diffuse_handle, diffuse_rgba) =
            texture_cache.load_diffuse(vfs, images, diffuse_path, clamped);

        let (normal_handle, roughness_handle) =
            if profile.procedural_normals && !def.pbr_hint.is_water {
                let n = texture_cache.load_or_generate_normal(
                    vfs,
                    images,
                    diffuse_path,
                    diffuse_rgba.as_deref(),
                );
                let r = texture_cache.load_or_generate_roughness(
                    vfs,
                    images,
                    diffuse_path,
                    diffuse_rgba.as_deref(),
                    def.pbr_hint.roughness,
                    def.pbr_hint.metallic,
                );
                (n, r)
            } else {
                (None, None)
            };

        let mat = build_q3_enhanced_material(Q3MaterialBuildInputs {
            shader: &def,
            diffuse_texture: diffuse_handle,
            normal_texture: normal_handle,
            roughness_texture: roughness_handle,
            has_lightmap,
            settings: &settings_snapshot,
        });
        let handle = materials.add(mat);
        material_cache.insert((shader_idx, has_lightmap), handle.clone());
        handle
    };

    // 1. Batch worldspawn (*0) faces by `(primary_cluster, shader_idx, lightmap_num)`.
    let face_clusters = build_face_cluster_map(&bsp);
    let mut world_batches: HashMap<(i32, usize, i32), MeshBatchBuilder> = HashMap::new();

    if let Some(ws_model) = bsp.worldspawn_model() {
        for face_idx in ws_model.face_range {
            let face = &bsp.faces[face_idx];
            let Ok(shader_idx) = usize::try_from(face.shader_num) else {
                continue;
            };
            let Some(shader_def) = shader_defs.get(shader_idx) else {
                continue;
            };
            if should_skip_face(&bsp, face, shader_def) {
                continue;
            }

            let clusters_for_face = &face_clusters[face_idx];
            let primary_cluster = clusters_for_face.first().copied().unwrap_or(-1);
            let lm_key = if face.lightmap_num >= 0 && (face.lightmap_num as usize) < lightmaps.len()
            {
                face.lightmap_num
            } else {
                -1
            };

            let batch = world_batches
                .entry((primary_cluster, shader_idx, lm_key))
                .or_default();
            batch.clusters.extend(clusters_for_face.iter().copied());
            batch.append_face(&bsp, face_idx, face);
        }
    }

    let mut world_batch_count = 0usize;
    for ((primary_cluster, shader_idx, lm_key), builder) in world_batches {
        if builder.is_empty() {
            continue;
        }
        let clusters: Vec<i32> = if builder.clusters.is_empty() {
            vec![primary_cluster]
        } else {
            builder.clusters.iter().copied().collect()
        };
        let lm_handle = usize::try_from(lm_key)
            .ok()
            .and_then(|idx| lightmaps.get(idx).cloned());
        let material = get_or_build_material(
            shader_idx,
            lm_handle.is_some(),
            &mut params.texture_cache,
            &mut params.images,
            &mut params.materials,
        );
        let mesh = params.meshes.add(builder.build_mesh());

        let mut ec = params.commands.spawn((
            Name::new(format!(
                "WorldBatch_c{primary_cluster}_s{shader_idx}_lm{lm_key}"
            )),
            MapEntity,
            PvsCluster {
                primary: primary_cluster,
                clusters,
            },
            Mesh3d(mesh),
            MeshMaterial3d(material),
            Transform::IDENTITY,
            Visibility::Inherited,
        ));
        if let Some(lm_image) = lm_handle {
            ec.insert(Lightmap {
                image: lm_image,
                ..default()
            });
        }
        world_batch_count += 1;
    }

    // 2. Build inline brush submodels (*1, *2, ...) as separate mesh parts stored in LoadedMapAssets.
    let mut inline_models: HashMap<usize, Vec<SubmodelMeshPart>> = HashMap::new();
    for sub in bsp.inline_models() {
        let mut sub_batches: HashMap<(usize, i32), MeshBatchBuilder> = HashMap::new();
        for face_idx in sub.face_range {
            let face = &bsp.faces[face_idx];
            let Ok(shader_idx) = usize::try_from(face.shader_num) else {
                continue;
            };
            let Some(shader_def) = shader_defs.get(shader_idx) else {
                continue;
            };
            if should_skip_face(&bsp, face, shader_def) {
                continue;
            }
            let lm_key = if face.lightmap_num >= 0 && (face.lightmap_num as usize) < lightmaps.len()
            {
                face.lightmap_num
            } else {
                -1
            };
            sub_batches
                .entry((shader_idx, lm_key))
                .or_default()
                .append_face(&bsp, face_idx, face);
        }

        let mut parts = Vec::new();
        for ((shader_idx, lm_key), builder) in sub_batches {
            if builder.is_empty() {
                continue;
            }
            let lm_handle = usize::try_from(lm_key)
                .ok()
                .and_then(|idx| lightmaps.get(idx).cloned());
            let material = get_or_build_material(
                shader_idx,
                lm_handle.is_some(),
                &mut params.texture_cache,
                &mut params.images,
                &mut params.materials,
            );
            let mesh = params.meshes.add(builder.build_mesh());
            parts.push(SubmodelMeshPart {
                mesh,
                material,
                lightmap: lm_handle,
            });
        }
        if !parts.is_empty() {
            inline_models.insert(sub.index, parts);
        }
    }

    // Spawn initial placement for visible inline brush entities (doors, bridges, props).
    for ent in &bsp.entities {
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
        let Some(parts) = inline_models.get(&model_idx) else {
            continue;
        };
        let origin_bevy = ent.origin().map(et_to_bevy_pos).unwrap_or(Vec3::ZERO);
        let rot_bevy = ent
            .angles()
            .map(et_angles_to_bevy_quat)
            .unwrap_or(Quat::IDENTITY);
        let transform = Transform::from_translation(origin_bevy).with_rotation(rot_bevy);

        for (part_idx, part) in parts.iter().enumerate() {
            let mut ec = params.commands.spawn((
                Name::new(format!("InlineModel_{model_idx}_p{part_idx}")),
                MapEntity,
                InlineBrushModel {
                    model_index: model_idx,
                },
                Mesh3d(part.mesh.clone()),
                MeshMaterial3d(part.material.clone()),
                transform,
                Visibility::Inherited,
            ));
            if let Some(lm_image) = &part.lightmap {
                ec.insert(Lightmap {
                    image: lm_image.clone(),
                    ..default()
                });
            }
        }
    }

    // 3. Spawn hybrid lighting (sun CSM + budgeted atmospheric point lights).
    let light_entities = spawn_map_lighting(
        &mut params.commands,
        &bsp,
        shaders,
        &params.settings,
        &mut params.ambient,
        &mut params.shadow_map,
    );

    // 4. Compute spawn transform and relocate any active FreeCam viewer.
    let spawn_transform = find_map_spawn_transform(&bsp);
    for (mut cam_transform, mut freecam) in &mut params.freecam_query {
        *cam_transform = spawn_transform;
        freecam.sync_angles_from_transform(&spawn_transform);
    }

    tracing::info!(
        map = map_name,
        world_batches = world_batch_count,
        inline_models = inline_models.len(),
        lightmaps = lightmaps.len(),
        lights = light_entities.len(),
        "loaded IBSP v47 scene"
    );

    params.loaded_map.map_name = Some(map_name.to_owned());
    params.loaded_map.bsp = Some(bsp);
    params.loaded_map.lightmaps = lightmaps;
    params.loaded_map.inline_models = inline_models;
    params.loaded_map.spawn_transform = spawn_transform;
}

/// Per-frame PVS visibility system toggling [`Visibility`] of occluded [`PvsCluster`] batches
/// based on the active 3D camera's current BSP cluster.
pub fn pvs_visibility_system(
    loaded_map: Res<LoadedMapAssets>,
    settings: Res<RenderSettings>,
    camera_query: Query<&GlobalTransform, With<Camera3d>>,
    mut batch_query: Query<(&PvsCluster, &mut Visibility)>,
    mut last_camera_cluster: Local<Option<i32>>,
    mut last_pvs_enabled: Local<bool>,
) {
    let Some(bsp) = loaded_map.bsp.as_deref() else {
        *last_camera_cluster = None;
        return;
    };

    if !settings.pvs_culling_enabled {
        if *last_pvs_enabled {
            for (_, mut vis) in &mut batch_query {
                *vis = Visibility::Inherited;
            }
            *last_pvs_enabled = false;
            *last_camera_cluster = None;
        }
        return;
    }

    let Some(cam_transform) = camera_query.iter().next() else {
        return;
    };

    let cam_et = bevy_to_et_pos(cam_transform.translation());
    let current_cluster = bsp.point_cluster(cam_et);

    if *last_pvs_enabled
        && *last_camera_cluster == Some(current_cluster)
        && !loaded_map.is_changed()
    {
        return;
    }

    *last_pvs_enabled = true;
    *last_camera_cluster = Some(current_cluster);

    for (cluster, mut vis) in &mut batch_query {
        *vis = if cluster.is_visible_from(bsp, current_cluster) {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, LIGHTMAP_BYTES, LIGHTMAP_HEIGHT, LIGHTMAP_WIDTH, LUMP_COUNT,
        LumpKind,
    };

    #[test]
    fn missing_texture_checkerboard_has_expected_size_and_high_contrast() {
        let img = create_missing_texture_image();
        assert_eq!(img.texture_descriptor.size.width, 64);
        assert_eq!(img.texture_descriptor.size.height, 64);
        assert_eq!(img.texture_descriptor.format, TextureFormat::Rgba8UnormSrgb);

        let data = img.data.as_ref().expect("checkerboard pixel buffer");
        assert_eq!(data.len(), 64 * 64 * 4);
        // Top-left cell (0,0) = magenta, adjacent cell (8,0) = charcoal.
        assert_eq!(&data[0..4], &[255, 0, 220, 255]);
        let adj = 8 * 4;
        assert_eq!(&data[adj..adj + 4], &[30, 30, 36, 255]);
    }

    #[test]
    fn batch_builder_converts_planar_and_patch_faces_with_all_attributes() {
        // Construct minimal valid IBSP v47 with 1 planar face, 1 3x3 patch face, and 2 PVS clusters.
        let mut lumps: [Vec<u8>; LUMP_COUNT] = std::array::from_fn(|_| Vec::new());

        // Lump 0: Entities
        lumps[LumpKind::Entities.index()] =
            b"{\"classname\" \"worldspawn\"}{\"classname\" \"info_player_deathmatch\" \"origin\" \"0 0 32\" \"angle\" \"90\"}\0"
                .to_vec();

        // Lump 1: Shaders (1 concrete surface)
        let mut shaders = vec![0_u8; 72];
        let name = b"textures/test/brick";
        shaders[..name.len()].copy_from_slice(name);
        lumps[LumpKind::Shaders.index()] = shaders;

        // Lump 10: DrawVerts (3 planar + 9 patch = 12 verts)
        let mut verts = Vec::new();
        let push_v = |buf: &mut Vec<u8>, p: [f32; 3], uv: [f32; 2]| {
            for f in p {
                buf.extend_from_slice(&f.to_le_bytes());
            }
            for f in uv {
                buf.extend_from_slice(&f.to_le_bytes());
            }
            for f in uv {
                buf.extend_from_slice(&f.to_le_bytes());
            }
            for f in [0.0_f32, 0.0, 1.0] {
                buf.extend_from_slice(&f.to_le_bytes());
            }
            buf.extend_from_slice(&[255, 255, 255, 255]);
        };
        push_v(&mut verts, [0.0, 0.0, 0.0], [0.0, 0.0]);
        push_v(&mut verts, [64.0, 0.0, 0.0], [1.0, 0.0]);
        push_v(&mut verts, [0.0, 64.0, 0.0], [0.0, 1.0]);
        for r in 0..3 {
            for c in 0..3 {
                push_v(
                    &mut verts,
                    [
                        c as f32 * 32.0,
                        r as f32 * 32.0,
                        if c == 1 { 8.0 } else { 0.0 },
                    ],
                    [c as f32 * 0.5, r as f32 * 0.5],
                );
            }
        }
        lumps[LumpKind::DrawVerts.index()] = verts;

        // Lump 11: DrawIndexes (CW in Z-up: 0, 2, 1 so normal-check flips to CCW 0, 1, 2)
        let mut idxs = Vec::new();
        for i in [0_i32, 2, 1] {
            idxs.extend_from_slice(&i.to_le_bytes());
        }
        lumps[LumpKind::DrawIndexes.index()] = idxs;

        // Lump 13: Faces (face 0 planar, face 1 3x3 patch)
        let mut faces = Vec::new();
        let push_face = |buf: &mut Vec<u8>, spec: [i32; 7]| {
            let [ftype, fv, nv, fi, ni, pw, ph] = spec;
            buf.extend_from_slice(&0_i32.to_le_bytes()); // shader 0
            buf.extend_from_slice(&(-1_i32).to_le_bytes()); // fog
            buf.extend_from_slice(&ftype.to_le_bytes());
            buf.extend_from_slice(&fv.to_le_bytes());
            buf.extend_from_slice(&nv.to_le_bytes());
            buf.extend_from_slice(&fi.to_le_bytes());
            buf.extend_from_slice(&ni.to_le_bytes());
            buf.extend_from_slice(&0_i32.to_le_bytes()); // lightmap 0
            buf.extend_from_slice(&0_i32.to_le_bytes());
            buf.extend_from_slice(&0_i32.to_le_bytes());
            buf.extend_from_slice(&(LIGHTMAP_WIDTH as i32).to_le_bytes());
            buf.extend_from_slice(&(LIGHTMAP_HEIGHT as i32).to_le_bytes());
            for _ in 0..12 {
                buf.extend_from_slice(&0.0_f32.to_le_bytes());
            }
            buf.extend_from_slice(&pw.to_le_bytes());
            buf.extend_from_slice(&ph.to_le_bytes());
        };
        push_face(&mut faces, [1, 0, 3, 0, 3, 0, 0]);
        push_face(&mut faces, [2, 3, 9, 0, 0, 3, 3]);
        lumps[LumpKind::Faces.index()] = faces;

        // Lump 14: 1 Lightmap
        lumps[LumpKind::Lightmaps.index()] = vec![200_u8; LIGHTMAP_BYTES];

        // Lump 16: VisData (2 clusters: cluster 0 sees {0}; cluster 1 sees {0, 1})
        let mut vis = Vec::new();
        vis.extend_from_slice(&2_i32.to_le_bytes());
        vis.extend_from_slice(&1_i32.to_le_bytes());
        vis.push(0b0000_0001);
        vis.push(0b0000_0011);
        lumps[LumpKind::VisData.index()] = vis;

        // Assemble binary IBSP v47
        let mut raw = Vec::new();
        raw.extend_from_slice(&BSP_MAGIC);
        raw.extend_from_slice(&BSP_VERSION.to_le_bytes());
        let dir_start = raw.len();
        raw.resize(dir_start + LUMP_COUNT * 8, 0);
        for kind in LumpKind::ALL {
            let payload = &lumps[kind.index()];
            let off = raw.len() as i32;
            let len = payload.len() as i32;
            let e = dir_start + kind.index() * 8;
            raw[e..e + 4].copy_from_slice(&off.to_le_bytes());
            raw[e + 4..e + 8].copy_from_slice(&len.to_le_bytes());
            raw.extend_from_slice(payload);
        }

        let bsp = BspMap::parse(&raw).expect("synthetic BSP parses");

        let mut builder = MeshBatchBuilder::default();
        builder.append_face(&bsp, 0, &bsp.faces[0]);
        builder.append_face(&bsp, 1, &bsp.faces[1]);

        let mesh = builder.build_mesh();
        assert!(mesh.attribute(Mesh::ATTRIBUTE_POSITION).is_some());
        assert!(mesh.attribute(Mesh::ATTRIBUTE_NORMAL).is_some());
        assert!(mesh.attribute(Mesh::ATTRIBUTE_UV_0).is_some());
        assert!(mesh.attribute(Mesh::ATTRIBUTE_UV_1).is_some());
        assert!(mesh.attribute(Mesh::ATTRIBUTE_COLOR).is_some());
        // 3 planar verts + 7*7 (49) tessellated patch verts = 52 verts.
        assert_eq!(mesh.count_vertices(), 52);

        // Verify PvsCluster visibility queries.
        let c0 = PvsCluster::single(0);
        let c1 = PvsCluster::single(1);
        assert!(c0.is_visible_from(&bsp, 0));
        assert!(!c1.is_visible_from(&bsp, 0));
        assert!(c0.is_visible_from(&bsp, 1));
        assert!(c1.is_visible_from(&bsp, 1));
    }
}
