use std::collections::{HashMap, HashSet};

use super::fire::*;
use super::held::*;
use super::*;
use crate::render::characters::EF_DEAD;
use crate::render::et_to_bevy_pos;
use etgold_cgame::bg_public::{EF_MG42_ACTIVE, EF_ZOOMING};
use etgold_cgame::{CGameAudioEvent, CGameOutput, CGameVfxEvent, ShotHand, SkillCategory, VfxKind};
use etgold_models::TagPose;

#[test]
fn weap_table_matches_reference() {
    assert_eq!(weap_file_path(3).as_deref(), Some("weapons/mp40.weap"));
    assert_eq!(weap_file_name(24), Some("m1_garand"));
    assert_eq!(weap_file_name(25), Some("m1_garand_s"));
    assert_eq!(weap_file_name(40), Some("m1_garand_s"));
    assert_eq!(weap_file_name(47), weap_file_name(30));
    assert_eq!(weap_file_name(53), Some("bazooka"));
    assert_eq!(weap_file_name(0), None);
    assert_eq!(weap_file_name(18), None);
    assert_eq!(weap_file_name(33), None);
    assert_eq!(weap_file_name(99), None);
}

#[test]
fn fallback_uses_weapon_table_models() {
    let mp40 = fallback_weapon_file(3);
    assert_eq!(
        mp40.first_person.model.as_deref(),
        Some("models/weapons2/mp40/v_mp40.md3")
    );
    assert_eq!(
        mp40.third_person.model.as_deref(),
        Some("models/weapons2/mp40/ss_mp40.md3")
    );
    assert_eq!(
        fallback_weapon_file(4).missile_model.as_deref(),
        Some("models/ammo/grenade1.md3")
    );
    assert_eq!(
        missile_model_fallback(43),
        Some("models/multiplayer/mortar/mortar_shell.md3")
    );
    assert_eq!(missile_model_fallback(3), None);
    assert_eq!(
        mp40.pickup_model.as_deref(),
        Some("models/weapons2/mp40/ss_mp40.md3")
    );
}

#[test]
fn bazooka_viewmodel_fallback_keeps_the_world_weapon() {
    let mut bazooka = WeaponAssets {
        file: fallback_weapon_file(WeaponId::Bazooka.as_i32()),
        ..Default::default()
    };
    let world = bazooka.file.third_person.clone();
    assert!(!bazooka.has_launcher_rig(|_| true));
    bazooka.file.hands_model = Some("hands.md3".into());
    assert!(!bazooka.has_launcher_rig(|path| path == "hands.md3"));
    assert!(bazooka.has_launcher_rig(|_| true));

    let mut stock = WeaponAssets {
        file: fallback_weapon_file(WeaponId::Panzerfaust.as_i32()),
        ..Default::default()
    };
    stock.file.hands_model = Some("pf_hands.md3".into());
    stock.file.offset = Some([1., 2., 3.]);
    bazooka.use_viewmodel(WeaponId::Panzerfaust, &stock);
    assert_eq!(bazooka.viewmodel_override, Some(WeaponId::Panzerfaust));
    assert_eq!(bazooka.file.first_person, stock.file.first_person);
    assert_eq!(bazooka.file.hands_model, stock.file.hands_model);
    assert_eq!(bazooka.file.offset, stock.file.offset);
    assert_eq!(bazooka.file.third_person, world);
}

#[test]
fn held_weapon_prefers_script_then_stock_then_matching_pickup() {
    let weapon = WeaponId::Sten;
    let stock = weapon.def().worldmodel_path;
    let custom = "models/custom/held_sten.md3";
    let pickup = "models/weapons2/sten/sten.md3";
    let view = "models/custom/view_sten.md3";
    let mut assets = WeaponAssets::default();
    assets.file.first_person.model = Some(view.into());
    assets.file.third_person.model = Some(custom.into());
    assets.file.pickup_model = Some(pickup.into());

    for (available, expected) in [
        (&[custom, stock, pickup][..], custom),
        (&[stock, pickup][..], stock),
        (&[pickup][..], pickup),
        // Keep the unresolved path for the existing error marker when no world mesh loads.
        (&[view][..], custom),
    ] {
        let mut resolved = assets.clone();
        resolved.resolve_held_model(weapon.as_i32(), |path| available.contains(&path));
        assert_eq!(resolved.third_person_model(), Some(expected));
        assert_eq!(resolved.file.first_person.model.as_deref(), Some(view));
        assert_eq!(resolved.file.pickup_model.as_deref(), Some(pickup));
    }
}

