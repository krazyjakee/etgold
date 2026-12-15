//! `bg_pmove.c` parity tests: predictable event ring, footsteps / bob cycle,
//! crash-land, water events, prone body-part traces, `PM_CorrectAllSolid`, and the `PM_Weapon`
//! state machine (fire, reload, switch, overheat, grenade cooking, mounted MG42).

use etgold_bsp::{
    BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspFace, BspHeader, BspLeaf, BspMap, BspModel,
    BspNode, BspPlane, BspShader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
};
use etgold_physics::weapon::{ANIM_TOGGLEBIT, WEAP_RELOAD1, WEAP_RELOAD2};
use etgold_physics::{
    Buttons, CONTENTS_BODY, CONTENTS_SOLID, CONTENTS_WATER, ChargeTimes, ClipMap, CompositeWorld,
    DynamicEntityCollider, ENTITYNUM_NONE, EV_CHANGE_WEAPON, EV_FALL_DMG_25, EV_FALL_SHORT,
    EV_FILL_CLIP, EV_FIRE_WEAPON, EV_FIRE_WEAPON_LASTSHOT, EV_FIRE_WEAPON_MG42, EV_FOOTSTEP,
    EV_JUMP, EV_NOAMMO, EV_WATER_CLEAR, EV_WATER_TOUCH, EV_WATER_UNDER, EV_WEAP_OVERHEAT,
    EntityFlags, FOOTSTEP_METAL, FOOTSTEP_NORMAL, MASK_PLAYERSOLID, MAX_SPRINT_TIME, PW_ADRENALINE,
    PmFlags, PmType, PmoveConfig, PmoveInput, PmovePlayerState, PmoveWorld, STAT_AIRLEFT,
    STAT_HEALTH, STAT_PLAYER_CLASS, SURF_METAL, WButtons, WP_DUMMY_MG42, WeaponState,
    bg_add_predictable_event, owns_weapon, pm_adjust_aim_spread_scale, pm_correct_all_solid,
    pm_update_view_angles, pm_update_view_angles_with_world, pmove, pmove_final_time, weapon_entry,
};
use etgold_physics::{
    ForcedWeaponSelect, GameProfile, GroundState, PM_JUMP_DELAY, PRONE_JUMP_DELAY_TIME,
    PmoveLocals, STAT_SPRINTTIME, SURF_NOJUMPDELAY, SURF_SLICK, pm_check_prone, pm_weapon,
    weapon_entry_for,
};
use glam::Vec3;

const BASE_TIME: i32 = 10_000;
const STANDING_Z: f32 = 24.125;

struct MapBuilder {
    shaders: Vec<BspShader>,
    planes: Vec<BspPlane>,
    brushes: Vec<BspBrush>,
    brush_sides: Vec<BspBrushSide>,
    world_brushes: Vec<i32>,
    inline_models: Vec<BspModel>,
}

impl MapBuilder {
    fn new() -> Self {
        Self {
            shaders: Vec::new(),
            // Plane 0 is the root node split plane.
            planes: vec![BspPlane {
                normal: Vec3::X,
                dist: 0.0,
            }],
            brushes: Vec::new(),
            brush_sides: Vec::new(),
            world_brushes: Vec::new(),
            inline_models: Vec::new(),
        }
    }

    fn shader(&mut self, surface_flags: u32, content_flags: u32) -> i32 {
        let idx = self.shaders.len() as i32;
        self.shaders.push(BspShader {
            name: format!("textures/test/{idx}"),
            surface_flags: surface_flags as i32,
            content_flags: content_flags as i32,
        });
        idx
    }

    fn push_box_brush(&mut self, mins: Vec3, maxs: Vec3, shader_num: i32) -> i32 {
        let first_side = self.brush_sides.len() as i32;
        for (normal, dist) in [
            (Vec3::X, maxs.x),
            (-Vec3::X, -mins.x),
            (Vec3::Y, maxs.y),
            (-Vec3::Y, -mins.y),
            (Vec3::Z, maxs.z),
            (-Vec3::Z, -mins.z),
        ] {
            let plane_num = self.planes.len() as i32;
            self.planes.push(BspPlane { normal, dist });
            self.brush_sides.push(BspBrushSide {
                plane_num,
                shader_num,
            });
        }
        let idx = self.brushes.len() as i32;
        self.brushes.push(BspBrush {
            first_side,
            num_sides: 6,
            shader_num,
        });
        idx
    }

    fn add_box(&mut self, mins: Vec3, maxs: Vec3, shader_num: i32) {
        let idx = self.push_box_brush(mins, maxs, shader_num);
        self.world_brushes.push(idx);
    }

    /// Add an inline brush submodel (`*1`, `*2`, ...) for mover / door / lift collision tests.
    fn add_inline_box(&mut self, mins: Vec3, maxs: Vec3, shader_num: i32) -> usize {
        let first_brush = self.push_box_brush(mins, maxs, shader_num);
        let model_idx = 1 + self.inline_models.len();
        self.inline_models.push(BspModel {
            mins,
            maxs,
            first_face: 0,
            num_faces: 0,
            first_brush,
            num_brushes: 1,
        });
        model_idx
    }

    fn build(self) -> ClipMap {
        ClipMap::from_bsp(&self.build_bsp())
    }

    fn build_bsp(self) -> BspMap {
        let num_world_brushes = self.world_brushes.len() as i32;
        let leaf = |cluster, mins: [i32; 3], maxs: [i32; 3]| BspLeaf {
            cluster,
            area: 0,
            mins,
            maxs,
            first_leaf_face: 0,
            num_leaf_faces: 0,
            first_leaf_brush: 0,
            num_leaf_brushes: num_world_brushes,
        };
        let mut models = vec![BspModel {
            mins: Vec3::splat(-4096.0),
            maxs: Vec3::splat(4096.0),
            first_face: 0,
            num_faces: 0,
            first_brush: 0,
            num_brushes: num_world_brushes,
        }];
        models.extend(self.inline_models);
        BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders: self.shaders,
            planes: self.planes,
            nodes: vec![BspNode {
                plane: 0,
                children: [-1, -2],
                mins: [-4096; 3],
                maxs: [4096; 3],
            }],
            leaves: vec![
                leaf(0, [0, -4096, -4096], [4096, 4096, 4096]),
                leaf(1, [-4096, -4096, -4096], [0, 4096, 4096]),
            ],
            leaf_faces: Vec::new(),
            leaf_brushes: self.world_brushes,
            models,
            brushes: self.brushes,
            brush_sides: self.brush_sides,
            draw_verts: Vec::new(),
            draw_indexes: Vec::new(),
            fogs: Vec::new(),
            faces: Vec::<BspFace>::new(),
            lightmaps: Vec::new(),
            light_grid: LightGrid::empty(),
            vis_data: BspVisData::default(),
        }
    }
}

fn floor_map(surface_flags: u32) -> ClipMap {
    let mut b = MapBuilder::new();
    let floor = b.shader(surface_flags, CONTENTS_SOLID);
    b.add_box(
        Vec3::new(-2048.0, -2048.0, -64.0),
        Vec3::new(2048.0, 2048.0, 0.0),
        floor,
    );
    b.build()
}

fn fixed_config() -> PmoveConfig {
    PmoveConfig {
        pmove_fixed: true,
        pmove_msec: 8,
        ..PmoveConfig::default()
    }
}

fn player(origin: Vec3) -> PmovePlayerState {
    let mut ps = PmovePlayerState {
        origin,
        command_time: BASE_TIME,
        ..PmovePlayerState::default()
    };
    ps.stats[STAT_HEALTH] = 100;
    ps
}

/// Run 8ms commands for `ticks` ticks and collect every predictable event `(event, parm)`.
fn run(
    ps: &mut PmovePlayerState,
    cm: &ClipMap,
    cfg: &PmoveConfig,
    ticks: std::ops::RangeInclusive<i32>,
    mut make: impl FnMut(i32) -> PmoveInput,
) -> Vec<(i32, i32)> {
    let mut events = Vec::new();
    for tick in ticks {
        let mut input = make(tick);
        input.server_time = BASE_TIME + tick * 8;
        let before = ps.event_sequence;
        pmove(ps, &input, cm, cfg);
        for seq in before..ps.event_sequence {
            let slot = (seq & 3) as usize;
            events.push((ps.events[slot], ps.event_parms[slot]));
        }
    }
    events
}

fn count(events: &[(i32, i32)], event: i32) -> usize {
    events.iter().filter(|(e, _)| *e == event).count()
}

#[test]
fn predictable_event_ring_wraps_like_bg_add_predictable_event() {
    let mut ps = PmovePlayerState::default();
    for parm in 0..6 {
        bg_add_predictable_event(&mut ps, EV_FOOTSTEP, parm);
    }
    assert_eq!(ps.event_sequence, 6);
    assert_eq!(ps.event_parms[1], 5, "sequence 5 lives in slot 5 & 3");
    assert_eq!(ps.event_parms[0], 4, "sequence 4 overwrote sequence 0");
    assert_eq!(ps.event_parms[3], 3);
}

#[test]
fn running_raises_surface_footsteps_and_advances_bob_cycle() {
    let cm = floor_map(SURF_METAL);
    let cfg = fixed_config();
    let mut ps = player(Vec3::new(0.0, 0.0, STANDING_Z));

    let events = run(&mut ps, &cm, &cfg, 1..=125, |_| PmoveInput {
        forward_move: 127,
        ..PmoveInput::default()
    });
    let steps: Vec<_> = events.iter().filter(|(e, _)| *e == EV_FOOTSTEP).collect();
    assert!(steps.len() >= 2, "expected footsteps, got {events:?}");
    assert!(steps.iter().all(|(_, parm)| *parm == FOOTSTEP_METAL));
    assert!((0..=255).contains(&ps.bob_cycle));
    assert_eq!(ps.movement_dir, 0, "running straight keeps legs aligned");

    // Walking slowly bobs but never plays footsteps.
    let mut walker = player(Vec3::new(0.0, 0.0, STANDING_Z));
    let events = run(&mut walker, &cm, &cfg, 1..=125, |_| PmoveInput {
        forward_move: 60,
        buttons: Buttons::WALKING,
        ..PmoveInput::default()
    });
    assert_eq!(count(&events, EV_FOOTSTEP), 0, "{events:?}");
    assert!(walker.ext.bob_cycle > 0.0 || walker.bob_cycle > 0);

    // Strafing right turns the legs by the clamped -75 degrees.
    let mut strafer = player(Vec3::new(0.0, 0.0, STANDING_Z));
    run(&mut strafer, &cm, &cfg, 1..=40, |_| PmoveInput {
        right_move: 127,
        ..PmoveInput::default()
    });
    assert_eq!(strafer.movement_dir, -75);
}

