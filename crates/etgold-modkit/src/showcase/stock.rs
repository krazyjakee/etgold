//! Stock W:ET (`pak0.pk3`) assets referenced by Iron Valley.
//!
//! ETGold clients always mount `pak0.pk3`, so the world references stock textures, shaders,
//! models and the sky **by path only**: nothing here is copied into the pack, and the build never
//! reads `pak0.pk3` (CI has no game data). Texture sizes, average colours and model bounds were
//! measured once from the stock files and are hard-coded:
//!
//! - texture `(width, height)` sets world-aligned UV density (ET's usual `0.5` texture scale:
//!   2 texels per Quake unit),
//! - the average sRGB colour feeds the glTF base colour factor (HLOD proxies, impostors) and the
//!   command map,
//! - `.md3` / `.mdc` frame-0 bounds size the convex collision hulls compiled for every placed
//!   stock model, and oriented boxes fitted to the frame-0 triangles of see-through models
//!   (beams, frames, legs) give them shot-accurate solid pieces (see [`collision_sources`]).

use glam::Vec3;

use crate::glb::{GlbBuilder, oriented_box_mesh};

/// A stock terrain texture / shader: VFS name and average sRGB colour (for the command map).
#[derive(Debug, Clone, Copy)]
pub(super) struct StockTex {
    /// Q3 shader or extension-less texture name.
    pub(super) shader: &'static str,
    /// Average sRGB colour (`0..1`).
    pub(super) avg: [f32; 3],
}

const fn tex(shader: &'static str, avg: [f32; 3]) -> StockTex {
    StockTex { shader, avg }
}

// --- Terrain layers (temperate set aligned with Iron Valley concept art) ---------------------

/// Ploughed fields, earthy riverbanks and worn road shoulders.
pub(super) const TERRAIN_DIRT: StockTex = tex("textures/temperate_sd/dirt3", [0.159, 0.121, 0.083]);
/// Meadows, pastures and forest floor.
pub(super) const TERRAIN_GRASS: StockTex =
    tex("textures/temperate_sd/grass_dense1", [0.123, 0.133, 0.045]);
/// Lichen-grey Alpine cliffs (Radar Hill, bluffs, mountain wall): the stock temperate boulder
/// skin, which tiles seamlessly and reads grey instead of the tan `temperate_sd/rock_grayvar`.
pub(super) const TERRAIN_ROCK: StockTex = tex(
    "models/mapobjects/rocks_sd/rock_temperate2_big",
    [0.251, 0.235, 0.192],
);
/// Pale grey-tan gravel for roads, town squares, HQ / depot yards and river shingle.
pub(super) const TERRAIN_GRAVEL: StockTex = tex(
    "textures/temperate_sd/rock_graynoise",
    [0.333, 0.274, 0.209],
);

// --- Sky & Water ------------------------------------------------------------------------------

/// Daytime temperate sky: Fuel Dump's broken grey-white cloud dome
/// (`textures/skies/fueldump_clouds`, `q3map_sun 1 .95 .9 200 210 28`). Battery's
/// `sd_batterysky` is a flat grey overcast (an 8×8 grey farbox under a uniformly grey cloud
/// layer and a 0.4 grey zenith mask) whose 8°-elevation sun never matched a lit afternoon.
pub(super) const SKY_SHADER: &str = "textures/fueldump/fueldumpsky";
/// Animated river water surface shader (`surfaceparm water`, `nonsolid`, `trans`).
pub(super) const WATER_SHADER: &str = "textures/liquids_sd/siwa_water";

// --- Stock models -----------------------------------------------------------------------------

/// A stock `.md3` / `.mdc` placed by Iron Valley.
#[derive(Debug, Clone, Copy)]
pub(super) struct StockModel {
    /// VFS model path.
    pub(super) path: &'static str,
    /// Frame-0 bounds `(mins, maxs)` measured from the stock file (model space, Z-up).
    pub(super) bounds: ([f32; 3], [f32; 3]),
    /// Lift (Quake units) so the model's base sits on the ground.
    pub(super) ground_offset: f32,
    /// `col_*` surface keyword of the collision hull (`None`: non-solid).
    pub(super) collision: Option<&'static str>,
}

