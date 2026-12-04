//! Procedural seated pose for Native vehicle riders.
//!
//! Stock W:ET `body.mdx` has no chair-sitting clip; the nearest stock pose, the crouched idle,
//! kneels on one knee with the other foot tucked under the hips. Seated riders instead play the
//! legs of a standing idle ([`SEATED_LEGS_BASE_ANIM`]) and this module bends them into a sitting
//! posture after the `.mdx` pose is evaluated:
//!
//! - the whole skeleton drops so the pelvis rests at [`SEATED_PELVIS`] (seat anchors sit a fixed
//!   height above their cushions, see the `*.vehicle.toml` seat tables);
//! - each leg is a two-bone IK chain (thigh, calf) whose ankle reaches forward and down to the
//!   footwell, with the knee bending up and slightly outward;
//! - each foot keeps the standing idle's orientation, so it stays flat on the floor.
//!
//! The thigh and calf subtrees rotate rigidly about the hip and knee (model-space bone matrices,
//! `+X` forward, `+Y` left, `+Z` up), so the skinned mesh, body tags and held-weapon sockets all
//! follow. Skeletons without the stock `Bip01` leg bones are left untouched.

use etgold_models::{CharacterAnimations, MdxBoneInfo};
use glam::{Mat4, Quat, Vec3};

use super::CharacterAnimState;

/// Standing idle whose legs seed the seated pose: straight legs and flat, slightly toed-out feet,
/// so the hip and knee bends are clean rotations about each leg's lateral axis.
pub(super) const SEATED_LEGS_BASE_ANIM: &str = "alert_idle_2h";

/// Most a sitting rider's legs swivel off hull-forward (degrees) while the torso turns to aim.
pub(super) const SEATED_LEGS_SWIVEL_DEG: f32 = 45.0;

/// Seated pelvis bone position relative to the player origin (model space, units): where the
/// crouched idle carries the hips, which the vehicle seat anchors (~6.5 units above each cushion)
/// were placed for, so the upper body and the drivers' hands on the wheel stay where they were.
const SEATED_PELVIS: Vec3 = Vec3::new(-1.0, 0.0, -7.0);
/// Ankle target relative to its hip joint: forward along the footwell...
const ANKLE_FORWARD: f32 = 22.0;
/// ...down towards the floor (the stock foot's sole is ~5.5 units below the ankle, so the soles
/// land ~19 units below the player origin, on the cab / footwell floors)...
const ANKLE_DROP: f32 = 7.0;
/// ...and slightly outward, feet a little wider apart than the hips.
const ANKLE_SPLAY: f32 = 2.0;
/// Outward lean of the knee-bend direction (relative to straight up): knees fall slightly apart.
const KNEE_SPLAY: f32 = 0.12;

const PELVIS: &str = "Bip01 Pelvis";
/// `(thigh, calf, foot)` bone names and lateral sign (`+Y` = left) per leg.
const LEGS: [([&str; 3], f32); 2] = [
    (["Bip01 L Thigh", "Bip01 L Calf", "Bip01 L Foot"], 1.0),
    (["Bip01 R Thigh", "Bip01 R Calf", "Bip01 R Foot"], -1.0),
];

/// Legs animation of a rider sitting in a vehicle seat ([`SEATED_LEGS_BASE_ANIM`]), or `None` when
/// the body is not sitting or its animation set lacks that clip (no seated pose is applied then).
pub(super) fn seated_legs_anim(
    state: &CharacterAnimState,
    anims: &CharacterAnimations,
) -> Option<i32> {
    if !state.sits_in_vehicle() {
        return None;
    }
    anims
        .index_of(SEATED_LEGS_BASE_ANIM)
        .and_then(|idx| i32::try_from(idx).ok())
}

