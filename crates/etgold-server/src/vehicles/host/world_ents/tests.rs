use std::collections::HashMap;

use etgold_bsp::{
    EGW_FORMAT_VERSION, EgwBrushPlane, EgwCollisionBrush, EgwInlineModel, EgwManifest, EgwSunLight,
};
use etgold_net::{PlayerState, TrajectoryType, UserCmd};
use etgold_physics::egw_collision::EgwCollisionWorld;
use etgold_physics::{
    CONTENTS_SOLID, CollisionWorld, ENTITYNUM_NONE, LinkedEntity, MASK_SOLID, PmovePlayerState,
    TraceResult,
};
use glam::Vec3;

use super::movers::MoverState;
use super::parse::{
    HURT_DEFAULT_DAMAGE, HURT_DEFAULT_SOUND, MAX_QPATH, SPEAKER_ACTIVATOR, SPEAKER_LOOPED_ON,
    SPEAKER_NO_PVS, SpeakerDef, parse_world_entities, sanitize_sound_path,
};
use super::*;
use crate::game_abi::GameEngineBridge;
use crate::vehicles::combat::{Blast, DamageCause};
use crate::vehicles::ordnance::OrdnanceState;
use crate::vehicles::ordnance::means_of_death::{MOD_DYNAMITE, MOD_MP40, MOD_SATCHEL};
use crate::vehicles::player::NativePlayer;
use crate::vehicles::vehicle_state::VEHICLE_ENTITY_BASE;

fn host_with_pool() -> NativeVehicleGameHost {
    let mut host = NativeVehicleGameHost::new();
    host.ordnance = OrdnanceState::new(VEHICLE_ENTITY_BASE, 0);
    host
}

const ENTS: &str = r#"
{
"classname" "worldspawn"
}
{
"classname" "target_speaker"
"origin" "0 0 64"
"noise" "sound/world/wind.wav"
"spawnflags" "5"
"wait" "0"
"random" "0"
}
{
"classname" "target_speaker"
"origin" "10 20 30"
"noise" "sound/world/bird.wav"
"wait" "2.5"
"random" "1"
"radius" "800"
"volume" "0"
}
{
"classname" "target_speaker"
"origin" "1 2 3"
}
{
"classname" "trigger_hurt"
"dmg" "999"
"spawnflags" "12"
"model" "*1"
}
{
"classname" "trigger_hurt"
"model" "*7"
}
{
"classname" "trigger_hurt"
"spawnflags" "17"
"model" "*2"
}
{
"classname" "target_location"
"origin" "100 0 0"
"message" "Bridge"
}
{
"classname" "target_location"
"origin" "-500 0 0"
"message" "Depot"
}
{
"classname" "target_location"
"origin" "0 0 0"
}
"#;

struct MiniBridge {
    script: Option<&'static str>,
    world: EgwCollisionWorld,
    configstrings: HashMap<u16, String>,
    gamestate: String,
}

impl MiniBridge {
    fn new(world: EgwCollisionWorld) -> Self {
        Self {
            world,
            script: None,
            configstrings: HashMap::new(),
            gamestate: String::new(),
        }
    }
}

impl GameEngineBridge for MiniBridge {
    fn print(&mut self, _text: &str) {}
    fn error(&mut self, _text: &str) {}
    fn milliseconds(&self) -> i32 {
        0
    }
    fn cvar_set(&mut self, name: &str, value: &str) {
        if name == "gamestate" {
            self.gamestate = value.into();
        }
    }
    fn cvar_integer(&self, _name: &str) -> i32 {
        0
    }
    fn cvar_string(&self, name: &str) -> String {
        match name {
            "gamestate" => self.gamestate.clone(),
            "mapname" if self.script.is_some() => "fixture".into(),
            _ => String::new(),
        }
    }
    fn argc(&self) -> usize {
        0
    }
    fn argv(&self, _index: usize) -> String {
        String::new()
    }
    fn send_console_command(&mut self, _exec_when: i32, _text: &str) {}
    fn drop_client(&mut self, _client_num: i32, _reason: &str) {}
    fn send_server_command(&mut self, _client_num: i32, _text: &str) {}
    fn set_configstring(&mut self, index: u16, value: &str) {
        self.configstrings.insert(index, value.to_owned());
    }
    fn get_configstring(&self, index: u16) -> String {
        self.configstrings.get(&index).cloned().unwrap_or_default()
    }
    fn get_userinfo(&self, _client_num: i32) -> String {
        String::new()
    }
    fn set_userinfo(&mut self, _client_num: i32, _value: &str) {}
    fn get_serverinfo(&self) -> String {
        String::new()
    }
    fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        pass_entity_num: i32,
        content_mask: u32,
        capsule: bool,
    ) -> TraceResult {
        self.world.trace_world_and_entities(
            start,
            end,
            mins,
            maxs,
            pass_entity_num,
            content_mask,
            capsule,
        )
    }
    fn point_contents(&self, point: Vec3, pass_entity_num: i32) -> u32 {
        self.world
            .point_contents_world_and_entities(point, pass_entity_num)
    }
    fn in_pvs(&self, p1: Vec3, p2: Vec3) -> bool {
        self.world.in_pvs(p1, p2)
    }
    fn in_pvs_ignore_portals(&self, p1: Vec3, p2: Vec3) -> bool {
        self.world.in_pvs_ignore_portals(p1, p2)
    }
    fn adjust_area_portal_state(&mut self, _area1: i32, _area2: i32, _open: bool) {}
    fn areas_connected(&self, area1: i32, area2: i32) -> bool {
        self.world.areas_connected(area1, area2)
    }
    fn entities_in_box(&self, mins: Vec3, maxs: Vec3, max_count: usize) -> Vec<i32> {
        self.world.entities_in_box(mins, maxs, max_count)
    }
    fn get_usercmd(&self, _client_num: i32) -> UserCmd {
        UserCmd::default()
    }
    fn next_entity_token(&mut self) -> Option<String> {
        None
    }
    fn fs_get_file_list(&self, _dir: &str, _ext: &str) -> Vec<String> {
        Vec::new()
    }
    fn fs_open_read(&mut self, path: &str) -> Option<(i32, i32)> {
        let script = self.script?;
        (path == "maps/fixture.script").then_some((1, script.len() as i32))
    }
    fn fs_read(&mut self, _handle: i32, len: usize) -> Vec<u8> {
        self.script.unwrap_or_default().bytes().take(len).collect()
    }
    fn fs_close(&mut self, _handle: i32) {}
    fn link_entity(&mut self, entity: LinkedEntity) {
        self.world.link_entity(entity);
    }
    fn unlink_entity(&mut self, entity_num: i32) {
        self.world.unlink_entity(entity_num);
    }
    fn collision_world(&self) -> &dyn CollisionWorld {
        &self.world
    }
    fn fatal_error(&self) -> Option<&str> {
        None
    }
}