const fn model(
    path: &'static str,
    mins: [f32; 3],
    maxs: [f32; 3],
    ground_offset: f32,
    collision: Option<&'static str>,
) -> StockModel {
    StockModel {
        path,
        bounds: (mins, maxs),
        ground_offset,
        collision,
    }
}

pub(super) const SANDBAGS: StockModel = model(
    "models/mapobjects/miltary_trim/sandbag1_45.md3",
    [-58.0, -16.2, -0.2],
    [53.7, 22.0, 33.8],
    -2.0,
    Some("sandbag"),
);
/// Steel Czech hedgehog tank trap (three crossed angle-iron beams, despite the file name).
pub(super) const DRAGON_TEETH: StockModel = model(
    "models/mapobjects/miltary_trim/dragon_teeth_wils.md3",
    [-43.8, -25.2, -10.8],
    [45.0, 58.6, 59.4],
    4.0,
    Some("metal"),
);
pub(super) const BARBWIRE: StockModel = model(
    "models/mapobjects/miltary_trim/barbwire.mdc",
    [-3.9, -30.8, -16.5],
    [262.8, 23.9, 17.0],
    12.0,
    None,
);
pub(super) const STAND_AMMO: StockModel = model(
    "models/mapobjects/supplystands/stand_ammo.md3",
    [-8.3, -18.4, 0.0],
    [8.4, 18.4, 57.6],
    0.0,
    Some("metal"),
);
pub(super) const STAND_HEALTH: StockModel = model(
    "models/mapobjects/supplystands/stand_health.md3",
    [-6.4, -18.8, 0.0],
    [6.9, 18.8, 57.7],
    0.0,
    Some("metal"),
);
pub(super) const BARREL: StockModel = model(
    "models/furniture/barrel/barrel_a.mdc",
    [-13.6, -11.6, -13.2],
    [13.5, 11.5, 13.4],
    13.0,
    Some("metal"),
);
pub(super) const SPOOL: StockModel = model(
    "models/mapobjects/spool_sd/spool.md3",
    [-15.2, -50.1, -10.2],
    [17.2, 48.4, 86.1],
    8.0,
    Some("wood"),
);
pub(super) const RUBBLE_LARGE: StockModel = model(
    "models/mapobjects/debris/rubble3.mdc",
    [-7.6, -10.1, 0.0],
    [8.9, 10.4, 14.9],
    -1.0,
    None,
);
pub(super) const RUBBLE_MEDIUM: StockModel = model(
    "models/mapobjects/debris/rubble2.mdc",
    [-5.4, -5.2, -0.5],
    [4.7, 4.4, 12.5],
    -1.0,
    None,
);
pub(super) const BRICKS: StockModel = model(
    "models/mapobjects/debris/brick6.mdc",
    [-14.8, -14.6, -0.3],
    [8.2, 12.6, 20.7],
    -1.0,
    None,
);
pub(super) const PAK75: StockModel = model(
    "models/mapobjects/pak75_sd/pak75.md3",
    [-121.5, -322.9, -142.9],
    [121.2, 196.0, 57.6],
    138.0,
    Some("metal"),
);
pub(super) const RADAR_DISH: StockModel = model(
    "models/mapobjects/portable_radar_sd/portable_radar_base.md3",
    [-100.6, -75.9, -55.5],
    [96.2, 76.3, 69.2],
    54.0,
    Some("metal"),
);
/// Rotating radar head drawn on [`RADAR_DISH`] (same origin, as on Radar; frame 0).
pub(super) const RADAR_TOP: StockModel = model(
    "models/mapobjects/portable_radar_sd/portable_radar_top.md3",
    [-92.8, -56.2, 1.0],
    [93.4, 56.2, 94.0],
    54.0,
    None,
);
pub(super) const TRUCK_WRECK: StockModel = model(
    "models/mapobjects/blitz_sd/blitzbody_damaged.MD3",
    [-1.0, -58.5, 6.4],
    [277.4, 60.8, 109.5],
    -8.0,
    Some("metal"),
);

