//! Procedural compound dressing models (furniture, carts, wells, tombs, market stalls, rubble).
//!
//! Every generated model is a small original `.glb` built from boxes whose materials reference
//! stock W:ET textures by VFS name (resolved from `pak0.pk3` by the client, never copied), with
//! convex `col_*` hulls so each placed instance collides like any authored prop: solid hulls hug
//! the visible boards, legs and wheels (bullets, marks and line of sight pass the gaps under
//! tables, benches and carts) and a `col_clip_*` box keeps the old movement volume. Models face
//! local `-Y` (their back sits at `+Y`, against a wall) and stand on `Z = 0`.

use std::collections::BTreeMap;

use glam::{Vec2, Vec3};

use crate::glb::{GeoAccum, GlbBuilder, oriented_box_mesh};

/// Procedurally generated compound model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::showcase) enum Gen {
    Table,
    Bed,
    Wardrobe,
    Dresser,
    Bookshelf,
    Stove,
    Bench,
    Pew,
    Altar,
    Workbench,
    Rack,
    Cart,
    Well,
    Trough,
    Tomb,
    Headstone,
    Rubble,
    Stall,
}

const WOOD: &str = "textures/wood/wood_m02";
const DESK: &str = "textures/chateau/desk_c04";
const PLANK: &str = "textures/town_wood/wood_c08";
const STONE: &str = "textures/town_wall/town_c38a";
const CHURCH: &str = "textures/town_wall/church_c01dm";
const GRAVE: &str = "textures/castle_wall/castle_m03_step_grave_03";
const METAL: &str = "textures/metal_misc/ametal_m01";
const CANVAS: &str = "textures/egypt_props_sd/siwa_canvas1";
const BOOKS: &str = "textures/egypt_props_sd/siwa_book1";
const MATTRESS: &str = "textures/props/bags_m01";
const RUBBLE: &str = "textures/rubble/debri_m01";
const HAY: &str = "textures/props/hay";
const CRATE: &str = "textures/props/box_m01";

/// Fallback base colour (sRGB average) of each stock material.
fn base_color(mat: &str) -> [f32; 4] {
    let c = match mat {
        WOOD | PLANK => [0.30, 0.22, 0.14],
        DESK => [0.26, 0.17, 0.10],
        STONE => [0.40, 0.37, 0.33],
        CHURCH | GRAVE => [0.45, 0.43, 0.40],
        METAL => [0.24, 0.24, 0.25],
        CANVAS => [0.55, 0.50, 0.40],
        BOOKS => [0.35, 0.20, 0.15],
        MATTRESS => [0.50, 0.45, 0.36],
        RUBBLE => [0.38, 0.35, 0.31],
        HAY => [0.62, 0.52, 0.30],
        CRATE => [0.36, 0.28, 0.18],
        _ => [0.5, 0.5, 0.5],
    };
    [c[0], c[1], c[2], 1.0]
}

impl Gen {
    pub(in crate::showcase) const ALL: [Self; 18] = [
        Self::Table,
        Self::Bed,
        Self::Wardrobe,
        Self::Dresser,
        Self::Bookshelf,
        Self::Stove,
        Self::Bench,
        Self::Pew,
        Self::Altar,
        Self::Workbench,
        Self::Rack,
        Self::Cart,
        Self::Well,
        Self::Trough,
        Self::Tomb,
        Self::Headstone,
        Self::Rubble,
        Self::Stall,
    ];

