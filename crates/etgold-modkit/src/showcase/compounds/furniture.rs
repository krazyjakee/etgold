//! Procedural compound dressing models (furniture, carts, wells, tombs, market stalls, rubble)
//! and data-driven interior furnishing.
//!
//! Every generated model is a small original `.glb` built from boxes whose materials reference
//! stock W:ET textures by VFS name (resolved from `pak0.pk3` by the client, never copied), with
//! convex `col_*` hulls so each placed instance collides like any authored prop: solid hulls hug
//! the visible boards, legs and wheels (bullets, marks and line of sight pass the gaps under
//! tables, benches and carts) and a `col_clip_*` box keeps the old movement volume. Models face
//! local `-Y` (their back sits at `+Y`, against a wall) and stand on `Z = 0`.
//!
//! Interiors are furnished from the building models' own `col_*` hulls: floors (`col_*floor*`)
//! become rooms, full-height hulls become walls, gaps in the walls at floor level become doors
//! that stay clear, and stair hulls keep a landing free. That works for any enterable `.glb`
//! building, so re-authored buildings stay furnished without layout tables.

use std::collections::BTreeMap;

use etgold_bsp::EgwInstance;
use glam::{Vec2, Vec3};

use crate::glb::{GeoAccum, GlbBuilder, oriented_box_mesh};
use crate::noise::SplitMix64;
use crate::prop_collision::collision_hulls_from_glb;

use super::super::props::PropKind;
use super::super::stock::{self, StockModel};
use super::super::terrain::{Plot, Terrain};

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

    fn build(self) -> Result<Vec<u8>, String> {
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
                m.bx(WOOD, [-6.0, -6.0, 64.0], [6.0, 6.0, 76.0]);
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

// --- Interiors -------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Rect {
    lo: Vec2,
    hi: Vec2,
}

impl Rect {
    fn contains(&self, p: Vec2) -> bool {
        p.x >= self.lo.x && p.x <= self.hi.x && p.y >= self.lo.y && p.y <= self.hi.y
    }

    fn overlaps(&self, o: &Self, margin: f32) -> bool {
        self.lo.x < o.hi.x + margin
            && o.lo.x < self.hi.x + margin
            && self.lo.y < o.hi.y + margin
            && o.lo.y < self.hi.y + margin
    }

    fn size(&self) -> Vec2 {
        self.hi - self.lo
    }
}

/// Model-space hull box (XY rect + Z range) with its role.
#[derive(Debug, Clone)]
struct HullBox {
    rect: Rect,
    z0: f32,
    z1: f32,
    stairs: bool,
}

/// One walkable floor of a building model.
#[derive(Debug, Clone)]
struct Room {
    /// Free interior (floor rect shrunk to the inner wall faces).
    inner: Rect,
    z: f32,
    /// Hulls intruding into the furniture band above this floor.
    blockers: Vec<Rect>,
    /// Stair hulls (kept clear with a wide margin).
    stairs: Vec<Rect>,
    /// Points just outside the inner rect where the wall is open at floor level.
    doors: Vec<Vec2>,
    /// Full-height wall hulls inside the room (partitions) that furniture can back onto.
    walls: Vec<Rect>,
    upper: bool,
}