/// Every stock model Iron Valley places.
pub(super) const MODELS: [StockModel; 14] = [
    SANDBAGS,
    DRAGON_TEETH,
    BARBWIRE,
    STAND_AMMO,
    STAND_HEALTH,
    BARREL,
    SPOOL,
    RUBBLE_LARGE,
    RUBBLE_MEDIUM,
    BRICKS,
    PAK75,
    RADAR_DISH,
    RADAR_TOP,
    TRUCK_WRECK,
];

// --- Compound interiors & yards (M2, `showcase/compounds`) -------------------------------------

/// Wooden side chair (frame 0 of the breakable chair model; seat faces local `+X`).
pub(super) const CHAIR_SIDE: StockModel = model(
    "models/furniture/chair/sidechair3.mdc",
    [-15.9, -11.9, -0.1],
    [4.8, 12.2, 39.9],
    0.0,
    Some("wood"),
);
/// High-backed wooden chair.
pub(super) const CHAIR_HIBACK: StockModel = model(
    "models/furniture/chair/hiback5.mdc",
    [-14.6, -8.4, -0.1],
    [8.9, 14.6, 47.7],
    0.0,
    Some("wood"),
);
/// Desk lamp (stands on tables; non-solid).
pub(super) const DESK_LAMP: StockModel = model(
    "models/mapobjects/light/bel_lamp_2k_gm.md3",
    [-9.1, -9.4, 0.1],
    [9.3, 9.3, 34.8],
    0.0,
    None,
);
/// Broken clay vase (non-solid).
pub(super) const VASE: StockModel = model(
    "models/mapobjects/props_sd/vase_broken_1.md3",
    [-15.5, -16.5, 0.2],
    [17.0, 15.8, 49.4],
    0.0,
    None,
);
/// Wicker basket of sand (low, non-solid).
pub(super) const BASKET: StockModel = model(
    "models/mapobjects/props_sd/basketsand_empty.md3",
    [-30.9, -23.4, -4.8],
    [30.5, 23.2, 11.5],
    4.8,
    None,
);
/// Books and papers (personal effects debris; non-solid).
pub(super) const BOOKS: StockModel = model(
    "models/mapobjects/debris/personal1.mdc",
    [-5.6, -9.2, 0.0],
    [9.7, 10.0, 6.5],
    0.0,
    None,
);

/// Stock models placed by the capture-site compounds.
pub(super) const COMPOUND_MODELS: [StockModel; 6] =
    [CHAIR_SIDE, CHAIR_HIBACK, DESK_LAMP, VASE, BASKET, BOOKS];

/// Solid oriented box fitted to one visible part of a stock model (model space, Z-up): centre,
/// first two box axes (the third is their cross product) and half extents.
#[derive(Debug, Clone, Copy)]
pub(super) struct SolidPiece {
    center: [f32; 3],
    axis_x: [f32; 3],
    axis_y: [f32; 3],
    half: [f32; 3],
}

const fn piece(center: [f32; 3], axis_x: [f32; 3], axis_y: [f32; 3], half: [f32; 3]) -> SolidPiece {
    SolidPiece {
        center,
        axis_x,
        axis_y,
        half,
    }
}

impl SolidPiece {
    /// Orthonormal box axes (Gram-Schmidt on the rounded table values).
    fn axes(&self) -> [Vec3; 3] {
        let x = Vec3::from_array(self.axis_x).normalize();
        let ay = Vec3::from_array(self.axis_y);
        let y = (ay - x * x.dot(ay)).normalize();
        [x, y, x.cross(y)]
    }
}

