use glam::Vec3;

use super::types::ENAV_HEADER_BYTES;
use super::*;

fn sample_two_tile_navmesh() -> EgwNavMesh {
    // Tile (0, 0): [0..256, 0..256, z=0], 1 quad poly linked East to tile (1, 0).
    let t0 = NavTile {
        tx: 0,
        ty: 0,
        mins: Vec3::new(0.0, 0.0, 0.0),
        maxs: Vec3::new(256.0, 256.0, 0.0),
        verts: vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(256.0, 0.0, 0.0),
            Vec3::new(256.0, 256.0, 0.0),
            Vec3::new(0.0, 256.0, 0.0),
        ],
        polys: vec![NavPoly {
            verts: NavPolyVerts::from([0, 1, 2, 3]),
            mins: Vec3::new(0.0, 0.0, 0.0),
            maxs: Vec3::new(256.0, 256.0, 0.0),
            center: Vec3::new(128.0, 128.0, 0.0),
            normal: Vec3::Z,
            area_flags: NAV_AREA_WALKABLE | NAV_AREA_ROAD_VEHICLE,
            clearance_radius: 128.0,
            first_link: 0,
            link_count: 1,
        }],
        links: vec![NavLink {
            target: NavPolyRef::new(1, 0),
            edge: 1,
            portal_left: Vec3::new(256.0, 256.0, 0.0),
            portal_right: Vec3::new(256.0, 0.0, 0.0),
        }],
    };

    // Tile (1, 0): [256..512, 0..256, z=0..32] gently sloped ramp linked West to tile (0, 0).
    let t1 = NavTile {
        tx: 1,
        ty: 0,
        mins: Vec3::new(256.0, 0.0, 0.0),
        maxs: Vec3::new(512.0, 256.0, 32.0),
        verts: vec![
            Vec3::new(256.0, 0.0, 0.0),
            Vec3::new(512.0, 0.0, 32.0),
            Vec3::new(512.0, 256.0, 32.0),
            Vec3::new(256.0, 256.0, 0.0),
        ],
        polys: vec![NavPoly {
            verts: NavPolyVerts::from([0, 1, 2, 3]),
            mins: Vec3::new(256.0, 0.0, 0.0),
            maxs: Vec3::new(512.0, 256.0, 32.0),
            center: Vec3::new(384.0, 128.0, 16.0),
            normal: Vec3::new(-32.0, 0.0, 256.0).normalize(),
            area_flags: NAV_AREA_WALKABLE | NAV_AREA_CROUCH,
            clearance_radius: 24.0,
            first_link: 0,
            link_count: 1,
        }],
        links: vec![NavLink {
            target: NavPolyRef::new(0, 0),
            edge: 3,
            portal_left: Vec3::new(256.0, 0.0, 0.0),
            portal_right: Vec3::new(256.0, 256.0, 0.0),
        }],
    };

    EgwNavMesh {
        version: ENAV_FORMAT_VERSION,
        origin_xy: [0.0, 0.0],
        tile_size: 256.0,
        grid_dims: [2, 1],
        agent_radius: 18.0,
        agent_height: 72.0,
        agent_crouch_height: 48.0,
        max_step_height: 18.0,
        world_mins: Vec3::new(0.0, 0.0, 0.0),
        world_maxs: Vec3::new(512.0, 256.0, 32.0),
        tiles: vec![t0, t1],
        offmesh_links: vec![NavOffMeshLink {
            start: Vec3::new(64.0, 64.0, 0.0),
            end: Vec3::new(64.0, 64.0, 128.0),
            radius: 18.0,
            area_flags: NAV_AREA_LADDER,
            bidirectional: true,
            start_poly: Some(NavPolyRef::new(0, 0)),
            end_poly: None,
        }],
    }
}

