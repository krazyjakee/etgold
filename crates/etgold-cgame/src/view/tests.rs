use super::*;

fn moving_ps(bob_cycle: i32) -> PlayerState {
    let mut ps = PlayerState {
        velocity: Vec3::new(300.0, 0.0, 0.0),
        bob_cycle,
        viewheight: 40,
        ..PlayerState::default()
    };
    ps.stats[STAT_HEALTH] = 100;
    ps
}

fn view_input<'a>(ps: &'a PlayerState, snap: &'a PlayerState, time: i32) -> ViewInput<'a> {
    ViewInput {
        ps,
        snap_ps: snap,
        time,
        sub_ms: 0.0,
        frametime_ms: 16,
        origin: ps.origin,
        weapon_select: ps.weapon,
        seat_hides_weapon: false,
        demo_playback: false,
        viewlock_target: None,
        viewangles_override: None,
    }
}

#[test]
fn hor_plus_widens_fov_for_widescreen() {
    let (x43, y43) = hor_plus_fov(90.0, 640.0, 480.0);
    assert!((x43 - 90.0).abs() < 1e-3);
    assert!((y43 - 73.74).abs() < 0.01);
    let (x169, y169) = hor_plus_fov(90.0, 1920.0, 1080.0);
    assert!((x169 - 106.26).abs() < 0.01, "16:9 fov_x = {x169}");
    assert!(
        (y169 - 73.74).abs() < 0.01,
        "vertical FOV is preserved: {y169}"
    );
    let (x219, y219) = hor_plus_fov(90.0, 2560.0, 1080.0);
    assert!((x219 - 121.28).abs() < 0.02, "21:9 fov_x = {x219}");
    assert!((y219 - 73.74).abs() < 0.01);
}

#[test]
fn cg_fov_is_clamped_and_reported_hor_plus() {
    let mut view = ViewState::default();
    view.settings.viewport_width = 1920.0;
    view.settings.viewport_height = 1080.0;
    view.settings.fov = 200.0;
    let ps = moving_ps(0);
    let out = view.calc_view(&view_input(&ps, &ps, 1000), None);
    let (expected, _) = hor_plus_fov(FOV_MAX, 1920.0, 1080.0);
    assert!((out.fov_x - expected).abs() < 1e-3);
    view.settings.fov = 90.0;
    let out = view.calc_view(&view_input(&ps, &ps, 2000), None);
    assert!((out.fov_x - 106.26).abs() < 0.01);
}

#[test]
fn cg_bobbing_zero_disables_view_bob() {
    let mut view = ViewState::default();
    view.settings.bobbing = 0.0;
    for cycle in [10, 40, 64, 90, 140] {
        let ps = moving_ps(cycle);
        let out = view.calc_view(&view_input(&ps, &ps, 1000 + cycle), None);
        assert_eq!(out.angles, ps.viewangles, "cycle {cycle}");
        assert!((out.origin.z - 40.0).abs() < 1e-5);
    }

    let mut view = ViewState::default();
    view.settings.bobbing = 1.0;
    let ps = moving_ps(64);
    let out = view.calc_view(&view_input(&ps, &ps, 1000), None);
    // bobfracsin = |sin(64/127 * PI)| ~ 1: pitch += 300 * 0.002, height += 300 * 0.005.
    assert!(out.angles.x > 0.5, "bob pitch {}", out.angles.x);
    assert!(out.origin.z > 41.0, "bob height {}", out.origin.z);
}

