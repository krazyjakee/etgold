//! Minimal pure-Rust glTF 2.0 (`.glb`) binary builder shared by the procedural vehicle and prop
//! generators.
//!
//! Geometry is authored in id Tech 3 Z-up (`+X` forward, `+Y` left, `+Z` up) and converted at
//! emission to glTF 2.0 `+Y` up via `(x, y, z) -> (x, z, -y)` (a proper rotation, so
//! counter-clockwise outward winding is preserved). [`etgold_models::GlbScene`] round-trips every
//! vertex back to exact id Tech 3 axes.
//!
//! Collision-only geometry is emitted with [`GlbBuilder::add_collision_mesh`] (positions only, no
//! material) and must be instanced by a node whose name starts with `col_` (see
//! [`crate::prop_collision`]).

use glam::{Vec2, Vec3};

/// Convert an id Tech 3 Z-up point or direction to glTF `+Y` up.
#[inline]
pub(crate) fn et_to_gltf(v: Vec3) -> [f32; 3] {
    [v.x, v.z, -v.y]
}

/// Triangle-list geometry accumulator authored in id Tech 3 Z-up space.
#[derive(Default, Clone)]
pub(crate) struct GeoAccum {
    pub(crate) positions: Vec<[f32; 3]>,
    pub(crate) normals: Vec<[f32; 3]>,
    pub(crate) uvs: Vec<[f32; 2]>,
    pub(crate) indices: Vec<u32>,
    /// World-aligned box-projected UVs: Quake units per texture repeat along `(u, v)` (#138).
    /// `None` keeps the legacy per-face / planar UVs.
    pub(crate) uv_scale: Option<Vec2>,
}

impl GeoAccum {
    /// Accumulator whose UVs are box-projected at `units` Quake units per texture repeat.
    #[allow(dead_code)]
    pub(crate) fn with_uv_scale(units: Vec2) -> Self {
        Self {
            uv_scale: Some(units.max(Vec2::splat(1.0))),
            ..Self::default()
        }
    }

    /// UV of id Tech 3 point `p` on a surface with normal `n`: box projection along the
    /// dominant normal axis when [`Self::uv_scale`] is set (walls: `u` horizontal, `v` down;
    /// floors / roofs: `u` along X, `v` along Y), else the legacy planar mapping.
    fn uv_at(&self, p: Vec3, n: Vec3) -> [f32; 2] {
        let Some(s) = self.uv_scale else {
            return planar_uv(p);
        };
        let a = n.abs();
        if a.z >= a.x && a.z >= a.y {
            [p.x / s.x, p.y / s.y]
        } else if a.x >= a.y {
            [p.y * n.x.signum() / s.x, -p.z / s.y]
        } else {
            [-p.x * n.y.signum() / s.x, -p.z / s.y]
        }
    }

    /// Append one quad (id Tech 3 corners, counter-clockwise seen from the front) with explicit
    /// UVs and per-corner normals.
    #[allow(dead_code)]
    pub(crate) fn push_quad_uv(
        &mut self,
        corners_et: [Vec3; 4],
        uvs: [[f32; 2]; 4],
        normals_et: [Vec3; 4],
    ) {
        let base = self.positions.len() as u32;
        for ((p, uv), n) in corners_et.iter().zip(uvs).zip(normals_et) {
            self.positions.push(et_to_gltf(*p));
            self.normals
                .push(et_to_gltf(n.try_normalize().unwrap_or(Vec3::Z)));
            self.uvs.push(uv);
        }
        self.indices
            .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }

