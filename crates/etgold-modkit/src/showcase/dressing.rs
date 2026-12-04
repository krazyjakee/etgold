//! Set dressing for Iron Valley (#138):
//! - Authored Blender `.glb` props: Rail Depot twin tracks, buffer stops, freight rolling stock
//!   (boxcars, gondolas, flatcar with deck cargo), loading platform freight (tarped cargo stacks,
//!   stacked crates, fuel drums), perimeter timber palisades, roadside directional signposts,
//!   farm/depot wooden fences, stacked timber log piles, and camp supply clusters under camo nets.
//! - Stock W:ET `.md3` / `.mdc` dressing referenced from `pak0.pk3` (sandbags, supply stands,
//!   dragon's teeth, barbed wire, PaK 75, portable field radar at HQ comms posts, rubble/bricks,
//!   barrels, cable spools, wrecked Opel Blitz trucks) with compile-time hull collision.

use etgold_bsp::{EgwInstance, EgwLodEntry};
use glam::Vec2;

use super::objectives::{CabinetKind, GameplayPlan};
use super::props::PropKind;
use super::stock::{self, StockModel};
use super::terrain::{
    HQ_X, Plot, RIVER_END_Y, RIVER_WATER_Z, Terrain, channel_depth, depot_platform,
    depot_rail_tracks, river_carve_weight, river_x, site,
};
use crate::noise::{SplitMix64, hash_u32};

struct Dresser<'a> {
    t: &'a Terrain,
    keep_out: &'a [(Vec2, f32)],
    out: Vec<EgwInstance>,
    /// Footprints `(centre, radius)` already dressed, so props never overlap.
    taken: Vec<(Vec2, f32)>,
}

fn round1(v: f32) -> f32 {
    (v * 10.0).round() / 10.0
}

fn prop_lods(kind: PropKind, near: f32) -> Vec<EgwLodEntry> {
    match kind.lod1_path() {
        Some(lod1) => vec![
            EgwLodEntry {
                max_distance: near,
                model_path: kind.path(),
            },
            EgwLodEntry {
                max_distance: 40_000.0,
                model_path: lod1,
            },
        ],
        None => Vec::new(),
    }
}

fn default_lod_near(kind: PropKind) -> f32 {
    match kind {
        PropKind::RailBoxcar
        | PropKind::RailFlatcar
        | PropKind::RailGondola
        | PropKind::CamoNetCanopy
        | PropKind::TimberPalisade
        | PropKind::RadarDishLarge
        | PropKind::RadioMast => 3_000.0,
        _ => 1_800.0,
    }
}

impl Dresser<'_> {
    /// Footprint `(centre, radius)` of `m` placed at `p` with `yaw_deg` / `scale` (XY bounds).
    fn footprint(m: &StockModel, p: Vec2, yaw_deg: f32, scale: f32) -> (Vec2, f32) {
        let (lo, hi) = m.bounds;
        let (lo, hi) = (Vec2::new(lo[0], lo[1]), Vec2::new(hi[0], hi[1]));
        let local = (lo + hi) * 0.5 * scale;
        let rot = Vec2::from_angle(yaw_deg.to_radians());
        (p + rot.rotate(local), (hi - lo).length() * 0.5 * scale)
    }

    /// Whether a prop of radius `r` fits at `p`: off roads, pads, the river, plots, obstacles,
    /// spawns / capture points and other dressing.
    fn free(&self, p: Vec2, r: f32, road_margin: f32) -> bool {
        let t = self.t;
        let lim = super::IRON_VALLEY_HALF_EXTENT - 400.0;
        if p.x.abs() > lim || p.y.abs() > lim {
            return false;
        }
        if t.road_clear.sample(p.x, p.y) < road_margin + r
            || channel_depth(p.x, p.y) > 1.0
            || river_carve_weight(p.x, p.y) > 0.01
            || t.height.sample(p.x, p.y) < RIVER_WATER_Z + 28.0
        {
            return false;
        }
        if t.height.normal(p.x, p.y).z < 0.85 {
            return false;
        }
        if t.plots.iter().any(|pl| pl.obb().contains(p, r + 8.0))
            || t.obstacles.iter().any(|o| o.contains(p, r + 16.0))
        {
            return false;
        }
        if t.bridges.iter().any(|b| {
            let mid = (b.a + b.b) * 0.5;
            (p - mid).length() < (b.b - b.a).length() * 0.5 + 300.0
        }) {
            return false;
        }
        !self
            .keep_out
            .iter()
            .chain(self.taken.iter())
            .any(|&(c, rad)| (p - c).length() < rad + r)
    }

    /// Lowest ground height sampled under a footprint of radius `r` around `c`.
    fn ground_min(&self, c: Vec2, r: f32) -> f32 {
        let mut z = self.t.height.sample(c.x, c.y);
        for k in 0..6 {
            let a = k as f32 * std::f32::consts::TAU / 6.0;
            let q = c + Vec2::new(a.cos(), a.sin()) * r * 0.7;
            z = z.min(self.t.height.sample(q.x, q.y));
        }
        z
    }

    /// Push an authored `.glb` prop with explicit `[pitch, yaw, roll]` angles and world `(x, y, z)`.
    #[allow(clippy::too_many_arguments)]
    fn push_authored_oriented(
        &mut self,
        kind: PropKind,
        p: Vec2,
        z: f32,
        angles_deg: [f32; 3],
        scale: f32,
        hlod_cluster: Option<u32>,
        occluder: bool,
        reserve_radius: Option<f32>,
    ) {
        self.out.push(EgwInstance {
            model_path: kind.path(),
            origin: [round1(p.x), round1(p.y), round1(z)],
            angles_deg: [
                round1(angles_deg[0]),
                round1(angles_deg[1].rem_euclid(360.0)),
                round1(angles_deg[2]),
            ],
            scale,
            hlod_cluster,
            gameplay_occluder: occluder,
            portal_area: -1,
            lod_models: prop_lods(kind, default_lod_near(kind)),
        });
        if let Some(r) = reserve_radius {
            self.taken.push((p, r));
        }
    }

    /// Push a linear modular segment (`WoodenFence` or `TimberPalisade`, length `2 * half_len`
    /// along local `+X`) pitched smoothly to follow the terrain between its two endpoints so
    /// neither end post floats on gentle slopes.
    fn push_segment_grounded(
        &mut self,
        kind: PropKind,
        p: Vec2,
        yaw_deg: f32,
        hlod_cluster: Option<u32>,
        reserve_radius: Option<f32>,
    ) -> bool {
        let half_len = kind.half_footprint().x;
        let dir = Vec2::from_angle(yaw_deg.to_radians());
        let p0 = p - dir * half_len;
        let p1 = p + dir * half_len;
        let h0 = self.t.height.sample(p0.x, p0.y);
        let hm = self.t.height.sample(p.x, p.y);
        let h1 = self.t.height.sample(p1.x, p1.y);
        if (h1 - h0).abs() > 42.0 {
            return false;
        }
        // Negative pitch in id Tech 3 tilts local `+X` upward (`forward.z = -sin(pitch)`).
        let pitch_deg = -(h1 - h0).atan2(2.0 * half_len).to_degrees();
        let z = (0.5 * (h0 + h1)).min(hm) - 3.5;
        self.push_authored_oriented(
            kind,
            p,
            z,
            [pitch_deg, yaw_deg, 0.0],
            1.0,
            hlod_cluster,
            false,
            reserve_radius,
        );
        true
    }

    /// Push an authored `.glb` prop at an exact world `(x, y, z)` (used for designed compound
    /// layouts such as the Rail Depot tracks, rolling stock, loading platform freight, and
    /// perimeter walls).
    #[allow(clippy::too_many_arguments)]
    fn push_authored_exact(
        &mut self,
        kind: PropKind,
        p: Vec2,
        z: f32,
        yaw_deg: f32,
        scale: f32,
        hlod_cluster: Option<u32>,
        occluder: bool,
        reserve_radius: Option<f32>,
    ) {
        self.push_authored_oriented(
            kind,
            p,
            z,
            [0.0, yaw_deg, 0.0],
            scale,
            hlod_cluster,
            occluder,
            reserve_radius,
        );
    }

    /// Place an authored `.glb` prop grounded on terrain when `free()` passes.
    fn place_authored(
        &mut self,
        kind: PropKind,
        p: Vec2,
        yaw_deg: f32,
        scale: f32,
        road_margin: f32,
    ) -> bool {
        let r = kind.half_footprint().length() * scale;
        if !self.free(p, r, road_margin) {
            return false;
        }
        let z = self.ground_min(p, r);
        self.push_authored_exact(kind, p, z, yaw_deg, scale, None, false, Some(r));
        true
    }

    /// Place `m` at `p` (yaw degrees, uniform scale) when it fits; returns whether it was placed.
    fn place(
        &mut self,
        m: StockModel,
        p: Vec2,
        yaw_deg: f32,
        scale: f32,
        road_margin: f32,
    ) -> bool {
        let (c, r) = Self::footprint(&m, p, yaw_deg, scale);
        if !self.free(c, r, road_margin) {
            return false;
        }
        let z = self.ground_min(c, r);
        self.out.push(EgwInstance {
            model_path: m.path.to_owned(),
            origin: [
                round1(p.x),
                round1(p.y),
                round1(z + m.ground_offset * scale),
            ],
            angles_deg: [0.0, round1(yaw_deg.rem_euclid(360.0)), 0.0],
            scale,
            hlod_cluster: None,
            gameplay_occluder: false,
            portal_area: -1,
            lod_models: Vec::new(),
        });
        self.taken.push((c, r));
        true
    }

    /// Place `m` at the first candidate that fits.
    fn place_any(
        &mut self,
        m: StockModel,
        candidates: &[Vec2],
        yaw_deg: f32,
        scale: f32,
        road_margin: f32,
    ) -> bool {
        candidates
            .iter()
            .any(|&p| self.place(m, p, yaw_deg, scale, road_margin))
    }
}