#[test]
fn damage_kick_tilts_and_recovers() {
    let mut view = ViewState::default();
    let mut ps = moving_ps(0);
    ps.velocity = Vec3::ZERO;
    view.check_damage(&ps, Vec3::ZERO, 1000);
    assert_eq!(view.damage_time, 0, "first state only primes the tracker");

    // Hit from straight ahead (attacker direction yaw 0 -> damage dir points back at us).
    ps.damage_event = 1;
    ps.damage_count = 30;
    ps.damage_yaw = 0;
    ps.damage_pitch = 0;
    view.check_damage(&ps, Vec3::ZERO, 1000);
    assert_eq!(view.damage_time, 1000);
    let peak = view.damage_kick(1000 + DAMAGE_DEFLECT_TIME);
    assert!(peak.0.abs() >= 5.0 - 1e-3, "pitch kick {peak:?}");

    let out = view.calc_view(&view_input(&ps, &ps, 1000 + DAMAGE_DEFLECT_TIME), None);
    assert!((out.angles.x - peak.0).abs() < 1e-3);
    let half = view.damage_kick(1000 + DAMAGE_DEFLECT_TIME + DAMAGE_RETURN_TIME / 2);
    assert!(half.0.abs() < peak.0.abs());
    let done = view.damage_kick(1000 + DAMAGE_DEFLECT_TIME + DAMAGE_RETURN_TIME);
    assert_eq!(done, (0.0, 0.0));

    // Centered damage (falling): pure negative pitch.
    view.damage_feedback(255, 255, 50, 100, Vec3::ZERO, 2000);
    assert_eq!(view.v_dmg_roll, 0.0);
    assert!(view.v_dmg_pitch < 0.0);
}

#[test]
fn ev_shake_scales_with_distance_and_decays() {
    let mut view = ViewState::default();
    view.on_shake_event(Vec3::ZERO, Vec3::new(1000.0, 0.0, 0.0), 500, 0);
    assert_eq!(view.shake_offset(10), Vec3::ZERO, "outside radius");

    view.on_shake_event(Vec3::ZERO, Vec3::new(100.0, 0.0, 0.0), 500, 0);
    // p = 0.8 -> 640 ms of shake, amplitude 6 * p * remaining fraction.
    assert_eq!(view.shake_time, 640);
    let bound = |t: i32| 6.0 * 0.8 * (640 - t) as f32 / 640.0 * 3f32.sqrt() + 1e-4;
    let early = view.shake_offset(10).length();
    let late = view.shake_offset(600).length();
    assert!(early > 0.0 && early <= bound(10));
    assert!(late <= bound(600), "amplitude decays linearly: {late}");
    assert_eq!(view.shake_offset(641), Vec3::ZERO);
}

#[test]
fn third_person_and_death_camera() {
    let mut view = ViewState::default();
    view.settings.third_person = 1;
    let ps = moving_ps(0);
    let out = view.calc_view(&view_input(&ps, &ps, 1000), None);
    assert!(out.third_person);
    assert!(
        (out.origin.x + 80.0).abs() < 1e-3,
        "camera backs away: {:?}",
        out.origin
    );

    let mut view = ViewState::default();
    let mut dead = moving_ps(0);
    dead.stats[STAT_HEALTH] = 0;
    dead.stats[STAT_DEAD_YAW] = 16384; // 90 degrees
    let out = view.calc_view(&view_input(&dead, &dead, 1000), None);
    assert!(out.third_person, "death cam");
    assert!((out.angles.y - 90.0).abs() < 1e-3);
}

#[test]
fn binoculars_zoom_only_while_zooming() {
    let mut view = ViewState::default();
    let mut ps = moving_ps(0);
    ps.weapon = WeaponId::Binoculars.as_i32();
    let out = view.calc_view(&view_input(&ps, &ps, 1000), None);
    assert!(!out.binoculars);
    assert!((out.fov_x - 90.0).abs() < 1e-3, "unzoomed without +zoom");

    ps.e_flags |= EntityFlags::ZOOMING.bits() as i32;
    view.calc_view(&view_input(&ps, &ps, 2000), None);
    let out = view.calc_view(&view_input(&ps, &ps, 2000 + ZOOM_TIME as i32 + 1), None);
    assert!(out.binoculars);
    let (expected, _) = hor_plus_fov(20.0, 640.0, 480.0);
    assert!((out.fov_x - expected).abs() < 1e-3);
}