    /// Append an axis-aligned box authored in id Tech 3 Z-up (`mins..maxs`), converted to glTF
    /// `+Y` up (`(x, y, z) -> (x, z, -y)`) with counter-clockwise outward faces.
    pub(crate) fn push_box(&mut self, mins_et: Vec3, maxs_et: Vec3) {
        let lo = mins_et.min(maxs_et);
        let hi = mins_et.max(maxs_et);
        // Convert corners into glTF Y-up space:
        let x0 = lo.x;
        let x1 = hi.x;
        let y0 = lo.z;
        let y1 = hi.z;
        let z0 = -hi.y;
        let z1 = -lo.y;

        let faces: [([f32; 3], [[f32; 3]; 4]); 6] = [
            // +X
            (
                [1.0, 0.0, 0.0],
                [[x1, y0, z1], [x1, y0, z0], [x1, y1, z0], [x1, y1, z1]],
            ),
            // -X
            (
                [-1.0, 0.0, 0.0],
                [[x0, y0, z0], [x0, y0, z1], [x0, y1, z1], [x0, y1, z0]],
            ),
            // +Y (id Tech +Z up)
            (
                [0.0, 1.0, 0.0],
                [[x0, y1, z1], [x1, y1, z1], [x1, y1, z0], [x0, y1, z0]],
            ),
            // -Y (id Tech -Z down)
            (
                [0.0, -1.0, 0.0],
                [[x0, y0, z0], [x1, y0, z0], [x1, y0, z1], [x0, y0, z1]],
            ),
            // +Z (id Tech -Y right)
            (
                [0.0, 0.0, 1.0],
                [[x0, y0, z1], [x1, y0, z1], [x1, y1, z1], [x0, y1, z1]],
            ),
            // -Z (id Tech +Y left)
            (
                [0.0, 0.0, -1.0],
                [[x1, y0, z0], [x0, y0, z0], [x0, y1, z0], [x1, y1, z0]],
            ),
        ];

        for (normal, quad) in faces {
            let base = self.positions.len() as u32;
            self.positions.extend_from_slice(&quad);
            self.normals.extend_from_slice(&[normal; 4]);
            if self.uv_scale.is_some() {
                // glTF (x, y, z) -> id Tech 3 (x, -z, y).
                let et = |v: [f32; 3]| Vec3::new(v[0], -v[2], v[1]);
                let n_et = et(normal);
                for q in quad {
                    let uv = self.uv_at(et(q), n_et);
                    self.uvs.push(uv);
                }
            } else {
                self.uvs
                    .extend_from_slice(&[[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]]);
            }
            self.indices
                .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        }
    }

    /// Append flat-shaded triangles (`tris` index `verts`, counter-clockwise seen from outside in
    /// id Tech 3 space). Every triangle gets its own vertices and face normal.
    #[allow(dead_code)]
    pub(crate) fn push_flat(&mut self, verts_et: &[Vec3], tris: &[[u32; 3]]) {
        for tri in tris {
            let (Some(&a), Some(&b), Some(&c)) = (
                verts_et.get(tri[0] as usize),
                verts_et.get(tri[1] as usize),
                verts_et.get(tri[2] as usize),
            ) else {
                continue;
            };
            let n = (b - a).cross(c - a);
            if n.length_squared() <= 1e-12 {
                continue;
            }
            let n_et = n.normalize();
            let n = et_to_gltf(n_et);
            let base = self.positions.len() as u32;
            for p in [a, b, c] {
                self.positions.push(et_to_gltf(p));
                self.normals.push(n);
                self.uvs.push(self.uv_at(p, n_et));
            }
            self.indices.extend_from_slice(&[base, base + 1, base + 2]);
        }
    }

    /// Append smooth-shaded triangles sharing `verts` (area-weighted averaged vertex normals).
    #[allow(dead_code)]
    pub(crate) fn push_smooth(&mut self, verts_et: &[Vec3], tris: &[[u32; 3]]) {
        let mut acc = vec![Vec3::ZERO; verts_et.len()];
        for tri in tris {
            let idx = tri.map(|i| i as usize);
            if idx.iter().any(|&i| i >= verts_et.len()) {
                continue;
            }
            let [a, b, c] = idx.map(|i| verts_et[i]);
            let n = (b - a).cross(c - a);
            for i in idx {
                acc[i] += n;
            }
        }
        let base = self.positions.len() as u32;
        for (p, n) in verts_et.iter().zip(&acc) {
            let n = n.try_normalize().unwrap_or(Vec3::Z);
            self.positions.push(et_to_gltf(*p));
            self.normals.push(et_to_gltf(n));
            self.uvs.push(self.uv_at(*p, n));
        }
        for tri in tris {
            if tri.iter().all(|&i| (i as usize) < verts_et.len()) {
                self.indices
                    .extend_from_slice(&[base + tri[0], base + tri[1], base + tri[2]]);
            }
        }
    }

