//! Procedural Iron Valley prop models (`.glb`) dressed in stock W:ET textures (#138): leaf-card
//! trees and bushes, rocks, enterable buildings, bunkers and watchtowers.
//!
//! Geometry is original; every glTF material is *named* after a stock Q3 shader / texture
//! (`textures/town_wall/town_c38a`, `models/mapobjects/tree_temperate_sd/leaves_temperate1`)
//! that the ETGold client resolves from the always-mounted `pak0.pk3`, with world-aligned UVs at
//! ET's usual texel density (see [`super::stock`]). No image data is bundled.
//!
//! Every model is authored in id Tech 3 Z-up, origin on the ground at the footprint centre.
//! Buildings face local `-Y` (front door) and run their ridge along local `X`. Every solid render
//! piece is paired with convex `col_*` collision geometry (see [`crate::prop_collision`]);
//! foliage canopies and bushes are non-solid. Sandbag walls use the stock
//! `sandbag1_45.md3` (see [`PropKind::stock_model`]).

use glam::{Vec2, Vec3};

use super::stock::{self, StockModel, StockTex};
use crate::glb::{GeoAccum, GlbBuilder, icosphere, oriented_box_mesh};
use crate::noise::{SplitMix64, perlin2};

/// VFS directory of every generated Iron Valley prop.
pub(super) const MODEL_DIR: &str = "models/iron_valley";

