use std::sync::Arc;

use bevy::prelude::*;
use etgold_cgame::bg_public::{
    EF_MG42_ACTIVE, EF_MOUNTEDTANK, EF_ZOOMING, PM_DEAD, PM_INTERMISSION, PW_OPS_DISGUISED,
    WEAPON_FIRING, WEAPON_RELOADING,
};
use etgold_cgame::{CGameModule, CGameRenderEvent};
use etgold_models::weap::weap_anim;
use etgold_models::{TagPose, WeaponAnimation, angles_to_axis};
use etgold_physics::weapon::{ATTRIBUT_AKIMBO, WP_AMMO, WP_BINOCULARS, WP_SATCHEL};
use etgold_physics::{PERS_TEAM, TEAM_SPECTATOR, weapon_entry};

use super::assets::*;
use super::pose::*;
use super::rig::*;
use super::*;
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::world::FirstPersonViewModel;
use crate::render::TextureCache;
use crate::render::bsp_loader::MapVfsResource;
use crate::render::characters::EF_DEAD;
use crate::render::material::{Q3EnhancedMaterial, Q3MaterialAnimations};
use crate::render::models::{ModelMaterial, Q3ModelAssetCtx};
use crate::render::presets::RenderSettings;
use crate::render::weapons::{
    EjectBrassFunc, MuzzleAnchors, WeaponAssetCache, muzzle_flash_active,
    weapon_draws_muzzle_flash_model,
};

fn visible() -> ViewModelHideInput {
    ViewModelHideInput {
        has_update: true,
        team: TEAM_AXIS,
        draw_gun: 1,
        weapon: 3,
        ..ViewModelHideInput::default()
    }
}

#[test]
fn first_person_flash_and_brass_tags_follow_cg_add_player_weapon() {
    // Akimbos: `EV_FIRE_WEAPON` (slot 0) uses `tag_flash2` / `tag_brass2`.
    assert_eq!(
        first_person_hand_tags(true),
        (["tag_flash2", "tag_flash"], ["tag_brass2", "tag_brass"])
    );
    assert_eq!(first_person_hand_tags(false).1, ["tag_brass", "tag_brass"]);
    // `firstPerson.ejectBrassOffset` is forward / right / up of the view.
    let axis = angles_to_axis(glam::Vec3::new(0.0, 90.0, 0.0));
    let p = first_person_brass_point(glam::Vec3::ZERO, axis, glam::Vec3::new(2.0, 3.0, 4.0));
    assert!((p - glam::Vec3::new(3.0, 2.0, 4.0)).length() < 1e-4, "{p}");
    assert!(weapon_entry(35).attributes & ATTRIBUT_AKIMBO != 0);
    assert!(weapon_entry(2).attributes & ATTRIBUT_AKIMBO == 0);
}

#[test]
fn disguise_flips_first_person_skins_except_for_the_satchel() {
    let mut powerups = [0; 16];
    assert_eq!(viewmodel_skin_team(TEAM_AXIS, 8, &powerups), TEAM_AXIS);
    powerups[PW_OPS_DISGUISED] = 1;
    assert_eq!(viewmodel_skin_team(TEAM_AXIS, 8, &powerups), TEAM_ALLIES);
    assert_eq!(viewmodel_skin_team(TEAM_ALLIES, 3, &powerups), TEAM_AXIS);
    assert_eq!(
        viewmodel_skin_team(TEAM_ALLIES, WP_SATCHEL, &powerups),
        TEAM_ALLIES
    );
    assert_eq!(
        viewmodel_skin_team(TEAM_SPECTATOR, 8, &powerups),
        TEAM_SPECTATOR
    );
}

