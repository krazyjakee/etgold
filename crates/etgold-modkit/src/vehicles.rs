//! Original glTF 2.0 (`.glb`) vehicle model generators for ETGold Native drivable vehicles
//! (issue #58 / plan §7b.3, §9).
//!
//! Produces 100% original, self-contained binary glTF 2.0 assets (LOD0 + LOD1) with named
//! articulation hierarchy nodes (`hull`, `turret`, `barrel`, `top_mg_mount`, `tread_left`,
//! `tread_right`, `wheel_fl..rr`) and `tag_seat_*` / `tag_muzzle_*` attachment nodes matching
//! [`etgold_physics::TANK_SPEC`] and [`etgold_physics::TRANSPORT_TRUCK_SPEC`].
//!
//! Geometry is authored in id Tech 3 Z-up (`+X` forward, `+Y` left, `+Z` up) and converted at
//! emission to glTF 2.0 `+Y` up via `(x, y, z) -> (x, z, -y)` so [`etgold_models::GlbScene`]
//! round-trips every vertex and tag back to exact id Tech 3 axes.

use etgold_physics::{TANK_SPEC, TRANSPORT_TRUCK_SPEC, VehicleType};
use glam::Vec3;

use crate::glb::{GeoAccum, GlbBuilder};

/// Generated vehicle `.glb` asset bundle `(vfs_path, glb_bytes)` for both LOD levels.
#[derive(Debug, Clone)]
pub struct VehicleGlbBundle {
    /// Archetype these models represent.
    pub vehicle_type: VehicleType,
    /// High-detail LOD0 binary glTF (`models/vehicles/<name>_lod0.glb`).
    pub lod0_path: String,
    /// Encoded LOD0 `.glb` bytes.
    pub lod0_bytes: Vec<u8>,
    /// Reduced-poly LOD1 binary glTF (`models/vehicles/<name>_lod1.glb`) for far/Low-tier draw.
    pub lod1_path: String,
    /// Encoded LOD1 `.glb` bytes.
    pub lod1_bytes: Vec<u8>,
}

/// Generate original LOD0 and LOD1 `.glb` assets for every Native vehicle archetype
/// (Battle Tank and Transport Truck).
pub fn build_all_vehicle_glbs() -> Result<Vec<VehicleGlbBundle>, String> {
    Ok(vec![build_tank_glbs()?, build_transport_truck_glbs()?])
}

/// Generate original LOD0 and LOD1 `.glb` models for [`VehicleType::Tank`].
pub fn build_tank_glbs() -> Result<VehicleGlbBundle, String> {
    Ok(VehicleGlbBundle {
        vehicle_type: VehicleType::Tank,
        lod0_path: TANK_SPEC.model_path.to_owned(),
        lod0_bytes: build_tank_glb(false)?,
        lod1_path: TANK_SPEC.lod1_model_path.to_owned(),
        lod1_bytes: build_tank_glb(true)?,
    })
}

/// Generate original LOD0 and LOD1 `.glb` models for [`VehicleType::TransportTruck`].
pub fn build_transport_truck_glbs() -> Result<VehicleGlbBundle, String> {
    Ok(VehicleGlbBundle {
        vehicle_type: VehicleType::TransportTruck,
        lod0_path: TRANSPORT_TRUCK_SPEC.model_path.to_owned(),
        lod0_bytes: build_truck_glb(false)?,
        lod1_path: TRANSPORT_TRUCK_SPEC.lod1_model_path.to_owned(),
        lod1_bytes: build_truck_glb(true)?,
    })
}

