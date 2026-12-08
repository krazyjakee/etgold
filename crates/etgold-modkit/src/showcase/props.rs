//! Authored Iron Valley prop models (`.glb`) loaded from `maps/ironvalley/props/<stem>/`.
//!
//! Every authored prop lives under `maps/ironvalley/props/<stem>/` as a Blender-exported LOD0
//! `<stem>.glb` (with convex `col_*` collision hulls for solid props) and a simplified LOD1
//! `<stem>_lod1.glb` (zero `col_*` nodes). Stock W:ET materials are referenced strictly by VFS
//! shader/texture name (never embedding copyrighted `pak0.pk3` pixels); only 100% original PBR
//! textures (such as `camo_net_canopy`, `tarp_cargo_stack`, and `tree_slim`) are embedded.
//!
//! Every model is authored in id Tech 3 Z-up, origin on the ground at the footprint centre.
//! Enterable buildings face local `-Y` (front door/bays) and run their ridge along local `X`;
//! standard props face local `+X`. Sandbag walls continue to use the stock
//! `sandbag1_45.md3` (see [`PropKind::stock_model`]).

use std::fs;
use std::path::{Path, PathBuf};

use glam::Vec2;

use super::stock::{self, StockModel};

/// VFS directory of every bundled Iron Valley prop.
pub(super) const MODEL_DIR: &str = "models/ironvalley";

/// Every Iron Valley prop archetype (50 authored `.glb` pairs + stock sandbag walls).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum PropKind {
    // Foliage & rocks (scattered)
    TreeTall,
    TreeWide,
    TreeRound,
    TreeLarge,
    TreeSlim,
    BushRound,
    BushLow,
    FernClump,
    RiverReeds,
    RockBoulder,
    RockSlab,
    RockMossy,
    FallenLog,
    // Field hedges (bocage segments, 512 u along local X)
    Hedgerow,
    HedgerowGap,
    // Enterable buildings & fortifications (plots)
    House,
    Cottage,
    Farmhouse,
    Barn,
    Warehouse,
    Church,
    Bunker,
    Watchtower,
    HqGarage,
    Watermill,
    RadarDishLarge,
    RadioMast,
    CamoNetCanopy,
    TimberPalisade,
    // Rail depot tracks, stops & rolling stock
    RailTrack,
    RailBufferStop,
    RailBoxcar,
    RailFlatcar,
    RailGondola,
    // Military cargo, signage & rural clutter
    TarpCargoStack,
    SupplyCrate,
    FuelDrum,
    FieldGenerator,
    RoadSignpost,
    TimberLogPile,
    WoodenFence,
    Haystack,
    StoneWallRuined,
    // Map objectives (egw_objective models: built/intact + unbuilt/destroyed states)
    RadarDishLargeDestroyed,
    CommandPost,
    CommandPostUnbuilt,
    AssaultFootbridge,
    AssaultFootbridgeUnbuilt,
    DepotFuelPumps,
    DepotFuelPumpsDestroyed,
    // Stock pak0 sandbag wall plot
    Sandbags,
}