#[test]
fn mounted_seat_suspends_personal_scope_and_binoculars() {
    let mut view = ViewState::default();
    let mut ps = moving_ps(0);
    ps.weapon = WeaponId::K43Scope.as_i32();
    assert!(view.calc_view(&view_input(&ps, &ps, 1000), None).scoped);
    for flags in [0, EntityFlags::ZOOMING.bits() as i32] {
        ps.e_flags = flags;
        let mut input = view_input(&ps, &ps, 1500);
        input.seat_hides_weapon = true;
        let out = view.calc_view(&input, None);
        assert!(!out.scoped && !out.binoculars);
        assert_eq!(out.zoom_sensitivity, 1.0);
    }
    ps.e_flags = 0;
    assert!(view.calc_view(&view_input(&ps, &ps, 2000), None).scoped);
}

#[test]
fn scope_zoom_steps_within_reference_limits() {
    let mut view = ViewState::default();
    let mut ps = moving_ps(0);
    ps.weapon = WeaponId::K43Scope.as_i32();
    view.calc_view(&view_input(&ps, &ps, 1000), None);
    assert!(view.zoomed);
    assert_eq!(view.zoom_val, 20.0, "cg_zoomDefaultSniper");

    view.zoom_in(ps.weapon);
    assert_eq!(view.zoom_val, 18.0, "zoomin narrows by cg_zoomStepSniper");
    for _ in 0..20 {
        view.zoom_in(ps.weapon);
    }
    assert_eq!(view.zoom_val, 4.0, "clamped to zoomIn");
    for _ in 0..20 {
        view.zoom_out(ps.weapon);
    }
    assert_eq!(view.zoom_val, 32.0, "clamped to zoomOut");
    let out = view.calc_view(&view_input(&ps, &ps, 1100), None);
    assert!((out.fov_x - 32.0).abs() < 1e-3);

    // FG42 scope (SMG type) has no adjustable zoom.
    let mut fg = ViewState::default();
    ps.weapon = WeaponId::Fg42Scope.as_i32();
    fg.calc_view(&view_input(&ps, &ps, 1000), None);
    let before = fg.zoom_val;
    fg.zoom_in(ps.weapon);
    assert_eq!(fg.zoom_val, before);
}

#[test]
fn scoped_sensitivity_follows_scaler() {
    let mut view = ViewState::default();
    view.settings.scoped_sensitivity_scaler = 0.5;
    let mut ps = moving_ps(0);
    let out = view.calc_view(&view_input(&ps, &ps, 1000), None);
    assert_eq!(out.zoom_sensitivity, 1.0);
    ps.weapon = WeaponId::GarandScope.as_i32();
    let out = view.calc_view(&view_input(&ps, &ps, 1100), None);
    assert!((out.zoom_sensitivity - 0.5 * 20.0 / 90.0).abs() < 1e-6);
}

#[test]
fn weapzoom_lerps_to_cg_weapzoom_fov_and_scales_sensitivity() {
    // ET:Legacy `+weapzoom` (`cg_view.c`): 90 -> 75 over 100 ms and back.
    let mut view = ViewState::default();
    let mut ps = moving_ps(0);
    ps.weapon = WeaponId::Mp40.as_i32();
    view.calc_view(&view_input(&ps, &ps, 900), None);
    view.weapzoom_command("+weapzoom", &ps);
    assert!(view.weapzoom.active);
    let start = view.calc_view(&view_input(&ps, &ps, 1000), None);
    assert!((start.fov_x - 90.0).abs() < 1e-3, "{}", start.fov_x);
    let half = view.calc_view(&view_input(&ps, &ps, 1050), None);
    assert!((half.fov_x - 82.5).abs() < 1e-3, "{}", half.fov_x);
    let full = view.calc_view(&view_input(&ps, &ps, 1100), None);
    assert!((full.fov_x - 75.0).abs() < 1e-3, "{}", full.fov_x);
    let expect = (37.5_f32).to_radians().tan() / 45.0_f32.to_radians().tan();
    assert!((full.zoom_sensitivity - expect).abs() < 1e-4);
    view.weapzoom_command("-weapzoom", &ps);
    view.calc_view(&view_input(&ps, &ps, 1200), None);
    let back = view.calc_view(&view_input(&ps, &ps, 1300), None);
    assert!((back.fov_x - 90.0).abs() < 1e-3, "{}", back.fov_x);
    assert_eq!(back.zoom_sensitivity, 1.0);
    // `CG_WeapzoomAllowed_f`: not on a set MG.
    ps.weapon = WeaponId::MobileMg42Set.as_i32();
    view.weapzoom_command("toggleweapzoom", &ps);
    assert!(!view.weapzoom.active);
}

