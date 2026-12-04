//! `.egw` static prop models (#52, #54): drawable `.glb` parts with collision-only `col_*` nodes
//! stripped, model bounds and averaged colour for far representations, merged HLOD cluster
//! proxies, and model-sized, model-coloured impostor billboards.

use std::collections::BTreeMap;
use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use etgold_bsp::EgwCollisionBrush;
use etgold_models::{GlbPrimitive, GlbScene};

use crate::render::coords::{et_to_bevy_normal, et_to_bevy_pos};
use crate::render::models::ModelMaterial;

/// Case-insensitive name prefix of glTF nodes that only feed build-time collision brushes and are
/// never drawn.
pub const COLLISION_NODE_PREFIX: &str = "col_";

/// Vertex cap of one merged HLOD cluster proxy; larger clusters fall back to member boxes.
pub const MAX_HLOD_PROXY_VERTICES: usize = 262_144;

/// Default spatial chunk width (Quake units) for batching static cover collision brushes (#119).
pub const DEFAULT_COVER_BRUSH_CHUNK_SIZE: f32 = 2048.0;

/// Spatial chunk width (Quake units) for merging static scattered props (trees, rocks, bushes)
/// into GPU-culled, `VisibilityRange`-switched chunk batches (#139).
pub const SCATTER_CHUNK_SIZE: f32 = 2048.0;

/// Minimum qualifying scatter instances sharing an archetype and spatial chunk required to merge
/// into a GPU-culled scatter batch instead of individual flat prop entities (#139).
pub const SCATTER_BATCH_MIN_INSTANCES: usize = 4;

/// Maximum vertices per merged scatter chunk (keeps every chunk on compact 16-bit `Indices::U16`,
/// halving index buffer VRAM and bandwidth, #119, #139).
pub const MAX_SCATTER_CHUNK_VERTICES: usize = 65_530;

/// Minimum model bounding radius (Quake units) required for a static prop to cast CSM shadows
/// (#119). Smaller cosmetic clutter receives `NotShadowCaster`.
pub const SHADOW_CASTER_MIN_BOUND_RADIUS: f32 = 48.0;

/// Coarsest mesh LOD level still allowed to cast CSM shadows (`0` = LOD0, `1` = LOD1; `>= 2`
/// receives `NotShadowCaster`, #119).
pub const SHADOW_CASTER_MAX_LOD_LEVEL: usize = 1;

/// Brush face surface flags that clip adjacent faces but never emit visible triangles.
const NON_DRAWING_BRUSH_FACE: u32 =
    etgold_physics::SURF_NODRAW | etgold_physics::SURF_SKIP | etgold_physics::SURF_HINT;

/// Distance (Quake units) within which a clipped face lies on another brush plane.
const BRUSH_FACE_PLANE_EPSILON: f32 = 0.05;

/// Model-space box (Z-up, Quake units) assumed for props whose model failed to load.
const FALLBACK_PROP_HALF_EXTENT: f32 = 64.0;

/// Choose compact `Indices::U16` whenever `vertex_count < u16::MAX` (saving 50% index buffer
/// bandwidth/VRAM), falling back to `Indices::U32` for large meshes (#119).
#[must_use]
pub fn compact_indices(vertex_count: usize, indices: Vec<u32>) -> Indices {
    if vertex_count < usize::from(u16::MAX) {
        Indices::U16(indices.into_iter().map(|i| i as u16).collect())
    } else {
        Indices::U32(indices)
    }
}

/// Shadow-caster budget policy for `.egw` static props (#119).
///
/// Returns `false` (caller should insert `NotShadowCaster`) for HLOD proxies, impostors, distant
/// prop LODs (`>= 2`), and small cosmetic props (`bound_radius < SHADOW_CASTER_MIN_BOUND_RADIUS`).
#[inline]
#[must_use]
pub fn prop_should_cast_shadow(
    lod_level: usize,
    is_hlod: bool,
    is_impostor: bool,
    bound_radius: f32,
) -> bool {
    !is_hlod
        && !is_impostor
        && lod_level <= SHADOW_CASTER_MAX_LOD_LEVEL
        && bound_radius.is_finite()
        && bound_radius >= SHADOW_CASTER_MIN_BOUND_RADIUS
}

/// Whether `prim` is instanced by a collision-only glTF node (`col_*`, case-insensitive), the
/// same rule `etgold-modkit` uses to compile prop collision brushes at build time.
#[must_use]
pub fn is_collision_only_glb_primitive(prim: &GlbPrimitive) -> bool {
    prim.node_name.as_deref().is_some_and(|name| {
        name.get(..COLLISION_NODE_PREFIX.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(COLLISION_NODE_PREFIX))
    })
}

/// Remove every collision-only primitive from `scene`, returning how many were dropped.
pub fn strip_collision_only_primitives(scene: &mut GlbScene) -> usize {
    let before = scene.primitives.len();
    scene
        .primitives
        .retain(|prim| !is_collision_only_glb_primitive(prim));
    before - scene.primitives.len()
}

/// Far-representation metadata of a drawable `.glb` model.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EgwPropModelInfo {
    /// Model-space (id Tech 3 Z-up) minimum corner of the drawable primitives.
    pub bounds_min: Vec3,
    /// Model-space (id Tech 3 Z-up) maximum corner of the drawable primitives.
    pub bounds_max: Vec3,
    /// Surface-area-weighted average base colour, in the same sRGB-encoded convention
    /// [`super::glb_standard_material`] gives the glTF factor.
    pub average_srgb: Vec3,
}

