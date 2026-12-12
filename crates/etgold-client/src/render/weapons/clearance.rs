//! Render-only wall clearance for the two independently animated rifle models (#260).

use bevy::prelude::*;
use etgold_models::Md3Model;
use etgold_physics::weapon::{
    WEAPON_TYPE_RIFLE, WEAPON_TYPE_RIFLENADE, WEAPON_TYPE_SCOPABLE, WEAPON_TYPE_SCOPED,
};
use etgold_physics::{CONTENTS_SOLID, ClipMap, weapon_entry_for};

use super::WeaponAssetCache;
use crate::render::coords::{bevy_to_et_pos, et_to_bevy_pos};

#[derive(Debug, Clone, Copy)]
pub(crate) struct RifleBounds {
    min: Vec3,
    max: Vec3,
}

impl WeaponAssetCache {
    /// Both render paths use frame zero of the gun mesh. Include the tip tag even when the
    /// mesh ends just short of it. The FG42 is classified as a scopable SMG in the game table.
    pub(crate) fn rifle_bounds(&self, weapon: i32, model: &Md3Model) -> Option<RifleBounds> {
        let types =
            WEAPON_TYPE_RIFLE | WEAPON_TYPE_RIFLENADE | WEAPON_TYPE_SCOPABLE | WEAPON_TYPE_SCOPED;
        if weapon_entry_for(self.game_profile, weapon).kind & types == 0 {
            return None;
        }
        let frame = model.frames.first()?;
        let a = et_to_bevy_pos(frame.mins);
        let b = et_to_bevy_pos(frame.maxs);
        let mut min = a.min(b);
        let mut max = a.max(b);
        if let Some(tag) = model.interpolate_tag_pose("tag_flash", 0, 0, 0.0) {
            let tip = et_to_bevy_pos(tag.origin);
            min = min.min(tip);
            max = max.max(tip);
        }
        // Ignore unreasonable bounds from community models before querying the clip map.
        (min.abs().max(max.abs()).max_element() <= 256.0).then_some(RifleBounds { min, max })
    }
}

pub(crate) struct Clearance {
    /// Third person keeps the mesh rigid and moves it away from each contacted face.
    pub offset: Vec3,
    /// First person can instead compress about the eye without changing the projection.
    pub fraction: f32,
}

impl RifleBounds {
    /// Sweep from inside the player to the oriented model corners. A test at the final
    /// position alone would miss thin walls when the tip has already passed through.
    pub(crate) fn clearance(self, clip: &ClipMap, anchor: Vec3, gun: Transform) -> Clearance {
        let mut result = Clearance {
            offset: Vec3::ZERO,
            fraction: 1.0,
        };
        let start = bevy_to_et_pos(anchor);
        for x in [self.min.x, self.max.x] {
            for y in [self.min.y, self.max.y] {
                for z in [self.min.z, self.max.z] {
                    let end = bevy_to_et_pos(gun.transform_point(Vec3::new(x, y, z)));
                    if !start.is_finite() || !end.is_finite() {
                        continue;
                    }
                    let hit = clip.box_trace(
                        start,
                        end,
                        glam::Vec3::ZERO,
                        glam::Vec3::ZERO,
                        0,
                        CONTENTS_SOLID,
                    );
                    if hit.start_solid || hit.all_solid || hit.fraction >= 1.0 {
                        continue;
                    }
                    result.fraction = result.fraction.min(hit.fraction);
                    let normal = et_to_bevy_pos(hit.plane_normal);
                    let depth = hit.plane_normal.dot(hit.end_pos - end);
                    // Count the same wall only once, retaining the deepest corner.
                    let extra = depth - result.offset.dot(normal);
                    result.offset += normal * extra.max(0.0);
                }
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_collision::box_clip;

    const RIFLE: RifleBounds = RifleBounds {
        min: Vec3::new(-4.0, -2.0, -1.0),
        max: Vec3::new(40.0, 2.0, 1.0),
    };

    #[test]
    fn thin_wall_limits_both_views_and_leaves_open_space_unchanged() {
        let clip = box_clip(
            glam::Vec3::new(4.0, -20.0, -20.0),
            glam::Vec3::new(5.0, 20.0, 20.0),
            CONTENTS_SOLID,
        );
        let fit = RIFLE.clearance(&clip, Vec3::ZERO, Transform::IDENTITY);
        let tip = RIFLE.max + fit.offset;
        assert!(tip.x > 3.0 && tip.x < 4.0);
        assert_eq!(tip.y, RIFLE.max.y);
        assert_eq!(tip.z, RIFLE.max.z);
        assert!(fit.fraction > 0.0 && fit.fraction < 0.1);
        assert!((fit.fraction * RIFLE.max.x - tip.x).abs() < 1e-4);

        let above = Vec3::Y * 32.0;
        let clear = RIFLE.clearance(&clip, above, Transform::from_translation(above));
        assert_eq!(clear.offset, Vec3::ZERO);
        assert_eq!(clear.fraction, 1.0);
    }

    #[test]
    fn rotated_rifle_clears_either_side_even_if_the_hand_crossed_the_wall() {
        for side in [-1.0, 1.0] {
            let wall = side * 12.0;
            let clip = box_clip(
                glam::Vec3::new(-64.0, wall - 1.0, -64.0),
                glam::Vec3::new(64.0, wall + 1.0, 64.0),
                CONTENTS_SOLID,
            );
            let gun = Transform::from_xyz(0.0, 0.0, -side * 16.0)
                .with_rotation(Quat::from_rotation_y(side * std::f32::consts::FRAC_PI_2));
            let fit = RIFLE.clearance(&clip, Vec3::ZERO, gun);
            let tip = gun.transform_point(RIFLE.max) + fit.offset;
            assert!((-side * tip.z - 11.0).abs() < 0.2);
        }
    }
}