impl PropKind {
    pub(super) const ALL: [Self; 51] = [
        Self::TreeTall,
        Self::TreeWide,
        Self::TreeRound,
        Self::TreeLarge,
        Self::TreeSlim,
        Self::BushRound,
        Self::BushLow,
        Self::FernClump,
        Self::RiverReeds,
        Self::RockBoulder,
        Self::RockSlab,
        Self::RockMossy,
        Self::FallenLog,
        Self::Hedgerow,
        Self::HedgerowGap,
        Self::House,
        Self::Cottage,
        Self::Farmhouse,
        Self::Barn,
        Self::Warehouse,
        Self::Church,
        Self::Bunker,
        Self::Watchtower,
        Self::HqGarage,
        Self::Watermill,
        Self::RadarDishLarge,
        Self::RadioMast,
        Self::CamoNetCanopy,
        Self::TimberPalisade,
        Self::RailTrack,
        Self::RailBufferStop,
        Self::RailBoxcar,
        Self::RailFlatcar,
        Self::RailGondola,
        Self::TarpCargoStack,
        Self::SupplyCrate,
        Self::FuelDrum,
        Self::FieldGenerator,
        Self::RoadSignpost,
        Self::TimberLogPile,
        Self::WoodenFence,
        Self::Haystack,
        Self::StoneWallRuined,
        Self::RadarDishLargeDestroyed,
        Self::CommandPost,
        Self::CommandPostUnbuilt,
        Self::AssaultFootbridge,
        Self::AssaultFootbridgeUnbuilt,
        Self::DepotFuelPumps,
        Self::DepotFuelPumpsDestroyed,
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
            Self::FernClump => "fern_clump",
            Self::RiverReeds => "river_reeds",
            Self::RockBoulder => "rock_boulder",
            Self::RockSlab => "rock_slab",
            Self::RockMossy => "rock_mossy",
            Self::FallenLog => "fallen_log",
            Self::Hedgerow => "hedgerow",
            Self::HedgerowGap => "hedgerow_gap",
            Self::House => "house",
            Self::Cottage => "cottage",
            Self::Farmhouse => "farmhouse",
            Self::Barn => "barn",
            Self::Warehouse => "warehouse",
            Self::Church => "church",
            Self::Bunker => "bunker",
            Self::Watchtower => "watchtower",
            Self::HqGarage => "hq_garage",
            Self::Watermill => "watermill",
            Self::RadarDishLarge => "radar_dish_large",
            Self::RadioMast => "radio_mast",
            Self::CamoNetCanopy => "camo_net_canopy",
            Self::TimberPalisade => "timber_palisade",
            Self::RailTrack => "rail_track",
            Self::RailBufferStop => "rail_buffer_stop",
            Self::RailBoxcar => "rail_boxcar",
            Self::RailFlatcar => "rail_flatcar",
            Self::RailGondola => "rail_gondola",
            Self::TarpCargoStack => "tarp_cargo_stack",
            Self::SupplyCrate => "supply_crate",
            Self::FuelDrum => "fuel_drum",
            Self::FieldGenerator => "field_generator",
            Self::RoadSignpost => "road_signpost",
            Self::TimberLogPile => "timber_log_pile",
            Self::WoodenFence => "wooden_fence",
            Self::Haystack => "haystack",
            Self::StoneWallRuined => "stone_wall_ruined",
            Self::RadarDishLargeDestroyed => "radar_dish_large_destroyed",
            Self::CommandPost => "command_post",
            Self::CommandPostUnbuilt => "command_post_unbuilt",
            Self::AssaultFootbridge => "assault_footbridge",
            Self::AssaultFootbridgeUnbuilt => "assault_footbridge_unbuilt",
            Self::DepotFuelPumps => "depot_fuel_pumps",
            Self::DepotFuelPumpsDestroyed => "depot_fuel_pumps_destroyed",
            Self::Sandbags => "sandbags",
        }
    }

    /// Stock model drawn instead of an authored `.glb` (sandbag walls).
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

    /// Reduced LOD1 VFS path (every authored Iron Valley prop ships a matching `_lod1.glb`).
    pub(super) fn lod1_path(self) -> Option<String> {
        match self {
            Self::Sandbags => None,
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
                | Self::HqGarage
                | Self::Watermill
        )
    }

    /// Footprint half extents (local X, local Y) in id Tech 3 units.
    pub(super) fn half_footprint(self) -> Vec2 {
        match self {
            Self::House => Vec2::new(248.0, 200.0),
            Self::Cottage => Vec2::new(216.0, 184.0),
            Self::Farmhouse => Vec2::new(312.0, 216.0),
            Self::Barn => Vec2::new(344.0, 248.0),
            Self::Warehouse => Vec2::new(472.0, 280.0),
            // The bell tower extends the nave to x = -508.
            Self::Church => Vec2::new(512.0, 232.0),
            // The rear blast wall extends to y = +269 and chamfered walls reach x = ±210.2.
            Self::Bunker => Vec2::new(212.0, 272.0),
            Self::Watchtower => Vec2::new(100.0, 100.0),
            Self::HqGarage => Vec2::new(256.0, 144.0),
            // Eaves reach x = -328; the mill race and wheel pier reach x = +300, y = ±240.
            Self::Watermill => Vec2::new(328.0, 240.0),
            Self::RadarDishLarge => Vec2::new(120.0, 120.0),
            Self::RadioMast => Vec2::new(56.0, 56.0),
            Self::CamoNetCanopy => Vec2::new(96.0, 72.0),
            Self::TimberPalisade => Vec2::new(96.0, 12.0),
            Self::RailTrack => Vec2::new(128.0, 48.0),
            Self::RailBufferStop => Vec2::new(48.0, 48.0),
            Self::RailBoxcar => Vec2::new(192.0, 56.0),
            Self::RailFlatcar | Self::RailGondola => Vec2::new(180.0, 56.0),
            Self::TarpCargoStack => Vec2::new(48.0, 36.0),
            Self::SupplyCrate => Vec2::new(24.0, 18.0),
            Self::FuelDrum => Vec2::new(13.0, 13.0),
            Self::FieldGenerator => Vec2::new(32.0, 18.0),
            Self::RoadSignpost => Vec2::new(24.0, 8.0),
            Self::TimberLogPile => Vec2::new(72.0, 28.0),
            Self::WoodenFence => Vec2::new(96.0, 8.0),
            Self::Haystack => Vec2::new(72.0, 72.0),
            Self::StoneWallRuined => Vec2::new(112.0, 18.0),
            // Objective models (origin at the footprint centre; the fallen radar head lies on +X).
            Self::RadarDishLargeDestroyed => Vec2::new(300.0, 130.0),
            Self::CommandPost | Self::CommandPostUnbuilt => Vec2::new(136.0, 120.0),
            Self::AssaultFootbridge | Self::AssaultFootbridgeUnbuilt => Vec2::new(300.0, 62.0),
            Self::DepotFuelPumps | Self::DepotFuelPumpsDestroyed => Vec2::new(140.0, 100.0),
            Self::Sandbags => Vec2::new(136.0, 32.0),
            Self::RockBoulder => Vec2::new(96.0, 80.0),
            Self::RockSlab => Vec2::new(150.0, 96.0),
            Self::RockMossy => Vec2::new(112.0, 104.0),
            Self::FallenLog => Vec2::new(110.0, 32.0),
            // Hedge segments tile every 512 u; the gap variant's open gate swings to y = -145.
            Self::Hedgerow => Vec2::new(256.0, 48.0),
            Self::HedgerowGap => Vec2::new(256.0, 148.0),
            Self::FernClump => Vec2::splat(48.0),
            Self::RiverReeds => Vec2::splat(40.0),
            _ => Vec2::splat(64.0),
        }
    }
}

