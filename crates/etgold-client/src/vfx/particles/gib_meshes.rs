//! Procedural anatomical bloody stump and charred scrap meshes for player gibs (`CG_GibPlayer`).
//!
//! Used directly when the mounted VFS carries no `models/gibs/*.md3` / `.mdc` assets (e.g. vanilla
//! `pak0.pk3` / ETGold Native), and for all shredded gore scraps (`is_main_chunk == false`) so
//! gib bursts always scatter recognizable severed bloody stumps, ragged dark-crimson meat chunks,
//! and scorched black/burnt bits instead of uniform cubes.

use bevy::asset::RenderAssetUsages;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;

/// Shared procedural bloody-stump meshes and matte-wet / charred materials for ballistic gibs.
#[derive(Debug, Clone, Default)]
pub struct GibStumpMeshes {
    /// Severed thigh/shin stump: dark blood-soaked uniform trouser, ragged dark-crimson meat
    /// collar, and protruding splintered femur bone stub.
    pub leg_stump: Handle<Mesh>,
    /// Severed forearm stump: torn dark sleeve cuff, jagged clotted meat collar, and protruding
    /// splintered forearm bone stub.
    pub arm_stump: Handle<Mesh>,
    /// Severed combat boot + ragged bloody ankle stump with short protruding shinbone tip.
    pub foot_stump: Handle<Mesh>,
    /// Ragged torn torso/rib chunk: dark uniform flank, gaping dark-crimson visceral cavity, and
    /// jagged blood-stained broken rib tips.
    pub torso_stump: Handle<Mesh>,
    /// Twisted, multi-lobed dark coagulated oxblood viscera / meat mass.
    pub viscera_chunk: Handle<Mesh>,
    /// Blood- and soot-drenched fractured cranium with a ragged dark-crimson neck stump.
    pub skull_chunk: Handle<Mesh>,
    /// Craggy torn dark-crimson clotted meat scrap.
    pub meat_scrap: Handle<Mesh>,
    /// Craggy scorched black/burnt charred flesh & cloth scrap.
    pub burnt_scrap: Handle<Mesh>,
    /// Matte-damp dark gore material multiplied by linear per-vertex `ATTRIBUTE_COLOR`.
    pub flesh_material: Handle<StandardMaterial>,
    /// Dead-matte soot-blackened material for scorched/burnt scraps.
    pub charred_material: Handle<StandardMaterial>,
}

impl GibStumpMeshes {
    /// Builds all procedural bloody-stump and charred-scrap meshes and their shared materials.
    #[must_use]
    pub fn build(meshes: &mut Assets<Mesh>, materials: &mut Assets<StandardMaterial>) -> Self {
        let flesh_material = materials.add(StandardMaterial {
            base_color: Color::WHITE,
            // Low dielectric reflectance prevents sunlight specular from washing dark crimson
            // vertex colors into glossy pink under Bevy PBR.
            perceptual_roughness: 0.78,
            metallic: 0.0,
            reflectance: 0.05,
            ..default()
        });
        let charred_material = materials.add(StandardMaterial {
            base_color: Color::WHITE,
            perceptual_roughness: 0.96,
            metallic: 0.0,
            reflectance: 0.03,
            ..default()
        });
        Self {
            leg_stump: meshes.add(build_limb_stump_mesh(11, 9.2, 2.5, 2.0, 2.8, 0.72)),
            arm_stump: meshes.add(build_limb_stump_mesh(29, 7.8, 1.9, 1.45, 2.3, 0.52)),
            foot_stump: meshes.add(build_foot_stump_mesh()),
            torso_stump: meshes.add(build_torso_stump_mesh()),
            viscera_chunk: meshes.add(build_viscera_mesh()),
            skull_chunk: meshes.add(build_skull_stump_mesh()),
            meat_scrap: meshes.add(build_craggy_scrap_mesh(71, false)),
            burnt_scrap: meshes.add(build_craggy_scrap_mesh(137, true)),
            flesh_material,
            charred_material,
        }
    }