#[test]
fn mounted_mg_uses_fixed_fov() {
    let mut view = ViewState::default();
    let mut ps = moving_ps(0);
    ps.weapon = WeaponId::MobileMg42Set.as_i32();
    let out = view.calc_view(&view_input(&ps, &ps, 1000), None);
    assert!((out.fov_x - MOUNTED_MG_FOV).abs() < 1e-3);
    ps.weapon = WeaponId::Mp40.as_i32();
    ps.persistant[PERS_HWEAPON_USE] = 1;
    let out = view.calc_view(&view_input(&ps, &ps, 1100), None);
    assert!((out.fov_x - MOUNTED_MG_FOV).abs() < 1e-3);
}

fn still_ps() -> PlayerState {
    let mut ps = moving_ps(0);
    ps.velocity = Vec3::ZERO;
    ps
}

#[test]
fn lean_rolls_the_view_and_moves_the_eye_along_the_rolled_right_vector() {
    let mut view = ViewState::default();
    let mut ps = still_ps();
    ps.leanf = 28.0; // `LEAN_MAX`, already traced and clamped by `PM_UpdateLean`
    let out = view.calc_view(&view_input(&ps, &ps, 1000), None);
    assert!((out.angles.z - 14.0).abs() < 1e-4, "roll {:?}", out.angles);
    let roll = 14.0_f32.to_radians();
    let offset = out.origin - Vec3::new(0.0, 0.0, 40.0);
    // Facing +X the right vector is -Y; rolling it drops the eye by `28 * sin(14)` = 6.8.
    let expected = Vec3::new(0.0, -28.0 * roll.cos(), -28.0 * roll.sin());
    assert!(
        (offset - expected).length() < 1e-3,
        "{offset:?} vs {expected:?}"
    );

    ps.leanf = -28.0;
    let out = view.calc_view(&view_input(&ps, &ps, 1000), None);
    assert!((out.angles.z + 14.0).abs() < 1e-4);
    let offset = out.origin - Vec3::new(0.0, 0.0, 40.0);
    let expected = Vec3::new(0.0, 28.0 * roll.cos(), -28.0 * roll.sin());
    assert!((offset - expected).length() < 1e-3, "{offset:?}");
}

#[test]
fn stair_steps_and_landings_are_smoothed() {
    let ps = still_ps();
    let eye_z = |view: &mut ViewState, time| {
        view.calc_view(&view_input(&ps, &ps, time), None).origin.z - 40.0
    };

    let mut view = ViewState::default();
    view.on_step(16.0, 1000, 0.0, false);
    assert!((eye_z(&mut view, 1000) + 16.0).abs() < 1e-4);
    assert!((eye_z(&mut view, 1100) + 8.0).abs() < 1e-4);
    assert!(eye_z(&mut view, 1200).abs() < 1e-4);

    // A step before the previous one completed keeps its remainder, capped at 32.
    view.on_step(16.0, 2000, 0.0, false);
    view.on_step(16.0, 2100, 0.0, false);
    assert!((eye_z(&mut view, 2100) + 24.0).abs() < 1e-4);
    view.on_step(16.0, 2100, 0.0, false);
    assert!((eye_z(&mut view, 2100) + MAX_STEP_CHANGE).abs() < 1e-4);

    // Interpolated playerstates (following, demos, `cg_nopredict`) are not smoothed.
    let mut view = ViewState::default();
    view.on_step(16.0, 1000, 0.0, true);
    assert!(eye_z(&mut view, 1000).abs() < 1e-4);

    // Landing: dip over `LAND_DEFLECT_TIME`, return over `LAND_RETURN_TIME`.
    let mut view = ViewState::default();
    view.on_land(-16.0, 1000, 0.0);
    assert!((eye_z(&mut view, 1075) + 8.0).abs() < 1e-4);
    assert!((eye_z(&mut view, 1150) + 16.0).abs() < 1e-4);
    assert!((eye_z(&mut view, 1300) + 8.0).abs() < 1e-4);
    assert!(eye_z(&mut view, 1450).abs() < 1e-4);
}