fn box_brush(mins: [f32; 3], maxs: [f32; 3]) -> EgwCollisionBrush {
    EgwCollisionBrush {
        mins,
        maxs,
        contents: CONTENTS_SOLID,
        planes: vec![
            EgwBrushPlane {
                normal: [1.0, 0.0, 0.0],
                dist: maxs[0],
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [-1.0, 0.0, 0.0],
                dist: -mins[0],
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [0.0, 1.0, 0.0],
                dist: maxs[1],
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [0.0, -1.0, 0.0],
                dist: -mins[1],
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [0.0, 0.0, 1.0],
                dist: maxs[2],
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [0.0, 0.0, -1.0],
                dist: -mins[2],
                surface_flags: 0,
            },
        ],
    }
}

fn inline_box_model(mins: [f32; 3], maxs: [f32; 3]) -> EgwInlineModel {
    EgwInlineModel {
        mins,
        maxs,
        brushes: vec![box_brush(mins, maxs)],
    }
}

fn world_with_models(
    world_brushes: Vec<EgwCollisionBrush>,
    inline_models: Vec<EgwInlineModel>,
    entity_string: &str,
) -> EgwCollisionWorld {
    let manifest = EgwManifest {
        version: EGW_FORMAT_VERSION,
        name: "world_ents_test".to_owned(),
        world_mins: [-2048.0; 3],
        world_maxs: [2048.0; 3],
        navmesh_path: None,
        grass_mask_path: None,
        entity_string: entity_string.to_owned(),
        territory_links: Vec::new(),
        interior_lightmaps: Vec::new(),
        sun: EgwSunLight::default(),
        probe_volume: None,
        command_map: None,
        tiles: Vec::new(),
        instances: Vec::new(),
        collision_brushes: world_brushes,
        inline_models,
        portal_areas: Vec::new(),
        bsp_prefabs: Vec::new(),
        territories: Vec::new(),
        materials: Vec::new(),
        grass_layers: Vec::new(),
    };
    EgwCollisionWorld::from_manifest(&manifest, Vec::new())
}

fn player(origin: Vec3, team: EntityTeam, pitch: f32) -> NativePlayer {
    player_with_yaw(origin, team, pitch, 0.0)
}

fn player_with_yaw(origin: Vec3, team: EntityTeam, pitch: f32, yaw: f32) -> NativePlayer {
    let pm_ps = PmovePlayerState {
        origin,
        view_angles: Vec3::new(pitch, yaw, 0.0),
        view_height: 40,
        mins: STAND_MINS,
        maxs: STAND_MAXS,
        ..Default::default()
    };
    let wire_ps = PlayerState {
        origin,
        ..Default::default()
    };
    let mut p = NativePlayer::new(pm_ps, wire_ps, team, 0, Vec3::ZERO);
    p.health = 100;
    p
}

#[test]
fn parses_speakers_hurts_and_locations_with_et_defaults() {
    let parsed = parse_world_entities(ENTS, 3, &Default::default());
    assert_eq!(
        parsed.speakers.len(),
        2,
        "a speaker without noise is dropped"
    );
    let wind = &parsed.speakers[0];
    assert_eq!(wind.noise, "sound/world/wind.wav");
    assert_eq!(wind.spawnflags, 5);
    assert_eq!(wind.volume, 255);
    let bird = &parsed.speakers[1];
    assert_eq!((bird.radius, bird.volume), (800, 255), "volume 0 means 255");

    assert_eq!(
        parsed.hurts.len(),
        2,
        "*7 is not an inline model of this world"
    );
    assert_eq!(parsed.hurts[0].damage, 999);
    assert_eq!(parsed.hurts[0].model, 1);
    assert_eq!(parsed.hurts[1].damage, HURT_DEFAULT_DAMAGE);
    assert_eq!(parsed.hurts[1].sound, HURT_DEFAULT_SOUND);

    assert_eq!(parsed.locations.len(), 2, "a location needs a message");
    assert_eq!(parsed.locations[1].name, "Depot");
}

#[test]
fn activator_flag_forced_for_client_relative_noise() {
    let ents = r#"{ "classname" "target_speaker" "origin" "0 0 0" "noise" "*falling1.wav" }"#;
    let parsed = parse_world_entities(ents, 1, &Default::default());
    assert_eq!(
        parsed.speakers[0].spawnflags & SPEAKER_ACTIVATOR,
        SPEAKER_ACTIVATOR
    );
}

#[test]
fn sound_paths_are_configstring_safe() {
    assert_eq!(sanitize_sound_path("  a.wav "), Some("a.wav".to_owned()));
    assert_eq!(sanitize_sound_path("bad\"quote.wav"), None);
    assert_eq!(sanitize_sound_path(""), None);
    let long = "x".repeat(200);
    assert_eq!(
        sanitize_sound_path(&long).map(|s| s.len()),
        Some(MAX_QPATH - 1)
    );
}

#[test]
fn speaker_state_matches_sp_target_speaker() {
    let def = SpeakerDef {
        origin: Vec3::new(10.0, 20.0, 30.0),
        noise: "sound/world/bird.wav".to_owned(),
        targetname: String::new(),
        spawnflags: SPEAKER_NO_PVS,
        wait_s: 2.5,
        random_s: 1.0,
        radius: 800,
        volume: 200,
    };
    let es = speaker_entity_state(700, &def, 17, false);
    assert_eq!(es.e_type, ET_SPEAKER);
    assert_eq!((es.event_parm, es.frame, es.client_num), (17, 25, 10));
    assert_eq!((es.loop_sound, es.density), (0, 1));
    assert_eq!((es.dmg_flags, es.on_fire_start), (800, 200));
    assert_eq!(es.pos.tr_base, def.origin);
    assert!(speaker_broadcast(def.spawnflags));
    let looping = speaker_entity_state(700, &def, 17, true);
    assert_eq!(looping.loop_sound, 17);
    assert!(!speaker_broadcast(SPEAKER_LOOPED_ON));
}

#[test]
fn only_shake_weapons_with_splash_shake() {
    assert_eq!(explosion_shake_radius(WP_PANZERFAUST, 400), Some(1_600));
    assert_eq!(explosion_shake_radius(WP_DYNAMITE, 400), Some(1_600));
    assert_eq!(
        explosion_shake_radius(WP_GRENADE_LAUNCHER, 250),
        Some(1_000)
    );
    assert_eq!(explosion_shake_radius(27, 250), None);
    assert_eq!(explosion_shake_radius(WP_ARTY, 0), None);
}

#[test]
fn game_manager_reports_full_supply_without_mines() {
    let mut host = NativeVehicleGameHost::new();
    host.world_ents.game_manager = Some(900);
    let gm = host
        .world_ent_tracked()
        .into_iter()
        .find(|t| t.state.e_type == ET_GAMEMANAGER)
        .expect("game manager");
    assert!(gm.broadcast);
    let max = MAX_LANDMINES_PER_TEAM as i32;
    assert_eq!(
        (gm.state.other_entity_num, gm.state.other_entity_num2),
        (max, max)
    );
    assert_eq!(landmines_left(MAX_LANDMINES_PER_TEAM + 3), 0);
}

