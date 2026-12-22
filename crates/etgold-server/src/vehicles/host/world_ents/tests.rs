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
    scenario: Option<std::sync::Arc<etgold_bsp::scenario::Definition>>,
    script: Option<&'static str>,
    world: EgwCollisionWorld,
    configstrings: HashMap<u16, String>,
    gamestate: String,
}

impl MiniBridge {
    fn new(world: EgwCollisionWorld) -> Self {
        Self {
            world,
            scenario: None,
            script: None,
            configstrings: HashMap::new(),
            gamestate: String::new(),
        }
    }
}

impl GameEngineBridge for MiniBridge {
    fn scenario(&self) -> Option<std::sync::Arc<etgold_bsp::scenario::Definition>> {
        self.scenario.clone()
    }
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
        scenario: None,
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
fn fire_tracks_the_delayed_hurt_volume_for_every_snapshot() {
    let ents = r#"
{ "classname" "target_delay" "targetname" "start" "wait" "2.5" "target" "pool" }
{ "classname" "trigger_hurt" "targetname" "pool" "effect" "fire" "model" "*1" "spawnflags" "17" }
{ "classname" "trigger_hurt" "model" "*2" }
"#;
    let models = vec![
        inline_box_model([-400., -200., 32.], [400., 400., 192.]),
        inline_box_model([500., 0., 0.], [600., 100., 40.]),
    ];
    let mut bridge = MiniBridge::new(world_with_models(vec![], models, ents));
    let mut host = host_with_pool();
    host.world_ents_init(ents, 0, &mut bridge);
    let fires = |host: &NativeVehicleGameHost| {
        host.world_ent_states()
            .into_iter()
            .filter(|s| s.e_type == ET_FIRE_COLUMN_SMOKE)
            .collect::<Vec<_>>()
    };
    host.fire_target("start", None, 100, &bridge.world);
    host.world_ents_frame(2599, &mut bridge);
    assert!(fires(&host).is_empty());
    host.world_ents_frame(2600, &mut bridge);
    let active = fires(&host);
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].effect1_time, NATIVE_FIRE_AREA);
    assert_eq!(active[0].pos.tr_base, Vec3::new(0., 100., 32.));
    assert_eq!(active[0].origin2, Vec3::new(800., 600., 160.));
    assert_eq!(active[0].solid, 0);
    host.world_ents_frame(8100, &mut bridge);
    assert_eq!(fires(&host), active);
    host.fire_target("pool", None, 8200, &bridge.world);
    assert!(fires(&host).is_empty());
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
fn falling_roof_crushes_during_travel_and_is_safe_to_touch_after_landing() {
    let ents = r#"
    { "classname" "func_door" "model" "*1" "targetname" "roof" "angle" "-2"
      "spawnflags" "20" "lip" "0" "speed" "256" "wait" "-1" "dmg" "999"
      "impact_dust" "72 0 8" }
    "#;
    let world = world_with_models(
        vec![box_brush([-128., -128., -64.], [128., 128., 0.])],
        vec![inline_box_model([-64., -64., 128.], [64., 64., 256.])],
        ents,
    );
    let mut bridge = MiniBridge::new(world);
    let mut host = host_with_pool();
    host.world_ents_init(ents, 0, &mut bridge);
    host.players
        .insert(0, player(Vec3::Z * 24., EntityTeam::Axis, 0.));
    host.fire_target("roof", None, 0, bridge.collision_world());
    host.world_ents_frame(100, &mut bridge);
    assert_eq!(host.players[&0].health, 100);
    host.world_ents_frame(300, &mut bridge);
    assert!(host.players[&0].health <= 0);
    let dust_count = |host: &NativeVehicleGameHost| {
        host.ordnance
            .temp_events
            .iter()
            .filter(|e| {
                e.state.e_type == crate::vehicles::ordnance::ET_EVENTS + super::movers::EV_DUST
                    && e.state.origin == Vec3::new(72., 0., 8.)
            })
            .count()
    };
    assert_eq!(dust_count(&host), 0);
    host.world_ents_frame(500, &mut bridge);
    assert_eq!(host.world_ents.doors[0].state, MoverState::Pos2);

    let touching = Vec3::new(64. - STAND_MINS.x, 0., 24.);
    host.players
        .insert(1, player(touching, EntityTeam::Allies, 0.));
    for time in [550, 1000, 5000] {
        host.world_ents_frame(time, &mut bridge);
        assert_eq!(host.players[&1].health, 100);
        assert_eq!(dust_count(&host), 1);
        assert_eq!(host.world_ents.doors[0].state, MoverState::Pos2);
    }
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
    let mut wounded = player(Vec3::new(16., 0., 120.125), EntityTeam::Allies, 0.);
    wounded.pm_ps.ground_entity_num = host.world_ents.doors[0].entity_num;
    wounded.health = 0;
    wounded.pm_ps.pm_type = etgold_physics::PmType::Dead;
    wounded.pm_ps.maxs.z = 0.;
    host.players.insert(1, wounded);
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

    let body = &host.players[&1];
    assert_eq!(body.wire_ps.origin, body.pm_ps.origin);
    assert!((body.pm_ps.origin.x - 26.).abs() < 1e-3);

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
fn coupled_movers_restore_earlier_riders_when_a_later_unit_is_blocked() {
    let ents = r#"
{
"classname" "func_door"
"targetname" "front"
"model" "*1"
"origin" "0 200 0"
"angle" "0"
"speed" "200"
"lip" "0"
"dmg" "0"
}
{
"classname" "func_door"
"targetname" "rear"
"model" "*2"
"angle" "0"
"speed" "200"
"lip" "0"
"dmg" "0"
}
"#;
    let model = || inline_box_model([0., -32., 0.], [32., 32., 96.]);
    let world = world_with_models(
        vec![box_brush([82., -64., 0.], [114., 64., 128.])],
        vec![model(), model()],
        ents,
    );
    let mut bridge = MiniBridge::new(world);
    let mut host = host_with_pool();
    host.world_ents_init(ents, 0, &mut bridge);
    let origin = Vec3::new(16., 200., 120.125);
    let mut rider = player(origin, EntityTeam::Axis, 0.);
    rider.pm_ps.ground_entity_num = host.world_ents.doors[0].entity_num;
    host.players.insert(0, rider);
    host.players
        .insert(1, player(Vec3::new(63., 0., 24.), EntityTeam::Allies, 0.));
    for d in &mut host.world_ents.doors {
        d.start_move(true, 0, None);
    }
    assert!(!host.step_doors_and_push(100, &[0, 1], &mut bridge, &[0, 1]));
    assert_eq!(host.players[&0].wire_ps.origin, origin);
    assert_eq!(host.players[&0].pm_ps.origin, origin);
    for d in &host.world_ents.doors {
        assert_eq!(d.cur_origin, d.pos1);
        assert_eq!(d.state, MoverState::Pos1);
    }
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
    assert_ne!(initial.solid, 0);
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
    assert_eq!(pole(&host).frame, 5);
    assert_eq!(host.pick_spawn_for(0, EntityTeam::Allies).0.x, 100.);
    assert_eq!(host.pick_spawn_for(0, EntityTeam::Axis).0.x, 500.);
    host.players
        .insert(0, player(Vec3::Z * 42., EntityTeam::Axis, 0.));
    host.objectives_frame(100, &mut bridge);
    assert_eq!(pole(&host).frame, 5);
    host.objectives_frame(1050, &mut bridge);
    assert_eq!(pole(&host).frame, 6);
    host.objectives_frame(2050, &mut bridge);
    assert_eq!(pole(&host).frame, 3);
    assert_eq!(host.pick_spawn_for(0, EntityTeam::Allies).0.x, -500.);
}

#[test]
fn native_checkpoint_lowers_old_cloth_then_raises_new_cloth_on_static_mast() {
    use crate::game_abi::GameHost;
    use crate::vehicles::ordnance::ET_EVENTS;

    let ents = r#"
        { "classname" "worldspawn" }
        { "classname" "egw_capture_flag" "flag_id" "post" "origin" "0 0 32"
          "model_axis" "models/red.glb" "model_allies" "models/blue.glb" "hoist_drop" "76" }
    "#;
    let mut bridge = MiniBridge::new(world_with_models(vec![], vec![], ents));
    let mut host = host_with_pool();
    host.init(0, 1, false, &mut bridge).unwrap();
    let number = host.objectives.capture_flags()[0].entity.unwrap();
    let cloth = |host: &NativeVehicleGameHost| {
        host.snapshot_entities()
            .into_iter()
            .find(|es| es.number == number)
            .unwrap()
    };
    let top = cloth(&host);
    assert_eq!(top.solid, 0);
    host.players
        .insert(0, player(Vec3::new(40., 0., 56.), EntityTeam::Allies, 0.));
    host.objectives_frame(50, &mut bridge);
    let down = cloth(&host);
    assert_eq!(down.modelindex, top.modelindex);
    assert_eq!(down.pos.tr_type, TrajectoryType::LinearStop);
    assert_eq!((down.pos.tr_time, down.pos.tr_duration), (50, 500));
    assert_eq!(down.pos.tr_delta, -Vec3::Z * 152.);
    let sounds: Vec<_> = host
        .snapshot_entities()
        .into_iter()
        .filter(|es| es.e_type == ET_EVENTS + EV_GENERAL_SOUND)
        .collect();
    assert_eq!(sounds.len(), 1);
    assert_eq!(sounds[0].pos.tr_base, top.pos.tr_base);
    let sound_slot = (sounds[0].event_parm - GAMESOUND_MAX) as u16;
    assert_eq!(
        bridge.get_configstring(CS_SOUNDS + sound_slot),
        "sound/movers/doors/door6_open.wav"
    );

    host.objectives_frame(550, &mut bridge);
    let up = cloth(&host);
    assert_ne!(up.modelindex, top.modelindex);
    assert_eq!(up.pos.tr_base, top.pos.tr_base - Vec3::Z * 76.);
    assert_eq!(up.pos.tr_delta, -down.pos.tr_delta);
    assert_eq!((up.pos.tr_time, up.pos.tr_duration), (550, 500));
    host.objectives_frame(1050, &mut bridge);
    let raised = cloth(&host);
    assert_eq!(raised.modelindex, up.modelindex);
    assert_eq!(raised.pos.tr_base, top.pos.tr_base);
    assert_eq!(raised.pos.tr_delta, Vec3::ZERO);
}

#[test]
fn hosted_props_without_objectives_require_a_fixed_startup_state() {
    let ents = r#"
        { "classname" "misc_gamemodel" "targetname" "panel" "model" "models/panel.md3"
          "origin" "1 0 0" }
        { "classname" "misc_gamemodel" "targetname" "cover" "model" "models/cover.md3"
          "origin" "2 0 0" }
        { "classname" "misc_gamemodel" "targetname" "spare" "model" "models/spare.md3"
          "origin" "3 0 0" }
        { "classname" "misc_gamemodel" "targetname" "unused" "scriptname" "unused"
          "model" "models/unused.md3" "origin" "4 0 0" }
    "#;
    let mut bridge = MiniBridge::new(world_with_models(vec![], vec![], ents));
    bridge.script = Some(
        r#"
        game_manager {
            spawn {
                setstate panel default
                setstate cover default
                setstate unused default
            }
            trigger open { setstate cover invisible }
            trigger setup { setstate spare default }
        }
        unused { spawn { remove } }
    "#,
    );
    let mut host = host_with_pool();
    host.objectives_init(ents, 0, &mut bridge);
    host.world_ents_init(ents, 0, &mut bridge);
    let origins: Vec<_> = host
        .world_ent_states()
        .into_iter()
        .filter(|es| es.e_type == 19)
        .map(|es| es.pos.tr_base)
        .collect();
    assert_eq!(origins, [Vec3::X]);
}

#[test]
fn hosted_pump_keeps_its_base_while_the_animated_part_follows_construction() {
    let ents = r#"
        { "classname" "func_constructible" "targetname" "pump" "spawnflags" "8" "model" "*1" }
        { "classname" "trigger_objective_info" "target" "pump" "origin" "10 20 30" }
        { "classname" "misc_gamemodel" "targetname" "base" "model" "models/base.md3"
          "origin" "10 20 30" "modelscale" "0.5" }
        { "classname" "misc_gamemodel" "targetname" "motor" "model" "models/motor.md3"
          "origin" "10 20 30" "frames" "40" "spawnflags" "2" }
        { "classname" "misc_gamemodel" "model" "models/scenery.md3" "origin" "0 0 0" }
        { "classname" "misc_gamemodel" "targetname" "spare" "model" "models/spare.md3"
          "origin" "0 0 0" }
    "#;
    let model = inline_box_model([-10.; 3], [10.; 3]);
    let mut bridge = MiniBridge::new(world_with_models(vec![], vec![model], ents));
    bridge.script = Some(
        r#"
        pump {
            spawn { trigger pump setup }
            trigger setup {
                setstate BASE default
                setstate motor invisible
                setstate spare invisible
            }
            built final { setstate motor default }
            death { setstate motor invisible }
        }
    "#,
    );
    let mut host = host_with_pool();
    host.objectives_init(ents, 0, &mut bridge);
    host.world_ents_init(ents, 0, &mut bridge);
    let check = |host: &NativeVehicleGameHost, built: bool| {
        let models: Vec<_> = host
            .world_ent_states()
            .into_iter()
            .filter(|es| es.e_type == 19)
            .collect();
        assert_eq!(models.len(), 1 + usize::from(built));
        let base = models.iter().find(|es| es.torso_anim == 0).unwrap();
        assert_eq!(base.pos.tr_base, Vec3::new(10., 20., 30.));
        assert_eq!(base.angles2, Vec3::splat(0.5));
        assert_eq!(models.iter().any(|es| es.torso_anim == 40), built);
        base.number
    };
    let base = check(&host, false);
    host.objectives
        .contribute_build(0, EntityTeam::Allies, 30_000, 30_000)
        .unwrap();
    assert_eq!(check(&host, true), base);
    assert!(host.objectives.destroy(0, EntityTeam::Axis));
    assert_eq!(check(&host, false), base);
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
    let mut bridge = MiniBridge::new(world);
    bridge.scenario = etgold_bsp::scenario::Definition::load(&manifest);
    (manifest, bridge)
}

fn compiled_dublon() -> (EgwManifest, MiniBridge) {
    let root = std::path::PathBuf::from(std::env::var_os("ETGOLD_PROBE_ROOT").unwrap());
    compiled_world(&root.join("etmain"), "dublonisland")
}

#[test]
#[ignore = "requires ETGOLD_PROBE_ROOT with the built Dublon Island world pack"]
fn dublon_announced_changes_follow_the_objective_chains() {
    let (manifest, mut bridge) = compiled_dublon();
    let mut host = host_with_pool();
    host.objectives_init(&manifest.entity_string, 0, &mut bridge);
    host.world_ents_init(&manifest.entity_string, 0, &mut bridge);
    let burning = |host: &NativeVehicleGameHost| {
        host.world_ent_states()
            .iter()
            .any(|s| s.e_type == ET_FIRE_COLUMN_SMOKE && s.effect1_time == NATIVE_FIRE_AREA)
    };
    let rubble = |host: &NativeVehicleGameHost, name: &str| {
        host.world_ents
            .statics
            .iter()
            .any(|s| s.def.targetname == name && s.visible)
    };
    let mut now = 0;
    for id in [
        "oil_tank_inferno",
        "seawall_breach",
        "aa_battery_sabotage",
        "causeway_gatehouse",
        "roro_hq_collapse",
        "citadel_bunker_collapse",
        "hospital_munitions_dump",
    ] {
        let pos = host.objectives.get(id).unwrap().def.origin;
        assert_eq!(
            host.objectives
                .apply_blast(pos, EntityTeam::Allies, false)
                .len(),
            1,
            "{id}"
        );
        host.objectives_frame(now, &mut bridge);
        let end = if id == "roro_hq_collapse" { 6500 } else { 5000 };
        for elapsed in (0..=end).step_by(50) {
            host.world_ents_frame(now + elapsed, &mut bridge);
            assert_eq!(burning(&host), id != "oil_tank_inferno" || elapsed >= 2500);
            match id {
                "aa_battery_sabotage" => {
                    assert_eq!(rubble(&host, "ev3_landslide"), elapsed >= 800);
                }
                "roro_hq_collapse" | "citadel_bunker_collapse" => {
                    let (prefix, warning) = if id == "roro_hq_collapse" {
                        ("ev5_roro_crush", 5000)
                    } else {
                        ("ev6_citadel_crush", 3000)
                    };
                    let slabs: Vec<_> = host
                        .world_ents
                        .doors
                        .iter()
                        .filter(|d| d.def.targetname.starts_with(prefix))
                        .collect();
                    assert_eq!(slabs.len(), 3);
                    assert!(
                        !host
                            .world_ents
                            .hurts
                            .iter()
                            .any(|h| { h.def.targetname.starts_with(prefix) })
                    );
                    if elapsed < warning {
                        assert!(slabs.iter().all(|d| d.state == MoverState::Pos1));
                    } else if elapsed == warning + 100 {
                        assert!(slabs.iter().any(|d| d.state == MoverState::Pos1));
                        assert!(
                            slabs.iter().any(|d| {
                                d.cur_origin.z < d.pos1.z && d.cur_origin.z > d.pos2.z
                            })
                        );
                    } else if elapsed >= warning + 1200 {
                        assert!(
                            slabs
                                .iter()
                                .all(|d| { d.state == MoverState::Pos2 && !d.allows_touch() })
                        );
                    }
                }
                "hospital_munitions_dump" => {
                    let wall = host
                        .world_ents
                        .explosives
                        .iter()
                        .find(|e| e.def.targetname == "ev7_pillbox_rear")
                        .unwrap();
                    assert_eq!(wall.is_solid_and_drawn(), elapsed < 1500);
                }
                _ => {}
            }
        }
        now += end + 50;
    }
    let booms: Vec<_> = host
        .world_ents
        .doors
        .iter()
        .filter(|d| d.def.targetname == "ev2_boom_chains")
        .collect();
    assert_eq!(booms.len(), 2, "harbor berth and Mwanon Bay entrance");
    for boom in booms {
        assert!(boom.cur_origin.z + boom.maxs.z < -160.);
    }
    let mast = host
        .world_ents
        .doors
        .iter()
        .find(|d| d.def.targetname == "ev6_mast_fall")
        .unwrap();
    assert_eq!(mast.state, MoverState::Pos2);
    // The top of the walkway must reach the balcony rail without a gap.
    let (forward, right, up) = angle_vectors(mast.cur_angles);
    let tip = mast.cur_origin - right * mast.maxs.y + up * mast.maxs.z;
    assert!(tip.distance(Vec3::new(-2150., 13420., 434.)) < 1.);
    assert!(forward.x > 0.99 && -right.z > 0.99);
}

#[test]
#[ignore = "requires ETGOLD_PROBE_ROOT with the built Dublon Island world pack"]
fn dublon_sluice_floods_the_hall_from_the_floor_and_keeps_both_portals_dry() {
    use etgold_physics::CONTENTS_WATER;

    let (manifest, mut bridge) = compiled_dublon();
    let mut host = host_with_pool();
    host.objectives_init(&manifest.entity_string, 0, &mut bridge);
    host.world_ents_init(&manifest.entity_string, 0, &mut bridge);
    let wet = |bridge: &MiniBridge, x, y, z| {
        bridge.point_contents(Vec3::new(x, y, z), ENTITYNUM_NONE) & CONTENTS_WATER != 0
    };
    let check_galleries = |bridge: &MiniBridge| {
        let south = [(-3860., 968.), (-4500., 968.)];
        let north = [(-5200., 2432.), (-6000., 2432.)];
        for (x, y) in south.into_iter().chain(north) {
            for z in [130., 160., 200.] {
                assert!(!wet(bridge, x, y, z), "water in gallery at {x}, {y}, {z}");
            }
        }
    };
    check_galleries(&bridge);
    let index = host
        .objectives
        .objectives()
        .iter()
        .position(|o| o.def.id == "comms_sluice_valve")
        .unwrap();
    assert!(host.objectives.destroy(index, EntityTeam::Allies));
    host.objectives_frame(100, &mut bridge);
    let origin = Vec3::new(-4800., 1780., 80.);
    host.players
        .insert(0, player(origin, EntityTeam::Allies, 0.));
    host.world_ents_frame(4_100, &mut bridge);
    assert!(!wet(&bridge, -4800., 1350., 57.));
    host.world_ents_frame(6_000, &mut bridge);
    assert!(wet(&bridge, -4800., 1350., 57.));
    assert!(!wet(&bridge, -4800., 1350., 100.));
    host.world_ents_frame(8_100, &mut bridge);
    check_galleries(&bridge);
    for z in [57., 80., 115.] {
        assert!(wet(&bridge, -4800., 1350., z), "gap in raised water at {z}");
    }
    assert!(!wet(&bridge, -4800., 1350., 117.));
    let occupant = &host.players[&0];
    assert_eq!(occupant.health, 100);
    assert_eq!(occupant.pm_ps.origin, origin);
    assert!(wet(&bridge, origin.x, origin.y, origin.z));
}

#[test]
#[ignore = "requires ETGOLD_PROBE_ROOT with the built Dublon Island world pack"]
fn dublon_kuchua_wreck_collision_follows_the_bridge_state() {
    use crate::objectives::BuildOutcome;
    use etgold_physics::MASK_PLAYERSOLID;

    let (manifest, mut bridge) = compiled_dublon();
    let mut host = host_with_pool();
    host.objectives_init(&manifest.entity_string, 0, &mut bridge);
    host.world_ents_init(&manifest.entity_string, 0, &mut bridge);
    let index = host
        .objectives
        .objectives()
        .iter()
        .position(|o| o.def.id == "kuchua_causeway")
        .unwrap();

    let check_wreck = |bridge: &MiniBridge, broken: bool| {
        // Probe below the intact deck so a stale wreck cannot hide under it.
        for (hinge, direction, angle) in [(5288., 1., 20.5_f32), (6312., -1., 22.)] {
            let y = hinge + direction * 240.;
            let slope = angle.to_radians();
            for (x, height) in [(-1600., 0.), (-1760., 36.), (-1440., 36.)] {
                let z = 80. - 240. * slope.tan() + height / slope.cos();
                let p = Vec3::new(x, y, z);
                let tr = bridge.trace(
                    p + Vec3::Z * 8.,
                    p - Vec3::Z * 8.,
                    Vec3::ZERO,
                    Vec3::ZERO,
                    ENTITYNUM_NONE,
                    MASK_PLAYERSOLID,
                    false,
                );
                assert_eq!(tr.fraction < 1., broken, "wrong collision at {p:?}");
                if broken {
                    assert!(!tr.start_solid && (tr.end_pos.z - z).abs() < 1.);
                    assert!(tr.plane_normal.z > 0.9);
                }
            }
        }
        let mid = Vec3::new(-1600., 5800., 80.);
        let tr = bridge.trace(
            mid + Vec3::Z * 64.,
            mid - Vec3::Z * 128.,
            STAND_MINS,
            STAND_MAXS,
            ENTITYNUM_NONE,
            MASK_PLAYERSOLID,
            true,
        );
        assert_eq!(
            tr.fraction >= 1.,
            broken,
            "only the intact span crosses the gap"
        );
    };

    check_wreck(&bridge, true);
    assert_eq!(
        host.objectives
            .contribute_build(index, EntityTeam::Allies, 15_000, 15_000),
        Some(BuildOutcome::Completed)
    );
    host.objectives_frame(15_000, &mut bridge);
    check_wreck(&bridge, false);
    assert!(host.objectives.destroy(index, EntityTeam::Axis));
    host.objectives_frame(16_000, &mut bridge);
    check_wreck(&bridge, true);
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

#[test]
fn norddal_deck_recovers_support_for_packs_resting_items_and_wounded_players() {
    use crate::vehicles::ordnance::{Launch, LiveOrdnance, PackKind, Path, ordnance_spec};
    use etgold_physics::bg_classes::{WP_DYNAMITE, WP_GRENADE_LAUNCHER};

    let ents = r#"
        { "classname" "func_door" "model" "*1" "targetname" "norddal_loco" "origin" "20864 -9472 1792" }
        { "classname" "func_door" "model" "*2" "targetname" "norddal_car1" "origin" "21504 -9472 1792" }
        { "classname" "func_door" "model" "*3" "targetname" "norddal_car2" "origin" "22016 -9472 1792" }
        { "classname" "func_door" "model" "*4" "targetname" "norddal_car3" "origin" "22528 -9472 1792" }
    "#;
    let floor = inline_box_model([-256., -68., 8.], [256., 68., 16.]);
    let mut bridge = MiniBridge::new(world_with_models(vec![], vec![floor; 4], ents));
    let mut d = etgold_bsp::scenario::Definition::parse(include_str!(
        "../../../../../../maps/norddal/scenario.toml"
    ))
    .unwrap();
    d.escort.as_mut().unwrap().spawns.clear();
    bridge.scenario = Some(d.into());
    bridge.cvar_set("gamestate", "0");
    let mut host = host_with_pool();
    host.world_ents_init(ents, 0, &mut bridge);
    host.players.insert(
        0,
        player(Vec3::new(21632., -9920., 1824.), EntityTeam::Axis, 0.),
    );
    for tick in 0..=150 {
        host.world_ents_frame(tick * 100, &mut bridge);
    }
    let pivot = host.world_ents.doors[2].cur_origin;
    let ground = host.world_ents.doors[2].entity_num;
    let mut rider = player(pivot + Vec3::new(-160., 0., 40.125), EntityTeam::Axis, 0.);
    rider.pm_ps.ground_entity_num = ground;
    host.players.insert(0, rider);
    let mut body = player(pivot + Vec3::new(160., 0., 40.125), EntityTeam::Allies, 0.);
    body.health = 0;
    body.pm_ps.pm_type = etgold_physics::PmType::Dead;
    body.pm_ps.maxs.z = 0.;
    body.pm_ps.ground_entity_num = ENTITYNUM_NONE;
    host.players.insert(1, body);
    for (weapon, x) in [(WP_DYNAMITE, 48.), (WP_GRENADE_LAUNCHER, 96.)] {
        let start = pivot + Vec3::new(x, 0., 16.125);
        let item = LiveOrdnance::new(
            host.ordnance.pool.alloc(15000).unwrap(),
            ordnance_spec(weapon).unwrap(),
            0,
            EntityTeam::Axis,
            Launch {
                start,
                path: Path::stationary(start, 15000),
            },
            15000,
        );
        host.ordnance.live.push(item);
    }
    host.throw_pack(0, PackKind::Health, 15000, bridge.collision_world());
    let mut offset = None;
    for tick in 1..=40 {
        let now = 15000 + tick * 50;
        host.run_ordnance(now, bridge.collision_world());
        host.world_ents_frame(now, &mut bridge);
        let coach = host.world_ents.doors[2].cur_origin;
        assert_eq!(host.players[&1].wire_ps.ground_entity_num, ground);
        assert_eq!(
            host.players[&1].wire_ps.origin,
            coach + Vec3::new(160., 0., 40.125)
        );
        for (item, x) in host.ordnance.live.iter().zip([48., 96.]) {
            assert_eq!(item.origin, coach + Vec3::new(x, 0., 16.125));
            assert_eq!(item.ground_entity, ground);
        }
        let pack = &host.ordnance.packs[0];
        if !pack.path.is_moving() {
            assert_eq!(pack.ground_entity, ground);
            assert_eq!(pack.origin, pack.path.base);
            assert_eq!(
                pack.origin - coach,
                *offset.get_or_insert(pack.origin - coach)
            );
        }
    }
    assert!(offset.is_some());
    assert!(host.world_ents.doors[2].cur_origin.x < pivot.x - 170.);
    let snapshots = host.ordnance_entities();
    assert_eq!(
        snapshots
            .iter()
            .filter(|(state, ..)| {
                state.ground_entity_num == ground
                    && state.pos.tr_type == TrajectoryType::Interpolate
            })
            .count(),
        3
    );
}

#[test]
fn norddal_mounted_rider_escorts_and_seat_predicts_with_coach() {
    let ents = r#"
        { "classname" "func_door" "model" "*1" "targetname" "norddal_loco" "origin" "20864 -9472 1792" }
        { "classname" "func_door" "model" "*2" "targetname" "norddal_car1" "origin" "21504 -9472 1792" }
        { "classname" "func_door" "model" "*3" "targetname" "norddal_car2" "origin" "22016 -9472 1792" }
        { "classname" "func_door" "model" "*4" "targetname" "norddal_car3" "origin" "22528 -9472 1792" }
        { "classname" "misc_mg42" "origin" "21540 -9520 1836" "angle" "270" "spawnflags" "2" }
    "#;
    let floor = inline_box_model([-256., -68., 8.], [256., 68., 16.]);
    let mut bridge = MiniBridge::new(world_with_models(vec![], vec![floor; 4], ents));
    let mut d = etgold_bsp::scenario::Definition::parse(include_str!(
        "../../../../../../maps/norddal/scenario.toml"
    ))
    .unwrap();
    d.escort.as_mut().unwrap().spawns.clear();
    bridge.scenario = Some(d.into());
    bridge.cvar_set("gamestate", "0");
    let mut host = host_with_pool();
    host.mg42_init(ents, 0, &mut bridge);
    host.world_ents_init(ents, 0, &mut bridge);
    host.players.insert(
        0,
        player(Vec3::new(21632., -9920., 1824.), EntityTeam::Axis, 0.),
    );
    for i in 0..=150 {
        host.world_ents_frame(i * 100, &mut bridge);
    }
    let start = Vec3::new(21540., -9484., 1832.125);
    host.players.insert(
        0,
        player_with_yaw(start.round(), EntityTeam::Axis, 0., 270.),
    );
    assert!(host.mg42_activate(0, bridge.collision_world()));
    for tick in 1..=20 {
        let now = 15000 + tick * 50;
        host.mg42_after_pmove(0, now, bridge.collision_world());
        host.world_ents_frame(now, &mut bridge);
        let rider = &host.players[&0].wire_ps;
        let expected = start - Vec3::X * (tick as f32 * 4.5);
        assert!(rider.origin.distance(expected) < 0.01);
        let seat = host.mg42_entity_states()[0];
        assert_eq!(seat.pos.tr_type, TrajectoryType::LinearStop);
        assert_eq!(seat.pos.tr_time, now);
        assert_eq!(seat.pos.tr_base.x, rider.origin.x);
        assert!((seat.pos.tr_delta.x + 90.).abs() < 0.01);
    }
    assert_eq!(
        host.world_ent_tracked()
            .iter()
            .filter(|e| e.full_rate)
            .count(),
        4
    );
    assert!(host.mg42_tracked_entities()[0].full_rate);

    // Skip to the runout, then advance another frame. The gun stays at the same
    // local offset even on a large camera cut.
    host.world_ents.scenario.as_mut().unwrap().ending = Some((EntityTeam::Axis, 16000));
    let expected = host.mg42_entity_states()[0].origin - host.world_ents.doors[1].cur_origin;
    for now in [17000, 18500] {
        assert!(host.scenario_film(now, &mut bridge));
        let coach = &host.world_ents.doors[1];
        let offset = host.mg42_entity_states()[0].origin - coach.cur_origin;
        assert!(offset.distance(expected) < 0.1);
    }
}

#[test]
#[ignore = "requires NORDDAL_ETMAIN pointing to a loose pack build"]
fn norddal_compiled_reverse_carries_rider_and_stops_at_station() {
    let root = std::path::PathBuf::from(std::env::var_os("NORDDAL_ETMAIN").unwrap());
    let (manifest, mut bridge) = compiled_world(&root, "norddal");
    let mut host = host_with_pool();
    bridge.cvar_set("gamestate", "0");
    host.world_ents_init(&manifest.entity_string, 0, &mut bridge);
    host.players.insert(
        0,
        player(Vec3::new(21632., -9920., 1824.), EntityTeam::Axis, 0.),
    );
    for i in 0..=150 {
        host.world_ents_frame(i * 100, &mut bridge);
    }
    let coach = host
        .world_ents
        .doors
        .iter()
        .position(|d| d.def.targetname == "norddal_car2")
        .unwrap();
    let start = host.world_ents.doors[coach].cur_origin;
    let seat = start + Vec3::Z * 40.125;
    let mut rider = player(seat, EntityTeam::Axis, 0.);
    rider.pm_ps.ground_entity_num = host.world_ents.doors[coach].entity_num;
    host.players.insert(0, rider);
    for i in 151..=170 {
        host.world_ents_frame(i * 100, &mut bridge);
    }
    assert!(host.players[&0].wire_ps.origin.x < seat.x - 170.);
    host.players.get_mut(&0).unwrap().team = EntityTeam::Allies;
    for i in 171..=190 {
        host.world_ents_frame(i * 100, &mut bridge);
    }
    let reversing = bridge.get_configstring(922);
    // The original scene names the station. Pack-defined escorts number checkpoints.
    assert!(
        reversing.contains("1 0 station relay checkpoint=station")
            || reversing.contains("1 0 reverse relay cp=0")
    );
    assert!(!reversing.split_whitespace().any(|hint| hint == "limit"));
    let turning = host.players[&0].wire_ps.origin;
    for i in 191..=250 {
        host.world_ents_frame(i * 100, &mut bridge);
        assert!(host.players[&0].wire_ps.origin.x >= turning.x);
        assert!(host.players[&0].wire_ps.origin.x <= seat.x + 0.01);
    }
    let stopped = &host.world_ents.doors[coach];
    assert!(stopped.cur_origin.distance(start) < 0.01);
    assert_eq!(stopped.state, MoverState::Pos1);
    assert!(host.players[&0].wire_ps.origin.distance(seat) < 0.01);
    let arrived = bridge.get_configstring(922);
    assert!(
        arrived.contains("0 0 relay checkpoint=station limit")
            || arrived.contains("0 0 relay cp=0 limit")
    );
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
    for slot in 1..=8 {
        assert_eq!(
            host.player_spawns
                .iter()
                .filter(|s| s.classic_target == Some(slot))
                .count(),
            24
        );
    }
    host.classic_spawn_choices.insert(4, 6);
    assert_eq!(host.pick_spawn_for(4, EntityTeam::Allies).0.z, 1604.);
    assert!(bridge.get_configstring(758).contains(r"\t\2\"));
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
        ([-10080., 1536., 1698.], [-9376., 1536., 1698.]),
        ([24480., -10496., 1890.], [25184., -10496., 1890.]),
        ([5824., 3584., 1570.], [6464., 3584., 1570.]),
        ([1904., 6656., 546.], [2192., 6656., 546.]),
        ([8192., -10240., 674.], [8704., -10240., 674.]),
        ([21632., -10112., 1826.], [21632., -9728., 1826.]),
        ([3584., -3664., 544.], [3584., -2368., 544.]),
        ([3584., -2368., 544.], [3456., -2368., 552.]),
        ([3456., -2368., 552.], [3200., -2368., 680.]),
        ([3200., -2368., 680.], [3072., -2368., 680.]),
        ([3072., -2368., 680.], [3072., -1072., 680.]),
        ([21632., -10032., 1608.], [21632., -10512., 1608.]),
        ([-304., -12., 1436.], [-128., -12., 1436.]),
        ([304., 76., 1436.], [128., 76., 1436.]),
        ([21308., -9600., 1836.], [21308., -9344., 1836.]),
        ([21340., -9472., 1836.], [22730., -9472., 1836.]),
        ([-1600., -168., 1440.], [1600., -168., 1440.]),
    ] {
        let tr = trace(Vec3::from_array(a), Vec3::from_array(b));
        assert!(
            !tr.start_solid && tr.fraction == 1.,
            "blocked {a:?} -> {b:?} at {:?}",
            tr.end_pos
        );
    }
    // The gorge must stop below both steel-to-snow joints. Include the
    // stair landings and both footways beside the track.
    for side in [-1., 1.] {
        for y in [-312., -128., 128.] {
            let deck = Vec3::new(side * 2752., y, 1816.25);
            let bank = Vec3::new(side * 3008., y, 1816.25);
            for (a, b) in [(deck, bank), (bank, deck)] {
                let tr = trace(a, b);
                assert!(
                    !tr.start_solid && tr.fraction == 1.,
                    "bridge {a:?} -> {b:?}"
                );
            }
            for x in [2864., 2880., 2896.] {
                let pos = Vec3::new(side * x, y, 1820.);
                let ground = trace(pos, pos - Vec3::Z * 8.);
                assert!(
                    !ground.start_solid && ground.fraction < 1. && ground.plane_normal.z > 0.7,
                    "unwalkable bridge landing at {pos:?}"
                );
            }
        }
    }
    // Test every boarding doorway with a standing hull lifted a full step above the floor.
    for front in [21248., 21760., 22272.] {
        for x in [front + 60., front + 452.] {
            let across = trace(Vec3::new(x, -9568., 1850.), Vec3::new(x, -9376., 1850.));
            assert!(!across.start_solid && across.fraction == 1., "door at {x}");
        }
    }
    // At standing eye height the rear apertures are open, but the central pier is solid.
    for (y, open) in [(-9511., true), (-9472., false), (-9433., true)] {
        let tr = bridge.world.trace_world_and_entities(
            Vec3::new(22736., y, 1872.),
            Vec3::new(22864., y, 1872.),
            Vec3::ZERO,
            Vec3::ZERO,
            ENTITYNUM_NONE,
            etgold_physics::MASK_SHOT,
            false,
        );
        assert_eq!(tr.fraction == 1., open);
    }
    host.players.insert(
        0,
        player(Vec3::new(21632., -9920., 1824.), EntityTeam::Axis, 0.),
    );
    for i in 0..=150 {
        host.world_ents_frame(i * 100, &mut bridge);
    }
    assert_eq!(
        host.world_ents.scenario_spawn(EntityTeam::Axis, None),
        Some(3)
    );
    assert_eq!(host.pick_spawn_for(4, EntityTeam::Allies).0.z, 1698.);
    assert!(bridge.get_configstring(758).contains(r"\t\258\"));
    host.players.insert(
        1,
        player(Vec3::new(6656., 7424., 2466.), EntityTeam::Axis, 0.),
    );
    host.players.insert(
        2,
        player(Vec3::new(8544., -10592., 674.), EntityTeam::Allies, 0.),
    );
    host.players.insert(
        3,
        player(Vec3::new(5000., 5600., 1100.), EntityTeam::Allies, 0.),
    );
    host.world_ents.scenario_use(1);
    host.world_ents.scenario_use(2);
    let mut rider = player(Vec3::new(21840., -9472., 1832.125), EntityTeam::Axis, 0.);
    rider.pm_ps.ground_entity_num = host.world_ents.doors[2].entity_num;
    host.players.insert(0, rider);
    let mut wounded = player(Vec3::new(22528., -9472., 1832.125), EntityTeam::Axis, 0.);
    wounded.health = 0;
    wounded.pm_ps.pm_type = etgold_physics::PmType::Dead;
    wounded.pm_ps.maxs.z = 0.;
    wounded.pm_ps.ground_entity_num = host.world_ents.doors[3].entity_num;
    host.players.insert(4, wounded);
    // Off-centre so a translation-only carry fails on the mountain bends.
    use crate::vehicles::ordnance::{Launch, LiveOrdnance, Path, ordnance_spec};
    let rear = &host.world_ents.doors[3];
    let offset = Vec3::new(100., 0., 16.125);
    let start = rear.cur_origin + offset;
    let mut item = LiveOrdnance::new(
        host.ordnance.pool.alloc(15000).unwrap(),
        ordnance_spec(etgold_physics::bg_classes::WP_DYNAMITE).unwrap(),
        0,
        EntityTeam::Axis,
        Launch {
            start,
            path: Path::stationary(start, 15000),
        },
        15000,
    );
    item.ground_entity = rear.entity_num;
    host.ordnance.live.push(item);
    for i in 151..=3800 {
        host.world_ents_frame(i * 100, &mut bridge);
        let rear = &host.world_ents.doors[3];
        let body = host.players[&4].wire_ps.origin;
        let item = &host.ordnance.live[0];
        let expected =
            rear.cur_origin + glam::Quat::from_rotation_z(rear.cur_angles.y.to_radians()) * offset;
        assert!(item.origin.distance(expected) < 1.);
        assert_eq!(item.origin, item.path.base);
        let loop_sound = host
            .world_ents
            .speakers
            .iter()
            .find(|s| s.def.targetname == "nd_bogies_3")
            .unwrap();
        assert_eq!(loop_sound.looping, !host.world_ents.scenario_ending());
        assert_eq!(loop_sound.def.origin.truncate(), rear.cur_origin.truncate());
        assert!(body.distance(rear.cur_origin + Vec3::Z * 40.125) < 1.);
        if i == 201 {
            assert!(
                etgold_net::scenario::Scene::decode(&bridge.get_configstring(922), 0)
                    .unwrap()
                    .escort
                    .is_some_and(|e| e.fire && e.storm_end == 320100)
            );
            assert!(bridge.get_configstring(18).contains("2950"));
        }
        if i == 2000 {
            assert_eq!(
                host.world_ents.scenario_spawn(EntityTeam::Axis, None),
                Some(4)
            );
        }
        if host.world_ents.scenario_ending() {
            break;
        }
    }
    assert_eq!(
        host.world_ents.scenario_winner(386000),
        Some(EntityTeam::Axis)
    );
    assert!((host.players[&0].wire_ps.origin.x + 6320.).abs() < 1.);
    // The road occupant should land just above the actual avalanche surface.
    let lifted = host.players[&3].wire_ps.origin;
    assert_eq!(lifted, host.players[&3].pm_ps.origin);
    assert_eq!(lifted.truncate(), Vec3::new(5000., 5600., 0.).truncate());
    let snow = bridge.world.trace_world_and_entities(
        lifted,
        lifted - Vec3::Z * 32.,
        STAND_MINS,
        STAND_MAXS,
        3,
        MASK_PLAYERSOLID,
        false,
    );
    let drift = host
        .world_ents
        .statics
        .iter()
        .find(|b| b.def.targetname == "nd_drift")
        .unwrap();
    assert_eq!(snow.entity_num, drift.entity_num);
    assert!(!snow.start_solid && (snow.fraction - 0.5).abs() < 0.01);
    assert!(
        etgold_net::scenario::Scene::decode(&bridge.get_configstring(922), 0)
            .unwrap()
            .escort
            .is_some_and(|e| e.fire && e.storm_end == 0)
    );
    assert_eq!(bridge.get_configstring(18), "0 0 0 0 0 0 900");
    assert!(bridge.get_configstring(757).contains(r"\t\1\"));
    assert!(bridge.get_configstring(759).contains(r"\t\2\"));
    host.players.retain(|id, _| *id == 0);
    assert!(host.scenario_film(382000, &mut bridge));
    assert!(
        host.tracked_entities(382000)
            .iter()
            .all(|e| e.state.number != 0)
    );
    host.round_frame(382000, &mut bridge);
    assert_ne!(bridge.get_configstring(12), "1");
    host.round_frame(386000, &mut bridge);
    assert_eq!(bridge.get_configstring(14), r"\w\0");
    assert!(host.round_intermission_frame(386100, &mut bridge));
    assert_eq!(bridge.gamestate, "3");
    bridge.cvar_set("gamestate", "0");
    host.round_init(true, ents, &mut bridge);
    host.world_ents_init(ents, 400000, &mut bridge);
    assert!(bridge.get_configstring(922).is_empty());
    assert!(bridge.get_configstring(18).is_empty());
    assert!(!host.world_ents.scenario_ending());
    assert_eq!(
        host.world_ents.scenario_spawn(EntityTeam::Axis, None),
        Some(1)
    );
    host.players.insert(
        0,
        player(Vec3::new(2048., 6656., 544.), EntityTeam::Allies, 0.),
    );
    host.world_ents.scenario_use(0);
    host.world_ents_frame(400000, &mut bridge);
    assert!(bridge.get_configstring(922).contains("signal=490000"));
    assert!(bridge.get_configstring(760).contains(r"\t\2\"));
    assert_eq!(host.pick_spawn_for(0, EntityTeam::Allies).0.z, 1820.);
    host.players
        .insert(0, player(Vec3::new(0., 0., 1440.), EntityTeam::Allies, 0.));
    host.world_ents.scenario_use(0);
    host.world_ents_frame(490100, &mut bridge);
    host.world_ents_frame(525100, &mut bridge);
    assert_eq!(
        host.world_ents.scenario_winner(533100),
        Some(EntityTeam::Allies)
    );
    assert!(host.scenario_film(528100, &mut bridge));
    assert!(
        host.world_ents
            .statics
            .iter()
            .any(|b| b.def.targetname == "nd_span"
                && b.visible
                && b.def.origin.z < -600.
                && b.angles.x < 0.)
    );
    assert!(host.scenario_film(529100, &mut bridge));
    assert!(
        !host
            .world_ents
            .statics
            .iter()
            .any(|b| b.def.targetname == "nd_span" && b.visible)
    );
    host.round_frame(533100, &mut bridge);
    assert_eq!(bridge.get_configstring(14), r"\w\1");
    assert!(host.round_intermission_frame(533200, &mut bridge));
    assert_eq!(bridge.gamestate, "3");
    host.world_ents_shutdown(&mut bridge);
    assert!(bridge.get_configstring(758).is_empty());
    assert!(bridge.get_configstring(760).is_empty());
}

#[test]
fn standalone_hold_contest_cap_prerequisite_and_reset() {
    use etgold_net::scenario::{SLOT, Scene};
    let source = r#"
version=1
[zones.square]
centre=[0.0,0.0,0.0]
half=[128.0,128.0,128.0]
[[hold]]
id="first"
team="allies"
zone="square"
duration_ms=1000
max_contributors=2
hud_label="Take the square"
[[hold]]
id="second"
requires="first"
team="allies"
zone="square"
duration_ms=100
max_contributors=1
hud_label="Hold the square"
win=true
"#;
    let mut bridge = MiniBridge::new(world_with_models(vec![], vec![], ""));
    bridge.scenario = Some(
        etgold_bsp::scenario::Definition::parse(source)
            .unwrap()
            .into(),
    );
    bridge.cvar_set("gamestate", "0");
    let mut host = host_with_pool();
    host.world_ents_init("", 0, &mut bridge);
    for id in 0..4 {
        host.players.insert(
            id,
            player(
                Vec3::ZERO,
                if id == 3 {
                    EntityTeam::Axis
                } else {
                    EntityTeam::Allies
                },
                0.,
            ),
        );
    }
    let read = |b: &MiniBridge| Scene::decode(&b.get_configstring(SLOT), 0).unwrap().holds;
    host.world_ents_frame(0, &mut bridge);
    host.world_ents_frame(200, &mut bridge);
    assert!(read(&bridge)[0].contested);
    host.players.remove(&3);
    for t in [400, 600] {
        host.world_ents_frame(t, &mut bridge);
    }
    assert_eq!(read(&bridge)[0].rate, 2);
    host.world_ents_frame(700, &mut bridge);
    assert_eq!(read(&bridge)[0].elapsed, 1000);
    assert!(host.world_ents.hold_winner().is_none());
    host.world_ents_frame(800, &mut bridge);
    assert_eq!(host.world_ents.hold_winner(), Some(EntityTeam::Allies));
    host.world_ents_init("", 900, &mut bridge);
    host.world_ents_frame(900, &mut bridge);
    assert!(host.world_ents.hold_winner().is_none());
    assert_eq!(read(&bridge)[0].elapsed, 0);
}

#[test]
fn shared_bsp_nest_swaps_the_whole_site_for_either_engineer_and_restores_it() {
    // Railgun-style nest: one brush-only trigger, two builds, one gun and
    // separate skinned models for the animated flag and its support.
    let ents = r#"
        { "classname" "trigger_objective_info" "target" "Nest" "model" "*1" "spawnflags" "3" }
        { "classname" "func_constructible" "targetname" "nest" "scriptname" "blue"
          "spawnflags" "8" "model" "*2" }
        { "classname" "func_constructible" "targetname" "nest" "scriptname" "red"
          "spawnflags" "4" "model" "*3" }
        { "classname" "misc_constructiblemarker" "targetname" "clip" "model" "*4" }
        { "classname" "misc_gamemodel" "targetname" "base" "model" "models/base.md3"
          "origin" "500 0 0" "skin" "models/base.skin" }
        { "classname" "misc_gamemodel" "targetname" "flag" "model" "models/flag.md3"
          "origin" "500 0 44" "skin" "models/flag.skin" "modelscale" "0.4" "frames" "190" }
        { "classname" "misc_mg42" "targetname" "gun" "origin" "600 0 0" }
    "#;
    let trigger = inline_box_model([450., -50., 0.], [550., 50., 80.]);
    let hull = inline_box_model([570., -20., 0.], [600., 20., 40.]);
    let clip = inline_box_model([480., -20., 0.], [520., 20., 40.]);
    let mut bridge = MiniBridge::new(world_with_models(
        vec![],
        vec![trigger, hull.clone(), hull, clip],
        ents,
    ));
    bridge.script = Some(
        r#"
        blue {
            trigger setup { trigger site reset }
            built final { trigger site open }
        }
        red {
            trigger setup { trigger site reset }
            built final { trigger site open }
        }
        site {
            trigger reset {
                setstate base default
                setstate flag default
                setstate clip default
                setstate gun invisible
            }
            trigger open {
                setstate base invisible
                setstate flag invisible
                setstate clip invisible
                setstate gun default
            }
        }
        "#,
    );
    let mut host = host_with_pool();
    host.objectives_init(ents, 0, &mut bridge);
    host.mg42_init(ents, 0, &mut bridge);
    host.world_ents_init(ents, 0, &mut bridge);
    // A distant joiner's first snapshot must include both pieces even if
    // their individual origins would normally be culled or staggered.
    let first_snapshot = |host: &NativeVehicleGameHost, bridge: &MiniBridge| {
        use crate::interest::{
            ClientInterestState, DEFAULT_CELL_SIZE, ObserverView, SpatialGrid,
            select_entities_for_observer,
        };
        let states = host.world_ent_tracked();
        let mut grid = SpatialGrid::new(DEFAULT_CELL_SIZE);
        grid.rebuild(&states);
        let observer = ObserverView {
            client_num: 0,
            eye_origin: Vec3::new(-1500., 0., 64.),
            chase_camera: None,
            velocity: Vec3::ZERO,
            team: EntityTeam::Allies,
            view_distance: 1024.,
            byte_budget: 1200,
        };
        let (snapshot, _) = select_entities_for_observer(
            bridge.collision_world(),
            &grid,
            &states,
            &observer,
            &mut ClientInterestState::new(),
        );
        snapshot
    };
    let check = |host: &NativeVehicleGameHost, bridge: &MiniBridge, brush: i32| {
        let unbuilt = brush == 4;
        let states = host.world_ent_tracked();
        let models: Vec<_> = first_snapshot(host, bridge)
            .into_iter()
            .filter(|e| e.e_type == 19)
            .collect();
        assert_eq!(models.len(), if unbuilt { 2 } else { 0 });
        if unbuilt {
            for (name, frames, scale) in [("base", 0, 1.), ("flag", 190, 0.4)] {
                let part = models.iter().find(|e| e.torso_anim == frames).unwrap();
                assert_eq!(part.angles2, Vec3::splat(scale));
                assert_eq!(
                    bridge.get_configstring(64 + part.modelindex as u16),
                    format!("models/{name}.md3")
                );
                assert_eq!(
                    bridge.get_configstring(609 + part.modelindex2 as u16),
                    format!("models/{name}.skin")
                );
            }
        }
        let brushes: Vec<_> = states
            .iter()
            .filter(|e| e.state.e_type == ET_MOVER)
            .map(|e| e.state.modelindex)
            .collect();
        assert_eq!(brushes, [brush]);
        assert_eq!(host.mg42_entity_states().is_empty(), unbuilt);
        let hit = bridge.trace(
            Vec3::new(500., 0., 80.),
            Vec3::new(500., 0., -10.),
            Vec3::ZERO,
            Vec3::ZERO,
            ENTITYNUM_NONE,
            MASK_SOLID,
            false,
        );
        assert_eq!(hit.fraction < 1., unbuilt);
    };
    check(&host, &bridge, 4);
    for (team, enemy, brush) in [
        (EntityTeam::Allies, EntityTeam::Axis, 2),
        (EntityTeam::Axis, EntityTeam::Allies, 3),
    ] {
        assert_eq!(host.objectives.bot_targets().len(), 2);
        let mut engineer = player(Vec3::new(540., 0., 24.), team, 0.);
        engineer.player_class = crate::vehicles::PC_ENGINEER;
        engineer.wire_ps.weapon = crate::vehicles::WP_PLIERS;
        engineer.pm_ps.class_weapon_time = -999_999;
        host.players.insert(0, engineer);
        assert_eq!(host.objective_cursor_hint(0), Some((42, 1)));
        host.objectives_pliers(0, 7_500, 50_000, bridge.collision_world());
        assert_eq!(host.objectives.bot_targets().len(), 1);
        let i = host
            .objectives
            .nearest_in_reach(Vec3::new(540., 0., 24.), |i| {
                host.objectives.can_build(i, team)
            })
            .unwrap();
        assert!(host.objectives.objectives()[i].under_construction());
        host.objectives_pliers(0, 7_500, 64_900, bridge.collision_world());
        host.sync_emplacement_visibility(&mut bridge);
        host.world_ents_frame(64_900, &mut bridge);
        check(&host, &bridge, brush);
        assert!(
            host.objectives
                .bot_targets()
                .iter()
                .all(|o| o.buildable_by == EntityTeam::Neutral)
        );
        assert!(host.objectives.destroy(i, enemy));
        host.sync_emplacement_visibility(&mut bridge);
        host.world_ents_frame(65_000, &mut bridge);
        check(&host, &bridge, 4);
    }
}