#[test]
fn rifle_grenade_visibility_and_attachment_follow_ammo_switch_and_animation() {
    // match `cg_weapons.c:2249-2326` for both Carbine/M7 and Kar98/GPG40.
    for w in [WP_KAR98, WP_CARBINE, WP_GPG40, WP_M7] {
        assert!(carries_rifle_grenade_mod(w));
    }
    assert!(!carries_rifle_grenade_mod(3));
    assert!(!carries_rifle_grenade_mod(WP_GARAND));

    let loaded_ps = |weapon: i32| {
        let mut ps = etgold_net::PlayerState {
            weapon,
            next_weapon: weapon,
            ..etgold_net::PlayerState::default()
        };
        let ammo_idx = weapon_entry(WP_GPG40).ammo_index as usize;
        let m7_idx = weapon_entry(WP_M7).ammo_index as usize;
        ps.ammo[ammo_idx] = 2;
        ps.ammo[m7_idx] = 2;
        ps.ammoclip[weapon_entry(WP_GPG40).clip_index as usize] = 1;
        ps.ammoclip[weapon_entry(WP_M7).clip_index as usize] = 1;
        ps
    };

    // Loaded launchers attach to gun `tag_flash` during IDLE1/IDLE2/RAISE/DROP, and to hands
    // `tag_scope` during ALTSWITCHFROM/ALTSWITCHTO; hide during ATTACK2 and when empty dropping.
    for launcher in [WP_GPG40, WP_M7] {
        let ps = loaded_ps(launcher);
        assert!(matches!(
            rifle_grenade_attachment(launcher, weap_anim::IDLE2, &ps, &ps),
            RifleGrenadeAttachment::GunMuzzle { .. }
        ));
        assert!(matches!(
            rifle_grenade_attachment(launcher, weap_anim::RAISE, &ps, &ps),
            RifleGrenadeAttachment::GunMuzzle { .. }
        ));
        assert!(matches!(
            rifle_grenade_attachment(launcher, weap_anim::DROP, &ps, &ps),
            RifleGrenadeAttachment::GunMuzzle { .. }
        ));
        assert_eq!(
            rifle_grenade_attachment(launcher, weap_anim::ATTACK2, &ps, &ps),
            RifleGrenadeAttachment::Hidden
        );
        assert_eq!(
            rifle_grenade_attachment(launcher, weap_anim::ALTSWITCHFROM, &ps, &ps),
            RifleGrenadeAttachment::HandsScope {
                clamp_detach_frames: false,
            }
        );
        assert_eq!(
            rifle_grenade_attachment(launcher, weap_anim::ALTSWITCHTO, &ps, &ps),
            RifleGrenadeAttachment::HandsScope {
                clamp_detach_frames: launcher == WP_M7,
            }
        );

        // Empty launcher dropping after fire hides the grenade.
        let mut empty_drop = ps.clone();
        empty_drop.weaponstate = WEAPON_DROPPING;
        empty_drop.ammoclip[weapon_entry(launcher).clip_index as usize] = 0;
        assert_eq!(
            rifle_grenade_attachment(launcher, weap_anim::DROP, &empty_drop, &ps),
            RifleGrenadeAttachment::Hidden
        );

        // Respawned flag hides the grenade.
        let mut respawned = ps.clone();
        respawned.pm_flags |= PMF_RESPAWNED;
        assert_eq!(
            rifle_grenade_attachment(launcher, weap_anim::IDLE2, &respawned, &ps),
            RifleGrenadeAttachment::Hidden
        );

        // No rifle-grenade ammo at all hides the grenade.
        let empty_snap = etgold_net::PlayerState::default();
        assert_eq!(
            rifle_grenade_attachment(launcher, weap_anim::IDLE2, &ps, &empty_snap),
            RifleGrenadeAttachment::Hidden
        );

        // Switching away from the launcher keeps the loaded grenade on DROP, but guards
        // attach/detach.
        let mut switching = ps.clone();
        switching.next_weapon = 3;
        assert!(matches!(
            rifle_grenade_attachment(launcher, weap_anim::DROP, &switching, &ps),
            RifleGrenadeAttachment::GunMuzzle { .. }
        ));
        assert_eq!(
            rifle_grenade_attachment(launcher, weap_anim::ALTSWITCHFROM, &switching, &ps),
            RifleGrenadeAttachment::Hidden
        );
    }

    // Base rifles (Kar98 / Carbine) only show the grenade on hands `tag_scope` during
    // attach/detach, with Carbine clamping carried-over detach frames to `IDLE2`.
    for rifle in [WP_KAR98, WP_CARBINE] {
        let ps = loaded_ps(rifle);
        assert_eq!(
            rifle_grenade_attachment(rifle, weap_anim::ALTSWITCHTO, &ps, &ps),
            RifleGrenadeAttachment::HandsScope {
                clamp_detach_frames: rifle == WP_CARBINE,
            }
        );
        assert_eq!(
            rifle_grenade_attachment(rifle, weap_anim::ALTSWITCHFROM, &ps, &ps),
            RifleGrenadeAttachment::HandsScope {
                clamp_detach_frames: false,
            }
        );
        assert_eq!(
            rifle_grenade_attachment(rifle, weap_anim::IDLE1, &ps, &ps),
            RifleGrenadeAttachment::Hidden
        );
        assert_eq!(
            rifle_grenade_attachment(rifle, weap_anim::RAISE, &ps, &ps),
            RifleGrenadeAttachment::Hidden
        );
    }

    // Verify muzzle-space offsets differ for GPG40 vs M7 and frame clamping targets IDLE2.
    let gpg_ps = loaded_ps(WP_GPG40);
    let RifleGrenadeAttachment::GunMuzzle { offset: gpg_off } =
        rifle_grenade_attachment(WP_GPG40, weap_anim::IDLE2, &gpg_ps, &gpg_ps)
    else {
        panic!("expected GunMuzzle for GPG40");
    };
    let m7_ps = loaded_ps(WP_M7);
    let RifleGrenadeAttachment::GunMuzzle { offset: m7_off } =
        rifle_grenade_attachment(WP_M7, weap_anim::IDLE2, &m7_ps, &m7_ps)
    else {
        panic!("expected GunMuzzle for M7");
    };
    assert!((gpg_off - glam::Vec3::new(-0.63, 0.06, -0.74)).length() < 1e-5);
    assert!((m7_off - glam::Vec3::new(14.06, 0.31, 0.91)).length() < 1e-5);
    let pose = rifle_grenade_muzzle_pose(
        TagPose::IDENTITY,
        TagPose {
            origin: glam::Vec3::new(10.0, 0.0, 0.0),
            axis: glam::Mat3::IDENTITY,
        },
        m7_off,
    );
    assert!((pose.origin - (glam::Vec3::new(10.0, 0.0, 0.0) + m7_off)).length() < 1e-5);

    let mut anims = vec![WeaponAnimation::default(); 13];
    anims[weap_anim::IDLE2].first_frame = 40;
    anims[weap_anim::ALTSWITCHTO].first_frame = 80;
    anims[weap_anim::ALTSWITCHTO].num_frames = 20;
    assert_eq!(clamp_rifle_grenade_detach_frames(&anims, 10, 85), (40, 85));
    assert_eq!(clamp_rifle_grenade_detach_frames(&anims, 82, 120), (82, 40));
}

#[test]
fn scope_mods_gun_offsets_and_flash_scale() {
    // K43 / Garand (scopable, scoped) carry the scope and silencer `modModel`s.
    assert!(carries_scope_mods(31));
    assert!(carries_scope_mods(41));
    assert!(carries_scope_mods(25));
    assert!(!carries_scope_mods(8), "Thompson");
    assert_eq!(mod_model_attachments(25)[0].1, "tag_scope2");
    assert_eq!(mod_model_attachments(31)[0].1, "tag_scope");
    assert_eq!(mod_model_attachments(31)[1].1, "tag_flash");
    // The adjustment keeps the tag frame for untouched slots.
    let tag = TagPose {
        origin: glam::Vec3::new(1.0, 2.0, 3.0),
        axis: glam::Mat3::IDENTITY,
    };
    assert_eq!(adjusted_mod_tag(tag, 31, 0).origin, tag.origin);
    let shifted = adjusted_mod_tag(tag, 25, 0);
    assert!((shifted.origin - glam::Vec3::new(1.0, 1.8, 3.4)).length() < 1e-5);
    assert_eq!(flash_scale(None), 1.0);
    assert_eq!(flash_scale(Some(0.0)), 1.0);
    assert_eq!(flash_scale(Some(0.6)), 0.6);
    assert_eq!(flash_scale_with_old(Some(0.5), 0), 0.5);
    assert_eq!(flash_scale_with_old(Some(0.5), 1), 1.0);
    assert_eq!(first_person_flash_offset(WP_KAR98, 73.739_784, 0), 8.0);
    assert_eq!(first_person_flash_offset(WP_GARAND, 73.739_784, 0), 14.0);
    assert_eq!(first_person_flash_offset(WP_CARBINE, 73.739_784, 0), 14.0);
    assert_eq!(first_person_flash_offset(31, 73.739_784, 0), 14.0);
    assert_eq!(first_person_flash_offset(3, 73.739_784, 0), 0.0);
    assert!(muzzle_flash_active(Some(1000), 1000));
    assert!(muzzle_flash_active(Some(1000), 1029));
    assert!(!muzzle_flash_active(Some(1000), 1030));
    assert!(!muzzle_flash_active(Some(1000), 990));
    let mut cvars = etgold_cvar::CvarRegistry::default();
    assert_eq!(gun_offset_cvars(&cvars), glam::Vec3::ZERO);
    cvars
        .register("cg_gun_x", "2", etgold_cvar::CvarFlags::empty())
        .unwrap();
    cvars
        .register("cg_gunZ", "-1.5", etgold_cvar::CvarFlags::empty())
        .unwrap();
    assert_eq!(gun_offset_cvars(&cvars), glam::Vec3::new(2.0, 0.0, -1.5));
}