    pub(in crate::showcase) const fn stem(self) -> &'static str {
        match self {
            Self::Table => "cmp_table",
            Self::Bed => "cmp_bed",
            Self::Wardrobe => "cmp_wardrobe",
            Self::Dresser => "cmp_dresser",
            Self::Bookshelf => "cmp_bookshelf",
            Self::Stove => "cmp_stove",
            Self::Bench => "cmp_bench",
            Self::Pew => "cmp_pew",
            Self::Altar => "cmp_altar",
            Self::Workbench => "cmp_workbench",
            Self::Rack => "cmp_rack",
            Self::Cart => "cmp_cart",
            Self::Well => "cmp_well",
            Self::Trough => "cmp_trough",
            Self::Tomb => "cmp_tomb",
            Self::Headstone => "cmp_headstone",
            Self::Rubble => "cmp_rubble",
            Self::Stall => "cmp_stall",
        }
    }

    pub(in crate::showcase) fn path(self) -> String {
        format!("{}/{}.glb", super::super::props::MODEL_DIR, self.stem())
    }

    /// Footprint half extents (local X, local Y).
    pub(in crate::showcase) fn half(self) -> Vec2 {
        match self {
            Self::Table => Vec2::new(36.0, 22.0),
            Self::Bed => Vec2::new(22.0, 42.0),
            Self::Wardrobe => Vec2::new(26.0, 14.0),
            Self::Dresser => Vec2::new(30.0, 13.0),
            Self::Bookshelf => Vec2::new(48.0, 12.0),
            Self::Stove => Vec2::new(20.0, 16.0),
            Self::Bench => Vec2::new(36.0, 8.0),
            Self::Pew => Vec2::new(72.0, 13.0),
            Self::Altar => Vec2::new(52.0, 23.0),
            Self::Workbench => Vec2::new(48.0, 18.0),
            Self::Rack => Vec2::new(48.0, 20.0),
            Self::Cart => Vec2::new(88.0, 36.0),
            Self::Well => Vec2::new(44.0, 44.0),
            Self::Trough => Vec2::new(48.0, 16.0),
            Self::Tomb => Vec2::new(42.0, 22.0),
            Self::Headstone => Vec2::new(14.0, 4.0),
            Self::Rubble => Vec2::new(56.0, 40.0),
            Self::Stall => Vec2::new(64.0, 34.0),
        }
    }

    /// Whether the model stops bullets and players well enough to count as hard cover.
    pub(in crate::showcase) const fn is_cover(self) -> bool {
        matches!(
            self,
            Self::Cart | Self::Well | Self::Trough | Self::Tomb | Self::Rubble | Self::Stall
        )
    }

    pub(super) fn build(self) -> Result<Vec<u8>, String> {
        let mut m = Model::default();
        match self {
            Self::Table => {
                m.bx(DESK, [-36.0, -22.0, 27.0], [36.0, 22.0, 30.0]);
                for (x, y) in [(-34.0, -20.0), (34.0, -20.0), (-34.0, 20.0), (34.0, 20.0)] {
                    m.bx(WOOD, [x - 1.5, y - 1.5, 0.0], [x + 1.5, y + 1.5, 27.0]);
                }
                m.clip("wood", [-36.0, -22.0, 0.0], [36.0, 22.0, 30.0]);
                m.col("wood", [-36.0, -22.0, 27.0], [36.0, 22.0, 30.0]);
                for (x, y) in [(-34.0, -20.0), (34.0, -20.0), (-34.0, 20.0), (34.0, 20.0)] {
                    m.col("wood", [x - 1.5, y - 1.5, 0.0], [x + 1.5, y + 1.5, 27.0]);
                }
            }
            Self::Bed => {
                m.bx(WOOD, [-22.0, -42.0, 0.0], [22.0, 42.0, 14.0]);
                m.bx(MATTRESS, [-20.0, -40.0, 14.0], [20.0, 36.0, 22.0]);
                m.bx(MATTRESS, [-17.0, 26.0, 22.0], [17.0, 36.0, 26.0]);
                m.bx(WOOD, [-22.0, 37.0, 0.0], [22.0, 42.0, 38.0]);
                m.bx(WOOD, [-22.0, -42.0, 0.0], [22.0, -39.0, 24.0]);
                m.col("wood", [-22.0, -42.0, 0.0], [22.0, 42.0, 22.0]);
                m.col("wood", [-22.0, 37.0, 22.0], [22.0, 42.0, 38.0]);
            }
            Self::Wardrobe => {
                m.bx(WOOD, [-24.0, -12.0, 0.0], [24.0, 12.0, 86.0]);
                m.bx(DESK, [-22.0, -13.0, 4.0], [-0.5, -12.0, 82.0]);
                m.bx(DESK, [0.5, -13.0, 4.0], [22.0, -12.0, 82.0]);
                m.bx(WOOD, [-26.0, -14.0, 86.0], [26.0, 14.0, 92.0]);
                m.col("wood", [-26.0, -14.0, 0.0], [26.0, 14.0, 92.0]);
            }
            Self::Dresser => {
                m.bx(WOOD, [-28.0, -12.0, 0.0], [28.0, 12.0, 38.0]);
                for z in [4.0f32, 16.0, 28.0] {
                    m.bx(DESK, [-26.0, -13.0, z], [26.0, -12.0, z + 9.0]);
                }
                m.bx(DESK, [-30.0, -13.0, 38.0], [30.0, 13.0, 41.0]);
                m.col("wood", [-30.0, -13.0, 0.0], [30.0, 13.0, 41.0]);
            }
            Self::Bookshelf => {
                m.bx(WOOD, [-48.0, -12.0, 0.0], [-45.0, 12.0, 84.0]);
                m.bx(WOOD, [45.0, -12.0, 0.0], [48.0, 12.0, 84.0]);
                m.bx(WOOD, [-45.0, 10.0, 0.0], [45.0, 12.0, 84.0]);
                for z in [0.0f32, 27.0, 54.0, 81.0] {
                    m.bx(WOOD, [-45.0, -12.0, z], [45.0, 10.0, z + 3.0]);
                }
                for z in [3.0f32, 30.0, 57.0] {
                    m.bx(BOOKS, [-44.0, -8.0, z], [44.0, 9.0, z + 20.0]);
                }
                m.col("wood", [-48.0, -12.0, 0.0], [48.0, 12.0, 84.0]);
            }
            Self::Stove => {
                m.bx(METAL, [-18.0, -15.0, 0.0], [18.0, 15.0, 36.0]);
                m.bx(METAL, [-20.0, -16.0, 36.0], [20.0, 16.0, 39.0]);
                m.bx(METAL, [-4.0, 4.0, 39.0], [4.0, 12.0, 110.0]);
                m.col("metal", [-20.0, -16.0, 0.0], [20.0, 16.0, 39.0]);
            }
            Self::Bench => {
                m.bx(WOOD, [-36.0, -8.0, 15.0], [36.0, 8.0, 18.0]);
                m.bx(WOOD, [-32.0, -7.0, 0.0], [-29.0, 7.0, 15.0]);
                m.bx(WOOD, [29.0, -7.0, 0.0], [32.0, 7.0, 15.0]);
                m.clip("wood", [-36.0, -8.0, 0.0], [36.0, 8.0, 18.0]);
                m.col("wood", [-36.0, -8.0, 15.0], [36.0, 8.0, 18.0]);
                m.col("wood", [-32.0, -7.0, 0.0], [-29.0, 7.0, 15.0]);
                m.col("wood", [29.0, -7.0, 0.0], [32.0, 7.0, 15.0]);
            }
            Self::Pew => {
                m.bx(WOOD, [-72.0, -12.0, 16.0], [72.0, 10.0, 19.0]);
                m.bx(WOOD, [-72.0, 10.0, 8.0], [72.0, 13.0, 38.0]);
                m.bx(DESK, [-72.0, -12.0, 0.0], [-69.0, 13.0, 40.0]);
                m.bx(DESK, [69.0, -12.0, 0.0], [72.0, 13.0, 40.0]);
                m.clip("wood", [-72.0, -12.0, 0.0], [72.0, 13.0, 19.0]);
                m.col("wood", [-72.0, -12.0, 16.0], [72.0, 10.0, 19.0]);
                m.col("wood", [-72.0, 10.0, 8.0], [72.0, 13.0, 38.0]);
                m.col("wood", [-72.0, -12.0, 0.0], [-69.0, 13.0, 40.0]);
                m.col("wood", [69.0, -12.0, 0.0], [72.0, 13.0, 40.0]);
            }
            Self::Altar => {
                m.bx(CHURCH, [-48.0, -20.0, 0.0], [48.0, 20.0, 40.0]);
                m.bx(GRAVE, [-52.0, -23.0, 40.0], [52.0, 23.0, 44.0]);
                m.bx(CANVAS, [-30.0, -21.0, 14.0], [30.0, -20.0, 40.0]);
                m.col("", [-52.0, -23.0, 0.0], [52.0, 23.0, 44.0]);
            }
            Self::Workbench => {
                m.bx(PLANK, [-48.0, -18.0, 32.0], [48.0, 18.0, 36.0]);
                for (x, y) in [(-45.0, -15.0), (45.0, -15.0), (-45.0, 15.0), (45.0, 15.0)] {
                    m.bx(WOOD, [x - 2.0, y - 2.0, 0.0], [x + 2.0, y + 2.0, 32.0]);
                }
                m.bx(PLANK, [-44.0, -15.0, 8.0], [44.0, 15.0, 10.0]);
                m.bx(METAL, [36.0, -18.0, 36.0], [44.0, -10.0, 42.0]);
                m.bx(CRATE, [-40.0, 0.0, 36.0], [-20.0, 14.0, 46.0]);
                m.clip("wood", [-48.0, -18.0, 0.0], [48.0, 18.0, 36.0]);
                m.col("wood", [-48.0, -18.0, 32.0], [48.0, 18.0, 36.0]);
                for (x, y) in [(-45.0, -15.0), (45.0, -15.0), (-45.0, 15.0), (45.0, 15.0)] {
                    m.col("wood", [x - 2.0, y - 2.0, 0.0], [x + 2.0, y + 2.0, 32.0]);
                }
                m.col("wood", [-44.0, -15.0, 8.0], [44.0, 15.0, 10.0]);
                m.col("metal", [36.0, -18.0, 36.0], [44.0, -10.0, 42.0]);
                m.col("wood", [-40.0, 0.0, 36.0], [-20.0, 14.0, 46.0]);
            }
            Self::Rack => {
                for (x, y) in [(-46.5, -18.5), (46.5, -18.5), (-46.5, 18.5), (46.5, 18.5)] {
                    m.bx(METAL, [x - 1.5, y - 1.5, 0.0], [x + 1.5, y + 1.5, 97.0]);
                }
                for z in [2.0f32, 32.0, 64.0, 94.0] {
                    m.bx(PLANK, [-48.0, -20.0, z], [48.0, 20.0, z + 3.0]);
                }
                for z in [5.0f32, 35.0, 67.0] {
                    m.bx(CRATE, [-44.0, -16.0, z], [-6.0, 16.0, z + 24.0]);
                    m.bx(CRATE, [4.0, -14.0, z], [42.0, 16.0, z + 20.0]);
                }
                m.clip("metal", [-48.0, -20.0, 0.0], [48.0, 20.0, 97.0]);
                for (x, y) in [(-46.5, -18.5), (46.5, -18.5), (-46.5, 18.5), (46.5, 18.5)] {
                    m.col("metal", [x - 1.5, y - 1.5, 0.0], [x + 1.5, y + 1.5, 97.0]);
                }
                for z in [2.0f32, 32.0, 64.0, 94.0] {
                    m.col("wood", [-48.0, -20.0, z], [48.0, 20.0, z + 3.0]);
                }
                for z in [5.0f32, 35.0, 67.0] {
                    m.col("wood", [-44.0, -16.0, z], [-6.0, 16.0, z + 24.0]);
                    m.col("wood", [4.0, -14.0, z], [42.0, 16.0, z + 20.0]);
                }
            }
            Self::Cart => {
                // Farm cart, long axis +X, origin centred on the footprint (-88..88).
                let o = -32.0;
                m.bx(PLANK, [-56.0 + o, -30.0, 30.0], [48.0 + o, 30.0, 36.0]);
                m.bx(PLANK, [-56.0 + o, -30.0, 36.0], [48.0 + o, -27.0, 52.0]);
                m.bx(PLANK, [-56.0 + o, 27.0, 36.0], [48.0 + o, 30.0, 52.0]);
                m.bx(PLANK, [-56.0 + o, -27.0, 36.0], [-53.0 + o, 27.0, 52.0]);
                m.bx(PLANK, [45.0 + o, -27.0, 36.0], [48.0 + o, 27.0, 52.0]);
                m.bx(HAY, [-52.0 + o, -26.0, 36.0], [40.0 + o, 26.0, 60.0]);
                m.bx(WOOD, [-4.0 + o, -38.0, 22.0], [4.0 + o, 38.0, 28.0]);
                for y in [-34.0f32, 34.0] {
                    for ang in [0.0f32, std::f32::consts::FRAC_PI_4] {
                        let (s, c) = ang.sin_cos();
                        m.obox(
                            WOOD,
                            Vec3::new(o, y, 25.0),
                            [Vec3::new(c, 0.0, s), Vec3::Y, Vec3::new(-s, 0.0, c)],
                            Vec3::new(24.0, 3.0, 24.0),
                        );
                    }
                }
                for y in [-20.0f32, 20.0] {
                    m.bx(WOOD, [48.0 + o, y - 2.0, 30.0], [120.0 + o, y + 2.0, 34.0]);
                }
                m.bx(WOOD, [116.0 + o, -22.0, 0.0], [120.0 + o, 22.0, 30.0]);
                m.clip("wood", [-56.0 + o, -38.0, 0.0], [48.0 + o, 38.0, 60.0]);
                // Bed, sides and hay load; wheels; axle. The open space under the bed and
                // between the spokes stays shootable.
                m.col("wood", [-56.0 + o, -30.0, 30.0], [48.0 + o, 30.0, 60.0]);
                for y in [-34.0f32, 34.0] {
                    m.col("wood", [o - 24.0, y - 3.0, 1.0], [o + 24.0, y + 3.0, 49.0]);
                }
                m.col("wood", [-4.0 + o, -38.0, 22.0], [4.0 + o, 38.0, 28.0]);
            }
            Self::Well => {
                m.bx(STONE, [-44.0, -44.0, 0.0], [44.0, -32.0, 40.0]);
                m.bx(STONE, [-44.0, 32.0, 0.0], [44.0, 44.0, 40.0]);
                m.bx(STONE, [-44.0, -32.0, 0.0], [-32.0, 32.0, 40.0]);
                m.bx(STONE, [32.0, -32.0, 0.0], [44.0, 32.0, 40.0]);
                m.bx(METAL, [-32.0, -32.0, 0.0], [32.0, 32.0, 10.0]);
                m.bx(WOOD, [-40.0, -4.0, 40.0], [-34.0, 4.0, 112.0]);
                m.bx(WOOD, [34.0, -4.0, 40.0], [40.0, 4.0, 112.0]);
                m.bx(WOOD, [-40.0, -3.0, 104.0], [40.0, 3.0, 110.0]);
                let pitch = 0.6f32;
                for side in [-1.0f32, 1.0] {
                    let (s, c) = pitch.sin_cos();
                    m.obox(
                        PLANK,
                        Vec3::new(0.0, side * 18.0 * c, 112.0 + 18.0 * s),
                        [
                            Vec3::X,
                            Vec3::new(0.0, c, side * s),
                            Vec3::new(0.0, -side * s, c),
                        ],
                        Vec3::new(50.0, 22.0, 1.5),
                    );
                }
                m.col("", [-44.0, -44.0, 0.0], [44.0, -32.0, 40.0]);
                m.col("", [-44.0, 32.0, 0.0], [44.0, 44.0, 40.0]);
                m.col("", [-44.0, -32.0, 0.0], [-32.0, 32.0, 40.0]);
                m.col("", [32.0, -32.0, 0.0], [44.0, 32.0, 40.0]);
                m.col("wood", [-40.0, -4.0, 40.0], [-34.0, 4.0, 112.0]);
                m.col("wood", [34.0, -4.0, 40.0], [40.0, 4.0, 112.0]);
            }
            Self::Trough => {
                m.bx(STONE, [-48.0, -16.0, 0.0], [48.0, 16.0, 26.0]);
                m.bx(STONE, [-48.0, -16.0, 26.0], [48.0, -12.0, 30.0]);
                m.bx(STONE, [-48.0, 12.0, 26.0], [48.0, 16.0, 30.0]);
                m.col("", [-48.0, -16.0, 0.0], [48.0, 16.0, 30.0]);
            }
            Self::Tomb => {
                m.bx(GRAVE, [-42.0, -22.0, 0.0], [42.0, 22.0, 6.0]);
                m.bx(CHURCH, [-38.0, -18.0, 6.0], [38.0, 18.0, 30.0]);
                m.bx(GRAVE, [-42.0, -22.0, 30.0], [42.0, 22.0, 36.0]);
                m.col("", [-42.0, -22.0, 0.0], [42.0, 22.0, 36.0]);
            }
            Self::Headstone => {
                m.bx(GRAVE, [-14.0, -4.0, 0.0], [14.0, 4.0, 32.0]);
                m.bx(GRAVE, [-10.0, -4.0, 32.0], [10.0, 4.0, 38.0]);
                m.col("", [-14.0, -4.0, 0.0], [14.0, 4.0, 32.0]);
            }
            Self::Rubble => {
                type RubbleBlock = ([f32; 3], f32, f32, [f32; 3], &'static str);
                let blocks: [RubbleBlock; 7] = [
                    ([-24.0, -8.0, 14.0], 0.3, 0.2, [30.0, 20.0, 16.0], RUBBLE),
                    ([22.0, 6.0, 12.0], -0.4, -0.25, [28.0, 22.0, 14.0], STONE),
                    ([0.0, -20.0, 10.0], 1.1, 0.35, [24.0, 14.0, 12.0], RUBBLE),
                    ([-6.0, 16.0, 24.0], 0.8, -0.4, [22.0, 16.0, 12.0], STONE),
                    ([36.0, -18.0, 6.0], 0.2, 0.5, [16.0, 14.0, 8.0], RUBBLE),
                    ([-40.0, 18.0, 6.0], -0.9, 0.3, [16.0, 12.0, 8.0], STONE),
                    ([8.0, 0.0, 30.0], 0.4, 0.15, [18.0, 14.0, 10.0], RUBBLE),
                ];
                for (c, yaw, tilt, h, mat) in blocks {
                    let (sy, cy) = yaw.sin_cos();
                    let (st, ct) = tilt.sin_cos();
                    let x = Vec3::new(cy * ct, sy * ct, st);
                    let y = Vec3::new(-sy, cy, 0.0);
                    let z = x.cross(y);
                    m.obox(mat, Vec3::from_array(c), [x, y, z], Vec3::from_array(h));
                    m.ocol(
                        "rubble",
                        Vec3::from_array(c),
                        [x, y, z],
                        Vec3::from_array(h),
                    );
                }
                m.clip("rubble", [-50.0, -34.0, 0.0], [50.0, 34.0, 30.0]);
            }
            Self::Stall => {
                m.bx(PLANK, [-56.0, -28.0, 0.0], [56.0, -12.0, 40.0]);
                m.bx(DESK, [-58.0, -30.0, 40.0], [58.0, -10.0, 43.0]);
                for (x, y, h) in [
                    (-54.0, -26.0, 84.0),
                    (54.0, -26.0, 84.0),
                    (-54.0, 26.0, 96.0),
                    (54.0, 26.0, 96.0),
                ] {
                    m.bx(WOOD, [x - 2.0, y - 2.0, 0.0], [x + 2.0, y + 2.0, h]);
                }
                let tilt = (12.0f32 / 52.0).atan();
                let (s, c) = tilt.sin_cos();
                m.obox(
                    CANVAS,
                    Vec3::new(0.0, 0.0, 91.0),
                    [Vec3::X, Vec3::new(0.0, c, s), Vec3::new(0.0, -s, c)],
                    Vec3::new(64.0, 34.0, 1.0),
                );
                m.bx(CRATE, [-44.0, -27.0, 43.0], [-20.0, -13.0, 55.0]);
                m.bx(HAY, [6.0, -26.0, 43.0], [36.0, -14.0, 50.0]);
                m.bx(CRATE, [-40.0, 6.0, 0.0], [-8.0, 26.0, 24.0]);
                m.col("wood", [-58.0, -30.0, 0.0], [58.0, -10.0, 43.0]);
                m.col("wood", [-56.0, 24.0, 0.0], [-52.0, 28.0, 96.0]);
                m.col("wood", [52.0, 24.0, 0.0], [56.0, 28.0, 96.0]);
            }
        }
        m.finish(self.stem())
    }
}

