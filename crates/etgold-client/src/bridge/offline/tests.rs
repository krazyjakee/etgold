use std::collections::HashMap;

use etgold_bsp::{
    BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspHeader, BspLeaf, BspModel, BspNode,
    BspPlane, BspShader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
};
use etgold_physics::{CONTENTS_SOLID, ENTITYNUM_NONE, bg_add_predictable_event};

use super::*;
use crate::cmd::{CmdSystems, EtCmdPlugin};
use crate::input::{
    ConsoleCommandEvent, InputKey, InputSettings, KeyBindTable, bind_press_commands,
    bind_release_commands,
};
use crate::ui::ConsoleState;

fn eye_transform(ps: &PmovePlayerState, view_z: f32) -> Transform {
    eye_transform_interpolated(
        ps.origin,
        ps.view_height as f32,
        ps.leanf,
        ps.view_angles,
        view_z,
    )
}

const MAP: &str = "offline_test";

/// A synthetic BSP of axis-aligned solid boxes and one `info_player_deathmatch`.
fn synthetic_bsp(boxes: &[(glam::Vec3, glam::Vec3)], spawn: &str) -> BspMap {
    let mut planes = vec![BspPlane {
        normal: glam::Vec3::X,
        dist: 0.0,
    }];
    let mut brush_sides = Vec::new();
    let mut brushes = Vec::new();
    for &(mins, maxs) in boxes {
        let first_side = brush_sides.len() as i32;
        for (normal, dist) in [
            (glam::Vec3::X, maxs.x),
            (-glam::Vec3::X, -mins.x),
            (glam::Vec3::Y, maxs.y),
            (-glam::Vec3::Y, -mins.y),
            (glam::Vec3::Z, maxs.z),
            (-glam::Vec3::Z, -mins.z),
        ] {
            brush_sides.push(BspBrushSide {
                plane_num: planes.len() as i32,
                shader_num: 0,
            });
            planes.push(BspPlane { normal, dist });
        }
        brushes.push(BspBrush {
            first_side,
            num_sides: 6,
            shader_num: 0,
        });
    }
    let num_brushes = brushes.len() as i32;
    let leaf = |cluster: i32, mins: [i32; 3], maxs: [i32; 3]| BspLeaf {
        cluster,
        area: 0,
        mins,
        maxs,
        first_leaf_face: 0,
        num_leaf_faces: 0,
        first_leaf_brush: 0,
        num_leaf_brushes: num_brushes,
    };
    let mut worldspawn = HashMap::new();
    worldspawn.insert("classname".to_owned(), "worldspawn".to_owned());
    let mut spawn_ent = HashMap::new();
    spawn_ent.insert("classname".to_owned(), "info_player_deathmatch".to_owned());
    spawn_ent.insert("origin".to_owned(), spawn.to_owned());
    spawn_ent.insert("angle".to_owned(), "0".to_owned());
    BspMap {
        header: BspHeader {
            magic: BSP_MAGIC,
            version: BSP_VERSION,
            lumps: [LumpDirEntry {
                offset: 0,
                length: 0,
            }; LUMP_COUNT],
        },
        entities: vec![
            BspEntity {
                properties: worldspawn,
            },
            BspEntity {
                properties: spawn_ent,
            },
        ],
        shaders: vec![BspShader {
            name: "textures/common/stone".to_owned(),
            surface_flags: 0,
            content_flags: CONTENTS_SOLID as i32,
        }],
        planes,
        nodes: vec![BspNode {
            plane: 0,
            children: [-1, -2],
            mins: [-4096, -4096, -4096],
            maxs: [4096, 4096, 4096],
        }],
        leaves: vec![
            leaf(0, [0, -4096, -4096], [4096, 4096, 4096]),
            leaf(1, [-4096, -4096, -4096], [0, 4096, 4096]),
        ],
        leaf_faces: Vec::new(),
        leaf_brushes: (0..num_brushes).collect(),
        models: vec![BspModel {
            mins: glam::Vec3::splat(-4096.0),
            maxs: glam::Vec3::splat(4096.0),
            first_face: 0,
            num_faces: 0,
            first_brush: 0,
            num_brushes,
        }],
        brushes,
        brush_sides,
        draw_verts: Vec::new(),
        draw_indexes: Vec::new(),
        fogs: Vec::new(),
        faces: Vec::new(),
        lightmaps: Vec::new(),
        light_grid: LightGrid::empty(),
        vis_data: BspVisData::default(),
    }
}