#[test]
fn hide_rules_follow_cg_add_view_weapon() {
    assert!(!viewmodel_hidden(&visible()));
    let cases: [fn(&mut ViewModelHideInput); 12] = [
        |i: &mut ViewModelHideInput| i.has_update = false,
        |i: &mut ViewModelHideInput| i.third_person = true,
        |i: &mut ViewModelHideInput| i.scoped = true,
        |i: &mut ViewModelHideInput| i.binoculars = true,
        |i: &mut ViewModelHideInput| i.team = TEAM_SPECTATOR,
        |i: &mut ViewModelHideInput| i.pm_type = PM_INTERMISSION,
        |i: &mut ViewModelHideInput| i.pm_flags = PMF_LIMBO,
        |i: &mut ViewModelHideInput| i.hweapon_use = true,
        |i: &mut ViewModelHideInput| i.e_flags = EF_MG42_ACTIVE,
        |i: &mut ViewModelHideInput| i.e_flags = EF_ZOOMING,
        |i: &mut ViewModelHideInput| i.draw_gun = 0,
        |i: &mut ViewModelHideInput| i.weapon = 0,
    ];
    for f in cases {
        let mut i = visible();
        f(&mut i);
        assert!(viewmodel_hidden(&i), "{i:?}");
    }
    // `cg_drawGun 2`: knife and grenades stay, the MP40 goes.
    let mut i = visible();
    i.draw_gun = 2;
    assert!(viewmodel_hidden(&i));
    i.weapon = 1;
    assert!(!viewmodel_hidden(&i));
    i.weapon = 4;
    assert!(!viewmodel_hidden(&i));
}

#[test]
fn depth_compression_preserves_view_direction() {
    let eye = glam::Vec3::new(10.0, -5.0, 40.0);
    let p = glam::Vec3::new(30.0, 0.0, 30.0);
    let c = depth_compress(eye, p, VIEWMODEL_DEPTH_SCALE);
    assert!(((c - eye).normalize() - (p - eye).normalize()).length() < 1e-5);
    assert!(((c - eye).length() - (p - eye).length() * VIEWMODEL_DEPTH_SCALE).abs() < 1e-4);
    // The nearest geometry ET draws (r_znear 3) stays in front of the near plane.
    const { assert!(3.0 * VIEWMODEL_DEPTH_SCALE >= LIVE_CAMERA_NEAR - 1e-6) };
}

#[test]
fn part_blend_outs() {
    // Pistol left hand only while reloading.
    assert!(part_hidden(7, 3, 0, weap_anim::IDLE1, 0, None));
    assert!(!part_hidden(
        7,
        3,
        WEAPON_RELOADING,
        weap_anim::RELOAD1,
        20,
        None
    ));
    assert!(!part_hidden(7, 0, 0, weap_anim::IDLE1, 0, None));
    // Panzerfaust right hand only while dropping; visor part 1 hides 700 ms after firing.
    assert!(part_hidden(5, 4, 0, weap_anim::IDLE1, 0, None));
    assert!(!part_hidden(
        5,
        4,
        WEAPON_DROPPING,
        weap_anim::DROP,
        0,
        None
    ));
    assert!(!part_hidden(
        WP_PANZERFAUST,
        1,
        WEAPON_FIRING,
        weap_anim::ATTACK1,
        0,
        Some(700)
    ));
    assert!(part_hidden(
        WP_PANZERFAUST,
        1,
        WEAPON_FIRING,
        weap_anim::ATTACK1,
        0,
        Some(701)
    ));
    assert!(!part_hidden(
        WP_PANZERFAUST,
        1,
        0,
        weap_anim::IDLE1,
        0,
        Some(1200)
    ));
    // Garand / Garand Scope parts 3 & 5 hidden outside `WEAPON_RELOADING`.
    for garand in [WP_GARAND, WP_GARAND_SCOPE] {
        for part in [3, 5] {
            assert!(part_hidden(garand, part, 0, weap_anim::IDLE1, 0, None));
            assert!(!part_hidden(
                garand,
                part,
                WEAPON_RELOADING,
                weap_anim::RELOAD1,
                10,
                None
            ));
        }
    }
    // Thompson reload pop.
    assert!(part_hidden(
        8,
        1,
        WEAPON_RELOADING,
        weap_anim::RELOAD1,
        30,
        None
    ));
    assert!(!part_hidden(
        8,
        1,
        WEAPON_RELOADING,
        weap_anim::RELOAD1,
        40,
        None
    ));
    assert!(!part_hidden(3, 2, 0, weap_anim::IDLE1, 0, None));
}

