//! Original procedural Iron Valley prop models (`.glb`): trees, bushes, rocks, enterable
//! buildings, bunkers, watchtowers and sandbag walls.
//!
//! Every model is authored in id Tech 3 Z-up, origin on the ground at the footprint centre.
//! Buildings face local `-Y` (front door) and run their ridge along local `X`. Every solid render
//! piece is paired with convex `col_*` collision geometry (see [`crate::prop_collision`]);
//! foliage canopies and bushes are non-solid.

use glam::{Vec2, Vec3};

use crate::glb::{Frustum, GeoAccum, GlbBuilder, icosphere, oriented_box_mesh};
use crate::noise::{SplitMix64, perlin2};

/// VFS directory of every generated Iron Valley prop.
pub(super) const MODEL_DIR: &str = "models/iron_valley";

/// Every generated prop archetype.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum PropKind {
    PineTall,
    PineWide,
    OakRound,
    OakSpread,
    Birch,
    BushRound,
    BushLow,
    RockBoulder,
    RockSlab,
    RockMossy,
    House,
    Cottage,
    Farmhouse,
    Barn,
    Warehouse,
    Church,
    Bunker,
    Watchtower,
    Sandbags,
}

impl PropKind {
    pub(super) const ALL: [Self; 19] = [
        Self::PineTall,
        Self::PineWide,
        Self::OakRound,
        Self::OakSpread,
        Self::Birch,
        Self::BushRound,
        Self::BushLow,
        Self::RockBoulder,
        Self::RockSlab,
        Self::RockMossy,
        Self::House,
        Self::Cottage,
        Self::Farmhouse,
        Self::Barn,
        Self::Warehouse,
        Self::Church,
        Self::Bunker,
        Self::Watchtower,
        Self::Sandbags,
    ];

    pub(super) const fn stem(self) -> &'static str {
        match self {
            Self::PineTall => "pine_tall",
            Self::PineWide => "pine_wide",
            Self::OakRound => "oak_round",
            Self::OakSpread => "oak_spread",
            Self::Birch => "birch",
            Self::BushRound => "bush_round",
            Self::BushLow => "bush_low",
            Self::RockBoulder => "rock_boulder",
            Self::RockSlab => "rock_slab",
            Self::RockMossy => "rock_mossy",
            Self::House => "house",
            Self::Cottage => "cottage",
            Self::Farmhouse => "farmhouse",
            Self::Barn => "barn",
            Self::Warehouse => "warehouse",
            Self::Church => "church",
            Self::Bunker => "bunker",
            Self::Watchtower => "watchtower",
            Self::Sandbags => "sandbags",
        }
    }

    /// LOD0 VFS path.
    pub(super) fn path(self) -> String {
        format!("{MODEL_DIR}/{}.glb", self.stem())
    }

    /// Reduced LOD1 VFS path (every prop except watchtowers and sandbag walls has one).
    pub(super) fn lod1_path(self) -> Option<String> {
        match self {
            Self::Watchtower | Self::Sandbags => None,
            _ => Some(format!("{MODEL_DIR}/{}_lod1.glb", self.stem())),
        }
    }

    pub(super) const fn is_tree(self) -> bool {
        matches!(
            self,
            Self::PineTall | Self::PineWide | Self::OakRound | Self::OakSpread | Self::Birch
        )
    }

    pub(super) const fn is_building(self) -> bool {
        matches!(
            self,
            Self::House
                | Self::Cottage
                | Self::Farmhouse
                | Self::Barn
                | Self::Warehouse
                | Self::Church
                | Self::Bunker
        )
    }

    /// Building footprint half extents (local X, local Y) including eaves.
    pub(super) fn half_footprint(self) -> Vec2 {
        match self {
            Self::House => Vec2::new(248.0, 200.0),
            Self::Cottage => Vec2::new(216.0, 184.0),
            Self::Farmhouse => Vec2::new(312.0, 216.0),
            Self::Barn => Vec2::new(344.0, 248.0),
            Self::Warehouse => Vec2::new(472.0, 280.0),
            // The bell tower extends the nave to x = -496.
            Self::Church => Vec2::new(500.0, 232.0),
            // The rear blast wall extends to y = +264.
            Self::Bunker => Vec2::new(208.0, 272.0),
            Self::Watchtower => Vec2::new(96.0, 96.0),
            Self::Sandbags => Vec2::new(136.0, 32.0),
            _ => Vec2::splat(64.0),
        }
    }
}

/// Build every prop `(vfs_path, glb_bytes)` (LOD0 and LOD1).
pub(super) fn build_prop_glbs() -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut out = Vec::new();
    for kind in PropKind::ALL {
        out.push((kind.path(), build_prop(kind, false)?));
        if let Some(lod1) = kind.lod1_path() {
            out.push((lod1, build_prop(kind, true)?));
        }
    }
    Ok(out)
}

fn build_prop(kind: PropKind, lod1: bool) -> Result<Vec<u8>, String> {
    let stem = kind.stem();
    let pb = match kind {
        PropKind::PineTall => pine(lod1, 7, 5, 300.0, 120.0),
        PropKind::PineWide => pine(lod1, 11, 4, 220.0, 150.0),
        PropKind::OakRound => broadleaf(lod1, 21, false),
        PropKind::OakSpread => broadleaf(lod1, 22, true),
        PropKind::Birch => birch(lod1),
        PropKind::BushRound => bush(lod1, 31, false),
        PropKind::BushLow => bush(lod1, 32, true),
        PropKind::RockBoulder => rock(lod1, 41, Vec3::new(96.0, 80.0, 64.0), false),
        PropKind::RockSlab => rock(lod1, 42, Vec3::new(150.0, 96.0, 46.0), false),
        PropKind::RockMossy => rock(lod1, 43, Vec3::new(112.0, 104.0, 72.0), true),
        PropKind::House => building(&house_spec(), lod1),
        PropKind::Cottage => building(&cottage_spec(), lod1),
        PropKind::Farmhouse => building(&farmhouse_spec(), lod1),
        PropKind::Barn => building(&barn_spec(), lod1),
        PropKind::Warehouse => building(&warehouse_spec(), lod1),
        PropKind::Church => church(lod1),
        PropKind::Bunker => bunker(lod1),
        PropKind::Watchtower => watchtower(),
        PropKind::Sandbags => sandbags(),
    };
    pb.finish(stem)
}

// -----------------------------------------------------------------------------
// Prop assembly helper
// -----------------------------------------------------------------------------

/// sRGB colour to a linear glTF base colour factor.
fn srgb(c: [f32; 3]) -> [f32; 4] {
    let lin = |v: f32| v.clamp(0.0, 1.0).powf(2.2);
    [lin(c[0]), lin(c[1]), lin(c[2]), 1.0]
}

struct Part {
    name: String,
    color: [f32; 4],
    metallic: f32,
    roughness: f32,
    geo: GeoAccum,
}

/// Collision piece: `(surface tag, vertices, triangles)`.
type ColPiece = (String, Vec<Vec3>, Vec<[u32; 3]>);