/// Floor top at `z = 0` and a wall whose near face is at `x = 128`.
fn floor_and_wall() -> BspMap {
    synthetic_bsp(
        &[
            (
                glam::Vec3::new(-1024.0, -1024.0, -64.0),
                glam::Vec3::new(1024.0, 1024.0, 0.0),
            ),
            (
                glam::Vec3::new(128.0, -1024.0, 0.0),
                glam::Vec3::new(192.0, 1024.0, 256.0),
            ),
        ],
        "0 0 64",
    )
}

#[derive(Resource, Default)]
struct TestClock(u64);

/// The input plugin's `build_usercmd_system` on a fixed 8 msec (125 fps) clock.
fn test_usercmd_system(
    mut clock: ResMut<TestClock>,
    settings: Res<InputSettings>,
    mut state: ResMut<InputState>,
) {
    clock.0 += 8;
    state.advance_frame_time(clock.0);
    let msec = state.frame_msec;
    state.last_user_cmd = state.create_cmd(&settings, msec);
    state.buttons.clear_was_pressed();
}

/// Sound files the offline player made.
#[derive(Resource, Default)]
struct HeardSounds(Vec<String>);

fn hear_sounds_system(mut heard: ResMut<HeardSounds>, mut sounds: MessageReader<PlaySoundEvent>) {
    for sound in sounds.read() {
        if let PlaySoundEvent::Entity { path, .. } = sound {
            heard.0.push(path.clone());
        }
    }
}

fn offline_app(bsp: BspMap, cheats: bool) -> (App, Entity) {
    let bsp = Arc::new(bsp);
    let clip = Arc::new(ClipMap::from_bsp(&bsp));
    let mut app = App::new();
    app.add_plugins(EtCmdPlugin)
        .init_resource::<CvarStore>()
        .init_resource::<KeyBindTable>()
        .init_resource::<InputState>()
        .init_resource::<InputSettings>()
        .init_resource::<ConsoleState>()
        .init_resource::<ClientGameSession>()
        .init_resource::<LiveFrame>()
        .init_resource::<OfflinePlayer>()
        .init_resource::<TestClock>()
        .insert_resource(LoadedMapAssets {
            map_name: Some(MAP.to_owned()),
            bsp: Some(bsp),
            ..LoadedMapAssets::default()
        })
        .insert_resource(MapCollision { clip: Some(clip) })
        .add_message::<PlaySoundEvent>()
        .init_resource::<HeardSounds>()
        .add_systems(Update, test_usercmd_system.after(CmdSystems::Execute))
        .add_systems(PostUpdate, offline_pmove_system)
        .add_systems(Last, hear_sounds_system);
    app.world_mut()
        .resource_mut::<InputState>()
        .capture_gameplay_input = true;
    app.world_mut()
        .resource_mut::<OfflinePlayer>()
        .start(MAP, cheats, None);
    let cam = app
        .world_mut()
        .spawn((
            Camera3d::default(),
            Transform::default(),
            FreeCamController::default(),
        ))
        .id();
    (app, cam)
}

fn ps(app: &App) -> PmovePlayerState {
    app.world()
        .resource::<OfflinePlayer>()
        .player_state()
        .expect("offline player spawned")
        .clone()
}

fn run(app: &mut App, frames: usize) {
    for _ in 0..frames {
        app.update();
    }
}