/// Build an original Tank `.glb` (`lod1 == true` emits a simplified low-poly mesh).
pub fn build_tank_glb(lod1: bool) -> Result<Vec<u8>, String> {
    let mut b = GlbBuilder::new();

    // Materials: olive armor steel, dark rubber/iron tracks, gunmetal barrel.
    let mat_armor = b.add_material("tank_armor", [0.30, 0.34, 0.25, 1.0], 0.35, 0.72);
    let mat_track = b.add_material("tank_tracks", [0.14, 0.14, 0.15, 1.0], 0.25, 0.88);
    let mat_gun = b.add_material("tank_gunmetal", [0.20, 0.22, 0.23, 1.0], 0.65, 0.45);

    // 1. Hull mesh (lower tub + upper sloped glacis + engine deck).
    let mut hull_geo = GeoAccum::default();
    hull_geo.push_box(Vec3::new(-94.0, -38.0, 12.0), Vec3::new(92.0, 38.0, 56.0));
    if !lod1 {
        // Armored side fenders & rear engine louver deck.
        hull_geo.push_box(Vec3::new(-92.0, 38.0, 38.0), Vec3::new(90.0, 56.0, 48.0));
        hull_geo.push_box(Vec3::new(-92.0, -56.0, 38.0), Vec3::new(90.0, -38.0, 48.0));
        hull_geo.push_box(Vec3::new(-86.0, -32.0, 56.0), Vec3::new(-32.0, 32.0, 64.0));
        // Sloped front glacis plate box.
        hull_geo.push_box(Vec3::new(62.0, -34.0, 34.0), Vec3::new(96.0, 34.0, 50.0));
    }
    let hull_mesh = b.add_mesh("tank_hull_mesh", &hull_geo, mat_armor)?;

    // 2. Left & right track assemblies.
    let mut left_tread = GeoAccum::default();
    left_tread.push_box(Vec3::new(-92.0, 38.0, 0.0), Vec3::new(92.0, 56.0, 38.0));
    let left_tread_mesh = b.add_mesh("tank_tread_left_mesh", &left_tread, mat_track)?;

    let mut right_tread = GeoAccum::default();
    right_tread.push_box(Vec3::new(-92.0, -56.0, 0.0), Vec3::new(92.0, -38.0, 38.0));
    let right_tread_mesh = b.add_mesh("tank_tread_right_mesh", &right_tread, mat_track)?;

    // 3. Main turret mesh (authored relative to `TANK_SPEC.turret_pivot_local`).
    let mut turret_geo = GeoAccum::default();
    turret_geo.push_box(Vec3::new(-44.0, -34.0, 0.0), Vec3::new(38.0, 34.0, 30.0));
    if !lod1 {
        // Commander cupola + bustle rack.
        turret_geo.push_box(Vec3::new(-28.0, -14.0, 30.0), Vec3::new(-2.0, 14.0, 40.0));
        turret_geo.push_box(Vec3::new(-58.0, -28.0, 8.0), Vec3::new(-44.0, 28.0, 26.0));
    }
    let turret_mesh = b.add_mesh("tank_turret_mesh", &turret_geo, mat_armor)?;

    // 4. Main cannon barrel (relative to turret pivot).
    let mut barrel_geo = GeoAccum::default();
    barrel_geo.push_box(Vec3::new(28.0, -10.0, 2.0), Vec3::new(46.0, 10.0, 18.0));
    barrel_geo.push_box(Vec3::new(46.0, -4.5, 5.5), Vec3::new(124.0, 4.5, 14.5));
    if !lod1 {
        // Muzzle brake.
        barrel_geo.push_box(Vec3::new(118.0, -7.0, 3.5), Vec3::new(128.0, 7.0, 16.5));
    }
    let barrel_mesh = b.add_mesh("tank_barrel_mesh", &barrel_geo, mat_gun)?;

    // 5. Top-mounted MG cradle & barrel (relative to `top_mg_pivot_offset`).
    let mut mg_geo = GeoAccum::default();
    mg_geo.push_box(Vec3::new(-12.0, -4.0, -4.0), Vec3::new(14.0, 4.0, 6.0));
    mg_geo.push_box(Vec3::new(14.0, -2.0, -1.0), Vec3::new(38.0, 2.0, 3.0));
    let mg_mesh = b.add_mesh("tank_top_mg_mesh", &mg_geo, mat_gun)?;

    // Build named node hierarchy + `tag_*` attachment nodes.
    let tag_muzzle_cannon = b.add_node(
        "tag_muzzle_cannon",
        None,
        TANK_SPEC.cannon_muzzle_offset,
        Vec::new(),
    );
    let barrel_node = b.add_node(
        "barrel",
        Some(barrel_mesh),
        Vec3::ZERO,
        vec![tag_muzzle_cannon],
    );

    let tag_muzzle_top_mg = b.add_node(
        "tag_muzzle_top_mg",
        None,
        Vec3::new(38.0, 0.0, 1.0),
        Vec::new(),
    );
    let top_mg_node = b.add_node(
        "top_mg_mount",
        Some(mg_mesh),
        TANK_SPEC.top_mg_pivot_offset,
        vec![tag_muzzle_top_mg],
    );

    let seat1_rel = TANK_SPEC.seats[1].local_offset - TANK_SPEC.turret_pivot_local;
    let tag_seat_top_mg = b.add_node(TANK_SPEC.seats[1].tag_name, None, seat1_rel, Vec::new());

    let turret_node = b.add_node(
        "turret",
        Some(turret_mesh),
        TANK_SPEC.turret_pivot_local,
        vec![barrel_node, top_mg_node, tag_seat_top_mg],
    );

    let tread_l_node = b.add_node("tread_left", Some(left_tread_mesh), Vec3::ZERO, Vec::new());
    let tread_r_node = b.add_node(
        "tread_right",
        Some(right_tread_mesh),
        Vec3::ZERO,
        Vec::new(),
    );
    let tag_seat_driver = b.add_node(
        TANK_SPEC.seats[0].tag_name,
        None,
        TANK_SPEC.seats[0].local_offset,
        Vec::new(),
    );

    let hull_node = b.add_node(
        "hull",
        Some(hull_mesh),
        Vec3::ZERO,
        vec![tread_l_node, tread_r_node, turret_node, tag_seat_driver],
    );

    b.finish(vec![hull_node])
}

