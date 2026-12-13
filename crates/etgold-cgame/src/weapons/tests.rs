use super::viewmodel::clamp_viewmodel_dt;
use super::*;

#[test]
fn all_weapons_have_valid_definitions_and_roundtrip_ids() {
    for &id in WeaponId::ALL {
        assert_eq!(WeaponId::from_i32(id.as_i32()), Some(id));
        let def = id.def();
        assert_eq!(def.id, id);
        assert!(!def.name.is_empty());
    }
    assert!(WeaponId::Sten.def().can_overheat());
    assert!(WeaponId::MobileMg42.def().can_overheat());
    assert!(WeaponId::GarandScope.is_scoped());
    assert!(WeaponId::K43Scope.is_scoped());
    assert!(WeaponId::Fg42Scope.is_scoped());
    assert!(WeaponId::Binoculars.is_scoped());
    assert_eq!(WeaponId::Mp40.def().clip_size, 32);
    assert_eq!(WeaponId::Thompson.def().clip_size, 30);
}

#[test]
fn respawn_with_same_model_starts_a_fresh_run_cycle() {
    let mut ps = PlayerState {
        weapon: WeaponId::Sten.as_i32(),
        velocity: Vec3::X * 300.,
        ..Default::default()
    };
    let mut vm = ViewModelState::new(WeaponId::Sten, 90.);
    vm.update(&ps, 0.05, Vec2::ONE, 90.);
    vm.on_fire();
    ps.persistant[PERS_SPAWN_COUNT] += 1;
    vm.update(&ps, 0.01, Vec2::ZERO, 90.);
    let mut fresh = ViewModelState::new(WeaponId::Sten, 90.);
    fresh.update(&ps, 0.01, Vec2::ZERO, 90.);
    assert_eq!(vm, fresh);
}

#[test]
fn viewmodel_recoil_scoped_fov_and_unarmed_clearing_behave_accurately() {
    let ps = PlayerState {
        weapon: WeaponId::Sten.as_i32(),
        ..PlayerState::default()
    };
    let mut vm = ViewModelState::new(WeaponId::Sten, 90.0);

    for _ in 0..4 {
        vm.on_fire();
    }
    assert!(vm.recoil_angles.x < 0.0);
    assert_eq!(vm.anim_state, WeaponAnimState::Firing);

    // Spring settles back toward rest over time.
    for _ in 0..80 {
        vm.update(&ps, 0.05, Vec2::ZERO, 90.0);
    }
    assert!(vm.recoil_offset.length() < 0.05);
    assert!(vm.recoil_angles.length() < 0.05);
    assert_eq!(vm.anim_state, WeaponAnimState::Idle);

    // Switch to scoped Garand -> FOV narrows toward 16°.
    vm.on_weapon_switch(WeaponId::GarandScope);
    let scoped_ps = PlayerState {
        weapon: WeaponId::GarandScope.as_i32(),
        ..PlayerState::default()
    };
    for _ in 0..30 {
        vm.update(&scoped_ps, 0.05, Vec2::ZERO, 90.0);
    }
    assert!(vm.is_scoped);
    assert!((vm.current_fov_deg - 16.0).abs() < 0.5);

    // becoming unarmed clears `active_weapon` to `WeaponId::None` and zeroes motion,
    // then switching to a different weapon raises cleanly.
    let unarmed_ps = PlayerState {
        weapon: WeaponId::None.as_i32(),
        velocity: Vec3::new(250.0, 0.0, 0.0),
        ..PlayerState::default()
    };
    vm.update(&unarmed_ps, 0.016, Vec2::new(5.0, 5.0), 90.0);
    assert_eq!(vm.active_weapon, WeaponId::None);
    assert_eq!(vm.total_offset(), Vec3::ZERO);
    assert_eq!(vm.total_angles_deg(), Vec3::ZERO);
    assert!(!vm.is_scoped);

    let mp40_ps = PlayerState {
        weapon: WeaponId::Mp40.as_i32(),
        ..PlayerState::default()
    };
    vm.update(&mp40_ps, 0.016, Vec2::ZERO, 90.0);
    assert_eq!(vm.active_weapon, WeaponId::Mp40);
    assert_eq!(vm.anim_state, WeaponAnimState::Raising);
}