#[test]
fn crash_land_raises_fall_event_and_landing_timer() {
    let cm = floor_map(0);
    let cfg = fixed_config();
    let mut ps = player(Vec3::new(0.0, 0.0, STANDING_Z + 100.0));
    ps.ground_entity_num = ENTITYNUM_NONE;

    let mut landed_tick = None;
    let mut events = Vec::new();
    for tick in 1..=125 {
        events.extend(run(&mut ps, &cm, &cfg, tick..=tick, |_| {
            PmoveInput::default()
        }));
        if landed_tick.is_none() && ps.ground_entity_num != ENTITYNUM_NONE {
            landed_tick = Some(tick);
            assert!(ps.pm_flags.contains(PmFlags::TIME_LAND), "landing timer");
            assert!(ps.pm_time > 0 && ps.pm_time <= 250);
        }
    }
    assert!(landed_tick.is_some());
    assert_eq!(events, vec![(EV_FALL_SHORT, FOOTSTEP_NORMAL)]);
    assert!(!ps.pm_flags.contains(PmFlags::TIME_LAND), "timer expired");
    assert_eq!(ps.bob_cycle, 0);

    // A 400 unit drop hurts: knockback timer and a damage event.
    let mut ps = player(Vec3::new(0.0, 0.0, STANDING_Z + 400.0));
    ps.ground_entity_num = ENTITYNUM_NONE;
    let mut events = Vec::new();
    let mut knocked = false;
    for tick in 1..=200 {
        events.extend(run(&mut ps, &cm, &cfg, tick..=tick, |_| {
            PmoveInput::default()
        }));
        knocked |= ps.pm_flags.contains(PmFlags::TIME_KNOCKBACK);
    }
    assert_eq!(count(&events, EV_FALL_DMG_25), 1, "{events:?}");
    assert!(knocked);
}

#[test]
fn water_transitions_raise_touch_under_and_clear() {
    let mut b = MapBuilder::new();
    let floor = b.shader(0, CONTENTS_SOLID);
    let water = b.shader(0, CONTENTS_WATER);
    b.add_box(
        Vec3::new(-2048.0, -2048.0, -64.0),
        Vec3::new(2048.0, 2048.0, 0.0),
        floor,
    );
    b.add_box(
        Vec3::new(-2048.0, -2048.0, 0.0),
        Vec3::new(2048.0, 2048.0, 200.0),
        water,
    );
    let cm = b.build();
    let cfg = fixed_config();

    let mut ps = player(Vec3::new(0.0, 0.0, 300.0));
    ps.ground_entity_num = ENTITYNUM_NONE;
    ps.stats[STAT_AIRLEFT] = 12_000;

    // Fall in and sink.
    let sink = run(&mut ps, &cm, &cfg, 1..=250, |_| PmoveInput::default());
    let touch = sink.iter().position(|(e, _)| *e == EV_WATER_TOUCH);
    let under = sink.iter().position(|(e, _)| *e == EV_WATER_UNDER);
    assert!(touch.is_some() && under.is_some(), "{sink:?}");
    assert!(touch < under);

    // Swim up until the head clears the surface.
    let swim = run(&mut ps, &cm, &cfg, 251..=750, |_| PmoveInput {
        up_move: 127,
        ..PmoveInput::default()
    });
    let clear = swim.iter().find(|(e, _)| *e == EV_WATER_CLEAR);
    assert_eq!(clear, Some(&(EV_WATER_CLEAR, 0)), "{swim:?}");
    assert_eq!(ps.stats[STAT_AIRLEFT], 12_000);
}

/// Floor plus a back wall whose face is at `x = back` and an optional front wall face.
fn corridor(back: f32, front: Option<f32>) -> ClipMap {
    let mut b = MapBuilder::new();
    let solid = b.shader(0, CONTENTS_SOLID);
    b.add_box(
        Vec3::new(-2048.0, -2048.0, -64.0),
        Vec3::new(2048.0, 2048.0, 0.0),
        solid,
    );
    b.add_box(
        Vec3::new(back - 64.0, -512.0, 0.0),
        Vec3::new(back, 512.0, 256.0),
        solid,
    );
    if let Some(front) = front {
        b.add_box(
            Vec3::new(front, -512.0, 0.0),
            Vec3::new(front + 64.0, 512.0, 256.0),
            solid,
        );
    }
    b.build()
}

fn go_prone(ps: &mut PmovePlayerState, cm: &ClipMap, cfg: &PmoveConfig) {
    run(ps, cm, cfg, 1..=1, |_| PmoveInput {
        wbuttons: WButtons::PRONE,
        ..PmoveInput::default()
    });
}

/// ET traces the prone body parts through `pm->trace` (`trap_TraceCapsule`), so the legs box
/// `[-13.5, -13.5, -24]..[13.5, 13.5, -14.4]` is swept as a capsule of radius
/// `min(13.5, 4.8) = 4.8` (a sphere) and the head box as a sphere of radius 6.
const LEGS_CAPSULE_RADIUS: f32 = 4.8;

#[test]
fn prone_legs_against_a_wall_push_forward_or_are_refused() {
    let cfg = fixed_config();

    // A wall 40 units behind does not touch the legs sphere (32 back, radius 4.8): prone is
    // entered in place.
    let cm = corridor(-40.0, None);
    let mut ps = player(Vec3::new(0.0, 0.0, STANDING_Z));
    go_prone(&mut ps, &cm, &cfg);
    assert!(ps.is_prone());
    assert!(ps.origin.x.abs() < 1e-3, "not pushed, got {:?}", ps.origin);

    // Wall 34 units behind: the legs sphere would clip, so the player is pushed forward just
    // clear of the wall (by 34 - 32 - 4.8 + SURFACE_CLIP_EPSILON = ~2.925) and goes prone.
    let cm = corridor(-34.0, None);
    let mut ps = player(Vec3::new(0.0, 0.0, STANDING_Z));
    go_prone(&mut ps, &cm, &cfg);
    assert!(ps.is_prone());
    assert!(
        ps.origin.x > 2.5,
        "pushed off the wall, got {:?}",
        ps.origin
    );
    assert!(
        ps.origin.x - 32.0 - LEGS_CAPSULE_RADIUS > -34.0,
        "legs clear of the wall"
    );

    // Front wall too: the pushed head sphere (24 ahead, radius 6) no longer fits -> refused.
    let cm = corridor(-34.0, Some(32.0));
    let mut ps = player(Vec3::new(0.0, 0.0, STANDING_Z));
    go_prone(&mut ps, &cm, &cfg);
    assert!(
        !ps.is_prone(),
        "prone must be blocked in a too-short corridor"
    );
    assert_eq!(ps.origin.x, 0.0, "origin restored");

    // Crawling backwards stops when the legs, not the body, touch the wall.
    let cm = corridor(-150.0, None);
    let mut ps = player(Vec3::new(0.0, 0.0, STANDING_Z));
    go_prone(&mut ps, &cm, &cfg);
    assert!(ps.is_prone());
    let mut prone_moving = false;
    for tick in 2..=500 {
        run(&mut ps, &cm, &cfg, tick..=tick, |_| PmoveInput {
            forward_move: -127,
            ..PmoveInput::default()
        });
        prone_moving |= ps.eflags.contains(EntityFlags::PRONE_MOVING);
    }
    assert!(prone_moving);
    assert!(ps.is_prone());
    assert!(
        ps.origin.x - 32.0 - LEGS_CAPSULE_RADIUS >= -150.0 - 0.01,
        "legs must stop at the wall, got {:?}",
        ps.origin
    );
    assert!(
        ps.origin.x < -100.0,
        "player crawled back, got {:?}",
        ps.origin
    );
}

#[test]
fn correct_all_solid_gives_up_when_buried() {
    let mut b = MapBuilder::new();
    let solid = b.shader(0, CONTENTS_SOLID);
    b.add_box(Vec3::splat(-512.0), Vec3::splat(512.0), solid);
    let cm = b.build();
    let mut ps = player(Vec3::ZERO);
    ps.ground_entity_num = 0;
    assert!(pm_correct_all_solid(&mut ps, &cm, MASK_PLAYERSOLID).is_none());
    assert_eq!(ps.ground_entity_num, ENTITYNUM_NONE);
}

fn armed(weapon: i32, clip: i32, reserve: i32) -> PmovePlayerState {
    let mut ps = player(Vec3::new(0.0, 0.0, STANDING_Z));
    ps.weapon = weapon;
    // Weapon bits span two words (`COM_BitSet`): ids >= 32 live in `weapons[1]`.
    ps.weapons = [0; 2];
    ps.weapons[(weapon / 32) as usize] |= 1 << (weapon % 32);
    ps.weapons[0] |= 1 << 2;
    ps.ammoclip[weapon as usize] = clip;
    ps.ammo[weapon as usize] = reserve;
    ps.ammoclip[2] = 8;
    ps.ammo[2] = 24;
    ps
}

#[test]
fn mp40_fires_reloads_and_switches_like_pm_weapon() {
    let cm = floor_map(0);
    let cfg = fixed_config();
    let mut ps = armed(3, 30, 60);
    let attack = |_: i32| PmoveInput {
        buttons: Buttons::ATTACK,
        weapon: 3,
        ..PmoveInput::default()
    };

    // The first shot widens the aim spread.
    let mut fire = run(&mut ps, &cm, &cfg, 1..=1, attack);
    assert!(ps.aim_spread_scale > 0);
    assert!(ps.eflags.contains(EntityFlags::FIRING));

    // Hold fire for 1s: one shot every 150ms.
    fire.extend(run(&mut ps, &cm, &cfg, 2..=125, attack));
    let shots = count(&fire, EV_FIRE_WEAPON);
    assert!((6..=8).contains(&shots), "{shots} shots");
    assert_eq!(ps.ammoclip[3], 30 - shots as i32);
    assert_eq!(ps.weaponstate, WeaponState::Firing as i32);

    // Empty the clip; the last round uses the last-shot event, then auto-reload kicks in.
    let empty = run(&mut ps, &cm, &cfg, 126..=600, attack);
    assert_eq!(count(&empty, EV_FIRE_WEAPON_LASTSHOT), 1, "{empty:?}");
    assert_eq!(count(&empty, EV_FILL_CLIP), 1);
    let idle = run(&mut ps, &cm, &cfg, 601..=1000, |_| PmoveInput {
        weapon: 3,
        ..PmoveInput::default()
    });
    assert_eq!(count(&idle, EV_FIRE_WEAPON), 0);
    assert_eq!(ps.ammoclip[3], 30);
    assert_eq!(ps.ammo[3], 30);
    assert_eq!(ps.weaponstate, WeaponState::Ready as i32);

    // Switch to the Luger: drop (250ms) then raise (250ms).
    let switch = run(&mut ps, &cm, &cfg, 1001..=1002, |_| PmoveInput {
        weapon: 2,
        ..PmoveInput::default()
    });
    assert_eq!(count(&switch, EV_CHANGE_WEAPON), 1);
    assert_eq!(ps.weaponstate, WeaponState::Dropping as i32);
    run(&mut ps, &cm, &cfg, 1003..=1040, |_| PmoveInput {
        weapon: 2,
        ..PmoveInput::default()
    });
    assert_eq!(ps.weapon, 2);
    assert_eq!(ps.weaponstate, WeaponState::Raising as i32);
    run(&mut ps, &cm, &cfg, 1041..=1080, |_| PmoveInput {
        weapon: 2,
        ..PmoveInput::default()
    });
    assert_eq!(ps.weaponstate, WeaponState::Ready as i32);

    // One pistol shot, then a manual reload.
    run(&mut ps, &cm, &cfg, 1081..=1081, |_| PmoveInput {
        buttons: Buttons::ATTACK,
        weapon: 2,
        ..PmoveInput::default()
    });
    assert_eq!(ps.ammoclip[2], 7);
    let reload = run(&mut ps, &cm, &cfg, 1082..=1200, |_| PmoveInput {
        wbuttons: WButtons::RELOAD,
        weapon: 2,
        ..PmoveInput::default()
    });
    assert_eq!(count(&reload, EV_FILL_CLIP), 1);
    run(&mut ps, &cm, &cfg, 1201..=1400, |_| PmoveInput {
        weapon: 2,
        ..PmoveInput::default()
    });
    assert_eq!(ps.ammoclip[2], 8);
    assert_eq!(ps.ammo[2], 23);
}