#[test]
fn location_for_picks_the_closest_named_location() {
    let mut host = NativeVehicleGameHost::new();
    assert_eq!(host.location_for(Vec3::ZERO), None);
    host.world_ents.locations = parse_world_entities(ENTS, 1, &Default::default()).locations;
    assert_eq!(host.location_for(Vec3::new(60.0, 0.0, 0.0)), Some("Bridge"));
    assert_eq!(
        host.location_for(Vec3::new(-300.0, 0.0, 0.0)),
        Some("Depot")
    );
}

#[test]
fn medic_gets_revive_hint_over_a_wounded_teammate_only() {
    let world = EgwCollisionWorld::empty();
    let mut host = NativeVehicleGameHost::new();
    let mut medic = player(Vec3::ZERO, EntityTeam::Axis, 45.0);
    medic.player_class = PC_MEDIC;
    host.players.insert(0, medic);
    let mut body = player(Vec3::new(48.0, 0.0, 0.0), EntityTeam::Axis, 0.0);
    body.health = 0;
    body.respawn_at_ms = 10_000;
    host.players.insert(1, body);

    host.revive_cursor_hint(0, &world);
    assert_eq!(host.players[&0].wire_ps.server_cursor_hint, HINT_REVIVE);

    host.players
        .get_mut(&0)
        .expect("medic")
        .wire_ps
        .server_cursor_hint = HINT_NONE;
    host.players.get_mut(&1).expect("body").team = EntityTeam::Allies;
    host.revive_cursor_hint(0, &world);
    assert_eq!(host.players[&0].wire_ps.server_cursor_hint, HINT_NONE);

    host.players.get_mut(&1).expect("body").team = EntityTeam::Axis;
    host.players.get_mut(&0).expect("medic").player_class = 0;
    host.revive_cursor_hint(0, &world);
    assert_eq!(host.players[&0].wire_ps.server_cursor_hint, HINT_NONE);
}

#[test]
fn func_door_sliding_state_transitions_wait_and_target_firing() {
    let ents = r#"
{
"classname" "func_door"
"model" "*1"
"angle" "0"
"speed" "100"
"lip" "8"
"wait" "1.0"
"spawnflags" "16"
"target" "door_alarm"
}
{
"classname" "target_speaker"
"targetname" "door_alarm"
"origin" "0 0 64"
"noise" "sound/world/alarm.wav"
"spawnflags" "2"
}
"#;
    // Size along X = 108, lip = 8 -> travel = 100 units at 100 u/s -> 1000 ms move.
    let world = world_with_models(
        Vec::new(),
        vec![inline_box_model([0.0, -8.0, 0.0], [108.0, 8.0, 96.0])],
        ents,
    );
    let mut bridge = MiniBridge::new(world);
    let mut host = host_with_pool();
    host.world_ents_init(ents, 1_000, &mut bridge);

    assert_eq!(host.world_ents.doors.len(), 1);
    assert_eq!(host.world_ents.doors[0].state, MoverState::Pos1);
    assert!(!host.world_ents.speakers[0].looping);

    // Player faces the door (+Y) within 96 units and presses +activate.
    let p = player_with_yaw(Vec3::new(40.0, -48.0, 0.0), EntityTeam::Axis, 0.0, 90.0);
    host.players.insert(0, p);
    host.world_ents_cursor_hint(0, bridge.collision_world());
    assert_eq!(host.players[&0].wire_ps.server_cursor_hint, HINT_DOOR);

    assert!(host.world_ents_activate(0, 1_000, bridge.collision_world()));
    assert_eq!(host.world_ents.doors[0].state, MoverState::MovingToPos2);
    let es = host.world_ents.doors[0].to_entity_state();
    assert_eq!(es.e_type, ET_MOVER);
    assert_eq!(es.solid, SOLID_BMODEL);
    assert_eq!(es.modelindex, 1);
    assert_eq!(es.pos.tr_type, TrajectoryType::LinearStop);
    assert_eq!(es.pos.tr_duration, 1_000);
    assert!((es.pos.tr_delta.x - 100.0).abs() < 1e-2);

    // Mid-move at t=1500: halfway (x=50), door target fired speaker loop ON.
    host.world_ents_frame(1_500, &mut bridge);
    assert!((host.world_ents.doors[0].cur_origin.x - 50.0).abs() < 1e-2);
    assert!(host.world_ents.speakers[0].looping);

    // Arrival at t=2000: Pos2 (x=100), return scheduled for t=3000.
    host.world_ents_frame(2_000, &mut bridge);
    assert_eq!(host.world_ents.doors[0].state, MoverState::Pos2);
    assert!((host.world_ents.doors[0].cur_origin.x - 100.0).abs() < 1e-2);

    // Auto-close starts at t=3000 and finishes at t=4000.
    host.world_ents_frame(3_000, &mut bridge);
    assert_eq!(host.world_ents.doors[0].state, MoverState::MovingToPos1);
    host.world_ents_frame(4_000, &mut bridge);
    assert_eq!(host.world_ents.doors[0].state, MoverState::Pos1);
    assert!(host.world_ents.doors[0].cur_origin.length() < 1e-3);
}

