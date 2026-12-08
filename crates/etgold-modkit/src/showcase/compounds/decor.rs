//! Authored interior dressing props (`maps/ironvalley/props/<stem>/<stem>.glb`).
//!
//! These are the small story props that make the enterable buildings read as lived-in and
//! fought-over (see `maps/ironvalley/props/INTERIOR_DRESSING.md`). Unlike [`PropKind`] they are
//! **optional**: whichever `.glb`s exist on disk are loaded and placed, and a missing one is
//! simply skipped, so interiors keep building while the set is still being authored.
//!
//! Conventions shared with the `cmp_*` furniture: origin at the bottom centre of the footprint
//! (`Z = 0` on the surface it rests on), back at local `+Y`, front facing local `-Y`.
//! Ceiling-hung props ([`Mount::Ceiling`]) have their origin at the top attachment point and hang
//! down along `-Z`. Non-solid props ship no `col_*` nodes.
//!
//! [`PropKind`]: super::super::props::PropKind

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use glam::Vec2;

use super::super::props::{MODEL_DIR, resolve_props_dir};

/// Where a decor prop goes in a room.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mount {
    /// Stands on the floor against a wall.
    Floor,
    /// Hangs on a wall; the value is the bottom edge above the floor.
    Wall(u8),
    /// Hangs from the ceiling (origin at the top).
    Ceiling,
    /// Sits on a table / bed / crate top.
    Top,
}

macro_rules! decor {
    ($( $v:ident => $stem:literal, [$w:expr, $d:expr, $h:expr], $mount:expr; )*) => {
        /// Authored interior dressing prop.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
        pub(in crate::showcase) enum Decor { $( $v, )* }

        impl Decor {
            pub(super) const ALL: &'static [Self] = &[ $( Self::$v, )* ];

            pub(super) const fn stem(self) -> &'static str {
                match self { $( Self::$v => $stem, )* }
            }

            /// Bounding size `(width X, depth Y, height Z)` in id units.
            pub(super) const fn size(self) -> [f32; 3] {
                match self { $( Self::$v => [$w, $d, $h], )* }
            }

            pub(super) const fn mount(self) -> Mount {
                match self { $( Self::$v => $mount, )* }
            }
        }
    };
}

use Mount::{Ceiling, Floor, Top, Wall};

