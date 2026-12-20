//! Worldspawn / inline submodel mesh batching: planar, Bezier patch (curvature-adaptive
//! tessellation), triangle soup and foliage faces, lightmap atlas UVs, shader-driven vertex
//! colours, and merged depth-only sun shadow casters.

use std::collections::BTreeSet;

use bevy::asset::RenderAssetUsages;
use bevy::camera::primitives::Aabb;
use bevy::mesh::{PrimitiveTopology, VertexAttributeValues};
use bevy::platform::collections::HashMap;
use bevy::prelude::*;
use etgold_bsp::{BspFace, BspMap, DEFAULT_PATCH_SUBDIVISIONS, FaceType};
use etgold_physics::{SURF_NODRAW, SURF_SKY};
use etgold_shader::eval::{
    AUTOSPRITE_QUAD_UVS, deform_hides_surface, has_animated_deform, has_autosprite,
};
use etgold_shader::{DeformVertexes, MapSource, ShaderDef, TcGen};

use crate::render::coords::{et_to_bevy_normal, et_to_bevy_pos, et_to_bevy_tangent};
use crate::render::lighting::{LightmapTile, MapLightmaps};
use crate::render::material::{VertexColorEncoding, shader_uses_lightmap};
use crate::render::models::{
    build_compact_indices, ensure_valid_mesh_tangents, fallback_orthogonal_tangent,
};

/// Maximum vertices emitted per foliage batch to bound untrusted BSP foliage expansion.
const MAX_FOLIAGE_BATCH_VERTICES: usize = 262_144;

/// Undeformed Z-up source geometry captured for CPU `deformVertexes` evaluation.
#[derive(Debug, Clone, Default)]
pub(super) struct DeformCapture {
    pub(super) et_positions: Vec<glam::Vec3>,
    pub(super) et_normals: Vec<glam::Vec3>,
    pub(super) uvs: Vec<glam::Vec2>,
    pub(super) quads: Vec<u32>,
    autosprite: bool,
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
    /// Visual-only Bezier patch subdivision level (defaults to `DEFAULT_PATCH_SUBDIVISIONS`).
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

    /// Lightmap atlas page index (`0..lightmaps.pages.len()`) for deluxemap binding.
    pub(super) fn page_index(self, lightmaps: &MapLightmaps) -> Option<usize> {
        match self {
            Self::None => None,
            Self::Page(page) => (page < lightmaps.pages.len()).then_some(page),
            Self::Single(num) => lightmaps
                .tile(num)
                .map(|t| t.page)
                .filter(|&p| p < lightmaps.pages.len()),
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
fn sanitize_tangent_bevy(t: [f32; 4], normal: Vec3) -> [f32; 4] {
    let dir = Vec3::new(t[0], t[1], t[2]);
    let w = t[3];
    if dir.is_finite()
        && w.is_finite()
        && w.abs() >= 0.5
        && dir.length_squared() >= 1e-6
        && dir.cross(normal).length_squared() >= 1e-6
    {
        let unit = dir.normalize();
        [unit.x, unit.y, unit.z, if w < 0.0 { -1.0 } else { 1.0 }]
    } else {
        fallback_orthogonal_tangent(normal)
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
            // Vertex colours are encoded per shader: neutral white for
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
            let bevy_n = sanitize_normal_bevy(n);
            self.positions.push(p.to_array());
            self.normals.push(bevy_n);
            self.uv0s.push(uv0.to_array());
            self.uv1s.push(self.lightmap_uv(v.uv1));
            self.colors.push(self.color_encoding.encode(v.color));
            self.capture_deform_vertex(et_pos, et_norm, uv0);
            // `etgold_bsp::patch` computes `w = sign((N × T) · +dP/dv)` (`+V` bitangent),
            // whereas Bevy's MikkTSpace (`Mesh::generate_tangents`) negates `w` so
            // `B = w * (N × T)` aligns with `-dP/dv` (OpenGL `+Y`-up normal maps). Flip `w`
            // so Bezier patches match planar/mesh BSP faces with zero seam inversion.
            let mut bevy_t = et_to_bevy_tangent(v.tangent);
            bevy_t[3] = -bevy_t[3];
            self.tangents
                .push(sanitize_tangent_bevy(bevy_t, Vec3::from_array(bevy_n)));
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
        mesh.insert_indices(build_compact_indices(self.indices, vertex_count));

        if self.want_tangents {
            if all_explicit {
                mesh.insert_attribute(Mesh::ATTRIBUTE_TANGENT, self.tangents);
            } else {
                // Generate MikkTSpace tangents for procedural/drop-in normal mapping with
                // orthogonal fallback for degenerate UVs/triangles.
                ensure_valid_mesh_tangents(&mut mesh);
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

/// Depth-only geometry of one [`SunShadowCasterBatch`]: positions and triangles of every
/// merged opaque static world batch in a spatial cell (rendered two-sided so single-sided /
/// `common/caulk`-backed bunker ceilings block sunlight).
#[derive(Default)]
pub(super) struct ShadowCasterBuilder {
    positions: Vec<[f32; 3]>,
    indices: Vec<u32>,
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
    }

    // The depth pass only reads positions. Weld exact duplicates across UV, normal and
    // material seams once at load time so every cascade can reuse the compact geometry.
    fn weld_positions(&mut self) {
        let count = self.positions.len();
        // Bound scratch space even for pathological community meshes. Preserve the
        // original geometry if the optional optimization cannot be applied.
        if count > 262_144 || self.indices.iter().any(|&i| i as usize >= count) {
            return;
        }
        let mut first = HashMap::new();
        let mut remap = Vec::new();
        if first.try_reserve(count).is_err() || remap.try_reserve_exact(count).is_err() {
            return;
        }
        let mut next = 0_u32;
        self.positions.retain(|position| {
            let index = *first.entry(position.map(f32::to_bits)).or_insert(next);
            remap.push(index);
            let unique = index == next;
            next += u32::from(unique);
            unique
        });
        for index in &mut self.indices {
            *index = remap[*index as usize];
        }
    }

    /// Position-only triangle mesh (U16 indices when they fit), GPU-only after upload.
    pub(super) fn build_mesh(mut self) -> Mesh {
        self.weld_positions();
        let vertex_count = self.positions.len();
        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::RENDER_WORLD,
        )
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, self.positions);
        mesh.insert_indices(build_compact_indices(self.indices, vertex_count));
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

pub(super) fn should_skip_face(bsp: &BspMap, face: &BspFace, shader_def: &ShaderDef) -> bool {
    if face.face_type == FaceType::Flare {
        return true;
    }
    if shader_def.is_nodraw() || shader_def.is_sky() {
        return true;
    }
    if let Ok(idx) = usize::try_from(face.shader_num)
        && let Some(bsp_shader) = bsp.shaders.get(idx)
        && (bsp_shader.surface_flags.cast_unsigned() & (SURF_NODRAW | SURF_SKY)) != 0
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
            .is_some_and(|sh| (sh.surface_flags.cast_unsigned() & SURF_SKY) != 0)
}