/// Plot-local point `(lx, ly)` in world XY (`+X` along the plot's yaw, `+Y` its left).
fn local(plot: &Plot, lx: f32, ly: f32) -> Vec2 {
    let yaw = plot.yaw_deg.to_radians();
    let u = Vec2::new(yaw.cos(), yaw.sin());
    plot.center + u * lx + u.perp() * ly
}

/// Mean top elevation of the Rail Depot concrete loading platform (matches `push_ground_wall`
/// with `height = 44.0` in `showcase.rs`).
fn depot_platform_top(t: &Terrain) -> f32 {
    let samples = depot_platform().samples();
    let mean = samples
        .iter()
        .map(|p| t.height.sample(p.x, p.y))
        .sum::<f32>()
        / samples.len() as f32;
    mean + 44.0
}

/// Place Rail Depot twin tracks, buffer stops, freight cars, loading platform cargo, perimeter
/// timber palisades, south entrance wooden fence, and spare sleeper log piles (concept art 04, 07).
fn dress_rail_depot(d: &mut Dresser<'_>) {
    let t = d.t;
    let depot = site("rail_depot").center;
    let tracks = depot_rail_tracks();
    // 1. Modular 256u rail track segments tiled end-to-end along both twin sidings (yaw = 90 -> +Y).
    //    `RAIL_TOP_Z = 14.0u` inside `rail_track.glb`; non-solid so vehicles roll smoothly over them.
    for track in tracks {
        for k in 0..9 {
            let p = Vec2::new(track.c.x, depot.y - 1_088.0 + k as f32 * 256.0);
            let z = t.height.sample(p.x, p.y);
            d.push_authored_exact(PropKind::RailTrack, p, z, 90.0, 1.0, Some(9), false, None);
        }
        // Heavy buffer stop at the northern dead-end of each siding (buffer discs face -X -> -Y).
        let stop_p = Vec2::new(track.c.x, depot.y + 1_040.0);
        let stop_z = t.height.sample(stop_p.x, stop_p.y);
        d.push_authored_exact(
            PropKind::RailBufferStop,
            stop_p,
            stop_z,
            90.0,
            1.0,
            Some(9),
            false,
            Some(56.0),
        );
    }

    // 2. Parked WWII freight rolling stock on both tracks (wheel treads at local Z=+1 rest flush
    //    on `RAIL_TOP_Z = 14.0u` when placed at `ground + 13.0`).
    let track0_x = tracks[0].c.x;
    let track1_x = tracks[1].c.x;
    for (kind, x, dy, occluder) in [
        // Track 0 (beside loading platform): boxcar + coupled gondola.
        (PropKind::RailBoxcar, track0_x, 180.0f32, true),
        (PropKind::RailGondola, track0_x, -220.0, false),
        // Track 1 (east siding): boxcar + gondola + flatbed car.
        (PropKind::RailBoxcar, track1_x, 640.0, true),
        (PropKind::RailGondola, track1_x, 220.0, false),
        (PropKind::RailFlatcar, track1_x, -200.0, false),
    ] {
        let p = Vec2::new(x, depot.y + dy);
        let z = t.height.sample(p.x, p.y) + 13.0;
        d.push_authored_exact(
            kind,
            p,
            z,
            90.0,
            1.0,
            Some(9),
            occluder,
            Some(kind.half_footprint().x * 0.55),
        );
    }
    // Cargo strapped onto the flatbed car deck (`rail_flatcar` plank deck top is local Z = +42.0).
    let flat_p = Vec2::new(track1_x, depot.y - 200.0);
    let flat_deck_z = t.height.sample(flat_p.x, flat_p.y) + 13.0 + 42.0;
    d.push_authored_exact(
        PropKind::TarpCargoStack,
        flat_p + Vec2::new(0.0, 68.0),
        flat_deck_z,
        90.0,
        1.0,
        Some(9),
        false,
        None,
    );
    d.push_authored_exact(
        PropKind::SupplyCrate,
        flat_p + Vec2::new(-16.0, -72.0),
        flat_deck_z,
        86.0,
        1.0,
        Some(9),
        false,
        None,
    );
    d.push_authored_exact(
        PropKind::SupplyCrate,
        flat_p + Vec2::new(16.0, -116.0),
        flat_deck_z,
        95.0,
        1.0,
        Some(9),
        false,
        None,
    );

    // 3. Loading platform freight (concept art 07): tarped cargo stacks, stacked wooden crates,
    //    and a 5-drum fuel cluster near the southern access ramp.
    let plat_z = depot_platform_top(t);
    for (dx, dy, yaw) in [(270.0f32, 235.0f32, 90.0f32), (275.0, -145.0, 88.0)] {
        d.push_authored_exact(
            PropKind::TarpCargoStack,
            depot + Vec2::new(dx, dy),
            plat_z,
            yaw,
            1.0,
            Some(9),
            false,
            None,
        );
    }
    // Single-tier & two-tier stacked crate clusters on the platform deck.
    for (dx, dy, dz, yaw) in [
        (240.0f32, 40.0f32, 0.0f32, 4.0f32),
        (294.0, 44.0, 0.0, -3.0),
        (267.0, 42.0, 36.0, 92.0),
        (244.0, -350.0, 0.0, 88.0),
        (292.0, -346.0, 0.0, 94.0),
        (256.0, -300.0, 0.0, 2.0),
        (268.0, -348.0, 36.0, 5.0),
        (258.0, 368.0, 0.0, -6.0),
        (312.0, 364.0, 0.0, 85.0),
    ] {
        d.push_authored_exact(
            PropKind::SupplyCrate,
            depot + Vec2::new(dx, dy),
            plat_z + dz,
            yaw,
            1.0,
            Some(9),
            false,
            None,
        );
    }
    for (dx, dy, yaw) in [
        (224.0f32, -486.0f32, 12.0f32),
        (256.0, -488.0, 110.0),
        (288.0, -484.0, 235.0),
        (240.0, -518.0, 48.0),
        (272.0, -520.0, 305.0),
    ] {
        d.push_authored_exact(
            PropKind::FuelDrum,
            depot + Vec2::new(dx, dy),
            plat_z,
            yaw,
            1.0,
            Some(9),
            false,
            None,
        );
    }

    // 4. Timber palisade perimeter wall enclosing the east/north-east siding and SW corner
    //    (192u seamlessly tileable segments; front planks at -Y, rear buttresses at +Y).
    for k in 0..10 {
        let p = depot + Vec2::new(940.0, -864.0 + k as f32 * 192.0);
        d.push_segment_grounded(PropKind::TimberPalisade, p, 90.0, Some(9), Some(48.0));
    }
    for k in 0..3 {
        let p = depot + Vec2::new(480.0 + k as f32 * 192.0, 1_120.0);
        d.push_segment_grounded(PropKind::TimberPalisade, p, 180.0, Some(9), Some(48.0));
    }
    for k in 0..3 {
        let p = depot + Vec2::new(-1_460.0, -768.0 + k as f32 * 192.0);
        d.push_segment_grounded(PropKind::TimberPalisade, p, -90.0, Some(9), Some(48.0));
    }

    // 5. Post-and-wire wooden fence flanking the south gravel approach (concept art 07),
    //    positioned clearly south of the SW warehouse wall (`y = -992`).
    for k in 0..3 {
        let p = depot + Vec2::new(-1_220.0 + k as f32 * 192.0, -1_100.0);
        d.push_segment_grounded(PropKind::WoodenFence, p, 0.0, Some(9), Some(36.0));
    }

    // 6. Spare timber sleepers / log piles along the eastern depot embankment (concept art 04).
    for (dx, dy, yaw) in [(1_060.0f32, -420.0f32, 92.0f32), (1_060.0, 180.0, 88.0)] {
        let p = depot + Vec2::new(dx, dy);
        let z = d.ground_min(p, 40.0);
        d.push_authored_exact(
            PropKind::TimberLogPile,
            p,
            z,
            yaw,
            1.0,
            Some(9),
            false,
            Some(64.0),
        );
    }
}