#[test]
fn encode_decode_roundtrip_and_queries() {
    let mesh = sample_two_tile_navmesh();
    let bytes = mesh.encode().expect("encode valid ENAV1");
    let decoded = EgwNavMesh::decode(&bytes).expect("decode valid ENAV1");
    assert_eq!(decoded, mesh);

    // Encoding twice produces byte-identical output.
    let bytes2 = decoded.encode().expect("re-encode");
    assert_eq!(bytes, bytes2);

    // Spatial tile lookup.
    let (idx0, t0) = decoded.tile_at_xy(64.0, 128.0).expect("tile 0");
    assert_eq!((idx0, t0.tx, t0.ty), (0, 0, 0));
    let (idx1, t1) = decoded.tile_at_xy(300.0, 200.0).expect("tile 1");
    assert_eq!((idx1, t1.tx, t1.ty), (1, 1, 0));
    assert!(decoded.tile_at_xy(-1.0, 10.0).is_none());
    assert!(decoded.tile_at_xy(600.0, 10.0).is_none());
    assert!(decoded.tile_at_xy(f32::NAN, 10.0).is_none());

    // Cross-tile links.
    let links0 = decoded.poly_links(NavPolyRef::new(0, 0));
    assert_eq!(links0.len(), 1);
    assert_eq!(links0[0].target, NavPolyRef::new(1, 0));
    let links1 = decoded.poly_links(NavPolyRef::new(1, 0));
    assert_eq!(links1.len(), 1);
    assert_eq!(links1[0].target, NavPolyRef::new(0, 0));

    // Nearest polygon queries (unfiltered & clearance/area filtered).
    let (p_ref, closest, dist) = decoded
        .find_nearest_poly(Vec3::new(128.0, 128.0, 10.0), 64.0)
        .expect("nearest poly on tile 0");
    assert_eq!(p_ref, NavPolyRef::new(0, 0));
    assert!((closest - Vec3::new(128.0, 128.0, 0.0)).length() < 1e-4);
    assert!((dist - 10.0).abs() < 1e-4);

    // Sloped polygon on tile 1 (midpoint z = 16.0).
    let (p_ref1, closest1, _) = decoded
        .find_nearest_poly(Vec3::new(384.0, 128.0, 26.0), 64.0)
        .expect("nearest poly on tile 1");
    assert_eq!(p_ref1, NavPolyRef::new(1, 0));
    assert!((closest1.z - 16.0).abs() < 1.5);

    // Vehicle clearance filter rejects narrow tile 1 (clearance 24) and finds tile 0 (128).
    let (veh_ref, _, _) = decoded
        .find_nearest_poly_filtered(
            Vec3::new(300.0, 128.0, 0.0),
            200.0,
            NAV_AREA_ROAD_VEHICLE,
            96.0,
        )
        .expect("vehicle poly");
    assert_eq!(veh_ref, NavPolyRef::new(0, 0));

    // Out-of-range and NaN queries return None without panicking.
    assert!(
        decoded
            .find_nearest_poly(Vec3::new(5000.0, 5000.0, 0.0), 64.0)
            .is_none()
    );
    assert!(decoded.find_nearest_poly(Vec3::NAN, 64.0).is_none());

    // VFS path canonicalization.
    let p0 = EgwNavMesh::vfs_path("ironvalley");
    assert_eq!(p0, "maps/ironvalley.egwnav");
    let p1 = EgwNavMesh::vfs_path("maps/ironvalley.egw");
    assert_eq!(p1, "maps/ironvalley.egwnav");
    let p2 = EgwNavMesh::vfs_path("maps/ironvalley.egwnav");
    assert_eq!(p2, "maps/ironvalley.egwnav");
}