impl EgwPropModelInfo {
    /// Bounds and area-weighted colour of `scene`'s primitives (`None` without finite geometry).
    #[must_use]
    pub fn from_scene(scene: &GlbScene) -> Option<Self> {
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        let mut color_sum = Vec3::ZERO;
        let mut area_sum = 0.0_f32;
        let mut plain_sum = Vec3::ZERO;
        for prim in &scene.primitives {
            let color = primitive_srgb(scene, prim);
            plain_sum += color;
            for p in prim.positions.iter().filter(|p| p.is_finite()) {
                lo = lo.min(*p);
                hi = hi.max(*p);
            }
            let mut area = 0.0_f32;
            for tri in prim.indices.as_chunks::<3>().0 {
                let (Some(a), Some(b), Some(c)) = (
                    prim.positions.get(tri[0] as usize),
                    prim.positions.get(tri[1] as usize),
                    prim.positions.get(tri[2] as usize),
                ) else {
                    continue;
                };
                let twice = (*b - *a).cross(*c - *a).length();
                if twice.is_finite() {
                    area += twice * 0.5;
                }
            }
            color_sum += color * area;
            area_sum += area;
        }
        if !lo.is_finite() || !hi.is_finite() {
            return None;
        }
        let average_srgb = if area_sum > 1e-6 && color_sum.is_finite() {
            color_sum / area_sum
        } else if scene.primitives.is_empty() {
            Vec3::splat(0.5)
        } else {
            plain_sum / scene.primitives.len() as f32
        };
        Some(Self {
            bounds_min: lo,
            bounds_max: hi,
            average_srgb: average_srgb.clamp(Vec3::ZERO, Vec3::ONE),
        })
    }

    /// Radius around the model origin enclosing the whole model, whatever its rotation.
    #[must_use]
    pub fn radius(&self) -> f32 {
        self.bounds_min.length().max(self.bounds_max.length())
    }
}

/// sRGB-encoded base colour factor of `prim`'s material (glTF default material: white).
fn primitive_srgb(scene: &GlbScene, prim: &GlbPrimitive) -> Vec3 {
    let factor = prim
        .material
        .and_then(|i| scene.materials.get(i))
        .map_or([1.0; 4], |m| m.base_color_factor);
    let c = Vec3::new(factor[0], factor[1], factor[2]);
    if c.is_finite() {
        c.clamp(Vec3::ZERO, Vec3::ONE)
    } else {
        Vec3::ONE
    }
}

/// A drawable prop model loaded for an `.egw` world: a `.glb` (plain PBR factors, or Q3 shader
/// materials via [`super::stock`]) or a stock `.md3` / `.mdc`.
#[derive(Debug, Clone, Default)]
pub struct EgwPropModel {
    /// Render meshes + materials (empty when the model is missing or has nothing drawable).
    pub parts: Vec<(Handle<Mesh>, ModelMaterial)>,
    /// Bounds / averaged colour of the drawable geometry.
    pub info: Option<EgwPropModelInfo>,
    /// Drawable geometry (embedded images dropped) kept while the world spawns, for merged HLOD
    /// cluster proxies.
    pub scene: Option<Arc<GlbScene>>,
}

/// Load `path` from the VFS as an [`EgwPropModel`] (empty, logged, on any error).
pub fn load_prop_model(
    vfs: &etgold_vfs::Vfs,
    path: &str,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
) -> EgwPropModel {
    // Stock id Tech 3 models are prepared by `stock::prepare_egw_stock_assets_system`.
    if super::stock::is_q3_model_path(path) {
        return EgwPropModel::default();
    }
    let Some(mut scene) = super::read_glb_scene(vfs, path) else {
        return EgwPropModel::default();
    };
    let parts = super::glb_scene_parts(&scene, meshes, materials)
        .into_iter()
        .map(|(mesh_handle, mat)| {
            if let Some(mut mesh) = meshes.get_mut(&mesh_handle) {
                mesh.asset_usage = RenderAssetUsages::RENDER_WORLD;
            }
            (mesh_handle, ModelMaterial::Standard(mat))
        })
        .collect();
    super::stock::bake_embedded_base_color_averages(&mut scene);
    let info = EgwPropModelInfo::from_scene(&scene);
    // Only geometry + material factors are needed past this point.
    scene.images = Vec::new();
    EgwPropModel {
        parts,
        info,
        scene: Some(Arc::new(scene)),
    }
}

/// World transform of an `.egw` instance root (Bevy Y-up), `None` for non-finite placements.
#[must_use]
pub fn instance_transform(instance: &etgold_bsp::EgwInstance) -> Option<Transform> {
    let origin = Vec3::from_array(instance.origin);
    let angles = Vec3::from_array(instance.angles_deg);
    if !origin.is_finite() || !angles.is_finite() {
        return None;
    }
    let scale = if instance.scale.is_finite() && instance.scale > 0.0 {
        instance.scale
    } else {
        1.0
    };
    Some(Transform {
        translation: et_to_bevy_pos(origin),
        rotation: crate::render::vehicles::et_model_angles_to_bevy_quat(angles),
        scale: Vec3::splat(scale),
    })
}

