use super::*;
use crate::types::{BSP_MAGIC, BSP_VERSION, LUMP_COUNT, LumpDirEntry};

/// Two leaves split by the `x = 0` plane: `+X` = cluster 0, `-X` = cluster 1.
fn split_map(neg_cluster: i32) -> BspMap {
    let leaf = |cluster: i32| BspLeaf {
        cluster,
        area: 0,
        mins: [-128, -128, -128],
        maxs: [128, 128, 128],
        first_leaf_face: 0,
        num_leaf_faces: 0,
        first_leaf_brush: 0,
        num_leaf_brushes: 0,
    };
    BspMap {
        header: BspHeader {
            magic: BSP_MAGIC,
            version: BSP_VERSION,
            lumps: [LumpDirEntry {
                offset: 0,
                length: 0,
            }; LUMP_COUNT],
        },
        entities: Vec::new(),
        shaders: Vec::new(),
        planes: vec![BspPlane {
            normal: Vec3::X,
            dist: 0.0,
        }],
        nodes: vec![BspNode {
            plane: 0,
            children: [-1, -2],
            mins: [-128, -128, -128],
            maxs: [128, 128, 128],
        }],
        leaves: vec![leaf(0), leaf(neg_cluster)],
        leaf_faces: Vec::new(),
        leaf_brushes: Vec::new(),
        models: Vec::new(),
        brushes: Vec::new(),
        brush_sides: Vec::new(),
        draw_verts: Vec::new(),
        draw_indexes: Vec::new(),
        fogs: Vec::new(),
        faces: Vec::new(),
        lightmaps: Vec::new(),
        light_grid: LightGrid {
            origin: Vec3::ZERO,
            cell_size: DEFAULT_LIGHTGRID_SIZE,
            bounds: [0, 0, 0],
            cells: Vec::new(),
        },
        vis_data: BspVisData::default(),
    }
}

#[test]
fn box_clusters_collects_every_touched_cluster() {
    let bsp = split_map(1);
    let only_pos = bsp.box_clusters(Vec3::new(8.0, -8.0, -8.0), Vec3::new(32.0, 8.0, 8.0));
    assert_eq!(only_pos, vec![0]);
    let only_neg = bsp.box_clusters(Vec3::new(-32.0, -8.0, -8.0), Vec3::new(-8.0, 8.0, 8.0));
    assert_eq!(only_neg, vec![1]);
    let straddle = bsp.box_clusters(Vec3::splat(-16.0), Vec3::splat(16.0));
    assert_eq!(straddle, vec![0, 1]);
}

#[test]
fn box_clusters_skips_solid_leaves_and_empty_trees() {
    let bsp = split_map(-1);
    assert_eq!(
        bsp.box_clusters(Vec3::splat(-16.0), Vec3::splat(16.0)),
        vec![0]
    );
    let solid_only = bsp.box_clusters(Vec3::new(-32.0, -8.0, -8.0), Vec3::new(-8.0, 8.0, 8.0));
    assert!(solid_only.is_empty());
    let mut empty = split_map(1);
    empty.nodes.clear();
    assert!(empty.box_clusters(Vec3::ZERO, Vec3::ONE).is_empty());
}

#[test]
fn box_clusters_into_clears_buffer_and_handles_deep_overflow() {
    let bsp = split_map(1);
    let mut buf = vec![99, 100];
    bsp.box_clusters_into(
        Vec3::new(8.0, -8.0, -8.0),
        Vec3::new(32.0, 8.0, 8.0),
        &mut buf,
    );
    assert_eq!(buf, vec![0]);

    // Build a 70-level chain with the leaf on `children[0]` (pushed first) and the next
    // internal node on `children[1]` (popped immediately), so 70 pending leaves accumulate on
    // the traversal stack and exercise the heap overflow fallback past 64 entries.
    let mut deep = split_map(0);
    deep.planes = (0..70)
        .map(|i| BspPlane {
            normal: Vec3::X,
            dist: i as f32,
        })
        .collect();
    deep.leaves = (0..71)
        .map(|i| BspLeaf {
            cluster: i,
            area: 0,
            mins: [-128, -128, -128],
            maxs: [128, 128, 128],
            first_leaf_face: 0,
            num_leaf_faces: 0,
            first_leaf_brush: 0,
            num_leaf_brushes: 0,
        })
        .collect();
    deep.nodes = (0..70)
        .map(|i| {
            let next = if i + 1 < 70 { i + 1 } else { !70 };
            BspNode {
                plane: i,
                children: [!i, next],
                mins: [-128, -128, -128],
                maxs: [128, 128, 128],
            }
        })
        .collect();

    deep.box_clusters_into(Vec3::splat(-10.0), Vec3::splat(100.0), &mut buf);
    assert_eq!(buf, (0..=70).collect::<Vec<i32>>());
}