/// Bend an evaluated standing pose (`bones`, model-space bone matrices of the `skeleton` bone
/// hierarchy) into the seated pose. Returns `false` (leaving `bones` untouched) when the skeleton
/// lacks the stock leg bones or the buffer does not match it.
pub(super) fn apply_seated_pose(skeleton: &[MdxBoneInfo], bones: &mut [Mat4]) -> bool {
    if bones.len() != skeleton.len() {
        return false;
    }
    let find = |name: &str| {
        skeleton
            .iter()
            .position(|b| b.name.eq_ignore_ascii_case(name))
    };
    let Some(pelvis) = find(PELVIS) else {
        return false;
    };
    let mut legs = [([0usize; 3], 0.0f32); 2];
    for (slot, (names, side)) in legs.iter_mut().zip(LEGS) {
        let [Some(thigh), Some(calf), Some(foot)] = names.map(&find) else {
            return false;
        };
        *slot = ([thigh, calf, foot], side);
    }

    let shift = SEATED_PELVIS - origin(&bones[pelvis]);
    if !shift.is_finite() {
        return false;
    }
    for bone in bones.iter_mut() {
        bone.w_axis += shift.extend(0.0);
    }

    for ([thigh, calf, foot], side) in legs {
        bend_leg(skeleton, bones, thigh, calf, foot, side);
    }
    true
}

/// Two-bone IK for one leg: rotate the thigh subtree about the hip so the knee lands on the IK
/// knee, the calf subtree about the knee so the ankle lands on the target, then counter-rotate
/// the foot subtree so the foot keeps its standing orientation.
fn bend_leg(
    skeleton: &[MdxBoneInfo],
    bones: &mut [Mat4],
    thigh: usize,
    calf: usize,
    foot: usize,
    side: f32,
) {
    let hip = origin(&bones[thigh]);
    let knee0 = origin(&bones[calf]);
    let ankle0 = origin(&bones[foot]);
    let thigh_len = hip.distance(knee0);
    let shin_len = knee0.distance(ankle0);
    if !(thigh_len > 1e-3 && shin_len > 1e-3) {
        return;
    }

    let target = hip + Vec3::new(ANKLE_FORWARD, side * ANKLE_SPLAY, -ANKLE_DROP);
    let reach = target - hip;
    let dir = reach.normalize_or(Vec3::X);
    // Keep the target strictly reachable so the triangle never degenerates.
    let dist = reach.length().clamp(
        (thigh_len - shin_len).abs() + 1e-2,
        thigh_len + shin_len - 1e-2,
    );
    let cos_hip = ((thigh_len * thigh_len + dist * dist - shin_len * shin_len)
        / (2.0 * thigh_len * dist))
        .clamp(-1.0, 1.0);
    let sin_hip = (1.0 - cos_hip * cos_hip).sqrt();
    let pole = Vec3::new(0.0, side * KNEE_SPLAY, 1.0);
    let bend = (pole - dir * pole.dot(dir)).normalize_or(Vec3::Z);
    let knee = hip + (dir * cos_hip + bend * sin_hip) * thigh_len;
    let ankle = hip + dir * dist;

    let (Some(from), Some(to)) = ((knee0 - hip).try_normalize(), (knee - hip).try_normalize())
    else {
        return;
    };
    let hip_rot = Quat::from_rotation_arc(from, to);
    rotate_subtree(skeleton, bones, thigh, hip, hip_rot);

    let ankle1 = origin(&bones[foot]);
    let (Some(from), Some(to)) = (
        (ankle1 - knee).try_normalize(),
        (ankle - knee).try_normalize(),
    ) else {
        return;
    };
    let knee_rot = Quat::from_rotation_arc(from, to);
    rotate_subtree(skeleton, bones, calf, knee, knee_rot);

    let foot_rot = (knee_rot * hip_rot).inverse();
    rotate_subtree(skeleton, bones, foot, origin(&bones[foot]), foot_rot);
}

/// Rigidly rotate bone `root` and all of its descendants by `rot` about the model-space `pivot`.
fn rotate_subtree(
    skeleton: &[MdxBoneInfo],
    bones: &mut [Mat4],
    root: usize,
    pivot: Vec3,
    rot: Quat,
) {
    let xf = Mat4::from_translation(pivot) * Mat4::from_quat(rot) * Mat4::from_translation(-pivot);
    for (idx, bone) in bones.iter_mut().enumerate() {
        if descends_from(skeleton, idx, root) {
            *bone = xf * *bone;
        }
    }
}

/// `true` when `bone` is `root` or one of its descendants.
fn descends_from(skeleton: &[MdxBoneInfo], bone: usize, root: usize) -> bool {
    let mut curr = bone;
    // The hierarchy is validated acyclic on load; the step bound only guards malformed input.
    for _ in 0..=skeleton.len() {
        if curr == root {
            return true;
        }
        let Some(parent) = skeleton
            .get(curr)
            .and_then(|b| usize::try_from(b.parent).ok())
        else {
            return false;
        };
        curr = parent;
    }
    false
}