/// Billboard impostor quad for a model with Z-up model-space bounds `info`: as wide as the
/// model's widest horizontal extent, as tall as the model, facing `+Z` (rotated toward the camera
/// around its vertical axis), with a darker base like ambient-occluded foliage. Returns the mesh
/// and the child translation (Bevy Y-up, model space) placing its bottom centre under the model.
#[must_use]
pub fn build_prop_impostor(info: Option<&EgwPropModelInfo>) -> (Mesh, Vec3) {
    let (lo, hi) = info.map_or(
        (Vec3::new(-48.0, -48.0, 0.0), Vec3::new(48.0, 48.0, 128.0)),
        |i| (i.bounds_min, i.bounds_max),
    );
    let size = (hi - lo).max(Vec3::splat(8.0));
    let hw = size.x.max(size.y) * 0.5;
    let h = size.z;
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    );
    mesh.insert_attribute(
        Mesh::ATTRIBUTE_POSITION,
        vec![[-hw, 0.0, 0.0], [hw, 0.0, 0.0], [hw, h, 0.0], [-hw, h, 0.0]],
    );
    // Half sky-facing so distant props are lit like the ground around them rather than flipping
    // brightness with the view direction.
    let n = Vec3::new(0.0, 0.6, 0.8).to_array();
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, vec![n; 4]);
    mesh.insert_attribute(
        Mesh::ATTRIBUTE_UV_0,
        vec![[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]],
    );
    let base = [0.7, 0.7, 0.7, 1.0];
    let top = [1.0, 1.0, 1.0, 1.0];
    mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, vec![base, base, top, top]);
    mesh.insert_indices(Indices::U16(vec![0, 1, 2, 0, 2, 3]));
    let center = (lo + hi) * 0.5;
    let offset = et_to_bevy_pos(Vec3::new(center.x, center.y, lo.z));
    (
        mesh,
        if offset.is_finite() {
            offset
        } else {
            Vec3::ZERO
        },
    )
}

/// Impostor material for a model's averaged colour (vertex colours shade it).
#[must_use]
pub fn prop_impostor_material(info: Option<&EgwPropModelInfo>) -> StandardMaterial {
    let c = info.map_or(Vec3::new(0.46, 0.50, 0.42), |i| i.average_srgb);
    StandardMaterial {
        base_color: Color::srgb(c.x, c.y, c.z),
        perceptual_roughness: 0.95,
        reflectance: 0.2,
        double_sided: true,
        cull_mode: None,
        ..default()
    }
}

/// Accumulates HLOD cluster members (transformed into world space) into one vertex-coloured
/// proxy mesh, so a distant cluster is one draw that keeps its members' shapes and colours.
#[derive(Debug, Default)]
pub struct HlodProxyBuilder {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    colors: Vec<[f32; 4]>,
    indices: Vec<u32>,
}

impl HlodProxyBuilder {
    /// Vertices accumulated so far.
    #[must_use]
    pub fn vertex_count(&self) -> usize {
        self.positions.len()
    }

    /// Append every primitive of `scene` placed by `transform`; returns `false` (appending
    /// nothing) when it would exceed [`MAX_HLOD_PROXY_VERTICES`].
    pub fn add_scene(&mut self, scene: &GlbScene, transform: &Transform) -> bool {
        let verts: usize = scene.primitives.iter().map(|p| p.positions.len()).sum();
        if self.positions.len().saturating_add(verts) > MAX_HLOD_PROXY_VERTICES {
            return false;
        }
        for prim in &scene.primitives {
            let Ok(base) = u32::try_from(self.positions.len()) else {
                return false;
            };
            let srgb = primitive_srgb(scene, prim);
            let lin = Color::srgb(srgb.x, srgb.y, srgb.z).to_linear();
            let color = [lin.red, lin.green, lin.blue, 1.0];
            for (i, p) in prim.positions.iter().enumerate() {
                let world = transform.transform_point(et_to_bevy_pos(*p));
                let world = if world.is_finite() {
                    world
                } else {
                    transform.translation
                };
                self.positions.push(world.to_array());
                let n = prim
                    .normals
                    .get(i)
                    .map(|n| (transform.rotation * et_to_bevy_normal(*n)).normalize_or(Vec3::Y))
                    .unwrap_or(Vec3::Y);
                self.normals.push(n.to_array());
                self.colors.push(color);
            }
            let count = prim.positions.len();
            for tri in prim.indices.as_chunks::<3>().0 {
                if tri.iter().all(|&i| (i as usize) < count) {
                    self.indices
                        .extend(tri.iter().map(|&i| base.saturating_add(i)));
                }
            }
        }
        true
    }

    /// Append an axial model-space box (Z-up `lo..hi`, sRGB colour) placed by `transform`.
    pub fn add_box(&mut self, lo: Vec3, hi: Vec3, transform: &Transform, srgb: Vec3) {
        if !lo.is_finite() || !hi.is_finite() || self.positions.len() + 24 > MAX_HLOD_PROXY_VERTICES
        {
            return;
        }
        let Ok(base) = u32::try_from(self.positions.len()) else {
            return;
        };
        // Bevy Y-up corners of the Z-up box (`(x, y, z) -> (x, z, -y)`).
        let l = Vec3::new(lo.x.min(hi.x), lo.z.min(hi.z), -lo.y.max(hi.y));
        let h = Vec3::new(lo.x.max(hi.x), lo.z.max(hi.z), -lo.y.min(hi.y));
        let faces: [([Vec3; 4], Vec3); 6] = [
            (
                [
                    Vec3::new(h.x, l.y, l.z),
                    Vec3::new(h.x, h.y, l.z),
                    Vec3::new(h.x, h.y, h.z),
                    Vec3::new(h.x, l.y, h.z),
                ],
                Vec3::X,
            ),
            (
                [
                    Vec3::new(l.x, l.y, l.z),
                    Vec3::new(l.x, l.y, h.z),
                    Vec3::new(l.x, h.y, h.z),
                    Vec3::new(l.x, h.y, l.z),
                ],
                Vec3::NEG_X,
            ),
            (
                [
                    Vec3::new(l.x, h.y, l.z),
                    Vec3::new(l.x, h.y, h.z),
                    Vec3::new(h.x, h.y, h.z),
                    Vec3::new(h.x, h.y, l.z),
                ],
                Vec3::Y,
            ),
            (
                [
                    Vec3::new(l.x, l.y, l.z),
                    Vec3::new(h.x, l.y, l.z),
                    Vec3::new(h.x, l.y, h.z),
                    Vec3::new(l.x, l.y, h.z),
                ],
                Vec3::NEG_Y,
            ),
            (
                [
                    Vec3::new(l.x, l.y, h.z),
                    Vec3::new(h.x, l.y, h.z),
                    Vec3::new(h.x, h.y, h.z),
                    Vec3::new(l.x, h.y, h.z),
                ],
                Vec3::Z,
            ),
            (
                [
                    Vec3::new(l.x, l.y, l.z),
                    Vec3::new(l.x, h.y, l.z),
                    Vec3::new(h.x, h.y, l.z),
                    Vec3::new(h.x, l.y, l.z),
                ],
                Vec3::NEG_Z,
            ),
        ];
        let lin = Color::srgb(srgb.x, srgb.y, srgb.z).to_linear();
        let color = [lin.red, lin.green, lin.blue, 1.0];
        for (k, (corners, normal)) in faces.iter().enumerate() {
            let n = (transform.rotation * *normal)
                .normalize_or(Vec3::Y)
                .to_array();
            for c in corners {
                self.positions
                    .push(transform.transform_point(*c).to_array());
                self.normals.push(n);
                self.colors.push(color);
            }
            let f = base + (k as u32) * 4;
            self.indices
                .extend_from_slice(&[f, f + 1, f + 2, f, f + 2, f + 3]);
        }
    }

