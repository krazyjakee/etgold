use super::*;

fn ent(pairs: &[(&str, &str)]) -> BspEntity {
    BspEntity {
        properties: pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
    }
}

#[test]
fn faceangles_and_setstate_and_remove_apply_at_spawn() {
    let entities = vec![
        ent(&[
            ("classname", "script_mover"),
            ("scriptname", "truck"),
            ("targetname", "truck"),
            ("origin", "1144 -1160 -416"),
        ]),
        ent(&[
            ("classname", "misc_gamemodel"),
            ("scriptname", "gold_full_0"),
            ("targetname", "gold_full_0"),
            ("origin", "1616 -1504 -416"),
        ]),
        ent(&[
            ("classname", "script_mover"),
            ("scriptname", "lms_only"),
            ("targetname", "lms_only"),
            ("origin", "0 0 0"),
        ]),
    ];
    let script = r#"
            truck
            {
                spawn
                {
                    faceangles 0 90 0 50
                }
            }
            gold_full_0
            {
                spawn
                {
                    wait 500
                    setstate gold_full_0 invisible
                }
            }
            lms_only
            {
                spawn
                {
                    remove
                }
            }
        "#;

    let state = evaluate_entities_initial_state(&entities, Some(script), None);
    let truck = state.entity(0).unwrap();
    assert!(truck.visible);
    assert_eq!(truck.origin, Vec3::new(1144.0, -1160.0, -416.0));
    assert_eq!(truck.angles, Vec3::new(0.0, 90.0, 0.0));

    let gold = state.entity(1).unwrap();
    assert!(!gold.visible);

    let lms = state.entity(2).unwrap();
    assert!(!lms.visible);
}

#[test]
fn followspline_and_attachtotag_chain_resolve_world_poses() {
    let entities = vec![
        ent(&[
            ("classname", "info_train_spline_main"),
            ("targetname", "spln1"),
            ("target", "spln2"),
            ("origin", "0 0 0"),
        ]),
        ent(&[
            ("classname", "info_train_spline_main"),
            ("targetname", "spln2"),
            ("target", "spln3"),
            ("origin", "0 100 0"),
        ]),
        ent(&[
            ("classname", "info_train_spline_main"),
            ("targetname", "spln3"),
            ("origin", "0 200 0"),
        ]),
        ent(&[
            ("classname", "script_mover"),
            ("scriptname", "tank"),
            ("targetname", "tank"),
            ("origin", "999 999 999"),
        ]),
        ent(&[
            ("classname", "misc_gamemodel"),
            ("scriptname", "tank_turret"),
            ("targetname", "tank_turret"),
            ("origin", "500 500 500"),
            ("angle", "180"),
        ]),
        ent(&[
            ("classname", "misc_gamemodel"),
            ("scriptname", "crate"),
            ("targetname", "crate"),
            ("origin", "500 500 500"),
        ]),
    ];
    let script = r#"
            tank
            {
                spawn
                {
                    wait 400
                    followspline 0 spln1 50000 length 32 wait
                }
            }
            tank_turret
            {
                spawn
                {
                    wait 500
                    attachtotag tank tag_turret
                }
            }
            crate
            {
                spawn
                {
                    wait 500
                    attachtotag tank tag_obj
                    faceangles 0 90 0 50
                }
            }
        "#;

    let state = evaluate_entities_initial_state(&entities, Some(script), None);
    let tank = state.entity(3).unwrap();
    assert!((tank.origin - Vec3::new(0.0, 100.0, 0.0)).length() < 1e-3);
    assert!((tank.angles.y - 90.0).abs() < 1e-2);

    // `attachtotag` clears `tank_turret`'s BSP `angle 180` so it faces with the tank (`90°`).
    let turret = state.entity(4).unwrap();
    assert!((turret.origin - Vec3::new(0.0, 100.0, 0.0)).length() < 1e-3);
    assert!((turret.angles.y - 90.0).abs() < 1e-2);

    // `crate` ran `faceangles 0 90 0 50` after `attachtotag`, rotating +90° from tank (`180°`).
    let crate_st = state.entity(5).unwrap();
    assert!((crate_st.origin - Vec3::new(0.0, 100.0, 0.0)).length() < 1e-3);
    assert!((crate_st.angles.y.abs() - 180.0).abs() < 1e-2);
}