#[test]
fn covert_weapons_can_use_their_item_mesh_when_the_script_repeats_a_missing_path() {
    for (weapon, world) in [
        (WeaponId::Sten, "models/weapons2/sten/sten.md3"),
        (WeaponId::Luger, "models/weapons2/luger/luger.md3"),
        (
            WeaponId::SilencedLuger,
            "models/weapons2/silencer/pu_silencer.md3",
        ),
        (WeaponId::Fg42Scope, "models/weapons2/fg42/pu_fg42.md3"),
        (
            WeaponId::K43Scope,
            "models/multiplayer/mauser/mauser_pickup.md3",
        ),
    ] {
        let mut assets = WeaponAssets::default();
        assets.file.third_person.model = Some(weapon.def().worldmodel_path.to_owned());
        assets.file.pickup_model = assets.file.third_person.model.clone();
        assets.resolve_held_model(weapon.as_i32(), |path| path == world);
        assert_eq!(assets.third_person_model(), Some(world));
    }
}

#[test]
fn held_weapon_rules() {
    assert!(held_weapon_hidden(0, 0));
    assert!(!held_weapon_hidden(3, 0));
    assert!(held_weapon_hidden(3, EF_ZOOMING));
    assert!(held_weapon_hidden(3, EF_MG42_ACTIVE));
    assert!(held_weapon_hidden(3, EF_DEAD));
    assert!(held_weapon_hidden(3, EF_PRONE_MOVING));
    assert!(!held_weapon_hidden(30, EF_PRONE_MOVING));
    assert_eq!(held_weapon_sockets(3), (true, false));
    assert_eq!(held_weapon_sockets(34), (false, true));
    assert_eq!(held_weapon_sockets(35), (true, true));
}

#[test]
fn akimbo_hands_follow_fire_weapon_b() {
    use etgold_cgame::events::EntityEvent;
    let b = EntityEvent::FireWeaponB.as_raw();
    let a = EntityEvent::FireWeapon.as_raw();
    assert_eq!(akimbo_fire_from_event(b | 0x200), Some(true));
    assert_eq!(akimbo_fire_from_event(a), Some(false));
    assert_eq!(
        akimbo_fire_from_event(EntityEvent::FireWeaponLastShot.as_raw()),
        None
    );
    // Newest fire event of the playerstate ring wins.
    let mut ps = etgold_net::PlayerState {
        event_sequence: 6,
        ..Default::default()
    };
    ps.events = [b, EntityEvent::Jump.as_raw(), a, 0];
    assert_eq!(
        akimbo_fire_from_ps(&ps),
        Some(true),
        "slot 1 is newest: jump"
    );
    ps.events[0] = 0;
    assert_eq!(akimbo_fire_from_ps(&ps), Some(false));
    assert_eq!(
        EjectBrassFunc::parse(Some("machinegunejectbrass")),
        Some(EjectBrassFunc::MachineGun)
    );
    assert_eq!(
        EjectBrassFunc::parse(Some("PanzerFaustEjectBrass")),
        Some(EjectBrassFunc::PanzerFaust)
    );
    assert_eq!(EjectBrassFunc::parse(None), None);
    // Third person: `EV_FIRE_WEAPONB` flashes the left (`tag_weapon2`) pistol.
    let mut anchors = MuzzleAnchors::default();
    anchors.entities.insert(5, (Vec3::X, Vec3::X));
    anchors.entities_b.insert(5, (Vec3::Y, Vec3::X));
    assert_eq!(anchors.anchor(5), Some((Vec3::X, Vec3::X)));
    anchors.akimbo_fire.insert(5, true);
    assert_eq!(anchors.anchor(5), Some((Vec3::Y, Vec3::X)));
    // First person: `tag_flash` for `EV_FIRE_WEAPONB`, `tag_flash2` otherwise.
    anchors.first_person = Some((5, Vec3::Z, Vec3::X));
    anchors.first_person_b = Some((Vec3::NEG_Z, Vec3::X));
    assert_eq!(anchors.anchor(5), Some((Vec3::NEG_Z, Vec3::X)));
    anchors.akimbo_fire.insert(5, false);
    assert_eq!(anchors.anchor(5), Some((Vec3::Z, Vec3::X)));
}