    /// Selects the anatomical procedural bloody stump mesh matching a `.gibs` model path.
    #[must_use]
    pub fn main_chunk_for_model(&self, model: &str) -> (&Handle<Mesh>, &Handle<StandardMaterial>) {
        let lower = model.to_ascii_lowercase();
        let mesh = if lower.contains("foot") || lower.contains("boot") {
            &self.foot_stump
        } else if lower.contains("leg") {
            &self.leg_stump
        } else if lower.contains("arm") || lower.contains("hand") {
            &self.arm_stump
        } else if lower.contains("abdomen") || lower.contains("torso") || lower.contains("chest") {
            &self.torso_stump
        } else if lower.contains("intestin") || lower.contains("gut") {
            &self.viscera_chunk
        } else if lower.contains("skull") || lower.contains("head") {
            &self.skull_chunk
        } else {
            &self.leg_stump
        };
        (mesh, &self.flesh_material)
    }

    /// Selects a shredded scrap mesh/material (mix of scorched black/burnt bits, dark clotted
    /// meat chunks, and small splintered bloody stumps).
    #[must_use]
    pub fn scrap_for(
        &self,
        seed: u32,
        on_fire: bool,
    ) -> (&Handle<Mesh>, &Handle<StandardMaterial>) {
        let bucket = seed % 20;
        if on_fire {
            if bucket < 14 {
                (&self.burnt_scrap, &self.charred_material)
            } else if bucket < 18 {
                (&self.meat_scrap, &self.flesh_material)
            } else {
                (&self.arm_stump, &self.flesh_material)
            }
        } else if bucket < 9 {
            (&self.burnt_scrap, &self.charred_material)
        } else if bucket < 16 {
            (&self.meat_scrap, &self.flesh_material)
        } else if bucket < 18 {
            (&self.arm_stump, &self.flesh_material)
        } else {
            (&self.leg_stump, &self.flesh_material)
        }
    }
}

/// Converts calibrated sRGB `[0..1]` into linear RGBA `[f32; 4]` for `Mesh::ATTRIBUTE_COLOR`.
#[inline]
fn srgb_lin(r: f32, g: f32, b: f32) -> [f32; 4] {
    let c = Color::srgb(r, g, b).to_linear();
    [c.red, c.green, c.blue, c.alpha]
}

/// Linearly blends two linear RGBA colors.
#[inline]
fn lerp_color(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    let t = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
        1.0,
    ]
}

// Calibrated non-pink dark gore palette (converted to linear RGBA on use).
fn cloth_dark() -> [f32; 4] {
    srgb_lin(0.105, 0.11, 0.088)
}
fn cloth_soaked() -> [f32; 4] {
    srgb_lin(0.095, 0.028, 0.022)
}
fn boot_leather() -> [f32; 4] {
    srgb_lin(0.075, 0.062, 0.052)
}
fn boot_sole() -> [f32; 4] {
    srgb_lin(0.042, 0.038, 0.036)
}
fn flesh_deep() -> [f32; 4] {
    srgb_lin(0.17, 0.013, 0.011)
}
fn flesh_tissue() -> [f32; 4] {
    srgb_lin(0.125, 0.009, 0.009)
}
fn flesh_clot() -> [f32; 4] {
    srgb_lin(0.075, 0.005, 0.005)
}
fn bone_clean() -> [f32; 4] {
    srgb_lin(0.54, 0.46, 0.36)
}
fn bone_bloodied() -> [f32; 4] {
    srgb_lin(0.24, 0.055, 0.042)
}
fn skull_stained() -> [f32; 4] {
    srgb_lin(0.36, 0.25, 0.19)
}
fn charred_black() -> [f32; 4] {
    srgb_lin(0.042, 0.036, 0.034)
}
fn charred_core() -> [f32; 4] {
    srgb_lin(0.09, 0.015, 0.010)
}