/// Regression: the first-person Thompson and gloves rendered untextured white / grey because
/// Bevy's sun + PBR specular (and the gun's hint-derived metallic) swamped their dark stock
/// textures. Lit viewmodel surfaces are lightgrid-only (ET `rgbGen lightingDiffuse`): unlit,
/// textures kept, shaded from the lightgrid sample at the eye.
#[test]
fn lit_viewmodel_materials_are_lightgrid_only_and_keep_their_textures() {
    use super::super::material::{Q3_EXP_DIR_LIGHTGRID, Q3EnhancedKey};
    use super::super::models::model_material_q3;
    use etgold_shader::ShaderLibrary;

    let mut lib = ShaderLibrary::new();
    lib.add_script(
        r"
        models/weapons2/thompson/thompson_la
        {
            {
                map textures/effects/envmap_slate.tga
                rgbGen lightingdiffuse
                tcGen environment
            }
            {
                map models/weapons2/thompson/thompson_la_yd.tga
                blendFunc GL_ONE GL_ONE_MINUS_SRC_ALPHA
                rgbGen lightingdiffuse
            }
        }
        models/weapons2/mp40/f_mp40
        {
            cull none
            {
                map models/weapons2/mp40/f_mp40.tga
                blendFunc GL_ONE GL_ONE
            }
        }
        ",
    );
    let root = std::env::temp_dir().join(format!("etgold_viewmodel_lit_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for path in [
        "textures/effects/envmap_slate.png",
        "models/weapons2/thompson/thompson_la_yd.png",
        "models/weapons2/mp40/hand16.png",
        "models/weapons2/mp40/f_mp40.png",
    ] {
        let full = root.join("etmain").join(path);
        std::fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
        image::RgbaImage::from_pixel(4, 4, image::Rgba([60, 40, 20, 255]))
            .save(&full)
            .expect("write texture fixture");
    }
    let vfs = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, "", "etmain"))
        .expect("mount temp VFS");

    let mut meshes = Assets::<Mesh>::default();
    let mut std_mats = Assets::<StandardMaterial>::default();
    let mut q3_mats = Assets::<Q3EnhancedMaterial>::default();
    let mut anims = Q3MaterialAnimations::default();
    let mut images = Assets::<Image>::default();
    let mut textures = TextureCache::default();
    let settings = RenderSettings::default();
    let mut ctx = Q3ModelAssetCtx {
        meshes: &mut meshes,
        materials: &mut std_mats,
        q3_materials: &mut q3_mats,
        material_animations: &mut anims,
        images: &mut images,
        textures: &mut textures,
        vfs: Some(&vfs),
        shaders: Some(&lib),
        settings: &settings,
        material_cache: None,
    };

    let mut lit = Vec::new();
    for shader in [
        "models/weapons2/thompson/thompson_la.tga",
        "models/weapons2/mp40/hand16.tga",
        "models/weapons2/mp40/f_mp40",
    ] {
        let material = model_material_q3(&mut ctx, shader).expect(shader);
        collect_lit_material(&material, &mut ctx, &mut lit);
    }
    // The additive muzzle flash stays fullbright and untouched.
    assert_eq!(lit.len(), 2);

    let (ambient, directed, dir) = (Vec3::splat(0.3), Vec3::splat(0.5), Vec3::Y);
    for (material, base) in &lit {
        material.apply_lightgrid(
            *base,
            Color::srgb(0.5, 0.5, 0.5),
            Some((ambient, directed, dir)),
            ctx.materials,
            ctx.q3_materials,
        );
        let ModelMaterial::Enhanced(h) = material else {
            panic!("expected Q3EnhancedMaterial viewmodel surfaces");
        };
        let mat = ctx.q3_materials.get(h).expect("viewmodel material");
        // No sun / ambient / specular on top of the lightgrid.
        assert!(mat.base.unlit);
        let base_texture = mat.base.base_color_texture.as_ref().expect("base texture");
        assert!(ctx.images.get(base_texture).is_some());
        // Lightgrid shading is active via uniform flags without splitting shader permutations.
        assert_ne!(mat.extension.params.exp_info.x & Q3_EXP_DIR_LIGHTGRID, 0);
        assert_eq!(
            mat.extension.params.exp_lg_ambient,
            Vec4::new(0.3, 0.3, 0.3, 1.0)
        );
        assert_eq!(
            Q3EnhancedKey::from(&mat.extension).bits & !Q3EnhancedKey::MULTI_LAYER,
            0
        );
    }
    // The scripted gun keeps its composited texture stage.
    let ModelMaterial::Enhanced(gun) = &lit[0].0 else {
        unreachable!()
    };
    let gun = ctx.q3_materials.get(gun).expect("gun");
    assert!(gun.extension.layer0_texture.is_some());
    assert!(gun.extension.params.light_params.y > 0.5);

    // Maps without a lightgrid fall back to the flat tint (still lightgrid-only).
    let (hands, base) = &lit[1];
    hands.apply_lightgrid(
        *base,
        Color::srgb(0.5, 0.5, 0.5),
        None,
        ctx.materials,
        ctx.q3_materials,
    );
    let ModelMaterial::Enhanced(h) = hands else {
        unreachable!()
    };
    let mat = ctx.q3_materials.get(h).expect("hands");
    assert!(mat.base.unlit);
    assert_eq!(mat.extension.params.exp_info.x & Q3_EXP_DIR_LIGHTGRID, 0);
    assert!((mat.base.base_color.to_srgba().red - 0.5).abs() < 1e-4);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn pose_key_merges_lerps_that_evaluate_to_one_frame() {
    // a held frame keeps one vertex cache key however `backlerp` drifts.
    assert_eq!(pose_key(4, 4, 0.3), pose_key(4, 4, 0.7));
    assert_eq!(pose_key(2, 5, 0.0), pose_key(5, 5, 0.42));
    assert_eq!(pose_key(2, 5, 1.0), pose_key(2, 2, 0.0));
    assert_ne!(pose_key(2, 5, 0.25), pose_key(2, 5, 0.5));
}

#[test]
fn smooth_viewmodel_pose_key_resolves_subframe_backlerp_and_skips_held_frames() {
    // Two 360 Hz frames (~2.78 ms apart inside a 50 ms keyframe -> backlerp delta ~0.055)
    // collapse in coarse 12-step quantization (~0.083 step), but resolve cleanly when
    // `r_expSmoothAnimations` is enabled.
    let b0 = 0.50;
    let b1 = 0.52;
    assert_eq!(
        pose_key_with_smooth(2, 3, b0, false),
        pose_key_with_smooth(2, 3, b1, false)
    );
    assert_ne!(
        pose_key_with_smooth(2, 3, b0, true),
        pose_key_with_smooth(2, 3, b1, true)
    );
    // Held single-frame poses still deduplicate cleanly, and NaN degrades safely to frame.
    assert_eq!(
        pose_key_with_smooth(4, 4, 0.25, true),
        pose_key_with_smooth(4, 4, 0.75, true)
    );
    assert_eq!(pose_key_with_smooth(2, 5, f32::NAN, true), (5, 5, 0));
}

#[derive(Resource, Default)]
struct RootVisibilityChanges(usize);