#[test]
fn exact_step_smoothing_reports_absorbed_and_tracks_sub_ms() {
    let mut view = ViewState::default();

    // Exact fractional uphill step (e.g. 2.2 units where `EV_STEP_4` would over-subtract 4).
    let absorbed = view.on_step(2.2, 1000, 0.5, false);
    assert!((absorbed - 2.2).abs() < 1e-4);
    assert!((view.step_and_land_offset_sub(1000, 0.5) + 2.2).abs() < 1e-4);
    assert!((view.step_and_land_offset_sub(1100, 0.5) + 1.1).abs() < 1e-4);
    assert!(view.step_and_land_offset_sub(1200, 0.5).abs() < 1e-4);

    // Rapid stairs saturating `MAX_STEP_CHANGE` return only the absorbed portion.
    let mut view = ViewState::default();
    assert!((view.on_step(16.0, 2000, 0.0, false) - 16.0).abs() < 1e-4);
    // 50 ms later, 12.0 remains -> adding 16.0 reaches 28.0 (full 16.0 absorbed).
    assert!((view.on_step(16.0, 2050, 0.0, false) - 16.0).abs() < 1e-4);
    // 50 ms later, 21.0 remains -> adding 16.0 caps at 32.0 (only 11.0 absorbed).
    assert!((view.on_step(16.0, 2100, 0.0, false) - 11.0).abs() < 1e-4);
    assert!((view.step_and_land_offset_sub(2100, 0.0) + MAX_STEP_CHANGE).abs() < 1e-4);

    // Sub-ms evaluation glides smoothly inside a single 8 ms tick.
    let mut view = ViewState::default();
    view.on_step(16.0, 3000, 0.0, false);
    let at_0 = view.step_and_land_offset_sub(3000, 0.0);
    let at_4 = view.step_and_land_offset_sub(3000, 4.0);
    let at_8 = view.step_and_land_offset_sub(3008, 0.0);
    assert!((at_0 + 16.0).abs() < 1e-4);
    assert!((at_4 - (at_0 + at_8) * 0.5).abs() < 1e-4);

    // Backward clock jump clears cleanly without inverting or overshooting the offset.
    assert_eq!(view.step_and_land_offset_sub(2990, 0.0), 0.0);
    view.on_land(-16.0, 4000, 0.0);
    assert_eq!(view.step_and_land_offset_sub(3990, 0.0), 0.0);
}

