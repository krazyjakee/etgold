//! Stock W:ET (`pak0.pk3`) assets referenced by Iron Valley (#138).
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
//!   stock model (see [`collision_sources`]).

use glam::{Vec2, Vec3};

use crate::glb::{GlbBuilder, oriented_box_mesh};

/// A stock texture / shader: VFS name, original pixel size and average sRGB colour.
#[derive(Debug, Clone, Copy)]
pub(super) struct StockTex {
    /// Q3 shader or extension-less texture name.
    pub(super) shader: &'static str,
    /// Original image size in texels.
    pub(super) size: (u32, u32),
    /// Average sRGB colour (`0..1`).
    pub(super) avg: [f32; 3],
}

impl StockTex {
    /// Quake units per texture repeat at ET's `0.5` scale times `scale`.
    pub(super) fn repeat_units(self, scale: f32) -> Vec2 {
        Vec2::new(self.size.0 as f32, self.size.1 as f32) * 0.5 * scale
    }
}

const fn tex(shader: &'static str, size: (u32, u32), avg: [f32; 3]) -> StockTex {
    StockTex { shader, size, avg }
}

// --- Terrain layers (temperate set aligned with Iron Valley concept art) ---------------------

/// Ploughed fields, earthy riverbanks and worn road shoulders.
pub(super) const TERRAIN_DIRT: StockTex = tex(
    "textures/temperate_sd/dirt3",
    (512, 512),
    [0.159, 0.121, 0.083],
);
/// Meadows, pastures and forest floor.
pub(super) const TERRAIN_GRASS: StockTex = tex(
    "textures/temperate_sd/grass_dense1",
    (512, 512),
    [0.123, 0.133, 0.045],
);
/// Craggy grey-tan cliffs (Radar Hill, HQ bluffs, Westbrook ridge, mountain rim).
pub(super) const TERRAIN_ROCK: StockTex = tex(
    "textures/temperate_sd/rock_grayvar",
    (512, 512),
    [0.322, 0.259, 0.203],
);
/// Pale grey-tan gravel for roads, town squares, HQ / depot yards and river shingle.
pub(super) const TERRAIN_GRAVEL: StockTex = tex(
    "textures/temperate_sd/rock_graynoise",
    (512, 512),
    [0.333, 0.274, 0.209],
);

// --- Architecture (European village set: town / chateau / village / miltary) -----------------

pub(super) const WALL_PLASTER: StockTex = tex(
    "textures/town_wall/town_c61a",
    (256, 256),
    [0.27, 0.25, 0.23],
);
pub(super) const WALL_RUBBLE: StockTex = tex(
    "textures/town_wall/town_c38a",
    (256, 256),
    [0.22, 0.22, 0.19],
);
pub(super) const WALL_CHURCH: StockTex = tex(
    "textures/town_wall/church_c01dm",
    (256, 256),
    [0.17, 0.17, 0.15],
);
pub(super) const WALL_DARK_STONE: StockTex = tex(
    "textures/town_wall/town_c91",
    (256, 256),
    [0.17, 0.17, 0.16],
);
pub(super) const WALL_PLANKS: StockTex =
    tex("textures/wood/wood_c01", (256, 512), [0.22, 0.21, 0.19]);
pub(super) const WALL_CONCRETE: StockTex = tex(
    "textures/miltary_wall/concrete_c05",
    (256, 256),
    [0.25, 0.26, 0.25],
);
pub(super) const WALL_BUNKER: StockTex = tex(
    "textures/miltary_wall/concrete_m01",
    (256, 256),
    [0.19, 0.19, 0.21],
);
pub(super) const STONE_BLOCKS: StockTex = tex(
    "textures/castle_wall/castle_c17",
    (128, 128),
    [0.31, 0.32, 0.30],
);
pub(super) const ROOF_SLATE: StockTex = tex(
    "textures/town_roof/roof_c02",
    (256, 256),
    [0.22, 0.23, 0.23],
);
pub(super) const ROOF_SHINGLE: StockTex = tex(
    "textures/town_roof/roof_c03a",
    (256, 256),
    [0.10, 0.08, 0.08],
);
pub(super) const ROOF_TILES: StockTex = tex(
    "textures/tobruk_roof_sd/tobruk_roof2",
    (128, 128),
    [0.26, 0.24, 0.22],
);
pub(super) const ROOF_METAL: StockTex = tex(
    "textures/miltary_wall/mroof_m01a",
    (256, 256),
    [0.12, 0.11, 0.11],
);
pub(super) const TIMBER: StockTex = tex(
    "textures/town_wood/wood_c01",
    (128, 256),
    [0.19, 0.18, 0.18],
);
pub(super) const TIMBER_DARK: StockTex =
    tex("textures/wood/wood_m06a", (256, 256), [0.15, 0.11, 0.07]);
pub(super) const FLOOR_PLANKS: StockTex =
    tex("textures/wood/wood_m02", (512, 256), [0.20, 0.16, 0.13]);
pub(super) const FLOOR_STONE: StockTex = tex(
    "textures/town_floor/floor_d01",
    (256, 256),
    [0.20, 0.20, 0.19],
);

// --- Vegetation and rocks ---------------------------------------------------------------------