#[test]
fn func_door_rotating_angles_team_lock_and_cursor_hints() {
    let ents = r#"
{
"classname" "func_door_rotating"
"model" "*1"
"origin" "0 0 0"
"distance" "90"
"speed" "90"
"allowteams" "axis"
"wait" "-1"
}
{
"classname" "func_door_rotating"
"model" "*2"
"origin" "200 0 0"
"distance" "90"
"speed" "90"
"key" "-1"
}
"#;
    let world = world_with_models(
        Vec::new(),
        vec![
            inline_box_model([0.0, -4.0, 0.0], [64.0, 4.0, 96.0]),
            inline_box_model([0.0, -4.0, 0.0], [64.0, 4.0, 96.0]),
        ],
        ents,
    );
    let mut bridge = MiniBridge::new(world);
    let mut host = host_with_pool();
    host.world_ents_init(ents, 0, &mut bridge);

    // Allies player looking at Axis-only rotating door gets HINT_DOOR_ROTATING_LOCKED and is
    // blocked from opening.
    let p = player_with_yaw(Vec3::new(32.0, -40.0, 0.0), EntityTeam::Allies, 0.0, 90.0);
    host.players.insert(0, p);
    host.world_ents_cursor_hint(0, bridge.collision_world());
    assert_eq!(
        host.players[&0].wire_ps.server_cursor_hint,
        HINT_DOOR_ROTATING_LOCKED
    );
    assert!(host.world_ents_activate(0, 100, bridge.collision_world()));
    assert_eq!(host.world_ents.doors[0].state, MoverState::Pos1);

    // Axis player gets HINT_DOOR_ROTATING and opens it smoothly to yaw=90 deg.
    host.players.get_mut(&0).expect("p").team = EntityTeam::Axis;
    host.players
        .get_mut(&0)
        .expect("p")
        .wire_ps
        .server_cursor_hint = HINT_NONE;
    host.world_ents_cursor_hint(0, bridge.collision_world());
    assert_eq!(
        host.players[&0].wire_ps.server_cursor_hint,
        HINT_DOOR_ROTATING
    );
    assert!(host.world_ents_activate(0, 100, bridge.collision_world()));
    assert_eq!(host.world_ents.doors[0].state, MoverState::MovingToPos2);
    let es = host.world_ents.doors[0].to_entity_state();
    assert_eq!(es.apos.tr_type, TrajectoryType::LinearStop);
    assert!((es.apos.tr_delta.y - 90.0).abs() < 1e-2);

    host.world_ents_frame(1_100, &mut bridge);
    assert_eq!(host.world_ents.doors[0].state, MoverState::Pos2);
    assert!((host.world_ents.doors[0].cur_angles.y - 90.0).abs() < 1e-2);

    // Key-locked rotating door (*2) shows HINT_DOOR_ROTATING_LOCKED even for Axis.
    let p = host.players.get_mut(&0).expect("p");
    p.pm_ps.origin = Vec3::new(232.0, -40.0, 0.0);
    p.wire_ps.origin = p.pm_ps.origin;
    p.wire_ps.server_cursor_hint = HINT_NONE;
    host.world_ents_cursor_hint(0, bridge.collision_world());
    assert_eq!(
        host.players[&0].wire_ps.server_cursor_hint,
        HINT_DOOR_ROTATING_LOCKED
    );
    assert!(host.world_ents_activate(0, 1_200, bridge.collision_world()));
    assert_eq!(host.world_ents.doors[1].state, MoverState::Pos1);
}

#[test]
fn mover_push_pushes_clear_player_and_reverses_when_blocked() {
    let ents = r#"
{
"classname" "func_door"
"targetname" "blast_door"
"model" "*1"
"angle" "0"
"speed" "200"
"lip" "0"
"dmg" "10"
"wait" "-1"
}
"#;
    // Door spans X=[0..32], Y=[-32..32], Z=[0..96]; world wall sits at X=[120..152].
    let world = world_with_models(
        vec![box_brush([120.0, -64.0, 0.0], [152.0, 64.0, 128.0])],
        vec![inline_box_model([0.0, -32.0, 0.0], [32.0, 32.0, 96.0])],
        ents,
    );
    let mut bridge = MiniBridge::new(world);
    let mut host = host_with_pool();
    host.world_ents_init(ents, 0, &mut bridge);

    // Case 1: player standing just ahead of the door (X=54; player mins.x=-18 -> left edge at 36)
    // with open room behind them gets pushed cleanly along +X.
    host.players
        .insert(0, player(Vec3::new(54.0, 0.0, 24.0), EntityTeam::Axis, 0.0));
    host.fire_target("blast_door", None, 0, bridge.collision_world());
    assert_eq!(host.world_ents.doors[0].state, MoverState::MovingToPos2);

    // Advance 50 ms -> door moves +10 units (front face 32 -> 42, overlapping player at 54).
    host.world_ents_frame(50, &mut bridge);
    assert!(
        host.players[&0].pm_ps.origin.x > 60.0,
        "clear player should be pushed forward, got {}",
        host.players[&0].pm_ps.origin.x
    );
    assert_eq!(host.players[&0].health, 100);
    assert_eq!(host.world_ents.doors[0].state, MoverState::MovingToPos2);

    // Case 2: let the door travel 10 units mid-way (t=50), then collide with a player pinned
    // against the wall at X=82 at t=100 -> blocked, takes MOD_CRUSH damage, and door reverses.
    let mut host2 = host_with_pool();
    let world2 = world_with_models(
        vec![box_brush([82.0, -64.0, 0.0], [114.0, 64.0, 128.0])],
        vec![inline_box_model([0.0, -32.0, 0.0], [32.0, 32.0, 96.0])],
        ents,
    );
    let mut bridge2 = MiniBridge::new(world2);
    host2.world_ents_init(ents, 0, &mut bridge2);
    // Player centered at X=63 (spans 45..81, 1 unit from wall at 82):
    // t=50 advances door face 32 -> 42 (clear); t=100 advances 42 -> 52 (blocked against wall).
    host2
        .players
        .insert(0, player(Vec3::new(63.0, 0.0, 24.0), EntityTeam::Axis, 0.0));
    host2.fire_target("blast_door", None, 0, bridge2.collision_world());
    host2.world_ents_frame(50, &mut bridge2);
    assert!((host2.world_ents.doors[0].cur_origin.x - 10.0).abs() < 1e-3);
    assert_eq!(host2.players[&0].health, 100);
    host2.world_ents_frame(100, &mut bridge2);

    assert_eq!(
        host2.players[&0].health, 90,
        "blocked player takes crush dmg"
    );
    assert_eq!(
        host2.world_ents.doors[0].state,
        MoverState::MovingToPos1,
        "non-crusher door reverses when blocked"
    );
    assert!(
        (host2.world_ents.doors[0].cur_origin.x - 10.0).abs() < 1e-3,
        "door step reverts on block"
    );
}