    /// Append the fallback box used for a member whose model did not load.
    pub fn add_fallback_box(&mut self, transform: &Transform) {
        let e = FALLBACK_PROP_HALF_EXTENT;
        self.add_box(
            Vec3::splat(-e),
            Vec3::splat(e),
            transform,
            Vec3::new(0.50, 0.49, 0.46),
        );
    }

    /// Finish the proxy mesh (`None` when nothing was added).
    #[must_use]
    pub fn build(self) -> Option<Mesh> {
        if self.indices.is_empty() {
            return None;
        }
        let vertex_count = self.positions.len();
        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::RENDER_WORLD,
        );
        let uvs = vec![[0.0_f32, 0.0]; vertex_count];
        mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, self.positions);
        mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, self.normals);
        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
        mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, self.colors);
        mesh.insert_indices(compact_indices(vertex_count, self.indices));
        Some(mesh)
    }
}

/// One spatial-grid chunk of merged static cover [`EgwCollisionBrush`] geometry sharing a single
/// `RENDER_WORLD` mesh and draw call (#119).
#[derive(Debug)]
pub struct ChunkedCoverBrushMesh {
    /// Spatial chunk coordinates `(cx, cy)` in id Tech 3 XY space.
    pub chunk: (i32, i32),
    /// Number of solid drawable brushes merged into [`Self::mesh`].
    pub brush_count: usize,
    /// Merged `RENDER_WORLD` mesh in Bevy Y-up world space.
    pub mesh: Mesh,
}

#[derive(Default)]
struct BrushChunkAccum {
    brush_count: usize,
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    indices: Vec<u32>,
}

/// Merge solid static `brushes` into one `RENDER_WORLD` mesh per `chunk_size × chunk_size` XY
/// spatial chunk so cover brushes share one draw call per chunk instead of one entity per brush
/// (#119).
#[must_use]
pub fn build_chunked_cover_brush_meshes(
    brushes: &[EgwCollisionBrush],
    chunk_size: f32,
) -> Vec<ChunkedCoverBrushMesh> {
    build_chunked_cover_brush_meshes_filtered(brushes, chunk_size, |_| false)
}

/// Like [`build_chunked_cover_brush_meshes`], skipping any brush index for which `skip_brush`
/// returns `true` (e.g. brushes already rendered with custom stock Q3 shaders).
#[must_use]
pub fn build_chunked_cover_brush_meshes_filtered(
    brushes: &[EgwCollisionBrush],
    chunk_size: f32,
    mut skip_brush: impl FnMut(usize) -> bool,
) -> Vec<ChunkedCoverBrushMesh> {
    let valid_chunk = if chunk_size.is_finite() && chunk_size >= 64.0 {
        chunk_size
    } else {
        DEFAULT_COVER_BRUSH_CHUNK_SIZE
    };
    let mut chunks: BTreeMap<(i32, i32), BrushChunkAccum> = BTreeMap::new();

    for (brush_index, brush) in brushes.iter().enumerate() {
        if brush.contents & etgold_physics::CONTENTS_SOLID == 0 || skip_brush(brush_index) {
            continue;
        }
        let lo = Vec3::from_array(brush.mins);
        let hi = Vec3::from_array(brush.maxs);
        if !lo.is_finite() || !hi.is_finite() {
            continue;
        }
        let center = (lo + hi) * 0.5;
        let chunk_key = (
            (center.x / valid_chunk).floor() as i32,
            (center.y / valid_chunk).floor() as i32,
        );
        let accum = chunks.entry(chunk_key).or_default();
        if append_brush_geometry(brush, lo, hi, accum) {
            accum.brush_count += 1;
        }
    }

    chunks
        .into_iter()
        .filter_map(|(chunk, accum)| {
            if accum.indices.is_empty() {
                return None;
            }
            let vertex_count = accum.positions.len();
            let mut mesh = Mesh::new(
                PrimitiveTopology::TriangleList,
                RenderAssetUsages::RENDER_WORLD,
            );
            mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, accum.positions);
            mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, accum.normals);
            mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, accum.uvs);
            mesh.insert_indices(compact_indices(vertex_count, accum.indices));
            Some(ChunkedCoverBrushMesh {
                chunk,
                brush_count: accum.brush_count,
                mesh,
            })
        })
        .collect()
}