fn binoc_ctx(ps: &PlayerState, time: i32) -> WeaponSelectContext<'_> {
    WeaponSelectContext {
        ps,
        snap_ps: ps,
        time,
        silenced_side_arm: 0,
        zoomed_binoc: false,
        water_level: 0,
        pronedelay: 0,
        crouch_eye_in_water: false,
    }
}

#[test]
fn binocular_zoom_time_drives_altswitch_and_idle2_animations() {
    let mut ps = PlayerState {
        weapon: WeaponId::Binoculars.as_i32(),
        ..PlayerState::default()
    };
    ps.stats[STAT_HEALTH] = 100;
    let mut sel = WeaponSelection {
        weapon_select: WeaponId::Binoculars.as_i32(),
        ..WeaponSelection::default()
    };
    let mut console = Vec::new();

    // Raising binoculars: WEAP_ALTSWITCHTO for 500 ms, then `+zoom` + WEAP_IDLE2.
    sel.alt_weapon_with_feedback(&binoc_ctx(&ps, 1000), &mut console);
    assert_eq!(sel.binoc_zoom_time, 1000);
    sel.update(&binoc_ctx(&ps, 1200), &mut console);
    assert_eq!(sel.binoc_anim_override, Some(WEAP_ALTSWITCHTO));
    assert!(console.is_empty());

    sel.update(&binoc_ctx(&ps, 1501), &mut console);
    assert_eq!(console, vec!["+zoom".to_owned()]);
    assert_eq!(sel.binoc_zoom_time, 0);
    assert_eq!(sel.binoc_anim_override, Some(WEAP_IDLE2));

    // Unzooming binoculars: WEAP_IDLE2 for 200 ms, WEAP_ALTSWITCHFROM 200..700 ms, then None.
    console.clear();
    ps.e_flags |= EntityFlags::ZOOMING.bits() as i32;
    sel.alt_weapon_with_feedback(&binoc_ctx(&ps, 2000), &mut console);
    assert_eq!(console, vec!["-zoom".to_owned()]);
    assert_eq!(sel.binoc_zoom_time, -2000);

    sel.update(&binoc_ctx(&ps, 2100), &mut console);
    assert_eq!(sel.binoc_anim_override, Some(WEAP_IDLE2));

    sel.update(&binoc_ctx(&ps, 2350), &mut console);
    assert_eq!(sel.binoc_anim_override, Some(WEAP_ALTSWITCHFROM));

    sel.update(&binoc_ctx(&ps, 2701), &mut console);
    assert_eq!(sel.binoc_zoom_time, 0);
    assert_eq!(sel.binoc_anim_override, None);
}

#[test]
fn binocular_zoom_released_on_death_so_respawn_is_not_stuck_zoomed() {
    let mut ps = PlayerState {
        weapon: WeaponId::Binoculars.as_i32(),
        ..PlayerState::default()
    };
    ps.stats[STAT_HEALTH] = 100;
    let mut sel = WeaponSelection {
        weapon_select: WeaponId::Binoculars.as_i32(),
        ..WeaponSelection::default()
    };
    let mut console = Vec::new();

    // Raise binoculars: the alt-fire latches a key-less console `+zoom`.
    sel.alt_weapon_with_feedback(&binoc_ctx(&ps, 1000), &mut console);
    sel.update(&binoc_ctx(&ps, 1501), &mut console);
    assert_eq!(console, vec!["+zoom".to_owned()]);
    assert!(sel.binoc_zoom_latched);

    // Killed while looking through them: the latched `+zoom` is released exactly once.
    console.clear();
    ps.stats[STAT_HEALTH] = 0;
    ps.pm_type = PM_DEAD;
    sel.update(&binoc_ctx(&ps, 2000), &mut console);
    sel.update(&binoc_ctx(&ps, 2100), &mut console);
    assert_eq!(console, vec!["-zoom".to_owned()]);
    assert!(!sel.binoc_zoom_latched);

    // Dying mid-raise cancels the pending `+zoom` instead of firing it while dead.
    console.clear();
    ps.stats[STAT_HEALTH] = 100;
    ps.pm_type = 0;
    sel.alt_weapon_with_feedback(&binoc_ctx(&ps, 3000), &mut console);
    assert_eq!(sel.binoc_zoom_time, 3000);
    ps.stats[STAT_HEALTH] = -10;
    ps.pm_type = PM_DEAD;
    sel.update(&binoc_ctx(&ps, 3600), &mut console);
    assert!(console.is_empty());
    assert_eq!(sel.binoc_zoom_time, 0);
    assert!(!sel.binoc_zoom_latched);
}