#[test]
fn func_explosive_damage_modes_destruction_unlink_and_target_chain() {
    let ents = r#"
{
"classname" "func_explosive"
"model" "*1"
"health" "50"
"target" "after_breach"
}
{
"classname" "func_explosive"
"model" "*2"
"health" "0"
}
{
"classname" "func_door"
"targetname" "after_breach"
"model" "*3"
"angle" "90"
"key" "-1"
}
"#;
    let world = world_with_models(
        Vec::new(),
        vec![
            inline_box_model([0.0, -16.0, 0.0], [32.0, 16.0, 64.0]),
            inline_box_model([100.0, -16.0, 0.0], [132.0, 16.0, 64.0]),
            inline_box_model([200.0, -16.0, 0.0], [232.0, 16.0, 64.0]),
        ],
        ents,
    );
    let mut bridge = MiniBridge::new(world);
    let mut host = host_with_pool();
    host.world_ents_init(ents, 0, &mut bridge);

    let exp1_ent = host.world_ents.explosives[0].entity_num;
    let exp2_ent = host.world_ents.explosives[1].entity_num;

    // Before destruction, trace hits wall *1.
    let tr_before = bridge.collision_world().trace_world_and_entities(
        Vec3::new(-32.0, 0.0, 32.0),
        Vec3::new(64.0, 0.0, 32.0),
        Vec3::ZERO,
        Vec3::ZERO,
        ENTITYNUM_NONE,
        MASK_SOLID,
        false,
    );
    assert_eq!(tr_before.entity_num, exp1_ent);

    // Bullet damage chips *1 down and destroys it; fires `after_breach` (opening locked door).
    host.world_ents_bullet_hit(exp1_ent, 0, 20, MOD_MP40, 100, bridge.collision_world());
    assert!(host.world_ents.explosives[0].alive);
    assert_eq!(host.world_ents.explosives[0].health, 30);

    host.world_ents_bullet_hit(exp1_ent, 0, 35, MOD_MP40, 200, bridge.collision_world());
    assert!(!host.world_ents.explosives[0].alive);
    assert_eq!(host.world_ents.doors[0].state, MoverState::MovingToPos2);

    // Frame flushes unlink; trace now passes cleanly through where *1 stood and *1 leaves snapshot.
    host.world_ents_frame(200, &mut bridge);
    let tr_after = bridge.collision_world().trace_world_and_entities(
        Vec3::new(-32.0, 0.0, 32.0),
        Vec3::new(64.0, 0.0, 32.0),
        Vec3::ZERO,
        Vec3::ZERO,
        ENTITYNUM_NONE,
        MASK_SOLID,
        false,
    );
    assert_eq!(tr_after.fraction, 1.0);
    assert!(
        !host
            .world_ent_tracked()
            .iter()
            .any(|t| t.state.number == exp1_ent)
    );

    // *2 (health 0 = dynamite/satchel only) ignores bullets and breaks on satchel/dynamite blast.
    assert!(host.world_ents.explosives[1].accepts_damage_mod(MOD_DYNAMITE));
    assert!(!host.world_ents.explosives[1].accepts_damage_mod(MOD_MP40));
    host.world_ents_bullet_hit(exp2_ent, 0, 500, MOD_MP40, 300, bridge.collision_world());
    assert!(host.world_ents.explosives[1].alive);

    host.world_ents_radius_damage(
        &Blast {
            origin: Vec3::new(116.0, 0.0, 32.0),
            attacker: 0,
            attacker_team: EntityTeam::Allies,
            damage: 200.0,
            radius: 128.0,
            cause: DamageCause::new(MOD_SATCHEL, 27),
            direct_vehicle: None,
            tank_splash_scale: 1.0,
            ignore: None,
        },
        400,
        bridge.collision_world(),
    );
    assert!(!host.world_ents.explosives[1].alive);
}

#[test]
fn trigger_graph_multiple_once_push_relay_delay_and_cycle_guard() {
    let ents = r#"
{
"classname" "trigger_once"
"model" "*1"
"target" "relay_axis"
}
{
"classname" "target_relay"
"targetname" "relay_axis"
"spawnflags" "1"
"target" "delay_open"
}
{
"classname" "target_delay"
"targetname" "delay_open"
"wait" "0.5"
"target" "secret_door"
}
{
"classname" "func_door"
"targetname" "secret_door"
"model" "*2"
"angle" "0"
"key" "-1"
}
{
"classname" "trigger_push"
"model" "*3"
"target" "pad_dest"
}
{
"classname" "target_position"
"targetname" "pad_dest"
"origin" "400 0 256"
}
{
"classname" "target_relay"
"targetname" "cycle_a"
"target" "cycle_b"
}
{
"classname" "target_relay"
"targetname" "cycle_b"
"target" "cycle_a"
}
"#;
    let world = world_with_models(
        Vec::new(),
        vec![
            inline_box_model([-32.0, -32.0, 0.0], [32.0, 32.0, 64.0]),
            inline_box_model([100.0, -8.0, 0.0], [164.0, 8.0, 96.0]),
            inline_box_model([200.0, -32.0, 0.0], [264.0, 32.0, 64.0]),
        ],
        ents,
    );
    let mut bridge = MiniBridge::new(world);
    let mut host = host_with_pool();
    host.world_ents_init(ents, 0, &mut bridge);

    // Axis player steps into trigger_once (*1) -> relay_axis -> delay_open (500ms) -> secret_door.
    host.players
        .insert(0, player(Vec3::new(0.0, 0.0, 24.0), EntityTeam::Axis, 0.0));
    host.world_ents_frame(1_000, &mut bridge);
    assert!(host.world_ents.triggers[0].spent);
    assert_eq!(host.world_ents.pending_delays.len(), 1);
    assert_eq!(host.world_ents.doors[0].state, MoverState::Pos1);

    // At t=1400 still waiting; at t=1500 delay fires and opens locked secret_door!
    host.world_ents_frame(1_400, &mut bridge);
    assert_eq!(host.world_ents.doors[0].state, MoverState::Pos1);
    host.world_ents_frame(1_500, &mut bridge);
    assert_eq!(host.world_ents.doors[0].state, MoverState::MovingToPos2);

    // Move player onto trigger_push (*3) -> launched toward pad_dest (400, 0, 256).
    let p = host.players.get_mut(&0).expect("p");
    p.pm_ps.origin = Vec3::new(232.0, 0.0, 24.0);
    p.wire_ps.origin = p.pm_ps.origin;
    p.pm_ps.ground_entity_num = ENTITYNUM_WORLD;
    host.world_ents_frame(1_600, &mut bridge);
    let vel = host.players[&0].pm_ps.velocity;
    assert!(
        vel.x > 100.0 && vel.z > 400.0,
        "expected jump pad arc, got {vel:?}"
    );
    assert_eq!(host.players[&0].pm_ps.ground_entity_num, ENTITYNUM_NONE);

    // Relay cycle terminates cleanly via MAX_TRIGGER_STEPS guard.
    host.fire_target("cycle_a", None, 1_700, bridge.collision_world());
}

#[test]
fn misc_commandmap_marker_publishes_oid_configstrings_and_toggles() {
    let ents = r#"
{
"classname" "misc_commandmap_marker"
"origin" "512 -256 64"
"message" "North Bunker"
"team" "axis"
"customimage" "gfx/limbo/cm_bunker"
}
{
"classname" "misc_commandmap_marker"
"targetname" "secret_marker"
"origin" "-128 64 32"
"message" "Tunnel Exit"
"spawnflags" "1"
}
"#;
    let world = world_with_models(Vec::new(), Vec::new(), ents);
    let mut bridge = MiniBridge::new(world);
    let mut host = host_with_pool();
    host.world_ents_init(ents, 0, &mut bridge);

    assert_eq!(host.world_ents.markers.len(), 2);
    let slot0 = host.world_ents.markers[0].oid_slot;
    let slot1 = host.world_ents.markers[1].oid_slot;
    assert_ne!(slot0, slot1);

    assert_eq!(
        bridge.get_configstring(CS_OID_TRIGGERS + slot0),
        "North Bunker"
    );
    let data0 = bridge.get_configstring(CS_OID_DATA + slot0);
    assert!(data0.contains("\\n\\North Bunker"));
    assert!(data0.contains("\\x\\512\\y\\-256\\z\\64"));
    assert!(data0.contains("\\cix\\1"));
    assert!(data0.contains("\\cia\\1"));
    assert_eq!(
        bridge.get_configstring(CS_SHADERS + 1),
        "gfx/limbo/cm_bunker"
    );

    // START_OFF marker starts cleared and absent from snapshot.
    assert!(bridge.get_configstring(CS_OID_DATA + slot1).is_empty());
    assert_eq!(
        host.world_ent_tracked()
            .iter()
            .filter(|t| t.state.e_type == ET_OID_TRIGGER)
            .count(),
        1
    );

    // Triggering `secret_marker` activates it and publishes its OID configstrings.
    host.fire_target("secret_marker", None, 100, bridge.collision_world());
    host.world_ents_frame(100, &mut bridge);
    assert_eq!(
        bridge.get_configstring(CS_OID_TRIGGERS + slot1),
        "Tunnel Exit"
    );
    assert!(
        bridge
            .get_configstring(CS_OID_DATA + slot1)
            .contains("\\n\\Tunnel Exit")
    );
    assert_eq!(
        host.world_ent_tracked()
            .iter()
            .filter(|t| t.state.e_type == ET_OID_TRIGGER)
            .count(),
        2
    );

    // Shutdown clears published OID configstrings.
    host.world_ents_shutdown(&mut bridge);
    assert!(bridge.get_configstring(CS_OID_TRIGGERS + slot0).is_empty());
    assert!(bridge.get_configstring(CS_OID_DATA + slot0).is_empty());
}

