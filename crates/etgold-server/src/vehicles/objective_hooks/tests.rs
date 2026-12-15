use std::collections::HashMap;

use etgold_bsp::{
    EGW_FORMAT_VERSION, EgwBrushPlane, EgwCollisionBrush, EgwInlineModel, EgwManifest, EgwSunLight,
};
use etgold_net::{PlayerState, UserCmd};
use etgold_physics::egw_collision::EgwCollisionWorld;
use etgold_physics::{PmovePlayerState, TraceResult};

use super::*;
use crate::game_abi::GameHost;
use crate::objectives::{CarryableState, ET_ITEM, ITEM_RED_FLAG, PW_REDFLAG};
use crate::vehicles::player::NativePlayer;

struct HookTestBridge {
    world: EgwCollisionWorld,
    configstrings: HashMap<u16, String>,
    commands: Vec<(i32, String)>,
}

impl HookTestBridge {
    fn new(world: EgwCollisionWorld) -> Self {
        Self {
            world,
            configstrings: HashMap::new(),
            commands: Vec::new(),
        }
    }
}

impl GameEngineBridge for HookTestBridge {
    fn print(&mut self, _text: &str) {}
    fn error(&mut self, _text: &str) {}
    fn milliseconds(&self) -> i32 {
        0
    }
    fn cvar_set(&mut self, _name: &str, _value: &str) {}
    fn cvar_integer(&self, _name: &str) -> i32 {
        0
    }
    fn cvar_string(&self, _name: &str) -> String {
        String::new()
    }
    fn argc(&self) -> usize {
        0
    }
    fn argv(&self, _index: usize) -> String {
        String::new()
    }
    fn send_console_command(&mut self, _exec_when: i32, _text: &str) {}
    fn drop_client(&mut self, _client_num: i32, _reason: &str) {}
    fn send_server_command(&mut self, client_num: i32, text: &str) {
        self.commands.push((client_num, text.to_owned()));
    }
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
    fn fs_open_read(&mut self, _path: &str) -> Option<(i32, i32)> {
        None
    }
    fn fs_read(&mut self, _handle: i32, _len: usize) -> Vec<u8> {
        Vec::new()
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

fn world_with_inline(entity_string: &str, inline_models: Vec<EgwInlineModel>) -> EgwCollisionWorld {
    let manifest = EgwManifest {
        version: EGW_FORMAT_VERSION,
        scenario: None,
        name: "objective_hooks_test".to_owned(),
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
        collision_brushes: vec![box_brush([-2048.0, -2048.0, -64.0], [2048.0, 2048.0, 0.0])],
        inline_models,
        portal_areas: Vec::new(),
        bsp_prefabs: Vec::new(),
        territories: Vec::new(),
        materials: Vec::new(),
        grass_layers: Vec::new(),
    };
    EgwCollisionWorld::from_manifest(&manifest, Vec::new())
}

fn spawn_player(host: &mut NativeVehicleGameHost, cid: i32, team: EntityTeam, origin: Vec3) {
    let pm_ps = PmovePlayerState {
        origin,
        ..Default::default()
    };
    let wire_ps = PlayerState {
        client_num: cid,
        origin,
        team_num: i32::from(team.wire_id()),
        ..Default::default()
    };
    let mut p = NativePlayer::new(pm_ps, wire_ps, team, 1_000, Vec3::ZERO);
    p.health = 100;
    p.spectator = false;
    host.players.insert(cid, p);
}

#[test]
fn objective_on_built_and_on_destroyed_fire_world_ent_doors_and_relays() {
    let ents = r#"
{ "classname" "worldspawn" }
{ "classname" "egw_objective" "objective_id" "gate" "objective_name" "Main Gate"
  "origin" "0 0 24" "kind" "destructible" "team" "axis" "rebuildable" "0"
  "on_destroyed_target" "gate_relay"
  "announce_destroyed" "Custom breach announcement!" }
{ "classname" "egw_objective" "objective_id" "bridge" "objective_name" "Bridge"
  "origin" "400 0 24" "kind" "constructible" "team" "allies" "build_time_ms" "1000"
  "requires_objectives" "gate"
  "on_built_target" "bridge_wall" }
{ "classname" "target_relay" "targetname" "gate_relay" "target" "vault_door" }
{ "classname" "func_door" "targetname" "vault_door" "model" "*1"
  "angle" "0" "speed" "200" "locked" "1" }
{ "classname" "func_static" "targetname" "bridge_wall" "model" "*2" "spawnflags" "1" }
"#;
    let inline = vec![
        inline_box_model([100.0, -32.0, 0.0], [164.0, 32.0, 96.0]),
        inline_box_model([300.0, -32.0, 0.0], [364.0, 32.0, 96.0]),
    ];
    let mut bridge = HookTestBridge::new(world_with_inline(ents, inline));
    let mut host = NativeVehicleGameHost::new();
    host.init(1_000, 1, false, &mut bridge).expect("host init");

    // Initially: locked door sits closed at origin 0, START_INVIS func_static is hidden.
    let door_before = host
        .world_ent_states()
        .into_iter()
        .find(|e| e.modelindex == 1)
        .expect("door state");
    assert_eq!(door_before.pos.tr_base, Vec3::ZERO);
    assert!(
        !host.world_ent_states().iter().any(|e| e.modelindex == 2),
        "START_INVIS func_static starts hidden"
    );

    // Blow gate -> on_destroyed_target fires gate_relay -> vault_door starts opening!
    assert!(host.objectives.destroy(0, EntityTeam::Allies));
    host.run_frame(1_100, &mut bridge).expect("frame 1");
    assert!(
        bridge
            .commands
            .iter()
            .any(|(_, cmd)| cmd.contains("Custom breach announcement!")),
        "custom announce_destroyed must be broadcast"
    );
    // Step another frame so the door advances along its linear move trajectory.
    host.run_frame(1_200, &mut bridge).expect("frame 2");
    let door_after = host
        .world_ent_states()
        .into_iter()
        .find(|e| e.modelindex == 1)
        .expect("door state");
    assert!(
        door_after.origin.x > 0.0 || door_after.pos.tr_delta.x > 0.0,
        "locked door should open when targeted via on_destroyed_target -> target_relay"
    );

    // Build bridge -> on_built_target toggles START_INVIS func_static visible & solid.
    assert_eq!(
        host.objectives
            .contribute_build(1, EntityTeam::Allies, 1_000, 1_250),
        Some(BuildOutcome::Completed)
    );
    host.run_frame(1_300, &mut bridge).expect("frame 3");
    assert!(
        host.world_ent_states().iter().any(|e| e.modelindex == 2),
        "on_built_target must reveal START_INVIS func_static"
    );
}

#[test]
fn carryable_host_flow_pickup_death_drop_return_and_dropoff_targets() {
    let ents = r#"
{ "classname" "worldspawn" }
{ "classname" "egw_carryable" "objective_id" "gold" "objective_name" "Gold Crate"
  "team" "allies" "origin" "100 0 24" "radius" "48" "return_secs" "15"
  "respawn_on_capture" "1"
  "on_pickup_target" "pickup_marker"
  "on_return_target" "return_marker"
  "on_capture_target" "capture_marker" }
{ "classname" "egw_dropoff_zone" "objective_id" "truck" "objective_name" "Truck"
  "carryable_id" "gold" "team" "allies" "count_target" "2"
  "origin" "600 0 24" "radius" "96"
  "on_complete_target" "finish_wall"
  "announce_complete" "All gold crates loaded!" }
{ "classname" "func_static" "targetname" "pickup_marker" "model" "*1" "spawnflags" "1" }
{ "classname" "func_static" "targetname" "return_marker" "model" "*2" "spawnflags" "1" }
{ "classname" "func_static" "targetname" "capture_marker" "model" "*3" "spawnflags" "1" }
{ "classname" "func_static" "targetname" "finish_wall" "model" "*4" "spawnflags" "1" }
"#;
    let inline = (0..4)
        .map(|i| {
            inline_box_model(
                [900.0 + i as f32 * 80.0, -16.0, 0.0],
                [932.0 + i as f32 * 80.0, 16.0, 64.0],
            )
        })
        .collect();
    let mut bridge = HookTestBridge::new(world_with_inline(ents, inline));
    let mut host = NativeVehicleGameHost::new();
    host.init(1_000, 1, false, &mut bridge).expect("host init");

    // Carryable starts visible as ET_ITEM at home.
    assert!(
        host.objective_entities()
            .iter()
            .any(|(es, ..)| es.e_type == ET_ITEM && es.modelindex == ITEM_RED_FLAG)
    );

    // Allies player 0 touches carryable -> picks it up, gets PW_REDFLAG, fires pickup_marker.
    spawn_player(
        &mut host,
        0,
        EntityTeam::Allies,
        Vec3::new(100.0, 0.0, 24.0),
    );
    spawn_player(&mut host, 1, EntityTeam::Axis, Vec3::new(300.0, 0.0, 24.0));
    host.run_frame(1_100, &mut bridge).expect("pickup frame");
    assert_eq!(host.players[&0].wire_ps.powerups[PW_REDFLAG], i32::MAX);
    assert!(host.world_ent_states().iter().any(|e| e.modelindex == 1));
    assert!(
        !host
            .objective_entities()
            .iter()
            .any(|(es, ..)| es.e_type == ET_ITEM)
    );

    // Carrier moves to x=300 and dies -> auto-drops on next frame, clears PW_REDFLAG.
    host.players.get_mut(&0).expect("p0").pm_ps.origin = Vec3::new(300.0, 0.0, 24.0);
    host.players.get_mut(&0).expect("p0").health = 0;
    host.run_frame(1_200, &mut bridge).expect("drop frame");
    assert_eq!(host.players[&0].wire_ps.powerups[PW_REDFLAG], 0);
    // Axis player 1 standing at x=300 immediately returns it on the same tick!
    assert_eq!(
        host.objectives.carryables()[0].state,
        CarryableState::AtHome
    );
    assert!(host.world_ent_states().iter().any(|e| e.modelindex == 2));

    // Revive Allies player 0 and complete 2 deliveries to finish dropoff zone.
    host.players.get_mut(&1).expect("p1").pm_ps.origin = Vec3::new(-500.0, 0.0, 24.0);
    for delivery in 0..2 {
        let t = 2_000 + delivery * 200;
        let p0 = host.players.get_mut(&0).expect("p0");
        p0.health = 100;
        p0.pm_ps.origin = Vec3::new(100.0, 0.0, 24.0);
        host.run_frame(t, &mut bridge).expect("pickup");
        assert_eq!(host.players[&0].wire_ps.powerups[PW_REDFLAG], i32::MAX);

        host.players.get_mut(&0).expect("p0").pm_ps.origin = Vec3::new(600.0, 0.0, 24.0);
        host.run_frame(t + 50, &mut bridge).expect("deliver");
        assert_eq!(host.players[&0].wire_ps.powerups[PW_REDFLAG], 0);
    }

    assert!(host.objectives.is_objective_complete("truck"));
    assert!(host.world_ent_states().iter().any(|e| e.modelindex == 4));
    assert!(
        bridge
            .commands
            .iter()
            .any(|(_, cmd)| cmd.contains("All gold crates loaded!"))
    );
}