#[test]
fn shooter_pairs_vfx_with_fire_sound() {
    let mut out = CGameOutput::new();
    let origin = glam::Vec3::new(1.0, 2.0, 3.0);
    out.audio.push(CGameAudioEvent::Spatial {
        sound_path: "sound/weapons/mp40/mp40_fire.wav".into(),
        origin,
        entity_num: Some(7),
        volume: 1.0,
        max_distance: 2048.0,
    });
    out.vfx.push(CGameVfxEvent {
        kind: VfxKind::MuzzleFlash,
        origin,
        direction_or_end: glam::Vec3::X,
        scale: 1.0,
        color: [1.0; 4],
        duration_ms: 60,
    });
    assert_eq!(muzzle_flash_shooter(&out, origin), Some(7));
    assert_eq!(muzzle_flash_shooter(&out, glam::Vec3::ZERO), None);
    assert!(frame_shooters(&out).contains(&7));
    let mut anchors = MuzzleAnchors::default();
    anchors.entities.insert(7, (Vec3::ONE, Vec3::X));
    anchors.first_person = Some((2, Vec3::Y, Vec3::Z));
    assert_eq!(anchors.anchor(7), Some((Vec3::ONE, Vec3::X)));
    assert_eq!(anchors.anchor(2), Some((Vec3::Y, Vec3::Z)));
    assert_eq!(anchors.anchor(3), None);
}

#[test]
fn sync_gpu_state_flushes_parts_but_preserves_cpu_caches() {
    let mut cache = WeaponAssetCache::default();
    cache.weapons.insert(3, Arc::new(WeaponAssets::default()));
    cache.models.insert("mp40.md3".to_owned(), None);
    cache.skins.insert("mp40.skin".to_owned(), None);
    cache.sync_gpu_state(100, 1, VisualPreset::EtGold);
    cache.parts.insert(
        ("mp40.md3".to_owned(), String::new(), String::new(), 0),
        None,
    );
    assert_eq!(cache.parts.len(), 1);

    // Same GPU state keeps cached parts intact.
    cache.sync_gpu_state(100, 1, VisualPreset::EtGold);
    assert_eq!(cache.parts.len(), 1);

    // Map change flushes GPU parts while retaining CPU definitions/models/skins.
    cache.sync_gpu_state(200, 1, VisualPreset::EtGold);
    assert!(cache.parts.is_empty());
    assert_eq!(cache.weapons.len(), 1);
    assert_eq!(cache.models.len(), 1);
    assert_eq!(cache.skins.len(), 1);

    // Texture epoch bump (`vid_restart`) and preset change both flush GPU parts.
    cache.parts.insert(
        ("mp40.md3".to_owned(), String::new(), String::new(), 0),
        None,
    );
    cache.sync_gpu_state(200, 2, VisualPreset::EtGold);
    assert!(cache.parts.is_empty());

    cache.parts.insert(
        ("mp40.md3".to_owned(), String::new(), String::new(), 0),
        None,
    );
    cache.sync_gpu_state(200, 2, VisualPreset::Classic);
    assert!(cache.parts.is_empty());
}

