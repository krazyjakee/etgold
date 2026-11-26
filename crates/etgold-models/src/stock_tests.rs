//! Optional integration tests against a stock ET:Legacy install (`ETGOLD_ET_DIR` or
//! `$HOME/etlegacy`): every `.mdc` in `pak0.pk3`, `.md3` -> `.mdc` fallback, LOD chains, player
//! animation scripts and runtime `.char` loading (#81, #82). Each test silently skips when the
//! data is missing.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use etgold_vfs::{Vfs, VfsConfig};

use crate::anim::AnimGroup;
use crate::animscript::{
    ANIM_TOGGLEBIT, AnimConditions, AnimScript, CharacterAnimations, PlayerAnimState, cond,
    movetype,
};
use crate::character::{LerpFrame, LerpPart, LoadedCharacter, SkeletonCache, character_file};
use crate::lod::Md3LodSet;
use crate::md3::Md3Model;
use crate::mdc::MdcModel;

static TEMP_DIR_SEQ: AtomicUsize = AtomicUsize::new(0);

fn et_root() -> Option<PathBuf> {
    std::env::var_os("ETGOLD_ET_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("etlegacy")))
}

fn pak0() -> Option<PathBuf> {
    let p = et_root()?.join("etmain/pak0.pk3");
    p.is_file().then_some(p)
}

/// A VFS containing *only* `pak0.pk3` (so third-party map paks cannot affect the results).
fn pak0_only_vfs() -> Option<Vfs> {
    let pak0 = pak0()?;
    let pid = std::process::id();
    let seq = TEMP_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("etgold_models_pak0_only_{pid}_{seq}"));
    std::fs::create_dir_all(root.join("etmain")).ok()?;
    let mut vfs = Vfs::mount(VfsConfig::new(&root, "", "etmain")).ok()?;
    vfs.mount_pk3(pak0).ok()?;
    Some(vfs)
}

fn legacy_vfs() -> Option<Vfs> {
    let root = et_root()?;
    let legacy = root.join("legacy");
    let has_pk3 = std::fs::read_dir(&legacy).ok()?.flatten().any(|e| {
        e.path()
            .extension()
            .is_some_and(|x| x.eq_ignore_ascii_case("pk3"))
    });
    if !has_pk3 || pak0().is_none() {
        return None;
    }
    Vfs::mount(VfsConfig::new(root, "", "legacy")).ok()
}

#[test]
fn every_pak0_mdc_parses_and_matches_reference_decode() {
    let Some(vfs) = pak0_only_vfs() else {
        return;
    };
    let files = vfs.list_files_recursive("", Some("mdc")).expect("list mdc");
    assert!(
        files.len() >= 100,
        "expected the stock .mdc set, found {}",
        files.len()
    );
    for path in &files {
        let mdc = MdcModel::load_from_vfs(&vfs, path).unwrap_or_else(|e| panic!("{path}: {e}"));
        let md3 = mdc.to_md3();
        for (si, surface) in mdc.surfaces.iter().enumerate() {
            for frame in 0..surface.num_frames() {
                let reference = surface.decode_frame(frame).expect("decode");
                let verts = md3.surfaces[si].frame_vertices(frame).expect("frame");
                for ((p, _), v) in reference.iter().zip(verts) {
                    let err = (v.position() - *p).abs().max_element();
                    assert!(
                        err <= 1.0 / 64.0,
                        "{path} surf {si} frame {frame}: err {err}"
                    );
                }
            }
            let mesh = mdc.evaluate_surface(si, 0, 0, 0.0).expect("evaluate");
            assert_eq!(mesh.positions.len(), surface.num_verts);
        }
    }
}

#[test]
fn md3_reference_falls_back_to_shipped_mdc() {
    let Some(vfs) = pak0_only_vfs() else {
        return;
    };
    let md3_path = "models/furniture/chair/hiback5.md3";
    assert!(!vfs.exists(md3_path));
    let model = Md3Model::load_from_vfs(&vfs, md3_path).expect("md3 -> mdc fallback");
    assert!(!model.surfaces.is_empty());
    let mesh = model.evaluate_surface(0, 0, 0, 0.0).expect("evaluate");
    assert!(mesh.triangle_count() > 0);

    let lods = Md3LodSet::load_from_vfs(&vfs, "models/players/temperate/allied/helmet.md3")
        .expect("helmet lods");
    assert_eq!(lods.lods.len(), 3);
    let single = Md3LodSet::load_from_vfs(&vfs, md3_path).expect("single lod");
    assert_eq!(single.lods.len(), 1);
}