#[test]
fn respawn_releases_latched_binocular_zoom_once() {
    let mut ps = PlayerState {
        weapon: WeaponId::Binoculars.as_i32(),
        ..PlayerState::default()
    };
    ps.stats[STAT_HEALTH] = 100;
    ps.persistant[PERS_SPAWN_COUNT] = 1;
    let mut sel = WeaponSelection::default();
    let mut console = Vec::new();

    // Let the first snapshot establish the spawn count before raising the binoculars.
    sel.update(&binoc_ctx(&ps, 1000), &mut console);
    sel.alt_weapon_with_feedback(&binoc_ctx(&ps, 1100), &mut console);
    sel.update(&binoc_ctx(&ps, 1601), &mut console);
    assert!(sel.binoc_zoom_latched);
    assert_eq!(console, vec!["+zoom".to_owned()]);
    console.clear();

    // The warmup-to-match transition can change the spawn count without a death snapshot.
    ps.weapon = WeaponId::Mp40.as_i32();
    ps.persistant[PERS_SPAWN_COUNT] = 2;
    sel.update(&binoc_ctx(&ps, 1700), &mut console);
    sel.update(&binoc_ctx(&ps, 1800), &mut console);
    assert_eq!(sel.weapon_select, ps.weapon);
    assert!(!sel.binoc_zoom_latched);
    assert_eq!(console, vec!["-zoom".to_owned()]);
}

#[test]
fn changing_weapon_from_binoculars_never_gets_stuck_in_binocs() {
    fn ctx<'a>(
        ps: &'a PlayerState,
        snap_ps: &'a PlayerState,
        time: i32,
    ) -> WeaponSelectContext<'a> {
        WeaponSelectContext {
            ps,
            snap_ps,
            time,
            silenced_side_arm: 0,
            zoomed_binoc: EntityFlags::from_bits_truncate(ps.e_flags as u32)
                .contains(EntityFlags::ZOOMING),
            water_level: 0,
            pronedelay: 0,
            crouch_eye_in_water: false,
        }
    }

    let mut ps = PlayerState {
        weapon: WeaponId::Binoculars.as_i32(),
        ..PlayerState::default()
    };
    ps.stats[STAT_HEALTH] = 100;
    let mp40 = WeaponId::Mp40.as_i32();
    let binocs = WeaponId::Binoculars.as_i32();
    ps.weapons[0] = (1 << mp40) | (1 << binocs);
    ps.ammoclip[mp40 as usize] = 32;
    ps.ammoclip[binocs as usize] = 1;

    // 1. Switching weapon mid-raise cancels the pending `+zoom` instead of ignoring the switch.
    let mut sel = WeaponSelection {
        weapon_select: binocs,
        ..WeaponSelection::default()
    };
    let mut console = Vec::new();
    sel.alt_weapon_with_feedback(&ctx(&ps, &ps, 1000), &mut console);
    assert_eq!(sel.binoc_zoom_time, 1000);
    sel.weapon_bank(&ctx(&ps, &ps, 1200), 3, &mut console);
    assert_eq!(sel.weapon_select, mp40);
    assert_eq!(sel.binoc_zoom_time, 0);
    sel.update(&ctx(&ps, &ps, 1600), &mut console);
    assert!(console.is_empty(), "canceled raise must never emit +zoom");
    assert!(!sel.binoc_zoom_latched);

    // 2. Switching weapon mid-lower cancels the cooldown and switches immediately.
    sel.weapon_select = binocs;
    sel.alt_weapon_with_feedback(&ctx(&ps, &ps, 2000), &mut console);
    sel.update(&ctx(&ps, &ps, 2501), &mut console);
    assert_eq!(console, vec!["+zoom".to_owned()]);
    console.clear();
    ps.e_flags |= EntityFlags::ZOOMING.bits() as i32;
    sel.alt_weapon_with_feedback(&ctx(&ps, &ps, 3000), &mut console);
    assert_eq!(console, vec!["-zoom".to_owned()]);
    assert_eq!(sel.binoc_zoom_time, -3000);
    console.clear();
    ps.e_flags &= !(EntityFlags::ZOOMING.bits() as i32);
    sel.weapon_bank(&ctx(&ps, &ps, 3200), 3, &mut console);
    assert_eq!(sel.weapon_select, mp40);
    assert_eq!(sel.binoc_zoom_time, 0);

    // 3. Switching away while predicted `EF_ZOOMING` is active (before `snap_ps` echoes it)
    // still releases `-zoom`.
    sel.weapon_select = binocs;
    sel.weapon_select_time = 0;
    let snap_unzoomed = ps.clone();
    ps.e_flags |= EntityFlags::ZOOMING.bits() as i32;
    sel.weapon_bank(&ctx(&ps, &snap_unzoomed, 4000), 3, &mut console);
    assert_eq!(sel.weapon_select, mp40);
    assert_eq!(console, vec!["-zoom".to_owned()]);

    // 4. Pressing alt-fire again while `binoc_zoom_latched` is set still releases `-zoom` even
    // when `EF_ZOOMING` is momentarily suppressed (e.g. prone-moving).
    console.clear();
    ps.weapon = binocs;
    ps.e_flags = EntityFlags::PRONE_MOVING.bits() as i32;
    sel.weapon_select = binocs;
    sel.binoc_zoom_latched = true;
    sel.alt_weapon_with_feedback(&ctx(&ps, &ps, 6000), &mut console);
    assert!(!sel.binoc_zoom_latched);
    assert_eq!(console, vec!["-zoom".to_owned()]);
}