#[test]
fn third_person_mod_attachments_and_fallbacks_match_reference() {
    // `weapons/gpg40.weap` authentic projectile model path.
    assert_eq!(
        missile_model_fallback(37),
        Some("models/multiplayer/kar98/v_kar98_scope.md3")
    );
    assert_eq!(
        missile_model_fallback(38),
        Some("models/multiplayer/m1_garand/m1_garand_prj.md3")
    );

    // Rifle-grenade launchers + socketed grenades.
    assert_eq!(
        third_person_mod(37),
        Some(ThirdPersonMod::RifleGrenade {
            socketed_grenade: true,
            gpg40_scale_fixup: true,
        })
    );
    assert_eq!(
        third_person_mod(38),
        Some(ThirdPersonMod::RifleGrenade {
            socketed_grenade: true,
            gpg40_scale_fixup: false,
        })
    );

    // Scopable / scoped rifles (`WP_GARAND`, `WP_K43`, `WP_GARAND_SCOPE`, `WP_K43_SCOPE`).
    for w in [25, 31, 40, 41] {
        assert_eq!(third_person_mod(w), Some(ThirdPersonMod::RifleScope));
    }

    // MG42 / Browning bipod: frame 0 deployed (`WEAPON_TYPE_SET`), frame 1 stowed.
    assert_eq!(
        third_person_mod(30),
        Some(ThirdPersonMod::MgBipod { frame: 1 })
    );
    assert_eq!(
        third_person_mod(47),
        Some(ThirdPersonMod::MgBipod { frame: 0 })
    );
    assert_eq!(
        third_person_mod(49),
        Some(ThirdPersonMod::MgBipod { frame: 1 })
    );
    assert_eq!(
        third_person_mod(50),
        Some(ThirdPersonMod::MgBipod { frame: 0 })
    );

    // Ordinary SMG carries no 3P mod attachment.
    assert_eq!(third_person_mod(3), None);
}

#[test]
fn post_throw_hide_windows_and_landmine_transform_match_reference() {
    assert!(!post_throw_hidden(4, None, 1000));
    assert!(!post_throw_hidden(4, Some(1000), 1080));
    assert!(post_throw_hidden(4, Some(1000), 1081));
    assert!(post_throw_hidden(4, Some(1000), 1699));
    assert!(!post_throw_hidden(4, Some(1000), 1700));

    assert!(post_throw_hidden(27, Some(500), 561));
    assert!(!post_throw_hidden(27, Some(500), 560));
    assert!(post_throw_hidden(15, Some(500), 2399));
    assert!(!post_throw_hidden(15, Some(500), 2400));
    assert!(post_throw_hidden(22, Some(500), 701));
    assert!(!post_throw_hidden(22, Some(500), 700));
    assert!(!post_throw_hidden(3, Some(500), 600));

    // 3P `WP_LANDMINE` is rotated, shifted -4 along its rotated forward, and scaled 0.8x.
    assert_eq!(third_person_weapon_local_transform(3), Transform::IDENTITY);
    let mine_tf = third_person_weapon_local_transform(26);
    assert!((mine_tf.scale - Vec3::splat(0.8)).length() < 1e-5);
    assert!((mine_tf.translation.length() - 4.0).abs() < 1e-4);
    assert!(mine_tf.rotation.angle_between(Quat::IDENTITY) > 0.5);

    // `WP_GPG40` socketed grenade applies 0.6x scale and `[0.12, -0.15, 0.3]` ET shift.
    let prj_tf = gpg40_socketed_grenade_transform(&TagPose {
        origin: glam::Vec3::new(10.0, 0.0, 0.0),
        axis: glam::Mat3::IDENTITY,
    });
    assert!((prj_tf.scale - Vec3::splat(0.6)).length() < 1e-5);
    let expected_pos = et_to_bevy_pos(glam::Vec3::new(6.12, -0.15, 0.3));
    assert!((prj_tf.translation - expected_pos).length() < 1e-4);
}