// Oriented boxes fitted offline to the frame-0 triangles of the stock models (connected parts,
// split until at most ~30% of a box is air; tiny or mostly-empty parts dropped). These are the
// shot / line-of-sight hulls of models you can see through; their coarse movement volume is a
// separate `col_clip_*` box (see `hull_box`).
#[rustfmt::skip]
const DRAGON_TEETH_BEAMS: [SolidPiece; 3] = [
    piece([-4.1, 12.3, 25.6], [0.454, 0.707, -0.542], [-0.22, -0.5, -0.838], [50.7, 6.2, 3.1]),
    piece([1.7, 18.1, 25.8], [0.455, -0.707, -0.542], [0.221, -0.499, 0.838], [50.7, 6.2, 3.1]),
    piece([0.4, 10.1, 24.2], [0.803, 0.062, 0.593], [-0.594, 0.003, 0.804], [50.7, 6.2, 3.1]),
];
#[rustfmt::skip]
const STAND_AMMO_FRAME: [SolidPiece; 20] = [
    piece([0.0, -17.1, 1.4], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [7.3, 1.3, 1.4]),
    piece([0.0, -17.1, 56.2], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [7.3, 1.3, 1.4]),
    piece([0.0, 17.1, 1.4], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [7.3, 1.3, 1.4]),
    piece([0.0, 17.1, 56.2], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [7.3, 1.3, 1.4]),
    piece([6.9, 0.0, 2.1], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.8, 16.6, 0.9]),
    piece([7.8, 0.0, 20.1], [0.0, 1.0, 0.0], [-0.007, 0.0, -1.0], [16.6, 0.9, 0.8]),
    piece([6.9, 0.0, 55.3], [0.0, 1.0, 0.0], [0.008, 0.0, 1.0], [16.6, 0.9, 0.8]),
    piece([7.8, 0.0, 38.0], [0.0, 1.0, 0.0], [-0.007, 0.0, -1.0], [16.6, 0.9, 0.8]),
    piece([0.0, -17.6, 20.0], [-1.0, 0.0, 0.0], [0.0, -0.707, -0.707], [7.7, 0.8, 0.9]),
    piece([0.0, -17.5, 38.1], [-1.0, 0.0, 0.0], [0.0, -0.993, 0.121], [7.7, 0.9, 0.8]),
    piece([-6.8, 0.0, 2.1], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.8, 16.6, 0.9]),
    piece([-7.7, 0.0, 20.1], [0.0, -1.0, 0.0], [-0.007, 0.0, 1.0], [16.6, 0.9, 0.8]),
    piece([0.0, 17.6, 20.0], [-1.0, 0.0, 0.0], [0.0, -0.707, 0.707], [7.7, 0.8, 0.9]),
    piece([-6.8, 0.0, 55.3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.8, 16.6, 0.9]),
    piece([-7.7, 0.0, 38.0], [0.0, -1.0, 0.0], [-0.007, 0.0, 1.0], [16.6, 0.9, 0.8]),
    piece([0.0, 17.5, 38.1], [-1.0, 0.0, 0.0], [0.0, -0.993, -0.121], [7.7, 0.9, 0.8]),
    piece([-6.7, -17.1, 28.8], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.6, 1.3, 28.8]),
    piece([6.8, -17.1, 28.8], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.6, 1.3, 28.8]),
    piece([-6.7, 17.1, 28.8], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.6, 1.3, 28.8]),
    piece([6.8, 17.1, 28.8], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.6, 1.3, 28.8]),
];
#[rustfmt::skip]
const STAND_HEALTH_FRAME: [SolidPiece; 17] = [
    piece([0.4, 18.0, 1.4], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [5.0, 0.9, 1.4]),
    piece([0.4, 18.0, 56.3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [5.0, 0.9, 1.4]),
    piece([0.4, 18.2, 20.1], [1.0, 0.0, 0.0], [0.0, -0.002, 1.0], [5.5, 0.9, 0.8]),
    piece([0.4, 18.2, 38.1], [1.0, 0.0, 0.0], [0.0, -0.004, 1.0], [5.5, 0.9, 0.8]),
    piece([0.4, -18.0, 1.4], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [5.0, 0.9, 1.4]),
    piece([0.4, -18.0, 56.3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [5.0, 0.9, 1.4]),
    piece([4.6, 0.0, 2.1], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.9, 17.7, 0.9]),
    piece([-3.8, 0.0, 2.1], [0.0, -1.0, 0.0], [0.396, 0.0, 0.918], [17.7, 0.9, 0.8]),
    piece([0.4, -18.2, 20.1], [1.0, 0.0, 0.0], [0.0, -0.002, -1.0], [5.5, 0.9, 0.8]),
    piece([0.4, -18.2, 38.1], [1.0, 0.0, 0.0], [0.0, 0.004, 1.0], [5.5, 0.9, 0.8]),
    piece([0.3, 0.0, 56.8], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.9, 17.9, 0.8]),
    piece([-1.1, 0.0, 7.8], [0.001, 1.0, 0.001], [-0.63, 0.0, 0.776], [17.3, 7.8, 2.9]),
    piece([-1.1, 0.0, 32.8], [0.001, 1.0, 0.001], [-0.63, 0.0, 0.777], [17.3, 7.8, 2.9]),
    piece([-3.8, -18.0, 28.9], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [2.4, 0.8, 28.9]),
    piece([4.5, -18.0, 28.9], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [2.4, 0.8, 28.9]),
    piece([-3.8, 18.0, 28.9], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [2.4, 0.8, 28.9]),
    piece([4.5, 18.0, 28.9], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [2.4, 0.8, 28.9]),
];
#[rustfmt::skip]
const PAK75_PARTS: [SolidPiece; 12] = [
    piece([2.9, -158.6, -132.9], [0.484, 0.875, 0.0], [-0.875, 0.484, 0.0], [68.6, 59.4, 10.0]),
    piece([1.5, -158.0, -49.4], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [34.1, 33.8, 78.9]),
    piece([-0.6, -126.2, -12.3], [0.998, 0.01, 0.058], [0.053, 0.3, -0.953], [123.7, 67.8, 38.5]),
    piece([-1.8, -64.1, -74.9], [-1.0, -0.02, 0.0], [0.014, -0.692, 0.722], [99.7, 33.1, 12.2]),
    piece([-3.7, -282.0, 3.4], [0.067, -0.998, 0.0], [0.0, 0.0, 1.0], [33.4, 9.9, 3.7]),
    piece([14.1, -319.3, 3.4], [-0.988, 0.154, 0.0], [-0.154, -0.988, 0.0], [15.3, 4.4, 9.9]),
    piece([8.5, -194.0, 3.5], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [27.9, 54.7, 15.4]),
    piece([-1.7, -4.8, 4.6], [-0.015, 1.0, 0.0], [-1.0, -0.015, 0.0], [153.9, 6.2, 5.0]),
    piece([6.1, -157.6, -20.1], [0.0, 0.0, -1.0], [-0.017, 1.0, 0.0], [10.1, 9.4, 8.5]),
    piece([40.1, -194.7, -65.7], [-0.403, 0.915, 0.0], [-0.915, -0.403, 0.0], [26.6, 3.2, 3.2]),
    piece([60.8, -232.9, -35.9], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [13.3, 19.9, 6.2]),
    piece([11.9, -250.5, 3.2], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [9.6, 16.1, 8.1]),
];
#[rustfmt::skip]
const CHAIR_SIDE_PARTS: [SolidPiece; 7] = [
    piece([-13.9, 0.2, 30.9], [-0.003, -1.0, 0.004], [-0.115, 0.004, 0.993], [10.1, 9.2, 1.0]),
    piece([-12.9, 0.2, 21.9], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.9, 8.0, 0.8]),
    piece([2.9, 11.1, 7.8], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.9, 1.0, 8.0]),
    piece([2.9, -10.7, 7.9], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.9, 1.0, 8.0]),
    piece([-5.1, 0.2, 17.8], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [9.0, 12.0, 2.0]),
    piece([-4.1, 0.1, 0.5], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [8.9, 11.9, 0.8]),
    piece([-12.0, 0.2, 31.5], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [2.0, 8.0, 8.0]),
];
#[rustfmt::skip]
const CHAIR_HIBACK_PARTS: [SolidPiece; 9] = [
    piece([-2.8, 3.3, 0.2], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [11.8, 11.3, 0.8]),
    piece([-12.9, 3.2, 32.1], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.8, 9.2, 1.4]),
    piece([-13.0, 3.1, 41.9], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.8, 8.8, 3.0]),
    piece([-2.8, 3.1, 18.3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [11.2, 11.2, 1.4]),
    piece([-12.9, 3.2, 24.8], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.8, 9.2, 1.4]),
    piece([-12.8, -7.0, 23.8], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.5, 1.4, 23.8]),
    piece([6.9, -6.8, 8.5], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.4, 1.4, 8.6]),
    piece([6.9, 12.9, 8.5], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.4, 1.4, 8.6]),
    piece([-12.9, 12.9, 23.8], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.5, 1.4, 23.8]),
];