#[test]
fn rejects_malformed_truncated_oversized_nan_and_oob_inputs_without_panicking() {
    let valid = sample_two_tile_navmesh().encode().expect("encode");

    // Every prefix truncation must error cleanly without panicking.
    for cut in [0, 3, 4, 20, 75, 76, 100, valid.len() - 1] {
        let err = EgwNavMesh::decode(&valid[..cut]).expect_err("truncated payload must fail");
        assert!(
            matches!(err, NavMeshError::Truncated { .. }),
            "cut {cut}: unexpected error {err:?}"
        );
    }

    // Trailing garbage bytes rejected.
    let mut with_tail = valid.clone();
    with_tail.push(0xAA);
    let err = EgwNavMesh::decode(&with_tail).expect_err("trailing byte must fail");
    assert!(matches!(err, NavMeshError::TrailingBytes(1)));

    // Bad magic.
    let mut bad_magic = valid.clone();
    bad_magic[0..4].copy_from_slice(b"NOPE");
    let err = EgwNavMesh::decode(&bad_magic).expect_err("bad magic must fail");
    assert!(matches!(err, NavMeshError::InvalidMagic(_)));

    // Unsupported version.
    let mut bad_ver = valid.clone();
    bad_ver[4..8].copy_from_slice(&99_u32.to_le_bytes());
    let err = EgwNavMesh::decode(&bad_ver).expect_err("bad version must fail");
    assert!(matches!(
        err,
        NavMeshError::UnsupportedVersion {
            found: 99,
            expected: 1
        }
    ));

    // Oversized declared tile count (OOM protection: tiny buffer claiming u32::MAX tiles).
    let mut huge_tiles = valid[..ENAV_HEADER_BYTES].to_vec();
    huge_tiles[64..68].copy_from_slice(&u32::MAX.to_le_bytes());
    let err = EgwNavMesh::decode(&huge_tiles).expect_err("huge tile count must fail");
    assert!(matches!(err, NavMeshError::LimitExceeded(_)));

    // Claiming MAX_NAV_TILES in a short buffer must fail Truncated before allocating.
    let mut short_max_tiles = valid[..ENAV_HEADER_BYTES].to_vec();
    short_max_tiles[64..68].copy_from_slice(&(MAX_NAV_TILES as u32).to_le_bytes());
    let err = EgwNavMesh::decode(&short_max_tiles).expect_err("short max tiles must fail");
    assert!(matches!(err, NavMeshError::Truncated { .. }));

    // NaN coordinate in header rejected.
    let mut nan_hdr = valid.clone();
    nan_hdr[8..12].copy_from_slice(&f32::NAN.to_le_bytes());
    let err = EgwNavMesh::decode(&nan_hdr).expect_err("NaN header must fail");
    assert!(matches!(err, NavMeshError::OutOfBounds(_)));

    // Out-of-bounds cross-tile link target rejected by validate().
    let mut bad_link_mesh = sample_two_tile_navmesh();
    bad_link_mesh.tiles[0].links[0].target = NavPolyRef::new(9, 0);
    let err = bad_link_mesh
        .validate()
        .expect_err("oob link target must fail");
    assert!(matches!(err, NavMeshError::InvalidIndex(_)));

    // Out-of-bounds vertex index rejected by validate().
    let mut bad_vert_mesh = sample_two_tile_navmesh();
    bad_vert_mesh.tiles[0].polys[0].verts[0] = 999;
    let err = bad_vert_mesh
        .validate()
        .expect_err("oob vert index must fail");
    assert!(matches!(err, NavMeshError::InvalidIndex(_)));

    // Downward-facing normal rejected by validate().
    let mut bad_norm_mesh = sample_two_tile_navmesh();
    bad_norm_mesh.tiles[0].polys[0].normal = Vec3::NEG_Z;
    let err = bad_norm_mesh
        .validate()
        .expect_err("downward normal must fail");
    assert!(matches!(err, NavMeshError::InvalidGeometry(_)));

    // Duplicate tile grid coordinate rejected.
    let mut dup_tile_mesh = sample_two_tile_navmesh();
    dup_tile_mesh.tiles[1].tx = 0;
    let err = dup_tile_mesh
        .validate()
        .expect_err("duplicate tile must fail");
    assert!(matches!(err, NavMeshError::InvalidGeometry(_)));

    // Deterministic byte-flip fuzz smoke across every byte offset (must never panic).
    for pos in 0..valid.len() {
        let mut mutated = valid.clone();
        mutated[pos] ^= 0xFF;
        let _ = EgwNavMesh::decode(&mutated);
    }
}

#[test]
fn aabb_distance_squared_matches_inside_and_outside_points() {
    let mins = Vec3::new(0.0, 0.0, 0.0);
    let maxs = Vec3::new(10.0, 20.0, 30.0);
    assert_eq!(
        aabb_distance_squared(Vec3::new(5.0, 10.0, 15.0), mins, maxs),
        0.0
    );
    assert_eq!(
        aabb_distance_squared(Vec3::new(13.0, 24.0, 30.0), mins, maxs),
        25.0
    );
}