struct PropBuilder {
    parts: Vec<Part>,
    cols: Vec<ColPiece>,
    /// `false` for LOD1 meshes (collision only comes from the instance's LOD0 model).
    collision: bool,
}

impl PropBuilder {
    fn new() -> Self {
        Self {
            parts: Vec::new(),
            cols: Vec::new(),
            collision: true,
        }
    }

    fn mat(&mut self, name: &str, srgb_color: [f32; 3], metallic: f32, roughness: f32) -> usize {
        self.parts.push(Part {
            name: name.to_owned(),
            color: srgb(srgb_color),
            metallic,
            roughness,
            geo: GeoAccum::default(),
        });
        self.parts.len() - 1
    }

    fn geo(&mut self, m: usize) -> &mut GeoAccum {
        &mut self.parts[m].geo
    }

    fn render_box(&mut self, m: usize, lo: Vec3, hi: Vec3) {
        if (hi - lo).min_element() > 0.01 {
            self.geo(m).push_box(lo, hi);
        }
    }

    fn col_box(&mut self, tag: &str, lo: Vec3, hi: Vec3) {
        if !self.collision || (hi - lo).min_element() < 1.0 {
            return;
        }
        let axes = [Vec3::X, Vec3::Y, Vec3::Z];
        let (v, t) = oriented_box_mesh((lo + hi) * 0.5, axes, (hi - lo) * 0.5);
        self.cols.push((tag.to_owned(), v, t));
    }

    fn solid_box(&mut self, m: usize, tag: &str, lo: Vec3, hi: Vec3) {
        self.render_box(m, lo, hi);
        self.col_box(tag, lo, hi);
    }

    fn col_hull(&mut self, tag: &str, verts: Vec<Vec3>, tris: Vec<[u32; 3]>) {
        if self.collision {
            self.cols.push((tag.to_owned(), verts, tris));
        }
    }

    fn finish(self, stem: &str) -> Result<Vec<u8>, String> {
        let mut b = GlbBuilder::new();
        let mut roots = Vec::new();
        for part in &self.parts {
            if part.geo.indices.is_empty() {
                continue;
            }
            let mat = b.add_material(
                &format!("{stem}_{}", part.name),
                part.color,
                part.metallic,
                part.roughness,
            );
            let name = format!("{stem}_{}", part.name);
            let mesh = b.add_mesh(&name, &part.geo, mat)?;
            roots.push(b.add_node(&name, Some(mesh), Vec3::ZERO, Vec::new()));
        }
        for (i, (tag, verts, tris)) in self.cols.iter().enumerate() {
            let name = if tag.is_empty() {
                format!("col_{i}")
            } else {
                format!("col_{tag}_{i}")
            };
            let mesh = b.add_collision_mesh(&name, verts, tris)?;
            roots.push(b.add_node(&name, Some(mesh), Vec3::ZERO, Vec::new()));
        }
        if roots.is_empty() {
            return Err(format!("prop '{stem}' has no geometry"));
        }
        b.finish(roots)
    }
}

// -----------------------------------------------------------------------------
// Vegetation
// -----------------------------------------------------------------------------

fn trunk(pb: &mut PropBuilder, m: usize, r0: f32, r1: f32, h: f32, segments: u32) {
    pb.geo(m).push_frustum(Frustum {
        base: Vec3::new(0.0, 0.0, -24.0),
        r0,
        r1,
        height: h + 24.0,
        segments,
        phase: 0.3,
        cap_bottom: false,
        cap_top: true,
        smooth: true,
    });
}

/// Conifer: tapered trunk + stacked flat-shaded cones; `col_wood_trunk` square prism.
fn pine(lod1: bool, seed: u64, tiers: u32, trunk_h: f32, radius: f32) -> PropBuilder {
    let mut rng = SplitMix64::new(seed);
    let mut pb = PropBuilder::new();
    let bark = pb.mat("bark", [0.30, 0.22, 0.15], 0.0, 0.95);
    let needles = pb.mat("needles", [0.13, 0.27, 0.14], 0.0, 0.9);
    let needles2 = pb.mat("needles_tip", [0.18, 0.33, 0.17], 0.0, 0.9);
    let total_h = trunk_h * 1.9;
    trunk(
        &mut pb,
        bark,
        11.0,
        4.0,
        total_h * 0.92,
        if lod1 { 5 } else { 8 },
    );
    let tiers = if lod1 { 2 } else { tiers };
    let segs = if lod1 { 6 } else { 10 };
    for t in 0..tiers {
        let f = t as f32 / tiers as f32;
        let base_z = trunk_h * 0.35 + f * (total_h - trunk_h * 0.55);
        let r = radius * (1.0 - f * 0.72) * rng.range(0.9, 1.08);
        let h = (total_h - base_z) * if t + 1 == tiers { 1.0 } else { 0.62 };
        let m = if t.is_multiple_of(2) {
            needles
        } else {
            needles2
        };
        pb.geo(m).push_frustum(Frustum {
            base: Vec3::new(rng.range(-4.0, 4.0), rng.range(-4.0, 4.0), base_z),
            r0: r,
            r1: 0.0,
            height: h,
            segments: segs,
            phase: rng.range(0.0, 1.0),
            cap_bottom: true,
            cap_top: false,
            smooth: false,
        });
    }
    if !lod1 {
        pb.col_box(
            "wood_trunk",
            Vec3::new(-10.0, -10.0, -24.0),
            Vec3::new(10.0, 10.0, trunk_h),
        );
    }
    pb
}

/// Lumpy smooth-shaded canopy blob (noise-displaced icosphere).
fn blob(geo: &mut GeoAccum, center: Vec3, radius: Vec3, subdiv: u32, seed: u32) {
    let (mut verts, tris) = icosphere(subdiv);
    for v in &mut verts {
        let n = perlin2(
            v.x * 2.1 + v.z * 1.3 + seed as f32,
            v.y * 2.1 - v.z * 0.7,
            seed,
        );
        *v = center + *v * radius * (1.0 + 0.18 * n);
    }
    geo.push_smooth(&verts, &tris);
}