fn append_brush_geometry(
    brush: &EgwCollisionBrush,
    lo: Vec3,
    hi: Vec3,
    accum: &mut BrushChunkAccum,
) -> bool {
    let planes: Vec<(Vec3, f32, u32)> = if brush.planes.is_empty() {
        vec![
            (Vec3::X, hi.x, 0),
            (Vec3::NEG_X, -lo.x, 0),
            (Vec3::Y, hi.y, 0),
            (Vec3::NEG_Y, -lo.y, 0),
            (Vec3::Z, hi.z, 0),
            (Vec3::NEG_Z, -lo.z, 0),
        ]
    } else {
        brush
            .planes
            .iter()
            .filter_map(|p| {
                let n = Vec3::from_array(p.normal);
                let len = n.length();
                (n.is_finite() && p.dist.is_finite() && len > 0.7)
                    .then(|| (n / len, p.dist / len, p.surface_flags))
            })
            .collect()
    };
    if planes.len() < 4 || planes.len() > 64 {
        return false;
    }
    if planes
        .iter()
        .all(|&(_, _, flags)| flags & NON_DRAWING_BRUSH_FACE != 0)
    {
        return false;
    }

    let box_center = (lo + hi) * 0.5;
    let extent = (hi - lo).length().clamp(1.0, 262_144.0);
    let before_indices = accum.indices.len();

    for (i, &(n, dist, flags)) in planes.iter().enumerate() {
        if flags & NON_DRAWING_BRUSH_FACE != 0 {
            continue;
        }
        let up = if n.z.abs() > 0.9 { Vec3::X } else { Vec3::Z };
        let right = up.cross(n).normalize();
        let up = n.cross(right);
        let center = box_center - n * (n.dot(box_center) - dist);
        let mut winding = vec![
            center + (right + up) * extent,
            center + (-right + up) * extent,
            center + (-right - up) * extent,
            center + (right - up) * extent,
        ];
        for (j, &(other_n, other_d, _)) in planes.iter().enumerate() {
            if i == j || winding.is_empty() {
                continue;
            }
            winding = clip_brush_winding(&winding, other_n, other_d);
        }
        if winding.len() < 3 || brush_winding_area(&winding) < 0.01 {
            continue;
        }
        let lies_on_other_plane = planes.iter().enumerate().any(|(j, &(m, d, f))| {
            if i == j {
                return false;
            }
            if m.dot(n) > 0.999 && (j > i || f & NON_DRAWING_BRUSH_FACE != 0) {
                return false;
            }
            winding
                .iter()
                .all(|p| (m.dot(*p) - d).abs() <= BRUSH_FACE_PLANE_EPSILON)
        });
        if lies_on_other_plane {
            continue;
        }
        let Ok(base) = u32::try_from(accum.positions.len()) else {
            break;
        };
        let bevy_n = et_to_bevy_normal(n);
        let abs_n = bevy_n.abs();
        for p in &winding {
            let bp = et_to_bevy_pos(*p);
            accum.positions.push(bp.to_array());
            accum.normals.push(bevy_n.to_array());
            accum.uvs.push(if abs_n.y >= abs_n.x && abs_n.y >= abs_n.z {
                [bp.x / 128.0, bp.z / 128.0]
            } else if abs_n.x >= abs_n.z {
                [bp.z / 128.0, -bp.y / 128.0]
            } else {
                [bp.x / 128.0, -bp.y / 128.0]
            });
        }
        let a = winding[0];
        let flip = (winding[1] - a).cross(winding[2] - a).dot(n) < 0.0;
        for k in 1..(winding.len() - 1) {
            if flip {
                accum
                    .indices
                    .extend_from_slice(&[base, base + k as u32 + 1, base + k as u32]);
            } else {
                accum
                    .indices
                    .extend_from_slice(&[base, base + k as u32, base + k as u32 + 1]);
            }
        }
    }

    accum.indices.len() > before_indices
}

/// Spatial chunk key `(cx, cy)` for a static scatter prop at world XY `origin_xy` (Z-up, #139).
#[must_use]
pub fn scatter_chunk_key(origin_xy: [f32; 2]) -> (i32, i32) {
    (
        (origin_xy[0] / SCATTER_CHUNK_SIZE).floor() as i32,
        (origin_xy[1] / SCATTER_CHUNK_SIZE).floor() as i32,
    )
}

/// One finalized GPU-culled static scatter batch mesh (`RenderAssetUsages::RENDER_WORLD`, compact
/// `Indices::U16`) with its tight world-space [`bevy::camera::primitives::Aabb`] (#139).
#[derive(Debug)]
pub struct BuiltScatterChunk {
    /// Merged world-space `RENDER_WORLD` mesh.
    pub mesh: Mesh,
    /// Tight world-space AABB for Bevy frustum culling, GPU Hi-Z occlusion, and `VisibilityRange`.
    pub aabb: bevy::camera::primitives::Aabb,
    /// Number of prop instances merged into [`Self::mesh`].
    pub instance_count: usize,
}

/// Accumulates static non-interactive prop instances (sharing one archetype, LOD level, and
/// material) into `<= MAX_SCATTER_CHUNK_VERTICES` world-space `RENDER_WORLD` chunks so thousands
/// of scattered trees, rocks, and bushes render as a handful of GPU-culled, GPU-LOD-switched
/// draw calls with zero per-prop ECS entities (#139).
#[derive(Debug, Default)]
pub struct StaticScatterBatchBuilder {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    tangents: Vec<[f32; 4]>,
    colors: Vec<[f32; 4]>,
    sway_weights: Vec<f32>,
    indices: Vec<u32>,
    has_uvs: bool,
    has_tangents: bool,
    has_colors: bool,
    has_sway: bool,
    aabb_min: Vec3,
    aabb_max: Vec3,
    instance_count: usize,
    completed: Vec<BuiltScatterChunk>,
}