/// Place authored military & rural dressing across both HQs, Radar Hill, villages, farms,
/// crossroads, and agricultural field edges.
fn dress_authored_sites(d: &mut Dresser<'_>, rng: &mut SplitMix64) {
    let t = d.t;

    // 1. Axis HQ & Allies HQ: rear timber palisades, garage apron fuel/crate clusters, and
    //    portable field radar units beside each HQ's radio mast.
    for (team_sign, cluster) in [(-1.0f32, 0u32), (1.0, 8)] {
        let cx = team_sign * HQ_X;
        let face = -team_sign;
        // Rear palisade along x_rel = -1580 leaving a wide central highway gap (-480..+480).
        // `yaw = -90` (Axis) / `+90` (Allies) puts planks outward and buttresses inside the HQ.
        let pal_yaw = if face > 0.0 { -90.0 } else { 90.0 };
        for side in [-1.0f32, 1.0] {
            for k in 0..8 {
                let y = side * (624.0 + k as f32 * 192.0);
                let p = Vec2::new(cx + face * -1_580.0, y);
                d.push_segment_grounded(
                    PropKind::TimberPalisade,
                    p,
                    pal_yaw,
                    Some(cluster),
                    Some(48.0),
                );
            }
        }
        // Portable field radar station beside each HQ radio mast (keeps `stock::RADAR_DISH` +
        // `RADAR_TOP` active on the map while Radar Hill showcases the giant `radar_dish_large`).
        let pr_p = Vec2::new(cx + face * -1_100.0, 880.0 * face);
        let pr_z = t.height.sample(pr_p.x, pr_p.y) + stock::RADAR_DISH.ground_offset;
        let pr_yaw = if face > 0.0 { 25.0 } else { 205.0 };
        let base = EgwInstance {
            model_path: stock::RADAR_DISH.path.to_owned(),
            origin: [round1(pr_p.x), round1(pr_p.y), round1(pr_z)],
            angles_deg: [0.0, pr_yaw, 0.0],
            scale: 1.0,
            hlod_cluster: Some(cluster),
            gameplay_occluder: false,
            portal_area: -1,
            lod_models: Vec::new(),
        };
        d.out.push(base.clone());
        d.out.push(EgwInstance {
            model_path: stock::RADAR_TOP.path.to_owned(),
            ..base
        });
        d.taken.push((pr_p, 110.0));
    }

    // 2. Supplies tucked neatly under every `CamoNetCanopy` (HQs, Radar Hill, Rail Depot):
    //    one tarped cargo stack + two wooden supply crates + two fuel drums centered cleanly
    //    inside the sheltered footprint (open walk-under front is +X).
    for plot in t.plots.iter().filter(|p| p.kind == PropKind::CamoNetCanopy) {
        let base_z = plot.z;
        let tarp_p = local(plot, -8.0, -16.0);
        d.push_authored_exact(
            PropKind::TarpCargoStack,
            tarp_p,
            t.height.sample(tarp_p.x, tarp_p.y).max(base_z),
            plot.yaw_deg,
            1.0,
            Some(plot.cluster),
            false,
            None,
        );
        let c1_p = local(plot, -24.0, 38.0);
        let c1_z = t.height.sample(c1_p.x, c1_p.y).max(base_z);
        d.push_authored_exact(
            PropKind::SupplyCrate,
            c1_p,
            c1_z,
            plot.yaw_deg + 8.0,
            1.0,
            Some(plot.cluster),
            false,
            None,
        );
        d.push_authored_exact(
            PropKind::SupplyCrate,
            c1_p,
            c1_z + 36.0,
            plot.yaw_deg - 6.0,
            1.0,
            Some(plot.cluster),
            false,
            None,
        );
        for (lx, ly) in [(24.0f32, 42.0f32), (50.0, 38.0)] {
            let dp = local(plot, lx, ly);
            d.push_authored_exact(
                PropKind::FuelDrum,
                dp,
                t.height.sample(dp.x, dp.y).max(base_z),
                plot.yaw_deg,
                1.0,
                Some(plot.cluster),
                false,
                None,
            );
        }
    }

    // 3. Radar Hill summit crate & fuel stacks tucked right behind the front sandbag arcs
    //    (concept art 06).
    let radar = site("radar_hill").center;
    for (dx, dy, dz, yaw) in [
        (-180.0f32, -555.0f32, 0.0f32, 12.0f32),
        (-132.0, -562.0, 0.0, -8.0),
        (-156.0, -558.0, 36.0, 4.0),
        (140.0, -555.0, 0.0, -14.0),
        (190.0, -560.0, 0.0, 6.0),
    ] {
        let p = radar + Vec2::new(dx, dy);
        let z = t.height.sample(p.x, p.y) + dz;
        d.push_authored_exact(
            PropKind::SupplyCrate,
            p,
            z,
            yaw,
            1.0,
            Some(1),
            false,
            if dz == 0.0 { Some(32.0) } else { None },
        );
    }

    // 4. HQ Garage aprons: neat fuel drum & crate clusters outside the side walls (leaving all
    //    three drive-in bays 100% open).
    for plot in t.plots.iter().filter(|p| p.kind == PropKind::HqGarage) {
        let half = plot.kind.half_footprint();
        for k in 0..3 {
            let p = local(plot, half.x + 28.0, -64.0 + k as f32 * 34.0);
            let z = t.height.sample(p.x, p.y);
            d.push_authored_exact(
                PropKind::FuelDrum,
                p,
                z,
                rng.range(0.0, 360.0),
                1.0,
                Some(plot.cluster),
                false,
                Some(18.0),
            );
        }
        let crate_p = local(plot, -half.x - 36.0, -40.0);
        let crate_z = t.height.sample(crate_p.x, crate_p.y);
        d.push_authored_exact(
            PropKind::SupplyCrate,
            crate_p,
            crate_z,
            plot.yaw_deg + 90.0,
            1.0,
            Some(plot.cluster),
            false,
            Some(30.0),
        );
    }

    // 5. Village & Millford squares (concept art 05, 08): wooden supply crates & tarped cargo
    //    tucked behind the square sandbag cover arcs.
    for (site_id, road_name) in [
        ("westbrook", "north_road"),
        ("eastvale", "south_road"),
        ("millford_w", "highway"),
        ("millford_e", "highway"),
    ] {
        let c = site(site_id).center;
        let road = t.road(road_name);
        let k0 = road.closest(c);
        let tangent = road.tangent(k0);
        let across = tangent.perp();
        let yaw = tangent.y.atan2(tangent.x).to_degrees();
        for side in [-1.0f32, 1.0] {
            let tarp_p = road.points[k0]
                + tangent * (side * 40.0)
                + across * side * (road.half_width + 145.0);
            d.place_authored(PropKind::TarpCargoStack, tarp_p, yaw + 4.0, 1.0, 32.0);
            for (along, extra) in [(-145.0f32, 136.0f32), (145.0, 136.0)] {
                let cp =
                    road.points[k0] + tangent * along + across * side * (road.half_width + extra);
                if d.place_authored(PropKind::SupplyCrate, cp, yaw + 12.0 * side, 1.0, 32.0)
                    && side > 0.0
                {
                    let z = d.ground_min(cp, 24.0) + 36.0;
                    d.push_authored_exact(
                        PropKind::SupplyCrate,
                        cp,
                        z,
                        yaw - 10.0,
                        1.0,
                        None,
                        false,
                        None,
                    );
                }
            }
        }
    }

    // 6. Directional roadside signposts at village squares and major road junctions (concept art 05).
    let signpost_targets: [(&str, Vec2); 10] = [
        ("highway", site("millford_w").center),
        ("highway", site("millford_e").center),
        ("north_road", site("westbrook").center),
        ("south_road", site("eastvale").center),
        ("south_road", site("kesselfeld").center),
        ("north_road", site("hollow_farm").center),
        ("north_road", Vec2::new(3_400.0, 12_450.0)),
        ("south_road", Vec2::new(-4_500.0, -12_350.0)),
        ("highway", Vec2::new(-4_800.0, 220.0)),
        ("highway", Vec2::new(5_000.0, -220.0)),
    ];
    for (road_name, target) in signpost_targets {
        let road = t.road(road_name);
        let k0 = road.closest(target);
        let tangent = road.tangent(k0);
        let across = tangent.perp();
        let yaw = tangent.y.atan2(tangent.x).to_degrees();
        'sign: for along in [
            0.0f32, 160.0, -160.0, 320.0, -320.0, 520.0, -520.0, 680.0, -680.0,
        ] {
            for side in [1.0f32, -1.0] {
                let p =
                    road.points[k0] + tangent * along + across * side * (road.half_width + 64.0);
                if d.place_authored(PropKind::RoadSignpost, p, yaw, 1.0, 24.0) {
                    break 'sign;
                }
            }
        }
    }

    // 7. Farms, barns & warehouses: timber log piles, fuel drums, and cargo beside buildings.
    for plot in &t.plots {
        let half = plot.kind.half_footprint();
        match plot.kind {
            PropKind::Barn | PropKind::Farmhouse => {
                // Stacked timber log pile along the quiet rear/side wall (keeping the barn's wide
                // +-X drive-through gable openings completely clear).
                let candidates = if plot.kind == PropKind::Barn {
                    [
                        (local(plot, -110.0, half.y + 56.0), plot.yaw_deg),
                        (local(plot, 110.0, half.y + 56.0), plot.yaw_deg),
                        (local(plot, 0.0, half.y + 72.0), plot.yaw_deg),
                    ]
                } else {
                    [
                        (local(plot, half.x + 86.0, 60.0), plot.yaw_deg + 90.0),
                        (local(plot, -half.x - 86.0, 60.0), plot.yaw_deg + 90.0),
                        (local(plot, 0.0, half.y + 84.0), plot.yaw_deg),
                    ]
                };
                for (p, yaw) in candidates {
                    if d.place_authored(PropKind::TimberLogPile, p, yaw, 1.0, 32.0) {
                        break;
                    }
                }
                if plot.kind == PropKind::Barn {
                    let dp = local(plot, -half.x + 48.0, half.y + 30.0);
                    d.place_authored(PropKind::FuelDrum, dp, rng.range(0.0, 360.0), 1.0, 24.0);
                    let dp2 = local(plot, -half.x + 82.0, half.y + 30.0);
                    d.place_authored(PropKind::FuelDrum, dp2, rng.range(0.0, 360.0), 1.0, 24.0);
                }
            }
            PropKind::Warehouse => {
                let tp = local(plot, half.x + 82.0, 90.0);
                d.place_authored(PropKind::TarpCargoStack, tp, plot.yaw_deg + 90.0, 1.0, 32.0);
                let cp = local(plot, -half.x - 56.0, half.y - 40.0);
                d.place_authored(PropKind::SupplyCrate, cp, plot.yaw_deg, 1.0, 28.0);
            }
            _ => {}
        }
    }

    // 8. Rural wooden post-and-wire fences bordering agricultural fields (concept art 03, 04, 08),
    //    leaving open gateways so vehicles and infantry never get trapped.
    let mut fence_count = 0usize;
    const MAX_FIELD_FENCES: usize = 140;
    for (fi, field) in t.fields.iter().enumerate() {
        if fence_count >= MAX_FIELD_FENCES {
            break;
        }
        let obb = &field.obb;
        let u = obb.u;
        let v = u.perp();
        let yaw_x = u.y.atan2(u.x).to_degrees();
        let yaw_y = v.y.atan2(v.x).to_degrees();
        let h = hash_u32(fi as u32 ^ 0xfe1d_fece);
        // Fence 1 long edge (+-Y) and 1 short edge (+-X) per field, with a 1-segment gap in the
        // middle as an open farm gate.
        let side_y = if h & 1 == 0 { 1.0 } else { -1.0 };
        let side_x = if h & 2 == 0 { 1.0 } else { -1.0 };
        let seg_len = 192.0f32;
        let nx = ((obb.half.x * 2.0) / seg_len).floor() as i32;
        let mid_x = nx / 2;
        for i in 0..nx {
            if fence_count >= MAX_FIELD_FENCES {
                break;
            }
            if i == mid_x {
                continue; // Open gateway
            }
            let along = -obb.half.x + (i as f32 + 0.5) * seg_len;
            let p = obb.c + u * along + v * (side_y * (obb.half.y + 12.0));
            if d.free(p, 36.0, 48.0)
                && t.height.normal(p.x, p.y).z >= 0.92
                && d.push_segment_grounded(PropKind::WoodenFence, p, yaw_x, None, Some(36.0))
            {
                fence_count += 1;
            }
        }
        let ny = ((obb.half.y * 2.0) / seg_len).floor() as i32;
        let mid_y = ny / 2;
        for j in 0..ny {
            if fence_count >= MAX_FIELD_FENCES {
                break;
            }
            if j == mid_y {
                continue;
            }
            let along = -obb.half.y + (j as f32 + 0.5) * seg_len;
            let p = obb.c + u * (side_x * (obb.half.x + 12.0)) + v * along;
            if d.free(p, 36.0, 48.0)
                && t.height.normal(p.x, p.y).z >= 0.92
                && d.push_segment_grounded(PropKind::WoodenFence, p, yaw_y, None, Some(36.0))
            {
                fence_count += 1;
            }
        }
    }

    // 9. Rural haystacks in mown pastures & farmyards, plus ruined stone field walls along
    //    bocage borders and mid-valley approaches for infantry cover across open ground.
    let mut haystack_count = 0usize;
    for (fi, field) in t.fields.iter().enumerate() {
        let obb = &field.obb;
        let u = obb.u;
        let v = u.perp();
        let yaw_x = u.y.atan2(u.x).to_degrees();
        let h = hash_u32(fi as u32 ^ 0x4a75_7ac4);
        if !field.plowed && haystack_count < 48 {
            let clusters = 2 + (h % 2) as i32;
            for k in 0..clusters {
                let hk = hash_u32(h ^ (k as u32).wrapping_mul(0x9e37_79b9));
                let lx = ((hk % 1000) as f32 / 1000.0 - 0.5) * obb.half.x * 1.4;
                let ly = (((hk >> 10) % 1000) as f32 / 1000.0 - 0.5) * obb.half.y * 1.3;
                let p = obb.c + u * lx + v * ly;
                if d.place_authored(
                    PropKind::Haystack,
                    p,
                    (hk % 360) as f32,
                    0.9 + ((hk >> 20) % 25) as f32 / 100.0,
                    64.0,
                ) {
                    haystack_count += 1;
                }
            }
        }

        // Ruined stone walls on the opposite edge from wooden fences on every third field.
        if fi.is_multiple_of(3) {
            let side_y = if h & 1 == 0 { -1.0 } else { 1.0 };
            let seg_len = 240.0_f32;
            let nx = ((obb.half.x * 2.0) / seg_len).floor() as i32;
            for i in 0..nx {
                if (i + fi as i32) % 3 == 1 {
                    continue; // Leave wide tactical gaps for movement
                }
                let along = -obb.half.x + (i as f32 + 0.5) * seg_len;
                let p = obb.c + u * along + v * (side_y * (obb.half.y + 24.0));
                if d.free(p, 52.0, 72.0) && t.height.normal(p.x, p.y).z >= 0.88 {
                    d.push_segment_grounded(PropKind::StoneWallRuined, p, yaw_x, None, Some(52.0));
                }
            }
        }
    }

    // Extra haystacks tucked beside farmhouses & barns.
    for plot in t.plots.iter().filter(|p| p.kind == PropKind::Farmhouse) {
        let hp = local(plot, -plot.kind.half_footprint().x - 165.0, 90.0);
        d.place_authored(PropKind::Haystack, hp, plot.yaw_deg + 15.0, 0.95, 48.0);
    }

    // Roadside & mid-valley hill ruined stone wall cover positions breaking up long sightlines.
    let wall_spots = [
        (Vec2::new(-5_600.0, 1_850.0), 18.0_f32),
        (Vec2::new(-5_360.0, 1_940.0), 22.0),
        (Vec2::new(-5_400.0, -1_750.0), -16.0),
        (Vec2::new(5_600.0, -1_850.0), 198.0),
        (Vec2::new(5_360.0, -1_940.0), 202.0),
        (Vec2::new(5_400.0, 1_750.0), 164.0),
        (Vec2::new(1_100.0, 11_800.0), 35.0),
        (Vec2::new(-1_600.0, 9_400.0), -28.0),
        (Vec2::new(-4_800.0, -11_200.0), 42.0),
        (Vec2::new(4_200.0, -9_800.0), -35.0),
        (Vec2::new(-8_200.0, 4_200.0), 75.0),
        (Vec2::new(8_200.0, -4_200.0), 255.0),
    ];
    for (p, yaw) in wall_spots {
        if d.free(p, 56.0, 110.0) && t.height.normal(p.x, p.y).z >= 0.82 {
            d.push_segment_grounded(PropKind::StoneWallRuined, p, yaw, None, Some(64.0));
        }
    }
}

