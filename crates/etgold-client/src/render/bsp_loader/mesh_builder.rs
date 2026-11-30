//! BSP worldspawn & inline submodel mesh batching, curvature-adaptive Bezier patch
//! tessellation, foliage expansion, shadow-caster geometry, and inline brush placement helpers.

use std::collections::BTreeSet;

use bevy::asset::RenderAssetUsages;
use bevy::camera::primitives::Aabb;
use bevy::camera::visibility::NoAutoAabb;
use bevy::light::NotShadowCaster;
use bevy::mesh::{Indices, PrimitiveTopology, VertexAttributeValues};
use bevy::pbr::Lightmap;
use bevy::prelude::*;
use etgold_bsp::{BspFace, BspMap, DEFAULT_PATCH_SUBDIVISIONS, FaceType};
use etgold_physics::contents::{SURF_NODRAW, SURF_SKY};
use etgold_shader::eval::{
    AUTOSPRITE_QUAD_UVS, deform_hides_surface, has_animated_deform, has_autosprite,
};
use etgold_shader::{DeformVertexes, MapSource, ShaderDef, TcGen};

use super::pvs::all_scene_layers;
use super::{SubmodelMeshPart, SunShadowCasterBatch, sun_shadow_caster_layers};
use crate::render::coords::{
    bevy_to_et_pos, et_angles_to_bevy_quat, et_to_bevy_normal, et_to_bevy_pos, et_to_bevy_tangent,
};
use crate::render::lighting::{LightmapTile, MapEntity, MapLightmaps};
use crate::render::material::{VertexColorEncoding, shader_uses_lightmap};

/// Maximum vertices emitted per foliage batch to bound untrusted BSP foliage expansion.
const MAX_FOLIAGE_BATCH_VERTICES: usize = 262_144;

/// Undeformed Z-up source geometry captured for CPU `deformVertexes` evaluation.
#[derive(Debug, Clone, Default)]
pub(super) struct DeformCapture {
    pub(super) et_positions: Vec<glam::Vec3>,
    pub(super) et_normals: Vec<glam::Vec3>,
    pub(super) uvs: Vec<glam::Vec2>,
    pub(super) quads: Vec<u32>,
    pub(super) autosprite: bool,
}

/// Intermediate CPU vertex/index accumulator for a single `(cluster, shader, lightmap)` mesh batch.
#[derive(Default)]
pub(super) struct MeshBatchBuilder {
    pub(super) positions: Vec<[f32; 3]>,
    pub(super) normals: Vec<[f32; 3]>,
    pub(super) uv0s: Vec<[f32; 2]>,
    pub(super) uv1s: Vec<[f32; 2]>,
    pub(super) colors: Vec<[f32; 4]>,
    /// Per-vertex tangents: explicit analytic patch tangents (`w = ±1`), `[0; 4]` elsewhere.
    pub(super) tangents: Vec<[f32; 4]>,
    /// Number of vertices carrying explicit patch tangents.
    pub(super) explicit_tangents: usize,
    pub(super) indices: Vec<u32>,
    pub(super) clusters: BTreeSet<i32>,
    /// Shader-driven vertex colour encoding shared by every face in the batch.
    pub(super) color_encoding: VertexColorEncoding,
    /// Source geometry for deformed shaders (`None` for static batches).
    pub(super) deform: Option<DeformCapture>,
    /// `r_drawfoliage` height scale applied to foliage models (`None` = `1.0`).
    pub(super) foliage_height_scale: Option<f32>,
    /// Number of foliage instances expanded into this batch.
    pub(super) foliage_instances: usize,
    /// Visual-only Bezier patch subdivision level (`#199`, defaults to `DEFAULT_PATCH_SUBDIVISIONS`).
    pub(super) patch_subdivisions: usize,
    /// Atlas placement applied to `UV_1` of the faces appended next (`None` = keep as is).
    pub(super) uv1_tile: Option<LightmapTile>,
    /// Keep `UV_1` (lightmapped, `tcGen lightmap` / `distanceCull` shaders or foliage radix).
    pub(super) keep_uv1: bool,
    /// Emit `TANGENT` (only when normal / height maps can be bound, i.e. procedural PBR maps).
    pub(super) want_tangents: bool,
    /// Number of appended non-foliage faces (foliage-only batches cast no shadows).
    pub(super) solid_faces: usize,
    /// `deformVertexes text0..7`: ET draws nothing (empty `refdef.text`), so faces are skipped.
    pub(super) deform_hidden: bool,
}