#[test]
fn etmain_human_base_script_parses_without_errors() {
    let Some(vfs) = pak0_only_vfs() else {
        return;
    };
    let group = AnimGroup::load_from_vfs(&vfs, "animations/human_base.anim").expect("anim");
    let mut anims = CharacterAnimations::from_group(&group);
    let text = vfs
        .read_string("animations/scripts/human_base.script")
        .expect("script");
    let script = AnimScript::parse(&text, &mut anims).expect("etmain human_base.script");
    assert!(!script.anims[3][movetype::IDLE].is_empty());
    assert!(!script.events[crate::animscript::event::FIREWEAPON].is_empty());
}

#[test]
fn legacy_human_base_script_parses_cleanly_and_selects_server_indices() {
    let Some(vfs) = legacy_vfs() else {
        return;
    };
    let group = AnimGroup::load_from_vfs(&vfs, "animations/human_base.anim").expect("anim");
    let mut anims = CharacterAnimations::from_group(&group);
    // legacy human_base.anim: 209 animations; networked indices are file order.
    assert_eq!(anims.len(), 209);
    assert_eq!(anims.index_of("default_animation"), Some(0));
    assert_eq!(anims.index_of("stand_machinegun"), Some(35));
    assert_eq!(anims.index_of("stand_panzer"), Some(87));
    assert_eq!(anims.index_of("e_mortar_stand"), Some(175));
    let text = vfs
        .read_string("animations/scripts/human_base.script")
        .expect("script");
    let script = AnimScript::parse(&text, &mut anims).expect("legacy human_base.script");
    assert!(script.warnings.is_empty(), "{:?}", script.warnings);

    // Mortar idle: `legs stand_panzer torso e_mortar_stand`, i.e. legsAnim 87 / torsoAnim 175.
    let mut conds = AnimConditions::default();
    conds.set(cond::WEAPON, 34); // WP_MORTAR
    let mut ps = PlayerAnimState::default();
    assert_eq!(
        ps.script_animation(&script, &anims, &mut conds, 0, movetype::IDLE, 0, false),
        1
    );
    assert_eq!(ps.legs_anim & !ANIM_TOGGLEBIT, 87);
    assert_eq!(ps.torso_anim & !ANIM_TOGGLEBIT, 175);
}

#[test]
fn stock_characters_load_and_animate() {
    let Some(vfs) = legacy_vfs() else {
        return;
    };
    for axis in [false, true] {
        for class in 0..5 {
            let path = character_file(axis, class).unwrap();
            let ch = LoadedCharacter::load_from_vfs(&vfs, &path)
                .unwrap_or_else(|e| panic!("{path}: {e}"));
            assert!(ch.skin.is_some(), "{path}: {:?}", ch.warnings);
            assert!(ch.head.is_some(), "{path}");
            assert!(ch.script.is_some(), "{path}: {:?}", ch.warnings);
            assert!(
                ch.skeletons.iter().all(Option::is_some),
                "{path}: {:?}",
                ch.warnings
            );
            assert!(!ch.accessories.is_empty(), "{path}");
            // Stripped corpses (`time2 == 1`) draw `undressedCorpseModel` + its skin.
            let (naked, naked_skin) = ch.undressed_corpse.as_ref().expect("undressed corpse");
            assert!(!naked.surfaces.is_empty(), "{path}");
            assert!(naked_skin.is_some(), "{path}: {:?}", ch.warnings);
            // `-1` move speeds were derived from the feet (`CG_CalcMoveSpeeds`).
            let run = ch
                .animations
                .index_of("alert_run_2h")
                .expect("alert_run_2h");
            assert!(ch.animations.animations[run].move_speed > 0);

            let mut legs = LerpFrame::default();
            let mut torso = LerpFrame::default();
            for t in (0..1000).step_by(16) {
                legs.run(
                    &ch.animations,
                    run as i32,
                    t,
                    LerpPart::Legs,
                    Some(200.0),
                    Some(&torso),
                );
                torso.run(&ch.animations, 35, t, LerpPart::Torso, None, Some(&legs));
                let pose = ch
                    .evaluate_pose(&legs, &torso, glam::Vec3::new(5.0, 10.0, 0.0))
                    .expect("pose");
                assert_eq!(pose.len(), 53);
            }
            let pose = ch.evaluate_pose(&legs, &torso, glam::Vec3::ZERO).unwrap();
            let skinned = ch.mesh.skin_surface(0, &pose).expect("skin");
            assert!(skinned.positions.iter().all(|p| p.is_finite()));
            assert!(ch.mesh.evaluate_tag("tag_head", &pose).is_ok());
        }
    }
}