/// Deterministic pseudo-random signed float in `[-1.0, 1.0]`.
#[inline]
fn hash_signed(seed: u32) -> f32 {
    let mut x = seed.wrapping_mul(0x9E37_79B9);
    x ^= x >> 16;
    x = x.wrapping_mul(0x7FEB_352D);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846C_A68B);
    x ^= x >> 16;
    ((x & 0x00FF_FFFF) as f32 / (1u32 << 23) as f32) - 1.0
}

/// Flat-shaded triangle soup builder emitting crisp, faceted organic gore meshes with linear
/// per-vertex `ATTRIBUTE_COLOR`.
struct GoreMeshBuilder {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    colors: Vec<[f32; 4]>,
    indices: Vec<u32>,
}

impl GoreMeshBuilder {
    fn new() -> Self {
        Self {
            positions: Vec::new(),
            normals: Vec::new(),
            uvs: Vec::new(),
            colors: Vec::new(),
            indices: Vec::new(),
        }
    }

    /// Emits a flat-shaded triangle with per-vertex colors (skipping degenerate triangles).
    fn tri(&mut self, a: (Vec3, [f32; 4]), b: (Vec3, [f32; 4]), c: (Vec3, [f32; 4])) {
        let normal = (b.0 - a.0).cross(c.0 - a.0).normalize_or_zero();
        if normal == Vec3::ZERO {
            return;
        }
        let n = normal.to_array();
        let base = self.positions.len() as u32;
        self.positions
            .extend([a.0.to_array(), b.0.to_array(), c.0.to_array()]);
        self.normals.extend([n, n, n]);
        self.uvs.extend([[0.0, 0.0], [1.0, 0.0], [0.5, 1.0]]);
        self.colors.extend([a.1, b.1, c.1]);
        self.indices.extend([base, base + 1, base + 2]);
    }

    /// Emits a quad `(a, b, c, d)` split into two outward-facing triangles.
    fn quad(
        &mut self,
        a: (Vec3, [f32; 4]),
        b: (Vec3, [f32; 4]),
        c: (Vec3, [f32; 4]),
        d: (Vec3, [f32; 4]),
    ) {
        self.tri(a, b, c);
        self.tri(a, c, d);
    }

    /// Connects consecutive vertex rings into a closed tube (each ring has `sides` `(pos, color)`
    /// vertices ordered counter-clockwise when viewed from `+Y`).
    fn add_ring_tube(
        &mut self,
        rings: &[Vec<(Vec3, [f32; 4])>],
        bottom_cap: Option<(Vec3, [f32; 4])>,
        top_cap: Option<(Vec3, [f32; 4])>,
    ) {
        if rings.is_empty() {
            return;
        }
        let sides = rings[0].len();
        if sides < 3 {
            return;
        }
        for r in 0..rings.len().saturating_sub(1) {
            let r0 = &rings[r];
            let r1 = &rings[r + 1];
            for i in 0..sides {
                let j = (i + 1) % sides;
                self.quad(r0[i], r1[i], r1[j], r0[j]);
            }
        }
        if let Some(cap) = bottom_cap {
            let r0 = &rings[0];
            for i in 0..sides {
                let j = (i + 1) % sides;
                self.tri(cap, r0[i], r0[j]);
            }
        }
        if let Some(cap) = top_cap {
            let last = &rings[rings.len() - 1];
            for i in 0..sides {
                let j = (i + 1) % sides;
                self.tri(cap, last[j], last[i]);
            }
        }
    }

