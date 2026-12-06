use bevy::asset::RenderAssetUsages;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;

use crate::render::models::build_compact_indices;

/// Spatial chunk width (Quake units) for merging static scattered props (trees, rocks, bushes)
/// into GPU-culled, `VisibilityRange`-switched chunk batches.
///
/// Sized at 4096 units (~128 m, matching `IMPOSTOR_CHUNK_SIZE`) so LOD0 <-> LOD1 transitions stay
/// tightly local around the camera instead of flipping huge forest blocks while still merging
/// dozens of same-archetype props per chunk draw call (`StaticScatterBatchBuilder` also splits
/// automatically at `MAX_SCATTER_CHUNK_VERTICES`).
pub const SCATTER_CHUNK_SIZE: f32 = 4_096.0;

/// Minimum qualifying scatter instances sharing an archetype and spatial chunk required to merge
/// into a GPU-culled scatter batch instead of individual flat prop entities.
pub const SCATTER_BATCH_MIN_INSTANCES: usize = 2;

/// Maximum vertices per merged scatter chunk (keeps every chunk on compact 16-bit `Indices::U16`,
/// halving index buffer VRAM and bandwidth).
pub const MAX_SCATTER_CHUNK_VERTICES: usize = 65_530;

/// Spatial chunk key `(cx, cy)` for a static scatter prop at world XY `origin_xy` (Z-up).
#[must_use]
pub fn scatter_chunk_key(origin_xy: [f32; 2]) -> (i32, i32) {
    (
        (origin_xy[0] / SCATTER_CHUNK_SIZE).floor() as i32,
        (origin_xy[1] / SCATTER_CHUNK_SIZE).floor() as i32,
    )
}

/// One finalized GPU-culled static scatter batch mesh (`RenderAssetUsages::RENDER_WORLD`, compact
/// `Indices::U16`) with its tight world-space [`bevy::camera::primitives::Aabb`].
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
/// draw calls with zero per-prop ECS entities.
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
        mesh.insert_indices(build_compact_indices(
            std::mem::take(&mut self.indices),
            vertex_count,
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
