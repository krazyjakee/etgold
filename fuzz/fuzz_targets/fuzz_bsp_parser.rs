#![no_main]

use etgold_bsp::{parse_entities, parse_vec3, BspMap, FaceType, DEFAULT_PATCH_SUBDIVISIONS};
use glam::Vec3;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    // Always fuzz the entity lump parser directly so non-IBSP inputs still explore entity syntax.
    let as_text = String::from_utf8_lossy(data);
    if let Ok(entities) = parse_entities(&as_text) {
        for ent in entities.iter().take(64) {
            let _ = ent.classname();
            let _ = ent.origin();
            let _ = ent.angles();
            let _ = ent.model();
            let _ = ent.inline_model_index();
        }
    }
    let _ = parse_vec3(&as_text);

    // Fuzz full IBSP v47 binary parser.
    let Ok(bsp) = BspMap::parse(data) else {
        return;
    };

    let _ = bsp.worldspawn();
    let _ = bsp.worldspawn_model();
    let _ = bsp.inline_models();
    let _ = bsp.model_faces(0);

    // Exercise BSP tree traversal, PVS queries, and lightgrid sampling.
    let probes = [
        Vec3::ZERO,
        Vec3::new(64.0, -32.0, 128.0),
        Vec3::new(-1024.0, 512.0, -64.0),
    ];
    let mut prev_cluster = -1;
    for pt in probes {
        let _ = bsp.find_leaf(pt);
        let cluster = bsp.point_cluster(pt);
        let _ = bsp.is_cluster_visible(prev_cluster, cluster);
        let _ = bsp.sample_lightgrid(pt);
        prev_cluster = cluster;
    }

    if let Some(lm) = bsp.lightmaps.first() {
        let _ = lm.pixel(0, 0);
        let _ = lm.pixel(127, 127);
    }

    // Exercise face range accessors and Bezier patch tessellation (bounded to avoid OOM/timeouts).
    let mut patches_tessellated = 0usize;
    for (idx, face) in bsp.faces.iter().enumerate().take(64) {
        let _ = bsp.face_vertices(face);
        let _ = bsp.face_indices(face);

        if face.face_type == FaceType::Patch && patches_tessellated < 8 {
            let subdivisions = if face.num_verts <= 225 {
                DEFAULT_PATCH_SUBDIVISIONS
            } else {
                2
            };
            if let Ok(mesh) = bsp.tessellate_face(idx, subdivisions) {
                for &vert_idx in &mesh.indices {
                    assert!(
                        (vert_idx as usize) < mesh.vertices.len(),
                        "tessellated patch index {vert_idx} out of bounds ({})",
                        mesh.vertices.len()
                    );
                }
            }
            patches_tessellated += 1;
        }
    }
});
