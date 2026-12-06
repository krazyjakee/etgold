use etgold_bsp::{EgwInstance, EgwLodEntry};

use super::super::scatter_chunks::scatter_lod1_spec;

fn instance_with_lods(model: &str, lods: &[(&str, f32)]) -> EgwInstance {
    EgwInstance {
        model_path: model.to_owned(),
        origin: [0.0, 0.0, 0.0],
        angles_deg: [0.0, 0.0, 0.0],
        scale: 1.0,
        portal_area: -1,
        hlod_cluster: None,
        gameplay_occluder: false,
        lod_models: lods
            .iter()
            .map(|&(p, d)| EgwLodEntry {
                model_path: p.to_owned(),
                max_distance: d,
            })
            .collect(),
    }
}

#[test]
fn scatter_lod1_spec_accepts_both_single_and_explicit_two_tier_conventions() {
    let single = instance_with_lods("props/tree.glb", &[]);
    assert_eq!(scatter_lod1_spec(&single), Ok(None));

    let same_only = instance_with_lods("props/tree.glb", &[("props/tree.glb", 2000.0)]);
    assert_eq!(scatter_lod1_spec(&same_only), Ok(None));

    let shorthand = instance_with_lods("props/tree.glb", &[("props/tree_lod1.glb", 2500.0)]);
    assert_eq!(
        scatter_lod1_spec(&shorthand),
        Ok(Some(("props/tree_lod1.glb", 2500.0)))
    );

    // `showcase::prop_lods` convention: `[primary @ near, lod1 @ far]`.
    let explicit_two_tier = instance_with_lods(
        "props/tree.glb",
        &[
            ("props/tree.glb", 1800.0),
            ("props/tree_lod1.glb", 40_000.0),
        ],
    );
    assert_eq!(
        scatter_lod1_spec(&explicit_two_tier),
        Ok(Some(("props/tree_lod1.glb", 1800.0)))
    );

    let three_tier = instance_with_lods(
        "props/tree.glb",
        &[
            ("props/tree.glb", 1000.0),
            ("props/tree_lod1.glb", 2500.0),
            ("props/tree_lod2.glb", 40_000.0),
        ],
    );
    assert_eq!(scatter_lod1_spec(&three_tier), Err(()));
}