    /// Append an oriented box: `center` plus `half.x * axes[0]`, `half.y * axes[1]`,
    /// `half.z * axes[2]` (a right-handed orthonormal basis).
    #[allow(dead_code)]
    pub(crate) fn push_oriented_box(&mut self, center: Vec3, axes: [Vec3; 3], half: Vec3) {
        let (verts, tris) = oriented_box_mesh(center, axes, half);
        self.push_flat(&verts, &tris);
    }

    /// Append a flat-sided frustum (cylinder / cone) around the vertical axis through `base`.
    #[allow(dead_code)]
    pub(crate) fn push_frustum(&mut self, spec: Frustum) {
        let (verts, tris) = frustum_mesh(spec);
        if spec.smooth {
            self.push_smooth(&verts, &tris);
        } else {
            self.push_flat(&verts, &tris);
        }
    }
}

fn planar_uv(p: Vec3) -> [f32; 2] {
    [(p.x + p.y) / 128.0, -p.z / 128.0]
}

/// Vertical frustum (cylinder, cone or truncated cone) description in id Tech 3 space.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct Frustum {
    /// Centre of the bottom ring.
    pub base: Vec3,
    /// Bottom ring radius.
    pub r0: f32,
    /// Top ring radius (`0` = cone apex).
    pub r1: f32,
    /// Height above `base`.
    pub height: f32,
    /// Ring segment count (clamped to `3..=64`).
    pub segments: u32,
    /// Ring rotation in radians.
    pub phase: f32,
    /// Emit the bottom cap.
    pub cap_bottom: bool,
    /// Emit the top cap (ignored for cones).
    pub cap_top: bool,
    /// Smooth (shared) normals instead of flat facets.
    pub smooth: bool,
}

/// Vertices and counter-clockwise triangles of a [`Frustum`].
#[allow(dead_code)]
pub(crate) fn frustum_mesh(f: Frustum) -> (Vec<Vec3>, Vec<[u32; 3]>) {
    let seg = f.segments.clamp(3, 64);
    let mut verts = Vec::with_capacity(seg as usize * 2 + 2);
    let mut tris = Vec::new();
    let ring = |r: f32, z: f32, verts: &mut Vec<Vec3>| {
        for i in 0..seg {
            let a = f.phase + i as f32 / seg as f32 * std::f32::consts::TAU;
            verts.push(f.base + Vec3::new(a.cos() * r, a.sin() * r, z));
        }
    };
    ring(f.r0, 0.0, &mut verts);
    let cone = f.r1 <= 1e-3;
    if cone {
        verts.push(f.base + Vec3::new(0.0, 0.0, f.height));
        let apex = seg;
        for i in 0..seg {
            let j = (i + 1) % seg;
            tris.push([i, j, apex]);
        }
    } else {
        ring(f.r1, f.height, &mut verts);
        for i in 0..seg {
            let j = (i + 1) % seg;
            tris.push([i, j, seg + j]);
            tris.push([i, seg + j, seg + i]);
        }
        if f.cap_top {
            let c = verts.len() as u32;
            verts.push(f.base + Vec3::new(0.0, 0.0, f.height));
            for i in 0..seg {
                let j = (i + 1) % seg;
                tris.push([seg + i, seg + j, c]);
            }
        }
    }
    if f.cap_bottom {
        let c = verts.len() as u32;
        verts.push(f.base);
        for i in 0..seg {
            let j = (i + 1) % seg;
            tris.push([j, i, c]);
        }
    }
    (verts, tris)
}