    /// Adds a jagged splintered bone stub oriented along `dir` starting at `base`.
    fn add_bone_stub(&mut self, base: Vec3, dir: Vec3, len: f32, radius: f32, seed: u32) {
        let up = dir.normalize_or(Vec3::Y);
        let tangent = if up.y.abs() < 0.9 {
            up.cross(Vec3::Y).normalize_or(Vec3::X)
        } else {
            up.cross(Vec3::X).normalize_or(Vec3::Z)
        };
        let bitangent = tangent.cross(up).normalize_or(Vec3::Z);
        let sides = 7usize;
        let sections = [
            (0.0_f32, 1.05_f32, bone_bloodied()),
            (0.32, 0.92, lerp_color(bone_bloodied(), bone_clean(), 0.55)),
            (0.75, 0.86, bone_clean()),
            (1.0, 0.62, lerp_color(bone_clean(), flesh_clot(), 0.15)),
        ];
        let mut rings = Vec::with_capacity(sections.len());
        for (s_idx, &(frac, r_mul, col)) in sections.iter().enumerate() {
            let mut ring = Vec::with_capacity(sides);
            for i in 0..sides {
                let ang = (i as f32 / sides as f32) * std::f32::consts::TAU;
                // Diagonal splinter break at the exposed tip.
                let tip_jagged = if s_idx == sections.len() - 1 {
                    hash_signed(seed + i as u32 * 13) * len * 0.24
                } else {
                    0.0
                };
                let jitter = hash_signed(seed + s_idx as u32 * 31 + i as u32);
                let r = radius * r_mul * (0.86 + 0.22 * jitter);
                let offset = tangent * (ang.cos() * r) + bitangent * (ang.sin() * r);
                let p = base + up * (frac * len + tip_jagged) + offset;
                ring.push((p, col));
            }
            rings.push(ring);
        }
        let marrow_cap = (base + up * (len * 0.86), flesh_clot());
        self.add_ring_tube(&rings, None, Some(marrow_cap));
    }

    /// Adds a deformed faceted organic polyhedron (for viscera, meat scraps, burnt chunks).
    fn add_deformed_blob(
        &mut self,
        center: Vec3,
        radii: Vec3,
        seed: u32,
        primary: [f32; 4],
        crevice: [f32; 4],
    ) {
        let lat_steps = 5usize;
        let lon_steps = 9usize;
        let mut rings = Vec::with_capacity(lat_steps);
        for lat in 0..lat_steps {
            let v = (lat as f32 + 1.0) / (lat_steps as f32 + 1.0);
            let phi = v * std::f32::consts::PI;
            let y_unit = -phi.cos();
            let sin_phi = phi.sin();
            let mut ring = Vec::with_capacity(lon_steps);
            for lon in 0..lon_steps {
                let theta = (lon as f32 / lon_steps as f32) * std::f32::consts::TAU;
                let n1 = hash_signed(seed + lat as u32 * 41 + lon as u32 * 7);
                let crag = 0.72
                    + 0.38 * (0.5 + 0.5 * n1)
                    + 0.14 * (theta * 3.0 + seed as f32).sin() * (phi * 2.0).sin();
                let dir = Vec3::new(sin_phi * theta.cos(), y_unit, sin_phi * theta.sin());
                let p = center + dir * radii * crag;
                let col = lerp_color(crevice, primary, (crag - 0.65) / 0.55);
                ring.push((p, col));
            }
            rings.push(ring);
        }
        let bottom = (
            center - Vec3::Y * radii.y * (0.85 + 0.2 * hash_signed(seed + 501)),
            crevice,
        );
        let top = (
            center + Vec3::Y * radii.y * (0.85 + 0.2 * hash_signed(seed + 509)),
            primary,
        );
        self.add_ring_tube(&rings, Some(bottom), Some(top));
    }

    fn finish(self) -> Mesh {
        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::RENDER_WORLD,
        );
        mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, self.positions);
        mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, self.normals);
        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, self.uvs);
        mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, self.colors);
        mesh.insert_indices(Indices::U32(self.indices));
        mesh
    }
}