/// Every generated prop archetype.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum PropKind {
    TreeTall,
    TreeWide,
    TreeRound,
    TreeLarge,
    TreeSlim,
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
        Self::TreeTall,
        Self::TreeWide,
        Self::TreeRound,
        Self::TreeLarge,
        Self::TreeSlim,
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
            Self::TreeTall => "tree_tall",
            Self::TreeWide => "tree_wide",
            Self::TreeRound => "tree_round",
            Self::TreeLarge => "tree_large",
            Self::TreeSlim => "tree_slim",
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

    /// Stock model drawn instead of a generated `.glb` (sandbag walls).
    pub(super) const fn stock_model(self) -> Option<StockModel> {
        match self {
            Self::Sandbags => Some(stock::SANDBAGS),
            _ => None,
        }
    }

    /// LOD0 VFS path (the stock model path for [`Self::stock_model`] kinds).
    pub(super) fn path(self) -> String {
        match self.stock_model() {
            Some(m) => m.path.to_owned(),
            None => format!("{MODEL_DIR}/{}.glb", self.stem()),
        }
    }

    /// Reduced LOD1 VFS path (every generated prop except watchtowers has one).
    pub(super) fn lod1_path(self) -> Option<String> {
        match self {
            Self::Watchtower | Self::Sandbags => None,
            _ => Some(format!("{MODEL_DIR}/{}_lod1.glb", self.stem())),
        }
    }

    pub(super) const fn is_tree(self) -> bool {
        matches!(
            self,
            Self::TreeTall | Self::TreeWide | Self::TreeRound | Self::TreeLarge | Self::TreeSlim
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

/// Build every generated prop `(vfs_path, glb_bytes)` (LOD0 and LOD1).
pub(super) fn build_prop_glbs() -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut out = Vec::new();
    for kind in PropKind::ALL {
        if kind.stock_model().is_some() {
            continue;
        }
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
        PropKind::TreeTall => card_tree(lod1, stock::LEAVES_BROAD, 460.0, 1.0, 11),
        PropKind::TreeWide => card_tree(lod1, stock::LEAVES_DENSE, 380.0, 1.1, 12),
        PropKind::TreeRound => card_tree(lod1, stock::LEAVES_DENSE, 300.0, 1.0, 21),
        PropKind::TreeLarge => card_tree(lod1, stock::LEAVES_BROAD, 560.0, 1.15, 22),
        PropKind::TreeSlim => card_tree(lod1, stock::LEAVES_SLIM, 440.0, 1.0, 51),
        PropKind::BushRound => card_bush(lod1, stock::LEAVES_DENSE, 120.0, 31),
        PropKind::BushLow => card_bush(lod1, stock::GRASS_TUFT, 64.0, 32),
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
        PropKind::Sandbags => return Err("sandbag walls use the stock sandbag model".to_owned()),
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

/// Brightening of stock texture averages for the far-field base colour factor (ET textures are
/// authored dark for overbright lightmaps).
const STOCK_FACTOR_GAIN: f32 = 1.6;

struct Part {
    /// Stock Q3 shader / texture name, used verbatim as the glTF material name.
    shader: &'static str,
    color: [f32; 4],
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

    /// Material slot wearing stock texture `t` with world-aligned UVs at `scale` times ET's
    /// usual texel density (reuses an existing slot of the same texture and scale).
    fn tex(&mut self, t: StockTex, scale: f32) -> usize {
        let units = t.repeat_units(scale);
        if let Some(i) = self
            .parts
            .iter()
            .position(|p| p.shader == t.shader && p.geo.uv_scale == Some(units))
        {
            return i;
        }
        self.parts.push(Part {
            shader: t.shader,
            color: srgb(t.avg.map(|c| c * STOCK_FACTOR_GAIN)),
            geo: GeoAccum::with_uv_scale(units),
        });
        self.parts.len() - 1
    }

    /// Material slot wearing stock texture `t` with explicit per-vertex UVs (cards).
    fn card_tex(&mut self, t: StockTex) -> usize {
        if let Some(i) = self
            .parts
            .iter()
            .position(|p| p.shader == t.shader && p.geo.uv_scale.is_none())
        {
            return i;
        }
        self.parts.push(Part {
            shader: t.shader,
            color: srgb(t.avg.map(|c| c * STOCK_FACTOR_GAIN)),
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
        for (i, part) in self.parts.iter().enumerate() {
            if part.geo.indices.is_empty() {
                continue;
            }
            let mat = b.add_material(part.shader, part.color, 0.0, 0.9);
            let name = format!("{stem}_{i}");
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

/// One vertical double-sided card: `width` wide, `height` tall, its image's bottom edge on
/// `center` and facing `angle` radians. Each side is its own quad (0.25 units apart) so the side
/// facing the camera is always front-facing; normals point away from the crown's centre (an
/// ellipsoid around the card), so foliage shades like a rounded canopy (lit top, darker base)
/// from either side instead of like a flat sheet.
fn push_card(geo: &mut GeoAccum, center: Vec3, angle: f32, width: f32, height: f32) {
    let dir = Vec3::new(angle.cos(), angle.sin(), 0.0);
    let n = Vec3::new(-angle.sin(), angle.cos(), 0.0);
    let hw = dir * (width * 0.5);
    let up = Vec3::Z * height;
    let crown = center + Vec3::Z * (height * 0.55);
    let radii = Vec3::new(width * 0.5, width * 0.5, height * 0.5).max(Vec3::ONE);
    for side in [1.0f32, -1.0] {
        let c = center + n * (side * 0.125);
        // Counter-clockwise seen from the `side` half-space (`-dir` is the viewer's right).
        let (l, r) = if side > 0.0 { (hw, -hw) } else { (-hw, hw) };
        let (ul, ur) = if side > 0.0 { (0.0, 1.0) } else { (1.0, 0.0) };
        let corners = [c + l, c + r, c + r + up, c + l + up];
        let normals = corners.map(|p| (p - crown) / radii + n * side * 0.3 + Vec3::Z * 0.4);
        geo.push_quad_uv(
            corners,
            [[ul, 1.0], [ur, 1.0], [ur, 0.0], [ul, 0.0]],
            normals,
        );
    }
}

/// ET temperate tree: three (LOD1: two) crossed whole-tree leaf cards around a short textured
/// trunk; `col_wood_trunk` square prism.
fn card_tree(
    lod1: bool,
    leaves: StockTex,
    height: f32,
    width_scale: f32,
    seed: u64,
) -> PropBuilder {
    let mut rng = SplitMix64::new(seed);
    let mut pb = PropBuilder::new();
    let aspect = leaves.size.0 as f32 / leaves.size.1 as f32;
    let width = height * aspect * width_scale;
    let trunk_r = (width * 0.024).clamp(6.0, 14.0);
    let trunk_h = height * 0.3;
    let leaf = pb.card_tex(leaves);
    let cards = if lod1 { 2 } else { 3 };
    let phase = rng.range(0.0, std::f32::consts::PI);
    for i in 0..cards {
        let a = phase + i as f32 * std::f32::consts::PI / cards as f32;
        let w = width * rng.range(0.92, 1.05);
        push_card(pb.geo(leaf), Vec3::new(0.0, 0.0, -8.0), a, w, height + 8.0);
    }
    if !lod1 {
        let bark = pb.tex(stock::BARK, 0.5);
        pb.geo(bark).push_frustum(crate::glb::Frustum {
            base: Vec3::new(0.0, 0.0, -24.0),
            r0: trunk_r,
            r1: trunk_r * 0.6,
            height: trunk_h + 24.0,
            segments: 7,
            phase: 0.3,
            cap_bottom: false,
            cap_top: true,
            smooth: true,
        });
        pb.col_box(
            "wood_trunk",
            Vec3::new(-trunk_r, -trunk_r, -24.0),
            Vec3::new(trunk_r, trunk_r, trunk_h.min(240.0)),
        );
    }
    pb
}

/// Non-solid bush / grass clump: three (LOD1: two) crossed cards.
fn card_bush(lod1: bool, leaves: StockTex, height: f32, seed: u64) -> PropBuilder {
    let mut rng = SplitMix64::new(seed);
    let mut pb = PropBuilder::new();
    let aspect = leaves.size.0 as f32 / leaves.size.1 as f32;
    let leaf = pb.card_tex(leaves);
    let cards = if lod1 { 2 } else { 3 };
    let phase = rng.range(0.0, std::f32::consts::PI);
    for i in 0..cards {
        let a = phase + i as f32 * std::f32::consts::PI / cards as f32;
        let h = height * rng.range(0.85, 1.1);
        push_card(
            pb.geo(leaf),
            Vec3::new(0.0, 0.0, -6.0),
            a,
            h * aspect * 1.3,
            h + 6.0,
        );
    }
    pb
}

/// Faceted noise-displaced boulder (stock temperate rock texture) with an optional grass cap;
/// collision hull from the displaced base icosahedron.
fn rock(lod1: bool, seed: u32, size: Vec3, mossy: bool) -> PropBuilder {
    let mut pb = PropBuilder::new();
    let stone = pb.tex(stock::ROCK, 0.6);
    let moss = pb.tex(stock::MOSS, 0.5);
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
    wall: StockTex,
    roof: StockTex,
    trim: StockTex,
    floor: StockTex,
    plinth: StockTex,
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
        wall: stock::WALL_PLASTER,
        roof: stock::ROOF_SLATE,
        trim: stock::TIMBER,
        floor: stock::FLOOR_PLANKS,
        plinth: stock::STONE_BLOCKS,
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
        wall: stock::WALL_RUBBLE,
        roof: stock::ROOF_SHINGLE,
        trim: stock::TIMBER_DARK,
        floor: stock::FLOOR_PLANKS,
        plinth: stock::WALL_DARK_STONE,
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
        wall: stock::WALL_RUBBLE,
        roof: stock::ROOF_TILES,
        trim: stock::TIMBER,
        floor: stock::FLOOR_PLANKS,
        plinth: stock::STONE_BLOCKS,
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
        wall: stock::WALL_PLANKS,
        roof: stock::ROOF_SHINGLE,
        trim: stock::TIMBER_DARK,
        floor: stock::FLOOR_PLANKS,
        plinth: stock::WALL_DARK_STONE,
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
        wall: stock::WALL_CONCRETE,
        roof: stock::ROOF_METAL,
        trim: stock::TIMBER_DARK,
        floor: stock::FLOOR_STONE,
        plinth: stock::WALL_DARK_STONE,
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
    let m_wall = pb.tex(spec.wall, 1.0);
    let m_trim = pb.tex(spec.trim, 0.5);
    let m_floor = pb.tex(spec.floor, 1.0);
    let m_roof = pb.tex(spec.roof, 1.0);
    let m_plinth = pb.tex(spec.plinth, 1.0);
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
        wall: stock::WALL_CHURCH,
        roof: stock::ROOF_SLATE,
        trim: stock::STONE_BLOCKS,
        floor: stock::FLOOR_STONE,
        plinth: stock::STONE_BLOCKS,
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
    let stone = pb.tex(stock::WALL_CHURCH, 1.0);
    let spire = pb.tex(stock::ROOF_SLATE, 1.0);
    let (x0, x1, h) = (-320.0 - 176.0, -320.0, 640.0);
    pb.solid_box(
        stone,
        "",
        Vec3::new(x0, -88.0, SINK),
        Vec3::new(x1, 88.0, h),
    );
    if !lod1 {
        // Belfry openings rendered as dark recesses on the three free faces.
        let dark = pb.tex(stock::ROOF_SHINGLE, 1.0);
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
        wall: stock::WALL_BUNKER,
        roof: stock::WALL_BUNKER,
        trim: stock::WALL_CONCRETE,
        floor: stock::FLOOR_STONE,
        plinth: stock::WALL_BUNKER,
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
    let concrete = pb.tex(stock::WALL_BUNKER, 1.0);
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
    let wood = pb.tex(stock::TIMBER_DARK, 0.5);
    let plank = pb.tex(stock::FLOOR_PLANKS, 0.5);
    let roof = pb.tex(stock::ROOF_SHINGLE, 1.0);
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
            // Every material names a stock pak0 shader / texture (no bundled images).
            assert!(scene.images.is_empty(), "{path}");
            for mat in &scene.materials {
                let name = mat.name.as_deref().unwrap_or("");
                assert!(
                    name.starts_with("textures/") || name.starts_with("models/mapobjects/"),
                    "{path}: material {name}"
                );
            }
        }
    }
}