#[test]
fn sten_overheats_and_cools() {
    let cm = floor_map(0);
    let cfg = fixed_config();
    let mut ps = armed(10, 32, 96);
    let fire = run(&mut ps, &cm, &cfg, 1..=500, |_| PmoveInput {
        buttons: Buttons::ATTACK,
        weapon: 10,
        ..PmoveInput::default()
    });
    assert_eq!(count(&fire, EV_WEAP_OVERHEAT), 1, "{fire:?}");
    let hot = ps.cur_weap_heat;
    run(&mut ps, &cm, &cfg, 501..=600, |_| PmoveInput {
        weapon: 10,
        ..PmoveInput::default()
    });
    assert!(
        ps.cur_weap_heat < hot,
        "cooling: {hot} -> {}",
        ps.cur_weap_heat
    );
}

#[test]
fn grenade_cooks_while_held_and_throws_on_release() {
    let cm = floor_map(0);
    let cfg = fixed_config();
    let mut ps = armed(4, 1, 0);
    run(&mut ps, &cm, &cfg, 1..=125, |_| PmoveInput {
        buttons: Buttons::ATTACK,
        weapon: 4,
        ..PmoveInput::default()
    });
    assert!(
        (2950..=3050).contains(&ps.grenade_time_left),
        "fuse {}",
        ps.grenade_time_left
    );
    let release = run(&mut ps, &cm, &cfg, 126..=200, |_| PmoveInput {
        weapon: 4,
        ..PmoveInput::default()
    });
    // The only grenade empties the clip, so it is thrown with the last-shot event.
    assert_eq!(count(&release, EV_FIRE_WEAPON_LASTSHOT), 1, "{release:?}");
    assert_eq!(count(&release, EV_NOAMMO), 1);
    assert_eq!(
        ps.weapons[0] & (1 << 4),
        0,
        "last grenade removes the weapon"
    );
}

#[test]
fn mounted_mg42_fire_is_predicted() {
    let cm = floor_map(0);
    let cfg = fixed_config();
    let mut ps = player(Vec3::new(0.0, 0.0, STANDING_Z));
    ps.eflags.insert(EntityFlags::MG42_ACTIVE);
    let fire = run(&mut ps, &cm, &cfg, 1..=25, |_| PmoveInput {
        buttons: Buttons::ATTACK,
        ..PmoveInput::default()
    });
    assert!(count(&fire, EV_FIRE_WEAPON_MG42) >= 3, "{fire:?}");
    assert!(ps.ext.weap_heat[WP_DUMMY_MG42 as usize] > 0.0);
    assert_eq!(
        ps.ammo[WP_DUMMY_MG42 as usize],
        ps.ext.weap_heat[WP_DUMMY_MG42 as usize] as i32
    );
}

#[test]
fn prone_wall_view_angle_clamp_matches_etlded_in_world_and_collision_free_paths() {
    // Narrow corridor along X (walls at y = -22 and y = +22): a prone player facing +X fits
    // along the corridor, but turning yaw to 90° swings the legs (-32) and head (+24) into
    // both walls so there is no room to nudge clear and yaw must revert.
    let mut b = MapBuilder::new();
    let solid = b.shader(0, CONTENTS_SOLID);
    b.add_box(
        Vec3::new(-2048.0, -2048.0, -64.0),
        Vec3::new(2048.0, 2048.0, 0.0),
        solid,
    );
    b.add_box(
        Vec3::new(-512.0, -86.0, 0.0),
        Vec3::new(512.0, -22.0, 256.0),
        solid,
    );
    b.add_box(
        Vec3::new(-512.0, 22.0, 0.0),
        Vec3::new(512.0, 86.0, 256.0),
        solid,
    );
    let tight_hall = b.build();

    let mut ps = player(Vec3::new(0.0, 0.0, STANDING_Z));
    ps.eflags.insert(EntityFlags::PRONE);
    ps.maxs.z = 16.0;
    ps.view_angles = Vec3::ZERO;

    let turn_cmd = PmoveInput {
        angles: Vec3::new(70.0, 90.0, 0.0),
        ..PmoveInput::default()
    };

    // Clipmap-backed helper reverts yaw when boxed between walls, updates delta_angles.y so
    // the blocked turn does not accumulate, and still clamps prone pitch to ±40°.
    pm_update_view_angles_with_world(&mut ps, &turn_cmd, 0.008, &tight_hall, MASK_PLAYERSOLID);
    assert!(
        ps.view_angles.y.abs() < 0.02,
        "yaw must be reverted in tight corridor, got {:?}",
        ps.view_angles
    );
    assert!(
        (ps.view_angles.x - 40.0).abs() < 0.02,
        "prone pitch must clamp to +40°, got {:?}",
        ps.view_angles
    );
    assert!(
        (ps.delta_angles.y - (-90.0)).abs() < 0.1,
        "delta_angles.y must absorb the blocked turn, got {:?}",
        ps.delta_angles
    );

    // Collision-free helper still clamps pitch to ±40° and allows yaw without walls.
    let mut free_ps = player(Vec3::new(0.0, 0.0, STANDING_Z));
    free_ps.eflags.insert(EntityFlags::PRONE);
    free_ps.maxs.z = 16.0;
    pm_update_view_angles(&mut free_ps, &turn_cmd, 0.008);
    assert!((free_ps.view_angles.y - 90.0).abs() < 0.02);
    assert!((free_ps.view_angles.x - 40.0).abs() < 0.02);

    // Single side wall at y = -22 with open space on +Y: turning legs into the -Y wall nudges
    // the player toward +Y and permits the turn.
    let mut b = MapBuilder::new();
    let solid = b.shader(0, CONTENTS_SOLID);
    b.add_box(
        Vec3::new(-2048.0, -2048.0, -64.0),
        Vec3::new(2048.0, 2048.0, 0.0),
        solid,
    );
    b.add_box(
        Vec3::new(-512.0, -86.0, 0.0),
        Vec3::new(512.0, -22.0, 256.0),
        solid,
    );
    let one_wall = b.build();

    let mut nudge_ps = player(Vec3::new(0.0, 0.0, STANDING_Z));
    nudge_ps.eflags.insert(EntityFlags::PRONE);
    nudge_ps.maxs.z = 16.0;
    let turn_left = PmoveInput {
        angles: Vec3::new(0.0, 90.0, 0.0),
        ..PmoveInput::default()
    };
    pm_update_view_angles_with_world(
        &mut nudge_ps,
        &turn_left,
        0.008,
        &one_wall,
        MASK_PLAYERSOLID,
    );
    assert!(
        (nudge_ps.view_angles.y - 90.0).abs() < 0.02,
        "expected turn to succeed after nudging clear, got {:?}",
        nudge_ps.view_angles
    );
    assert!(
        nudge_ps.origin.y > 10.0,
        "expected player to be nudged away from -Y wall, got {:?}",
        nudge_ps.origin
    );

    // Another player (CONTENTS_BODY) next to prone legs must NOT block prone yaw rotation.
    let floor = floor_map(0);
    let teammate = DynamicEntityCollider::TempBox {
        entity_num: 2,
        origin: Vec3::new(0.0, -32.0, STANDING_Z),
        mins: Vec3::new(-18.0, -18.0, -24.0),
        maxs: Vec3::new(18.0, 18.0, 48.0),
        contents: CONTENTS_BODY,
    };
    let world_with_player = CompositeWorld {
        clipmap: &floor,
        entities: &[teammate],
    };
    let mut body_ps = player(Vec3::new(0.0, 0.0, STANDING_Z));
    body_ps.eflags.insert(EntityFlags::PRONE);
    body_ps.maxs.z = 16.0;
    pm_update_view_angles_with_world(
        &mut body_ps,
        &turn_left,
        0.008,
        &world_with_player,
        MASK_PLAYERSOLID,
    );
    assert!(
        (body_ps.view_angles.y - 90.0).abs() < 0.02,
        "CONTENTS_BODY must not lock prone yaw, got {:?}",
        body_ps.view_angles
    );

    // Bipod MG42 (WP_MOBILE_MG42_SET = 47) clamps yaw to ±20° and must keep the clamped
    // delta_angles.y even when no wall blocks the rotation.
    let mut mg_ps = player(Vec3::new(0.0, 0.0, STANDING_Z));
    mg_ps.eflags.insert(EntityFlags::PRONE);
    mg_ps.maxs.z = 16.0;
    mg_ps.weapon = 47;
    mg_ps.ext.mounted_weapon_angles = Vec3::ZERO;
    let wide_turn = PmoveInput {
        angles: Vec3::new(0.0, 60.0, 0.0),
        ..PmoveInput::default()
    };
    pm_update_view_angles_with_world(&mut mg_ps, &wide_turn, 0.008, &floor, MASK_PLAYERSOLID);
    assert!((mg_ps.view_angles.y - 20.0).abs() < 0.02);
    assert!(
        (mg_ps.delta_angles.y - (-40.0)).abs() < 0.1,
        "bipod MG42 delta_angles.y must keep the clamp offset, got {:?}",
        mg_ps.delta_angles
    );
}