#[test]
fn stock_classes_share_one_parsed_copy_of_each_mdx() {
    let Some(vfs) = legacy_vfs() else {
        return;
    };
    let mut cache = SkeletonCache::default();
    let mut distinct = HashSet::new();
    let mut references = 0usize;
    for axis in [false, true] {
        for class in 0..5 {
            let path = character_file(axis, class).unwrap();
            let ch = LoadedCharacter::load_from_vfs_with_skeletons(&vfs, &path, &mut cache)
                .unwrap_or_else(|e| panic!("{path}: {e}"));
            for skeleton in ch.skeletons.iter().flatten() {
                distinct.insert(Arc::as_ptr(skeleton));
                references += 1;
            }
        }
    }
    assert!(!distinct.is_empty());
    // Every class resolves its `.mdx` files through the shared cache: one parsed copy per path.
    assert!(distinct.len() <= cache.len());
    assert!(
        distinct.len() * 10 <= references,
        "{} of {references}",
        distinct.len()
    );
}

#[test]
fn stock_soldier_mdm_skinning_and_tags_are_well_formed() {
    let Some(vfs) = pak0_only_vfs() else {
        return;
    };
    let skel = crate::mdx::MdxSkeleton::load_from_vfs(&vfs, "animations/human/base/body.mdx")
        .expect("load body.mdx");
    let mdm = crate::mdm::MdmModel::load_from_vfs(
        &vfs,
        "models/players/temperate/allied/soldier/body.mdm",
    )
    .expect("load allied soldier body.mdm");

    // Frame 620 is a standing neutral pose: tag_head sits atop the neck facing +X with +Z up.
    let pose = skel
        .evaluate_pose(620, 620, 0.0, 620, 620, 0.0, glam::Vec3::ZERO)
        .expect("evaluate frame 620");
    let head = mdm.evaluate_tag("tag_head", &pose).expect("tag_head");
    assert!(head.origin.z > 35.0, "head origin {:?}", head.origin);
    assert!(head.axis.x_axis.x > 0.98, "head fwd {:?}", head.axis.x_axis);
    assert!(head.axis.z_axis.z > 0.98, "head up {:?}", head.axis.z_axis);

    // Multi-weight vertices must agree closely across influencing bones (transposed bone matrices
    // produce ~14 units of disagreement and inverted hand normals).
    let mut mw_sum = 0.0f32;
    let mut mw_count = 0usize;
    for surface in &mdm.surfaces {
        for vert in &surface.vertices {
            let ws = surface.vertex_weights(vert);
            if ws.len() >= 2 {
                let p0 = pose.bone_matrices[ws[0].bone_index as usize]
                    .transform_point3(ws[0].offset);
                for w in &ws[1..] {
                    let pi = pose.bone_matrices[w.bone_index as usize].transform_point3(w.offset);
                    mw_sum += (p0 - pi).length();
                    mw_count += 1;
                }
            }
        }
        let skinned = crate::mdm::skin_surface(surface, &pose).expect("skin surface");
        let mut dot_sum = 0.0f32;
        let mut dot_count = 0usize;
        for &[i0, i1, i2] in &surface.triangles {
            let p0 = skinned.positions[i0 as usize];
            let p1 = skinned.positions[i1 as usize];
            let p2 = skinned.positions[i2 as usize];
            // Stock Q3/W:ET triangles use CW winding.
            let face_n = (p2 - p0).cross(p1 - p0).normalize_or_zero();
            if face_n.length_squared() > 0.5 {
                for idx in [i0, i1, i2] {
                    dot_sum += face_n.dot(skinned.normals[idx as usize]);
                    dot_count += 1;
                }
            }
        }
        let mean_dot = dot_sum / dot_count.max(1) as f32;
        assert!(
            mean_dot > 0.6,
            "surface {} normals misaligned with geometry (mean dot {mean_dot})",
            surface.name
        );
    }
    let avg_disagreement = mw_sum / mw_count.max(1) as f32;
    assert!(
        avg_disagreement < 2.0,
        "multi-weight vertex disagreement too large: {avg_disagreement}"
    );
}