/// One convex collision box of a [`Model`]: surface keyword, oriented box, movement-only flag.
struct ColBox {
    keyword: &'static str,
    center: Vec3,
    axes: [Vec3; 3],
    half: Vec3,
    clip: bool,
}

/// Box-built model under construction: geometry per stock material plus collision boxes.
#[derive(Default)]
struct Model {
    parts: BTreeMap<&'static str, GeoAccum>,
    cols: Vec<ColBox>,
}

impl Model {
    fn geo(&mut self, mat: &'static str) -> &mut GeoAccum {
        self.parts
            .entry(mat)
            .or_insert_with(|| GeoAccum::with_uv_scale(Vec2::splat(64.0)))
    }

    fn bx(&mut self, mat: &'static str, lo: [f32; 3], hi: [f32; 3]) {
        self.geo(mat)
            .push_box(Vec3::from_array(lo), Vec3::from_array(hi));
    }

    fn obox(&mut self, mat: &'static str, center: Vec3, axes: [Vec3; 3], half: Vec3) {
        self.geo(mat).push_oriented_box(center, axes, half);
    }

    /// Solid (`CONTENTS_SOLID`) box on visible geometry: stops movement, shots and sight.
    fn col(&mut self, keyword: &'static str, lo: [f32; 3], hi: [f32; 3]) {
        self.push_col(keyword, lo, hi, false);
    }