#[test]
fn mover_contact_physics_prediction_matches_server_push_and_preserves_start_solid() {
    let mut b = MapBuilder::new();
    let solid = b.shader(0, CONTENTS_SOLID);
    b.add_box(
        Vec3::new(-2048.0, -2048.0, -64.0),
        Vec3::new(2048.0, 2048.0, 0.0),
        solid,
    );
    // Inline brush model *1: 128x128x16 moving platform (lift / tank deck).
    let lift_model = b.add_inline_box(
        Vec3::new(-64.0, -64.0, -16.0),
        Vec3::new(64.0, 64.0, 0.0),
        solid,
    );
    let cm = b.build();
    let cfg = fixed_config();

    let lift_ent = 70;
    let lift_vel = Vec3::new(40.0, 0.0, 80.0); // moving diagonally (tank/lift)
    let lift_origin_at =
        |t_ms: i32| Vec3::new(0.0, 0.0, 100.0) + lift_vel * ((t_ms - BASE_TIME) as f32 * 0.001);

    // Server path: each 8ms tick G_RunMover advances lift & carries the rider, then Pmove runs
    // against the lift at the new pose.
    let mut server_ps = player(Vec3::new(0.0, 0.0, 100.0 + STANDING_Z));
    server_ps.ground_entity_num = lift_ent;

    // Client path: Pmove replays 6 ticks (48ms snapshot window) against the lift at physics_time
    // (BASE_TIME), then adjusts the final origin by the lift displacement across the window.
    let mut client_ps = server_ps.clone();
    let client_collider = [DynamicEntityCollider::InlineModel {
        entity_num: lift_ent,
        model_idx: lift_model,
        origin: lift_origin_at(BASE_TIME),
        angles_deg: Vec3::ZERO,
    }];
    let client_world = CompositeWorld {
        clipmap: &cm,
        entities: &client_collider,
    };

    for tick in 1..=6 {
        let prev_t = BASE_TIME + (tick - 1) * 8;
        let now_t = BASE_TIME + tick * 8;
        let step_delta = lift_origin_at(now_t) - lift_origin_at(prev_t);
        if server_ps.ground_entity_num == lift_ent {
            server_ps.origin += step_delta;
        }
        let server_collider = [DynamicEntityCollider::InlineModel {
            entity_num: lift_ent,
            model_idx: lift_model,
            origin: lift_origin_at(now_t),
            angles_deg: Vec3::ZERO,
        }];
        let server_world = CompositeWorld {
            clipmap: &cm,
            entities: &server_collider,
        };
        let input = PmoveInput {
            server_time: now_t,
            forward_move: 64,
            ..PmoveInput::default()
        };
        pmove(&mut server_ps, &input, &server_world, &cfg);
        pmove(&mut client_ps, &input, &client_world, &cfg);
    }

    assert_eq!(server_ps.ground_entity_num, lift_ent);
    assert_eq!(client_ps.ground_entity_num, lift_ent);
    let adjusted_client_origin =
        client_ps.origin + (lift_origin_at(BASE_TIME + 48) - lift_origin_at(BASE_TIME));
    let err = adjusted_client_origin.distance(server_ps.origin);
    assert!(
        err < 0.001,
        "mover-riding prediction drifted: client={adjusted_client_origin:?} server={:?} err={err}",
        server_ps.origin
    );

    // Standing on a pitched inline brush mover (15° ramp) produces the rotated deck normal and
    // keeps the player grounded on the mover entity.
    let tilted = [DynamicEntityCollider::InlineModel {
        entity_num: lift_ent,
        model_idx: lift_model,
        origin: Vec3::new(0.0, 0.0, 120.0),
        angles_deg: Vec3::new(-15.0, 0.0, 0.0),
    }];
    let tilted_world = CompositeWorld {
        clipmap: &cm,
        entities: &tilted,
    };
    let mut ramp_ps = player(Vec3::new(0.0, 0.0, 120.0 + STANDING_Z + 1.0));
    ramp_ps.ground_entity_num = ENTITYNUM_NONE;
    for tick in 1..=10 {
        let input = PmoveInput {
            server_time: BASE_TIME + tick * 8,
            ..PmoveInput::default()
        };
        pmove(&mut ramp_ps, &input, &tilted_world, &cfg);
    }
    assert_eq!(ramp_ps.ground_entity_num, lift_ent);

    // CompositeWorld::trace must preserve `start_solid` from an earlier entity even when a later
    // entity has a smaller hit fraction.
    let start_overlapping = DynamicEntityCollider::TempBox {
        entity_num: 80,
        origin: Vec3::new(0.0, 0.0, 50.0),
        mins: Vec3::new(-16.0, -16.0, -16.0),
        maxs: Vec3::new(16.0, 16.0, 16.0),
        contents: CONTENTS_SOLID,
    };
    let ahead_blocker = DynamicEntityCollider::TempBox {
        entity_num: 81,
        origin: Vec3::new(100.0, 0.0, 50.0),
        mins: Vec3::new(-16.0, -16.0, -16.0),
        maxs: Vec3::new(16.0, 16.0, 16.0),
        contents: CONTENTS_SOLID,
    };
    let multi_world = CompositeWorld {
        clipmap: &cm,
        entities: &[start_overlapping, ahead_blocker],
    };
    let tr = multi_world.trace(
        Vec3::new(10.0, 0.0, 50.0),
        Vec3::new(120.0, 0.0, 50.0),
        Vec3::splat(-8.0),
        Vec3::splat(8.0),
        CONTENTS_SOLID,
    );
    assert!(tr.start_solid, "must preserve start_solid from entity 80");
    assert_eq!(tr.entity_num, 81, "closest fraction hit is entity 81");
    assert!(tr.fraction < 1.0);
}

// `PW_ADRENALINE` is powerup slot 11.

#[test]
fn adrenaline_powerup_slot_11_keeps_sprint_stamina_full() {
    // `bg_public.h`: `PW_ADRENALINE` follows `PW_OPS_CLASS_3` (10).
    assert_eq!(PW_ADRENALINE, 11);
    let cm = floor_map(0);
    let cfg = fixed_config();
    let sprint = |_: i32| PmoveInput {
        buttons: Buttons::SPRINT,
        forward_move: 127,
        ..PmoveInput::default()
    };

    // Medic adrenaline in slot 11: infinite stamina while sprinting.
    let mut ps = player(Vec3::new(0.0, 0.0, STANDING_Z));
    ps.set_sprint_time(MAX_SPRINT_TIME);
    ps.powerups[11] = BASE_TIME + 10_000;
    run(&mut ps, &cm, &cfg, 1..=250, sprint);
    assert_eq!(ps.sprint_time, MAX_SPRINT_TIME);

    // The old (wrong) slot 12 is not adrenaline: stamina drains.
    let mut ps = player(Vec3::new(0.0, 0.0, STANDING_Z));
    ps.set_sprint_time(MAX_SPRINT_TIME);
    ps.powerups[12] = BASE_TIME + 10_000;
    run(&mut ps, &cm, &cfg, 1..=250, sprint);
    assert!(ps.sprint_time < MAX_SPRINT_TIME, "{}", ps.sprint_time);
}

// `PM_SwitchIfEmpty` with ammo left.

/// Give `weapon` (any bank) to `ps`.
fn give(ps: &mut PmovePlayerState, weapon: i32) {
    ps.weapons[(weapon >> 5) as usize] |= 1 << (weapon & 31);
}

/// Hold fire with `weapon` selected until it fires (at most 2s), returning every event.
fn fire_once(
    ps: &mut PmovePlayerState,
    cm: &ClipMap,
    cfg: &PmoveConfig,
    weapon: i32,
) -> Vec<(i32, i32)> {
    let mut events = Vec::new();
    for tick in 1..=250 {
        let step = run(ps, cm, cfg, tick..=tick, |_| PmoveInput {
            buttons: Buttons::ATTACK,
            weapon,
            ..PmoveInput::default()
        });
        events.extend(step);
        if shots(&events) > 0 {
            break;
        }
    }
    events
}

/// Fired rounds (`EV_FIRE_WEAPON` or the last-round `EV_FIRE_WEAPON_LASTSHOT`).
fn shots(events: &[(i32, i32)]) -> usize {
    count(events, EV_FIRE_WEAPON) + count(events, EV_FIRE_WEAPON_LASTSHOT)
}

#[test]
fn grenades_with_rounds_left_are_kept_after_a_throw() {
    let cm = floor_map(0);
    let cfg = fixed_config();
    // etmain layout: all four grenades in the clip (`ammoclip = 4, ammo = 0`).
    let mut ps = armed(4, 4, 0);
    run(&mut ps, &cm, &cfg, 1..=125, |_| PmoveInput {
        buttons: Buttons::ATTACK,
        weapon: 4,
        ..PmoveInput::default()
    });
    let release = run(&mut ps, &cm, &cfg, 126..=200, |_| PmoveInput {
        weapon: 4,
        ..PmoveInput::default()
    });
    assert_eq!(count(&release, EV_FIRE_WEAPON), 1, "{release:?}");
    assert_eq!(count(&release, EV_NOAMMO), 0, "{release:?}");
    assert_eq!(ps.ammoclip[4], 3);
    assert!(owns_weapon(ps.weapons, 4), "grenades must not be stripped");

    // ET:Legacy layout: one grenade in the clip, the rest in reserve.
    let mut ps = armed(9, 1, 3);
    run(&mut ps, &cm, &cfg, 1..=125, |_| PmoveInput {
        buttons: Buttons::ATTACK,
        weapon: 9,
        ..PmoveInput::default()
    });
    let release = run(&mut ps, &cm, &cfg, 126..=400, |_| PmoveInput {
        weapon: 9,
        ..PmoveInput::default()
    });
    assert_eq!(count(&release, EV_NOAMMO), 0, "{release:?}");
    assert!(owns_weapon(ps.weapons, 9));
    assert_eq!(ps.ammoclip[9] + ps.ammo[9], 3);
}

#[test]
fn one_shot_weapons_switch_away_after_every_shot_like_the_reference() {
    // `PM_SwitchIfEmpty` skips the ammo check for `WEAPON_FIRING_MODE_ONE_SHOT` ("pfaust fires
    // once then switches"), so these keep their reserve but always raise `EV_NOAMMO`.
    let cm = floor_map(0);
    let cfg = fixed_config();

    // Rifle grenades (GPG40 -> Kar98, M7 -> Carbine) force the switch back to the rifle.
    for (launcher, rifle) in [(37, 23), (38, 24)] {
        let mut ps = armed(2, 8, 24);
        give(&mut ps, launcher);
        give(&mut ps, rifle);
        ps.weapon = launcher;
        ps.ammoclip[launcher as usize] = 1;
        ps.ammo[launcher as usize] = 3;
        let events = fire_once(&mut ps, &cm, &cfg, launcher);
        assert_eq!(count(&events, EV_NOAMMO), 1, "{launcher}: {events:?}");
        assert_eq!(ps.next_weapon, rifle);
        assert_eq!(ps.weaponstate, WeaponState::Dropping as i32);
        // The reserve rifle grenades are kept.
        assert_eq!(ps.ammo[launcher as usize], 3);
        assert!(owns_weapon(ps.weapons, launcher));
    }

    // Panzerfaust / bazooka: keep the weapon and the rockets, raise EV_NOAMMO.
    for rocket in [5, 53] {
        let mut ps = armed(2, 8, 24);
        give(&mut ps, rocket);
        ps.weapon = rocket;
        ps.ammoclip[rocket as usize] = 1;
        ps.ammo[rocket as usize] = 3;
        let events = fire_once(&mut ps, &cm, &cfg, rocket);
        assert_eq!(shots(&events), 1, "{rocket}: {events:?}");
        assert_eq!(count(&events, EV_NOAMMO), 1, "{rocket}: {events:?}");
        assert!(owns_weapon(ps.weapons, rocket));
        assert_eq!(ps.ammo[rocket as usize], 3);
    }

    // Satchel: thrown once, then the detonator.
    let mut ps = armed(2, 8, 24);
    give(&mut ps, 27);
    give(&mut ps, 28);
    ps.weapon = 27;
    ps.ammoclip[27] = 1;
    let events = fire_once(&mut ps, &cm, &cfg, 27);
    assert_eq!(count(&events, EV_NOAMMO), 1, "{events:?}");
    assert_eq!((ps.ammoclip[27], ps.ammoclip[28]), (0, 1));
    assert_eq!(ps.next_weapon, 28);
}

// Skill modifiers in `PM_Weapon`.

fn skilled(skill: usize, level: i32) -> PmoveConfig {
    let mut cfg = fixed_config();
    cfg.skills[skill] = level;
    cfg
}

#[test]
fn light_weapons_level_2_reloads_fast_reload_weapons_in_65_percent() {
    let cm = floor_map(0);
    let reload = |cfg: &PmoveConfig| {
        let mut ps = armed(3, 10, 60);
        run(&mut ps, &cm, cfg, 1..=1, |_| PmoveInput {
            wbuttons: WButtons::RELOAD,
            weapon: 3,
            ..PmoveInput::default()
        });
        assert_eq!(ps.weaponstate, WeaponState::Reloading as i32);
        (ps.weapon_time, ps.weap_anim & !ANIM_TOGGLEBIT)
    };
    let full = weapon_entry(3).reload_time;
    assert_eq!(full, 2400);
    assert_eq!(reload(&fixed_config()), (full, WEAP_RELOAD1));
    // `SK_LIGHT_WEAPONS` (4) level 2: `reloadTime *= .65f` and the fast reload animation.
    assert_eq!(reload(&skilled(4, 2)), (1560, WEAP_RELOAD2));
}