#[test]
fn explicit_shot_records_drive_shooters_without_position_guesswork_and_exempt_flamethrower() {
    use etgold_cgame::CGameShotEvent;

    // `WP_FLAMETHROWER` never draws a muzzle flash MD3 model.
    assert!(!weapon_draws_muzzle_flash_model(WP_FLAMETHROWER));
    assert!(weapon_draws_muzzle_flash_model(3));

    // overlapping silent & loud shooters at one origin are both recognized via `shots`,
    // while `EF_ZOOMING` shots are suppressed.
    let origin = glam::Vec3::new(50.0, 60.0, 24.0);
    let mut out = CGameOutput::new();
    out.shots.push(CGameShotEvent {
        shooter_entity_num: 4,
        weapon: WeaponId::Pliers,
        hand: ShotHand::Main,
        e_flags: 0,
        origin,
        last_shot: false,
        mounted: false,
    });
    out.shots.push(CGameShotEvent {
        shooter_entity_num: 5,
        weapon: WeaponId::AkimboColt,
        hand: ShotHand::AkimboLeft,
        e_flags: 0,
        origin,
        last_shot: false,
        mounted: false,
    });
    out.shots.push(CGameShotEvent {
        shooter_entity_num: 6,
        weapon: WeaponId::Mp40,
        hand: ShotHand::Main,
        e_flags: EF_ZOOMING,
        origin,
        last_shot: false,
        mounted: false,
    });
    assert!(entity_fired_this_frame(&out, 4));
    assert!(entity_fired_this_frame(&out, 5));
    assert!(!entity_fired_this_frame(&out, 6));
    let shooters = frame_shooters(&out);
    assert!(shooters.contains(&4));
    assert!(shooters.contains(&5));
    assert!(!shooters.contains(&6));

    // Explicit hand selection (`anchor_for_hand`) resolves both hands independently.
    let anchors = MuzzleAnchors {
        first_person: Some((5, Vec3::X, Vec3::Z)),
        first_person_b: Some((Vec3::NEG_X, Vec3::Z)),
        ..MuzzleAnchors::default()
    };
    assert_eq!(anchors.anchor_for_hand(5, false), Some((Vec3::X, Vec3::Z)));
    assert_eq!(
        anchors.anchor_for_hand(5, true),
        Some((Vec3::NEG_X, Vec3::Z))
    );
}

#[test]
fn syringe_and_ammo_class_upgrade_shaders_follow_recovery_and_skills() {
    // syringe applies `modModels[1]` for 650 ms after revive, else `modModels[0]` at
    // First Aid Lv4; ammo pack applies `modModels[0]` at Signals Lv1.
    let mut syringe = WeaponFile::default();
    syringe.mod_models[0] = Some("models/multiplayer/syringe/adrenaline".to_owned());
    syringe.mod_models[1] = Some("models/multiplayer/syringe/recovery".to_owned());

    let mut skills = [0u8; 7];
    assert_eq!(
        syringe_custom_shader(&syringe, None, 1000, &skills, None),
        None
    );
    // Recovery window (0..650 ms) takes precedence over base and upgraded shaders.
    assert_eq!(
        syringe_custom_shader(&syringe, Some(1000), 1000, &skills, None),
        Some("models/multiplayer/syringe/recovery")
    );
    assert_eq!(
        syringe_custom_shader(&syringe, Some(1000), 1649, &skills, None),
        Some("models/multiplayer/syringe/recovery")
    );
    assert_eq!(
        syringe_custom_shader(&syringe, Some(1000), 1650, &skills, None),
        None
    );

    // First Aid Lv4 applies `modModels[0]` outside recovery, while recovery still overrides it.
    skills[SkillCategory::FirstAid as usize] = 4;
    assert_eq!(
        syringe_custom_shader(&syringe, Some(1000), 1200, &skills, None),
        Some("models/multiplayer/syringe/recovery")
    );
    assert_eq!(
        syringe_custom_shader(&syringe, Some(1000), 1650, &skills, None),
        Some("models/multiplayer/syringe/adrenaline")
    );

    // Signals Lv1 upgrades `WP_AMMO` to `modModels[0]`.
    let mut ammo = WeaponFile::default();
    ammo.mod_models[0] = Some("models/multiplayer/ammopack/ammopack_2".to_owned());
    assert_eq!(held_ammo_custom_shader(&ammo, &skills, None), None);
    skills[SkillCategory::Signals as usize] = 1;
    assert_eq!(
        held_ammo_custom_shader(&ammo, &skills, None),
        Some("models/multiplayer/ammopack/ammopack_2")
    );
    assert_eq!(
        third_person_weapon_custom_shader(
            WeaponId::AmmoPack.as_i32(),
            &ammo,
            None,
            2000,
            &skills,
            None
        ),
        Some("models/multiplayer/ammopack/ammopack_2")
    );

    // shared `select_team_skin` handles Axis, Allies, and fallback uniformly.
    assert_eq!(
        select_team_skin(1, Some("def"), Some("axis"), Some("allied")),
        Some("axis")
    );
    assert_eq!(
        select_team_skin(2, Some("def"), Some("axis"), Some("allied")),
        Some("allied")
    );
    assert_eq!(
        select_team_skin(2, Some("def"), Some("axis"), None),
        Some("def")
    );
    assert_eq!(
        select_team_skin(3, Some("def"), Some("axis"), Some("allied")),
        Some("def")
    );
}

