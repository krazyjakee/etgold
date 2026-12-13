//! Iron Valley capture-site compounds: every `CAPTURE_SITES` site becomes an ET-style fortified
//! place to fight in instead of a strip of houses along a road.
//!
//! Each compound has
//! - an **inner ring** (walled churchyard, manor courtyard, mill yard, customs yard, market
//!   square, depot yard or the radar revetments) around the capture point, which sits off the
//!   carriageway so the fight happens in the yard and not on the open road,
//! - an **outer ring** of building backs, garden walls and timber palisades with a vehicle gate
//!   wherever a road crosses it plus footpath gates, enclosing yards, gardens and alleys,
//! - at least a dozen pieces of hard cover around the capture point (low walls, carts, wells,
//!   tombs, crates, sandbags, rubble with collision),
//! - furnished interiors (see [`interiors`]).
//!
//! Everything is laid out relative to `site()`, the site's road and the terrain, never fixed
//! world coordinates, and every building / wall / piece is validated against roads, the river,
//! bridges and other plots, so moved sites and roads degrade gracefully (pieces are skipped,
//! never forced). Walls are world brushes; buildings are plots; cover and dressing pieces are
//! instances. Walls and pieces are pushed into `Terrain::obstacles` so scatter, dressing and
//! spawns avoid them.

mod decor;
mod frontages;
mod furniture;
mod interiors;
mod planner;
mod sites;

use std::fmt::Write as _;

use etgold_bsp::{EgwInstance, EgwLodEntry};
use glam::Vec2;

use self::decor::Decor;
pub(super) use self::decor::load_decor_glbs;
pub(super) use self::furniture::{Gen, generated_glbs};
use self::interiors::furnish_interiors;
use self::planner::Plan;
use self::sites::{
    eastvale, hollow_farm, kesselfeld, millford_e, millford_w, radar_hill, rail_depot, westbrook,
};
use super::props::PropKind;
use super::stock::{self, StockModel};
use super::terrain::{Obb, Terrain, site};

/// Gameplay slots a compound offers to the objectives / spawns pass.
#[derive(Debug, Clone, Default)]
pub(super) struct CompoundSlots {
    /// Command post spot `(world XY, yaw radians)` inside the compound.
    pub command_post: Option<(Vec2, f32)>,
    /// MG42 nests overlooking the approaches (yaw = firing direction).
    pub mg_nests: Vec<(Vec2, f32)>,
    /// Health / ammo cabinet spots (yaw = facing out from the wall).
    pub cabinets: Vec<(Vec2, f32)>,
    /// Sheltered spots 800–1200u from the capture point for forward spawn groups.
    pub spawn_groups: Vec<(Vec2, f32)>,
}

/// Stock surfaces of compound walls `(cap, sides)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WallStyle {
    /// Rubble-stone farm / garden walls.
    Fieldstone,
    /// Dressed church stone (churchyard walls).
    Churchyard,
    /// Rendered town walls.
    Plaster,
    /// Board-formed concrete (customs yard, depot, radar revetments).
    Concrete,
}

impl WallStyle {
    pub(super) const fn shaders(self) -> (&'static str, &'static str) {
        match self {
            Self::Fieldstone => (
                "textures/town_wall/town_c38a",
                "textures/town_wall/town_c38a",
            ),
            Self::Churchyard => (
                "textures/castle_wall/castle_c17",
                "textures/town_wall/church_c01dm",
            ),
            Self::Plaster => (
                "textures/castle_wall/castle_c17",
                "textures/town_wall/town_c61a",
            ),
            Self::Concrete => (
                "textures/miltary_wall/concrete_m01",
                "textures/miltary_wall/concrete_m01",
            ),
        }
    }
}

/// Wall segment (world brush standing on the terrain).
#[derive(Debug, Clone)]
pub(super) struct Wall {
    pub obb: Obb,
    pub height: f32,
    pub style: WallStyle,
    /// Contiguous run index (one run = one cover object).
    pub run: u32,
}

/// Placeable compound piece.
#[derive(Debug, Clone, Copy)]
pub(super) enum Item {
    Prop(PropKind),
    Stock(StockModel),
    Gen(Gen),
}