fn analyze(bytes: &[u8]) -> Vec<Room> {
    let Ok(hulls) = collision_hulls_from_glb(bytes) else {
        return Vec::new();
    };
    let boxes: Vec<(String, HullBox)> = hulls
        .iter()
        .filter(|h| !h.vertices.is_empty())
        .map(|h| {
            let lo = h.vertices.iter().copied().fold(Vec3::INFINITY, Vec3::min);
            let hi = h
                .vertices
                .iter()
                .copied()
                .fold(Vec3::NEG_INFINITY, Vec3::max);
            let name = h.name.to_ascii_lowercase();
            (
                name.clone(),
                HullBox {
                    rect: Rect {
                        lo: lo.truncate(),
                        hi: hi.truncate(),
                    },
                    z0: lo.z,
                    z1: hi.z,
                    stairs: name.contains("stair") || name.contains("ladder"),
                },
            )
        })
        .collect();
    let floors: Vec<&HullBox> = boxes
        .iter()
        .filter(|(n, b)| {
            n.contains("floor") && b.rect.size().x >= 120.0 && b.rect.size().y >= 120.0
        })
        .map(|(_, b)| b)
        .collect();
    let ground_z = floors.iter().map(|f| f.z1).fold(f32::INFINITY, f32::min);
    let mut rooms = Vec::new();
    for floor in &floors {
        let z = floor.z1;
        let band = |b: &HullBox| b.z0 < z + 72.0 && b.z1 > z + 4.0;
        let wall_at = |q: Vec2| {
            boxes.iter().any(|(_, b)| {
                !b.stairs && b.z0 <= z + 8.0 && b.z1 >= z + 64.0 && b.rect.contains(q)
            })
        };
        // Shrink each side of the floor rect to the inner wall face.
        let mut inner = floor.rect;
        for _ in 0..40 {
            let (lo, hi) = (inner.lo, inner.hi);
            let any_wall = |a: Vec2, b: Vec2| {
                [0.25f32, 0.5, 0.75]
                    .iter()
                    .any(|&f| wall_at(a + (b - a) * f))
            };
            let mut moved = false;
            if any_wall(Vec2::new(lo.x + 2.0, lo.y), Vec2::new(lo.x + 2.0, hi.y)) {
                inner.lo.x += 4.0;
                moved = true;
            }
            if any_wall(Vec2::new(hi.x - 2.0, lo.y), Vec2::new(hi.x - 2.0, hi.y)) {
                inner.hi.x -= 4.0;
                moved = true;
            }
            if any_wall(Vec2::new(lo.x, lo.y + 2.0), Vec2::new(hi.x, lo.y + 2.0)) {
                inner.lo.y += 4.0;
                moved = true;
            }
            if any_wall(Vec2::new(lo.x, hi.y - 2.0), Vec2::new(hi.x, hi.y - 2.0)) {
                inner.hi.y -= 4.0;
                moved = true;
            }
            if !moved || inner.size().x < 64.0 || inner.size().y < 64.0 {
                break;
            }
        }
        if inner.size().x < 96.0 || inner.size().y < 96.0 {
            continue;
        }
        let blockers: Vec<Rect> = boxes
            .iter()
            .filter(|(_, b)| band(b) && !b.stairs && b.rect.overlaps(&inner, -2.0))
            .map(|(_, b)| b.rect)
            .collect();
        let stairs: Vec<Rect> = boxes
            .iter()
            .filter(|(_, b)| b.stairs && b.z1 > z - 24.0 && b.z0 < z + 72.0)
            .map(|(_, b)| b.rect)
            .collect();
        let mut doors = Vec::new();
        let (lo, hi) = (inner.lo - Vec2::splat(10.0), inner.hi + Vec2::splat(10.0));
        let mut push_edge = |a: Vec2, b: Vec2| {
            let n = ((b - a).length() / 12.0).ceil().max(1.0) as usize;
            for k in 0..=n {
                let q = a + (b - a) * (k as f32 / n as f32);
                if !wall_at(q) {
                    doors.push(q);
                }
            }
        };
        push_edge(Vec2::new(lo.x, lo.y), Vec2::new(hi.x, lo.y));
        push_edge(Vec2::new(hi.x, lo.y), Vec2::new(hi.x, hi.y));
        push_edge(Vec2::new(hi.x, hi.y), Vec2::new(lo.x, hi.y));
        push_edge(Vec2::new(lo.x, hi.y), Vec2::new(lo.x, lo.y));
        rooms.push(Room {
            inner,
            z,
            blockers,
            stairs,
            doors,
            walls: boxes
                .iter()
                .filter(|(_, b)| {
                    !b.stairs
                        && b.z0 <= z + 8.0
                        && b.z1 >= z + 64.0
                        && b.rect.overlaps(&inner, -8.0)
                })
                .map(|(_, b)| b.rect)
                .collect(),
            upper: z > ground_z + 48.0,
        });
    }
    rooms
}

/// Something placed inside a building (model space).
#[derive(Debug, Clone, Copy)]
enum Fit {
    Gen(Gen),
    Stock(StockModel),
    Prop(PropKind),
}

