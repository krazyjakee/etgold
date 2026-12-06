//! Authored military & rural site dressing across HQs, Radar Hill, villages, farms,
//! crossroads, and agricultural field edges.

use etgold_bsp::EgwInstance;
use glam::Vec2;

use super::super::props::PropKind;
use super::super::round1;
use super::super::stock;
use super::super::terrain::{HQ_X, site};
use super::{Dresser, local};
use crate::noise::{SplitMix64, hash_u32};

/// Place authored military & rural dressing across both HQs, Radar Hill, villages, farms,
/// crossroads, and agricultural field edges.
pub(super) fn dress_authored_sites(d: &mut Dresser<'_>, rng: &mut SplitMix64) {
    let t = d.t;

    // Axis HQ & Allies HQ rear timber palisades and portable field radar units beside each mast.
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

    // Portable diesel field generators powering every RadioMast installation (HQs, Radar Hill,
    // Rail Depot).
    for plot in t.plots.iter().filter(|p| p.kind == PropKind::RadioMast) {
        let half = plot.kind.half_footprint();
        for (lx, ly, dyaw) in [
            (half.x + 56.0, 0.0, 90.0),
            (-half.x - 56.0, 0.0, -90.0),
            (0.0, half.y + 56.0, 0.0),
            (0.0, -half.y - 56.0, 180.0),
        ] {
            let p = local(plot, lx, ly);
            if d.place_authored(PropKind::FieldGenerator, p, plot.yaw_deg + dyaw, 1.0, 24.0) {
                break;
            }
        }
    }

    // Supplies tucked under every CamoNetCanopy (open walk-under front is +X).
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

    // Radar Hill summit crate & fuel stacks behind the front sandbag arcs.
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

    // HQ Garage aprons: fuel drum & crate clusters outside the side walls (bays stay clear).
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

    // Village & Millford squares: wooden supply crates & tarped cargo behind cover arcs.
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

    // Directional roadside signposts at village squares and major road junctions.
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

    // Farms, barns & warehouses: timber log piles, fuel drums, and cargo beside buildings.
    for plot in &t.plots {
        let half = plot.kind.half_footprint();
        match plot.kind {
            PropKind::Barn | PropKind::Farmhouse => {
                // Keep the barn's wide +-X drive-through gable openings clear.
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

    dress_fields_and_walls(d);
}

fn dress_fields_and_walls(d: &mut Dresser<'_>) {
    let t = d.t;

    // Rural wooden post-and-wire fences bordering agricultural fields with open gateways.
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
                continue;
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

    // Rural haystacks in pastures & farmyards, plus ruined stone walls along field borders.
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

        if fi.is_multiple_of(3) {
            let side_y = if h & 1 == 0 { -1.0 } else { 1.0 };
            let seg_len = 240.0_f32;
            let nx = ((obb.half.x * 2.0) / seg_len).floor() as i32;
            for i in 0..nx {
                if (i + fi as i32) % 3 == 1 {
                    continue;
                }
                let along = -obb.half.x + (i as f32 + 0.5) * seg_len;
                let p = obb.c + u * along + v * (side_y * (obb.half.y + 24.0));
                if d.free(p, 52.0, 72.0) && t.height.normal(p.x, p.y).z >= 0.88 {
                    d.push_segment_grounded(PropKind::StoneWallRuined, p, yaw_x, None, Some(52.0));
                }
            }
        }
    }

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