/// Builds a severed bloody limb stump (leg or arm): dark blood-soaked uniform shaft, ragged torn
/// crimson meat collar at the severed upper break, recessed clotted wound cavity, and a
/// splintered protruding bone stub.
fn build_limb_stump_mesh(
    seed: u32,
    length: f32,
    top_radius: f32,
    bottom_radius: f32,
    bone_len: f32,
    bone_radius: f32,
) -> Mesh {
    let mut b = GoreMeshBuilder::new();
    let sides = 9usize;
    let half = length * 0.5;

    // Ring profile from lower severed/cuffed end (-half) up to jagged torn stump (+half).
    let profile: [(f32, f32, f32, [f32; 4]); 6] = [
        (-half, bottom_radius * 0.72, 0.14, flesh_clot()),
        (-half + length * 0.12, bottom_radius, 0.10, cloth_soaked()),
        (
            -half + length * 0.44,
            (bottom_radius + top_radius) * 0.50,
            0.08,
            cloth_dark(),
        ),
        (
            -half + length * 0.76,
            top_radius * 0.96,
            0.12,
            cloth_soaked(),
        ),
        // Jagged flared raw meat collar at the sever line.
        (half, top_radius * 1.12, 0.26, flesh_deep()),
        // Recessed inner clotted meat lip surrounding the bone socket.
        (half - length * 0.08, bone_radius * 1.15, 0.14, flesh_clot()),
    ];

    let mut rings = Vec::with_capacity(profile.len());
    for (r_idx, &(y, rad, jagged, base_col)) in profile.iter().enumerate() {
        let mut ring = Vec::with_capacity(sides);
        for i in 0..sides {
            let ang = (i as f32 / sides as f32) * std::f32::consts::TAU;
            let h_r = hash_signed(seed + r_idx as u32 * 53 + i as u32 * 11);
            let h_y = hash_signed(seed + r_idx as u32 * 79 + i as u32 * 17);
            let r = rad * (1.0 + h_r * jagged);
            let y_off = if r_idx == 4 {
                h_y * length * 0.11
            } else if r_idx == 0 {
                h_y * length * 0.06
            } else {
                0.0
            };
            // Slight organic bend along X so the limb reads as natural anatomy.
            let bend_x = ((y + half) / length - 0.5).powi(2) * top_radius * 0.45;
            let col = if r_idx == 4 && h_r < -0.15 {
                flesh_clot()
            } else if r_idx == 3 && h_r > 0.2 {
                flesh_tissue()
            } else {
                base_col
            };
            ring.push((
                Vec3::new(ang.cos() * r + bend_x, y + y_off, ang.sin() * r),
                col,
            ));
        }
        rings.push(ring);
    }

    let bottom_cap = (Vec3::new(0.0, -half - 0.35, 0.0), flesh_deep());
    let wound_socket = (Vec3::new(0.0, half - length * 0.16, 0.0), flesh_clot());
    b.add_ring_tube(&rings, Some(bottom_cap), Some(wound_socket));

    // Splintered bone jutting out of the torn bloody stump end.
    b.add_bone_stub(
        Vec3::new(0.15, half - length * 0.12, 0.05),
        Vec3::new(0.12, 1.0, -0.06),
        bone_len,
        bone_radius,
        seed + 900,
    );
    b.finish()
}