/// Resolve the `maps/ironvalley/props` directory on disk.
pub(super) fn resolve_props_dir(pack_dir: Option<&Path>) -> Result<PathBuf, String> {
    let mut candidates = Vec::new();
    if let Some(dir) = pack_dir {
        candidates.push(dir.join("props"));
    }
    candidates.push(PathBuf::from("maps/ironvalley/props"));
    candidates.push(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("maps")
            .join("ironvalley")
            .join("props"),
    );
    for candidate in &candidates {
        if candidate.is_dir() {
            return Ok(candidate.clone());
        }
    }
    let searched = candidates
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    Err(format!(
        "could not locate Iron Valley authored props directory (searched: {searched})"
    ))
}

/// Load every authored Iron Valley prop `(vfs_path, glb_bytes)` (LOD0 and LOD1) from
/// `maps/ironvalley/props/<stem>/`.
pub(super) fn load_prop_glbs(pack_dir: Option<&Path>) -> Result<Vec<(String, Vec<u8>)>, String> {
    let props_dir = resolve_props_dir(pack_dir)?;
    let mut out = Vec::with_capacity(PropKind::ALL.len() * 2);
    for kind in PropKind::ALL {
        if kind.stock_model().is_some() {
            continue;
        }
        let stem = kind.stem();
        let lod0_file = props_dir.join(stem).join(format!("{stem}.glb"));
        let lod0_bytes = fs::read(&lod0_file).map_err(|e| {
            format!(
                "failed to read authored prop LOD0 {}: {e}",
                lod0_file.display()
            )
        })?;
        out.push((kind.path(), lod0_bytes));
        if let Some(lod1_vfs) = kind.lod1_path() {
            let lod1_file = props_dir.join(stem).join(format!("{stem}_lod1.glb"));
            let lod1_bytes = fs::read(&lod1_file).map_err(|e| {
                format!(
                    "failed to read authored prop LOD1 {}: {e}",
                    lod1_file.display()
                )
            })?;
            out.push((lod1_vfs, lod1_bytes));
        }
    }
    Ok(out)
}