/// Whole-tree leaf card (broad deciduous, trunk included in the image).
pub(super) const LEAVES_BROAD: StockTex = tex(
    "models/mapobjects/tree_temperate_sd/leaves_temperate1",
    (512, 512),
    [0.13, 0.13, 0.09],
);
/// Whole-tree leaf card (dense, rounded).
pub(super) const LEAVES_DENSE: StockTex = tex(
    "models/mapobjects/tree_temperate_sd/leaves_temperate2",
    (512, 512),
    [0.10, 0.11, 0.08],
);
/// Whole-tree leaf card (slim, poplar-like).
pub(super) const LEAVES_SLIM: StockTex = tex(
    "models/mapobjects/tree_temperate_sd/leaves_temperate3",
    (256, 512),
    [0.13, 0.13, 0.09],
);
/// Bark of the temperate tree set.
pub(super) const BARK: StockTex = tex(
    "models/mapobjects/tree_temperate_sd/trunk_temperate",
    (256, 256),
    [0.12, 0.10, 0.08],
);
/// Green grass tuft card.
pub(super) const GRASS_TUFT: StockTex = tex(
    "models/mapobjects/plants_sd/grass_green1",
    (256, 256),
    [0.20, 0.25, 0.10],
);
/// Boulder surface.
pub(super) const ROCK: StockTex = tex(
    "models/mapobjects/rocks_sd/rock_temperate2_big",
    (512, 512),
    [0.25, 0.23, 0.19],
);
/// Moss caps on rocks.
pub(super) const MOSS: StockTex = TERRAIN_GRASS;

// --- Sky, Water & Rail ------------------------------------------------------------------------

/// Daytime temperate sky (Battery's cloud dome over the Würzburg farbox).
pub(super) const SKY_SHADER: &str = "textures/skies/sd_batterysky";
/// Animated river water surface shader (`surfaceparm water`, `nonsolid`, `trans`).
pub(super) const WATER_SHADER: &str = "textures/liquids_sd/siwa_water";
/// Stock railway track surfaces for the Rail Depot sidings.
pub(super) const RAIL_TOP: &str = "textures/props/rail_top_wils";
pub(super) const RAIL_SIDE: &str = "textures/props/rail_side_wils";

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
pub(super) const DRAGON_TEETH: StockModel = model(
    "models/mapobjects/miltary_trim/dragon_teeth_wils.md3",
    [-43.8, -25.2, -10.8],
    [45.0, 58.6, 59.4],
    4.0,
    Some("concrete"),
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
    142.0,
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
    -4.0,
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

/// Collision hull of a stock model, in model space: a box over the measured bounds, trimmed to
/// the solid body for models whose bounds include thin parts (the PaK 75 trail and barrel, the
/// radar mast, wire coils).
fn hull_box(m: &StockModel) -> Option<(Vec3, Vec3)> {
    m.collision?;
    let (lo, hi) = (Vec3::from_array(m.bounds.0), Vec3::from_array(m.bounds.1));
    Some(match m.path {
        // Gun shield, breech and wheels only; the long trail and barrel stay walk-through.
        p if p == PAK75.path => (Vec3::new(-64.0, -80.0, lo.z), Vec3::new(64.0, 64.0, -60.0)),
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
/// [`crate::world::WorldCompileInput::model_sources`]: each holds one `col_<keyword>` box node
/// so every placed instance of the stock model gets a convex `SURF_NODRAW` brush. These `.glb`s
/// only exist during the build; they are never packaged.
pub(super) fn collision_sources() -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut out = Vec::new();
    for m in MODELS {
        let (Some((lo, hi)), Some(tag)) = (hull_box(&m), m.collision) else {
            continue;
        };
        let mut b = GlbBuilder::new();
        let (v, t) = oriented_box_mesh(
            (lo + hi) * 0.5,
            [Vec3::X, Vec3::Y, Vec3::Z],
            (hi - lo) * 0.5,
        );
        let name = format!("col_{tag}_hull");
        let mesh = b.add_collision_mesh(&name, &v, &t)?;
        let node = b.add_node(&name, Some(mesh), Vec3::ZERO, Vec::new());
        out.push((m.path.to_owned(), b.finish(vec![node])?));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prop_collision::collision_hulls_from_glb;

    #[test]
    fn stock_collision_sources_are_single_convex_hulls_inside_the_model_bounds() {
        let sources = collision_sources().expect("collision sources");
        assert!(sources.len() >= 8);
        for (path, bytes) in sources {
            let m = MODELS.iter().find(|m| m.path == path).expect("known model");
            let hulls = collision_hulls_from_glb(&bytes).expect("parse hull glb");
            assert_eq!(hulls.len(), 1, "{path}");
            let (lo, hi) = (Vec3::from_array(m.bounds.0), Vec3::from_array(m.bounds.1));
            for v in &hulls[0].vertices {
                assert!(
                    v.cmpge(lo - 0.5).all() && v.cmple(hi + 0.5).all(),
                    "{path}: {v}"
                );
            }
        }
    }

    #[test]
    fn stock_names_are_short_relative_vfs_names() {
        let names = [
            TERRAIN_DIRT,
            TERRAIN_GRASS,
            TERRAIN_ROCK,
            TERRAIN_GRAVEL,
            WALL_PLASTER,
            ROOF_SLATE,
            LEAVES_BROAD,
            ROCK,
        ]
        .map(|t| t.shader);
        for name in names
            .into_iter()
            .chain([SKY_SHADER])
            .chain(MODELS.map(|m| m.path))
        {
            assert!(name.len() < 64 && !name.starts_with('/') && !name.contains(".."));
        }
    }
}