/// Every entity that fired this frame.
fn frame_shooters(out: &CGameOutput) -> HashSet<i32> {
    let mut shooters = HashSet::new();
    let mut spatial_origins = HashMap::new();
    collect_frame_shooters_into(out, &mut shooters, &mut spatial_origins);
    shooters
}

#[test]
fn weapon_cache_retains_entries_across_rescoped_vfs_and_clears_on_layer_change() {
    use std::io::Write;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    let pid = std::process::id();
    let root = std::env::temp_dir().join(format!("etgold-weapon-cache-rescope-{pid}"));
    let _ = std::fs::remove_dir_all(&root);
    let etmain = root.join("etmain");
    std::fs::create_dir_all(&etmain).unwrap();

    let write_pk3 = |name: &str, entries: &[(&str, &[u8])]| {
        let file = std::fs::File::create(etmain.join(name)).unwrap();
        let mut writer = ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for &(entry, bytes) in entries {
            writer.start_file(entry, opts).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
    };
    write_pk3(
        "pak0.pk3",
        &[
            ("maps/oasis.bsp", b"oasis"),
            ("maps/goldrush.bsp", b"goldrush"),
        ],
    );
    write_pk3("custom_map.pk3", &[("maps/custom.bsp", b"custom")]);

    let base = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, "", "etmain")).unwrap();
    let mut oasis = base.rescoped();
    oasis.set_local_map_scope(Some("oasis"));
    let vfs_oasis = Arc::new(oasis);

    let mut goldrush = base.rescoped();
    goldrush.set_local_map_scope(Some("goldrush"));
    let vfs_goldrush = Arc::new(goldrush);

    let mut custom = base.rescoped();
    custom.set_local_map_scope(Some("custom"));
    let vfs_custom = Arc::new(custom);

    let mut cache = WeaponAssetCache::default();
    cache.sync_vfs(&vfs_oasis);
    let w1 = cache.weapon(&vfs_oasis, 3);
    assert_eq!(cache.weapons.len(), 1);

    // Rescoped VFS with identical active layers keeps cached weapons intact.
    cache.sync_vfs(&vfs_goldrush);
    assert_eq!(cache.weapons.len(), 1);
    let w2 = cache.weapon(&vfs_goldrush, 3);
    assert!(Arc::ptr_eq(&w1, &w2));

    // Activating custom_map.pk3 changes active layers and clears cached weapons.
    cache.sync_vfs(&vfs_custom);
    assert!(cache.weapons.is_empty());

    let _ = std::fs::remove_dir_all(&root);
}