/// Broadleaf tree: trunk + branch stubs + clustered lumpy canopy blobs.
fn broadleaf(lod1: bool, seed: u64, spread: bool) -> PropBuilder {
    let mut rng = SplitMix64::new(seed);
    let mut pb = PropBuilder::new();
    let bark = pb.mat("bark", [0.33, 0.25, 0.18], 0.0, 0.95);
    let leaf_a = pb.mat("leaves", [0.24, 0.38, 0.13], 0.0, 0.85);
    let leaf_b = pb.mat("leaves_light", [0.33, 0.45, 0.16], 0.0, 0.85);
    let trunk_h = if spread { 170.0 } else { 210.0 };
    trunk(
        &mut pb,
        bark,
        17.0,
        10.0,
        trunk_h + 40.0,
        if lod1 { 5 } else { 8 },
    );
    let crown_z = trunk_h + if spread { 80.0 } else { 110.0 };
    let crown_r = if spread { 190.0 } else { 140.0 };
    if lod1 {
        blob(
            pb.geo(leaf_a),
            Vec3::new(0.0, 0.0, crown_z),
            Vec3::new(crown_r * 1.1, crown_r * 1.1, crown_r * 0.8),
            1,
            seed as u32,
        );
    } else {
        // Branch stubs.
        for i in 0..3 {
            let a = i as f32 * 2.1 + 0.4;
            let dir = Vec3::new(a.cos(), a.sin(), 0.0);
            let base = Vec3::new(0.0, 0.0, trunk_h - 10.0) + dir * 6.0;
            let (v, t) = oriented_box_mesh(
                base + dir * 40.0 + Vec3::Z * 30.0,
                orthonormal_from(dir * 0.8 + Vec3::Z * 0.6),
                Vec3::new(6.0, 6.0, 52.0),
            );
            pb.geo(bark).push_flat(&v, &t);
        }
        let blobs: u32 = if spread { 6 } else { 5 };
        for i in 0..blobs {
            let a = i as f32 / blobs as f32 * std::f32::consts::TAU + rng.range(-0.3, 0.3);
            let ring = if i == 0 {
                0.0
            } else {
                crown_r * rng.range(0.45, 0.62)
            };
            let c = Vec3::new(
                a.cos() * ring,
                a.sin() * ring,
                crown_z + rng.range(-30.0, 40.0) + if i == 0 { 50.0 } else { 0.0 },
            );
            let r = crown_r * rng.range(0.52, 0.68);
            let m = if i.is_multiple_of(2) { leaf_a } else { leaf_b };
            blob(pb.geo(m), c, Vec3::new(r, r, r * 0.78), 1, seed as u32 + i);
        }
        pb.col_box(
            "wood_trunk",
            Vec3::new(-15.0, -15.0, -24.0),
            Vec3::new(15.0, 15.0, trunk_h),
        );
    }
    pb
}

fn birch(lod1: bool) -> PropBuilder {
    let mut rng = SplitMix64::new(51);
    let mut pb = PropBuilder::new();
    let bark = pb.mat("bark_white", [0.82, 0.80, 0.74], 0.0, 0.8);
    let band = pb.mat("bark_band", [0.20, 0.19, 0.18], 0.0, 0.9);
    let leaves = pb.mat("leaves", [0.45, 0.58, 0.22], 0.0, 0.85);
    trunk(&mut pb, bark, 8.0, 4.0, 380.0, if lod1 { 4 } else { 7 });
    if lod1 {
        blob(
            pb.geo(leaves),
            Vec3::new(0.0, 0.0, 330.0),
            Vec3::new(90.0, 90.0, 120.0),
            1,
            5,
        );
    } else {
        for i in 0..5 {
            let z = 60.0 + i as f32 * 55.0;
            pb.render_box(band, Vec3::new(-8.6, -8.6, z), Vec3::new(8.6, 8.6, z + 5.0));
        }
        for i in 0..4u32 {
            let a = i as f32 * 1.7;
            let c = Vec3::new(a.cos() * 40.0, a.sin() * 40.0, 270.0 + i as f32 * 35.0);
            let r = rng.range(55.0, 75.0);
            blob(pb.geo(leaves), c, Vec3::new(r, r, r * 1.2), 1, 60 + i);
        }
        pb.col_box(
            "wood_trunk",
            Vec3::new(-8.0, -8.0, -24.0),
            Vec3::new(8.0, 8.0, 240.0),
        );
    }
    pb
}

/// Non-solid shrub made of a few low lumpy blobs.
fn bush(lod1: bool, seed: u64, low: bool) -> PropBuilder {
    let mut rng = SplitMix64::new(seed);
    let mut pb = PropBuilder::new();
    let a = pb.mat("leaves", [0.22, 0.34, 0.12], 0.0, 0.9);
    let b = pb.mat("leaves_dark", [0.16, 0.27, 0.10], 0.0, 0.9);
    let (n, r, h) = if low {
        (4, 44.0, 0.55)
    } else {
        (3, 40.0, 0.85)
    };
    let n: u32 = if lod1 { 1 } else { n };
    for i in 0..n {
        let ang = i as f32 * 2.3;
        let off = if lod1 { 0.0 } else { r * 0.7 };
        let c = Vec3::new(ang.cos() * off, ang.sin() * off, r * h * 0.6);
        let rr = r * if lod1 { 1.5 } else { rng.range(0.8, 1.1) };
        let m = if i.is_multiple_of(2) { a } else { b };
        blob(
            pb.geo(m),
            c,
            Vec3::new(rr, rr, rr * h),
            if lod1 { 0 } else { 1 },
            seed as u32 + i,
        );
    }
    pb
}

/// Faceted noise-displaced boulder with an optional moss cap; collision hull from the displaced
/// base icosahedron.
fn rock(lod1: bool, seed: u32, size: Vec3, mossy: bool) -> PropBuilder {
    let mut pb = PropBuilder::new();
    let stone = pb.mat(
        "stone",
        if mossy {
            [0.42, 0.42, 0.38]
        } else if seed.is_multiple_of(2) {
            [0.50, 0.46, 0.40]
        } else {
            [0.47, 0.47, 0.46]
        },
        0.0,
        0.92,
    );
    let moss = pb.mat("moss", [0.30, 0.38, 0.16], 0.0, 0.95);
    let shape = |v: Vec3| -> Vec3 {
        let s = seed as f32;
        let n = perlin2(v.x * 1.6 + s, v.y * 1.6 + v.z * 0.9, seed) * 0.6
            + perlin2(v.x * 3.7 - v.z * 1.1, v.y * 3.7 + s, seed + 7) * 0.25;
        let mut p = v * (1.0 + 0.28 * n);
        // Flatten and sink the underside.
        if p.z < -0.25 {
            p.z = -0.25 + (p.z + 0.25) * 0.35;
        }
        p * size
    };
    let (verts, tris) = icosphere(if lod1 { 1 } else { 2 });
    let verts: Vec<Vec3> = verts.into_iter().map(shape).collect();
    if mossy && !lod1 {
        let (mut up, mut side) = (Vec::new(), Vec::new());
        for t in &tris {
            let [a, b, c] = t.map(|i| verts[i as usize]);
            if (b - a).cross(c - a).normalize_or_zero().z > 0.72 {
                up.push(*t);
            } else {
                side.push(*t);
            }
        }
        pb.geo(stone).push_flat(&verts, &side);
        pb.geo(moss).push_flat(&verts, &up);
    } else {
        pb.geo(stone).push_flat(&verts, &tris);
    }
    if !lod1 {
        let (hv, ht) = icosphere(0);
        let hv: Vec<Vec3> = hv.into_iter().map(|v| shape(v) * 0.94).collect();
        pb.col_hull("rock", hv, ht);
    }
    pb
}

/// Right-handed orthonormal basis whose third axis is `dir`.
fn orthonormal_from(dir: Vec3) -> [Vec3; 3] {
    let z = dir.normalize_or_zero();
    let z = if z == Vec3::ZERO { Vec3::Z } else { z };
    let x = z.any_orthonormal_vector();
    let y = z.cross(x);
    [x, y, z]
}