impl Item {
    /// Footprint half extents (local X, Y) around [`Self::local_center`].
    fn half(self) -> Vec2 {
        match self {
            Self::Prop(k) => k.half_footprint(),
            Self::Gen(g) => g.half(),
            Self::Stock(m) => {
                let (lo, hi) = m.bounds;
                Vec2::new(hi[0] - lo[0], hi[1] - lo[1]) * 0.5
            }
        }
    }

    /// Model-space XY centre of the footprint (stock models are not always centred).
    fn local_center(self) -> Vec2 {
        match self {
            Self::Stock(m) => {
                let (lo, hi) = m.bounds;
                Vec2::new(lo[0] + hi[0], lo[1] + hi[1]) * 0.5
            }
            _ => Vec2::ZERO,
        }
    }

    /// Hard cover (stops movement and bullets, at least waist high).
    fn is_cover(self) -> bool {
        match self {
            Self::Prop(k) => matches!(
                k,
                PropKind::SupplyCrate
                    | PropKind::TarpCargoStack
                    | PropKind::TimberLogPile
                    | PropKind::Haystack
                    | PropKind::StoneWallRuined
                    | PropKind::TimberPalisade
                    | PropKind::Hedgerow
                    | PropKind::FuelDrum
                    | PropKind::FieldGenerator
            ),
            Self::Stock(m) => {
                m.path == stock::SANDBAGS.path
                    || m.path == stock::TRUCK_WRECK.path
                    || m.path == stock::DRAGON_TEETH.path
                    || m.path == stock::SPOOL.path
            }
            Self::Gen(g) => g.is_cover(),
        }
    }

    /// Linear segments pitched to follow the terrain between their ends.
    fn is_segment(self) -> bool {
        matches!(
            self,
            Self::Prop(
                PropKind::TimberPalisade
                    | PropKind::WoodenFence
                    | PropKind::StoneWallRuined
                    | PropKind::Hedgerow
                    | PropKind::HedgerowGap
            )
        )
    }

    fn path(self) -> String {
        match self {
            Self::Prop(k) => k.path(),
            Self::Stock(m) => m.path.to_owned(),
            Self::Gen(g) => g.path(),
        }
    }
}

/// Placed compound piece.
#[derive(Debug, Clone)]
pub(super) struct Piece {
    pub item: Item,
    pub p: Vec2,
    pub yaw_deg: f32,
    /// Copies stacked on top of each other (crates), `>= 1`.
    pub stack: u8,
}

impl Piece {
    fn obb(&self) -> Obb {
        let yaw = self.yaw_deg.to_radians();
        let c = self.p + Vec2::from_angle(yaw).rotate(self.item.local_center());
        Obb::new(c, self.item.half(), yaw)
    }
}

/// A capture site's compound.
#[derive(Debug, Clone)]
pub(super) struct Compound {
    pub site_id: &'static str,
    /// Capture point (centre of the inner ring).
    pub capture: Vec2,
    pub walls: Vec<Wall>,
    pub pieces: Vec<Piece>,
    pub slots: CompoundSlots,
    /// Hard-cover objects within 600u of the capture point (wall runs, cover pieces, buildings).
    pub cover_600: usize,
}

/// Lay out every capture-site compound (called from `place_all_plots`).
pub(super) fn place_compounds(t: &mut Terrain) {
    type CompoundSpec = (&'static str, u32, f32, fn(&mut Plan<'_>));
    let order: [CompoundSpec; 8] = [
        ("radar_hill", 1, 0.0, radar_hill),
        ("rail_depot", 9, 0.0, rail_depot),
        ("westbrook", 2, 1.0, westbrook),
        ("eastvale", 7, -1.0, eastvale),
        ("kesselfeld", 3, -1.0, kesselfeld),
        ("hollow_farm", 6, 1.0, hollow_farm),
        ("millford_w", 4, 0.0, millford_w),
        ("millford_e", 5, -1.0, millford_e),
    ];
    for (id, cluster, yard, build) in order {
        let mut plan = Plan::new(t, id, cluster, yard);
        build(&mut plan);
        let (compound, plots) = plan.finish();
        t.plots.extend(plots);
        t.obstacles.extend(compound.walls.iter().map(|w| w.obb));
        t.obstacles.extend(
            compound
                .pieces
                .iter()
                .filter(|p| !matches!(p.item, Item::Prop(PropKind::WoodenFence)))
                .map(Piece::obb),
        );
        t.compounds.push(compound);
    }
}