impl Fit {
    fn half(self) -> Vec2 {
        match self {
            Self::Gen(g) => g.half(),
            Self::Prop(k) => k.half_footprint(),
            Self::Stock(m) => {
                let (lo, hi) = m.bounds;
                Vec2::new(lo[0].abs().max(hi[0].abs()), lo[1].abs().max(hi[1].abs()))
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Placed {
    fit: Fit,
    p: Vec2,
    z: f32,
    yaw_deg: f32,
}

struct RoomFiller<'a> {
    room: &'a Room,
    /// Already-furnished or keep-clear rects (barn drive lane, mill door lane, ...).
    taken: Vec<Rect>,
    out: Vec<Placed>,
}

fn rot(v: Vec2, yaw_deg: f32) -> Vec2 {
    Vec2::from_angle(yaw_deg.to_radians()).rotate(v)
}

/// Axis-aligned bounds of a footprint `half` rotated by a multiple of 90 degrees.
fn aabb(p: Vec2, half: Vec2, yaw_deg: f32) -> Rect {
    let h = if ((yaw_deg / 90.0).round() as i32).rem_euclid(2) == 1 {
        Vec2::new(half.y, half.x)
    } else {
        half
    };
    Rect {
        lo: p - h,
        hi: p + h,
    }
}

impl RoomFiller<'_> {
    fn free(&self, r: &Rect, door_clear: f32) -> bool {
        let room = self.room;
        let shrunk = Rect {
            lo: room.inner.lo + Vec2::splat(2.0),
            hi: room.inner.hi - Vec2::splat(2.0),
        };
        if r.lo.x < shrunk.lo.x
            || r.lo.y < shrunk.lo.y
            || r.hi.x > shrunk.hi.x
            || r.hi.y > shrunk.hi.y
        {
            return false;
        }
        if room.blockers.iter().any(|b| b.overlaps(r, 4.0))
            || room.stairs.iter().any(|s| s.overlaps(r, 72.0))
            || self.taken.iter().any(|t| t.overlaps(r, 18.0))
        {
            return false;
        }
        let grown = Rect {
            lo: r.lo - Vec2::splat(door_clear),
            hi: r.hi + Vec2::splat(door_clear),
        };
        !room.doors.iter().any(|&d| grown.contains(d))
    }

    fn put(&mut self, fit: Fit, p: Vec2, yaw_deg: f32, r: Rect) {
        self.taken.push(r);
        self.out.push(Placed {
            fit,
            p,
            z: self.room.z,
            yaw_deg,
        });
    }

    /// Place `fit` with its back against a wall (scanning all four sides from `start`).
    fn against_wall(&mut self, fit: Fit, rng: &mut SplitMix64) -> Option<(Vec2, f32)> {
        let half = fit.half();
        let inner = self.room.inner;
        // Faces `(start, along, length, inward normal)`: the room perimeter plus every side of
        // the partition walls standing inside it.
        let mut faces: Vec<(Vec2, Vec2, f32, Vec2)> = vec![
            (inner.lo, Vec2::X, inner.size().x, Vec2::Y),
            (
                Vec2::new(inner.hi.x, inner.lo.y),
                Vec2::Y,
                inner.size().y,
                Vec2::NEG_X,
            ),
            (
                Vec2::new(inner.lo.x, inner.hi.y),
                Vec2::X,
                inner.size().x,
                Vec2::NEG_Y,
            ),
            (inner.lo, Vec2::Y, inner.size().y, Vec2::X),
        ];
        for w in &self.room.walls {
            let (lo, hi) = (w.lo.max(inner.lo), w.hi.min(inner.hi));
            if hi.x - lo.x < 1.0 && hi.y - lo.y < 1.0 {
                continue;
            }
            faces.push((Vec2::new(lo.x, w.lo.y), Vec2::X, hi.x - lo.x, Vec2::NEG_Y));
            faces.push((Vec2::new(lo.x, w.hi.y), Vec2::X, hi.x - lo.x, Vec2::Y));
            faces.push((Vec2::new(w.lo.x, lo.y), Vec2::Y, hi.y - lo.y, Vec2::NEG_X));
            faces.push((Vec2::new(w.hi.x, lo.y), Vec2::Y, hi.y - lo.y, Vec2::X));
        }
        let first = (rng.next_u64() % faces.len() as u64) as usize;
        for k in 0..faces.len() {
            let (base, along, len, inward) = faces[(first + k) % faces.len()];
            // Front (local -Y) faces `inward`.
            let yaw = inward.x.atan2(-inward.y).to_degrees();
            let steps = ((len - 2.0 * half.x - 16.0) / 24.0).floor();
            if steps < 0.0 {
                continue;
            }
            let n = steps as i32 + 1;
            let off = (rng.next_u64() % n as u64) as i32;
            for j in 0..n {
                let t = 8.0 + half.x + ((j + off) % n) as f32 * 24.0;
                let p = base + along * t + inward * (half.y + 6.0);
                let r = aabb(p, half, yaw);
                // The whole back must rest on a wall (or the room perimeter).
                let backed = [-0.8f32, 0.0, 0.8].iter().all(|&f| {
                    let q = p - inward * (half.y + 12.0) + along * (half.x * f);
                    !self.room.inner.contains(q) || self.room.walls.iter().any(|w| w.contains(q))
                });
                if backed && self.free(&r, 64.0) {
                    self.put(fit, p, yaw, r);
                    return Some((p, yaw));
                }
            }
        }
        None
    }

    /// Place `fit` free-standing near the room centre (`yaw` multiple of 90).
    fn centred(&mut self, fit: Fit, yaw_deg: f32) -> Option<Vec2> {
        let inner = self.room.inner;
        let c = (inner.lo + inner.hi) * 0.5;
        // Scan a 24u grid, nearest to the room centre first.
        let mut cands = Vec::new();
        let (nx, ny) = (
            (inner.size().x / 24.0) as i32 / 2,
            (inner.size().y / 24.0) as i32 / 2,
        );
        for iy in -ny..=ny {
            for ix in -nx..=nx {
                cands.push(c + Vec2::new(ix as f32 * 24.0, iy as f32 * 24.0));
            }
        }
        cands.sort_by(|a, b| {
            (*a - c)
                .length_squared()
                .total_cmp(&(*b - c).length_squared())
        });
        for p in cands {
            let r = aabb(p, fit.half() + Vec2::splat(22.0), yaw_deg);
            if self.free(&r, 40.0) {
                self.put(fit, p, yaw_deg, aabb(p, fit.half(), yaw_deg));
                return Some(p);
            }
        }
        None
    }

    /// Dining table with chairs on its long sides (and a lamp or books on top).
    fn table_set(&mut self, rng: &mut SplitMix64) {
        let yaw = if self.room.inner.size().x >= self.room.inner.size().y {
            0.0
        } else {
            90.0
        };
        let table = Gen::Table.half();
        let Some(p) = self.centred(Fit::Gen(Gen::Table), yaw) else {
            return;
        };
        let u = rot(Vec2::X, yaw);
        let v = rot(Vec2::Y, yaw);
        let chair = if rng.next_f32() < 0.5 {
            stock::CHAIR_SIDE
        } else {
            stock::CHAIR_HIBACK
        };
        for (along, side) in [(-18.0f32, -1.0f32), (18.0, 1.0), (16.0, -1.0)] {
            let cp = p + u * along + v * side * (table.y + 16.0);
            // Chairs face the table (model +X forward).
            let face = -v * side;
            let r = Rect {
                lo: cp - Vec2::splat(12.0),
                hi: cp + Vec2::splat(12.0),
            };
            if self.room.blockers.iter().any(|b| b.overlaps(&r, 2.0)) {
                continue;
            }
            self.out.push(Placed {
                fit: Fit::Stock(chair),
                p: cp,
                z: self.room.z,
                yaw_deg: face.y.atan2(face.x).to_degrees() + rng.range(-12.0, 12.0),
            });
        }
        let top = if rng.next_f32() < 0.5 {
            stock::DESK_LAMP
        } else {
            stock::BOOKS
        };
        self.out.push(Placed {
            fit: Fit::Stock(top),
            p: p + u * rng.range(-14.0, 14.0),
            z: self.room.z + 30.0,
            yaw_deg: rng.range(0.0, 360.0),
        });
    }

    fn wall_items(&mut self, items: &[Fit], rng: &mut SplitMix64) {
        for &fit in items {
            let _ = self.against_wall(fit, rng);
        }
    }

    /// Church nave: altar at the end away from the doors, pews in rows facing it.
    fn nave(&mut self) {
        let inner = self.room.inner;
        let size = inner.size();
        let long_x = size.x >= size.y;
        let (axis, across) = if long_x {
            (Vec2::X, Vec2::Y)
        } else {
            (Vec2::Y, Vec2::X)
        };
        let c = (inner.lo + inner.hi) * 0.5;
        let half_len = if long_x { size.x } else { size.y } * 0.5;
        let half_w = if long_x { size.y } else { size.x } * 0.5;
        let door_c = if self.room.doors.is_empty() {
            c
        } else {
            self.room.doors.iter().copied().sum::<Vec2>() / self.room.doors.len() as f32
        };
        // Altar end: opposite the doors along the nave axis.
        let dir = if (door_c - c).dot(axis) > 0.0 {
            -axis
        } else {
            axis
        };
        let altar_p = c + dir * (half_len - 40.0);
        let face = -dir;
        let altar_yaw = face.x.atan2(-face.y).to_degrees();
        let r = aabb(altar_p, Gen::Altar.half(), altar_yaw);
        if self.free(&r, 24.0) {
            self.put(Fit::Gen(Gen::Altar), altar_p, altar_yaw, r);
        }
        // Pews face the altar: their front (-Y) points along `dir`.
        let pew_yaw = dir.x.atan2(-dir.y).to_degrees();
        let pew = Gen::Pew.half();
        let lateral = (half_w - 36.0 - pew.x).min(pew.x + 40.0);
        if lateral < pew.x + 20.0 {
            return;
        }
        let mut d = half_len - 150.0;
        while d > -half_len + 110.0 {
            for side in [-1.0f32, 1.0] {
                let p = c + dir * d + across * side * lateral;
                let r = aabb(p, pew, pew_yaw);
                if self.free(&r, 48.0) {
                    self.taken.push(r);
                    self.out.push(Placed {
                        fit: Fit::Gen(Gen::Pew),
                        p,
                        z: self.room.z,
                        yaw_deg: pew_yaw,
                    });
                }
            }
            d -= 64.0;
        }
    }
}

/// Interior programme for one room of a building `kind`.
fn furnish_room(kind: PropKind, room: &Room, rng: &mut SplitMix64) -> Vec<Placed> {
    // Keep-clear lanes known per building (model space).
    let lanes: Vec<Rect> = match kind {
        // Barn drive-through lane between the gable doors.
        PropKind::Barn => vec![Rect {
            lo: Vec2::new(-400.0, -104.0),
            hi: Vec2::new(400.0, 104.0),
        }],
        // Mill door lane, shaft and pit wheel.
        PropKind::Watermill => vec![
            Rect {
                lo: Vec2::new(-176.0, -300.0),
                hi: Vec2::new(-64.0, 300.0),
            },
            Rect {
                lo: Vec2::new(20.0, -64.0),
                hi: Vec2::new(400.0, 64.0),
            },
        ],
        _ => Vec::new(),
    };
    let mut f = RoomFiller {
        room,
        taken: lanes,
        out: Vec::new(),
    };
    use Fit::{Gen as G, Prop as P, Stock as S};
    match kind {
        PropKind::Church => {
            f.nave();
            f.wall_items(&[S(stock::VASE), G(Gen::Bench)], rng);
        }
        PropKind::House | PropKind::Farmhouse | PropKind::Cottage if room.upper => {
            f.wall_items(
                &[G(Gen::Bed), G(Gen::Wardrobe), G(Gen::Bed), G(Gen::Dresser)],
                rng,
            );
            let _ = f.against_wall(S(stock::CHAIR_HIBACK), rng);
        }
        PropKind::Cottage => {
            f.table_set(rng);
            f.wall_items(
                &[
                    G(Gen::Stove),
                    G(Gen::Bed),
                    G(Gen::Dresser),
                    S(stock::BARREL),
                ],
                rng,
            );
        }
        PropKind::House | PropKind::Farmhouse => {
            f.table_set(rng);
            f.wall_items(
                &[
                    G(Gen::Stove),
                    G(Gen::Bookshelf),
                    G(Gen::Dresser),
                    G(Gen::Bench),
                    S(stock::VASE),
                    S(stock::BARREL),
                ],
                rng,
            );
        }
        PropKind::Barn => {
            f.wall_items(
                &[
                    P(PropKind::Haystack),
                    G(Gen::Workbench),
                    P(PropKind::TimberLogPile),
                    P(PropKind::SupplyCrate),
                    S(stock::BARREL),
                    S(stock::BARREL),
                    P(PropKind::Haystack),
                    S(stock::BASKET),
                ],
                rng,
            );
        }
        PropKind::Warehouse => {
            f.wall_items(
                &[
                    G(Gen::Rack),
                    G(Gen::Rack),
                    P(PropKind::TarpCargoStack),
                    G(Gen::Rack),
                    G(Gen::Workbench),
                    P(PropKind::SupplyCrate),
                    P(PropKind::FuelDrum),
                    P(PropKind::FuelDrum),
                    P(PropKind::SupplyCrate),
                ],
                rng,
            );
        }
        PropKind::Watermill if !room.upper => {
            f.wall_items(
                &[
                    P(PropKind::SupplyCrate),
                    G(Gen::Workbench),
                    S(stock::BASKET),
                    P(PropKind::SupplyCrate),
                    G(Gen::Bench),
                ],
                rng,
            );
        }
        PropKind::Watermill => {
            f.wall_items(&[G(Gen::Rack), P(PropKind::SupplyCrate), G(Gen::Bed)], rng);
        }
        PropKind::Bunker => {
            f.wall_items(
                &[G(Gen::Bench), P(PropKind::SupplyCrate), G(Gen::Table)],
                rng,
            );
        }
        PropKind::HqGarage => {
            f.wall_items(&[G(Gen::Workbench), G(Gen::Rack)], rng);
        }
        _ => {}
    }
    f.out
}

fn instance(model_path: String, p: Vec2, z: f32, yaw_deg: f32) -> EgwInstance {
    let r1 = |v: f32| (v * 10.0).round() / 10.0;
    EgwInstance {
        model_path,
        origin: [r1(p.x), r1(p.y), r1(z)],
        angles_deg: [0.0, r1(yaw_deg.rem_euclid(360.0)), 0.0],
        scale: 1.0,
        hlod_cluster: None,
        gameplay_occluder: false,
        portal_area: -1,
        lod_models: Vec::new(),
    }
}

/// Furnish every enterable building plot from its model's `col_*` hulls.
pub(in crate::showcase) fn furnish_interiors(
    t: &Terrain,
    prop_glbs: &[(String, Vec<u8>)],
) -> Vec<EgwInstance> {
    let mut rooms_by_kind: BTreeMap<PropKind, Vec<Room>> = BTreeMap::new();
    let mut out = Vec::new();
    for (pi, plot) in t.plots.iter().enumerate() {
        if !plot.kind.is_building() {
            continue;
        }
        let rooms = rooms_by_kind.entry(plot.kind).or_insert_with(|| {
            let path = plot.kind.path();
            prop_glbs
                .iter()
                .find(|(p, _)| *p == path)
                .map(|(_, bytes)| analyze(bytes))
                .unwrap_or_default()
        });
        let mut rng =
            SplitMix64::new(0x00f0_7a1e ^ (pi as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        for room in rooms.iter() {
            for placed in furnish_room(plot.kind, room, &mut rng) {
                out.push(world_instance(plot, &placed));
            }
        }
    }
    tracing::info!(pieces = out.len(), "iron_valley furnished interiors");
    out
}

fn world_instance(plot: &Plot, placed: &Placed) -> EgwInstance {
    let p = plot.center + rot(placed.p, plot.yaw_deg);
    let yaw = plot.yaw_deg + placed.yaw_deg;
    let z = plot.z + placed.z;
    match placed.fit {
        Fit::Gen(g) => instance(g.path(), p, z, yaw),
        Fit::Stock(m) => instance(m.path.to_owned(), p, z + m.ground_offset, yaw),
        Fit::Prop(k) => {
            let mut inst = instance(k.path(), p, z, yaw);
            if let Some(lod1) = k.lod1_path() {
                inst.lod_models = vec![
                    etgold_bsp::EgwLodEntry {
                        max_distance: 1_800.0,
                        model_path: k.path(),
                    },
                    etgold_bsp::EgwLodEntry {
                        max_distance: 40_000.0,
                        model_path: lod1,
                    },
                ];
            }
            inst
        }
    }
}

#[cfg(test)]
mod tests {
    use etgold_physics::{CONTENTS_PLAYERCLIP, CONTENTS_SOLID};

    use super::*;

    fn inside(h: &crate::prop_collision::CollisionHull, p: Vec3) -> bool {
        h.faces.iter().all(|f| f.normal.dot(p) <= f.dist)
    }

    #[test]
    fn see_through_furniture_keeps_movement_clip_and_shootable_gaps() {
        for g in Gen::ALL {
            let hulls = collision_hulls_from_glb(&g.build().expect("glb")).expect("hulls");
            assert!(
                hulls.iter().any(|h| h.contents == CONTENTS_SOLID),
                "{}: every model keeps solid pieces",
                g.stem()
            );
        }
        // Under a table top: blocked for walking, open for bullets and sight.
        let table = collision_hulls_from_glb(&Gen::Table.build().expect("glb")).expect("hulls");
        let under = Vec3::new(0.0, 0.0, 12.0);
        assert!(
            table
                .iter()
                .any(|h| h.contents == CONTENTS_PLAYERCLIP && inside(h, under))
        );
        assert!(
            !table
                .iter()
                .any(|h| h.contents == CONTENTS_SOLID && inside(h, under))
        );
        let top = Vec3::new(0.0, 0.0, 28.5);
        assert!(
            table
                .iter()
                .any(|h| h.contents == CONTENTS_SOLID && inside(h, top))
        );
    }
}