/// ET `RB_SurfaceFoliage` "radix" distance multiplier thinning out every other instance
/// (`z *= 1.25` for odd instances, again for `o & 2`). Stored in `UV_1.x` of foliage vertices
/// (foliage is vertex-lit, so the lightmap channel is free) for the `distanceCull` fade.
#[must_use]
pub fn foliage_radix(instance: usize) -> f32 {
    if instance & 1 == 0 {
        1.0
    } else if instance & 2 == 0 {
        1.25
    } else {
        1.5625
    }
}

/// Returns `true` when `q3_enhanced.wgsl` reads `UV_1` for `shader` without a bound lightmap:
/// `tcGen lightmap` texture stages and the `distanceCull` radix.
pub(super) fn shader_reads_lightmap_uv(shader: &ShaderDef) -> bool {
    shader.distance_cull.is_some() || shader_has_lightmap_tcgen_texture(shader)
}

/// Returns `true` when a texture stage samples with lightmap coordinates (`tcGen lightmap` on a
/// non-`$lightmap` image). Such batches keep their per-lightmap `UV_1` and use
/// [`Lightmap::uv_rect`] instead of atlas-remapped coordinates.
pub(super) fn shader_has_lightmap_tcgen_texture(shader: &ShaderDef) -> bool {
    shader
        .stages
        .iter()
        .any(|st| st.tc_gen == TcGen::Lightmap && !matches!(st.map, Some(MapSource::Lightmap)))
}

/// Lightmap binding of a world / inline batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum BatchLightmap {
    /// No lightmap.
    None,
    /// Shared atlas page with `UV_1` remapped into page space.
    Page(usize),
    /// Single BSP lightmap addressed through [`Lightmap::uv_rect`] (`tcGen lightmap` shaders).
    Single(i32),
}

impl BatchLightmap {
    pub(super) fn has_lightmap(self) -> bool {
        self != Self::None
    }

    /// `(page image, Lightmap::uv_rect)` of this binding.
    pub(super) fn resolve(self, lightmaps: &MapLightmaps) -> Option<(Handle<Image>, Rect)> {
        let full = Rect::new(0.0, 0.0, 1.0, 1.0);
        match self {
            Self::None => None,
            Self::Page(page) => lightmaps.pages.get(page).map(|h| (h.clone(), full)),
            Self::Single(num) => {
                let tile = lightmaps.tile(num)?;
                lightmaps
                    .pages
                    .get(tile.page)
                    .map(|h| (h.clone(), tile.uv_rect))
            }
        }
    }

    pub(super) fn label(self) -> String {
        match self {
            Self::None => "-1".to_owned(),
            Self::Page(page) => format!("p{page}"),
            Self::Single(num) => num.to_string(),
        }
    }
}

#[inline]
fn sanitize_uv(uv: glam::Vec2) -> glam::Vec2 {
    glam::Vec2::new(
        if uv.x.is_finite() { uv.x } else { 0.0 },
        if uv.y.is_finite() { uv.y } else { 0.0 },
    )
}

#[inline]
fn sanitize_normal_bevy(n: Vec3) -> [f32; 3] {
    if n.is_finite() && n.length_squared() > 1e-6 {
        n.to_array()
    } else {
        [0.0, 1.0, 0.0]
    }
}

#[inline]
fn sanitize_normal_et(n: glam::Vec3) -> glam::Vec3 {
    if n.is_finite() && n.length_squared() > 1e-6 {
        n
    } else {
        glam::Vec3::Z
    }
}

#[inline]
fn sanitize_tangent_bevy(t: [f32; 4]) -> [f32; 4] {
    let w = if t[3].is_finite() { t[3] } else { 1.0 };
    if t[0].is_finite() && t[1].is_finite() && t[2].is_finite() {
        [t[0], t[1], t[2], w]
    } else {
        [1.0, 0.0, 0.0, w]
    }
}

impl MeshBatchBuilder {
    /// Creates a batch for faces using `shader` with/without an attached lightmap.
    pub(super) fn for_shader(shader: &ShaderDef, has_lightmap: bool, overbright: f32) -> Self {
        let autosprite = has_autosprite(&shader.deform_vertexes);
        let deformed = autosprite || has_animated_deform(&shader.deform_vertexes);
        Self {
            deform_hidden: deform_hides_surface(&shader.deform_vertexes),
            keep_uv1: has_lightmap || shader_reads_lightmap_uv(shader),
            color_encoding: VertexColorEncoding::for_shader(shader, has_lightmap, overbright),
            deform: deformed.then(|| DeformCapture {
                autosprite: shader
                    .deform_vertexes
                    .iter()
                    .any(|d| matches!(d, DeformVertexes::AutoSprite)),
                ..DeformCapture::default()
            }),
            ..Self::default()
        }
    }