#[test]
fn hidden_viewmodel_visibility_is_not_rewritten_every_frame() {
    // `sync_live_camera_system` no longer forces `Inherited` before
    // `sync_viewmodel_system` hides a scoped viewmodel again, every frame.
    use crate::bridge::world::{ZoomOverlayState, sync_live_camera_system};
    use etgold_cgame::WeaponId;
    use etgold_shader::ShaderLibrary;

    let root_dir =
        std::env::temp_dir().join(format!("etgold_viewmodel_vis_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root_dir);
    std::fs::create_dir_all(root_dir.join("etmain")).expect("mkdir");
    let vfs = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root_dir, "", "etmain"))
        .expect("mount temp VFS");

    let mut frame = LiveFrame {
        active: true,
        ..Default::default()
    };
    frame.output.render.push(CGameRenderEvent::CameraUpdate {
        origin: glam::Vec3::ZERO,
        angles_deg: glam::Vec3::ZERO,
        fov_x_deg: 90.0,
        fov_y_deg: 73.7,
        leanf: 0.0,
        scoped: true,
        binoculars: false,
        zoom_sensitivity: 1.0,
        third_person: false,
    });
    frame.output.render.push(CGameRenderEvent::ViewModelUpdate {
        weapon: WeaponId::Mp40,
        model_path: Arc::from(""),
        offset: glam::Vec3::ZERO,
        angles_deg: glam::Vec3::ZERO,
        crosshair_spread: 0.0,
    });

    let mut app = App::new();
    app.insert_resource(frame)
        .insert_resource(MapVfsResource {
            vfs: Arc::new(vfs),
            shaders: Arc::new(ShaderLibrary::default()),
        })
        .init_resource::<ClientGameSession>()
        .init_resource::<ZoomOverlayState>()
        .init_resource::<ViewModelRig>()
        .init_resource::<WeaponAssetCache>()
        .init_resource::<MuzzleAnchors>()
        .init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<StandardMaterial>>()
        .init_resource::<Assets<Q3EnhancedMaterial>>()
        .init_resource::<Q3MaterialAnimations>()
        .init_resource::<Assets<Image>>()
        .init_resource::<TextureCache>()
        .init_resource::<RenderSettings>()
        .init_resource::<RootVisibilityChanges>()
        .add_systems(
            Update,
            (
                sync_live_camera_system,
                sync_viewmodel_system,
                |q: Query<Ref<Visibility>, With<FirstPersonViewModel>>,
                 mut changes: ResMut<RootVisibilityChanges>| {
                    changes.0 += q.iter().filter(|v| v.is_changed()).count();
                },
            )
                .chain(),
        );
    let root = app
        .world_mut()
        .spawn((
            FirstPersonViewModel,
            Transform::IDENTITY,
            Visibility::Hidden,
        ))
        .id();
    app.world_mut().resource_mut::<ViewModelRig>().root = Some(root);
    app.update();
    let after_first = app.world().resource::<RootVisibilityChanges>().0;
    for _ in 0..4 {
        app.update();
    }
    assert_eq!(
        *app.world().get::<Visibility>(root).unwrap(),
        Visibility::Hidden
    );
    assert_eq!(
        app.world().resource::<RootVisibilityChanges>().0,
        after_first,
        "a scoped viewmodel must stay hidden without per-frame visibility writes"
    );
    let _ = std::fs::remove_dir_all(&root_dir);
}

#[test]
fn spawn_viewmodel_root_inserts_first_person_viewmodel_marker() {
    let mut app = App::new();
    app.add_systems(Startup, |mut commands: Commands| {
        let _ = spawn_viewmodel_root(&mut commands);
    });
    app.update();
    let world = app.world_mut();
    let mut q = world.query_filtered::<Entity, With<FirstPersonViewModel>>();
    assert_eq!(q.iter(world).count(), 1);
}

#[test]
fn mounted_tank_viewmodel_is_visible_and_animates_recoil_and_heat() {
    // `EF_MOUNTEDTANK` renders the first-person mounted tank MG even when the
    // handheld weapon is 0 or `cg_drawGun 2` is set.
    let mut i = visible();
    i.e_flags = EF_MOUNTEDTANK;
    i.weapon = 0;
    i.draw_gun = 2;
    assert!(mounted_tank_viewmodel_visible(&i));
    assert!(!viewmodel_hidden(&i));

    // Still hidden in third person, dead, scoped, binoculars, or `cg_drawGun 0`.
    for hide in [
        |x: &mut ViewModelHideInput| x.third_person = true,
        |x: &mut ViewModelHideInput| x.pm_type = PM_DEAD,
        |x: &mut ViewModelHideInput| x.e_flags |= EF_DEAD,
        |x: &mut ViewModelHideInput| x.scoped = true,
        |x: &mut ViewModelHideInput| x.binoculars = true,
        |x: &mut ViewModelHideInput| x.draw_gun = 0,
    ] {
        let mut c = i;
        hide(&mut c);
        assert!(!mounted_tank_viewmodel_visible(&c), "{c:?}");
        assert!(viewmodel_hidden(&c), "{c:?}");
    }

    // Tank `density & 8` selects Browning; team fallback picks Allied Browning / Axis MG42.
    assert!(mounted_tank_uses_browning(Some(8), TEAM_AXIS));
    assert!(!mounted_tank_uses_browning(Some(0), TEAM_ALLIES));
    assert!(mounted_tank_uses_browning(None, TEAM_ALLIES));
    assert!(!mounted_tank_uses_browning(None, TEAM_AXIS));
    assert!(!mounted_tank_mg_model_candidates(true).is_empty());
    assert!(!mounted_tank_mg_model_candidates(false).is_empty());

    // Firing kicks the gun backward and adds pitch/roll jitter; high heat produces glow.
    let (rest_off, rest_sway, cold_glow) = mounted_tank_mg_motion(1000, None, false, 0);
    assert_eq!(rest_off, MOUNTED_TANK_MG_OFFSET);
    assert_eq!(rest_sway, glam::Vec3::ZERO);
    assert_eq!(cold_glow, 0.0);

    let (fire_off, fire_sway, hot_glow) = mounted_tank_mg_motion(1010, Some(1000), true, 255);
    assert!(fire_off.x < rest_off.x, "firing must recoil backward");
    assert!(fire_sway.length() > 0.0, "firing must jitter the gun");
    assert!((hot_glow - 1.0).abs() < 1e-4, "max heat glow: {hot_glow}");
}