#[test]
fn resetscript_prevents_subsequent_branch_like_battery_doors() {
    let entities = vec![
        ent(&[
            ("classname", "target_script_trigger"),
            ("scriptname", "door_trig"),
            ("targetname", "door_trig"),
        ]),
        ent(&[
            ("classname", "script_mover"),
            ("scriptname", "door"),
            ("targetname", "door"),
            ("origin", "0 0 0"),
        ]),
        ent(&[
            ("classname", "path_corner"),
            ("targetname", "pc_closed"),
            ("origin", "10 0 0"),
        ]),
        ent(&[
            ("classname", "path_corner"),
            ("targetname", "pc_open"),
            ("origin", "100 0 0"),
        ]),
    ];
    let script = r#"
            door_trig
            {
                spawn
                {
                    accum 5 set 1
                    wait 100
                    trigger door_trig main
                }
                trigger main
                {
                    trigger door_trig up
                    trigger door_trig down
                }
                trigger up
                {
                    accum 5 abort_if_not_equal 1
                    resetscript
                    trigger door close
                    accum 5 set 0
                }
                trigger down
                {
                    accum 5 abort_if_not_equal 0
                    resetscript
                    trigger door open
                    accum 5 set 1
                }
            }
            door
            {
                trigger close
                {
                    gotomarker pc_closed 100 wait
                }
                trigger open
                {
                    gotomarker pc_open 100 wait
                }
            }
        "#;

    let state = evaluate_entities_initial_state(&entities, Some(script), None);
    assert_eq!(state.entity(1).unwrap().origin, Vec3::new(10.0, 0.0, 0.0));
}

#[test]
fn bsp_spawnflags_hide_unbuilt_constructibles_and_brushmodels() {
    let entities = vec![
        ent(&[("classname", "func_constructible"), ("spawnflags", "4")]),
        ent(&[("classname", "func_constructible"), ("spawnflags", "5")]),
        ent(&[("classname", "func_brushmodel"), ("targetname", "stage1")]),
        ent(&[("classname", "script_mover"), ("spawnflags", "1")]),
        ent(&[("classname", "func_static"), ("spawnflags", "1")]),
    ];

    let state = evaluate_entities_initial_state(&entities, None, None);
    assert!(!state.entity(0).unwrap().visible);
    assert!(state.entity(1).unwrap().visible);
    assert!(!state.entity(2).unwrap().visible);
    assert!(!state.entity(3).unwrap().visible);
    assert!(!state.entity(4).unwrap().visible);
}

#[test]
fn infinite_loop_script_terminates_cleanly() {
    let entities = vec![ent(&[
        ("classname", "script_mover"),
        ("scriptname", "spinner"),
        ("targetname", "spinner"),
    ])];
    let script = r#"
            spinner
            {
                spawn
                {
                    trigger self loop
                }
                trigger loop
                {
                    faceangles 0 90 0 1
                    trigger self loop
                }
            }
        "#;
    let state = evaluate_entities_initial_state(&entities, Some(script), None);
    assert_eq!(state.entity(0).unwrap().angles, Vec3::new(0.0, 90.0, 0.0));
}

#[test]
fn setrotation_and_func_rotating_spin_like_battery_lighthouse_and_radar() {
    let entities = vec![
        ent(&[
            ("classname", "script_mover"),
            ("scriptname", "lighthouse_light"),
            ("targetname", "lighthouse_light"),
            ("model", "*63"),
            ("origin", "7424 -896 1563"),
        ]),
        ent(&[
            ("classname", "func_rotating"),
            ("scriptname", "radar_f_r"),
            ("model", "*49"),
            ("spawnflags", "1"),
            ("speed", "10"),
        ]),
        ent(&[
            ("classname", "func_rotating"),
            ("model", "*50"),
            ("spawnflags", "4"),
        ]),
        ent(&[
            ("classname", "script_mover"),
            ("scriptname", "fan"),
            ("model", "*59"),
        ]),
    ];
    let script = r#"
            lighthouse_light
            {
                spawn
                {
                    wait 100
                    setrotation 0 30 0
                }
            }
            fan
            {
                spawn
                {
                    setrotation 0 0 -600
                    wait 500
                    stoprotation
                }
            }
        "#;
    let state = evaluate_entities_initial_state(&entities, Some(script), None);
    let light = state.entity(0).unwrap();
    assert_eq!(light.angular_velocity, Vec3::new(0.0, 30.0, 0.0));
    assert!(light.has_angles);
    // `START_ON` `func_rotating` spins about yaw at its `speed`.
    assert_eq!(
        state.entity(1).unwrap().angular_velocity,
        Vec3::new(0.0, 10.0, 0.0)
    );
    // Not `START_ON`: stationary.
    assert_eq!(state.entity(2).unwrap().angular_velocity, Vec3::ZERO);
    // `stoprotation` freezes at the angle reached (-600 deg/s for 0.5 s = -300 = 60).
    let fan = state.entity(3).unwrap();
    assert_eq!(fan.angular_velocity, Vec3::ZERO);
    assert!((fan.angles.z - 60.0).abs() < 1e-3);
}