    /// Lightmap coordinate of a face vertex in batch (atlas page) space.
    pub(super) fn lightmap_uv(&self, uv1: glam::Vec2) -> [f32; 2] {
        let clean = sanitize_uv(uv1);
        let mapped = self.uv1_tile.map_or(clean, |tile| {
            let m = tile.remap(Vec2::new(clean.x, clean.y));
            sanitize_uv(glam::Vec2::new(m.x, m.y))
        });
        mapped.to_array()
    }

    pub(super) fn capture_deform_vertex(
        &mut self,
        position: glam::Vec3,
        normal: glam::Vec3,
        uv: glam::Vec2,
    ) {
        if let Some(capture) = self.deform.as_mut() {
            capture.et_positions.push(position);
            capture.et_normals.push(normal);
            capture.uvs.push(uv);
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.indices.is_empty() || self.positions.is_empty()
    }

    pub(super) fn append_face(&mut self, bsp: &BspMap, face_idx: usize, face: &BspFace) {
        if self.deform_hidden {
            return;
        }
        if face.face_type != FaceType::Foliage {
            self.solid_faces += 1;
        }
        match face.face_type {
            FaceType::Planar | FaceType::Mesh => {
                self.append_indexed_face(bsp, face);
            }
            FaceType::Foliage => {
                self.append_foliage_face(bsp, face);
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
        let Some(first_finite) = verts
            .iter()
            .find(|v| v.position.is_finite())
            .map(|v| v.position)
        else {
            return;
        };
        let Ok(base_vertex) = u32::try_from(self.positions.len()) else {
            return;
        };
        let Ok(vert_count) = u32::try_from(verts.len()) else {
            return;
        };
        if base_vertex.checked_add(vert_count).is_none() {
            return;
        }

        for v in verts {
            let et_pos = if v.position.is_finite() {
                v.position
            } else {
                first_finite
            };
            let et_norm = sanitize_normal_et(v.normal);
            let uv0 = sanitize_uv(v.uv0);
            let p = et_to_bevy_pos(et_pos);
            let n = et_to_bevy_normal(et_norm);
            self.positions.push(p.to_array());
            self.normals.push(sanitize_normal_bevy(n));
            self.uv0s.push(uv0.to_array());
            self.uv1s.push(self.lightmap_uv(v.uv1));
            self.tangents.push([0.0; 4]);
            // Vertex colours are encoded per shader (issue #39): neutral white for
            // `rgbGen identity` surfaces, calibrated baked light for vertex-lit surfaces, and raw
            // vertex alpha for `alphaGen vertex` terrain blends. `q3_enhanced.wgsl` consumes
            // them instead of StandardMaterial's unconditional albedo multiply.
            self.colors.push(self.color_encoding.encode(v.color));
            self.capture_deform_vertex(et_pos, et_norm, uv0);
        }

        // Autosprite faces are runs of 4-vertex quads (ET `AutospriteDeform` /
        // `Autosprite2Deform` walk every 4 vertices). `autosprite` quads are rebuilt as
        // camera-facing stamps (`RB_AddQuadStamp`): standard square UVs and a fixed CCW
        // triangulation per quad; `autosprite2` keeps the face's own triangles.
        if let Some(capture) = self.deform.as_mut()
            && !verts.is_empty()
            && verts.len() % 4 == 0
            && (capture.autosprite || face_indices.len() == verts.len() / 4 * 6)
        {
            let quad_count = (verts.len() / 4) as u32;
            for q in 0..quad_count {
                let q_base = (q * 4) as usize;
                if !verts[q_base..q_base + 4]
                    .iter()
                    .all(|v| v.position.is_finite())
                {
                    continue;
                }
                let Some(first) = base_vertex.checked_add(q * 4) else {
                    break;
                };
                capture.quads.push(first);
                if capture.autosprite {
                    for (offset, uv) in AUTOSPRITE_QUAD_UVS.iter().enumerate() {
                        if let Some(slot) = self.uv0s.get_mut(first as usize + offset) {
                            *slot = uv.to_array();
                        }
                    }
                    for i in [0_u32, 3, 1, 1, 3, 2] {
                        if let Some(idx) = first.checked_add(i) {
                            self.indices.push(idx);
                        }
                    }
                }
            }
            if capture.autosprite {
                return;
            }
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
            if !p0.is_finite() || !p1.is_finite() || !p2.is_finite() {
                continue;
            }
            let (Some(v0), Some(v1), Some(v2)) = (
                base_vertex.checked_add(i0 as u32),
                base_vertex.checked_add(i1 as u32),
                base_vertex.checked_add(i2 as u32),
            ) else {
                continue;
            };
            let avg_n = verts[i0].normal + verts[i1].normal + verts[i2].normal;
            let geom_n = (p1 - p0).cross(p2 - p0);

            // Real Q3/W:ET IBSP faces are wound CW relative to `normal`; flip to CCW for Bevy.
            if avg_n.is_finite() && avg_n.length_squared() > 1e-8 && geom_n.dot(avg_n) < 0.0 {
                self.indices.push(v0);
                self.indices.push(v2);
                self.indices.push(v1);
            } else {
                self.indices.push(v0);
                self.indices.push(v1);
                self.indices.push(v2);
            }
        }
    }

    /// ET `ParseFoliage`: a foliage surface stores its model vertices in `patchHeight` and its
    /// instance origins / colours as `patchWidth` extra draw verts. Every instance is expanded
    /// (model translated to the origin, height scaled by `r_drawfoliage`, per-instance colour).
    fn append_foliage_face(&mut self, bsp: &BspMap, face: &BspFace) {
        let (Some(verts), Some(indices)) = (bsp.face_vertices(face), bsp.face_indices(face)) else {
            return;
        };
        let num_verts = usize::try_from(face.patch_height).unwrap_or(0);
        let num_instances = usize::try_from(face.patch_width).unwrap_or(0);
        self.append_foliage(verts, indices, num_verts, num_instances);
    }

    pub(super) fn append_foliage(
        &mut self,
        verts: &[etgold_bsp::BspDrawVert],
        indices: &[i32],
        num_verts: usize,
        num_instances: usize,
    ) {
        if num_verts == 0 || verts.len() < num_verts || indices.len() < 3 {
            return;
        }
        let (model, rest) = verts.split_at(num_verts);
        let Some(first_finite_model) = model
            .iter()
            .find(|v| v.position.is_finite())
            .map(|v| v.position)
        else {
            return;
        };
        let Ok(num_verts_u32) = u32::try_from(num_verts) else {
            return;
        };
        let instances = &rest[..num_instances.min(rest.len())];
        let scale = self
            .foliage_height_scale
            .filter(|s| s.is_finite())
            .unwrap_or(1.0);
        let scaled = |p: glam::Vec3| glam::Vec3::new(p.x, p.y, p.z * scale);

        // Triangles of the model, wound CCW for Bevy (same rule as `append_indexed_face`).
        let mut tris: Vec<[u32; 3]> = Vec::with_capacity(indices.len() / 3);
        for tri in indices.as_chunks::<3>().0 {
            let (Ok(i0), Ok(i1), Ok(i2)) = (
                usize::try_from(tri[0]),
                usize::try_from(tri[1]),
                usize::try_from(tri[2]),
            ) else {
                continue;
            };
            if i0 >= num_verts || i1 >= num_verts || i2 >= num_verts {
                continue;
            }
            let (p0, p1, p2) = (model[i0].position, model[i1].position, model[i2].position);
            if !p0.is_finite() || !p1.is_finite() || !p2.is_finite() {
                continue;
            }
            let avg_n = model[i0].normal + model[i1].normal + model[i2].normal;
            let geom_n = (p1 - p0).cross(p2 - p0);
            if avg_n.is_finite() && avg_n.length_squared() > 1e-8 && geom_n.dot(avg_n) < 0.0 {
                tris.push([i0 as u32, i2 as u32, i1 as u32]);
            } else {
                tris.push([i0 as u32, i1 as u32, i2 as u32]);
            }
        }
        if tris.is_empty() {
            return;
        }
        // The `distanceCull` radix thinning factor rides in `UV_1.x`.
        self.keep_uv1 = true;

        for (i, instance) in instances.iter().enumerate() {
            if !instance.position.is_finite() {
                continue;
            }
            if self.positions.len().saturating_add(num_verts) > MAX_FOLIAGE_BATCH_VERTICES {
                tracing::warn!(
                    existing = self.positions.len(),
                    num_verts,
                    cap = MAX_FOLIAGE_BATCH_VERTICES,
                    "foliage batch vertex cap reached; truncating remaining instances"
                );
                break;
            }
            let Ok(base_vertex) = u32::try_from(self.positions.len()) else {
                break;
            };
            if base_vertex.checked_add(num_verts_u32).is_none() {
                break;
            }
            let color = self.color_encoding.encode(instance.color);
            let radix = foliage_radix(i);
            for v in model {
                let base_p = if v.position.is_finite() {
                    v.position
                } else {
                    first_finite_model
                };
                let p = scaled(base_p) + instance.position;
                let et_norm = sanitize_normal_et(v.normal);
                let uv0 = sanitize_uv(v.uv0);
                let n = et_to_bevy_normal(et_norm);
                self.positions.push(et_to_bevy_pos(p).to_array());
                self.normals.push(sanitize_normal_bevy(n));
                self.uv0s.push(uv0.to_array());
                self.uv1s.push([radix, 0.0]);
                self.tangents.push([0.0; 4]);
                self.colors.push(color);
                self.capture_deform_vertex(p, et_norm, uv0);
            }
            for tri in &tris {
                if let (Some(a), Some(b), Some(c)) = (
                    base_vertex.checked_add(tri[0]),
                    base_vertex.checked_add(tri[1]),
                    base_vertex.checked_add(tri[2]),
                ) {
                    self.indices.extend_from_slice(&[a, b, c]);
                }
            }
            self.foliage_instances += 1;
        }
    }

    fn append_patch_face(&mut self, bsp: &BspMap, face_idx: usize) {
        let subdiv = if self.patch_subdivisions > 0 {
            self.patch_subdivisions
        } else {
            DEFAULT_PATCH_SUBDIVISIONS
        };
        // Flat / extruded sub-patch directions collapse to one subdivision without changing
        // the rasterised surface; curved directions keep `subdiv`.
        let Ok(patch) = bsp.tessellate_face_adaptive(face_idx, subdiv) else {
            return;
        };
        if patch.vertices.is_empty() || patch.indices.is_empty() {
            return;
        }
        let Some(first_finite) = patch
            .vertices
            .iter()
            .find(|v| v.position.is_finite())
            .map(|v| v.position)
        else {
            return;
        };
        let Ok(base_vertex) = u32::try_from(self.positions.len()) else {
            return;
        };
        let Ok(vert_count) = u32::try_from(patch.vertices.len()) else {
            return;
        };
        if base_vertex.checked_add(vert_count).is_none() {
            return;
        }

        self.explicit_tangents += patch.vertices.len();

        for v in &patch.vertices {
            let et_pos = if v.position.is_finite() {
                v.position
            } else {
                first_finite
            };
            let et_norm = sanitize_normal_et(v.normal);
            let uv0 = sanitize_uv(v.uv0);
            let p = et_to_bevy_pos(et_pos);
            let n = et_to_bevy_normal(et_norm);
            self.positions.push(p.to_array());
            self.normals.push(sanitize_normal_bevy(n));
            self.uv0s.push(uv0.to_array());
            self.uv1s.push(self.lightmap_uv(v.uv1));
            self.colors.push(self.color_encoding.encode(v.color));
            self.capture_deform_vertex(et_pos, et_norm, uv0);
            self.tangents
                .push(sanitize_tangent_bevy(et_to_bevy_tangent(v.tangent)));
        }

        for tri in patch.indices.as_chunks::<3>().0 {
            if tri[0] >= vert_count || tri[1] >= vert_count || tri[2] >= vert_count {
                continue;
            }
            if !patch.vertices[tri[0] as usize].position.is_finite()
                || !patch.vertices[tri[1] as usize].position.is_finite()
                || !patch.vertices[tri[2] as usize].position.is_finite()
            {
                continue;
            }
            if let (Some(a), Some(b), Some(c)) = (
                base_vertex.checked_add(tri[0]),
                base_vertex.checked_add(tri[1]),
                base_vertex.checked_add(tri[2]),
            ) {
                self.indices.push(a);
                self.indices.push(b);
                self.indices.push(c);
            }
        }
    }

    /// Conservative mesh-space bounds of the batch for CPU `deformVertexes`: the rest
    /// geometry padded by the largest displacement any deform can apply (wave / move / bulge
    /// amplitude, autosprite stamp radius), so the batch can be frustum culled instead of
    /// carrying `NoFrustumCulling`. `None` when the batch has no deforms.
    pub(super) fn deform_aabb(&self, deforms: &[DeformVertexes]) -> Option<Aabb> {
        let capture = self.deform.as_ref()?;
        let mut iter = self
            .positions
            .iter()
            .map(|&p| Vec3::from_array(p))
            .filter(|p| p.is_finite());
        let first = iter.next()?;
        let (mut min, mut max) = (first, first);
        for p in iter {
            min = min.min(p);
            max = max.max(p);
        }
        let pad = deform_padding(deforms, capture);
        Some(Aabb::from_min_max(min - pad, max + pad))
    }

    pub(super) fn build_mesh(self) -> Mesh {
        let vertex_count = self.positions.len();
        // Only analytic patch tangents are reused; planar / mesh / foliage faces (and mixed
        // batches) get MikkTSpace, then patch vertices get their analytic tangents back.
        let all_explicit = self.explicit_tangents == vertex_count && vertex_count > 0;
        let any_explicit = self.explicit_tangents > 0 && self.tangents.len() == vertex_count;
        // Always upload `ATTRIBUTE_COLOR` (even when neutral white) so every world/inline batch
        // and `.md3` model shares the `VERTEX_COLORS` shader layout instead of compiling duplicate
        // `q3_enhanced.wgsl` permutations with and without `VERTEX_COLORS`.
        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::default(),
        )
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, self.positions)
        .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, self.normals)
        .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, self.uv0s)
        .with_inserted_attribute(Mesh::ATTRIBUTE_COLOR, self.colors);
        if self.keep_uv1 {
            mesh.insert_attribute(Mesh::ATTRIBUTE_UV_1, self.uv1s);
        }
        mesh.insert_indices(compact_indices(self.indices, vertex_count));