#[test]
fn pmf_follow_shows_followed_players_viewmodel_when_alive() {
    // spectators and limbo players following a live player see their weapon.
    let mut spec_follow = visible();
    spec_follow.team = TEAM_SPECTATOR;
    spec_follow.pm_flags = PMF_FOLLOW;
    assert!(!viewmodel_hidden(&spec_follow));

    let mut limbo_follow = visible();
    limbo_follow.pm_flags = PMF_LIMBO | PMF_FOLLOW;
    assert!(!viewmodel_hidden(&limbo_follow));

    // Following a player manning a tank also renders the mounted tank MG.
    let mut tank_follow = spec_follow;
    tank_follow.e_flags = EF_MOUNTEDTANK;
    tank_follow.weapon = 0;
    assert!(mounted_tank_viewmodel_visible(&tank_follow));
    assert!(!viewmodel_hidden(&tank_follow));

    // Free-roaming spectators and unfollowed limbo players remain hidden.
    let mut free_spec = visible();
    free_spec.team = TEAM_SPECTATOR;
    assert!(viewmodel_hidden(&free_spec));
    let mut unfollowed_limbo = visible();
    unfollowed_limbo.pm_flags = PMF_LIMBO;
    assert!(viewmodel_hidden(&unfollowed_limbo));

    // Following a dead or intermission target still hides the viewmodel.
    let mut dead_follow = spec_follow;
    dead_follow.pm_type = PM_DEAD;
    assert!(viewmodel_hidden(&dead_follow));
    let mut ef_dead_follow = spec_follow;
    ef_dead_follow.e_flags = EF_DEAD;
    assert!(viewmodel_hidden(&ef_dead_follow));
    let mut intermission_follow = spec_follow;
    intermission_follow.pm_type = PM_INTERMISSION;
    assert!(viewmodel_hidden(&intermission_follow));
}

#[test]
fn mounted_tank_mg_populates_brass_and_flamethrower_exempts_flash_model() {
    // mounted tank MG populates `EjectBrassFunc::MachineGun` brass anchor.
    let empty = etgold_models::WeaponFile::default();
    assert_eq!(
        mounted_tank_mg_brass(&empty),
        (EjectBrassFunc::MachineGun, glam::Vec3::ZERO)
    );
    let mut custom = etgold_models::WeaponFile::default();
    custom.first_person.eject_brass_offset = Some([2.0, -3.0, 1.0]);
    assert_eq!(
        mounted_tank_mg_brass(&custom),
        (EjectBrassFunc::MachineGun, glam::Vec3::new(2.0, -3.0, 1.0))
    );

    // `WP_FLAMETHROWER` (6) is exempt from drawing a muzzle flash MD3 model.
    assert!(!weapon_draws_muzzle_flash_model(6));
    assert!(weapon_draws_muzzle_flash_model(3));
}

fn viewmodel_test_app(
    name: &str,
) -> (
    App,
    impl FnMut(&mut App, etgold_cgame::WeaponId, i32),
    std::path::PathBuf,
) {
    use etgold_cgame::WeaponId;
    use etgold_shader::ShaderLibrary;

    let root_dir =
        std::env::temp_dir().join(format!("etgold_viewmodel_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root_dir);
    std::fs::create_dir_all(root_dir.join("etmain")).expect("mkdir");
    let vfs = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root_dir, "", "etmain"))
        .expect("mount temp VFS");

    let mut app = App::new();
    app.insert_resource(LiveFrame {
        active: true,
        ..Default::default()
    })
    .insert_resource(MapVfsResource {
        vfs: Arc::new(vfs),
        shaders: Arc::new(ShaderLibrary::default()),
    })
    .init_resource::<ClientGameSession>()
    .init_resource::<ViewModelRig>()
    .init_resource::<WeaponAssetCache>()
    .init_resource::<MuzzleAnchors>()
    .init_resource::<Assets<Mesh>>()
    .init_resource::<Assets<StandardMaterial>>()
    .init_resource::<Assets<Q3EnhancedMaterial>>()
    .init_resource::<Q3MaterialAnimations>()
    .init_resource::<Assets<Image>>()
    .init_resource::<TextureCache>()
    .init_resource::<RenderSettings>()
    .add_systems(Update, sync_viewmodel_system);

    let mut seq = 0;
    let set_frame = move |app: &mut App, weapon: WeaponId, e_flags: i32| {
        seq += 1;
        let time = 1000 + seq * 50;
        let mut ps = etgold_net::PlayerState {
            command_time: time,
            weapon: weapon.as_i32(),
            e_flags,
            ..etgold_net::PlayerState::default()
        };
        ps.persistant[PERS_TEAM] = TEAM_AXIS as i16;
        ps.stats[0] = 100;
        let out = {
            let mut session = app.world_mut().resource_mut::<ClientGameSession>();
            session
                .cgame
                .on_snapshot(std::sync::Arc::new(etgold_net::Snapshot {
                    server_time: time,
                    message_num: seq,
                    valid: true,
                    player_state: ps,
                    ..etgold_net::Snapshot::default()
                }))
                .expect("snap");
            session
                .cgame
                .tick_frame(
                    &etgold_physics::ClipMap::empty(),
                    etgold_cgame::CGameFrameInput {
                        cg_time_ms: time,
                        dt_sec: 0.016,
                        ..etgold_cgame::CGameFrameInput::default()
                    },
                )
                .expect("tick")
        };

        let mut frame = app.world_mut().resource_mut::<LiveFrame>();
        frame.active = true;
        frame.cg_time_ms = time;
        frame.output = out;
    };
    (app, set_frame, root_dir)
}

#[test]
fn switching_at_capacity_reuses_the_requested_rig_and_evicts_only_one_on_miss() {
    use etgold_cgame::WeaponId;
    let (mut app, mut set_frame, root_dir) = viewmodel_test_app("capacity");
    // 24 hidden rigs and one active. Skip non-player effects and binoculars.
    for id in (1..=29).filter(|n| !matches!(n, 16..=18 | 20)) {
        set_frame(&mut app, WeaponId::from_i32(id).unwrap(), 0);
        app.update();
    }
    let rig = app.world().resource::<ViewModelRig>();
    assert_eq!(rig.cached.len(), 24);
    let knife = rig.cached[0].1.entity;
    let luger = rig.cached[1].1.entity;
    let mp40 = rig.cached[2].1.entity;

    set_frame(&mut app, WeaponId::Knife, 0);
    app.update();
    let rig = app.world().resource::<ViewModelRig>();
    assert_eq!(rig.content.as_ref().unwrap().entity, knife);
    assert_eq!(rig.cached.len(), 24);
    assert_eq!(rig.cached[0].1.entity, luger);

    set_frame(&mut app, WeaponId::None, 0);
    app.update();
    let rig = app.world().resource::<ViewModelRig>();
    assert_eq!(rig.cached.len(), 24);
    assert_eq!(rig.cached[0].1.entity, mp40);
    assert_eq!(rig.cached.back().unwrap().1.entity, knife);
    assert!(app.world().get_entity(luger).is_err());
    let _ = std::fs::remove_dir_all(&root_dir);
}