/// Builds a severed combat boot with a ragged bloody ankle stump and protruding shinbone tip.
fn build_foot_stump_mesh() -> Mesh {
    let mut b = GoreMeshBuilder::new();
    let sides = 8usize;

    // 1. Severed ankle shaft & bloody stump collar (+Y).
    let ankle_profile: [(f32, f32, [f32; 4]); 4] = [
        (0.2, 1.75, boot_leather()),
        (2.1, 1.55, cloth_soaked()),
        (3.4, 1.85, flesh_deep()),
        (3.0, 0.85, flesh_clot()),
    ];
    let mut rings = Vec::with_capacity(ankle_profile.len());
    for (r_idx, &(y, rad, col)) in ankle_profile.iter().enumerate() {
        let mut ring = Vec::with_capacity(sides);
        for i in 0..sides {
            let ang = (i as f32 / sides as f32) * std::f32::consts::TAU;
            let jit = hash_signed(311 + r_idx as u32 * 29 + i as u32 * 7);
            let r = rad * (1.0 + jit * if r_idx == 2 { 0.24 } else { 0.08 });
            let y_jit = if r_idx == 2 { jit * 0.55 } else { 0.0 };
            ring.push((
                Vec3::new(ang.cos() * r - 1.0, y + y_jit, ang.sin() * r),
                col,
            ));
        }
        rings.push(ring);
    }
    b.add_ring_tube(
        &rings,
        Some((Vec3::new(-1.0, -0.2, 0.0), boot_sole())),
        Some((Vec3::new(-1.0, 2.7, 0.0), flesh_clot())),
    );
    b.add_bone_stub(
        Vec3::new(-1.0, 2.75, 0.0),
        Vec3::new(0.08, 1.0, 0.05),
        1.9,
        0.55,
        397,
    );

    // 2. Dark weathered combat boot vamp & toe extending along +X.
    let boot_slices: [(f32, f32, f32, f32, [f32; 4]); 4] = [
        (-2.5, 1.35, -1.2, 0.85, boot_leather()),
        (-0.2, 1.55, -1.25, 1.15, boot_leather()),
        (2.4, 1.48, -1.2, 0.72, boot_leather()),
        (4.1, 1.05, -1.05, 0.15, boot_sole()),
    ];
    let mut boot_rings = Vec::with_capacity(boot_slices.len());
    for &(x, hw, y_bot, y_top, col) in &boot_slices {
        let sole_col = boot_sole();
        boot_rings.push(vec![
            (Vec3::new(x, y_bot, -hw), sole_col),
            (Vec3::new(x, y_bot, hw), sole_col),
            (Vec3::new(x, y_top, hw * 0.82), col),
            (Vec3::new(x, y_top, -hw * 0.82), col),
        ]);
    }
    // Connect boot slices along +X (rings ordered around the X axis).
    let ring_len = 4usize;
    for s in 0..boot_rings.len() - 1 {
        let r0 = &boot_rings[s];
        let r1 = &boot_rings[s + 1];
        for i in 0..ring_len {
            let j = (i + 1) % ring_len;
            b.quad(r0[i], r1[i], r1[j], r0[j]);
        }
    }
    // Cap heel (-X) and toe (+X).
    let heel = &boot_rings[0];
    b.quad(heel[0], heel[1], heel[2], heel[3]);
    let toe = &boot_rings[boot_rings.len() - 1];
    b.quad(toe[0], toe[3], toe[2], toe[1]);

    b.finish()
}

/// Builds a heavy torn torso/ribcage chunk: charred/blood-soaked uniform flank, gaping dark
/// oxblood visceral mass, and three jagged broken rib tips protruding from the rip.
fn build_torso_stump_mesh() -> Mesh {
    let mut b = GoreMeshBuilder::new();
    // Main irregular dark-red visceral torso chunk.
    b.add_deformed_blob(
        Vec3::ZERO,
        Vec3::new(3.6, 3.0, 2.7),
        419,
        flesh_deep(),
        flesh_clot(),
    );
    // Torn dark-uniform & charred flank clinging to the -X side.
    b.add_deformed_blob(
        Vec3::new(-1.8, -0.2, 0.3),
        Vec3::new(2.2, 2.7, 2.5),
        443,
        cloth_soaked(),
        charred_black(),
    );
    // Three broken curved rib stubs poking out of the torn +X/+Y cavity.
    for (idx, (offset, dir)) in [
        (Vec3::new(1.9, 1.2, -0.9), Vec3::new(0.85, 0.45, -0.25)),
        (Vec3::new(2.1, 0.1, 0.1), Vec3::new(0.92, 0.28, 0.10)),
        (Vec3::new(1.8, -1.0, 0.9), Vec3::new(0.80, 0.18, 0.42)),
    ]
    .into_iter()
    .enumerate()
    {
        b.add_bone_stub(offset, dir, 2.3, 0.34, 461 + idx as u32 * 37);
    }
    b.finish()
}