#[test]
fn class_charge_skill_selects_the_reduced_charge_coefficient() {
    let cm = floor_map(0);
    let fire = |cfg: &PmoveConfig| {
        let mut ps = armed(5, 1, 3);
        // 15s of a 20s soldier charge bar.
        ps.class_weapon_time = BASE_TIME + 8 - 15_000;
        let events = fire_once(&mut ps, &cm, cfg, 5);
        (shots(&events), ps.class_weapon_time)
    };
    let mut plain = fixed_config();
    plain.charge_times = ChargeTimes {
        soldier: 20_000,
        ..ChargeTimes::default()
    };
    assert_eq!(fire(&plain).0, 0, "a full bar is needed without the skill");
    // `SK_HEAVY_WEAPONS` (5) level 1 (`SK_SOLDIER_PROJECTILE_STAMINA`): coefficient 0.66.
    let mut skill = plain;
    skill.skills[5] = 1;
    let (shots, charge) = fire(&skill);
    assert_eq!(shots, 1);
    assert_eq!(charge, BASE_TIME + 8 - 15_000 + 13_200);
}

#[test]
fn soldier_heavy_weapons_level_2_cools_twice_as_fast() {
    let cm = floor_map(0);
    let cool = |cfg: &PmoveConfig, class: i32| {
        let mut ps = armed(30, 50, 100);
        ps.stats[STAT_PLAYER_CLASS] = class;
        ps.ext.weap_heat[30] = 1000.0;
        run(&mut ps, &cm, cfg, 1..=50, |_| PmoveInput {
            weapon: 30,
            ..PmoveInput::default()
        });
        1000.0 - ps.ext.weap_heat[30]
    };
    let plain = cool(&fixed_config(), 0);
    assert!((plain - 330.0 * 0.4).abs() < 0.5, "{plain}");
    let soldier = cool(&skilled(5, 2), 0);
    assert!((soldier - 2.0 * plain).abs() < 0.5, "{soldier} vs {plain}");
    // Only soldiers get the bonus.
    let medic = cool(&skilled(5, 2), 1);
    assert!((medic - plain).abs() < 1e-3);
}

#[test]
fn breath_control_and_handling_skills_change_spread_and_recoil() {
    // Scoped rifles recover aim spread twice as fast with `SK_COVERTOPS_BREATH_CONTROL`.
    let recover = |cfg: &PmoveConfig| {
        let mut ps = player(Vec3::new(0.0, 0.0, STANDING_Z));
        ps.weapon = 41;
        ps.aim_spread_scale_float = 200.0;
        ps.old_cmd = Some((BASE_TIME, Vec3::ZERO));
        let cmd = PmoveInput {
            server_time: BASE_TIME + 50,
            weapon: 41,
            ..PmoveInput::default()
        };
        pm_adjust_aim_spread_scale(&mut ps, &cmd, cfg);
        200.0 - ps.aim_spread_scale_float
    };
    let plain = recover(&fixed_config());
    assert!(plain > 0.0);
    let skilled_recovery = recover(&skilled(6, 3));
    assert!((skilled_recovery - 2.0 * plain).abs() < 1e-3);

    // Pistols at `SK_LIGHT_WEAPONS_HANDLING` (light weapons level 3) recoil for 70ms.
    let cm = floor_map(0);
    let recoil = |cfg: &PmoveConfig| {
        let mut ps = armed(2, 8, 24);
        fire_once(&mut ps, &cm, cfg, 2);
        ps.ext.weap_recoil_duration
    };
    let stock = weapon_entry(2).weap_recoil_duration;
    assert_eq!(recoil(&fixed_config()), stock);
    assert_eq!(recoil(&skilled(4, 3)), 70);
}

// Mounted weapon view limits.

#[test]
fn mounted_mg42_clamps_around_the_guns_arcs_not_the_origin() {
    let mut ps = player(Vec3::new(0.0, 0.0, STANDING_Z));
    ps.eflags.insert(EntityFlags::MG42_ACTIVE);
    ps.view_angles = Vec3::new(0.0, 90.0, 0.0);
    ps.ext.harc = 45.0;
    ps.ext.varc = 40.0;
    ps.ext.centerangles = Vec3::new(0.0, 90.0, 0.0);
    let aim = |yaw: f32, pitch: f32| PmoveInput {
        angles: Vec3::new(pitch, yaw, 0.0),
        ..PmoveInput::default()
    };

    // Within the arc: free aim (given enough time for MG42_YAWSPEED).
    let mut inside = ps.clone();
    pm_update_view_angles(&mut inside, &aim(110.0, 10.0), 1.0);
    let view = inside.view_angles;
    assert!((view.y - 110.0).abs() < 0.05, "{view}");
    assert!((view.x - 10.0).abs() < 0.05, "{view}");

    // Outside: clamped to centre +- harc (yaw) and +varc/2 down, -varc up (pitch).
    let mut outside = ps.clone();
    pm_update_view_angles(&mut outside, &aim(170.0, 60.0), 1.0);
    let view = outside.view_angles;
    assert!((view.y - 135.0).abs() < 0.05, "{view}");
    assert!((view.x - 20.0).abs() < 0.05, "{view}");

    // A zero frametime cannot turn a mounted gun at all (the `cg_nopredict` bug).
    let mut frozen_aim = ps.clone();
    pm_update_view_angles(&mut frozen_aim, &aim(110.0, 0.0), 0.0);
    assert!((frozen_aim.view_angles.y - 90.0).abs() < 0.05);

    // Frozen and limbo players keep their view, like `PmoveSingle`.
    for (pm_type, flags) in [
        (PmType::Freeze, PmFlags::empty()),
        (PmType::Normal, PmFlags::LIMBO),
    ] {
        let mut held = ps.clone();
        held.pm_type = pm_type;
        held.pm_flags.insert(flags);
        pm_update_view_angles(&mut held, &aim(110.0, 10.0), 1.0);
        assert_eq!(held.view_angles, ps.view_angles);
    }
}

#[test]
fn ef_crouching_follows_the_crouch_view_height() {
    // `BG_AnimUpdatePlayerStateConditions` (first thing in `PmoveSingle`) sets `EF_CROUCHING`
    // from `viewheight == crouchViewHeight`, so it trails `PMF_DUCKED` by one slice.
    let cm = floor_map(0);
    let cfg = fixed_config();
    let mut ps = player(Vec3::new(0.0, 0.0, STANDING_Z));
    let crouch = |_: i32| PmoveInput {
        up_move: -127,
        ..PmoveInput::default()
    };
    run(&mut ps, &cm, &cfg, 1..=1, crouch);
    assert!(ps.is_crouched());
    assert!(!ps.eflags.contains(EntityFlags::CROUCHING));
    run(&mut ps, &cm, &cfg, 2..=2, crouch);
    assert!(ps.eflags.contains(EntityFlags::CROUCHING));

    // Standing up clears it again.
    run(&mut ps, &cm, &cfg, 3..=4, |_| PmoveInput::default());
    assert!(!ps.is_crouched());
    assert!(!ps.eflags.contains(EntityFlags::CROUCHING));
}

#[test]
fn pmove_fixed_rounds_the_command_time_and_keeps_the_raw_oldcmd() {
    let cfg = fixed_config();
    assert_eq!(pmove_final_time(&cfg, BASE_TIME + 3), BASE_TIME + 8);
    assert_eq!(pmove_final_time(&cfg, BASE_TIME + 8), BASE_TIME + 8);
    let clamped = PmoveConfig {
        pmove_msec: 5,
        ..cfg
    };
    assert_eq!(pmove_final_time(&clamped, BASE_TIME + 3), BASE_TIME + 8);
    let unfixed = PmoveConfig::default();
    assert_eq!(pmove_final_time(&unfixed, BASE_TIME + 3), BASE_TIME + 3);

    let cm = floor_map(0);
    let mut ps = player(Vec3::new(0.0, 0.0, STANDING_Z));
    let mut input = PmoveInput {
        server_time: BASE_TIME + 3,
        angles: Vec3::new(0.0, 10.0, 0.0),
        ..PmoveInput::default()
    };
    pmove(&mut ps, &input, &cm, &cfg);
    assert_eq!(ps.command_time, BASE_TIME + 8);
    // `cg_pmove.oldcmd` is the raw previous usercmd, not the rounded command time.
    assert_eq!(ps.old_cmd, Some((BASE_TIME + 3, input.angles)));

    // A command that rounds onto the current command time runs no slice, but it is still the
    // next command's `oldcmd`; so is a stale one.
    for server_time in [BASE_TIME + 6, BASE_TIME - 20] {
        input.server_time = server_time;
        pmove(&mut ps, &input, &cm, &cfg);
        assert_eq!(ps.command_time, BASE_TIME + 8);
        assert_eq!(ps.old_cmd.map(|(t, _)| t), Some(server_time));
    }
}

#[test]
fn set_mortar_centres_on_the_ground_plane_not_the_view_pitch() {
    // `PM_BeginWeaponChange` derives `mountedWeaponAngles` from `pml.forward`, which
    // `PM_WalkMove` projected onto the ground plane: looking 30 degrees down at flat ground
    // centres the set mortar (WP_MORTAR 34 -> WP_MORTAR_SET 43) level.
    let cm = floor_map(0);
    let cfg = fixed_config();
    let mut ps = armed(34, 1, 10);
    ps.weapons[1] |= 1 << (43 - 32);
    run(&mut ps, &cm, &cfg, 1..=1, |_| PmoveInput {
        angles: Vec3::new(30.0, 0.0, 0.0),
        weapon: 43,
        ..PmoveInput::default()
    });
    assert!(
        (ps.view_angles.x - 30.0).abs() < 0.01,
        "{:?}",
        ps.view_angles
    );
    assert_eq!(ps.next_weapon, 43);
    let mounted = ps.ext.mounted_weapon_angles;
    assert!(
        mounted.x.abs() < 1e-3 && mounted.y.abs() < 1e-3,
        "mounted angles follow the ground, got {mounted:?}"
    );
}

#[test]
fn correct_all_solid_uses_the_pmove_tracemask() {
    // A corpse overlapping a living player's `CONTENTS_BODY` box is not stuck: the dead trace
    // with `MASK_PLAYERSOLID & ~CONTENTS_BODY`, and `PM_CorrectAllSolid` uses `pm->tracemask`.
    let floor = floor_map(0);
    let teammate = DynamicEntityCollider::TempBox {
        entity_num: 2,
        origin: Vec3::new(0.0, 0.0, STANDING_Z),
        mins: Vec3::new(-18.0, -18.0, -24.0),
        maxs: Vec3::new(18.0, 18.0, 48.0),
        contents: CONTENTS_BODY,
    };
    let world = CompositeWorld {
        clipmap: &floor,
        entities: &[teammate],
    };
    let mut ps = player(Vec3::new(0.0, 0.0, STANDING_Z));
    assert!(pm_correct_all_solid(&mut ps, &world, MASK_PLAYERSOLID).is_none());
    let mut ps = player(Vec3::new(0.0, 0.0, STANDING_Z));
    let corrected = pm_correct_all_solid(&mut ps, &world, MASK_PLAYERSOLID & !CONTENTS_BODY);
    assert!(corrected.is_some_and(|t| !t.all_solid), "{corrected:?}");
}