#[test]
fn unarmed_clears_rig_and_anchors_while_preserving_mounted_tank_transitions() {
    use etgold_cgame::WeaponId;
    let (mut app, mut set_frame, root_dir) = viewmodel_test_app("unarmed");

    // 1. Armed with MP40 -> active rig key matches MP40.
    set_frame(&mut app, WeaponId::Mp40, 0);
    app.update();
    assert_eq!(
        app.world().resource::<ViewModelRig>().key,
        Some((WeaponId::Mp40.as_i32(), TEAM_AXIS, 0))
    );

    // 2. Unarmed -> clears active rig key/content and muzzle/brass anchors.
    app.world_mut().resource_mut::<MuzzleAnchors>().first_person = Some((0, Vec3::X, Vec3::Y));
    set_frame(&mut app, WeaponId::None, 0);
    app.update();
    let rig = app.world().resource::<ViewModelRig>();
    assert_eq!(rig.key, None);
    assert!(rig.content.is_none());
    let anchors = app.world().resource::<MuzzleAnchors>();
    assert!(anchors.first_person.is_none());
    assert!(anchors.first_person_b.is_none());
    assert!(anchors.first_person_brass.is_none());

    // 3. Re-armed with a different weapon (Luger) -> active rig switches cleanly.
    set_frame(&mut app, WeaponId::Luger, 0);
    app.update();
    assert_eq!(
        app.world().resource::<ViewModelRig>().key,
        Some((WeaponId::Luger.as_i32(), TEAM_AXIS, 0))
    );

    // 4. Enter mounted tank while unarmed -> mounted-gun path stays active.
    set_frame(&mut app, WeaponId::None, EF_MOUNTEDTANK);
    app.update();
    assert_eq!(
        app.world().resource::<ViewModelRig>().key,
        Some((MOUNTED_TANK_MG42_KEY, TEAM_AXIS, 0))
    );

    // 5. Leave mounted tank into unarmed -> clears mounted rig cleanly.
    set_frame(&mut app, WeaponId::None, 0);
    app.update();
    assert_eq!(app.world().resource::<ViewModelRig>().key, None);
    assert!(app.world().resource::<ViewModelRig>().content.is_none());

    let _ = std::fs::remove_dir_all(&root_dir);
}

#[test]
fn satchel_det_indicator_flips_at_2000u_and_sweeps_needle() {
    // range lights flip at 2000u and needle sweeps -30..+30 proportional to d^2/2000^2.
    let player = glam::Vec3::ZERO;
    assert_eq!(satchel_det_indicator(None, player), (false, 30.0));
    let (in_zero, yaw_zero) = satchel_det_indicator(Some(glam::Vec3::ZERO), player);
    assert!(in_zero);
    assert!((yaw_zero - (-30.0)).abs() < 1e-4);

    let (in_half, yaw_half) =
        satchel_det_indicator(Some(glam::Vec3::new(1000.0, 0.0, 0.0)), player);
    assert!(in_half);
    assert!((yaw_half - (-15.0)).abs() < 1e-4);

    let (in_edge, yaw_edge) =
        satchel_det_indicator(Some(glam::Vec3::new(2000.0, 0.0, 0.0)), player);
    assert!(in_edge);
    assert!((yaw_edge - 30.0).abs() < 1e-4);

    let (in_far, yaw_far) = satchel_det_indicator(Some(glam::Vec3::new(2001.0, 0.0, 0.0)), player);
    assert!(!in_far);
    assert!((yaw_far - 30.0).abs() < 1e-4);
}

#[test]
fn viewmodel_shader_variant_covers_syringe_recovery_and_skill_upgrades() {
    // 1P syringe recovery (650 ms -> variant 2), First Aid Lv4 (variant 1),
    // and Signals Lv1 ammo pack (variant 1).
    let mut syringe = etgold_models::WeaponFile::default();
    syringe.mod_models[0] = Some("models/multiplayer/syringe/adrenaline".to_owned());
    syringe.mod_models[1] = Some("models/multiplayer/syringe/recovery".to_owned());
    let mut skills = [0u8; 7];
    assert_eq!(
        viewmodel_shader_variant(WP_MEDIC_SYRINGE, &syringe, None, 1000, &skills, None),
        0
    );
    assert_eq!(
        viewmodel_shader_variant(WP_MEDIC_SYRINGE, &syringe, Some(1000), 1500, &skills, None),
        2
    );
    assert_eq!(
        viewmodel_shader_variant(WP_MEDIC_SYRINGE, &syringe, Some(1000), 1650, &skills, None),
        0
    );
    skills[etgold_cgame::SkillCategory::FirstAid as usize] = 4;
    assert_eq!(
        viewmodel_shader_variant(WP_MEDIC_SYRINGE, &syringe, Some(1000), 1650, &skills, None),
        1
    );

    let mut ammo = etgold_models::WeaponFile::default();
    ammo.mod_models[0] = Some("models/multiplayer/ammopack/ammopack_2".to_owned());
    assert_eq!(
        viewmodel_shader_variant(WP_AMMO, &ammo, None, 1000, &skills, None),
        0
    );
    skills[etgold_cgame::SkillCategory::Signals as usize] = 1;
    assert_eq!(
        viewmodel_shader_variant(WP_AMMO, &ammo, None, 1000, &skills, None),
        1
    );
}