/// Builds a twisted, knotted dark-crimson viscera / meat mass.
fn build_viscera_mesh() -> Mesh {
    let mut b = GoreMeshBuilder::new();
    b.add_deformed_blob(
        Vec3::new(-1.4, 0.2, 0.4),
        Vec3::new(2.2, 1.6, 1.8),
        521,
        flesh_deep(),
        flesh_clot(),
    );
    b.add_deformed_blob(
        Vec3::new(1.1, -0.3, -0.5),
        Vec3::new(2.4, 1.5, 1.7),
        547,
        flesh_tissue(),
        flesh_clot(),
    );
    b.add_deformed_blob(
        Vec3::new(0.1, 0.7, 0.9),
        Vec3::new(1.6, 1.3, 1.4),
        571,
        flesh_clot(),
        charred_core(),
    );
    b.finish()
}

/// Builds a heavily blood- and soot-stained fractured skull with a ragged dark bloody neck stump.
fn build_skull_stump_mesh() -> Mesh {
    let mut b = GoreMeshBuilder::new();
    // Fractured cranium dome stained with dark oxblood.
    b.add_deformed_blob(
        Vec3::new(0.0, 1.2, 0.0),
        Vec3::new(2.6, 2.8, 2.9),
        613,
        skull_stained(),
        bone_bloodied(),
    );
    // Ragged torn bloody neck stump underneath.
    let sides = 8usize;
    let neck_profile: [(f32, f32, [f32; 4]); 3] = [
        (-2.2, 1.85, flesh_deep()),
        (-1.0, 1.55, flesh_clot()),
        (-0.2, 1.75, bone_bloodied()),
    ];
    let mut rings = Vec::with_capacity(neck_profile.len());
    for (r_idx, &(y, rad, col)) in neck_profile.iter().enumerate() {
        let mut ring = Vec::with_capacity(sides);
        for i in 0..sides {
            let ang = (i as f32 / sides as f32) * std::f32::consts::TAU;
            let jit = hash_signed(641 + r_idx as u32 * 23 + i as u32 * 9);
            let r = rad * (1.0 + jit * if r_idx == 0 { 0.25 } else { 0.1 });
            let y_jit = if r_idx == 0 { jit * 0.55 } else { 0.0 };
            ring.push((Vec3::new(ang.cos() * r, y + y_jit, ang.sin() * r), col));
        }
        rings.push(ring);
    }
    b.add_ring_tube(
        &rings,
        Some((Vec3::new(0.0, -2.5, 0.0), flesh_clot())),
        None,
    );
    // Severed spine stub poking from the neck base.
    b.add_bone_stub(
        Vec3::new(0.0, -1.9, -0.2),
        Vec3::new(0.05, -1.0, -0.05),
        1.4,
        0.48,
        677,
    );
    b.finish()
}

/// Builds a craggy torn gore scrap — either dark clotted crimson meat (`burnt == false`) or a
/// scorched black/burnt charred flesh & cloth chunk (`burnt == true`).
fn build_craggy_scrap_mesh(seed: u32, burnt: bool) -> Mesh {
    let mut b = GoreMeshBuilder::new();
    let (primary, crevice) = if burnt {
        (charred_core(), charred_black())
    } else {
        (flesh_deep(), flesh_clot())
    };
    b.add_deformed_blob(
        Vec3::ZERO,
        Vec3::new(2.0, 1.35, 2.2),
        seed,
        primary,
        crevice,
    );
    b.add_deformed_blob(
        Vec3::new(1.1, 0.3, -0.6),
        Vec3::new(1.25, 0.95, 1.3),
        seed + 43,
        if burnt {
            charred_black()
        } else {
            flesh_tissue()
        },
        crevice,
    );
    b.finish()
}