#[test]
fn look_sway_takes_shortest_turn_across_yaw_seam() {
    assert!((shortest_angle_delta(0.0, -358.0) - 2.0).abs() < 1e-4);
    assert!((shortest_angle_delta(0.0, 358.0) + 2.0).abs() < 1e-4);
    assert!((shortest_angle_delta(0.0, 3.0) - 3.0).abs() < 1e-4);

    let ps = PlayerState {
        weapon: WeaponId::Mp40.as_i32(),
        ..PlayerState::default()
    };
    // Turning left 2 degrees from yaw 179 to -179 reports a raw delta of -358.
    let mut seam = ViewModelState::new(WeaponId::Mp40, 90.0);
    seam.update(&ps, 0.016, Vec2::new(0.0, -358.0), 90.0);
    let mut plain = ViewModelState::new(WeaponId::Mp40, 90.0);
    plain.update(&ps, 0.016, Vec2::new(0.0, 2.0), 90.0);
    assert!((seam.sway_angles - plain.sway_angles).length() < 1e-5);
    assert!(seam.sway_angles.y < 0.0, "sway follows the small left turn");
}

#[test]
fn weapon_asset_table_falls_back_to_stock_defaults_and_honors_weap_overrides() {
    let mut table = WeaponAssetTable::new();
    assert!(table.is_empty());

    // Stock fallbacks without any .weap loaded.
    assert_eq!(
        table.fire_sound_variant(WeaponId::Mp40, 0),
        Some("sound/weapons/mp40/mp40_fire.wav")
    );
    assert_eq!(
        table.reload_sound(WeaponId::Mp40),
        Some("sound/weapons/mp40/mp40_reload.wav")
    );
    assert_eq!(
        table.reload_fast_sound(WeaponId::Mp40),
        Some("sound/weapons/mp40/mp40_reload.wav")
    );
    assert_eq!(
        table.overheat_sound(WeaponId::Sten),
        Some("sound/weapons/sten/sten_heat.wav")
    );
    assert_eq!(table.overheat_sound(WeaponId::Mp40), None);
    assert_eq!(
        weap_file_path(WeaponId::Mp40).as_deref(),
        Some("weapons/mp40.weap")
    );
    assert_eq!(weap_file_path(WeaponId::None), None);

    // Mod .weap script overriding MP40 fire/reload fields (partial override keeps stock
    // fallback for omitted keys, and empty strings do not clobber defaults).
    let mod_mp40 = r#"weaponDef {
        client {
            standModel          "models/weapons2/mp40/mp40_stand.mdc"
            flashSound          "sound/custom/mp40_a.wav"
            flashSound          "sound/custom/mp40_b.wav"
            flashEchoSound      "sound/custom/mp40_far.wav"
            lastShotSound       "sound/custom/mp40_last.wav"
            reloadSound         ""
            reloadFastSound     "sound/custom/mp40_fast.wav"
            noAmmoSound         "sound/custom/dry.wav"
            weaponIcon          "icons/custom_mp40"
            weaponIconScale     1.5
            weaponSelectedIcon  "icons/custom_mp40_sel"
            weaponSimpleIcon    "simpleicons/custom_mp40"
            weaponSimpleIconScale 2 1
            weaponCardIcon      "gfx/limbo/custom_card"
            weaponCardScale     1 1
            weaponCardPointS    0 1
            weaponCardPointT    0.5 0.75
            impactSound {
                default 5 "sound/weapons/impact/stone"
            }
            firstPerson {
                model "models/weapons2/mp40/v_mp40.md3"
            }
        }
    }"#;
    table.load_weap_text(WeaponId::Mp40, mod_mp40).unwrap();
    assert_eq!(table.len(), 1);
    assert_eq!(
        table.fire_sound_variant(WeaponId::Mp40, 0),
        Some("sound/custom/mp40_a.wav")
    );
    assert_eq!(
        table.fire_sound_variant(WeaponId::Mp40, 1),
        Some("sound/custom/mp40_b.wav")
    );
    assert_eq!(
        table.fire_sound_variant(WeaponId::Mp40, 2),
        Some("sound/custom/mp40_a.wav")
    );
    let mp40 = table.get_override(WeaponId::Mp40).unwrap();
    assert_eq!(mp40.flash_echo_sounds, ["sound/custom/mp40_far.wav"]);
    assert_eq!(mp40.last_shot_sounds, ["sound/custom/mp40_last.wav"]);
    // Empty reloadSound "" falls back to stock MP40 reload sound.
    assert_eq!(
        table.reload_sound(WeaponId::Mp40),
        Some("sound/weapons/mp40/mp40_reload.wav")
    );
    assert_eq!(
        table.reload_fast_sound(WeaponId::Mp40),
        Some("sound/custom/mp40_fast.wav")
    );
    assert_eq!(
        table.no_ammo_sound(WeaponId::Mp40),
        Some("sound/custom/dry.wav")
    );

    // Overriding Sten overheat sound while keeping stock fire/reload sounds.
    let mod_sten = r#"weaponDef { client { overheatSound "sound/custom/sten_hiss.wav" } }"#;
    table.load_weap_text(WeaponId::Sten, mod_sten).unwrap();
    assert_eq!(
        table.overheat_sound(WeaponId::Sten),
        Some("sound/custom/sten_hiss.wav")
    );
    assert_eq!(
        table.fire_sound_variant(WeaponId::Sten, 0),
        Some("sound/weapons/sten/sten_fire.wav")
    );

    // Invalid script returns an error.
    assert!(WeaponAssetOverride::parse_weap_with_diagnostics("client { }").is_err());

    // ET:Legacy counted sound groups (`CG_RW_ParseWeaponSound`): `<n> "<prefix>"` registers
    // `<prefix>1.wav` .. `<prefix><n>.wav`, capped at `MAX_WEAPON_SOUNDS`.
    let legacy_knife = r#"weaponDef { client {
        flashSound 3 "sound/weapons/knife/knife_slash"
        lastShotSound 9 "sound/custom/last_"
        missileFallSound 3 "sound/weapons/artillery/artillery_fly_"
        reloadSound "sound/custom/reload.wav"
    } }"#;
    let (ov, _) = WeaponAssetOverride::parse_weap_with_diagnostics(legacy_knife).unwrap();
    assert_eq!(
        ov.fire_sounds,
        [
            "sound/weapons/knife/knife_slash1.wav",
            "sound/weapons/knife/knife_slash2.wav",
            "sound/weapons/knife/knife_slash3.wav",
        ]
    );
    assert_eq!(ov.last_shot_sounds.len(), MAX_WEAPON_SOUNDS);
    assert_eq!(ov.last_shot_sounds[4], "sound/custom/last_5.wav");
    assert_eq!(
        ov.missile_fall_sounds,
        [
            "sound/weapons/artillery/artillery_fly_1.wav",
            "sound/weapons/artillery/artillery_fly_2.wav",
            "sound/weapons/artillery/artillery_fly_3.wav",
        ]
    );
    table.set_override(WeaponId::Artillery, ov.clone());
    assert_eq!(
        table.missile_fall_sound_variant(WeaponId::Artillery, 1),
        Some("sound/weapons/artillery/artillery_fly_2.wav")
    );
    assert_eq!(
        table.missile_fall_sound_variant(WeaponId::Artillery, 2),
        Some("sound/weapons/artillery/artillery_fly_3.wav")
    );
    assert_eq!(ov.reload_sound.as_deref(), Some("sound/custom/reload.wav"));

    table.clear();
    assert!(table.is_empty());
    assert_eq!(
        table.fire_sound_variant(WeaponId::Mp40, 0),
        Some("sound/weapons/mp40/mp40_fire.wav")
    );
}