        if self.want_tangents {
            if all_explicit {
                mesh.insert_attribute(Mesh::ATTRIBUTE_TANGENT, self.tangents);
            } else {
                // Generate MikkTSpace tangents for procedural/drop-in normal mapping; tolerate
                // degenerate triangles without panicking.
                let _ = mesh.generate_tangents();
                if any_explicit
                    && let Some(VertexAttributeValues::Float32x4(generated)) =
                        mesh.attribute_mut(Mesh::ATTRIBUTE_TANGENT)
                    && generated.len() == self.tangents.len()
                {
                    for (dst, src) in generated.iter_mut().zip(&self.tangents) {
                        if src[3] != 0.0 {
                            *dst = *src;
                        }
                    }
                }
            }
        }

        mesh
    }
}

/// Emits `Indices::U16` when every index fits (`vertex_count <= 65536`), halving the index
/// buffer of ~99% of world batches; `Indices::U32` otherwise.
pub(super) fn compact_indices(indices: Vec<u32>, vertex_count: usize) -> Indices {
    if vertex_count <= usize::from(u16::MAX) + 1 {
        Indices::U16(indices.into_iter().map(|i| i as u16).collect())
    } else {
        Indices::U32(indices)
    }
}

/// Depth-only geometry of one [`SunShadowCasterBatch`]: positions and triangles of every
/// merged world batch of a `(cell, cull mode, unclustered)` group, plus their PVS clusters.
#[derive(Default)]
pub(super) struct ShadowCasterBuilder {
    pub(super) positions: Vec<[f32; 3]>,
    pub(super) indices: Vec<u32>,
    pub(super) clusters: BTreeSet<i32>,
    pub(super) shaders: BTreeSet<String>,
}