#[cfg(test)]
mod tests {
    use bevy::mesh::VertexAttributeValues;

    use super::*;

    #[test]
    fn procedural_bloody_stumps_and_burnt_scraps_are_valid_and_never_pink() {
        let mut meshes = Assets::<Mesh>::default();
        let mut materials = Assets::<StandardMaterial>::default();
        let kit = GibStumpMeshes::build(&mut meshes, &mut materials);

        for (label, handle) in [
            ("leg_stump", &kit.leg_stump),
            ("arm_stump", &kit.arm_stump),
            ("foot_stump", &kit.foot_stump),
            ("torso_stump", &kit.torso_stump),
            ("viscera_chunk", &kit.viscera_chunk),
            ("skull_chunk", &kit.skull_chunk),
            ("meat_scrap", &kit.meat_scrap),
            ("burnt_scrap", &kit.burnt_scrap),
        ] {
            let mesh = meshes.get(handle).expect(label);
            let Some(VertexAttributeValues::Float32x3(pos)) =
                mesh.attribute(Mesh::ATTRIBUTE_POSITION)
            else {
                panic!("{label}: missing positions");
            };
            let Some(VertexAttributeValues::Float32x4(cols)) =
                mesh.attribute(Mesh::ATTRIBUTE_COLOR)
            else {
                panic!("{label}: missing vertex colors");
            };
            assert!(pos.len() >= 24, "{label}: expected detailed geometry");
            assert_eq!(
                pos.len(),
                cols.len(),
                "{label}: vertex/color length mismatch"
            );
            assert!(
                mesh.indices().is_some_and(|idx| idx.len() >= 24),
                "{label}: missing triangle indices"
            );
            // Burnt scrap stays very dark/charred across every vertex.
            if label == "burnt_scrap" {
                assert!(
                    cols.iter()
                        .all(|c| c[0] < 0.04 && c[1] < 0.01 && c[2] < 0.01),
                    "burnt_scrap must stay dark charred black/crimson: {cols:?}"
                );
            }
            // Meat scrap never has bright/pink green+blue wash.
            if label == "meat_scrap" || label == "viscera_chunk" {
                assert!(
                    cols.iter()
                        .all(|c| c[0] < 0.04 && c[1] < 0.005 && c[2] < 0.005),
                    "{label} must stay deep dark oxblood, never pink"
                );
            }
        }

        // Model-path routing picks distinct anatomical stumps.
        assert_eq!(
            kit.main_chunk_for_model("models/gibs/leg.md3").0,
            &kit.leg_stump
        );
        assert_eq!(
            kit.main_chunk_for_model("models/gibs/forearm.md3").0,
            &kit.arm_stump
        );
        assert_eq!(
            kit.main_chunk_for_model("models/gibs/foot.md3").0,
            &kit.foot_stump
        );
        assert_eq!(
            kit.main_chunk_for_model("models/gibs/abdomen.md3").0,
            &kit.torso_stump
        );
        assert_eq!(
            kit.main_chunk_for_model("models/gibs/intestine.md3").0,
            &kit.viscera_chunk
        );
        assert_eq!(
            kit.main_chunk_for_model("models/gibs/skull.md3").0,
            &kit.skull_chunk
        );

        // Scraps include burnt black bits, dark meat scraps, and splintered mini-stumps.
        let scrap_meshes: Vec<_> = (0..20).map(|s| kit.scrap_for(s, false).0.clone()).collect();
        assert!(scrap_meshes.contains(&kit.burnt_scrap));
        assert!(scrap_meshes.contains(&kit.meat_scrap));
        assert!(scrap_meshes.contains(&kit.arm_stump) || scrap_meshes.contains(&kit.leg_stump));
    }
}