decor! {
    // Batch 1: houses, cottages, farmhouses.
    WallClock => "wall_clock", [14.0, 6.0, 40.0], Wall(52);
    CoatPegRailCivilian => "coat_peg_rail_civilian", [48.0, 10.0, 40.0], Wall(36);
    CoatPegRailMilitary => "coat_peg_rail_military", [48.0, 10.0, 40.0], Wall(36);
    OilLampHanging => "oil_lamp_hanging", [10.0, 10.0, 24.0], Ceiling;
    OilLampTable => "oil_lamp_table", [8.0, 8.0, 16.0], Top;
    TablewareSet => "tableware_set", [55.5, 33.0, 10.0], Top;
    MilitaryTabletopSet => "military_tabletop_set", [58.0, 33.0, 8.0], Top;
    HelmetAxis => "helmet_axis", [10.0, 10.5, 8.5], Floor;
    HelmetAllied => "helmet_allied", [12.0, 11.5, 6.0], Floor;
    RifleRackWall => "rifle_rack_wall", [40.0, 6.0, 46.5], Wall(24);
    JerryCan => "jerry_can", [14.5, 7.5, 19.0], Floor;
    AmmoBoxMg => "ammo_box_mg", [11.5, 6.0, 8.0], Floor;
    SuitcaseClosed => "suitcase_closed", [26.0, 13.5, 18.0], Floor;
    SuitcaseOpen => "suitcase_open", [26.0, 19.5, 18.0], Top;
    BlackoutCurtain => "blackout_curtain", [48.0, 4.5, 63.5], Wall(36);
    Washstand => "washstand", [31.0, 17.0, 36.5], Floor;
    Armchair => "armchair", [32.5, 28.0, 39.5], Floor;
    MilkChurn => "milk_churn", [14.0, 11.5, 28.0], Floor;
    // Batch 2: building stories.
    StretcherLeaning => "stretcher_leaning", [22.5, 8.5, 80.0], Floor;
    StretcherFloor => "stretcher_floor", [24.0, 80.0, 6.5], Floor;
    SpinningWheel => "spinning_wheel", [40.0, 18.0, 39.0], Floor;
    ButterChurn => "butter_churn", [13.5, 14.0, 36.0], Floor;
    TelephoneSwitchboard => "telephone_switchboard", [31.5, 16.5, 40.5], Floor;
    CableReelSmall => "cable_reel_small", [16.0, 12.0, 15.5], Floor;
    DetonatorBox => "detonator_box", [8.5, 7.5, 9.5], Top;
    ExplosiveCrateStack => "explosive_crate_stack", [41.0, 19.5, 30.5], Floor;
    TarpMotorcycle => "tarp_motorcycle", [90.5, 39.0, 42.0], Floor;
    ShellCrateStack => "shell_crate_stack", [48.5, 23.5, 28.5], Floor;
    SackPallet => "sack_pallet", [48.0, 24.5, 34.0], Floor;
    TankSpareParts => "tank_spare_parts", [48.5, 12.0, 38.8], Floor;
    SackTruck => "sack_truck", [19.0, 15.0, 47.5], Floor;
    PlatformScale => "platform_scale", [32.0, 24.0, 41.0], Floor;
    ChainHoist => "chain_hoist", [14.0, 7.0, 96.0], Ceiling;
    OrganCase => "organ_case", [65.0, 24.5, 96.0], Floor;
    VotiveCandleStand => "votive_candle_stand", [24.0, 12.0, 40.5], Floor;
    SpareMillstone => "spare_millstone", [47.5, 12.0, 48.5], Floor;
    EngineStand => "engine_stand", [28.0, 23.0, 38.5], Floor;
    FoldBunk => "fold_bunk", [72.0, 24.5, 55.0], Floor;
    IronStoveSmall => "iron_stove_small", [20.0, 17.5, 36.0], Floor;
    SewingMachineTreadle => "sewing_machine_treadle", [32.0, 15.5, 36.5], Floor;
    Crib => "crib", [40.5, 20.5, 32.0], Floor;
    // Stove pipe segment: origin at the bottom centre (not recentred), stacked at a 32 u pitch
    // on the `iron_stove_small` socket up to the ceiling.
    StoveFluePipe => "stove_flue_pipe", [6.0, 6.0, 32.0], Top;
}

impl Decor {
    pub(super) fn path(self) -> String {
        format!("{MODEL_DIR}/{}.glb", self.stem())
    }

    /// Footprint half extents (local X, local Y).
    pub(super) fn half(self) -> Vec2 {
        let [w, d, _] = self.size();
        Vec2::new(w * 0.5, d * 0.5)
    }

    pub(super) fn height(self) -> f32 {
        self.size()[2]
    }
}

/// Every decor `.glb` present on disk (`(vfs path, bytes)`, LOD0 plus an optional `_lod1`) and
/// the set of decor props that can be placed.
pub(in crate::showcase) fn load_decor_glbs(
    pack_dir: Option<&Path>,
) -> (Vec<(String, Vec<u8>)>, BTreeSet<Decor>) {
    let mut files = Vec::new();
    let mut avail = BTreeSet::new();
    let Ok(dir) = resolve_props_dir(pack_dir) else {
        return (files, avail);
    };
    for &d in Decor::ALL {
        let stem = d.stem();
        let Ok(bytes) = fs::read(dir.join(stem).join(format!("{stem}.glb"))) else {
            continue;
        };
        files.push((d.path(), bytes));
        if let Ok(lod1) = fs::read(dir.join(stem).join(format!("{stem}_lod1.glb"))) {
            files.push((format!("{MODEL_DIR}/{stem}_lod1.glb"), lod1));
        }
        avail.insert(d);
    }
    tracing::info!(
        available = avail.len(),
        total = Decor::ALL.len(),
        "ironvalley interior decor props"
    );
    (files, avail)
}