impl ShadowCasterBuilder {
    /// Appends a static world batch's geometry (its indices rebased past the merged vertices).
    pub(super) fn append_batch(&mut self, batch: &MeshBatchBuilder) {
        let Ok(base) = u32::try_from(self.positions.len()) else {
            return;
        };
        let Ok(added) = u32::try_from(batch.positions.len()) else {
            return;
        };
        if base.checked_add(added).is_none() {
            tracing::warn!(
                existing = self.positions.len(),
                added = batch.positions.len(),
                "shadow caster batch vertex count would overflow u32; skipping batch"
            );
            return;
        }
        self.positions.extend_from_slice(&batch.positions);
        for tri in batch.indices.as_chunks::<3>().0 {
            if let (Some(a), Some(b), Some(c)) = (
                base.checked_add(tri[0]),
                base.checked_add(tri[1]),
                base.checked_add(tri[2]),
            ) {
                self.indices.extend_from_slice(&[a, b, c]);
            }
        }
        self.clusters.extend(batch.clusters.iter().copied());
    }

    /// Position-only triangle mesh (U16 indices when they fit), GPU-only after upload.
    pub(super) fn build_mesh(self) -> Mesh {
        let vertex_count = self.positions.len();
        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::RENDER_WORLD,
        )
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, self.positions);
        mesh.insert_indices(compact_indices(self.indices, vertex_count));
        mesh
    }
}