/// Presses / releases `key` through the real bind table and command buffer.
fn key(app: &mut App, code: KeyCode, name: &str, pressed: bool) {
    let binding = app
        .world()
        .resource::<KeyBindTable>()
        .get(InputKey::Key(code))
        .expect("key is bound")
        .to_owned();
    let lines = if pressed {
        bind_press_commands(&binding, name)
    } else {
        bind_release_commands(&binding, name)
    };
    for line in lines {
        app.world_mut().write_message(ConsoleCommandEvent(line));
    }
}

#[test]
fn offline_player_falls_under_gravity_and_lands_on_the_floor() {
    let (mut app, cam) = offline_app(floor_and_wall(), false);
    app.update();
    let spawned = ps(&app);
    assert!((spawned.origin.z - (64.0 + SPAWN_LIFT)).abs() < 1e-3);
    assert!(app.world().resource::<OfflinePlayer>().drives_camera());

    run(&mut app, 10);
    let falling = ps(&app);
    assert!(falling.origin.z < spawned.origin.z, "{:?}", falling.origin);
    assert!(falling.velocity.z < 0.0);
    assert_eq!(falling.ground_entity_num, ENTITYNUM_NONE);

    run(&mut app, 200);
    let landed = ps(&app);
    assert!(
        (landed.origin.z - 24.125).abs() < 0.5,
        "player must rest on the floor brush: {:?}",
        landed.origin
    );
    assert_ne!(landed.ground_entity_num, ENTITYNUM_NONE);
    // #295: the landing goes through the cgame's `EV_FALL_*` handler.
    let heard = &app.world().resource::<HeardSounds>().0;
    assert!(
        heard.iter().any(|p| p.ends_with("_jump.wav")),
        "landing sound: {heard:?}"
    );

    // The camera sits at the player's eye.
    let tf = *app.world().get::<Transform>(cam).unwrap();
    let eye = landed.origin + glam::Vec3::new(0.0, 0.0, landed.view_height as f32);
    assert!(tf.translation.distance(et_to_bevy_pos(eye)) < 1e-3);
}

#[test]
fn user_binds_walk_the_player_into_clipmap_walls() {
    let (mut app, _) = offline_app(floor_and_wall(), false);
    // A non-default bind, like a player's rebound movement key.
    app.world_mut()
        .write_message(ConsoleCommandEvent("bind i +forward".to_owned()));
    run(&mut app, 120);
    let standing = ps(&app);
    assert!(standing.origin.x.abs() < 1e-3);

    key(&mut app, KeyCode::KeyI, "i", true);
    run(&mut app, 60);
    let walking = ps(&app);
    assert!(
        walking.origin.x > 50.0,
        "+forward must walk: {:?}",
        walking.origin
    );
    // #295: Explore Map footsteps (`EV_FOOTSTEP` on `CHAN_BODY`).
    let heard = &app.world().resource::<HeardSounds>().0;
    assert!(
        heard
            .iter()
            .any(|p| p.starts_with("sound/player/footsteps/") && !p.ends_with("_jump.wav")),
        "footsteps: {heard:?}"
    );

    run(&mut app, 200);
    let blocked = ps(&app);
    let wall_contact = 128.0 - STAND_MAXS.x;
    assert!(
        blocked.origin.x <= wall_contact + 0.5 && blocked.origin.x > wall_contact - 2.0,
        "the wall brush must stop the player: {:?}",
        blocked.origin
    );

    key(&mut app, KeyCode::KeyI, "i", false);
    run(&mut app, 60);
    assert!(ps(&app).velocity.length() < 1.0);
}