#[test]
fn scripted_checkpoint_changes_flag_animation_and_forward_spawns_on_touch() {
    use crate::game_abi::GameHost;
    let ents = r#"
        { "classname" "worldspawn" }
        { "classname" "team_WOLF_checkpoint" "scriptname" "post" "origin" "0 0 0" }
        { "classname" "team_CTF_bluespawn" "origin" "-500 0 0" "spawnflags" "3" }
        { "classname" "team_CTF_bluespawn" "origin" "100 0 0" "targetname" "front" }
        { "classname" "team_CTF_redspawn" "origin" "500 0 0" "spawnflags" "3" }
        { "classname" "team_CTF_redspawn" "origin" "120 0 0" "targetname" "front" "spawnflags" "3" }
    "#;
    let mut bridge = MiniBridge::new(world_with_models(vec![], vec![], ents));
    bridge.script = Some(
        "post { trigger allied_capture { setstate front default }\ntrigger axis_capture { setstate front default } }",
    );
    let mut host = host_with_pool();
    host.init(0, 1, false, &mut bridge).unwrap();
    let pole = |host: &NativeVehicleGameHost| {
        host.snapshot_entities()
            .into_iter()
            .find(|e| e.e_type == 18)
            .expect("flagpole")
    };
    let initial = pole(&host);
    assert_eq!((initial.team_num, initial.frame), (1, 3));
    assert_eq!(
        bridge.get_configstring(64 + initial.modelindex as u16),
        "models/multiplayer/flagpole/flagpole.md3"
    );
    assert_eq!(host.pick_spawn_for(0, EntityTeam::Allies).0.x, -500.);
    assert_eq!(host.pick_spawn_for(0, EntityTeam::Axis).0.x, 120.);
    host.players
        .insert(0, player(Vec3::Z * 42., EntityTeam::Allies, 0.));
    host.objectives_frame(50, &mut bridge);
    assert_eq!(pole(&host).number, initial.number);
    assert_eq!(pole(&host).frame, 4);
    assert_eq!(host.pick_spawn_for(0, EntityTeam::Allies).0.x, 100.);
    assert_eq!(host.pick_spawn_for(0, EntityTeam::Axis).0.x, 500.);
    host.players
        .insert(0, player(Vec3::Z * 42., EntityTeam::Axis, 0.));
    host.objectives_frame(100, &mut bridge);
    assert_eq!(pole(&host).frame, 3);
    assert_eq!(host.pick_spawn_for(0, EntityTeam::Allies).0.x, -500.);
}

#[test]
fn bsp_construction_swaps_markers_and_collision_and_preserves_fixed_supports() {
    let ents = r#"
        { "classname" "script_mover" "model" "*1" "scriptname" "support" "origin" "250 0 0" }
        { "classname" "script_mover" "model" "*2" "scriptname" "moving" }
        { "classname" "func_constructible" "model" "*3" "spawnflags" "8" "targetname" "deck" }
        { "classname" "trigger_objective_info" "target" "deck" "origin" "0 0 0" }
        { "classname" "misc_gamemodel" "targetname" "materials" "model" "models/crate.md3" "origin" "0 40 0" }
        { "classname" "func_static" "scriptname" "unused" "model" "*4" }
        { "classname" "misc_mg42" "targetname" "fixture" "origin" "300 0 0" }
    "#;
    let model = inline_box_model([-20., -20., 0.], [20., 20., 10.]);
    let mut bridge = MiniBridge::new(world_with_models(vec![], vec![model; 4], ents));
    bridge.script = Some(
        r#"
        moving { spawn { wait 100 } }
        unused { spawn { remove } }
        deck {
            trigger setup {
                setstate materials default
                setstate fixture invisible
            }
            built final {
                setstate materials invisible
                setstate fixture default
            }
        }
    "#,
    );
    let mut host = host_with_pool();
    host.objectives_init(ents, 0, &mut bridge);
    host.mg42_init(ents, 0, &mut bridge);
    host.world_ents_init(ents, 0, &mut bridge);
    let check = |host: &NativeVehicleGameHost, bridge: &MiniBridge, built: bool| {
        let states = host.world_ent_states();
        let has_brush = |index| {
            states
                .iter()
                .any(|e| e.e_type == ET_MOVER && e.modelindex == index)
        };
        assert!(has_brush(1));
        assert!(!has_brush(2) && !has_brush(4));
        assert_eq!(has_brush(3), built);
        assert_eq!(states.iter().any(|e| e.e_type == 19), !built);
        assert_eq!(!host.mg42_entity_states().is_empty(), built);
        let hit = bridge.trace(
            Vec3::Z * 50.,
            Vec3::NEG_Z * 50.,
            Vec3::ZERO,
            Vec3::ZERO,
            ENTITYNUM_NONE,
            MASK_SOLID,
            false,
        );
        assert_eq!(hit.fraction < 1., built);
    };
    check(&host, &bridge, false);
    host.objectives
        .contribute_build(0, EntityTeam::Allies, 30_000, 30_000)
        .unwrap();
    host.sync_emplacement_visibility(&mut bridge);
    host.world_ents_frame(30_000, &mut bridge);
    check(&host, &bridge, true);
    assert!(host.objectives.destroy(0, EntityTeam::Axis));
    host.sync_emplacement_visibility(&mut bridge);
    host.world_ents_frame(30_050, &mut bridge);
    check(&host, &bridge, false);
}