/// Every dressing instance (authored `.glb` site dressing + stock `pak0.pk3` models), deterministic.
pub(super) fn stock_dressing(
    t: &Terrain,
    keep_out: &[(Vec2, f32)],
    gameplay: &GameplayPlan,
) -> Vec<EgwInstance> {
    let mut d = Dresser {
        t,
        keep_out,
        out: Vec::new(),
        taken: Vec::new(),
    };
    let mut rng = SplitMix64::new(0x0d7e_55ed);

    // Gameplay set pieces first: supply stands at every cabinet, sandbag cover in front of spawn
    // groups, at HQ spawn lines and around strongpoints.
    dress_gameplay(&mut d, gameplay);

    // First: authored Iron Valley rail depot, camp, village, signpost, and farm fence props.
    dress_rail_depot(&mut d);
    dress_authored_sites(&mut d, &mut rng);

    // Sandbag walls: two stock sandbag piles per plot, end to end.
    for plot in t.plots.iter().filter(|p| p.kind == PropKind::Sandbags) {
        for lx in [-58.0f32, 58.0] {
            let p = local(plot, lx, 0.0);
            let z = t.height.sample(p.x, p.y) + stock::SANDBAGS.ground_offset;
            d.out.push(EgwInstance {
                model_path: stock::SANDBAGS.path.to_owned(),
                origin: [round1(p.x), round1(p.y), round1(z)],
                angles_deg: [0.0, round1(plot.yaw_deg), 0.0],
                scale: 1.0,
                hlod_cluster: Some(plot.cluster),
                gameplay_occluder: false,
                portal_area: -1,
                lod_models: Vec::new(),
            });
        }
        d.taken.push((plot.center, 140.0));
    }

    // HQs: dragon's teeth across the approaches (supply stands come from the HQ cabinets), and
    // a supply dump behind each sandbagged spawn line.
    for sign in [-1.0f32, 1.0] {
        let cx = sign * HQ_X;
        let face = -sign;
        let facing = if face > 0.0 { 0.0 } else { 180.0 };
        for s in [-1.0f32, 1.0] {
            let at = |x: f32, y: f32| Vec2::new(cx + face * x, s * y);
            d.place_authored(PropKind::TarpCargoStack, at(-960.0, 560.0), 90.0, 1.0, 24.0);
            for (x, y, yaw) in [(-960.0f32, 700.0f32, 4.0f32), (-1_010.0, 760.0, 92.0)] {
                if d.place_authored(PropKind::SupplyCrate, at(x, y), yaw, 1.0, 24.0) {
                    let p = at(x, y);
                    let z = d.ground_min(p, 24.0) + 36.0;
                    d.push_authored_exact(
                        PropKind::SupplyCrate,
                        p,
                        z,
                        yaw + 7.0,
                        1.0,
                        None,
                        false,
                        None,
                    );
                }
            }
            for k in 0..4 {
                let p = at(
                    -930.0 + (k % 2) as f32 * 30.0,
                    840.0 + (k / 2) as f32 * 30.0,
                );
                d.place_authored(PropKind::FuelDrum, p, rng.range(0.0, 360.0), 1.0, 24.0);
            }
        }
        let mut slot = 0;
        let mut y = -2_700.0f32;
        while y <= 2_700.0 {
            slot += 1;
            // Gaps every fifth slot keep the line passable on foot.
            if slot % 5 != 0 {
                let p = Vec2::new(cx + face * 1_150.0 + rng.range(-20.0, 20.0), y);
                let yaw = facing + rng.range(-12.0, 12.0);
                d.place(stock::DRAGON_TEETH, p, yaw, 1.0, 320.0);
            }
            y += 150.0;
        }
    }

    // Bunkers: barbed wire screens in front, a PaK 75 beside the first ones.
    let mut guns = 0;
    for plot in t.plots.iter().filter(|p| p.kind == PropKind::Bunker) {
        let front = -plot.kind.half_footprint().y - 180.0;
        for lx in [-270.0f32, 10.0] {
            let p = local(plot, lx, front);
            d.place(stock::BARBWIRE, p, plot.yaw_deg, 1.0, 40.0);
        }
        if guns < 4 {
            let hx = plot.kind.half_footprint().x;
            let spots: Vec<Vec2> = [
                local(plot, hx + 320.0, -160.0),
                local(plot, -hx - 320.0, -160.0),
                local(plot, hx + 420.0, 120.0),
                local(plot, -hx - 420.0, 120.0),
            ]
            .into_iter()
            // Keep the wide PaK 75 pedestal strictly on flat ground so it never overhangs a slope.
            .filter(|p| t.height.normal(p.x, p.y).z >= 0.95)
            .collect();
            if d.place_any(stock::PAK75, &spots, plot.yaw_deg - 90.0, 1.0, 60.0) {
                guns += 1;
            }
        }
    }
    // Place any remaining PaK 75 anti-tank guns flanking flat valley strongpoints (well clear of
    // the 260u strongpoint keep-out and roads).
    for sp in &t.strongpoints {
        if guns >= 4 {
            break;
        }
        let fwd = Vec2::from_angle(sp.yaw);
        let side = fwd.perp();
        let yaw_deg = sp.yaw.to_degrees() - 90.0;
        let spots: Vec<Vec2> = [
            sp.center + side * 660.0,
            sp.center - side * 660.0,
            sp.center + side * 780.0 - fwd * 140.0,
            sp.center - side * 780.0 - fwd * 140.0,
            sp.center - fwd * 680.0,
        ]
        .into_iter()
        .filter(|p| t.height.normal(p.x, p.y).z >= 0.94)
        .collect();
        if d.place_any(stock::PAK75, &spots, yaw_deg, 1.0, 60.0) {
            guns += 1;
        }
    }

    // Bridgehead defenses: dragon's teeth + sandbags flanking all three bridges on flat
    // road shoulders off the carriageway (concept art 02, 05, 09).
    for b in &t.bridges {
        let dir = (b.b - b.a).normalize_or_zero();
        let across = dir.perp();
        let yaw = dir.y.atan2(dir.x).to_degrees();
        for (end, out_dir) in [(b.a, -dir), (b.b, dir)] {
            for side in [-1.0f32, 1.0] {
                let teeth = end + out_dir * 260.0 + across * side * (b.half_width + 78.0);
                let z = t.height.sample(teeth.x, teeth.y);
                let flat = t.height.normal(teeth.x, teeth.y).z >= 0.94
                    && river_carve_weight(teeth.x, teeth.y) < 0.01;
                if flat && z > RIVER_WATER_Z + 80.0 && t.road_clear.sample(teeth.x, teeth.y) >= 40.0
                {
                    d.out.push(EgwInstance {
                        model_path: stock::DRAGON_TEETH.path.to_owned(),
                        origin: [
                            round1(teeth.x),
                            round1(teeth.y),
                            round1(z + stock::DRAGON_TEETH.ground_offset),
                        ],
                        angles_deg: [0.0, round1(yaw.rem_euclid(360.0)), 0.0],
                        scale: 1.0,
                        hlod_cluster: None,
                        gameplay_occluder: false,
                        portal_area: -1,
                        lod_models: Vec::new(),
                    });
                    d.taken.push((teeth, 64.0));
                }
                let bags = end + out_dir * 380.0 + across * side * (b.half_width + 115.0);
                let bz = t.height.sample(bags.x, bags.y);
                let bflat = t.height.normal(bags.x, bags.y).z >= 0.94
                    && river_carve_weight(bags.x, bags.y) < 0.01;
                if bflat && bz > RIVER_WATER_Z + 80.0 && t.road_clear.sample(bags.x, bags.y) >= 56.0
                {
                    d.out.push(EgwInstance {
                        model_path: stock::SANDBAGS.path.to_owned(),
                        origin: [
                            round1(bags.x),
                            round1(bags.y),
                            round1(bz + stock::SANDBAGS.ground_offset),
                        ],
                        angles_deg: [0.0, round1((yaw + 90.0).rem_euclid(360.0)), 0.0],
                        scale: 1.0,
                        hlod_cluster: None,
                        gameplay_occluder: false,
                        portal_area: -1,
                        lod_models: Vec::new(),
                    });
                    d.taken.push((bags, 72.0));
                }
            }
        }
    }

    // Objective square sandbag cover arcs around Westbrook, Eastvale and Millford squares
    // (concept art 05, 08, 09), placed off the road carriageway.
    for (site_id, road_name) in [
        ("westbrook", "north_road"),
        ("eastvale", "south_road"),
        ("millford_w", "highway"),
        ("millford_e", "highway"),
    ] {
        let c = site(site_id).center;
        let road = t.road(road_name);
        let k0 = road.closest(c);
        let tangent = road.tangent(k0);
        let across = tangent.perp();
        let yaw = tangent.y.atan2(tangent.x).to_degrees();
        for side in [-1.0f32, 1.0] {
            for along in [-110.0f32, 110.0] {
                let p =
                    road.points[k0] + tangent * along + across * side * (road.half_width + 78.0);
                let z = t.height.sample(p.x, p.y);
                let blocked = t.plots.iter().any(|pl| pl.obb().contains(p, 56.0))
                    || t.road_clear.sample(p.x, p.y) < 32.0
                    || z < RIVER_WATER_Z + 48.0;
                if !blocked {
                    d.out.push(EgwInstance {
                        model_path: stock::SANDBAGS.path.to_owned(),
                        origin: [
                            round1(p.x),
                            round1(p.y),
                            round1(z + stock::SANDBAGS.ground_offset),
                        ],
                        angles_deg: [0.0, round1(yaw.rem_euclid(360.0)), 0.0],
                        scale: 1.0,
                        hlod_cluster: None,
                        gameplay_occluder: false,
                        portal_area: -1,
                        lod_models: Vec::new(),
                    });
                    d.taken.push((p, 68.0));
                }
            }
        }
    }

    // Village and farm buildings: rubble and bricks against the walls; barrels at barns and
    // warehouses; cable spools and lorry wrecks in the depot.
    for (i, plot) in t.plots.iter().enumerate() {
        let half = plot.kind.half_footprint();
        let h = hash_u32(i as u32 ^ 0x5eed_d7e5);
        match plot.kind {
            PropKind::House | PropKind::Cottage | PropKind::Farmhouse | PropKind::Church => {
                for k in 0..3u32 {
                    let hk = hash_u32(h ^ k.wrapping_mul(0x9e37_79b9));
                    let along = ((hk % 1000) as f32 / 1000.0 - 0.5) * 1.6 * half.x;
                    let side = if hk & 1 == 0 { -1.0 } else { 1.0 };
                    let p = local(plot, along, side * (half.y + 90.0));
                    let m = match hk % 3 {
                        0 => stock::RUBBLE_LARGE,
                        1 => stock::BRICKS,
                        _ => stock::RUBBLE_MEDIUM,
                    };
                    let scale = 2.0 + (hk >> 12) as f32 % 10.0 / 10.0;
                    d.place(m, p, (hk >> 4) as f32 % 360.0, scale, 24.0);
                }
            }
            PropKind::Barn | PropKind::Warehouse => {
                let corner = local(plot, half.x + 48.0, -half.y + 70.0);
                let along = Vec2::from_angle(plot.yaw_deg.to_radians()).perp();
                for k in 0..4 {
                    let p = corner + along * (k as f32 * 32.0) + Vec2::splat(rng.range(-4.0, 4.0));
                    d.place(stock::BARREL, p, rng.range(0.0, 360.0), 1.0, 24.0);
                }
                if plot.kind == PropKind::Warehouse {
                    for k in 0..2 {
                        let p = local(plot, -half.x - 90.0, -80.0 + k as f32 * 140.0);
                        d.place(stock::SPOOL, p, plot.yaw_deg, 1.0, 40.0);
                    }
                    let spots = [
                        local(plot, -140.0, -half.y - 260.0),
                        local(plot, -140.0, half.y + 260.0),
                        local(plot, half.x + 300.0, 200.0),
                    ];
                    d.place_any(stock::TRUCK_WRECK, &spots, plot.yaw_deg + 8.0, 1.0, 80.0);
                }
            }
            _ => {}
        }
    }

    // A burnt-out lorry on the verge of each farm track.
    for id in ["kesselfeld", "hollow_farm", "millford_w", "eastvale"] {
        let c = site(id).center;
        let spots: Vec<Vec2> = (0..12)
            .map(|k| {
                let a = k as f32 * std::f32::consts::TAU / 12.0 + 0.3;
                c + Vec2::new(a.cos(), a.sin()) * 900.0
            })
            .collect();
        d.place_any(stock::TRUCK_WRECK, &spots, 25.0, 1.0, 100.0);
    }

    // Battlefield sandbag & rubble cover on select artillery crater rims.
    for (ci, cr) in t.craters.iter().enumerate() {
        if !ci.is_multiple_of(3) {
            continue;
        }
        let h = hash_u32(ci as u32 ^ 0xc4a7_e411);
        let ang = (h % 360) as f32 * std::f32::consts::TAU / 360.0;
        let rim_p = cr.center + Vec2::new(ang.cos(), ang.sin()) * (cr.radius * 0.95);
        let yaw = ang.to_degrees() + 90.0;
        d.place(stock::SANDBAGS, rim_p, yaw, 1.0, 64.0);
        let rub_p = cr.center - Vec2::new(ang.cos(), ang.sin()) * (cr.radius * 0.88);
        d.place(stock::RUBBLE_LARGE, rub_p, yaw + 35.0, 2.2, 48.0);
    }

    // Fortified wartime river blockades at the north and south ends of the valley: bank-to-bank
    // waterline barbed-wire fences, timber boom pilings, dragon's teeth, and bank sandbag nests.
    dress_river_end_barriers(&mut d);
    d.out
}