/// Vertices (8) and counter-clockwise triangles (12) of an oriented box.
pub(crate) fn oriented_box_mesh(
    center: Vec3,
    axes: [Vec3; 3],
    half: Vec3,
) -> (Vec<Vec3>, Vec<[u32; 3]>) {
    let mut verts = Vec::with_capacity(8);
    for i in 0..8u32 {
        let sx = if i & 1 != 0 { 1.0 } else { -1.0 };
        let sy = if i & 2 != 0 { 1.0 } else { -1.0 };
        let sz = if i & 4 != 0 { 1.0 } else { -1.0 };
        verts.push(
            center + axes[0] * (sx * half.x) + axes[1] * (sy * half.y) + axes[2] * (sz * half.z),
        );
    }
    // Faces (counter-clockwise seen from outside for a right-handed basis).
    let quads: [[u32; 4]; 6] = [
        [1, 3, 7, 5], // +X
        [0, 4, 6, 2], // -X
        [2, 6, 7, 3], // +Y
        [0, 1, 5, 4], // -Y
        [4, 5, 7, 6], // +Z
        [0, 2, 3, 1], // -Z
    ];
    let mut tris = Vec::with_capacity(12);
    for q in quads {
        tris.push([q[0], q[1], q[2]]);
        tris.push([q[0], q[2], q[3]]);
    }
    (verts, tris)
}

/// Unit icosphere (`subdiv` midpoint subdivisions of an icosahedron), counter-clockwise outward.
#[allow(dead_code)]
pub(crate) fn icosphere(subdiv: u32) -> (Vec<Vec3>, Vec<[u32; 3]>) {
    let t = (1.0 + 5.0f32.sqrt()) * 0.5;
    let mut verts: Vec<Vec3> = [
        [-1.0, t, 0.0],
        [1.0, t, 0.0],
        [-1.0, -t, 0.0],
        [1.0, -t, 0.0],
        [0.0, -1.0, t],
        [0.0, 1.0, t],
        [0.0, -1.0, -t],
        [0.0, 1.0, -t],
        [t, 0.0, -1.0],
        [t, 0.0, 1.0],
        [-t, 0.0, -1.0],
        [-t, 0.0, 1.0],
    ]
    .into_iter()
    .map(|v| Vec3::from_array(v).normalize())
    .collect();
    let mut tris: Vec<[u32; 3]> = vec![
        [0, 11, 5],
        [0, 5, 1],
        [0, 1, 7],
        [0, 7, 10],
        [0, 10, 11],
        [1, 5, 9],
        [5, 11, 4],
        [11, 10, 2],
        [10, 7, 6],
        [7, 1, 8],
        [3, 9, 4],
        [3, 4, 2],
        [3, 2, 6],
        [3, 6, 8],
        [3, 8, 9],
        [4, 9, 5],
        [2, 4, 11],
        [6, 2, 10],
        [8, 6, 7],
        [9, 8, 1],
    ];
    // Ensure outward winding regardless of the table's handedness.
    for tri in &mut tris {
        let [a, b, c] = tri.map(|i| verts[i as usize]);
        if (b - a).cross(c - a).dot(a + b + c) < 0.0 {
            tri.swap(1, 2);
        }
    }
    for _ in 0..subdiv.min(4) {
        let mut cache = std::collections::HashMap::<(u32, u32), u32>::new();
        let mut next = Vec::with_capacity(tris.len() * 4);
        let mut mid = |a: u32, b: u32, verts: &mut Vec<Vec3>| -> u32 {
            let key = (a.min(b), a.max(b));
            *cache.entry(key).or_insert_with(|| {
                let m = ((verts[a as usize] + verts[b as usize]) * 0.5).normalize();
                verts.push(m);
                (verts.len() - 1) as u32
            })
        };
        for [a, b, c] in tris {
            let ab = mid(a, b, &mut verts);
            let bc = mid(b, c, &mut verts);
            let ca = mid(c, a, &mut verts);
            next.push([a, ab, ca]);
            next.push([b, bc, ab]);
            next.push([c, ca, bc]);
            next.push([ab, bc, ca]);
        }
        tris = next;
    }
    (verts, tris)
}

struct GlbMaterialDef {
    name: String,
    base_color: [f32; 4],
    metallic: f32,
    roughness: f32,
}

struct GlbBufferViewDef {
    byte_offset: usize,
    byte_length: usize,
    target: u32,
}

struct GlbAccessorDef {
    buffer_view: usize,
    component_type: u32,
    count: usize,
    accessor_type: &'static str,
    min_max: Option<([f32; 3], [f32; 3])>,
}