impl StaticScatterBatchBuilder {
    /// Append `src_mesh` placed at `transform` (Bevy Y-up). Returns `false` if `src_mesh` lacks
    /// readable triangle positions/indices or exceeds [`MAX_SCATTER_CHUNK_VERTICES`] on its own.
    pub fn push_mesh(&mut self, src_mesh: &Mesh, transform: &Transform) -> bool {
        let Some(bevy::mesh::VertexAttributeValues::Float32x3(src_pos)) =
            src_mesh.attribute(Mesh::ATTRIBUTE_POSITION)
        else {
            return false;
        };
        let vcount = src_pos.len();
        if vcount == 0 || vcount > MAX_SCATTER_CHUNK_VERTICES {
            return false;
        }
        let Some(src_indices) = src_mesh.indices() else {
            return false;
        };
        if src_indices.len() < 3 {
            return false;
        }

        if self.instance_count > 0
            && self.positions.len().saturating_add(vcount) > MAX_SCATTER_CHUNK_VERTICES
        {
            self.flush_current();
        }

        let src_normals = match src_mesh.attribute(Mesh::ATTRIBUTE_NORMAL) {
            Some(bevy::mesh::VertexAttributeValues::Float32x3(n)) if n.len() == vcount => Some(n),
            _ => None,
        };
        let src_uvs = match src_mesh.attribute(Mesh::ATTRIBUTE_UV_0) {
            Some(bevy::mesh::VertexAttributeValues::Float32x2(uv)) if uv.len() == vcount => {
                Some(uv)
            }
            _ => None,
        };
        let src_tangents = match src_mesh.attribute(Mesh::ATTRIBUTE_TANGENT) {
            Some(bevy::mesh::VertexAttributeValues::Float32x4(t)) if t.len() == vcount => Some(t),
            _ => None,
        };
        let src_colors = match src_mesh.attribute(Mesh::ATTRIBUTE_COLOR) {
            Some(bevy::mesh::VertexAttributeValues::Float32x4(c)) if c.len() == vcount => Some(c),
            _ => None,
        };
        let src_sway =
            match src_mesh.attribute(crate::render::visual_lab::ATTRIBUTE_FOLIAGE_SWAY_WEIGHT) {
                Some(bevy::mesh::VertexAttributeValues::Float32(w)) if w.len() == vcount => Some(w),
                _ => None,
            };

        // Backfill optional attributes if an earlier mesh in this chunk lacked them.
        let prev_verts = self.positions.len();
        if src_uvs.is_some() && !self.has_uvs {
            self.has_uvs = true;
            self.uvs.resize(prev_verts, [0.0, 0.0]);
        }
        if src_tangents.is_some() && !self.has_tangents {
            self.has_tangents = true;
            self.tangents.resize(prev_verts, [1.0, 0.0, 0.0, 1.0]);
        }
        if src_colors.is_some() && !self.has_colors {
            self.has_colors = true;
            self.colors.resize(prev_verts, [1.0, 1.0, 1.0, 1.0]);
        }
        if src_sway.is_some() && !self.has_sway {
            self.has_sway = true;
            self.sway_weights.resize(prev_verts, 0.0);
        }

        let Ok(base) = u32::try_from(prev_verts) else {
            return false;
        };
        let rot = transform.rotation;
        for (i, &p) in src_pos.iter().enumerate() {
            let wp = transform.transform_point(Vec3::from_array(p));
            let wp = if wp.is_finite() {
                wp
            } else {
                transform.translation
            };
            if self.positions.is_empty() && i == 0 {
                self.aabb_min = wp;
                self.aabb_max = wp;
            } else {
                self.aabb_min = self.aabb_min.min(wp);
                self.aabb_max = self.aabb_max.max(wp);
            }
            self.positions.push(wp.to_array());

            let wn = src_normals.map_or(Vec3::Y, |ns| {
                (rot * Vec3::from_array(ns[i])).normalize_or(Vec3::Y)
            });
            self.normals.push(wn.to_array());

            if self.has_uvs {
                self.uvs.push(src_uvs.map_or([0.0, 0.0], |uvs| uvs[i]));
            }
            if self.has_tangents {
                let wt = src_tangents.map_or([1.0, 0.0, 0.0, 1.0], |ts| {
                    let t = ts[i];
                    let dir = (rot * Vec3::new(t[0], t[1], t[2])).normalize_or(Vec3::X);
                    [dir.x, dir.y, dir.z, t[3]]
                });
                self.tangents.push(wt);
            }
            if self.has_colors {
                self.colors
                    .push(src_colors.map_or([1.0, 1.0, 1.0, 1.0], |cs| cs[i]));
            }
            if self.has_sway {
                self.sway_weights.push(src_sway.map_or(0.0, |ws| ws[i]));
            }
        }

        match src_indices {
            Indices::U16(idx) => {
                for &i in idx {
                    self.indices.push(base + u32::from(i));
                }
            }
            Indices::U32(idx) => {
                for &i in idx {
                    self.indices.push(base + i);
                }
            }
        }
        self.instance_count += 1;
        true
    }