#[test]
fn sensitivity_and_m_yaw_cvars_scale_offline_view() {
    let yaw_turn = |sensitivity: &str, m_yaw: &str| {
        let (mut app, _) = offline_app(floor_and_wall(), false);
        let mut reg = CvarRegistry::new();
        let _ = reg.register("sensitivity", sensitivity, CvarFlags::ARCHIVE);
        let _ = reg.register("m_yaw", m_yaw, CvarFlags::ARCHIVE);
        let _ = reg.register("cl_mouseAccel", "0", CvarFlags::ARCHIVE);
        app.world_mut()
            .resource_mut::<InputSettings>()
            .sync_from_cvars(&reg);
        run(&mut app, 2);
        let before = ps(&app).view_angles.y;
        app.world_mut().resource_mut::<InputState>().pending_mouse = Vec2::new(-100.0, 0.0);
        app.update();
        wrap180(ps(&app).view_angles.y - before)
    };
    let base = yaw_turn("1", "0.022");
    assert!((base - 2.2).abs() < 0.02, "{base}");
    assert!((yaw_turn("3", "0.022") - base * 3.0).abs() < 0.05);
    assert!((yaw_turn("1", "0.044") - base * 2.0).abs() < 0.05);
}

#[test]
fn noclip_needs_devmap_and_flies_without_gravity() {
    let (mut app, _) = offline_app(floor_and_wall(), false);
    app.update();
    assert_eq!(
        app.world_mut()
            .resource_mut::<OfflinePlayer>()
            .toggle_noclip(),
        Err(CHEATS_DISABLED)
    );

    let (mut app, _) = offline_app(floor_and_wall(), true);
    app.update();
    let start = ps(&app).origin;
    assert_eq!(
        app.world_mut()
            .resource_mut::<OfflinePlayer>()
            .toggle_noclip(),
        Ok(true)
    );
    run(&mut app, 60);
    let floating = ps(&app);
    assert_eq!(floating.pm_type, PmType::Noclip);
    assert!((floating.origin.z - start.z).abs() < 1e-3, "{floating:?}");
    assert_eq!(
        app.world_mut()
            .resource_mut::<OfflinePlayer>()
            .toggle_noclip(),
        Ok(false)
    );
    run(&mut app, 120);
    assert!(ps(&app).origin.z < start.z - 20.0);
}

#[test]
fn waits_for_the_requested_map_and_yields_when_going_live() {
    let (mut app, _) = offline_app(floor_and_wall(), false);
    // The resident map at command time never counts as the requested load.
    let resident = app.world().resource::<LoadedMapAssets>().bsp.clone();
    app.world_mut()
        .resource_mut::<OfflinePlayer>()
        .start(MAP, false, resident);
    run(&mut app, 3);
    assert!(
        app.world()
            .resource::<OfflinePlayer>()
            .player_state()
            .is_none()
    );
    assert!(!app.world().resource::<OfflinePlayer>().drives_camera());

    let reloaded = Arc::new(floor_and_wall());
    let clip = Arc::new(ClipMap::from_bsp(&reloaded));
    app.world_mut().resource_mut::<LoadedMapAssets>().bsp = Some(reloaded);
    app.world_mut().resource_mut::<MapCollision>().clip = Some(clip);
    app.update();
    assert!(app.world().resource::<OfflinePlayer>().drives_camera());

    app.world_mut()
        .resource_mut::<ClientGameSession>()
        .link
        .phase = LinkPhase::Handshake;
    app.update();
    let offline = app.world().resource::<OfflinePlayer>();
    assert!(!offline.is_active());
    assert!(!offline.drives_camera());
}

/// [`floor_and_wall`] with the wall moved into inline model `*1`, owned by a `classname`
/// entity (a door, or a trigger).
fn floor_and_brush_entity(classname: &str) -> BspMap {
    let mut bsp = floor_and_wall();
    bsp.models[0].num_brushes = 1;
    bsp.models.push(BspModel {
        mins: glam::Vec3::new(128.0, -1024.0, 0.0),
        maxs: glam::Vec3::new(192.0, 1024.0, 256.0),
        first_face: 0,
        num_faces: 0,
        first_brush: 1,
        num_brushes: 1,
    });
    bsp.leaf_brushes = vec![0];
    for leaf in &mut bsp.leaves {
        leaf.num_leaf_brushes = 1;
    }
    let mut door = HashMap::new();
    door.insert("classname".to_owned(), classname.to_owned());
    door.insert("model".to_owned(), "*1".to_owned());
    bsp.entities
        .push(etgold_bsp::BspEntity { properties: door });
    bsp
}