fn compound<'t>(t: &'t Terrain, site_id: &str) -> Option<&'t Compound> {
    t.compounds.iter().find(|c| c.site_id == site_id)
}

/// Capture point of `site_id`: the centre of its compound's inner ring (site centre otherwise).
pub(super) fn capture_point(t: &Terrain, site_id: &str) -> Vec2 {
    compound(t, site_id).map_or_else(|| site(site_id).center, |c| c.capture)
}

/// Gameplay slots of the compound at `site_id` (empty for unknown ids).
pub(super) fn compound_slots(t: &Terrain, site_id: &str) -> CompoundSlots {
    compound(t, site_id)
        .map(|c| c.slots.clone())
        .unwrap_or_default()
}

/// Emit every compound wall as a world brush and keep scatter out of the inner yards.
pub(super) fn emit_brushes(t: &Terrain, out: &mut String, keep_out: &mut Vec<(Vec2, f32)>) {
    let _ = writeln!(out, "// capture-site compounds");
    for plot in &t.plots {
        frontages::emit(plot, out);
    }
    for c in &t.compounds {
        for w in &c.walls {
            super::push_ground_wall(t, out, &w.obb, w.height, w.style.shaders());
        }
        keep_out.push((c.capture, 560.0));
        tracing::debug!(site = c.site_id, cover_600 = c.cover_600, "compound cover");
    }
}

fn r1(v: f32) -> f32 {
    (v * 10.0).round() / 10.0
}

/// Every compound piece instance plus furnished interiors.
pub(super) fn compound_instances(
    t: &Terrain,
    prop_glbs: &[(String, Vec<u8>)],
    decor: &std::collections::BTreeSet<Decor>,
) -> Vec<EgwInstance> {
    let mut out = Vec::new();
    for c in &t.compounds {
        for piece in &c.pieces {
            let item = piece.item;
            let obb = piece.obb();
            let ground = Plan::samples(&obb, 1)
                .map(|q| t.height.sample(q.x, q.y))
                .fold(f32::INFINITY, f32::min);
            let mut pitch = 0.0f32;
            let mut z = ground - 1.0;
            if item.is_segment() {
                let half = item.half().x;
                let d = Vec2::from_angle(piece.yaw_deg.to_radians());
                let (q0, q1) = (piece.p - d * half, piece.p + d * half);
                let (h0, h1) = (t.height.sample(q0.x, q0.y), t.height.sample(q1.x, q1.y));
                let hm = t.height.sample(piece.p.x, piece.p.y);
                pitch = -(h1 - h0).atan2(2.0 * half).to_degrees();
                z = (0.5 * (h0 + h1)).min(hm) - 3.5;
            }
            let (lift, step) = match item {
                Item::Stock(m) => (m.ground_offset, m.bounds.1[2] - m.bounds.0[2]),
                Item::Prop(PropKind::SupplyCrate) => (0.0, 36.0),
                _ => (0.0, 0.0),
            };
            let lod_models = match item {
                Item::Prop(k) => k
                    .lod1_path()
                    .map(|lod1| {
                        vec![
                            EgwLodEntry {
                                max_distance: 2_000.0,
                                model_path: k.path(),
                            },
                            EgwLodEntry {
                                max_distance: 40_000.0,
                                model_path: lod1,
                            },
                        ]
                    })
                    .unwrap_or_default(),
                _ => Vec::new(),
            };
            for k in 0..piece.stack {
                let jitter = if k == 0 {
                    0.0
                } else {
                    f32::from(k) * 7.0 - 3.0
                };
                out.push(EgwInstance {
                    model_path: item.path(),
                    origin: [
                        r1(piece.p.x),
                        r1(piece.p.y),
                        r1(z + lift + step * f32::from(k)),
                    ],
                    angles_deg: [
                        r1(pitch),
                        r1((piece.yaw_deg + jitter).rem_euclid(360.0)),
                        0.0,
                    ],
                    scale: 1.0,
                    hlod_cluster: None,
                    // Hedgerows block sight in the occlusion system.
                    gameplay_occluder: matches!(
                        item,
                        Item::Prop(PropKind::Hedgerow | PropKind::HedgerowGap)
                    ),
                    portal_area: -1,
                    lod_models: lod_models.clone(),
                });
            }
        }
    }
    out.extend(furnish_interiors(t, prop_glbs, decor));
    out
}