#[test]
fn packs_and_roundtrips_extended_area_flags_and_dynamic_gate_ids() {
    let mut mesh = sample_two_tile_navmesh();
    let flagged = nav_area_with_gate_id(
        NAV_AREA_WALKABLE
            | NAV_AREA_PRONE
            | NAV_AREA_OUTDOOR
            | NAV_AREA_MINEABLE
            | NAV_AREA_DOORWAY,
        17,
    );
    assert_eq!(nav_area_gate_id(flagged), Some(17));
    assert_ne!(flagged & NAV_AREA_DYNAMIC_GATE, 0);
    assert_ne!(flagged & NAV_AREA_PRONE, 0);
    assert_ne!(flagged & NAV_AREA_OUTDOOR, 0);
    assert_ne!(flagged & NAV_AREA_MINEABLE, 0);
    assert_eq!(nav_area_gate_id(nav_area_with_gate_id(flagged, 0)), None);
    assert_eq!(nav_area_with_gate_id(flagged, 0) & NAV_AREA_DYNAMIC_GATE, 0);

    mesh.tiles[0].polys[0].area_flags = flagged;
    mesh.offmesh_links.push(NavOffMeshLink {
        start: Vec3::new(32.0, 32.0, 0.0),
        end: Vec3::new(320.0, 32.0, 16.0),
        radius: 18.0,
        area_flags: NAV_AREA_JUMP_PAD,
        bidirectional: false,
        start_poly: Some(NavPolyRef::new(0, 0)),
        end_poly: Some(NavPolyRef::new(1, 0)),
    });
    mesh.offmesh_links.push(NavOffMeshLink {
        start: Vec3::new(48.0, 48.0, 0.0),
        end: Vec3::new(352.0, 48.0, 16.0),
        radius: 18.0,
        area_flags: NAV_AREA_TELEPORT,
        bidirectional: false,
        start_poly: Some(NavPolyRef::new(0, 0)),
        end_poly: Some(NavPolyRef::new(1, 0)),
    });

    let bytes = mesh.encode().expect("encode extended ENAV1");
    let decoded = EgwNavMesh::decode(&bytes).expect("decode extended ENAV1");
    assert_eq!(decoded, mesh);
    assert_eq!(
        decoded.polys_for_dynamic_gate(17),
        vec![NavPolyRef::new(0, 0)]
    );
    assert!(decoded.polys_for_dynamic_gate(0).is_empty());
    assert!(decoded.polys_for_dynamic_gate(99).is_empty());
    assert_eq!(EgwNavMesh::vfs_path("maps/oasis.bsp"), "maps/oasis.egwnav");
}

#[test]
fn query_polys_in_aabb_uses_tile_grid_and_falls_back_on_sparse_or_unsorted_tiles() {
    let mesh = sample_two_tile_navmesh();

    // Single tile hit, inverted bounds normalization, and buffer clearing.
    assert_eq!(
        mesh.query_polys_in_aabb(Vec3::new(32.0, 32.0, -8.0), Vec3::new(96.0, 96.0, 8.0)),
        vec![NavPolyRef::new(0, 0)]
    );
    let mut buf = vec![NavPolyRef::new(9, 9)];
    mesh.query_polys_in_aabb_into(
        Vec3::new(400.0, 200.0, 40.0),
        Vec3::new(300.0, 100.0, -8.0),
        &mut buf,
    );
    assert_eq!(buf, vec![NavPolyRef::new(1, 0)]);

    // Shared tile edge (x == 256) and cross-tile overlap include both tiles.
    assert_eq!(
        mesh.query_polys_in_aabb(Vec3::new(256.0, 64.0, -8.0), Vec3::new(300.0, 128.0, 32.0)),
        vec![NavPolyRef::new(0, 0), NavPolyRef::new(1, 0)]
    );

    // Z-axis miss, outside-grid miss, and NaN inputs return empty.
    assert!(
        mesh.query_polys_in_aabb(Vec3::new(32.0, 32.0, 100.0), Vec3::new(96.0, 96.0, 128.0))
            .is_empty()
    );
    assert!(
        mesh.query_polys_in_aabb(Vec3::new(600.0, 0.0, 0.0), Vec3::new(700.0, 64.0, 32.0))
            .is_empty()
    );
    assert!(
        mesh.query_polys_in_aabb(Vec3::NAN, Vec3::new(64.0, 64.0, 32.0))
            .is_empty()
    );

    // Sparse grid (grid_dims larger than tiles.len()) falls back to linear scan.
    let mut sparse = sample_two_tile_navmesh();
    sparse.grid_dims = [4, 4];
    assert_eq!(
        sparse.query_polys_in_aabb(Vec3::new(200.0, 64.0, -8.0), Vec3::new(300.0, 128.0, 32.0)),
        vec![NavPolyRef::new(0, 0), NavPolyRef::new(1, 0)]
    );

    // Non-row-major dense grid falls back to linear scan and preserves tile indices.
    let mut swapped = sample_two_tile_navmesh();
    swapped.tiles.swap(0, 1);
    assert_eq!(
        swapped.query_polys_in_aabb(Vec3::new(32.0, 32.0, -8.0), Vec3::new(96.0, 96.0, 8.0)),
        vec![NavPolyRef::new(1, 0)]
    );
}