// -----------------------------------------------------------------------------
// Buildings
// -----------------------------------------------------------------------------

/// Ground-floor slab top (interior floor level of storey 0).
const FLOOR0: f32 = 8.0;
/// Foundation depth below the ground plane.
const SINK: f32 = -24.0;
/// Upper floor slab thickness.
const SLAB: f32 = 16.0;

#[derive(Debug, Clone, Copy)]
enum Hole {
    Door,
    Window,
    /// Custom opening `[z0, z1]` relative to the storey floor.
    Span(f32, f32),
}

/// One vertical bay of a facade: centre along the wall, width, openings per storey.
#[derive(Debug, Clone)]
struct Bay {
    u: f32,
    width: f32,
    holes: Vec<(usize, Hole)>,
}

fn bay(u: f32, width: f32, holes: &[(usize, Hole)]) -> Bay {
    Bay {
        u,
        width,
        holes: holes.to_vec(),
    }
}

#[derive(Debug, Clone)]
struct BuildingSpec {
    /// Wall outer half extents (X along the ridge, Y front-to-back).
    half: Vec2,
    wall_t: f32,
    storeys: usize,
    /// Floor-to-floor height.
    storey_h: f32,
    /// Interior height of the top storey (floor top to wall top).
    top_h: f32,
    /// Roof pitch in degrees (`0` = flat slab).
    pitch_deg: f32,
    overhang: f32,
    wall: [f32; 3],
    roof: [f32; 3],
    trim: [f32; 3],
    floor: [f32; 3],
    plinth: [f32; 3],
    /// Bays of the front (`-Y`), back (`+Y`), left (`-X`) and right (`+X`) walls.
    facades: [Vec<Bay>; 4],
    stairs: bool,
    chimney: Option<Vec2>,
    wall_tag: &'static str,
}

fn house_spec() -> BuildingSpec {
    let w = Hole::Window;
    BuildingSpec {
        half: Vec2::new(224.0, 176.0),
        wall_t: 16.0,
        storeys: 2,
        storey_h: 160.0,
        top_h: 144.0,
        pitch_deg: 38.0,
        overhang: 20.0,
        wall: [0.80, 0.74, 0.62],
        roof: [0.56, 0.25, 0.17],
        trim: [0.30, 0.21, 0.14],
        floor: [0.45, 0.33, 0.22],
        plinth: [0.46, 0.44, 0.41],
        facades: [
            vec![
                bay(-130.0, 64.0, &[(0, w), (1, w)]),
                bay(0.0, 80.0, &[(0, Hole::Door), (1, w)]),
                bay(130.0, 64.0, &[(0, w), (1, w)]),
            ],
            vec![
                bay(-40.0, 64.0, &[(1, w)]),
                bay(130.0, 80.0, &[(0, Hole::Door), (1, w)]),
            ],
            vec![bay(0.0, 64.0, &[(0, w), (1, w)])],
            vec![bay(-40.0, 64.0, &[(0, w), (1, w)])],
        ],
        stairs: true,
        chimney: Some(Vec2::new(150.0, 60.0)),
        wall_tag: "",
    }
}

fn cottage_spec() -> BuildingSpec {
    let w = Hole::Window;
    BuildingSpec {
        half: Vec2::new(192.0, 160.0),
        wall_t: 16.0,
        storeys: 1,
        storey_h: 160.0,
        top_h: 152.0,
        pitch_deg: 42.0,
        overhang: 20.0,
        wall: [0.86, 0.84, 0.78],
        roof: [0.25, 0.26, 0.29],
        trim: [0.26, 0.20, 0.15],
        floor: [0.42, 0.31, 0.21],
        plinth: [0.44, 0.43, 0.40],
        facades: [
            vec![
                bay(-96.0, 80.0, &[(0, Hole::Door)]),
                bay(80.0, 72.0, &[(0, w)]),
            ],
            vec![bay(60.0, 64.0, &[(0, w)])],
            vec![bay(0.0, 64.0, &[(0, w)])],
            vec![bay(30.0, 80.0, &[(0, Hole::Door)])],
        ],
        stairs: false,
        chimney: Some(Vec2::new(-120.0, 40.0)),
        wall_tag: "",
    }
}

fn farmhouse_spec() -> BuildingSpec {
    let w = Hole::Window;
    BuildingSpec {
        half: Vec2::new(288.0, 192.0),
        wall_t: 16.0,
        storeys: 2,
        storey_h: 160.0,
        top_h: 144.0,
        pitch_deg: 36.0,
        overhang: 24.0,
        wall: [0.78, 0.66, 0.46],
        roof: [0.50, 0.23, 0.15],
        trim: [0.28, 0.19, 0.12],
        floor: [0.44, 0.32, 0.21],
        plinth: [0.48, 0.45, 0.40],
        facades: [
            vec![
                bay(-180.0, 64.0, &[(0, w), (1, w)]),
                bay(-60.0, 80.0, &[(0, Hole::Door), (1, w)]),
                bay(60.0, 64.0, &[(0, w), (1, w)]),
                bay(180.0, 80.0, &[(0, Hole::Door), (1, w)]),
            ],
            vec![
                bay(40.0, 64.0, &[(0, w), (1, w)]),
                bay(190.0, 80.0, &[(0, Hole::Door), (1, w)]),
            ],
            vec![bay(0.0, 64.0, &[(0, w), (1, w)])],
            vec![bay(0.0, 64.0, &[(0, w), (1, w)])],
        ],
        stairs: true,
        chimney: Some(Vec2::new(-200.0, 50.0)),
        wall_tag: "",
    }
}

fn barn_spec() -> BuildingSpec {
    let big = Hole::Span(0.0, 208.0);
    let high = Hole::Span(150.0, 200.0);
    BuildingSpec {
        half: Vec2::new(320.0, 224.0),
        wall_t: 16.0,
        storeys: 1,
        storey_h: 240.0,
        top_h: 232.0,
        pitch_deg: 40.0,
        overhang: 24.0,
        wall: [0.50, 0.22, 0.15],
        roof: [0.27, 0.27, 0.28],
        trim: [0.80, 0.76, 0.66],
        floor: [0.40, 0.34, 0.26],
        plinth: [0.42, 0.40, 0.37],
        facades: [
            vec![
                bay(-180.0, 80.0, &[(0, Hole::Door)]),
                bay(60.0, 64.0, &[(0, high)]),
            ],
            vec![
                bay(-60.0, 64.0, &[(0, high)]),
                bay(160.0, 64.0, &[(0, high)]),
            ],
            vec![bay(0.0, 192.0, &[(0, big)])],
            vec![bay(0.0, 192.0, &[(0, big)])],
        ],
        stairs: false,
        chimney: None,
        wall_tag: "wood",
    }
}