#[test]
fn zero_friction_or_gravity_never_produce_nan_or_phantom_events() {
    let cm = floor_map(0);
    let cfg = fixed_config();

    // `ps->friction == 0` with a zero wish speed (`ps->speed == 0`) while sliding backwards:
    // `PM_Accelerate` would compute `0 * (1 / 0)`.
    let mut ps = player(Vec3::new(0.0, 0.0, STANDING_Z));
    ps.friction = 0.0;
    ps.speed = 0;
    ps.velocity = Vec3::new(-100.0, 0.0, 0.0);
    run(&mut ps, &cm, &cfg, 1..=4, |_| PmoveInput {
        forward_move: 127,
        ..PmoveInput::default()
    });
    assert!(
        ps.velocity.is_finite() && ps.origin.is_finite(),
        "{:?} {:?}",
        ps.velocity,
        ps.origin
    );

    // `ps->gravity == 0`: the landing-time solve in `PM_CrashLand` is `0 / 0`; landing must
    // not raise a footstep or fall event.
    let mut ps = player(Vec3::new(0.0, 0.0, STANDING_Z + 6.0));
    ps.gravity = 0;
    ps.velocity = Vec3::new(0.0, 0.0, -500.0);
    let events = run(&mut ps, &cm, &cfg, 1..=10, |_| PmoveInput::default());
    assert_ne!(ps.ground_entity_num, ENTITYNUM_NONE, "landed");
    assert!(events.is_empty(), "{events:?}");
}

#[test]
fn malformed_bsp_lump_indices_do_not_panic() {
    let mut b = MapBuilder::new();
    let solid = b.shader(0, CONTENTS_SOLID);
    b.add_box(
        Vec3::new(-64.0, -64.0, -64.0),
        Vec3::new(64.0, 64.0, 0.0),
        solid,
    );
    let mut bsp = b.build_bsp();
    // Lump indices past the end of their arrays, as a corrupt or hostile map may carry.
    bsp.brushes.push(BspBrush {
        first_side: 10_000,
        num_sides: 6,
        shader_num: solid,
    });
    for leaf in &mut bsp.leaves {
        leaf.first_leaf_face = 5_000;
        leaf.num_leaf_faces = 3;
    }
    bsp.leaves[0].first_leaf_brush = 9_000;
    bsp.models[0].first_face = 7_000;
    bsp.models[0].num_faces = 2;
    let cm = ClipMap::from_bsp(&bsp);
    let tr = cm.box_trace(
        Vec3::new(0.0, 0.0, 100.0),
        Vec3::new(0.0, 0.0, -100.0),
        Vec3::splat(-1.0),
        Vec3::splat(1.0),
        0,
        MASK_PLAYERSOLID,
    );
    assert!(tr.fraction.is_finite());
}

// Vanilla `etmain` tables and rules.

fn game_config(game: GameProfile) -> PmoveConfig {
    PmoveConfig {
        game,
        ..fixed_config()
    }
}

/// Event lists of every 8ms tick from `ticks`, one list per tick.
fn run_ticks(
    ps: &mut PmovePlayerState,
    cm: &ClipMap,
    cfg: &PmoveConfig,
    ticks: std::ops::RangeInclusive<i32>,
    mut make: impl FnMut(i32) -> PmoveInput,
) -> Vec<Vec<(i32, i32)>> {
    ticks
        .map(|tick| run(ps, cm, cfg, tick..=tick, &mut make))
        .collect()
}

#[test]
fn etmain_weapon_tables_use_the_vanilla_values() {
    let (e, l) = (GameProfile::Etmain, GameProfile::Legacy);
    // MP40 (3), Luger (2), Garand (25): `DELAY_LOW` / `DELAY_PISTOL` are 100 ms on vanilla.
    for weapon in [2, 3, 25, 30, 47] {
        assert_eq!(weapon_entry_for(l, weapon).fire_delay_time, 0, "{weapon}");
        assert_eq!(weapon_entry_for(e, weapon).fire_delay_time, 100, "{weapon}");
    }
    // `DELAY_HW` and the explicit scoped-rifle 0 are unchanged.
    assert_eq!(weapon_entry_for(e, 5).fire_delay_time, 750);
    assert_eq!(weapon_entry_for(e, 41).fire_delay_time, 0);
    assert_eq!(weapon_entry_for(l, 23).reload_time, 1500);
    assert_eq!(weapon_entry_for(e, 23).reload_time, 2500);
    assert_eq!(weapon_entry_for(e, 31).reload_time, 2500);
    assert_eq!(weapon_entry_for(e, 24).max_clip, 8);
    assert_eq!(weapon_entry_for(e, 25).max_clip, 8);
    assert_eq!(weapon_entry_for(l, 25).max_clip, 10);
    assert_eq!(weapon_entry_for(e, 10).cool_rate, 450);
    assert_eq!(
        (
            weapon_entry_for(e, 30).next_shot_time,
            weapon_entry_for(e, 30).cool_rate
        ),
        (66, 300)
    );
    assert_eq!(
        (
            weapon_entry_for(l, 30).next_shot_time,
            weapon_entry_for(l, 30).cool_rate
        ),
        (50, 330)
    );
    assert_eq!(weapon_entry(30), weapon_entry_for(l, 30));

    // The MP40's first shot comes 100 ms after the trigger on etmain.
    let cm = floor_map(0);
    let first_shot = |game| {
        let mut ps = armed(3, 30, 90);
        let ticks = run_ticks(&mut ps, &cm, &game_config(game), 1..=30, |_| PmoveInput {
            buttons: Buttons::ATTACK,
            weapon: 3,
            ..PmoveInput::default()
        });
        ticks.iter().position(|t| shots(t) > 0).map(|i| i + 1)
    };
    assert_eq!(first_shot(l), Some(1));
    // The press sets `weaponDelay = 100`; it runs out on the 13th slice after it.
    assert_eq!(first_shot(e), Some(14));

    // A K98 reload takes 2.5 s on etmain.
    let reload_ticks = |game| {
        let mut ps = armed(23, 0, 20);
        let cfg = game_config(game);
        let mut tick = 0;
        while ps.ammoclip[23] == 0 && tick < 1000 {
            tick += 1;
            run(&mut ps, &cm, &cfg, tick..=tick, |_| PmoveInput {
                weapon: 23,
                ..PmoveInput::default()
            });
        }
        tick
    };
    assert!(reload_ticks(e) - reload_ticks(l) >= 120, "one more second");
}

#[test]
fn etmain_stamina_is_carried_in_pmext_instead_of_reseeded_from_a_stat() {
    let cm = floor_map(0);
    let sprint = |_: i32| PmoveInput {
        buttons: Buttons::SPRINT,
        forward_move: 127,
        ..PmoveInput::default()
    };
    // On vanilla `stats[8]` is `STAT_XP`: a 0 XP player must still sprint.
    let mut ps = player(Vec3::new(0.0, 0.0, STANDING_Z));
    ps.stats[STAT_SPRINTTIME] = 0;
    ps.ext.sprint_time = MAX_SPRINT_TIME as f32;
    run(
        &mut ps,
        &cm,
        &game_config(GameProfile::Etmain),
        1..=50,
        sprint,
    );
    let drained = MAX_SPRINT_TIME as f32 - ps.ext.sprint_time;
    assert!((1900.0..=2100.0).contains(&drained), "{drained}");
    assert_eq!(ps.stats[STAT_SPRINTTIME], ps.ext.sprint_time as i32);
    assert!(
        ps.velocity.truncate().length() > 300.0,
        "sprinting, {:?}",
        ps.velocity
    );

    // ET:Legacy keeps re-seeding from the server's stat.
    let mut ps = player(Vec3::new(0.0, 0.0, STANDING_Z));
    ps.stats[STAT_SPRINTTIME] = 0;
    ps.ext.sprint_time = MAX_SPRINT_TIME as f32;
    run(
        &mut ps,
        &cm,
        &game_config(GameProfile::Legacy),
        1..=1,
        sprint,
    );
    assert!(
        ps.stats[STAT_SPRINTTIME] < 50,
        "{}",
        ps.stats[STAT_SPRINTTIME]
    );
}

#[test]
fn etmain_skips_the_legacy_only_pmove_rules() {
    let cm = floor_map(0);
    let (e, l) = (GameProfile::Etmain, GameProfile::Legacy);

    // Running with a scoped K43 (41, alt 31): ET:Legacy unscopes, vanilla keeps the scope and
    // lets the player sprint with it.
    let scoped = |game| {
        let mut ps = armed(41, 10, 20);
        give(&mut ps, 31);
        ps.ammoclip[31] = 10;
        ps.ext.sprint_time = MAX_SPRINT_TIME as f32;
        ps.velocity = Vec3::new(200.0, 0.0, 0.0);
        let cfg = game_config(game);
        // One slice: `PM_Sprint` runs before `PM_Weapon` finishes the unscope.
        run(&mut ps, &cm, &cfg, 1..=1, |_| PmoveInput {
            buttons: Buttons::SPRINT,
            forward_move: 127,
            weapon: 41,
            ..PmoveInput::default()
        });
        ps
    };
    let ps = scoped(l);
    assert_eq!(ps.next_weapon, 31, "ET:Legacy unscopes while running");
    assert_eq!(ps.forced_weapon_select.map(|f| f.weapon), Some(31));
    assert_eq!(
        ps.stats[STAT_SPRINTTIME], MAX_SPRINT_TIME,
        "no sprint scoped"
    );
    let ps = scoped(e);
    assert_eq!(ps.weapon, 41);
    assert_eq!(ps.forced_weapon_select, None);
    assert_ne!(ps.weaponstate, WeaponState::Dropping as i32);
    assert!(
        ps.stats[STAT_SPRINTTIME] < MAX_SPRINT_TIME,
        "vanilla sprints scoped"
    );

    // +activate + lean: an ET:Legacy strafe, a plain lean on vanilla.
    let lean = |game| {
        let mut ps = player(Vec3::new(0.0, 0.0, STANDING_Z));
        run(&mut ps, &cm, &game_config(game), 1..=20, |_| PmoveInput {
            buttons: Buttons::ACTIVATE,
            wbuttons: WButtons::LEANRIGHT,
            ..PmoveInput::default()
        });
        ps
    };
    let ps = lean(l);
    assert!(ps.velocity.y < -10.0 && ps.leanf == 0.0, "{ps:?}");
    let ps = lean(e);
    assert!(ps.leanf > 0.0 && ps.velocity.y == 0.0, "{ps:?}");

    // Vanilla runs `PM_Weapon` before `PM_Footsteps`: a slice with both events stores the shot
    // first.
    let order = |game| {
        let mut ps = armed(3, 30, 90);
        let ticks = run_ticks(&mut ps, &cm, &game_config(game), 1..=1500, |_| PmoveInput {
            buttons: Buttons::ATTACK,
            forward_move: 127,
            weapon: 3,
            ..PmoveInput::default()
        });
        let both = ticks
            .into_iter()
            .find(|t| shots(t) > 0 && count(t, EV_FOOTSTEP) > 0)
            .expect("a slice with a footstep and a shot");
        both.iter().position(|(ev, _)| *ev == EV_FOOTSTEP).unwrap()
            < both
                .iter()
                .position(|(ev, _)| *ev == EV_FIRE_WEAPON || *ev == EV_FIRE_WEAPON_LASTSHOT)
                .unwrap()
    };
    assert!(order(l), "ET:Legacy: footstep first");
    assert!(!order(e), "vanilla: shot first");

    // `PM_AdjustAimSpreadScale` once per command on vanilla, before every slice on ET:Legacy.
    let spread = |game| {
        let mut ps = armed(3, 30, 90);
        ps.old_cmd = Some((BASE_TIME, Vec3::ZERO));
        let cfg = game_config(game);
        let input = PmoveInput {
            server_time: BASE_TIME + 24,
            weapon: 3,
            angles: Vec3::new(0.0, 20.0, 0.0),
            ..PmoveInput::default()
        };
        let mut once = ps.clone();
        let mut whole = input;
        whole.server_time = pmove_final_time(&cfg, input.server_time);
        pm_adjust_aim_spread_scale(&mut once, &whole, &cfg);
        pmove(&mut ps, &input, &cm, &cfg);
        (ps.aim_spread_scale_float, once.aim_spread_scale_float)
    };
    let (etmain, once) = spread(e);
    assert_eq!(etmain, once);
    let (legacy, _) = spread(l);
    assert!(
        legacy > etmain,
        "three slices grow faster: {legacy} vs {etmain}"
    );
}