fn origin(bone: &Mat4) -> Vec3 {
    bone.w_axis.truncate()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bone(name: &str, parent: i32) -> MdxBoneInfo {
        MdxBoneInfo {
            name: name.to_owned(),
            parent,
            torso_weight: 0.0,
            parent_dist: 0.0,
            flags: 0,
        }
    }

    /// Pelvis plus two straight standing legs (stock proportions, identity bone rotations).
    fn standing_legs() -> (Vec<MdxBoneInfo>, Vec<Mat4>) {
        let skeleton = vec![
            bone("Bip01 Pelvis", -1),
            bone("Bip01 L Thigh", 0),
            bone("Bip01 L Calf", 1),
            bone("Bip01 L Foot", 2),
            bone("Bip01 L Toe0", 3),
            bone("Bip01 R Thigh", 0),
            bone("Bip01 R Calf", 5),
            bone("Bip01 R Foot", 6),
            bone("Bip01 R Toe0", 7),
        ];
        let at = |x: f32, y: f32, z: f32| Mat4::from_translation(Vec3::new(x, y, z));
        let pose = vec![
            at(-2.7, 0.0, 11.9),
            at(-2.5, 4.0, 12.2),
            at(-2.5, 4.0, -4.3),
            at(-2.5, 4.0, -20.2),
            at(2.3, 5.7, -25.6),
            at(-2.9, -4.0, 11.6),
            at(-2.9, -4.0, -4.9),
            at(-2.9, -4.0, -20.8),
            at(1.9, -5.7, -26.2),
        ];
        (skeleton, pose)
    }

    #[test]
    fn seated_pose_sits_hips_bends_knees_and_keeps_feet_flat() {
        let (skeleton, mut pose) = standing_legs();
        let before = pose.clone();
        assert!(apply_seated_pose(&skeleton, &mut pose));

        assert!(origin(&pose[0]).abs_diff_eq(SEATED_PELVIS, 1e-4));
        let shift = SEATED_PELVIS - origin(&before[0]);
        for (thigh, calf, foot, toe, side) in [(1, 2, 3, 4, 1.0), (5, 6, 7, 8, -1.0)] {
            let hip = origin(&pose[thigh]);
            assert!(hip.abs_diff_eq(origin(&before[thigh]) + shift, 1e-4));
            // Bone lengths survive the rigid rotations.
            for (a, b) in [(thigh, calf), (calf, foot), (foot, toe)] {
                let len0 = origin(&before[a]).distance(origin(&before[b]));
                let len1 = origin(&pose[a]).distance(origin(&pose[b]));
                assert!(
                    (len0 - len1).abs() < 1e-3,
                    "bone {a}->{b}: {len0} vs {len1}"
                );
            }
            let target = hip + Vec3::new(ANKLE_FORWARD, side * ANKLE_SPLAY, -ANKLE_DROP);
            assert!(origin(&pose[foot]).abs_diff_eq(target, 1e-3));
            // Knee bends up and forward of the hip, falling slightly outward.
            let knee = origin(&pose[calf]);
            assert!(knee.z > hip.z && knee.x > hip.x + 10.0);
            assert!((knee.y - hip.y) * side > 0.0);
            // The thigh was rotated, the foot kept its standing orientation and toe direction.
            assert!(!pose[thigh].x_axis.abs_diff_eq(before[thigh].x_axis, 1e-3));
            assert!(pose[foot].x_axis.abs_diff_eq(before[foot].x_axis, 1e-4));
            assert!(pose[foot].z_axis.abs_diff_eq(before[foot].z_axis, 1e-4));
            let toe_dir0 = origin(&before[toe]) - origin(&before[foot]);
            let toe_dir1 = origin(&pose[toe]) - origin(&pose[foot]);
            assert!(toe_dir0.abs_diff_eq(toe_dir1, 1e-3));
        }
    }

    #[test]
    fn seated_pose_leaves_unknown_skeletons_untouched() {
        let (mut skeleton, mut pose) = standing_legs();
        skeleton[6].name = "Custom Shin".to_owned();
        let before = pose.clone();
        assert!(!apply_seated_pose(&skeleton, &mut pose));
        assert_eq!(pose, before);

        let (skeleton, mut short) = standing_legs();
        short.pop();
        assert!(!apply_seated_pose(&skeleton, &mut short));
    }
}