fn compiled_world(root: &std::path::Path, map: &str) -> (EgwManifest, MiniBridge) {
    use etgold_physics::EgwHeightfieldData;
    use std::fs;

    let text = fs::read_to_string(root.join(format!("maps/{map}.egw"))).unwrap();
    let binary = fs::read(root.join(format!("maps/{map}.egwbin"))).unwrap();
    let manifest = EgwManifest::parse_with_sidecar(&text, Some(&binary)).unwrap();
    let tiles = manifest
        .tiles
        .iter()
        .map(|tile| {
            let bytes = fs::read(root.join(&tile.height_path)).unwrap();
            let data = etgold_bsp::EgwHeightfieldTileData::decode_ehf(&bytes).unwrap();
            let mut hf = EgwHeightfieldData::new(tile.clone(), data);
            let mask = etgold_bsp::EgwHeightfieldCutoutMask::vfs_path_for_tile(&tile.height_path);
            if let Ok(bytes) = fs::read(root.join(mask)) {
                hf = hf.with_ecm1_cutout(&bytes);
            }
            hf
        })
        .collect();
    let world = EgwCollisionWorld::from_manifest(&manifest, tiles);
    (manifest, MiniBridge::new(world))
}

fn compiled_dublon() -> (EgwManifest, MiniBridge) {
    let root = std::path::PathBuf::from(std::env::var_os("ETGOLD_PROBE_ROOT").unwrap());
    compiled_world(&root.join("etmain"), "dublonisland")
}

#[test]
#[ignore = "requires ETGOLD_PROBE_ROOT with the built Dublon Island world pack"]
fn dublon_swimmers_can_rejoin_both_causeway_approaches() {
    use etgold_physics::{PmoveConfig, PmoveInput, pmove};

    let (_, bridge) = compiled_dublon();
    let config = PmoveConfig::default();
    const DECK_X: f32 = -1600.0;
    for (x, outside) in [(-1880.0, -2200.0), (-1320.0, -1000.0)] {
        for landing in [4848.0, 6752.0] {
            // Approach along the causeway from either end, or swim straight
            // toward the deck from the bay as bots with partial routes do.
            for start in [
                Vec3::new(x, landing - 800.0, -8.0),
                Vec3::new(x, landing + 800.0, -8.0),
                Vec3::new(outside, landing, -8.0),
            ] {
                let mut ps = PmovePlayerState {
                    origin: start,
                    ..Default::default()
                };
                // Swim along the abutment, then turn onto the permanent deck.
                for tick in 1..=200 {
                    let yaw = if (ps.origin.y - landing).abs() > 32.0 {
                        (landing - ps.origin.y).signum() * 90.0
                    } else if x < DECK_X {
                        0.0
                    } else {
                        180.0
                    };
                    let input = PmoveInput {
                        server_time: tick * 50,
                        forward_move: 127,
                        angles: Vec3::new(0.0, yaw, 0.0),
                        ..Default::default()
                    };
                    pmove(&mut ps, &input, &bridge.world, &config);
                    if (ps.origin.x - DECK_X).abs() < 100.0 {
                        break;
                    }
                }
                assert!(
                    (ps.origin.x - DECK_X).abs() < 100.0
                        && ps.origin.z >= 104.0
                        && ps.water_level == 0,
                    "swimmer from {start:?} stopped at {:?}",
                    ps.origin
                );
            }
        }
    }
}

#[test]
#[ignore = "requires ETGOLD_PROBE_ROOT with the built Dublon Island world pack"]
fn dublon_spawns_clear_of_solids_and_active_hazards() {
    use EntityTeam::{Allies, Axis};
    use etgold_physics::MASK_PLAYERSOLID;

    let (manifest, mut bridge) = compiled_dublon();
    let mut host = host_with_pool();
    let ents = &manifest.entity_string;
    host.round_init(true, ents, &mut bridge);
    bridge.cvar_set("gamestate", "0");
    host.objectives_init(ents, 0, &mut bridge);
    host.world_ents_init(ents, 0, &mut bridge);
    host.player_spawns = crate::vehicles::parse_player_spawns(ents);

    let stages: [(&str, &[&str]); 3] = [
        (
            "flag_dublon_town",
            &["oil_tank_inferno", "seawall_breach", "aa_battery_sabotage"],
        ),
        (
            "flag_comms_ridge",
            &["causeway_gatehouse", "roro_hq_collapse"],
        ),
        ("flag_hospital", &[]),
    ];
    let mut now = 0;
    let mut checked = vec![false; host.player_spawns.len()];
    for (flag, objectives) in stages {
        let center = host
            .objectives
            .capture_flags()
            .iter()
            .find(|f| f.def.id == flag)
            .unwrap()
            .def
            .origin;
        for owner in [Allies, Axis] {
            host.players.insert(0, player(center, owner, 0.0));
            now += 50;
            host.objectives_frame(now, &mut bridge);
            assert_eq!(host.objectives.capture_flag_owner(flag), Some(owner));
            host.players.clear();

            // Check the actual authored starts, before any fallback offsets.
            for (i, seen) in checked.iter_mut().enumerate() {
                let spawn = &host.player_spawns[i];
                let Some(team) = [Allies, Axis]
                    .into_iter()
                    .find(|&t| spawn.is_active_for_team(t, &host.objectives))
                else {
                    continue;
                };
                let pos = spawn.origin;
                let tr = bridge.world.trace_world_and_entities(
                    pos,
                    pos - Vec3::Z * 32.0,
                    STAND_MINS,
                    STAND_MAXS,
                    ENTITYNUM_NONE,
                    MASK_PLAYERSOLID,
                    false,
                );
                assert!(
                    !tr.start_solid && !tr.all_solid && tr.fraction < 1.0,
                    "blocked or unsupported spawn {i} at {pos:?} during {flag}"
                );
                // A clear hull may still be inside a live trigger_hurt after the oil event.
                now += 1500;
                host.players.insert(0, player(pos, team, 0.0));
                host.world_ents_frame(now, &mut bridge);
                assert_eq!(
                    host.players[&0].health, 100,
                    "unsafe spawn {i} at {pos:?} during {flag}"
                );
                host.players.clear();
                *seen = true;
            }
        }
        for &id in objectives {
            let pos = host.objectives.get(id).unwrap().def.origin;
            assert_eq!(
                host.objectives.apply_blast(pos, Allies, false).len(),
                1,
                "{id}"
            );
            for _ in 0..200 {
                now += 50;
                host.objectives_frame(now, &mut bridge);
                host.world_ents_frame(now, &mut bridge);
            }
            assert!(host.objectives.is_objective_complete(id), "{id}");
        }
    }
    assert!(!checked.is_empty() && checked.iter().all(|&seen| seen));
}