    fn flush_current(&mut self) {
        if self.instance_count == 0 || self.indices.is_empty() {
            self.positions.clear();
            self.normals.clear();
            self.uvs.clear();
            self.tangents.clear();
            self.colors.clear();
            self.sway_weights.clear();
            self.indices.clear();
            self.instance_count = 0;
            return;
        }
        let vertex_count = self.positions.len();
        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::RENDER_WORLD,
        );
        mesh.insert_attribute(
            Mesh::ATTRIBUTE_POSITION,
            std::mem::take(&mut self.positions),
        );
        mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, std::mem::take(&mut self.normals));
        if self.has_uvs {
            mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, std::mem::take(&mut self.uvs));
        }
        if self.has_tangents {
            mesh.insert_attribute(Mesh::ATTRIBUTE_TANGENT, std::mem::take(&mut self.tangents));
        }
        if self.has_colors {
            mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, std::mem::take(&mut self.colors));
        }
        if self.has_sway {
            mesh.insert_attribute(
                crate::render::visual_lab::ATTRIBUTE_FOLIAGE_SWAY_WEIGHT,
                std::mem::take(&mut self.sway_weights),
            );
        }
        mesh.insert_indices(compact_indices(
            vertex_count,
            std::mem::take(&mut self.indices),
        ));
        let aabb = bevy::camera::primitives::Aabb::from_min_max(self.aabb_min, self.aabb_max);
        let count = self.instance_count;
        self.instance_count = 0;
        self.has_uvs = false;
        self.has_tangents = false;
        self.has_colors = false;
        self.has_sway = false;
        self.completed.push(BuiltScatterChunk {
            mesh,
            aabb,
            instance_count: count,
        });
    }

    /// Finish and return all built chunks.
    #[must_use]
    pub fn build(mut self) -> Vec<BuiltScatterChunk> {
        self.flush_current();
        self.completed
    }
}

fn clip_brush_winding(points: &[Vec3], normal: Vec3, dist: f32) -> Vec<Vec3> {
    const EPS: f32 = 1e-3;
    let mut out = Vec::with_capacity(points.len() + 1);
    let len = points.len();
    for i in 0..len {
        let a = points[i];
        let b = points[(i + 1) % len];
        let da = normal.dot(a) - dist;
        let db = normal.dot(b) - dist;
        if da <= EPS {
            out.push(a);
        }
        if (da > EPS && db < -EPS) || (da < -EPS && db > EPS) {
            let t = da / (da - db);
            out.push(a.lerp(b, t));
        }
    }
    out
}

fn brush_winding_area(points: &[Vec3]) -> f32 {
    if points.len() < 3 {
        return 0.0;
    }
    let a = points[0];
    let mut sum = Vec3::ZERO;
    for i in 1..(points.len() - 1) {
        sum += (points[i] - a).cross(points[i + 1] - a);
    }
    0.5 * sum.length()
}

#[cfg(test)]
mod tests {
    use etgold_models::GlbMaterial;

    use super::*;

    fn prim(
        node: Option<&str>,
        mesh: Option<&str>,
        z0: f32,
        material: Option<usize>,
    ) -> GlbPrimitive {
        GlbPrimitive {
            node_name: node.map(str::to_owned),
            mesh_name: mesh.map(str::to_owned),
            material,
            positions: vec![
                Vec3::new(-10.0, -10.0, z0),
                Vec3::new(10.0, -10.0, z0),
                Vec3::new(0.0, 10.0, z0 + 40.0),
            ],
            normals: vec![Vec3::Z; 3],
            uvs: vec![Vec2::ZERO; 3],
            colors: None,
            indices: vec![0, 1, 2],
        }
    }

    fn scene() -> GlbScene {
        GlbScene {
            primitives: vec![
                prim(Some("trunk"), None, 0.0, Some(0)),
                prim(Some("COL_trunk"), None, -500.0, Some(1)),
                prim(Some("col_canopy"), Some("canopy_hull"), 900.0, None),
                // Only node names mark collision (as in `etgold-modkit`).
                prim(Some("canopy"), Some("col_mesh_name_ignored"), 40.0, Some(1)),
            ],
            materials: vec![
                GlbMaterial {
                    base_color_factor: [0.4, 0.3, 0.2, 1.0],
                    ..GlbMaterial::default()
                },
                GlbMaterial {
                    base_color_factor: [0.1, 0.6, 0.1, 1.0],
                    ..GlbMaterial::default()
                },
            ],
            ..GlbScene::default()
        }
    }

    #[test]
    fn collision_only_nodes_are_stripped_before_bounds_and_drawing() {
        let mut s = scene();
        assert_eq!(strip_collision_only_primitives(&mut s), 2);
        let names: Vec<_> = s.primitives.iter().map(|p| p.node_name.clone()).collect();
        assert_eq!(
            names,
            vec![Some("trunk".to_owned()), Some("canopy".to_owned())]
        );
        let info = EgwPropModelInfo::from_scene(&s).expect("info");
        // Bounds come from the drawable trunk + canopy only (collision nodes at -500 / 900).
        assert_eq!(info.bounds_min.z, 0.0);
        assert_eq!(info.bounds_max.z, 80.0);
        // Equal-area trunk + canopy average their colours.
        assert!((info.average_srgb - Vec3::new(0.25, 0.45, 0.15)).length() < 1e-4);
        assert!((info.radius() - Vec3::new(10.0, 10.0, 80.0).length()).abs() < 1e-3);
    }

    #[test]
    fn impostor_quad_is_sized_and_anchored_from_model_bounds() {
        let info = EgwPropModelInfo {
            bounds_min: Vec3::new(-150.0, -100.0, -8.0),
            bounds_max: Vec3::new(250.0, 100.0, 592.0),
            average_srgb: Vec3::new(0.2, 0.4, 0.1),
        };
        let (mesh, offset) = build_prop_impostor(Some(&info));
        let Some(bevy::mesh::VertexAttributeValues::Float32x3(pos)) =
            mesh.attribute(Mesh::ATTRIBUTE_POSITION)
        else {
            panic!("positions");
        };
        // 400 wide (widest horizontal extent), 600 tall, bottom at the model base.
        assert_eq!(pos[1][0] - pos[0][0], 400.0);
        assert_eq!(pos[2][1], 600.0);
        assert_eq!(offset, et_to_bevy_pos(Vec3::new(50.0, 0.0, -8.0)));
        let mat = prop_impostor_material(Some(&info));
        assert_eq!(mat.base_color, Color::srgb(0.2, 0.4, 0.1));
        // Unknown models still get a sane default quad.
        let (fallback, _) = build_prop_impostor(None);
        assert_eq!(fallback.count_vertices(), 4);
    }