#[test]
fn etmain_prone_checks_the_body_in_place_unsets_the_mg_and_unscopes_crawling() {
    let (e, l) = (GameProfile::Etmain, GameProfile::Legacy);

    // Legs 2 units into a wall: ET:Legacy pushes the player clear, vanilla refuses in place.
    let cm = corridor(-34.0, None);
    let mut ps = player(Vec3::new(0.0, 0.0, STANDING_Z));
    go_prone(&mut ps, &cm, &game_config(e));
    assert!(!ps.is_prone());
    assert_eq!(ps.origin.x, 0.0);
    let mut ps = player(Vec3::new(0.0, 0.0, STANDING_Z));
    go_prone(&mut ps, &cm, &game_config(l));
    assert!(ps.is_prone() && ps.origin.x > 2.5);
    // Room behind: both go prone in place.
    let cm = corridor(-40.0, None);
    let mut ps = player(Vec3::new(0.0, 0.0, STANDING_Z));
    go_prone(&mut ps, &cm, &game_config(e));
    assert!(ps.is_prone() && ps.origin.x == 0.0);

    let cm = floor_map(0);
    let pml = PmoveLocals {
        msec: 8,
        frametime: 0.008,
        forward: Vec3::X,
        right: -Vec3::Y,
        ..PmoveLocals::default()
    };
    let prone = |weapon: i32, alt: i32| {
        let mut ps = armed(weapon, 10, 100);
        give(&mut ps, alt);
        ps.eflags.insert(EntityFlags::PRONE);
        ps.pm_flags.insert(PmFlags::DUCKED);
        ps.ext.prone_time = BASE_TIME - 5000;
        ps
    };
    // Standing up from a set MG42 (47 -> 30) unsets it inside `PM_CheckProne` on vanilla.
    for (game, unset) in [(e, true), (l, false)] {
        let mut ps = prone(47, 30);
        let input = PmoveInput {
            server_time: BASE_TIME + 8,
            up_move: 127,
            weapon: 47,
            ..PmoveInput::default()
        };
        let cfg = game_config(game);
        assert!(!pm_check_prone(
            &mut ps,
            &input,
            &cm,
            &cfg,
            &pml,
            MASK_PLAYERSOLID
        ));
        assert_eq!(ps.next_weapon == 30, unset, "{game:?}");
    }
    // Crawling with a scoped K43 (41 -> 31) unscopes on vanilla.
    for (game, unscoped) in [(e, true), (l, false)] {
        let mut ps = prone(41, 31);
        ps.velocity = Vec3::new(60.0, 0.0, 0.0);
        let input = PmoveInput {
            server_time: BASE_TIME + 8,
            forward_move: 127,
            weapon: 41,
            ..PmoveInput::default()
        };
        let cfg = game_config(game);
        assert!(pm_check_prone(
            &mut ps,
            &input,
            &cm,
            &cfg,
            &pml,
            MASK_PLAYERSOLID
        ));
        assert!(ps.eflags.contains(EntityFlags::PRONE_MOVING));
        assert_eq!(ps.next_weapon == 31, unscoped, "{game:?}");
    }
}

/// Vanilla `PM_CheckJump` raises `EV_JUMP`; ET:Legacy dropped the event.
#[test]
fn etmain_jump_raises_ev_jump() {
    let cm = floor_map(0);
    for (game, jumps) in [(GameProfile::Etmain, 1), (GameProfile::Legacy, 0)] {
        let mut ps = player(Vec3::new(0.0, 0.0, STANDING_Z));
        let events = run(&mut ps, &cm, &game_config(game), 1..=10, |tick| {
            PmoveInput {
                up_move: if tick == 2 { 127 } else { 0 },
                ..PmoveInput::default()
            }
        });
        assert_eq!(count(&events, EV_JUMP), jumps, "{game:?} {events:?}");
        assert!(ps.velocity.z != 0.0 || ps.ground_entity_num == ENTITYNUM_NONE);
    }
}

/// Vanilla truncates `ps->bobCycle` to an integer every slice, so footsteps come later
/// than with ET:Legacy's carried fraction; vanilla prone bobs slowly (and silently) right away.
#[test]
fn etmain_bob_cycle_drops_the_fraction_every_slice() {
    let cm = floor_map(0);
    let run_steps = |game| {
        let mut ps = player(Vec3::new(0.0, 0.0, STANDING_Z));
        let events = run(&mut ps, &cm, &game_config(game), 1..=1000, |_| PmoveInput {
            forward_move: 127,
            ..PmoveInput::default()
        });
        (count(&events, EV_FOOTSTEP), ps)
    };
    let (vanilla_steps, ps) = run_steps(GameProfile::Etmain);
    assert_eq!(ps.ext.bob_cycle, ps.bob_cycle as f32, "no fraction carried");
    let (legacy_steps, _) = run_steps(GameProfile::Legacy);
    // 8 ms slices: 0.4 * 8 = 3.2 per slice; vanilla advances 3.
    assert!(
        vanilla_steps < legacy_steps,
        "vanilla {vanilla_steps} vs legacy {legacy_steps}"
    );

    let mut ps = player(Vec3::new(0.0, 0.0, STANDING_Z));
    ps.ground_entity_num = 1022; // ENTITYNUM_WORLD
    ps.bob_cycle = 10;
    let input = PmoveInput {
        server_time: BASE_TIME + 8,
        forward_move: 127,
        ..PmoveInput::default()
    };
    let pml = PmoveLocals {
        msec: 8,
        ..PmoveLocals::default()
    };
    let ground = GroundState::default();
    let mut vanilla = ps.clone();
    etgold_physics::pm_footsteps(
        &mut vanilla,
        &input,
        &pml,
        &ground,
        &game_config(GameProfile::Etmain),
    );
    assert_eq!(vanilla.bob_cycle, 13);
    // Just gone prone (inside ET:Legacy's extended prone time): vanilla bobs prone (0.2).
    ps.eflags.insert(EntityFlags::PRONE);
    ps.ext.prone_time = BASE_TIME;
    ps.ext.extend_prone_time = 1000;
    let mut vanilla = ps.clone();
    etgold_physics::pm_footsteps(
        &mut vanilla,
        &input,
        &pml,
        &ground,
        &game_config(GameProfile::Etmain),
    );
    assert_eq!(vanilla.bob_cycle, 11);
    let mut legacy = ps;
    etgold_physics::pm_footsteps(
        &mut legacy,
        &input,
        &pml,
        &ground,
        &game_config(GameProfile::Legacy),
    );
    assert_eq!(
        legacy.bob_cycle, 13,
        "ET:Legacy runs until the prone settles"
    );
}

/// Vanilla's predicted breath lives in `pmext->airleft`; it is mirrored into the internal
/// `stats[STAT_AIRLEFT]` slot for the HUD.
#[test]
fn etmain_breath_is_mirrored_into_the_airleft_stat() {
    let mut b = MapBuilder::new();
    let floor = b.shader(0, CONTENTS_SOLID);
    let water = b.shader(0, CONTENTS_WATER);
    b.add_box(
        Vec3::new(-2048.0, -2048.0, -64.0),
        Vec3::new(2048.0, 2048.0, 0.0),
        floor,
    );
    b.add_box(
        Vec3::new(-2048.0, -2048.0, 0.0),
        Vec3::new(2048.0, 2048.0, 200.0),
        water,
    );
    let cm = b.build();
    let cfg = game_config(GameProfile::Etmain);
    let mut ps = player(Vec3::new(0.0, 0.0, 100.0));
    ps.ground_entity_num = ENTITYNUM_NONE;
    // The snapshot (normalized) always shows a full breath on vanilla.
    ps.stats[STAT_AIRLEFT] = 12_000;
    run(&mut ps, &cm, &cfg, 1..=250, |_| PmoveInput::default());
    assert!(ps.ext.air_left < 12_000, "{}", ps.ext.air_left);
    assert_eq!(ps.stats[STAT_AIRLEFT], ps.ext.air_left);
}

/// Vanilla's crawl unscope happens when the crawl starts and also moves
/// `cg.weaponSelect`, so the next usercmds do not switch straight back to the scope.
#[test]
fn etmain_crawl_unscope_records_the_weapon_select() {
    let cm = floor_map(0);
    let pml = PmoveLocals {
        msec: 8,
        frametime: 0.008,
        forward: Vec3::X,
        right: -Vec3::Y,
        ..PmoveLocals::default()
    };
    let mut ps = armed(41, 10, 100);
    give(&mut ps, 31);
    ps.eflags.insert(EntityFlags::PRONE);
    ps.pm_flags.insert(PmFlags::DUCKED);
    ps.ext.prone_time = BASE_TIME - 5000;
    ps.velocity = Vec3::new(60.0, 0.0, 0.0);
    let input = PmoveInput {
        server_time: BASE_TIME + 8,
        forward_move: 127,
        weapon: 41,
        ..PmoveInput::default()
    };
    let cfg = game_config(GameProfile::Etmain);
    assert!(pm_check_prone(
        &mut ps,
        &input,
        &cm,
        &cfg,
        &pml,
        MASK_PLAYERSOLID
    ));
    assert_eq!(
        ps.forced_weapon_select,
        Some(ForcedWeaponSelect {
            weapon: 31,
            during_firing: None
        })
    );
    // Already crawling: no second switch.
    ps.forced_weapon_select = None;
    assert!(pm_check_prone(
        &mut ps,
        &input,
        &cm,
        &cfg,
        &pml,
        MASK_PLAYERSOLID
    ));
    assert_eq!(ps.forced_weapon_select, None);
}

#[test]
fn etmain_one_shot_weapons_raise_noammo_before_firing_and_keep_rifle_grenades() {
    let cm = floor_map(0);
    let cfg = game_config(GameProfile::Etmain);

    // Panzerfaust: `EV_NOAMMO` comes before the shot, the weapon and rockets are kept.
    let mut ps = armed(2, 8, 24);
    give(&mut ps, 5);
    ps.weapon = 5;
    ps.ammoclip[5] = 1;
    ps.ammo[5] = 3;
    let events = fire_once(&mut ps, &cm, &cfg, 5);
    let noammo = events.iter().position(|(e, _)| *e == EV_NOAMMO);
    let shot = events
        .iter()
        .position(|(e, _)| *e == EV_FIRE_WEAPON || *e == EV_FIRE_WEAPON_LASTSHOT);
    assert!(noammo.is_some() && noammo < shot, "{events:?}");
    assert!(owns_weapon(ps.weapons, 5));

    // Rifle grenades are not one-shot on vanilla: no forced switch back to the rifle.
    let mut ps = armed(2, 8, 24);
    give(&mut ps, 37);
    give(&mut ps, 23);
    ps.weapon = 37;
    ps.ammoclip[37] = 1;
    ps.ammo[37] = 3;
    let events = fire_once(&mut ps, &cm, &cfg, 37);
    assert_eq!(shots(&events), 1, "{events:?}");
    assert_eq!(count(&events, EV_NOAMMO), 0, "{events:?}");
    assert_ne!(ps.next_weapon, 23);

    // The last grenade still removes the weapon.
    let mut ps = armed(4, 1, 0);
    run(&mut ps, &cm, &cfg, 1..=40, |_| PmoveInput {
        buttons: Buttons::ATTACK,
        weapon: 4,
        ..PmoveInput::default()
    });
    let release = run(&mut ps, &cm, &cfg, 41..=120, |_| PmoveInput {
        weapon: 4,
        ..PmoveInput::default()
    });
    assert_eq!(shots(&release), 1, "{release:?}");
    assert_eq!(count(&release, EV_NOAMMO), 1, "{release:?}");
    assert!(!owns_weapon(ps.weapons, 4));
}