fn warehouse_spec() -> BuildingSpec {
    let high = Hole::Span(176.0, 232.0);
    BuildingSpec {
        half: Vec2::new(448.0, 256.0),
        wall_t: 24.0,
        storeys: 1,
        storey_h: 288.0,
        top_h: 280.0,
        pitch_deg: 16.0,
        overhang: 24.0,
        wall: [0.58, 0.30, 0.22],
        roof: [0.34, 0.36, 0.36],
        trim: [0.62, 0.60, 0.56],
        floor: [0.50, 0.49, 0.46],
        plinth: [0.40, 0.39, 0.37],
        facades: [
            vec![
                bay(-320.0, 80.0, &[(0, Hole::Door)]),
                bay(-160.0, 96.0, &[(0, high)]),
                bay(64.0, 256.0, &[(0, Hole::Span(0.0, 224.0))]),
                bay(288.0, 96.0, &[(0, high)]),
            ],
            vec![
                bay(-288.0, 96.0, &[(0, high)]),
                bay(0.0, 96.0, &[(0, high)]),
                bay(288.0, 80.0, &[(0, Hole::Door)]),
            ],
            vec![bay(0.0, 160.0, &[(0, Hole::Span(0.0, 176.0))])],
            vec![
                bay(-80.0, 96.0, &[(0, high)]),
                bay(120.0, 80.0, &[(0, Hole::Door)]),
            ],
        ],
        stairs: false,
        chimney: None,
        wall_tag: "",
    }
}

fn hole_z(hole: Hole, floor: f32) -> (f32, f32) {
    match hole {
        Hole::Door => (floor, floor + 112.0),
        Hole::Window => (floor + 44.0, floor + 112.0),
        Hole::Span(a, b) => (floor + a, floor + b),
    }
}

/// Map wall-space `(u, t, z)` to building-local `(x, y, z)`.
fn wall_point(along_x: bool, u: f32, t: f32, z: f32) -> Vec3 {
    if along_x {
        Vec3::new(u, t, z)
    } else {
        Vec3::new(t, u, z)
    }
}

/// A straight wall slab `u0..u1` x `t0..t1` x `z0..z1` with rectangular openings decomposed into
/// convex boxes (render + `col_*`), plus timber lintels / sills (render only, protruding).
#[allow(clippy::too_many_arguments)]
fn wall_with_openings(
    pb: &mut PropBuilder,
    mats: (usize, usize),
    tag: &str,
    along_x: bool,
    (u0, u1): (f32, f32),
    (t0, t1): (f32, f32),
    (z0, z1): (f32, f32),
    openings: &[(f32, f32, f32, f32)],
    lod1: bool,
) {
    let (m_wall, m_trim) = mats;
    let openings: Vec<(f32, f32, f32, f32)> = if lod1 { Vec::new() } else { openings.to_vec() };
    let mut cuts: Vec<f32> = vec![u0, u1];
    for o in &openings {
        cuts.push(o.0.clamp(u0, u1));
        cuts.push(o.1.clamp(u0, u1));
    }
    cuts.sort_by(f32::total_cmp);
    cuts.dedup_by(|a, b| (*a - *b).abs() < 0.5);
    let boxed = |pb: &mut PropBuilder, a: f32, b: f32, za: f32, zb: f32| {
        if b - a < 0.5 || zb - za < 0.5 {
            return;
        }
        let lo = wall_point(along_x, a, t0, za);
        let hi = wall_point(along_x, b, t1, zb);
        pb.solid_box(m_wall, tag, lo.min(hi), lo.max(hi));
    };
    for w in cuts.windows(2) {
        let (a, b) = (w[0], w[1]);
        let mid = (a + b) * 0.5;
        let mut covering: Vec<(f32, f32)> = openings
            .iter()
            .filter(|o| o.0 <= mid && o.1 >= mid)
            .map(|o| (o.2.max(z0), o.3.min(z1)))
            .collect();
        covering.sort_by(|p, q| p.0.total_cmp(&q.0));
        let mut z = z0;
        for (oz0, oz1) in covering {
            boxed(pb, a, b, z, oz0);
            z = z.max(oz1);
        }
        boxed(pb, a, b, z, z1);
    }
    // Decorative timber lintels and sills.
    for &(a, b, oz0, oz1) in &openings {
        let lo = wall_point(along_x, a - 8.0, t0 - 2.0, oz1);
        let hi = wall_point(along_x, b + 8.0, t1 + 2.0, oz1 + 12.0);
        pb.render_box(m_trim, lo.min(hi), lo.max(hi));
        if oz0 > z0 + 20.0 {
            let lo = wall_point(along_x, a - 4.0, t0 - 4.0, oz0 - 6.0);
            let hi = wall_point(along_x, b + 4.0, t1 + 4.0, oz0);
            pb.render_box(m_trim, lo.min(hi), lo.max(hi));
        }
    }
}