    #[test]
    fn hlod_proxy_merges_members_in_world_space_with_vertex_colours() {
        let mut s = scene();
        strip_collision_only_primitives(&mut s);
        let mut builder = HlodProxyBuilder::default();
        let far = Transform::from_translation(et_to_bevy_pos(Vec3::new(9000.0, -4000.0, 64.0)));
        assert!(builder.add_scene(&s, &far));
        builder.add_fallback_box(&Transform::from_translation(Vec3::new(100.0, 0.0, 0.0)));
        assert_eq!(builder.vertex_count(), 6 + 24);
        let mesh = builder.build().expect("proxy mesh");
        let Some(bevy::mesh::VertexAttributeValues::Float32x3(pos)) =
            mesh.attribute(Mesh::ATTRIBUTE_POSITION)
        else {
            panic!("positions");
        };
        assert!(
            (Vec3::from_array(pos[0]) - et_to_bevy_pos(Vec3::new(8990.0, -4010.0, 64.0))).length()
                < 1e-2
        );
        assert!(mesh.attribute(Mesh::ATTRIBUTE_COLOR).is_some());
        assert_eq!(mesh.asset_usage, RenderAssetUsages::RENDER_WORLD);
        // Box faces wind outward and use compact U16 indices when < 65_535 vertices.
        let Some(Indices::U16(idx)) = mesh.indices() else {
            panic!("compact U16 indices");
        };
        let box_center = Vec3::new(100.0, 0.0, 0.0);
        for tri in idx[6..].as_chunks::<3>().0 {
            let [a, b, c] = [tri[0], tri[1], tri[2]].map(|i| Vec3::from_array(pos[i as usize]));
            let normal = (b - a).cross(c - a);
            assert!(normal.dot((a + b + c) / 3.0 - box_center) > 0.0);
        }
        assert!(HlodProxyBuilder::default().build().is_none());
    }

    #[test]
    fn chunked_cover_brush_batching_merges_tile_brushes_into_single_render_world_mesh() {
        let make_box = |x: f32, y: f32| EgwCollisionBrush {
            mins: [x, y, 0.0],
            maxs: [x + 64.0, y + 64.0, 64.0],
            contents: etgold_physics::CONTENTS_SOLID,
            planes: Vec::new(),
        };
        // 5 cover brushes inside chunk (0, 0) plus 1 brush in chunk (1, 0).
        let brushes = vec![
            make_box(64.0, 64.0),
            make_box(256.0, 128.0),
            make_box(512.0, 512.0),
            make_box(768.0, 256.0),
            make_box(1024.0, 1024.0),
            make_box(2400.0, 128.0),
        ];

        let chunks = build_chunked_cover_brush_meshes(&brushes, 2048.0);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].chunk, (0, 0));
        assert_eq!(chunks[0].brush_count, 5);
        assert_eq!(chunks[0].mesh.asset_usage, RenderAssetUsages::RENDER_WORLD);
        assert!(matches!(chunks[0].mesh.indices(), Some(Indices::U16(_))));
        assert_eq!(chunks[1].chunk, (1, 0));
        assert_eq!(chunks[1].brush_count, 1);
    }

    #[test]
    fn shadow_caster_policy_disables_hlod_impostor_far_lods_and_small_props() {
        assert!(prop_should_cast_shadow(0, false, false, 128.0));
        assert!(prop_should_cast_shadow(1, false, false, 64.0));
        assert!(!prop_should_cast_shadow(2, false, false, 256.0));
        assert!(!prop_should_cast_shadow(0, true, false, 512.0));
        assert!(!prop_should_cast_shadow(0, false, true, 512.0));
        assert!(!prop_should_cast_shadow(0, false, false, 24.0));
    }

    #[test]
    fn static_scatter_batch_builder_merges_instances_into_u16_render_world_chunk() {
        let mut src = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::RENDER_WORLD,
        );
        src.insert_attribute(
            Mesh::ATTRIBUTE_POSITION,
            vec![[0.0, 0.0, 0.0], [32.0, 0.0, 0.0], [16.0, 64.0, 0.0]],
        );
        src.insert_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0, 0.0, 1.0]; 3]);
        src.insert_attribute(
            Mesh::ATTRIBUTE_UV_0,
            vec![[0.0, 0.0], [1.0, 0.0], [0.5, 1.0]],
        );
        src.insert_indices(Indices::U16(vec![0, 1, 2]));

        let mut builder = StaticScatterBatchBuilder::default();
        for i in 0..6 {
            let tf = Transform::from_translation(Vec3::new((i as f32) * 128.0, 0.0, 0.0))
                .with_rotation(Quat::from_rotation_y((i as f32) * 0.5));
            assert!(builder.push_mesh(&src, &tf));
        }
        let chunks = builder.build();
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].instance_count, 6);
        assert_eq!(chunks[0].mesh.count_vertices(), 18);
        assert_eq!(chunks[0].mesh.asset_usage, RenderAssetUsages::RENDER_WORLD);
        assert!(matches!(chunks[0].mesh.indices(), Some(Indices::U16(_))));
        assert!(chunks[0].aabb.max().x >= 600.0);
        assert!(chunks[0].aabb.max().y >= 63.0);
    }
}