struct GlbMeshDef {
    name: String,
    pos_acc: usize,
    norm_acc: Option<usize>,
    uv_acc: Option<usize>,
    idx_acc: usize,
    material: Option<usize>,
}

struct GlbNodeDef {
    name: String,
    mesh: Option<usize>,
    translation_gltf: [f32; 3],
    children: Vec<usize>,
}

/// Incremental `.glb` writer: materials, meshes (one primitive each) and a node hierarchy.
#[derive(Default)]
pub(crate) struct GlbBuilder {
    bin: Vec<u8>,
    buffer_views: Vec<GlbBufferViewDef>,
    accessors: Vec<GlbAccessorDef>,
    materials: Vec<GlbMaterialDef>,
    meshes: Vec<GlbMeshDef>,
    nodes: Vec<GlbNodeDef>,
}

impl GlbBuilder {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn add_material(
        &mut self,
        name: &str,
        base_color: [f32; 4],
        metallic: f32,
        roughness: f32,
    ) -> usize {
        let idx = self.materials.len();
        self.materials.push(GlbMaterialDef {
            name: name.to_owned(),
            base_color,
            metallic,
            roughness,
        });
        idx
    }

    fn push_bytes(&mut self, bytes: &[u8], target: u32) -> usize {
        while !self.bin.len().is_multiple_of(4) {
            self.bin.push(0);
        }
        let byte_offset = self.bin.len();
        self.bin.extend_from_slice(bytes);
        let view_idx = self.buffer_views.len();
        self.buffer_views.push(GlbBufferViewDef {
            byte_offset,
            byte_length: bytes.len(),
            target,
        });
        view_idx
    }

    fn push_positions(&mut self, positions: &[[f32; 3]]) -> usize {
        let mut pmin = Vec3::splat(f32::INFINITY);
        let mut pmax = Vec3::splat(f32::NEG_INFINITY);
        let mut pos_bytes = Vec::with_capacity(positions.len() * 12);
        for &p in positions {
            let v = Vec3::from_array(p);
            pmin = pmin.min(v);
            pmax = pmax.max(v);
            for c in p {
                pos_bytes.extend_from_slice(&c.to_le_bytes());
            }
        }
        let pos_view = self.push_bytes(&pos_bytes, 34962);
        let pos_acc = self.accessors.len();
        self.accessors.push(GlbAccessorDef {
            buffer_view: pos_view,
            component_type: 5126,
            count: positions.len(),
            accessor_type: "VEC3",
            min_max: Some((pmin.to_array(), pmax.to_array())),
        });
        pos_acc
    }

    fn push_indices(&mut self, indices: &[u32]) -> usize {
        let mut idx_bytes = Vec::with_capacity(indices.len() * 4);
        for &idx in indices {
            idx_bytes.extend_from_slice(&idx.to_le_bytes());
        }
        let idx_view = self.push_bytes(&idx_bytes, 34963);
        let idx_acc = self.accessors.len();
        self.accessors.push(GlbAccessorDef {
            buffer_view: idx_view,
            component_type: 5125,
            count: indices.len(),
            accessor_type: "SCALAR",
            min_max: None,
        });
        idx_acc
    }

    pub(crate) fn add_mesh(
        &mut self,
        name: &str,
        geo: &GeoAccum,
        material: usize,
    ) -> Result<usize, String> {
        if geo.positions.is_empty() || geo.indices.is_empty() {
            return Err(format!("mesh '{name}' has no geometry"));
        }

        let pos_acc = self.push_positions(&geo.positions);

        let mut norm_bytes = Vec::with_capacity(geo.normals.len() * 12);
        for &n in &geo.normals {
            for c in n {
                norm_bytes.extend_from_slice(&c.to_le_bytes());
            }
        }
        let norm_view = self.push_bytes(&norm_bytes, 34962);
        let norm_acc = self.accessors.len();
        self.accessors.push(GlbAccessorDef {
            buffer_view: norm_view,
            component_type: 5126,
            count: geo.normals.len(),
            accessor_type: "VEC3",
            min_max: None,
        });

        let mut uv_bytes = Vec::with_capacity(geo.uvs.len() * 8);
        for &uv in &geo.uvs {
            for c in uv {
                uv_bytes.extend_from_slice(&c.to_le_bytes());
            }
        }
        let uv_view = self.push_bytes(&uv_bytes, 34962);
        let uv_acc = self.accessors.len();
        self.accessors.push(GlbAccessorDef {
            buffer_view: uv_view,
            component_type: 5126,
            count: geo.uvs.len(),
            accessor_type: "VEC2",
            min_max: None,
        });

        let idx_acc = self.push_indices(&geo.indices);

        let mesh_idx = self.meshes.len();
        self.meshes.push(GlbMeshDef {
            name: name.to_owned(),
            pos_acc,
            norm_acc: Some(norm_acc),
            uv_acc: Some(uv_acc),
            idx_acc,
            material: Some(material),
        });
        Ok(mesh_idx)
    }