#[test]
fn crouch_and_prone_viewheight_changes_are_smoothed() {
    let mut ps = still_ps();
    let mut view = ViewState::default();

    // Prime on first state: standing at 40 without smoothing.
    view.check_viewheight_sub(&ps, 1000, 0.0, false);
    assert!((view.calc_view(&view_input(&ps, &ps, 1000), None).origin.z - 40.0).abs() < 1e-4);

    // Stand (40) -> crouch (16) smooths linearly over `DUCK_TIME` (100 ms).
    ps.viewheight = 16;
    view.check_viewheight_sub(&ps, 1000, 0.0, false);
    assert!((view.calc_view(&view_input(&ps, &ps, 1000), None).origin.z - 40.0).abs() < 1e-4);
    assert!((view.calc_view(&view_input(&ps, &ps, 1050), None).origin.z - 28.0).abs() < 1e-4);
    assert!((view.calc_view(&view_input(&ps, &ps, 1100), None).origin.z - 16.0).abs() < 1e-4);

    // Crouch (16) -> prone (-8) smooths over `PRONE_TIME` (500 ms).
    ps.viewheight = -8;
    ps.e_flags |= EntityFlags::PRONE.bits() as i32;
    view.check_viewheight_sub(&ps, 2000, 0.0, false);
    assert!((view.calc_view(&view_input(&ps, &ps, 2000), None).origin.z - 16.0).abs() < 1e-4);
    assert!((view.calc_view(&view_input(&ps, &ps, 2250), None).origin.z - 4.0).abs() < 1e-4);
    assert!((view.calc_view(&view_input(&ps, &ps, 2500), None).origin.z + 8.0).abs() < 1e-4);

    // Prone (-8) -> stand (40) clears `EF_PRONE` and rises over `DUCK_TIME` (100 ms).
    ps.viewheight = 40;
    ps.e_flags &= !(EntityFlags::PRONE.bits() as i32);
    view.check_viewheight_sub(&ps, 3000, 0.0, false);
    assert!((view.calc_view(&view_input(&ps, &ps, 3000), None).origin.z + 8.0).abs() < 1e-4);
    assert!((view.calc_view(&view_input(&ps, &ps, 3050), None).origin.z - 16.0).abs() < 1e-4);
    assert!((view.calc_view(&view_input(&ps, &ps, 3100), None).origin.z - 40.0).abs() < 1e-4);

    // Mid-transition reversal (stand -> crouch, then stand at 50 ms) has no pop: starts from 28.
    ps.viewheight = 16;
    view.check_viewheight_sub(&ps, 4000, 0.0, false);
    assert!((view.calc_view(&view_input(&ps, &ps, 4050), None).origin.z - 28.0).abs() < 1e-4);
    ps.viewheight = 40;
    view.check_viewheight_sub(&ps, 4050, 0.0, false);
    assert!((view.calc_view(&view_input(&ps, &ps, 4050), None).origin.z - 28.0).abs() < 1e-4);
    assert!((view.calc_view(&view_input(&ps, &ps, 4100), None).origin.z - 34.0).abs() < 1e-4);
    assert!((view.calc_view(&view_input(&ps, &ps, 4150), None).origin.z - 40.0).abs() < 1e-4);

    // Teleport, follow switch, and respawn snap immediately without smoothing.
    ps.viewheight = 16;
    view.check_viewheight_sub(&ps, 5000, 0.0, true);
    assert!((view.calc_view(&view_input(&ps, &ps, 5000), None).origin.z - 16.0).abs() < 1e-4);

    ps.client_num = 3;
    ps.viewheight = 40;
    view.check_viewheight_sub(&ps, 5100, 0.0, false);
    assert!((view.calc_view(&view_input(&ps, &ps, 5100), None).origin.z - 40.0).abs() < 1e-4);

    ps.persistant[PERS_SPAWN_COUNT] += 1;
    ps.viewheight = -8;
    ps.e_flags |= EntityFlags::PRONE.bits() as i32;
    view.check_viewheight_sub(&ps, 5200, 0.0, false);
    assert!((view.calc_view(&view_input(&ps, &ps, 5200), None).origin.z + 8.0).abs() < 1e-4);

    // Backward clock jump clears cleanly without overshooting.
    view.on_viewheight_change(40, 16, false, 6000);
    assert_eq!(view.duck_offset_sub(false, 5950, 0.0), 0.0);
    assert_eq!(view.duck_offset_sub(false, 5950, 4.0), 0.0);
}

#[test]
fn camera_traces_and_underwater_check_see_solid_entities() {
    use etgold_physics::{CONTENTS_SOLID, ClipMap, DynamicEntityCollider};

    let cm = ClipMap::empty();
    let mut view = ViewState::default();
    view.settings.third_person = 1;
    let ps = still_ps();
    // A closed door (any solid entity) between the eye and the third-person camera.
    let door = [DynamicEntityCollider::TempBox {
        entity_num: 90,
        origin: Vec3::new(-40.0, 0.0, 48.0),
        mins: Vec3::splat(-8.0),
        maxs: Vec3::splat(8.0),
        contents: CONTENTS_SOLID,
    }];
    let world = CompositeWorld {
        clipmap: &cm,
        entities: &door,
    };
    let out = view.calc_view(&view_input(&ps, &ps, 1000), Some(&world));
    assert!(
        out.origin.x > -32.0,
        "camera stops at the door: {:?}",
        out.origin
    );
    let static_only = CompositeWorld {
        clipmap: &cm,
        entities: &[],
    };
    let out = view.calc_view(&view_input(&ps, &ps, 1000), Some(&static_only));
    assert!((out.origin.x + 80.0).abs() < 1e-3, "{:?}", out.origin);

    // Moving water brush around the eye: underwater FOV wave.
    let mut view = ViewState::default();
    let water = [DynamicEntityCollider::TempBox {
        entity_num: 91,
        origin: Vec3::new(0.0, 0.0, 40.0),
        mins: Vec3::splat(-64.0),
        maxs: Vec3::splat(64.0),
        contents: CONTENTS_WATER,
    }];
    let world = CompositeWorld {
        clipmap: &cm,
        entities: &water,
    };
    let input = view_input(&ps, &ps, 1000);
    assert!(view.calc_view(&input, Some(&world)).underwater);
    assert!(!view.calc_view(&input, Some(&static_only)).underwater);
}