#[test]
fn viewmodel_springs_are_frame_rate_independent_across_60_240_360_fps() {
    let simulate_one_second = |fps: u32| -> ViewModelState {
        let ps = PlayerState {
            weapon: WeaponId::Mp40.as_i32(),
            velocity: Vec3::ZERO,
            ..PlayerState::default()
        };
        let mut vm = ViewModelState::new(WeaponId::Mp40, 90.0);
        vm.on_fire();
        // Seed non-zero bob, sway, and FOV delta to exercise every exponential damper + spring.
        vm.bob_offset = Vec3::new(0.4, -0.5, 0.3);
        vm.sway_angles = Vec3::new(2.5, -3.0, -1.8);
        vm.current_fov_deg = 70.0;
        let dt = 1.0 / (fps as f32);
        for _ in 0..fps {
            vm.update(&ps, dt, Vec2::ZERO, 90.0);
        }
        vm
    };

    // Check mid-flight (0.15 s) where recoil spring is actively oscillating, AND full 1.0 s.
    let simulate_duration = |fps: u32, duration_sec: f32| -> ViewModelState {
        let ps = PlayerState {
            weapon: WeaponId::Mp40.as_i32(),
            velocity: Vec3::new(280.0, 0.0, 0.0),
            ..PlayerState::default()
        };
        let mut vm = ViewModelState::new(WeaponId::Mp40, 90.0);
        vm.on_fire();
        vm.sway_angles = Vec3::new(2.5, -3.0, -1.8);
        vm.current_fov_deg = 70.0;
        let steps = (duration_sec * fps as f32).round() as u32;
        let dt = duration_sec / (steps as f32);
        for _ in 0..steps {
            vm.update(&ps, dt, Vec2::ZERO, 90.0);
        }
        vm
    };

    let mid_60 = simulate_duration(60, 0.15);
    let mid_240 = simulate_duration(240, 0.15);
    let mid_360 = simulate_duration(360, 0.15);
    assert!(mid_60.recoil_offset.length() > 0.1, "spring must be active");
    for other in [&mid_240, &mid_360] {
        assert!(
            (mid_60.recoil_offset - other.recoil_offset).length() < 1e-4,
            "mid-flight recoil_offset diverged: {:?} vs {:?}",
            mid_60.recoil_offset,
            other.recoil_offset
        );
        assert!(
            (mid_60.recoil_velocity - other.recoil_velocity).length() < 1e-3,
            "mid-flight recoil_velocity diverged: {:?} vs {:?}",
            mid_60.recoil_velocity,
            other.recoil_velocity
        );
        assert!(
            (mid_60.recoil_angles - other.recoil_angles).length() < 1e-4,
            "mid-flight recoil_angles diverged"
        );
        assert!(
            (mid_60.sway_angles - other.sway_angles).length() < 1e-4,
            "mid-flight sway_angles diverged"
        );
        assert!(
            (mid_60.bob_offset - other.bob_offset).length() < 1e-4,
            "mid-flight bob_offset diverged"
        );
        assert!(
            (mid_60.current_fov_deg - other.current_fov_deg).abs() < 1e-3,
            "mid-flight FOV diverged"
        );
    }

    let end_60 = simulate_one_second(60);
    let end_240 = simulate_one_second(240);
    let end_360 = simulate_one_second(360);
    for other in [&end_240, &end_360] {
        assert!((end_60.recoil_offset - other.recoil_offset).length() < 1e-4);
        assert!((end_60.recoil_angles - other.recoil_angles).length() < 1e-4);
        assert!((end_60.sway_angles - other.sway_angles).length() < 1e-4);
        assert!((end_60.bob_offset - other.bob_offset).length() < 1e-4);
        assert!((end_60.current_fov_deg - other.current_fov_deg).abs() < 1e-3);
    }

    // Non-finite, negative, and huge alt-tab dt spikes must never produce NaN or explode.
    let ps = PlayerState {
        weapon: WeaponId::Mp40.as_i32(),
        ..PlayerState::default()
    };
    let mut guarded = ViewModelState::new(WeaponId::Mp40, 90.0);
    guarded.on_fire();
    for bad_dt in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.0, 5.0] {
        guarded.update(&ps, bad_dt, Vec2::new(f32::NAN, f32::INFINITY), f32::NAN);
        assert!(guarded.recoil_offset.is_finite());
        assert!(guarded.recoil_velocity.is_finite());
        assert!(guarded.recoil_angles.is_finite());
        assert!(guarded.sway_angles.is_finite());
        assert!(guarded.bob_offset.is_finite());
        assert!(guarded.current_fov_deg.is_finite());
    }
    assert_eq!(clamp_viewmodel_dt(f32::NAN), 0.0);
    assert_eq!(clamp_viewmodel_dt(-0.5), 0.0);
    assert_eq!(clamp_viewmodel_dt(5.0), 0.1);
}