    /// Add a positions-only, material-less mesh for a convex collision piece (`verts_et` in id
    /// Tech 3 space, `tris` counter-clockwise outward). Instance it from a `col_*` node.
    pub(crate) fn add_collision_mesh(
        &mut self,
        name: &str,
        verts_et: &[Vec3],
        tris: &[[u32; 3]],
    ) -> Result<usize, String> {
        if verts_et.len() < 4 || tris.is_empty() {
            return Err(format!("collision mesh '{name}' has no volume"));
        }
        let positions: Vec<[f32; 3]> = verts_et.iter().map(|&v| et_to_gltf(v)).collect();
        let indices: Vec<u32> = tris.iter().flatten().copied().collect();
        if indices.iter().any(|&i| i as usize >= positions.len()) {
            return Err(format!("collision mesh '{name}' has out-of-range indices"));
        }
        let pos_acc = self.push_positions(&positions);
        let idx_acc = self.push_indices(&indices);
        let mesh_idx = self.meshes.len();
        self.meshes.push(GlbMeshDef {
            name: name.to_owned(),
            pos_acc,
            norm_acc: None,
            uv_acc: None,
            idx_acc,
            material: None,
        });
        Ok(mesh_idx)
    }

    /// Add a glTF node with translation authored in id Tech 3 Z-up (`(x, y, z) -> (x, z, -y)`).
    pub(crate) fn add_node(
        &mut self,
        name: &str,
        mesh: Option<usize>,
        translation_et: Vec3,
        children: Vec<usize>,
    ) -> usize {
        let idx = self.nodes.len();
        let t = [
            clean_zero(translation_et.x),
            clean_zero(translation_et.z),
            clean_zero(-translation_et.y),
        ];
        self.nodes.push(GlbNodeDef {
            name: name.to_owned(),
            mesh,
            translation_gltf: t,
            children,
        });
        idx
    }