/// Largest distance any vertex can move under `deforms` (see
/// [`MeshBatchBuilder::deform_aabb`]); always finite.
pub(super) fn deform_padding_parts(
    deforms: &[DeformVertexes],
    et_positions: &[glam::Vec3],
    et_normals: &[glam::Vec3],
    quads: &[u32],
) -> f32 {
    const MAX_PAD: f32 = 16_384.0;
    let max_normal = et_normals
        .iter()
        .map(|n| n.length())
        .fold(1.0_f32, f32::max);
    let wave_peak = |w: &etgold_shader::WaveForm| w.base.abs() + w.amplitude.abs();
    let mut pad = 0.0_f32;
    let mut sprite = false;
    for deform in deforms {
        match deform {
            DeformVertexes::Wave { wave, .. } => pad += wave_peak(wave) * max_normal,
            DeformVertexes::Move { offset, wave } => pad += offset.length() * wave_peak(wave),
            DeformVertexes::Bulge { height, .. } => pad += height.abs() * max_normal,
            DeformVertexes::AutoSprite | DeformVertexes::AutoSprite2 => sprite = true,
            // Projection shadows flatten onto `z = 0` (world entity): at most `2 * |z|` away.
            DeformVertexes::ProjectionShadow => {
                pad += 2.0
                    * et_positions
                        .iter()
                        .map(|p| p.z.abs())
                        .fold(0.0_f32, f32::max);
            }
            // `normal` only perturbs normals; `text*` surfaces are never drawn.
            DeformVertexes::Normal { .. } | DeformVertexes::Text(_) => {}
        }
    }
    if sprite {
        // Stamps are rebuilt around each quad's centroid within its corner radius.
        let radius = quads
            .iter()
            .filter_map(|&first| {
                let i = first as usize;
                let corners = et_positions.get(i..i + 4)?;
                let mid = (corners[0] + corners[1] + corners[2] + corners[3]) * 0.25;
                corners.iter().map(|c| (*c - mid).length()).reduce(f32::max)
            })
            .fold(0.0_f32, f32::max);
        pad += radius * 1.5;
    }
    // Small safety margin for float rounding; clamp absurd shader values.
    if pad.is_finite() {
        (pad + 1.0).min(MAX_PAD)
    } else {
        MAX_PAD
    }
}

