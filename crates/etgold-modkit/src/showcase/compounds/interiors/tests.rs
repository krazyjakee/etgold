use etgold_physics::{CONTENTS_PLAYERCLIP, CONTENTS_SOLID};
use glam::Vec3;

use super::super::furniture::Gen;
use crate::prop_collision::{CollisionHull, collision_hulls_from_glb};

fn inside(h: &CollisionHull, p: Vec3) -> bool {
    h.faces.iter().all(|f| f.normal.dot(p) <= f.dist)
}

#[test]
fn see_through_furniture_keeps_movement_clip_and_shootable_gaps() {
    for g in Gen::ALL {
        let hulls = collision_hulls_from_glb(&g.build().expect("glb")).expect("hulls");
        if g.is_decor() {
            assert!(hulls.is_empty(), "{}: decor stays non-solid", g.stem());
            continue;
        }
        assert!(
            hulls.iter().any(|h| h.contents == CONTENTS_SOLID),
            "{}: every model keeps solid pieces",
            g.stem()
        );
    }
    // Under a table top: blocked for walking, open for bullets and sight.
    let table = collision_hulls_from_glb(&Gen::Table.build().expect("glb")).expect("hulls");
    let under = Vec3::new(0.0, 0.0, 12.0);
    assert!(
        table
            .iter()
            .any(|h| h.contents == CONTENTS_PLAYERCLIP && inside(h, under))
    );
    assert!(
        !table
            .iter()
            .any(|h| h.contents == CONTENTS_SOLID && inside(h, under))
    );
    let top = Vec3::new(0.0, 0.0, 28.5);
    assert!(
        table
            .iter()
            .any(|h| h.contents == CONTENTS_SOLID && inside(h, top))
    );
}