    /// Movement-only (`col_clip_*`) box over a see-through part (legs, wheels, rubble gaps).
    fn clip(&mut self, keyword: &'static str, lo: [f32; 3], hi: [f32; 3]) {
        self.push_col(keyword, lo, hi, true);
    }

    fn push_col(&mut self, keyword: &'static str, lo: [f32; 3], hi: [f32; 3], clip: bool) {
        let (lo, hi) = (Vec3::from_array(lo), Vec3::from_array(hi));
        self.cols.push(ColBox {
            keyword,
            center: (lo + hi) * 0.5,
            axes: [Vec3::X, Vec3::Y, Vec3::Z],
            half: (hi - lo) * 0.5,
            clip,
        });
    }

    /// Solid oriented box (tilted rubble blocks).
    fn ocol(&mut self, keyword: &'static str, center: Vec3, axes: [Vec3; 3], half: Vec3) {
        self.cols.push(ColBox {
            keyword,
            center,
            axes,
            half,
            clip: false,
        });
    }

    fn finish(self, stem: &str) -> Result<Vec<u8>, String> {
        let mut b = GlbBuilder::new();
        let mut nodes = Vec::new();
        for (i, (mat, geo)) in self.parts.iter().enumerate() {
            let m = b.add_material(mat, base_color(mat), 0.0, 0.9);
            let mesh = b.add_mesh(&format!("{stem}_{i}"), geo, m)?;
            nodes.push(b.add_node(&format!("{stem}_{i}"), Some(mesh), Vec3::ZERO, Vec::new()));
        }
        for (i, c) in self.cols.iter().enumerate() {
            let (v, t) = oriented_box_mesh(c.center, c.axes, c.half);
            let prefix = if c.clip { "col_clip_" } else { "col_" };
            let name = if c.keyword.is_empty() {
                format!("{prefix}{stem}_{i}")
            } else {
                format!("{prefix}{}_{stem}_{i}", c.keyword)
            };
            let mesh = b.add_collision_mesh(&name, &v, &t)?;
            nodes.push(b.add_node(&name, Some(mesh), Vec3::ZERO, Vec::new()));
        }
        b.finish(nodes)
    }
}

/// Every generated compound model `(vfs path, glb bytes)`.
pub(in crate::showcase) fn generated_glbs() -> Result<Vec<(String, Vec<u8>)>, String> {
    Gen::ALL
        .iter()
        .map(|g| Ok((g.path(), g.build()?)))
        .collect()
}