/// Generic enterable building: plinth, perimeter walls with doorways and windows, floor slabs,
/// optional stair ramp to an upper storey, gable roof (or flat slab), chimney.
fn building(spec: &BuildingSpec, lod1: bool) -> PropBuilder {
    let mut pb = PropBuilder::new();
    pb.collision = !lod1;
    let m_wall = pb.mat("walls", spec.wall, 0.0, 0.9);
    let m_trim = pb.mat("timber", spec.trim, 0.0, 0.85);
    let m_floor = pb.mat("floor", spec.floor, 0.0, 0.85);
    let m_roof = pb.mat("roof", spec.roof, 0.0, 0.8);
    let m_plinth = pb.mat("plinth", spec.plinth, 0.0, 0.95);
    let a = spec.half.x;
    let b = spec.half.y;
    let t = spec.wall_t;
    let tag = spec.wall_tag;
    let floors: Vec<f32> = (0..spec.storeys)
        .map(|k| FLOOR0 + k as f32 * spec.storey_h)
        .collect();
    let z_top = floors[spec.storeys - 1] + spec.top_h;

    // Openings per facade in absolute z.
    let openings = |bays: &[Bay]| -> Vec<(f32, f32, f32, f32)> {
        let mut out = Vec::new();
        for bay in bays {
            for &(storey, hole) in &bay.holes {
                if storey < floors.len() {
                    let (z0, z1) = hole_z(hole, floors[storey]);
                    out.push((bay.u - bay.width * 0.5, bay.u + bay.width * 0.5, z0, z1));
                }
            }
        }
        out
    };
    let mats = (m_wall, m_trim);
    // Front (-Y) and back (+Y) walls span the full width; side walls fit between them.
    wall_with_openings(
        &mut pb,
        mats,
        tag,
        true,
        (-a, a),
        (-b, -b + t),
        (SINK, z_top),
        &openings(&spec.facades[0]),
        lod1,
    );
    wall_with_openings(
        &mut pb,
        mats,
        tag,
        true,
        (-a, a),
        (b - t, b),
        (SINK, z_top),
        &openings(&spec.facades[1]),
        lod1,
    );
    wall_with_openings(
        &mut pb,
        mats,
        tag,
        false,
        (-b + t, b - t),
        (-a, -a + t),
        (SINK, z_top),
        &openings(&spec.facades[2]),
        lod1,
    );
    wall_with_openings(
        &mut pb,
        mats,
        tag,
        false,
        (-b + t, b - t),
        (a - t, a),
        (SINK, z_top),
        &openings(&spec.facades[3]),
        lod1,
    );

    // Stone plinth band (render only, slightly proud of the walls).
    if !lod1 {
        let pz = FLOOR0 + 2.0;
        for (lo, hi) in [
            (
                Vec3::new(-a - 3.0, -b - 3.0, SINK),
                Vec3::new(a + 3.0, -b + 4.0, pz),
            ),
            (
                Vec3::new(-a - 3.0, b - 4.0, SINK),
                Vec3::new(a + 3.0, b + 3.0, pz),
            ),
            (Vec3::new(-a - 3.0, -b, SINK), Vec3::new(-a + 4.0, b, pz)),
            (Vec3::new(a - 4.0, -b, SINK), Vec3::new(a + 3.0, b, pz)),
        ] {
            pb.render_box(m_plinth, lo, hi);
        }
        // Corner posts.
        for (sx, sy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
            let c = Vec2::new(sx * (a - 6.0), sy * (b - 6.0));
            pb.render_box(
                m_trim,
                Vec3::new(c.x - 9.0, c.y - 9.0, 20.0),
                Vec3::new(c.x + 9.0, c.y + 9.0, z_top),
            );
        }
    }

    // Interior floor slabs.
    let ix0 = -a + t;
    let ix1 = a - t;
    let iy0 = -b + t;
    let iy1 = b - t;
    pb.solid_box(
        m_floor,
        "wood",
        Vec3::new(ix0, iy0, SINK),
        Vec3::new(ix1, iy1, FLOOR0),
    );
    if spec.storeys > 1 && !lod1 {
        let f1 = floors[1];
        let stair_w = 72.0;
        let sx0 = ix0 + 24.0;
        let run = 24.0;
        let steps = ((f1 - FLOOR0) / 16.0).round().max(1.0) as usize;
        let sx1 = sx0 + run * steps as f32;
        let sy0 = iy1 - stair_w;
        if spec.stairs {
            // Upper slab with a stairwell hole over the upper part of the flight.
            let hx0 = sx0 + 48.0;
            let hx1 = sx1 + 8.0;
            let hy0 = sy0 - 8.0;
            pb.solid_box(
                m_floor,
                "wood",
                Vec3::new(ix0, iy0, f1 - SLAB),
                Vec3::new(ix1, hy0, f1),
            );
            pb.solid_box(
                m_floor,
                "wood",
                Vec3::new(ix0, hy0, f1 - SLAB),
                Vec3::new(hx0, iy1, f1),
            );
            pb.solid_box(
                m_floor,
                "wood",
                Vec3::new(hx1, hy0, f1 - SLAB),
                Vec3::new(ix1, iy1, f1),
            );
            // Rendered steps (rise 16, run 24) with a single walkable ramp hull.
            for i in 0..steps {
                let x = sx0 + run * i as f32;
                pb.render_box(
                    m_trim,
                    Vec3::new(x, sy0, FLOOR0),
                    Vec3::new(x + run, iy1, FLOOR0 + 16.0 * (i + 1) as f32),
                );
            }
            let profile = [
                Vec2::new(sx0, FLOOR0),
                Vec2::new(sx0, FLOOR0 + 16.0),
                Vec2::new(sx1 - run, f1),
                Vec2::new(sx1, f1),
                Vec2::new(sx1, FLOOR0),
            ];
            let mut verts = Vec::new();
            for y in [sy0, iy1] {
                for p in profile {
                    verts.push(Vec3::new(p.x, y, p.y));
                }
            }
            let tris = prism_tris(profile.len() as u32);
            pb.col_hull("wood_stairs", verts, tris);
        } else {
            pb.solid_box(
                m_floor,
                "wood",
                Vec3::new(ix0, iy0, f1 - SLAB),
                Vec3::new(ix1, iy1, f1),
            );
        }
    }

    // Roof.
    if spec.pitch_deg <= 0.5 {
        pb.solid_box(
            m_roof,
            "",
            Vec3::new(-a - spec.overhang, -b - spec.overhang, z_top),
            Vec3::new(a + spec.overhang, b + spec.overhang, z_top + 24.0),
        );
    } else {
        gable_roof(&mut pb, m_roof, m_wall, spec, z_top, lod1);
    }
    if let Some(c) = spec.chimney
        && !lod1
    {
        let tan = spec.pitch_deg.to_radians().tan();
        let top = z_top + b * tan + 40.0;
        pb.solid_box(
            m_plinth,
            "",
            Vec3::new(c.x - 20.0, c.y - 20.0, z_top - 8.0),
            Vec3::new(c.x + 20.0, c.y + 20.0, top),
        );
    }
    pb
}

/// Triangles of a prism whose `n`-gon profile is repeated twice (front loop then back loop).
fn prism_tris(n: u32) -> Vec<[u32; 3]> {
    let mut tris = Vec::new();
    for i in 1..n - 1 {
        tris.push([0, i, i + 1]);
        tris.push([n, n + i + 1, n + i]);
    }
    for i in 0..n {
        let j = (i + 1) % n;
        tris.push([i, j, n + j]);
        tris.push([i, n + j, n + i]);
    }
    tris
}

/// Gable roof along local X: two sloped slabs + ridge cap + wall-coloured gable triangles +
/// ceiling slab (render), one solid triangular prism (`col_roof_*`).
fn gable_roof(
    pb: &mut PropBuilder,
    m_roof: usize,
    m_wall: usize,
    spec: &BuildingSpec,
    z_top: f32,
    lod1: bool,
) {
    let a = spec.half.x;
    let b = spec.half.y;
    let o = spec.overhang;
    let tan = spec.pitch_deg.to_radians().tan();
    let ridge = z_top + b * tan;
    let eave_z = z_top - o * tan;
    let th = 10.0;
    for side in [-1.0f32, 1.0] {
        // Outer slope surface from the eave (y = side*(b+o), eave_z) up to the ridge (0, ridge).
        let eave = Vec3::new(0.0, side * (b + o), eave_z);
        let top = Vec3::new(0.0, 0.0, ridge);
        let down = (eave - top).normalize();
        let (sin_p, cos_p) = spec.pitch_deg.to_radians().sin_cos();
        let n = Vec3::new(0.0, side * sin_p, cos_p);
        let center = (eave + top) * 0.5 - n * (th * 0.5);
        let half = Vec3::new(a + o, (eave - top).length() * 0.5, th * 0.5);
        // Basis: X along the ridge, Y down-slope, Z = slope normal (right-handed for side=+1).
        let axes = if side > 0.0 {
            [Vec3::X, down, n]
        } else {
            [Vec3::NEG_X, down, n]
        };
        pb.geo(m_roof).push_oriented_box(center, axes, half);
    }
    if !lod1 {
        pb.render_box(
            m_roof,
            Vec3::new(-a - o - 4.0, -10.0, ridge - 6.0),
            Vec3::new(a + o + 4.0, 10.0, ridge + 10.0),
        );
    }
    // Gable triangles (wall material) at both ends, tucked 6 units under the roof surface so
    // their sloped edges stay inside the roof slabs.
    for x in [-a, a - spec.wall_t] {
        let (zb, zr) = (z_top - 6.0, ridge - 6.0);
        let v = [
            Vec3::new(x, -b, zb),
            Vec3::new(x, b, zb),
            Vec3::new(x, 0.0, zr),
            Vec3::new(x + spec.wall_t, -b, zb),
            Vec3::new(x + spec.wall_t, b, zb),
            Vec3::new(x + spec.wall_t, 0.0, zr),
        ];
        pb.geo(m_wall).push_flat(&v, &prism_tris_outward(&v));
    }
    // Ceiling under the attic.
    pb.render_box(
        m_wall,
        Vec3::new(-a + spec.wall_t, -b + spec.wall_t, z_top - 8.0),
        Vec3::new(a - spec.wall_t, b - spec.wall_t, z_top),
    );
    // Solid attic prism matching the outer roof slope, base at the ceiling underside.
    let base_z = z_top - 8.0;
    let y_base = (b + o) - (base_z - eave_z).max(0.0) / tan.max(1e-3);
    let mut verts = Vec::new();
    for x in [-a - o, a + o] {
        verts.push(Vec3::new(x, -y_base, base_z));
        verts.push(Vec3::new(x, y_base, base_z));
        verts.push(Vec3::new(x, 0.0, ridge));
    }
    let tris = prism_tris_outward(&verts);
    pb.col_hull("roof", verts, tris);
}