/// Walks `+forward` for a while and returns how far the player got.
fn walk_forward(bsp: BspMap) -> f32 {
    let (mut app, _) = offline_app(bsp, false);
    app.world_mut()
        .write_message(ConsoleCommandEvent("bind i +forward".to_owned()));
    run(&mut app, 120);
    key(&mut app, KeyCode::KeyI, "i", true);
    run(&mut app, 260);
    ps(&app).origin.x
}

/// #263: inline brush entities (doors, walls, bridges) block the offline player; triggers
/// do not.
#[test]
fn inline_brush_entities_block_the_offline_player() {
    let door = floor_and_brush_entity("func_door");
    let clip = ClipMap::from_bsp(&door);
    assert_eq!(offline_brush_colliders(&door, &clip, None).len(), 1);
    let wall_contact = 128.0 - STAND_MAXS.x;
    let x = walk_forward(door);
    assert!(
        x <= wall_contact + 0.5 && x > wall_contact - 2.0,
        "the door must stop the player: {x}"
    );

    let trigger = floor_and_brush_entity("trigger_multiple");
    let clip = ClipMap::from_bsp(&trigger);
    assert!(offline_brush_colliders(&trigger, &clip, None).is_empty());
    assert!(walk_forward(trigger) > 192.0, "triggers are not solid");
}

/// #263: the offline eye leans like `CG_OffsetFirstPersonView` and smooths stair steps.
#[test]
fn offline_eye_leans_and_smooths_steps() {
    let mut ps = PmovePlayerState {
        origin: glam::Vec3::new(0.0, 0.0, 24.0),
        view_height: 40,
        ..PmovePlayerState::default()
    };
    let upright = eye_transform(&ps, 0.0);
    ps.leanf = 20.0;
    let leaning = eye_transform(&ps, 0.0);
    let eye = bevy_to_et_pos(leaning.translation);
    // Rolled right vector at yaw 0 is -Y (and slightly down): the eye moves right.
    assert!(eye.y < -19.0 && eye.z < 64.0, "{eye:?}");
    assert!(leaning.rotation.angle_between(upright.rotation) > 0.1);

    let mut view = ViewState::default();
    let prev_z = ps.origin.z;
    ps.origin.z += 16.0;
    bg_add_predictable_event(&mut ps, etgold_physics::EV_STEP_16, 0);
    let absorbed = smooth_view_height(&mut view, ps.view_height, prev_z, &ps, 0, 1000);
    assert!((absorbed - 16.0).abs() < 1e-3, "{absorbed}");
    let lifted_prev_z = prev_z + absorbed;
    // At `alpha = 0` (start of the 8 ms tick), lifted `prev_z + step_offset` stays at `prev_z`
    // (zero downward plunge) and glides smoothly across intermediate sub-tick render frames.
    let eye_0 = lifted_prev_z + view.step_and_land_offset_sub(1000, 0.0);
    let eye_4 = lifted_prev_z + view.step_and_land_offset_sub(1000, 4.0);
    assert!((eye_0 - prev_z).abs() < 1e-3, "{eye_0} vs {prev_z}");
    assert!((eye_4 - (prev_z + 0.32)).abs() < 1e-3, "{eye_4}");
    assert_eq!(view.step_and_land_offset_sub(1500, 0.0), 0.0);

    // Uphill `EV_STEP_4` seam with exact `2.2` unit rise smooths `2.2` (not `4.0`).
    let uphill_prev_z = ps.origin.z;
    ps.origin.z += 2.2;
    let seq = ps.event_sequence;
    bg_add_predictable_event(&mut ps, etgold_physics::EV_STEP_4, 0);
    let uphill_absorbed =
        smooth_view_height(&mut view, ps.view_height, uphill_prev_z, &ps, seq, 1600);
    assert!((uphill_absorbed - 2.2).abs() < 1e-3, "{uphill_absorbed}");
    assert!(
        ((uphill_prev_z + uphill_absorbed) + view.step_and_land_offset_sub(1600, 0.0)
            - uphill_prev_z)
            .abs()
            < 1e-3
    );

    // Crouch (`DUCK_TIME` = 100 ms) and prone (`PRONE_TIME` = 500 ms) smooth viewheight.
    ps.view_height = 16;
    let _ = smooth_view_height(&mut view, 40, ps.origin.z, &ps, ps.event_sequence, 2000);
    assert!((view.duck_offset_sub(false, 2000, 0.0) - 24.0).abs() < 1e-3);
    assert!((view.duck_offset_sub(false, 2048, 2.0) - 12.0).abs() < 1e-3);
    assert_eq!(view.duck_offset_sub(false, 2100, 0.0), 0.0);

    ps.view_height = -8;
    ps.eflags.insert(etgold_physics::EntityFlags::PRONE);
    let _ = smooth_view_height(&mut view, 16, ps.origin.z, &ps, ps.event_sequence, 3000);
    assert!((view.duck_offset_sub(true, 3000, 0.0) - 24.0).abs() < 1e-3);
    assert!((view.duck_offset_sub(true, 3250, 0.0) - 12.0).abs() < 1e-3);
    assert_eq!(view.duck_offset_sub(true, 3500, 0.0), 0.0);
}