/// Largest distance any vertex of `capture` can move under `deforms` (see
/// [`MeshBatchBuilder::deform_aabb`]); always finite.
fn deform_padding(deforms: &[DeformVertexes], capture: &DeformCapture) -> f32 {
    deform_padding_parts(
        deforms,
        &capture.et_positions,
        &capture.et_normals,
        &capture.quads,
    )
}

/// Lightmap binding of `face`: only shaders that ET modulates by a lightmap get one attached;
/// other faces fall back to vertex lighting / fullbright / real-time lighting (see
/// `lighting_model`). Lightmapped faces share their atlas page (`UV_1` remapped by the returned
/// tile) unless a texture stage reads `tcGen lightmap` coordinates, which keep per-lightmap
/// batches addressed through [`Lightmap::uv_rect`].
pub(super) fn face_lightmap_key(
    lightmaps: &MapLightmaps,
    face: &BspFace,
    shader_def: &ShaderDef,
) -> (BatchLightmap, Option<LightmapTile>) {
    let tile = lightmaps
        .tile(face.lightmap_num)
        .filter(|_| shader_uses_lightmap(shader_def));
    match tile {
        None => (BatchLightmap::None, None),
        Some(_) if shader_has_lightmap_tcgen_texture(shader_def) => {
            (BatchLightmap::Single(face.lightmap_num), None)
        }
        Some(tile) => (BatchLightmap::Page(tile.page), Some(tile)),
    }
}

/// Map each face index in `0..bsp.faces.len()` to the set of PVS clusters whose leaves reference it.
pub(super) fn build_face_cluster_map(bsp: &BspMap) -> Vec<BTreeSet<i32>> {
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

pub(super) fn should_skip_face(bsp: &BspMap, face: &BspFace, shader_def: &ShaderDef) -> bool {
    if face.face_type == FaceType::Flare {
        return true;
    }
    if shader_def.is_nodraw() || shader_def.is_sky() {
        return true;
    }
    if let Ok(idx) = usize::try_from(face.shader_num)
        && let Some(bsp_shader) = bsp.shaders.get(idx)
        && (bsp_shader.surface_flags & ((SURF_NODRAW | SURF_SKY) as i32)) != 0
    {
        return true;
    }
    false
}

/// Returns `true` for faces drawn by the sky (`surfaceparm sky` / `SURF_SKY`).
pub(super) fn is_sky_face(bsp: &BspMap, face: &BspFace, shader_def: &ShaderDef) -> bool {
    shader_def.is_sky()
        || usize::try_from(face.shader_num)
            .ok()
            .and_then(|idx| bsp.shaders.get(idx))
            .is_some_and(|sh| (sh.surface_flags & (SURF_SKY as i32)) != 0)
}

/// Spawns one [`SubmodelMeshPart`] of inline brush model `*model_idx` at `transform` (Bevy
/// space): mesh (a private copy for CPU-deformed parts), material, lightmap, deform state,
/// shadow flag and every scene layer. Callers add their own marker (BSP placements carry
/// [`InlineBrushModel`]; live-only instances their own).
pub fn spawn_inline_model_part<'a>(
    commands: &'a mut Commands,
    meshes: &mut Assets<Mesh>,
    model_idx: usize,
    part_idx: usize,
    part: &SubmodelMeshPart,
    transform: Transform,
) -> EntityCommands<'a> {
    if let Some(shadow_mat) = &part.shadow_only_material {
        return commands.spawn((
            Name::new(format!("InlineModel_{model_idx}_shadow_{part_idx}")),
            MapEntity,
            SunShadowCasterBatch,
            Mesh3d(part.mesh.clone()),
            MeshMaterial3d(shadow_mat.clone()),
            transform,
            Visibility::Inherited,
            sun_shadow_caster_layers(true),
        ));
    }
    let mesh_handle = if part.deform.is_some() {
        meshes
            .get(&part.mesh)
            .cloned()
            .map_or_else(|| part.mesh.clone(), |cloned| meshes.add(cloned))
    } else {
        part.mesh.clone()
    };
    let mut ec = commands.spawn((
        Name::new(format!("InlineModel_{model_idx}_p{part_idx}")),
        MapEntity,
        Mesh3d(mesh_handle),
        MeshMaterial3d(part.material.clone()),
        transform,
        Visibility::Inherited,
        all_scene_layers(),
    ));
    if !part.casts_shadows {
        ec.insert(NotShadowCaster);
    }
    if let Some(lm_image) = &part.lightmap {
        ec.insert(Lightmap {
            image: lm_image.clone(),
            uv_rect: part.lightmap_uv_rect,
            ..default()
        });
    }
    if let Some(deform) = &part.deform {
        ec.insert(deform.clone());
        if let Some(aabb) = part.deform_aabb {
            ec.insert((aabb, NoAutoAabb));
        }
    }
    ec
}