    pub(crate) fn finish(mut self, root_nodes: Vec<usize>) -> Result<Vec<u8>, String> {
        while !self.bin.len().is_multiple_of(4) {
            self.bin.push(0);
        }

        let mut json = String::from(
            r#"{"asset":{"version":"2.0","generator":"etgold-modkit"},"scene":0,"scenes":[{"nodes":["#,
        );
        for (i, n) in root_nodes.iter().enumerate() {
            if i > 0 {
                json.push(',');
            }
            json.push_str(&n.to_string());
        }
        json.push_str(r#"]}],"nodes":["#);
        for (i, node) in self.nodes.iter().enumerate() {
            if i > 0 {
                json.push(',');
            }
            json.push_str(&format!(r#"{{"name":"{}""#, node.name));
            if let Some(m) = node.mesh {
                json.push_str(&format!(r#","mesh":{m}"#));
            }
            if node.translation_gltf != [0.0, 0.0, 0.0] {
                let [tx, ty, tz] = node.translation_gltf;
                json.push_str(&format!(r#","translation":[{tx},{ty},{tz}]"#));
            }
            if !node.children.is_empty() {
                json.push_str(r#","children":["#);
                for (ci, c) in node.children.iter().enumerate() {
                    if ci > 0 {
                        json.push(',');
                    }
                    json.push_str(&c.to_string());
                }
                json.push(']');
            }
            json.push('}');
        }

        json.push_str(r#"],"materials":["#);
        for (i, mat) in self.materials.iter().enumerate() {
            if i > 0 {
                json.push(',');
            }
            let [r, g, b, a] = mat.base_color;
            json.push_str(&format!(
                r#"{{"name":"{}","pbrMetallicRoughness":{{"baseColorFactor":[{r},{g},{b},{a}],"metallicFactor":{},"roughnessFactor":{}}}}}"#,
                mat.name, mat.metallic, mat.roughness
            ));
        }

        json.push_str(r#"],"meshes":["#);
        for (i, mesh) in self.meshes.iter().enumerate() {
            if i > 0 {
                json.push(',');
            }
            let mut attrs = format!(r#""POSITION":{}"#, mesh.pos_acc);
            if let Some(n) = mesh.norm_acc {
                attrs.push_str(&format!(r#","NORMAL":{n}"#));
            }
            if let Some(uv) = mesh.uv_acc {
                attrs.push_str(&format!(r#","TEXCOORD_0":{uv}"#));
            }
            let material = mesh
                .material
                .map(|m| format!(r#","material":{m}"#))
                .unwrap_or_default();
            json.push_str(&format!(
                r#"{{"name":"{}","primitives":[{{"attributes":{{{attrs}}},"indices":{}{material}}}]}}"#,
                mesh.name, mesh.idx_acc
            ));
        }

        json.push_str(r#"],"buffers":[{"byteLength":"#);
        json.push_str(&self.bin.len().to_string());
        json.push_str(r#"}],"bufferViews":["#);
        for (i, bv) in self.buffer_views.iter().enumerate() {
            if i > 0 {
                json.push(',');
            }
            json.push_str(&format!(
                r#"{{"buffer":0,"byteOffset":{},"byteLength":{},"target":{}}}"#,
                bv.byte_offset, bv.byte_length, bv.target
            ));
        }

        json.push_str(r#"],"accessors":["#);
        for (i, acc) in self.accessors.iter().enumerate() {
            if i > 0 {
                json.push(',');
            }
            json.push_str(&format!(
                r#"{{"bufferView":{},"componentType":{},"count":{},"type":"{}""#,
                acc.buffer_view, acc.component_type, acc.count, acc.accessor_type
            ));
            if let Some((mn, mx)) = acc.min_max {
                json.push_str(&format!(
                    r#","min":[{},{},{}],"max":[{},{},{}]"#,
                    clean_zero(mn[0]),
                    clean_zero(mn[1]),
                    clean_zero(mn[2]),
                    clean_zero(mx[0]),
                    clean_zero(mx[1]),
                    clean_zero(mx[2]),
                ));
            }
            json.push('}');
        }
        json.push_str("]}");

        let mut json_bytes = json.into_bytes();
        while !json_bytes.len().is_multiple_of(4) {
            json_bytes.push(b' ');
        }

        let total_len = 12 + 8 + json_bytes.len() + 8 + self.bin.len();
        let total_u32 = u32::try_from(total_len).map_err(|_| "GLB exceeds 4 GiB".to_owned())?;
        let json_u32 =
            u32::try_from(json_bytes.len()).map_err(|_| "GLB JSON chunk overflow".to_owned())?;
        let bin_u32 =
            u32::try_from(self.bin.len()).map_err(|_| "GLB BIN chunk overflow".to_owned())?;

        let mut out = Vec::with_capacity(total_len);
        out.extend_from_slice(&0x4654_6C67_u32.to_le_bytes()); // "glTF"
        out.extend_from_slice(&2u32.to_le_bytes()); // version 2
        out.extend_from_slice(&total_u32.to_le_bytes());
        out.extend_from_slice(&json_u32.to_le_bytes());
        out.extend_from_slice(&0x4E4F_534A_u32.to_le_bytes()); // "JSON"
        out.extend_from_slice(&json_bytes);
        out.extend_from_slice(&bin_u32.to_le_bytes());
        out.extend_from_slice(&0x004E_4942_u32.to_le_bytes()); // "BIN\0"
        out.extend_from_slice(&self.bin);
        Ok(out)
    }
}

pub(crate) fn clean_zero(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}