/// Build an original Transport Truck `.glb` (`lod1 == true` emits a simplified low-poly mesh).
pub fn build_truck_glb(lod1: bool) -> Result<Vec<u8>, String> {
    let mut b = GlbBuilder::new();

    let mat_body = b.add_material("truck_body", [0.34, 0.36, 0.28, 1.0], 0.20, 0.78);
    let mat_wood = b.add_material("truck_bed_wood", [0.42, 0.32, 0.21, 1.0], 0.05, 0.90);
    let mat_tire = b.add_material("truck_tire", [0.12, 0.12, 0.13, 1.0], 0.08, 0.92);

    // 1. Chassis + cab + engine hood.
    let mut hull_geo = GeoAccum::default();
    // Main chassis frame rails.
    hull_geo.push_box(Vec3::new(-106.0, -34.0, 14.0), Vec3::new(104.0, 34.0, 28.0));
    // Engine hood + front grille.
    hull_geo.push_box(Vec3::new(66.0, -30.0, 28.0), Vec3::new(106.0, 30.0, 56.0));
    // Cab lower body + roof.
    hull_geo.push_box(Vec3::new(26.0, -36.0, 28.0), Vec3::new(66.0, 36.0, 52.0));
    hull_geo.push_box(Vec3::new(24.0, -36.0, 74.0), Vec3::new(64.0, 36.0, 80.0));
    if !lod1 {
        // Cab A/B pillars + front bumper.
        hull_geo.push_box(Vec3::new(60.0, 30.0, 52.0), Vec3::new(66.0, 36.0, 74.0));
        hull_geo.push_box(Vec3::new(60.0, -36.0, 52.0), Vec3::new(66.0, -30.0, 74.0));
        hull_geo.push_box(Vec3::new(24.0, 30.0, 52.0), Vec3::new(30.0, 36.0, 74.0));
        hull_geo.push_box(Vec3::new(24.0, -36.0, 52.0), Vec3::new(30.0, -30.0, 74.0));
        hull_geo.push_box(Vec3::new(102.0, -38.0, 18.0), Vec3::new(110.0, 38.0, 28.0));
    }
    let hull_mesh = b.add_mesh("truck_hull_mesh", &hull_geo, mat_body)?;

    // 2. Open rear troop-transport cargo bed (floor, side walls, tailgate, passenger benches).
    let mut bed_geo = GeoAccum::default();
    bed_geo.push_box(Vec3::new(-106.0, -42.0, 28.0), Vec3::new(18.0, 42.0, 34.0));
    // Left & right side walls.
    bed_geo.push_box(Vec3::new(-106.0, 36.0, 34.0), Vec3::new(18.0, 42.0, 62.0));
    bed_geo.push_box(Vec3::new(-106.0, -42.0, 34.0), Vec3::new(18.0, -36.0, 62.0));
    // Low rear tailgate (open top so rear-bed passengers are clearly visible).
    bed_geo.push_box(
        Vec3::new(-108.0, -40.0, 34.0),
        Vec3::new(-102.0, 40.0, 52.0),
    );
    if !lod1 {
        // Left & right wooden troop benches for the 6 rear passengers.
        bed_geo.push_box(Vec3::new(-98.0, 16.0, 34.0), Vec3::new(10.0, 34.0, 44.0));
        bed_geo.push_box(Vec3::new(-98.0, -34.0, 34.0), Vec3::new(10.0, -16.0, 44.0));
    }
    let bed_mesh = b.add_mesh("truck_bed_mesh", &bed_geo, mat_wood)?;

    // 3. Wheel mesh (shared across 4 named wheel nodes: wheel_fl, wheel_fr, wheel_rl, wheel_rr).
    let mut wheel_geo = GeoAccum::default();
    let r = TRANSPORT_TRUCK_SPEC.wheel_radius;
    if lod1 {
        wheel_geo.push_box(Vec3::new(-r, -7.0, -r), Vec3::new(r, 7.0, r));
    } else {
        // Octagonal tire prism approximated with two rotated boxes / chamfered tread blocks.
        wheel_geo.push_box(Vec3::new(-r, -7.5, -r * 0.72), Vec3::new(r, 7.5, r * 0.72));
        wheel_geo.push_box(Vec3::new(-r * 0.72, -7.5, -r), Vec3::new(r * 0.72, 7.5, r));
    }
    let wheel_mesh = b.add_mesh("truck_wheel_mesh", &wheel_geo, mat_tire)?;

    let wheel_fl = b.add_node(
        "wheel_fl",
        Some(wheel_mesh),
        Vec3::new(72.0, 38.0, r),
        Vec::new(),
    );
    let wheel_fr = b.add_node(
        "wheel_fr",
        Some(wheel_mesh),
        Vec3::new(72.0, -38.0, r),
        Vec::new(),
    );
    let wheel_rl = b.add_node(
        "wheel_rl",
        Some(wheel_mesh),
        Vec3::new(-64.0, 38.0, r),
        Vec::new(),
    );
    let wheel_rr = b.add_node(
        "wheel_rr",
        Some(wheel_mesh),
        Vec3::new(-64.0, -38.0, r),
        Vec::new(),
    );
    let bed_node = b.add_node("cargo_bed", Some(bed_mesh), Vec3::ZERO, Vec::new());

    let mut hull_children = vec![bed_node, wheel_fl, wheel_fr, wheel_rl, wheel_rr];
    for seat in TRANSPORT_TRUCK_SPEC.seats {
        let tag_node = b.add_node(seat.tag_name, None, seat.local_offset, Vec::new());
        hull_children.push(tag_node);
    }

    let hull_node = b.add_node("hull", Some(hull_mesh), Vec3::ZERO, hull_children);
    b.finish(vec![hull_node])
}