#[test]
fn medic_viewlock_positions_camera_behind_body_without_180_flip() {
    let mut view = ViewState::default();
    let mut dead = still_ps();
    dead.origin = Vec3::new(0.0, 0.0, 24.0);
    dead.viewheight = -16;
    dead.viewangles = Vec3::ZERO; // Died facing +X (East).
    dead.stats[STAT_HEALTH] = -10;
    dead.stats[STAT_DEAD_YAW] = 0; // 0 degrees (+X).
    dead.viewlocked = VIEWLOCK_MEDIC;
    dead.viewlocked_ent_num = 2;

    // A medic approaches from behind the player's death direction (-X), passing straight through
    // the 80-unit third-person range and stopping at the 40-unit revive standoff.
    for (step, medic_x) in [-200.0_f32, -100.0, -80.0, -60.0, -40.0, -16.0]
        .into_iter()
        .enumerate()
    {
        let mut input = view_input(&dead, &dead, 1000 + step as i32 * 50);
        input.viewlock_target = Some(Vec3::new(medic_x, 0.0, 24.0));
        let out = view.calc_view(&input, None);
        assert!(out.third_person);
        assert!(
            out.origin.x > 0.0,
            "camera must back away on +X opposite medic at x={medic_x}, got {:?}",
            out.origin
        );
        assert!(
            (out.angles.y.abs() - 180.0).abs() < 1.0,
            "camera must keep facing -X (180°) as medic approaches x={medic_x}, got {}",
            out.angles.y
        );
    }

    // Stepping directly over the downed body (`horiz < MEDIC_LOCK_MIN_HORIZ`) holds the prior
    // locked yaw instead of flipping 180° across the center.
    for (step, medic_x) in [-2.0_f32, 0.0, 2.0].into_iter().enumerate() {
        let mut input = view_input(&dead, &dead, 1500 + step as i32 * 50);
        input.viewlock_target = Some(Vec3::new(medic_x, 0.0, 24.0));
        let out = view.calc_view(&input, None);
        assert!(
            (out.angles.y.abs() - 180.0).abs() < 1.0,
            "overhead medic at x={medic_x} must not flip yaw, got {}",
            out.angles.y
        );
    }

    // If `viewlocked == VIEWLOCK_MEDIC` arrives without a resolved target entity, fall back to
    // `STAT_DEAD_YAW` rather than stale `ps.viewangles`.
    dead.stats[STAT_DEAD_YAW] = 16384; // 90 degrees (+Y).
    let out = view.calc_view(&view_input(&dead, &dead, 2000), None);
    assert!(
        (out.angles.y - 90.0).abs() < 1e-3,
        "missing medic target must use STAT_DEAD_YAW, got {}",
        out.angles.y
    );
}

#[test]
fn viewangles_override_matches_mutated_player_state() {
    let mut view_a = ViewState::default();
    let mut view_b = ViewState::default();
    let ps = still_ps();
    let live = Vec3::new(-12.5, 137.25, 0.0);

    let mut mutated = ps.clone();
    mutated.viewangles = live;
    let expected = view_a.calc_view(&view_input(&mutated, &mutated, 1000), None);

    let mut override_input = view_input(&ps, &ps, 1000);
    override_input.viewangles_override = Some(live);
    let actual = view_b.calc_view(&override_input, None);
    assert_eq!(actual, expected);
}