/// Shot-accurate solid pieces of a see-through stock model (empty: its hull box is solid).
fn solid_pieces(m: &StockModel) -> &'static [SolidPiece] {
    match m.path {
        p if p == DRAGON_TEETH.path => &DRAGON_TEETH_BEAMS,
        p if p == STAND_AMMO.path => &STAND_AMMO_FRAME,
        p if p == STAND_HEALTH.path => &STAND_HEALTH_FRAME,
        p if p == PAK75.path => &PAK75_PARTS,
        p if p == CHAIR_SIDE.path => &CHAIR_SIDE_PARTS,
        p if p == CHAIR_HIBACK.path => &CHAIR_HIBACK_PARTS,
        _ => &[],
    }
}

/// Box hull of a stock model, in model space: the measured bounds, trimmed to the solid body for
/// models whose bounds include thin parts (the radar mast, wire coils). It is solid for compact
/// models and a movement-only `col_clip_*` volume for models with [`solid_pieces`]; `None` when
/// the solid pieces alone are the whole hull (the PaK 75 on its pedestal).
fn hull_box(m: &StockModel) -> Option<(Vec3, Vec3)> {
    m.collision?;
    let (lo, hi) = (Vec3::from_array(m.bounds.0), Vec3::from_array(m.bounds.1));
    Some(match m.path {
        p if p == PAK75.path => return None,
        // Equipment cabinet under the dish.
        p if p == RADAR_DISH.path => (Vec3::new(-60.0, -48.0, lo.z), Vec3::new(60.0, 48.0, 20.0)),
        // Cable drum without its axle stubs.
        p if p == SPOOL.path => (Vec3::new(-14.0, -44.0, lo.z), Vec3::new(16.0, 44.0, hi.z)),
        // Sandbag pile: lowered top so the bags can be vaulted / shot over.
        p if p == SANDBAGS.path => (lo, Vec3::new(hi.x, hi.y, hi.z - 4.0)),
        _ => (lo, hi),
    })
}

