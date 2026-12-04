//! Rail Depot authored set dressing: twin sidings, buffer stops, freight rolling stock,
//! loading platform cargo, perimeter timber palisades, south entrance fence, and log piles.

use glam::Vec2;

use super::super::props::PropKind;
use super::super::terrain::{Terrain, depot_platform, depot_rail_tracks, site};
use super::Dresser;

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
/// timber palisades, south entrance wooden fence, and spare sleeper log piles.
pub(super) fn dress_rail_depot(d: &mut Dresser<'_>) {
    let t = d.t;
    let depot = site("rail_depot").center;
    let tracks = depot_rail_tracks();
    // Modular 256u rail track segments tiled end-to-end along both twin sidings (yaw = 90 -> +Y).
    // `RAIL_TOP_Z = 14.0u` inside `rail_track.glb`; non-solid so vehicles roll smoothly over them.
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

    // Parked WWII freight rolling stock on both tracks (wheel treads rest on RAIL_TOP_Z = 14u).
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

    // Loading platform freight: tarped cargo stacks, stacked crates, and a 5-drum fuel cluster
    // near the southern access ramp.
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

    // Timber palisade perimeter wall enclosing the east/north-east siding and SW corner
    // (192u seamlessly tileable segments; front planks at -Y, rear buttresses at +Y).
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

    // Post-and-wire wooden fence flanking the south gravel approach, south of the SW warehouse wall.
    for k in 0..3 {
        let p = depot + Vec2::new(-1_220.0 + k as f32 * 192.0, -1_100.0);
        d.push_segment_grounded(PropKind::WoodenFence, p, 0.0, Some(9), Some(36.0));
    }

    // Spare timber sleepers / log piles along the eastern depot embankment.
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