/// Outward-wound triangles for a convex 6-vertex triangular prism (two triangle loops).
fn prism_tris_outward(v: &[Vec3]) -> Vec<[u32; 3]> {
    let center = v.iter().copied().sum::<Vec3>() / v.len() as f32;
    let raw = [
        [0u32, 1, 2],
        [3, 4, 5],
        [0, 1, 4],
        [0, 4, 3],
        [1, 2, 5],
        [1, 5, 4],
        [2, 0, 3],
        [2, 3, 5],
    ];
    raw.iter()
        .map(|&[i, j, k]| {
            let (a, b, c) = (v[i as usize], v[j as usize], v[k as usize]);
            if (b - a).cross(c - a).dot((a + b + c) / 3.0 - center) < 0.0 {
                [i, k, j]
            } else {
                [i, j, k]
            }
        })
        .collect()
}

/// Village church: enterable nave with tall windows and a solid bell tower with a spire.
fn church(lod1: bool) -> PropBuilder {
    let tall = Hole::Span(70.0, 230.0);
    let spec = BuildingSpec {
        half: Vec2::new(320.0, 192.0),
        wall_t: 24.0,
        storeys: 1,
        storey_h: 320.0,
        top_h: 312.0,
        pitch_deg: 45.0,
        overhang: 16.0,
        wall: [0.74, 0.71, 0.64],
        roof: [0.27, 0.29, 0.32],
        trim: [0.52, 0.49, 0.44],
        floor: [0.47, 0.45, 0.42],
        plinth: [0.42, 0.40, 0.37],
        facades: [
            vec![
                bay(-200.0, 48.0, &[(0, tall)]),
                bay(-60.0, 48.0, &[(0, tall)]),
                bay(80.0, 48.0, &[(0, tall)]),
                bay(220.0, 80.0, &[(0, Hole::Door)]),
            ],
            vec![
                bay(-200.0, 48.0, &[(0, tall)]),
                bay(-60.0, 48.0, &[(0, tall)]),
                bay(80.0, 48.0, &[(0, tall)]),
                bay(220.0, 48.0, &[(0, tall)]),
            ],
            // The bell tower closes the west (-X) gable.
            Vec::new(),
            vec![bay(0.0, 64.0, &[(0, tall)])],
        ],
        stairs: false,
        chimney: None,
        wall_tag: "",
    };
    let mut pb = building(&spec, lod1);
    // Bell tower attached to the west gable (outside the nave's -X wall).
    let stone = pb.mat("tower", [0.70, 0.67, 0.60], 0.0, 0.92);
    let spire = pb.mat("spire", [0.24, 0.27, 0.30], 0.3, 0.6);
    let (x0, x1, h) = (-320.0 - 176.0, -320.0, 640.0);
    pb.solid_box(
        stone,
        "",
        Vec3::new(x0, -88.0, SINK),
        Vec3::new(x1, 88.0, h),
    );
    if !lod1 {
        // Belfry openings rendered as dark recesses on the three free faces.
        let dark = pb.mat("belfry", [0.10, 0.10, 0.11], 0.0, 0.9);
        let (bz0, bz1) = (520.0, 600.0);
        for (lo, hi) in [
            (
                Vec3::new(x0 - 2.0, -32.0, bz0),
                Vec3::new(x0 + 1.0, 32.0, bz1),
            ),
            (
                Vec3::new(x0 + 56.0, -90.0, bz0),
                Vec3::new(x1 - 56.0, -87.0, bz1),
            ),
            (
                Vec3::new(x0 + 56.0, 87.0, bz0),
                Vec3::new(x1 - 56.0, 90.0, bz1),
            ),
        ] {
            pb.render_box(dark, lo, hi);
        }
    }
    let c = Vec3::new((x0 + x1) * 0.5, 0.0, h);
    let verts = vec![
        c + Vec3::new(-100.0, -100.0, 0.0),
        c + Vec3::new(100.0, -100.0, 0.0),
        c + Vec3::new(100.0, 100.0, 0.0),
        c + Vec3::new(-100.0, 100.0, 0.0),
        c + Vec3::new(0.0, 0.0, 300.0),
    ];
    let tris = vec![
        [0, 1, 4],
        [1, 2, 4],
        [2, 3, 4],
        [3, 0, 4],
        [0, 3, 2],
        [0, 2, 1],
    ];
    pb.geo(spire).push_flat(&verts, &tris);
    pb.col_hull("metal_spire", verts, tris);
    pb
}

/// Concrete bunker: thick walls, front firing slits, rear entrance behind a blast wall.
fn bunker(lod1: bool) -> PropBuilder {
    let slit = Hole::Span(56.0, 84.0);
    let spec = BuildingSpec {
        half: Vec2::new(192.0, 160.0),
        wall_t: 40.0,
        storeys: 1,
        storey_h: 128.0,
        top_h: 112.0,
        pitch_deg: 0.0,
        overhang: 16.0,
        wall: [0.55, 0.54, 0.50],
        roof: [0.48, 0.47, 0.44],
        trim: [0.36, 0.36, 0.34],
        floor: [0.42, 0.41, 0.38],
        plinth: [0.40, 0.39, 0.36],
        facades: [
            vec![
                bay(-90.0, 120.0, &[(0, slit)]),
                bay(90.0, 120.0, &[(0, slit)]),
            ],
            vec![bay(-100.0, 80.0, &[(0, Hole::Span(0.0, 104.0))])],
            vec![bay(0.0, 96.0, &[(0, slit)])],
            vec![bay(0.0, 96.0, &[(0, slit)])],
        ],
        stairs: false,
        chimney: None,
        wall_tag: "",
    };
    let mut pb = building(&spec, lod1);
    let concrete = pb.mat("blast_wall", [0.52, 0.51, 0.47], 0.0, 0.95);
    // Blast wall shielding the rear doorway (gap on the +X side to walk around).
    pb.solid_box(
        concrete,
        "",
        Vec3::new(-192.0, 232.0, SINK),
        Vec3::new(-8.0, 264.0, 112.0),
    );
    pb.solid_box(
        concrete,
        "",
        Vec3::new(-192.0, 160.0, SINK),
        Vec3::new(-160.0, 232.0, 112.0),
    );
    pb
}