/// Compile-time collision sources `(stock model path, collision-only .glb)` for
/// [`crate::world::WorldCompileInput::model_sources`], so every placed instance of the stock model
/// gets convex `SURF_NODRAW` brushes. Compact models get one solid `col_<keyword>_hull` box;
/// see-through models (tank traps, supply stands, chairs, the PaK 75) get a movement-only
/// `col_clip_<keyword>_hull` box plus solid `col_<keyword>_<n>` pieces on their visible parts,
/// so bullets, marks and line of sight pass through the gaps. These `.glb`s only exist during the
/// build; they are never packaged.
pub(super) fn collision_sources() -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut out = Vec::new();
    for m in MODELS.into_iter().chain(COMPOUND_MODELS) {
        let Some(tag) = m.collision else {
            continue;
        };
        let pieces = solid_pieces(&m);
        let mut b = GlbBuilder::new();
        let mut nodes = Vec::new();
        if let Some((lo, hi)) = hull_box(&m) {
            let name = if pieces.is_empty() {
                format!("col_{tag}_hull")
            } else {
                format!("col_clip_{tag}_hull")
            };
            let (v, t) = oriented_box_mesh(
                (lo + hi) * 0.5,
                [Vec3::X, Vec3::Y, Vec3::Z],
                (hi - lo) * 0.5,
            );
            let mesh = b.add_collision_mesh(&name, &v, &t)?;
            nodes.push(b.add_node(&name, Some(mesh), Vec3::ZERO, Vec::new()));
        }
        for (i, p) in pieces.iter().enumerate() {
            let name = format!("col_{tag}_{i}");
            let (v, t) = oriented_box_mesh(
                Vec3::from_array(p.center),
                p.axes(),
                Vec3::from_array(p.half),
            );
            let mesh = b.add_collision_mesh(&name, &v, &t)?;
            nodes.push(b.add_node(&name, Some(mesh), Vec3::ZERO, Vec::new()));
        }
        if nodes.is_empty() {
            continue;
        }
        out.push((m.path.to_owned(), b.finish(nodes)?));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prop_collision::collision_hulls_from_glb;

    #[test]
    fn stock_collision_sources_stay_inside_the_model_bounds() {
        let sources = collision_sources().expect("collision sources");
        assert!(sources.len() >= 8);
        for (path, bytes) in sources {
            let m = MODELS
                .iter()
                .chain(COMPOUND_MODELS.iter())
                .find(|m| m.path == path)
                .expect("known model");
            let hulls = collision_hulls_from_glb(&bytes).expect("parse hull glb");
            let pieces = solid_pieces(m);
            let clip = usize::from(hull_box(m).is_some() && !pieces.is_empty());
            let solid_box = usize::from(hull_box(m).is_some() && pieces.is_empty());
            assert_eq!(hulls.len(), clip + solid_box + pieces.len(), "{path}");
            // Fitted oriented boxes may poke a little past the axis-aligned model bounds at
            // their corners (the tilted PaK 75 shield most).
            let (lo, hi) = (Vec3::from_array(m.bounds.0), Vec3::from_array(m.bounds.1));
            for hull in &hulls {
                for v in &hull.vertices {
                    assert!(
                        v.cmpge(lo - 14.0).all() && v.cmple(hi + 14.0).all(),
                        "{path} {}: {v}",
                        hull.name
                    );
                }
            }
        }
    }

    #[test]
    fn see_through_stock_models_split_movement_clip_from_solid_parts() {
        use etgold_physics::{CONTENTS_PLAYERCLIP, CONTENTS_SOLID};
        let sources: std::collections::BTreeMap<_, _> = collision_sources()
            .expect("collision sources")
            .into_iter()
            .collect();
        let hulls = collision_hulls_from_glb(&sources[DRAGON_TEETH.path]).expect("hedgehog");
        let clips = hulls
            .iter()
            .filter(|h| h.contents == CONTENTS_PLAYERCLIP)
            .count();
        let solids = hulls
            .iter()
            .filter(|h| h.contents == CONTENTS_SOLID)
            .count();
        assert_eq!(
            (clips, solids),
            (1, 3),
            "one movement box and three steel beams"
        );
        // Each beam is a thin bar (narrowest face-normal width ~6u), not a box around the trap.
        for h in hulls.iter().filter(|h| h.contents == CONTENTS_SOLID) {
            let thinnest = h
                .faces
                .iter()
                .map(|f| {
                    let d = h.vertices.iter().map(|v| f.normal.dot(*v));
                    d.clone().fold(f32::MIN, f32::max) - d.fold(f32::MAX, f32::min)
                })
                .fold(f32::MAX, f32::min);
            assert!(thinnest < 16.0, "{}: {thinnest}", h.name);
        }
        // Compact models keep a single solid box.
        let barrel = collision_hulls_from_glb(&sources[BARREL.path]).expect("barrel");
        assert_eq!(barrel.len(), 1);
        assert_eq!(barrel[0].contents, CONTENTS_SOLID);
    }

    #[test]
    fn stock_names_are_short_relative_vfs_names() {
        let names = [TERRAIN_DIRT, TERRAIN_GRASS, TERRAIN_ROCK, TERRAIN_GRAVEL].map(|t| t.shader);
        for name in names
            .into_iter()
            .chain([SKY_SHADER, WATER_SHADER])
            .chain(MODELS.map(|m| m.path))
            .chain(COMPOUND_MODELS.map(|m| m.path))
        {
            assert!(name.len() < 64 && !name.starts_with('/') && !name.contains(".."));
        }
    }
}
