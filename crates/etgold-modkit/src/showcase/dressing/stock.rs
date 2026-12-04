//! Stock W:ET `.md3` / `.mdc` dressing referenced from `pak0.pk3` and river-end blockades.

use etgold_bsp::EgwInstance;
use glam::Vec2;

use super::super::props::PropKind;
use super::super::round1;
use super::super::stock;
use super::super::terrain::{HQ_X, RIVER_END_Y, RIVER_WATER_Z, river_carve_weight, river_x, site};
use super::{Dresser, local};
use crate::noise::{SplitMix64, hash_u32};

/// Place stock `pak0.pk3` military defenses, village/farm rubble & barrels, and crater cover.
pub(super) fn dress_stock_props(d: &mut Dresser<'_>, rng: &mut SplitMix64) {
    let t = d.t;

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
    // road shoulders off the carriageway.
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

    // Objective square sandbag cover arcs around Westbrook, Eastvale and Millford squares.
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

    // Village and farm buildings: rubble and bricks against walls; barrels and lorry wrecks.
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
}

/// Place visual river-end blockades at `y = ±RIVER_END_Y`: double rows of barbed wire strung
/// across the water surface and climbing both gorge banks, timber boom pilings rising out of the
/// river, dragon's teeth along the shallow flanks, and sandbagged bank overlooks.
pub(super) fn dress_river_end_barriers(d: &mut Dresser<'_>) {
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