/// #263: `cg_activateLean` and the local game's fixed physics reach offline `Pmove`.
#[test]
fn offline_pmove_config_reads_lean_and_fixed_physics() {
    let mut reg = CvarRegistry::new();
    let _ = reg.register("cg_activateLean", "1", CvarFlags::ARCHIVE);
    let _ = reg.register("g_fixedphysics", "1", CvarFlags::empty());
    let _ = reg.register("g_fixedphysicsfps", "333", CvarFlags::empty());
    let _ = reg.register("g_jumpDelay", "0", CvarFlags::empty());
    let config = offline_pmove_config(Some(&reg));
    assert!(config.activate_lean);
    assert!(config.fixed_physics);
    assert_eq!(config.fixed_physics_fps, 333);
    assert_eq!(config.jump_delay_ms, 0);
    let _ = reg.set("g_fixedphysics", "0");
    assert!(!offline_pmove_config(Some(&reg)).fixed_physics);
    let defaults = offline_pmove_config(None);
    assert!(!defaults.activate_lean && !defaults.fixed_physics);
    assert!(defaults.etjump_surface_jump_delay);
    assert_eq!(defaults.fixed_physics_fps, 125);
    assert_eq!(defaults.jump_delay_ms, PM_JUMP_DELAY);

    let mut bsp = floor_and_wall();
    assert!(!bsp_worldspawn_no_jump_delay(&bsp));
    let mut ws = HashMap::new();
    ws.insert("classname".to_owned(), "worldspawn".to_owned());
    ws.insert("noJumpDelay".to_owned(), "1".to_owned());
    bsp.entities.insert(0, BspEntity { properties: ws });
    assert!(bsp_worldspawn_no_jump_delay(&bsp));
}

#[test]
fn spawn_prefers_player_spawns_with_select_spawn_point_lift() {
    let bsp = floor_and_wall();
    let (origin, angles) = find_offline_spawn(&bsp).unwrap();
    assert_eq!(origin, glam::Vec3::new(0.0, 0.0, 64.0 + SPAWN_LIFT));
    assert_eq!(angles, glam::Vec3::ZERO);

    let t = Transform::from_translation(et_to_bevy_pos(glam::Vec3::new(10.0, 20.0, 70.0)))
        .with_rotation(et_angles_to_bevy_quat(glam::Vec3::new(15.0, 90.0, 0.0)));
    let (o, a) = player_from_camera(&t, 40);
    assert!(
        (o - glam::Vec3::new(10.0, 20.0, 30.0)).length() < 1e-3,
        "{o:?}"
    );
    assert!(
        (a.x - 15.0).abs() < 1e-2 && (a.y - 90.0).abs() < 1e-2,
        "{a:?}"
    );
}