/// Stock model instance at an exact spot (no free-space test), lifted by its ground offset.
fn push_stock_exact(d: &mut Dresser<'_>, m: StockModel, p: Vec2, z: f32, yaw_deg: f32) {
    d.out.push(EgwInstance {
        model_path: m.path.to_owned(),
        origin: [round1(p.x), round1(p.y), round1(z + m.ground_offset)],
        angles_deg: [0.0, round1(yaw_deg.rem_euclid(360.0)), 0.0],
        scale: 1.0,
        hlod_cluster: None,
        gameplay_occluder: false,
        portal_area: -1,
        lod_models: Vec::new(),
    });
}

/// Visual models of the gameplay plan: stock `stand_health` / `stand_ammo` supply stands at
/// every cabinet and stock sandbag piles (one or two courses) for planned cover.
fn dress_gameplay(d: &mut Dresser<'_>, plan: &GameplayPlan) {
    let t = d.t;
    for c in &plan.cabinets {
        let m = match c.kind {
            CabinetKind::Health => stock::STAND_HEALTH,
            CabinetKind::Supply => stock::STAND_AMMO,
        };
        let z = d.ground_min(c.pos, 20.0);
        // The stands' shelves face local +X; turn them to face the players.
        push_stock_exact(d, m, c.pos, z, c.yaw_deg + 180.0);
        d.taken.push((c.pos, 40.0));
    }
    for s in &plan.sandbags {
        let z = d.ground_min(s.pos, 48.0);
        push_stock_exact(d, stock::SANDBAGS, s.pos, z, s.yaw_deg);
        if s.stacked {
            // Second course offset half a bag so the joints interlock.
            let along = Vec2::from_angle(s.yaw_deg.to_radians());
            push_stock_exact(
                d,
                stock::SANDBAGS,
                s.pos + along * 6.0,
                z + 28.0,
                s.yaw_deg + 180.0,
            );
        }
        d.taken.push((s.pos, 64.0));
    }
    let _ = t;
}