/// Exercise the same compiled heightfields, cutouts and linked movers used on a live map.
#[test]
#[ignore = "requires NORDDAL_ETMAIN pointing to a loose pack build"]
fn norddal_compiled_crossing_and_reset() {
    use etgold_physics::MASK_PLAYERSOLID;
    let root = std::path::PathBuf::from(std::env::var_os("NORDDAL_ETMAIN").unwrap());
    let (manifest, mut bridge) = compiled_world(&root, "norddal");
    let mut host = host_with_pool();
    bridge.cvar_set("gamestate", "0");
    let ents = &manifest.entity_string;
    host.world_ents_init(ents, 0, &mut bridge);
    host.player_spawns = crate::vehicles::parse_player_spawns(ents);
    let trace = |a, b| {
        bridge.world.trace_world_and_entities(
            a,
            b,
            STAND_MINS,
            STAND_MAXS,
            ENTITYNUM_NONE,
            MASK_PLAYERSOLID,
            false,
        )
    };
    for slot in 1..=6 {
        assert_eq!(
            host.player_spawns
                .iter()
                .filter(|s| s.classic_target == Some(slot))
                .count(),
            24
        );
    }
    host.classic_spawn_choices.insert(4, 5);
    assert_eq!(host.pick_spawn_for(4, EntityTeam::Allies).0.z, 1604.);
    assert!(bridge.get_configstring(757).contains(r"\t\2\"));
    for spawn in &host.player_spawns {
        let pos = spawn.origin;
        let down = trace(pos, pos - Vec3::Z * 14.);
        assert!(
            !down.start_solid && down.fraction < 1.,
            "bad spawn {spawn:?}"
        );
    }
    for (a, b) in [
        // Furnished huts and billets keep a continuous path between end doors.
        ([-6496., 1024., 1698.], [-5792., 1024., 1698.]),
        ([10912., -1024., 1890.], [11616., -1024., 1890.]),
        ([4288., 2816., 1570.], [4928., 2816., 1570.]),
        ([1648., 4608., 546.], [1936., 4608., 546.]),
        ([4096., -3840., 610.], [4608., -3840., 610.]),
        ([8192., -640., 1826.], [8192., -256., 1826.]),
        ([3584., -2640., 544.], [3584., -1600., 544.]),
        ([3584., -1600., 544.], [3456., -1600., 552.]),
        ([3456., -1600., 552.], [3200., -1600., 680.]),
        ([3200., -1600., 680.], [3072., -1600., 680.]),
        ([3072., -1600., 680.], [3072., -560., 680.]),
        ([8192., -560., 1608.], [8192., -1040., 1608.]),
        ([7868., -128., 1836.], [7868., 128., 1836.]),
        ([7900., 0., 1836.], [9290., 0., 1836.]),
        ([-1600., -168., 1440.], [1600., -168., 1440.]),
    ] {
        let tr = trace(Vec3::from_array(a), Vec3::from_array(b));
        assert!(
            !tr.start_solid && tr.fraction == 1.,
            "blocked {a:?} -> {b:?} at {:?}",
            tr.end_pos
        );
    }
    host.players.insert(
        0,
        player(Vec3::new(8192., -448., 1824.), EntityTeam::Axis, 0.),
    );
    for i in 0..=150 {
        host.world_ents_frame(i * 100, &mut bridge);
    }
    assert_eq!(
        host.world_ents.norddal_spawn(EntityTeam::Axis, None),
        Some(3)
    );
    assert_eq!(host.pick_spawn_for(4, EntityTeam::Allies).0.z, 1698.);
    assert!(bridge.get_configstring(757).contains(r"\t\258\"));
    host.players.insert(
        1,
        player(Vec3::new(4864., 5760., 2334.), EntityTeam::Axis, 0.),
    );
    host.players.insert(
        2,
        player(Vec3::new(4400., -4192., 606.), EntityTeam::Allies, 0.),
    );
    host.players.insert(
        3,
        player(Vec3::new(3800., 4180., 1056.), EntityTeam::Allies, 0.),
    );
    host.world_ents.norddal_use(1);
    host.world_ents.norddal_use(2);
    let mut rider = player(Vec3::new(8400., 0., 1832.125), EntityTeam::Axis, 0.);
    rider.pm_ps.ground_entity_num = host.world_ents.doors[0].entity_num;
    host.players.insert(0, rider);
    for i in 151..=1510 {
        host.world_ents_frame(i * 100, &mut bridge);
        if host.world_ents.norddal_ending() {
            break;
        }
    }
    assert_eq!(
        host.world_ents.norddal_winner(159000),
        Some(EntityTeam::Axis)
    );
    assert!((host.players[&0].wire_ps.origin.x + 3824.).abs() < 1.);
    assert_eq!(host.players[&3].wire_ps.origin.z, 1620.);
    assert!(
        bridge
            .get_configstring(922)
            .starts_with("norddal 620100 1 ")
    );
    assert!(bridge.get_configstring(18).contains("2950"));
    assert!(bridge.get_configstring(756).contains(r"\t\1\"));
    assert!(bridge.get_configstring(758).contains(r"\t\2\"));
    host.players.retain(|id, _| *id == 0);
    assert!(host.norddal_film(155000, &mut bridge));
    host.round_frame(155000, &mut bridge);
    assert_ne!(bridge.get_configstring(12), "1");
    host.round_frame(159000, &mut bridge);
    assert_eq!(bridge.get_configstring(14), r"\w\0");
    assert!(host.round_intermission_frame(159100, &mut bridge));
    assert_eq!(bridge.gamestate, "3");
    bridge.cvar_set("gamestate", "0");
    host.round_init(true, ents, &mut bridge);
    host.world_ents_init(ents, 160000, &mut bridge);
    assert!(bridge.get_configstring(922).is_empty());
    assert!(bridge.get_configstring(18).is_empty());
    assert!(!host.world_ents.norddal_ending());
    assert_eq!(
        host.world_ents.norddal_spawn(EntityTeam::Axis, None),
        Some(1)
    );
    host.players.insert(
        0,
        player(Vec3::new(1792., 4608., 544.), EntityTeam::Allies, 0.),
    );
    for i in 1600..=2500 {
        host.world_ents_frame(i * 100, &mut bridge);
    }
    host.players
        .insert(0, player(Vec3::new(0., 0., 1440.), EntityTeam::Allies, 0.));
    host.world_ents.norddal_use(0);
    host.world_ents_frame(250100, &mut bridge);
    host.world_ents_frame(285100, &mut bridge);
    assert_eq!(
        host.world_ents.norddal_winner(293100),
        Some(EntityTeam::Allies)
    );
    assert!(host.norddal_film(288100, &mut bridge));
    assert!(
        host.world_ents
            .statics
            .iter()
            .any(|b| b.def.targetname == "nd_span" && b.visible && b.def.origin.z < -600.)
    );
    assert!(host.norddal_film(289100, &mut bridge));
    assert!(
        !host
            .world_ents
            .statics
            .iter()
            .any(|b| b.def.targetname == "nd_span" && b.visible)
    );
    host.round_frame(293100, &mut bridge);
    assert_eq!(bridge.get_configstring(14), r"\w\1");
    assert!(host.round_intermission_frame(293200, &mut bridge));
    assert_eq!(bridge.gamestate, "3");
    host.world_ents_shutdown(&mut bridge);
    assert!(bridge.get_configstring(757).is_empty());
}