#[test]
fn deployed_mortar_and_bipod_mg_articulate_from_mounted_weapon_angles() {
    // mortar gun counter-pitches (-0.4 * dPitch), W_PART_3 rolls (0.8 * dYaw);
    // set MG counter-pitches (-0.75 * dPitch) & yaws (-0.075 * dPitch) and shifts tripod
    // parts W_PART_2..=W_PART_5 along viewaxis[2] by 0.6 * dPitch.
    let delta_pitch = 20.0;
    let delta_yaw = 15.0;
    let mortar_gun = set_weapon_gun_pose(TagPose::IDENTITY, 43, delta_pitch);
    let expected_mortar = angles_to_axis(glam::Vec3::new(-8.0, 0.0, 0.0));
    assert!((mortar_gun.axis.x_axis - expected_mortar.x_axis).length() < 1e-4);

    let mg_gun = set_weapon_gun_pose(TagPose::IDENTITY, 47, delta_pitch);
    let expected_mg = angles_to_axis(glam::Vec3::new(-15.0, -1.5, 0.0));
    assert!((mg_gun.axis.x_axis - expected_mg.x_axis).length() < 1e-4);

    let part3 = set_weapon_part_pose(
        TagPose::IDENTITY,
        43,
        2,
        delta_pitch,
        delta_yaw,
        glam::Mat3::IDENTITY,
        glam::Mat3::IDENTITY,
    );
    let expected_roll = angles_to_axis(glam::Vec3::new(0.0, 0.0, 12.0));
    assert!((part3.axis.y_axis - expected_roll.y_axis).length() < 1e-4);

    let part1 = set_weapon_part_pose(
        TagPose::IDENTITY,
        43,
        0,
        delta_pitch,
        delta_yaw,
        glam::Mat3::IDENTITY,
        glam::Mat3::IDENTITY,
    );
    assert!((part1.origin.x - (-4.0)).abs() < 1e-4);

    for tripod_part in 1..=4 {
        let shifted = set_weapon_part_pose(
            TagPose::IDENTITY,
            47,
            tripod_part,
            delta_pitch,
            delta_yaw,
            glam::Mat3::IDENTITY,
            glam::Mat3::IDENTITY,
        );
        assert!((shifted.origin.z - 12.0).abs() < 1e-4);
    }

    // Spectated set weapon initializes mountedWeaponAngles once from snap.viewangles.
    let mut cache = None;
    let first = resolve_mounted_weapon_angles(
        &mut cache,
        true,
        5,
        43,
        glam::Vec3::ZERO,
        glam::Vec3::new(-40.0, 90.0, 0.0),
    );
    assert_eq!(first, Some(glam::Vec3::new(320.0, 90.0, 0.0)));
    let second = resolve_mounted_weapon_angles(
        &mut cache,
        true,
        5,
        43,
        glam::Vec3::ZERO,
        glam::Vec3::new(-55.0, 110.0, 0.0),
    );
    assert_eq!(second, first);
    assert_eq!(
        resolve_mounted_weapon_angles(&mut cache, true, 5, 3, glam::Vec3::ZERO, glam::Vec3::ZERO),
        None
    );
}

#[test]
fn fov_offsets_prone_crawl_lean_binoc_anim_and_garand_reload_pose() {
    // stock fovOffset and ET:Legacy dynamic gun FOV shift.
    assert_eq!(gun_fov_z_offset(70.0, 75), 0.0);
    assert!((gun_fov_z_offset(90.0, 75) - (-3.0)).abs() < 1e-5);
    assert!((gun_fov_z_offset(110.0, 75) - (-7.0)).abs() < 1e-5);
    assert!((gun_fov_z_offset(90.0, 0) - 0.0).abs() < 1e-5);
    assert!((gun_fov_z_offset(105.0, 0) - (-3.0)).abs() < 1e-5);

    let fallback = etl_dynamic_gun_fov_shift(105.0, None, None, glam::Mat3::IDENTITY);
    assert!((fallback - glam::Vec3::new(0.0, 0.0, -3.0)).length() < 1e-5);
    let interp = etl_dynamic_gun_fov_shift(
        105.0,
        Some([-2.0, 2.0, 1.0]),
        Some([-4.0, 6.0, 3.0]),
        glam::Mat3::IDENTITY,
    );
    // [up=-3, forward=4, right=2] with identity axis (forward=+X, left=+Y => right=-Y, up=+Z).
    assert!((interp - glam::Vec3::new(4.0, -2.0, -3.0)).length() < 1e-5);

    // Prone crawl retraction ramps 0 -> 1 over 200 ms and extends 1 -> 0 over 200 ms.
    let mut prone = ProneCrawlTracker::default();
    assert_eq!(prone.update(false, 100), 0.0);
    assert_eq!(prone.update(true, 1000), 0.0);
    assert!((prone.update(true, 1100) - 0.5).abs() < 1e-5);
    assert_eq!(prone.update(true, 1250), 1.0);
    let retracted = prone_crawl_retraction_offset(1.0);
    assert_eq!(retracted, glam::Vec3::new(-20.0, 3.0, 0.0));
    assert_eq!(prone.update(false, 1300), 1.0);
    assert!((prone.update(false, 1400) - 0.5).abs() < 1e-5);
    assert_eq!(prone.update(false, 1500), 0.0);

    // Lean counter-roll cancels view roll on standard guns, pitches down, and shifts opposite
    // lean.
    let mut origin = glam::Vec3::ZERO;
    let mut angles = glam::Vec3::new(0.0, 0.0, 14.0);
    apply_lean_weapon_adjust(&mut origin, &mut angles, glam::Vec3::ZERO, 28.0, 3);
    assert!(angles.z.abs() < 1e-4, "counter-rolled level: {}", angles.z);
    assert!((angles.x - 14.0).abs() < 1e-4, "pitched down: {}", angles.x);
    assert!(
        origin.y > 0.0,
        "peek shift moves left (+Y) when leaning right"
    );

    // Binocular zoom override toggles `weap_anim` cleanly and ignores non-binoc / dead states.
    let raised = effective_weap_anim(
        weap_anim::IDLE1 as i32,
        WP_BINOCULARS,
        0,
        0,
        Some(weap_anim::ALTSWITCHTO as i32),
    );
    assert_eq!(
        raised & !etgold_models::ANIM_TOGGLEBIT,
        weap_anim::ALTSWITCHTO as i32
    );
    assert_eq!(
        effective_weap_anim(
            weap_anim::IDLE1 as i32,
            WP_BINOCULARS,
            PM_DEAD,
            0,
            Some(weap_anim::ALTSWITCHTO as i32)
        ),
        weap_anim::IDLE1 as i32
    );

    // Garand reload clip/bullet pose shifts parts 3 & 5 only during `WEAPON_RELOADING`.
    let p3 = garand_reload_part_pose(TagPose::IDENTITY, WP_GARAND, 3, WEAPON_RELOADING);
    assert!((p3.origin - glam::Vec3::new(-1.0, 0.2, 0.7)).length() < 1e-5);
    let p5 = garand_reload_part_pose(TagPose::IDENTITY, WP_GARAND_SCOPE, 5, WEAPON_RELOADING);
    assert!((p5.origin - glam::Vec3::new(-0.3, -0.2, 0.7)).length() < 1e-5);
    assert_eq!(
        garand_reload_part_pose(TagPose::IDENTITY, WP_GARAND, 3, 0).origin,
        glam::Vec3::ZERO
    );
}