/// Place visual river-end blockades at `y = ±RIVER_END_Y`: double rows of barbed wire strung
/// across the water surface and climbing both gorge banks, timber boom pilings rising out of the
/// river, dragon's teeth along the shallow flanks, and sandbagged bank overlooks.
fn dress_river_end_barriers(d: &mut Dresser<'_>) {
    let t = d.t;
    for sign in [-1.0_f32, 1.0] {
        let y_bar = sign * RIVER_END_Y;
        let rx = river_x(y_bar);
        let dx_dy = (river_x(y_bar + 128.0) - river_x(y_bar - 128.0)) / 256.0;
        let out_dir = Vec2::new(sign * dx_dy, sign).normalize();
        let across = out_dir.perp();
        let base = Vec2::new(rx, y_bar);
        let yaw_across = across.y.atan2(across.x).to_degrees();
        let yaw_inward = (-out_dir).y.atan2((-out_dir).x).to_degrees();

        // 1. Double row of barbed wire across the water surface and climbing up both banks.
        for (row_idx, &along_out) in [-18.0_f32, 42.0].iter().enumerate() {
            let start_u = if row_idx == 0 { -960.0_f32 } else { -760.0 };
            let end_u = if row_idx == 0 { 760.0_f32 } else { 580.0 };
            let mut u = start_u;
            while u <= end_u {
                let p = base + across * u + out_dir * along_out;
                let p_mid = p + across * 130.0;
                let h = t.height.sample(p_mid.x, p_mid.y);
                let z = if h < RIVER_WATER_Z + 4.0 {
                    // Half-submerged waterline barbed wire across the channel.
                    RIVER_WATER_Z + 2.0 + if row_idx == 1 { 10.0 } else { 0.0 }
                } else {
                    h + stock::BARBWIRE.ground_offset - 2.0
                };
                d.out.push(EgwInstance {
                    model_path: stock::BARBWIRE.path.to_owned(),
                    origin: [round1(p.x), round1(p.y), round1(z)],
                    angles_deg: [0.0, round1(yaw_across.rem_euclid(360.0)), 0.0],
                    scale: 1.0,
                    hlod_cluster: None,
                    gameplay_occluder: false,
                    portal_area: -1,
                    lod_models: Vec::new(),
                });
                u += 220.0;
            }
        }

        // 2. Heavy timber palisade boom sections framing the river channel and climbing the banks.
        for &(u, along_out, yaw_off) in &[
            (-780.0_f32, -24.0_f32, 0.0_f32),
            (-540.0, -26.0, 0.0),
            (-280.0, -32.0, 8.0),
            (0.0, -36.0, 0.0),
            (280.0, -32.0, -8.0),
            (540.0, -26.0, 0.0),
            (780.0, -24.0, 0.0),
        ] {
            let p = base + across * u + out_dir * along_out;
            let h = t.height.sample(p.x, p.y);
            let z = if h < RIVER_WATER_Z + 6.0 {
                // Anchor timber posts underwater so weathered tops protrude above the surface.
                RIVER_WATER_Z - 46.0
            } else {
                h - 8.0
            };
            d.push_authored_exact(
                PropKind::TimberPalisade,
                p,
                z,
                yaw_across + yaw_off,
                1.0,
                None,
                true,
                Some(96.0),
            );
        }

        // 3. Concrete dragon's teeth obstacles guarding the shallow water and stony banks.
        for &(u, along_out) in &[
            (-640.0_f32, -78.0_f32),
            (-540.0, -90.0),
            (-420.0, -76.0),
            (-320.0, -68.0),
            (320.0, -68.0),
            (420.0, -76.0),
            (540.0, -90.0),
            (640.0, -78.0),
        ] {
            let p = base + across * u + out_dir * along_out;
            let h = t.height.sample(p.x, p.y);
            let z = h.max(RIVER_WATER_Z - 26.0) + stock::DRAGON_TEETH.ground_offset;
            d.out.push(EgwInstance {
                model_path: stock::DRAGON_TEETH.path.to_owned(),
                origin: [round1(p.x), round1(p.y), round1(z)],
                angles_deg: [0.0, round1(yaw_across.rem_euclid(360.0)), 0.0],
                scale: 1.0,
                hlod_cluster: None,
                gameplay_occluder: false,
                portal_area: -1,
                lod_models: Vec::new(),
            });
            d.taken.push((p, 56.0));
        }

        // 4. Sandbagged bank guard positions overlooking both sides of the river boom.
        for &u in &[-620.0_f32, -520.0, 520.0, 620.0] {
            let p = base + across * u + out_dir * -145.0;
            let h = t.height.sample(p.x, p.y);
            if h >= RIVER_WATER_Z + 18.0 {
                d.out.push(EgwInstance {
                    model_path: stock::SANDBAGS.path.to_owned(),
                    origin: [
                        round1(p.x),
                        round1(p.y),
                        round1(h + stock::SANDBAGS.ground_offset),
                    ],
                    angles_deg: [0.0, round1((yaw_inward + 90.0).rem_euclid(360.0)), 0.0],
                    scale: 1.0,
                    hlod_cluster: None,
                    gameplay_occluder: false,
                    portal_area: -1,
                    lod_models: Vec::new(),
                });
                d.taken.push((p, 64.0));
            }
        }
    }
}