/// Bevy rotation of an inline brush submodel (`*N`) whose mesh is authored in ET world space:
/// identity at `angles = (0, 0, 0)` (cgame `AnglesToAxis(cent->lerpAngles)` on the model).
#[must_use]
pub fn inline_brush_rotation(angles_deg: glam::Vec3) -> Quat {
    // `et_angles_to_bevy_quat` faces the camera's `-Z`; ET model forward `+X` stays on `+X`.
    et_angles_to_bevy_quat(angles_deg) * Quat::from_rotation_y(std::f32::consts::FRAC_PI_2)
}

/// Initial (pre-snapshot) rotation of a BSP brush entity in offline / Explore Map mode.
///
/// The game only seeds `s.apos` from the spawn `angles` / `angle` key for `script_mover`
/// (`G_SetAngle`), `func_pendulum` and `func_train_rotating`. Every other mover keeps a zero
/// `apos`: `func_door` / `func_button` / `func_plat` / `func_secret` turn `angle` into a
/// movement direction (`G_SetMovedir` clears `s.angles`), `func_door_rotating` swings from
/// zero, and static brushes ignore it.
pub(super) fn initial_inline_brush_rotation(ent: &etgold_bsp::BspEntity) -> Quat {
    const ANGLED_CLASSES: [&str; 3] = ["script_mover", "func_pendulum", "func_train_rotating"];
    let angled = ent
        .classname()
        .is_some_and(|c| ANGLED_CLASSES.iter().any(|a| a.eq_ignore_ascii_case(c)));
    ent.angles()
        .filter(|a| angled && a.is_finite())
        .map(inline_brush_rotation)
        .filter(|q| q.is_finite())
        .unwrap_or(Quat::IDENTITY)
}

/// Inline brush classes the server never moves (only shows / hides), so their placed bounds
/// give stable PVS clusters.
pub(super) fn is_static_brush_class(classname: &str) -> bool {
    const STATIC_CLASSES: [&str; 5] = [
        "func_static",
        "func_explosive",
        "func_constructible",
        "func_fakebrush",
        "func_brushmodel",
    ];
    STATIC_CLASSES
        .iter()
        .any(|c| c.eq_ignore_ascii_case(classname))
}

/// Z-up world bounds of a submodel's local `mins..maxs` placed with `transform` (Bevy space),
/// padded by one unit.
pub(super) fn placed_bounds_et(
    mins: glam::Vec3,
    maxs: glam::Vec3,
    transform: &Transform,
) -> (glam::Vec3, glam::Vec3) {
    let mut lo = glam::Vec3::splat(f32::INFINITY);
    let mut hi = glam::Vec3::splat(f32::NEG_INFINITY);
    for i in 0..8 {
        let corner = glam::Vec3::new(
            if i & 1 == 0 { mins.x } else { maxs.x },
            if i & 2 == 0 { mins.y } else { maxs.y },
            if i & 4 == 0 { mins.z } else { maxs.z },
        );
        let placed = bevy_to_et_pos(transform.transform_point(et_to_bevy_pos(corner)));
        lo = lo.min(placed);
        hi = hi.max(placed);
    }
    (lo - glam::Vec3::ONE, hi + glam::Vec3::ONE)
}