/// Timber watchtower: four legs, platform with hatch, climbable `col_ladder`, parapet, roof.
fn watchtower() -> PropBuilder {
    let mut pb = PropBuilder::new();
    let wood = pb.mat("timber", [0.36, 0.27, 0.18], 0.0, 0.9);
    let plank = pb.mat("planks", [0.46, 0.36, 0.24], 0.0, 0.9);
    let roof = pb.mat("roof", [0.24, 0.26, 0.22], 0.0, 0.85);
    let deck = 256.0;
    for (sx, sy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
        let c = Vec2::new(sx * 72.0, sy * 72.0);
        pb.solid_box(
            wood,
            "wood",
            Vec3::new(c.x - 8.0, c.y - 8.0, SINK),
            Vec3::new(c.x + 8.0, c.y + 8.0, deck + 120.0),
        );
    }
    // Cross braces (render only).
    for y in [-72.0f32, 72.0] {
        pb.render_box(
            wood,
            Vec3::new(-72.0, y - 3.0, 110.0),
            Vec3::new(72.0, y + 3.0, 122.0),
        );
    }
    // Platform with a hatch over the ladder (x -32..32, y -64..-8).
    let (z0, z1) = (deck - 12.0, deck);
    pb.solid_box(
        plank,
        "wood",
        Vec3::new(-88.0, -88.0, z0),
        Vec3::new(88.0, -64.0, z1),
    );
    pb.solid_box(
        plank,
        "wood",
        Vec3::new(-88.0, -8.0, z0),
        Vec3::new(88.0, 88.0, z1),
    );
    pb.solid_box(
        plank,
        "wood",
        Vec3::new(-88.0, -64.0, z0),
        Vec3::new(-32.0, -8.0, z1),
    );
    pb.solid_box(
        plank,
        "wood",
        Vec3::new(32.0, -64.0, z0),
        Vec3::new(88.0, -8.0, z1),
    );
    // Parapet planks (waist high).
    for (lo, hi) in [
        (
            Vec3::new(-88.0, -88.0, z1),
            Vec3::new(88.0, -80.0, z1 + 44.0),
        ),
        (Vec3::new(-88.0, 80.0, z1), Vec3::new(88.0, 88.0, z1 + 44.0)),
        (
            Vec3::new(-88.0, -80.0, z1),
            Vec3::new(-80.0, 80.0, z1 + 44.0),
        ),
        (Vec3::new(80.0, -80.0, z1), Vec3::new(88.0, 80.0, z1 + 44.0)),
    ] {
        pb.solid_box(plank, "wood", lo, hi);
    }
    // Ladder: rails + rungs rendered, one climbable collision slab.
    for x in [-22.0f32, 18.0] {
        pb.render_box(
            wood,
            Vec3::new(x, -64.0, 0.0),
            Vec3::new(x + 4.0, -58.0, deck + 48.0),
        );
    }
    let mut z = 16.0;
    while z < deck + 40.0 {
        pb.render_box(
            wood,
            Vec3::new(-22.0, -63.0, z),
            Vec3::new(22.0, -59.0, z + 3.0),
        );
        z += 16.0;
    }
    pb.col_box(
        "ladder",
        Vec3::new(-24.0, -66.0, 0.0),
        Vec3::new(24.0, -58.0, deck + 48.0),
    );
    // Pyramid roof.
    let base = deck + 120.0;
    let verts = vec![
        Vec3::new(-100.0, -100.0, base),
        Vec3::new(100.0, -100.0, base),
        Vec3::new(100.0, 100.0, base),
        Vec3::new(-100.0, 100.0, base),
        Vec3::new(0.0, 0.0, base + 70.0),
    ];
    let tris = vec![
        [0, 1, 4],
        [1, 2, 4],
        [2, 3, 4],
        [3, 0, 4],
        [0, 3, 2],
        [0, 2, 1],
    ];
    pb.geo(roof).push_flat(&verts, &tris);
    pb.col_hull("wood_roof", verts, tris);
    pb
}

/// Curved-ish sandbag breastwork: staggered lumpy bags, one solid collision box.
fn sandbags() -> PropBuilder {
    let mut rng = SplitMix64::new(77);
    let mut pb = PropBuilder::new();
    let bag = pb.mat("burlap", [0.56, 0.50, 0.38], 0.0, 0.95);
    let bag2 = pb.mat("burlap_dark", [0.47, 0.42, 0.32], 0.0, 0.95);
    for row in 0..4 {
        let z = -8.0 + row as f32 * 14.0;
        let offset = if row % 2 == 0 { 0.0 } else { 18.0 };
        let mut x = -128.0 + offset;
        while x < 120.0 {
            let len = rng.range(30.0, 38.0);
            let yaw = rng.range(-0.08, 0.08);
            let fwd = Vec3::new(yaw.cos(), yaw.sin(), 0.0);
            let m = if (row + (x as i32 / 36)) % 2 == 0 {
                bag
            } else {
                bag2
            };
            pb.geo(m).push_oriented_box(
                Vec3::new(x + len * 0.5, rng.range(-3.0, 3.0), z + 7.0),
                [fwd, Vec3::Z.cross(fwd), Vec3::Z],
                Vec3::new(len * 0.5, 20.0 - row as f32 * 2.0, 7.5),
            );
            x += len + 1.0;
        }
    }
    pb.col_box(
        "",
        Vec3::new(-128.0, -22.0, -16.0),
        Vec3::new(128.0, 22.0, 48.0),
    );
    pb
}

#[cfg(test)]
mod tests {
    use etgold_models::{GlbLimits, GlbScene};

    use super::*;
    use crate::prop_collision::collision_hulls_from_glb;

    #[test]
    fn every_prop_parses_and_solid_props_have_collision() {
        for (path, bytes) in build_prop_glbs().expect("props") {
            let scene = GlbScene::from_bytes(&bytes, &GlbLimits::runtime_prop())
                .unwrap_or_else(|e| panic!("{path}: {e}"));
            let tris: usize = scene.primitives.iter().map(|p| p.indices.len() / 3).sum();
            assert!(tris > 0 && tris < 20_000, "{path}: {tris} triangles");
            let hulls = collision_hulls_from_glb(&bytes).expect("hulls");
            let lod1 = path.ends_with("_lod1.glb");
            let bush = path.contains("bush");
            assert_eq!(
                hulls.is_empty(),
                lod1 || bush,
                "{path}: {} hulls",
                hulls.len()
            );
        }
    }
}