#[test]
fn forced_weapon_switches_report_the_cgame_weapon_select() {
    let cm = floor_map(0);
    for game in [GameProfile::Etmain, GameProfile::Legacy] {
        let cfg = game_config(game);
        // A set MG42 (47) without prone drops back to the MG42 (30).
        let mut ps = armed(47, 150, 300);
        give(&mut ps, 30);
        run(&mut ps, &cm, &cfg, 1..=1, |_| PmoveInput {
            weapon: 47,
            ..PmoveInput::default()
        });
        assert_eq!(
            ps.forced_weapon_select,
            Some(ForcedWeaponSelect {
                weapon: 30,
                during_firing: Some(false)
            }),
            "{game:?}"
        );
        assert_eq!(ps.next_weapon, 30);

        // An empty satchel detonator (28) switches to the satchel (27).
        let mut ps = armed(28, 0, 0);
        give(&mut ps, 27);
        run(&mut ps, &cm, &cfg, 1..=1, |_| PmoveInput {
            weapon: 28,
            ..PmoveInput::default()
        });
        assert_eq!(ps.forced_weapon_select.map(|f| f.weapon), Some(27));
    }
    // Standing still with a scope: nothing forced.
    let mut ps = armed(41, 10, 20);
    give(&mut ps, 31);
    run(
        &mut ps,
        &cm,
        &game_config(GameProfile::Legacy),
        1..=1,
        |_| PmoveInput {
            weapon: 41,
            ..PmoveInput::default()
        },
    );
    assert_eq!(ps.forced_weapon_select, None);
}

#[test]
fn slick_knockback_pushes_along_the_movement_forward_vector() {
    // Panzerfaust (knockback 32000 / 200 = 160 u/s) fired on ice while looking 30 degrees up:
    // the push follows `pml.forward` (flattened by `PM_WalkMove`), not the view.
    let mut ps = armed(5, 1, 3);
    ps.view_angles = Vec3::new(-30.0, 0.0, 0.0);
    ps.weaponstate = WeaponState::Firing as i32;
    ps.weapon_delay = 8;
    let input = PmoveInput {
        server_time: BASE_TIME + 8,
        buttons: Buttons::ATTACK,
        weapon: 5,
        ..PmoveInput::default()
    };
    let pml = PmoveLocals {
        msec: 8,
        frametime: 0.008,
        forward: Vec3::X,
        right: -Vec3::Y,
        ..PmoveLocals::default()
    };
    let mut ground = GroundState {
        ground_plane: true,
        walking: true,
        ..GroundState::default()
    };
    ground.trace.surface_flags = SURF_SLICK;
    ground.trace.plane_normal = Vec3::Z;
    pm_weapon(&mut ps, &input, &PmoveConfig::default(), &pml, &ground);
    assert!(
        (ps.velocity - Vec3::new(-160.0, 0.0, 0.0)).length() < 1e-3,
        "{:?}",
        ps.velocity
    );
    assert!(ps.pm_flags.contains(PmFlags::TIME_KNOCKBACK));
}

#[test]
fn mod_profiles_keep_the_stock_ground_jump_delay() {
    // Mod double-jump (`g_misc & 32`) is an in-air jump whose exact rules are not yet verified
    // (#248), so prediction must not invent a boosted ground re-jump that bypasses the delay.
    let cm = floor_map(0);
    for profile in [
        GameProfile::Etpro,
        GameProfile::Jaymod,
        GameProfile::Silent,
        GameProfile::Nitmod,
    ] {
        let cfg = game_config(profile);
        let mut ps = player(Vec3::new(0.0, 0.0, STANDING_Z));
        ps.ext.jump_time = BASE_TIME;
        ps.command_time = BASE_TIME + 392;
        let input = PmoveInput {
            server_time: BASE_TIME + 400,
            up_move: 127,
            ..PmoveInput::default()
        };
        pmove(&mut ps, &input, &cm, &cfg);
        assert!(
            ps.velocity.z <= 0.0,
            "{profile:?} must honor jump_delay_ms, got {}",
            ps.velocity.z
        );
    }
}

#[test]
fn mod_weapon_tables_expose_custom_weapons_only_for_supporting_mods() {
    use etgold_physics::{
        WP_MOD_POISON_SYRINGE, WP_MOD_PPSH, WP_MOD_SHOTGUN, WP_MOD_TRIPMINE, is_valid_weapon_for,
        weapon_entry_for,
    };

    assert!(is_valid_weapon_for(GameProfile::Jaymod, WP_MOD_SHOTGUN));
    assert!(!is_valid_weapon_for(GameProfile::Silent, WP_MOD_SHOTGUN));
    assert!(!is_valid_weapon_for(GameProfile::Legacy, WP_MOD_SHOTGUN));
    assert_eq!(
        weapon_entry_for(GameProfile::Jaymod, WP_MOD_SHOTGUN).max_clip,
        6
    );

    assert!(is_valid_weapon_for(GameProfile::Silent, WP_MOD_PPSH));
    assert_eq!(
        weapon_entry_for(GameProfile::Silent, WP_MOD_PPSH).max_clip,
        71
    );

    assert!(is_valid_weapon_for(GameProfile::Nitmod, WP_MOD_TRIPMINE));
    assert!(is_valid_weapon_for(
        GameProfile::Nitmod,
        WP_MOD_POISON_SYRINGE
    ));
}

#[test]
fn etjump_rapid_rejump_surface_stamina_and_prone_rules_match_3_7_1() {
    let normal_floor = floor_map(0);
    let nodelay_floor = floor_map(SURF_NOJUMPDELAY);
    let mut cfg = PmoveConfig {
        game: GameProfile::Etjump,
        etjump_surface_jump_delay: true,
        ..fixed_config()
    };

    let jump_input = |server_time: i32| PmoveInput {
        server_time,
        up_move: 127,
        ..PmoveInput::default()
    };

    // Normal floor blocks a rapid rejump (< 850 ms), while `SURF_NOJUMPDELAY` allows it without
    // deducting 2500 sprint stamina and refreshes `pmext.jump_time`.
    let mut ps_normal = player(Vec3::new(0.0, 0.0, STANDING_Z));
    ps_normal.ext.jump_time = BASE_TIME;
    ps_normal.command_time = BASE_TIME + 704;
    pmove(
        &mut ps_normal,
        &jump_input(BASE_TIME + 712),
        &normal_floor,
        &cfg,
    );
    assert!(ps_normal.velocity.z <= 0.0);

    let mut ps_pad = player(Vec3::new(0.0, 0.0, STANDING_Z));
    ps_pad.ext.jump_time = BASE_TIME;
    ps_pad.ext.sprint_time = MAX_SPRINT_TIME as f32;
    ps_pad.command_time = BASE_TIME + 704;
    pmove(
        &mut ps_pad,
        &jump_input(BASE_TIME + 712),
        &nodelay_floor,
        &cfg,
    );
    assert!(ps_pad.velocity.z > 200.0);
    assert_eq!(ps_pad.ext.jump_time, BASE_TIME + 712);
    assert_eq!(ps_pad.ext.sprint_time, MAX_SPRINT_TIME as f32);

    // `jump_delay_bug` (`solstice` / `stonehalls2`) leaves `pmext.jump_time` unchanged < 850 ms.
    cfg.jump_delay_bug = true;
    let mut ps_bug = player(Vec3::new(0.0, 0.0, STANDING_Z));
    ps_bug.ext.jump_time = BASE_TIME;
    ps_bug.ext.sprint_time = MAX_SPRINT_TIME as f32;
    ps_bug.command_time = BASE_TIME + 704;
    pmove(
        &mut ps_bug,
        &jump_input(BASE_TIME + 712),
        &nodelay_floor,
        &cfg,
    );
    assert!(ps_bug.velocity.z > 200.0);
    assert_eq!(ps_bug.ext.jump_time, BASE_TIME);
    assert_eq!(ps_bug.ext.sprint_time, MAX_SPRINT_TIME as f32);
    cfg.jump_delay_bug = false;

    // `worldspawn_no_jump_delay` inverts the rule: normal floors allow rapid rejumps and
    // `SURF_NOJUMPDELAY` enforces the 850 ms delay.
    cfg.worldspawn_no_jump_delay = true;
    let mut ps_inv_normal = player(Vec3::new(0.0, 0.0, STANDING_Z));
    ps_inv_normal.ext.jump_time = BASE_TIME;
    ps_inv_normal.command_time = BASE_TIME + 704;
    pmove(
        &mut ps_inv_normal,
        &jump_input(BASE_TIME + 712),
        &normal_floor,
        &cfg,
    );
    assert!(ps_inv_normal.velocity.z > 200.0);

    let mut ps_inv_pad = player(Vec3::new(0.0, 0.0, STANDING_Z));
    ps_inv_pad.ext.jump_time = BASE_TIME;
    ps_inv_pad.command_time = BASE_TIME + 704;
    pmove(
        &mut ps_inv_pad,
        &jump_input(BASE_TIME + 712),
        &nodelay_floor,
        &cfg,
    );
    assert!(ps_inv_pad.velocity.z <= 0.0);

    // Standing up from prone (`prone_time = -stand_time`, `jump_time = stand_time - 650`) still
    // enforces the 200 ms post-prone jump block even on a no-jump-delay surface.
    let mut ps_prone = player(Vec3::new(0.0, 0.0, STANDING_Z));
    ps_prone.ext.prone_time = -BASE_TIME;
    ps_prone.ext.jump_time = BASE_TIME - PRONE_JUMP_DELAY_TIME;
    ps_prone.command_time = BASE_TIME + 92;
    pmove(
        &mut ps_prone,
        &jump_input(BASE_TIME + 100),
        &normal_floor,
        &cfg,
    );
    assert!(ps_prone.velocity.z <= 0.0);

    // Once the remaining 200 ms elapses (`850 ms` since `jump_time`), jumping succeeds and drains
    // the standard 2500 sprint stamina.
    let after_prone = BASE_TIME + (PM_JUMP_DELAY - PRONE_JUMP_DELAY_TIME);
    ps_prone.command_time = after_prone - 8;
    ps_prone.ext.sprint_time = MAX_SPRINT_TIME as f32;
    pmove(&mut ps_prone, &jump_input(after_prone), &normal_floor, &cfg);
    assert!(ps_prone.velocity.z > 200.0);
    // PM_Sprint runs after the jump and restores 1000 units/s above 5000 stamina.
    assert_eq!(
        ps_prone.ext.sprint_time,
        (MAX_SPRINT_TIME - 2500 + 8) as f32
    );
}