#[cfg(test)]
mod tests {
    use etgold_models::{GlbLimits, GlbScene};

    use super::*;

    #[test]
    fn tank_and_truck_glbs_parse_with_seat_tags_and_lod_reduction() {
        let tank = build_tank_glbs().expect("build tank GLBs");
        let tank_lod0 =
            GlbScene::from_bytes(&tank.lod0_bytes, &GlbLimits::runtime_prop()).expect("tank lod0");
        let tank_lod1 =
            GlbScene::from_bytes(&tank.lod1_bytes, &GlbLimits::runtime_prop()).expect("tank lod1");
        let has_tag = |scene: &GlbScene, name: &str| scene.tags.iter().any(|t| t.name == name);
        assert!(has_tag(&tank_lod0, "tag_seat_driver"));
        assert!(has_tag(&tank_lod0, "tag_seat_top_mg"));
        assert!(has_tag(&tank_lod0, "tag_muzzle_cannon"));
        assert!(has_tag(&tank_lod0, "tag_muzzle_top_mg"));
        let lod0_verts: usize = tank_lod0.primitives.iter().map(|p| p.positions.len()).sum();
        let lod1_verts: usize = tank_lod1.primitives.iter().map(|p| p.positions.len()).sum();
        assert!(
            lod0_verts > lod1_verts,
            "LOD1 must reduce tank vertex count"
        );

        let truck = build_transport_truck_glbs().expect("build truck GLBs");
        let truck_lod0 = GlbScene::from_bytes(&truck.lod0_bytes, &GlbLimits::runtime_prop())
            .expect("truck lod0");
        let truck_lod1 = GlbScene::from_bytes(&truck.lod1_bytes, &GlbLimits::runtime_prop())
            .expect("truck lod1");
        for seat in TRANSPORT_TRUCK_SPEC.seats {
            assert!(
                has_tag(&truck_lod0, seat.tag_name),
                "missing truck seat tag {}",
                seat.tag_name
            );
        }
        let t_lod0_verts: usize = truck_lod0
            .primitives
            .iter()
            .map(|p| p.positions.len())
            .sum();
        let t_lod1_verts: usize = truck_lod1
            .primitives
            .iter()
            .map(|p| p.positions.len())
            .sum();
        assert!(
            t_lod0_verts > t_lod1_verts,
            "LOD1 must reduce truck vertex count"
        );
    }
}