#[test]
fn weapon_asset_table_projects_surface_bounce_and_impact_sounds() {
    let script = r#"weaponDef {
        client {
            impactSoundRange  600
            impactSoundVolume 96
            missileBouncingSound {
                default "sound/custom/bounce_default.wav"
                gravel  2 "sound/custom/bounce_gravel_"
            }
            impactSound {
                default "sound/custom/impact_default.wav"
                far     "sound/custom/impact_far.wav"
                wood    "sound/custom/impact_wood.wav"
            }
        }
    }"#;
    let mut table = WeaponAssetTable::new();
    table
        .load_weap_text(WeaponId::GrenadeLauncher, script)
        .unwrap();
    assert_eq!(
        table.missile_bouncing_sound(WeaponId::GrenadeLauncher, SoundSurface::Gravel, 1),
        Some("sound/custom/bounce_gravel_2.wav")
    );
    // Unspecified surface falls back to `default`.
    assert_eq!(
        table.missile_bouncing_sound(WeaponId::GrenadeLauncher, SoundSurface::Metal, 0),
        Some("sound/custom/bounce_default.wav")
    );
    assert_eq!(
        table.impact_sound(WeaponId::GrenadeLauncher, SoundSurface::Wood, 0, true),
        Some("sound/custom/impact_wood.wav")
    );
    assert_eq!(
        table.impact_sound(WeaponId::GrenadeLauncher, SoundSurface::Glass, 0, true),
        Some("sound/custom/impact_default.wav")
    );
    assert_eq!(
        table.impact_sound(WeaponId::GrenadeLauncher, SoundSurface::Glass, 0, false),
        None
    );
    assert_eq!(
        table.impact_sound(WeaponId::GrenadeLauncher, SoundSurface::Far, 0, false),
        Some("sound/custom/impact_far.wav")
    );
    assert_eq!(
        table.impact_sound_range(WeaponId::GrenadeLauncher),
        Some(600)
    );
    assert_eq!(
        table.impact_sound_volume(WeaponId::GrenadeLauncher),
        Some(96)
    );
}
