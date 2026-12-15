use std::collections::{BTreeMap, HashMap};

use etgold_bsp::{
    EGW_FORMAT_VERSION, EgwBrushPlane, EgwCollisionBrush, EgwHeightfieldTile,
    EgwHeightfieldTileData, EgwManifest, EgwSunLight,
};
use etgold_net::{
    CS_PLAYERS_EXT, CS_VEHICLE_DEFS_BASE, CS_VEHICLE_DEFS_END, UserCmd, angle2short, buttons,
    decode_entity_vehicle_def_id, decode_entity_vehicle_seat, decode_player_vehicle_seat,
    decode_vehicle_def_configstrings,
};
use etgold_physics::bg_classes::{
    PC_COVERTOPS, PC_ENGINEER, PC_MEDIC, PC_SOLDIER, WP_CARBINE, WP_COLT, WP_DYNAMITE, WP_FG42,
    WP_GRENADE_LAUNCHER, WP_GRENADE_PINEAPPLE, WP_K43, WP_K43_SCOPE as BG_WP_K43_SCOPE, WP_KAR98,
    WP_KNIFE, WP_KNIFE_KABAR, WP_LUGER, WP_M7, WP_MEDIC_SYRINGE, WP_MP40, WP_PANZERFAUST,
    WP_PLIERS, WP_SATCHEL, WP_SILENCER, WP_THOMPSON,
};
use etgold_physics::{
    CONTENTS_SOLID, CollisionWorld, ENTITYNUM_NONE, ENTITYNUM_WORLD, EV_FIRE_WEAPON,
    EgwCollisionWorld, EgwHeightfieldData, LinkedEntity, PERS_TEAM, PmType, STAND_MAXS, STAND_MINS,
    STAT_HEALTH, STAT_PLAYER_CLASS, TEAM_SPECTATOR, TraceResult, VehicleDefId, VehicleType,
    format_vehicle_def_hash, owns_weapon, vehicle_spec,
};
use glam::Vec3;

use super::combat::{DamageCause, GIB_HEALTH};
use super::host::NativeVehicleGameHost;
use super::ordnance::ordnance_spec;
use super::player::{
    BULLET_RANGE, HitscanShot, PERS_SPAWN_COUNT, TeamChoice, bullet_weapon_params,
    hitscan_player_damage, parse_team_command, parse_weapon_arg,
};
use super::vehicle_state::{VEHICLE_ENTITY_BASE, VehicleSoundKind, ceiling_checked_exit_fallback};
use crate::game_abi::{GameEngineBridge, GameHost};
use crate::interest::{
    ClientInterestState, DEFAULT_CELL_SIZE, DEFAULT_SNAPSHOT_MTU_BUDGET, EntityTeam, ObserverView,
    SpatialGrid, select_entities_for_observer,
};
use crate::territory::{TerritoryClientSync, TerritoryHostEvent};

mod anim_flow;
mod custom_vehicles_flow;
mod engineer_flow;
mod follow_flow;
mod join_chat_flow;
mod loadout_limits;
mod ordnance_flow;
mod projectile_flow;
mod reinforce_flow;
mod weapon_drop_flow;
mod weapon_rules_flow;
mod world_effects;

struct TestBridge {
    world: Box<dyn CollisionWorld>,
    egw_max_clients: Option<usize>,
    cvars: HashMap<String, String>,
    now_ms: i32,
    cmds: HashMap<i32, UserCmd>,
    argv: Vec<String>,
    configstrings: HashMap<u16, String>,
    server_commands: Vec<(i32, String)>,
    territory_sync: HashMap<i32, TerritoryClientSync>,
    territory_events: Vec<TerritoryHostEvent>,
    link_entity_calls: usize,
    vfs_files: BTreeMap<String, Vec<u8>>,
    open_files: HashMap<i32, (Vec<u8>, usize)>,
    next_file_handle: i32,
}

impl TestBridge {
    fn new(world: EgwCollisionWorld) -> Self {
        Self {
            world: Box::new(world),
            egw_max_clients: None,
            cvars: HashMap::new(),
            now_ms: 0,
            cmds: HashMap::new(),
            argv: Vec::new(),
            configstrings: HashMap::new(),
            server_commands: Vec::new(),
            territory_sync: HashMap::new(),
            territory_events: Vec::new(),
            link_entity_calls: 0,
            vfs_files: BTreeMap::new(),
            open_files: HashMap::new(),
            next_file_handle: 1,
        }
    }

    fn add_vfs_file(&mut self, path: &str, contents: &[u8]) {
        self.vfs_files.insert(path.to_owned(), contents.to_vec());
    }

    fn set_argv(&mut self, args: &[&str]) {
        self.argv = args.iter().map(|s| (*s).to_owned()).collect();
    }
}

impl GameEngineBridge for TestBridge {
    fn print(&mut self, _text: &str) {}
    fn error(&mut self, _text: &str) {}
    fn milliseconds(&self) -> i32 {
        self.now_ms
    }
    fn cvar_set(&mut self, _name: &str, _value: &str) {}
    fn cvar_integer(&self, _name: &str) -> i32 {
        0
    }
    fn egw_max_clients(&self) -> Option<usize> {
        self.egw_max_clients
    }
    fn cvar_string(&self, name: &str) -> String {
        self.cvars.get(name).cloned().unwrap_or_default()
    }
    fn argc(&self) -> usize {
        self.argv.len()
    }
    fn argv(&self, index: usize) -> String {
        self.argv.get(index).cloned().unwrap_or_default()
    }
    fn send_console_command(&mut self, _exec_when: i32, _text: &str) {}
    fn drop_client(&mut self, _client_num: i32, _reason: &str) {}
    fn send_server_command(&mut self, client_num: i32, text: &str) {
        self.server_commands.push((client_num, text.to_owned()));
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
    fn get_usercmd(&self, client_num: i32) -> UserCmd {
        self.cmds.get(&client_num).copied().unwrap_or_default()
    }
    fn next_entity_token(&mut self) -> Option<String> {
        None
    }
    fn fs_get_file_list(&self, dir: &str, ext: &str) -> Vec<String> {
        let prefix = if dir.is_empty() {
            String::new()
        } else {
            format!("{}/", dir.trim_matches('/'))
        };
        let ext_lower = ext.trim().to_ascii_lowercase();
        self.vfs_files
            .keys()
            .filter_map(|path| {
                let rest = path.strip_prefix(&prefix)?;
                if rest.contains('/') {
                    return None;
                }
                if !ext_lower.is_empty() && !rest.to_ascii_lowercase().ends_with(&ext_lower) {
                    return None;
                }
                Some(rest.to_owned())
            })
            .collect()
    }
    fn fs_open_read(&mut self, path: &str) -> Option<(i32, i32)> {
        let data = self.vfs_files.get(path)?.clone();
        let len = i32::try_from(data.len()).ok()?;
        let handle = self.next_file_handle;
        self.next_file_handle += 1;
        self.open_files.insert(handle, (data, 0));
        Some((handle, len))
    }
    fn fs_read(&mut self, handle: i32, len: usize) -> Vec<u8> {
        let Some((data, cursor)) = self.open_files.get_mut(&handle) else {
            return Vec::new();
        };
        let take = data.len().saturating_sub(*cursor).min(len);
        let start = *cursor;
        *cursor += take;
        data[start..start + take].to_vec()
    }
    fn fs_close(&mut self, handle: i32) {
        self.open_files.remove(&handle);
    }
    fn link_entity(&mut self, entity: LinkedEntity) {
        self.link_entity_calls += 1;
        self.world.link_entity(entity);
    }
    fn unlink_entity(&mut self, entity_num: i32) {
        self.world.unlink_entity(entity_num);
    }
    fn collision_world(&self) -> &dyn CollisionWorld {
        self.world.as_ref()
    }
    fn fatal_error(&self) -> Option<&str> {
        None
    }
    fn push_territory_host_event(&mut self, event: TerritoryHostEvent) {
        self.territory_events.push(event);
    }
    fn territory_client_sync(&self, client_num: i32) -> Option<TerritoryClientSync> {
        self.territory_sync.get(&client_num).copied()
    }
}

fn test_host() -> NativeVehicleGameHost {
    let mut host = NativeVehicleGameHost::new();
    host.spawn_shield_ms = 0;
    host
}

fn make_solid_brush(mins: [f32; 3], maxs: [f32; 3]) -> EgwCollisionBrush {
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

fn custom_test_world(entity_string: &str, brushes: Vec<EgwCollisionBrush>) -> EgwCollisionWorld {
    let res = 17u32;
    let tile = EgwHeightfieldTile {
        origin_xy: [-4096.0, -4096.0],
        tile_size: 8192.0,
        resolution: res,
        min_z: -64.0,
        max_z: 64.0,
        height_path: "maps/vehicle_test/tile_0.ehf".to_owned(),
        splat_path: None,
        surface_flags: 0,
        material_layers: Vec::new(),
        layer_surface_flags: Vec::new(),
    };
    let data = EgwHeightfieldTileData {
        width: res,
        height: res,
        min_z: -64.0,
        max_z: 64.0,
        samples: vec![u16::MAX / 2; (res * res) as usize],
    };
    let manifest = EgwManifest {
        version: EGW_FORMAT_VERSION,
        scenario: None,
        name: "vehicle_test".to_owned(),
        world_mins: [-4096.0, -4096.0, -64.0],
        world_maxs: [4096.0, 4096.0, 1024.0],
        navmesh_path: None,
        grass_mask_path: None,
        entity_string: entity_string.to_owned(),
        territory_links: Vec::new(),
        interior_lightmaps: Vec::new(),
        sun: EgwSunLight::default(),
        probe_volume: None,
        command_map: None,
        tiles: vec![tile.clone()],
        instances: Vec::new(),
        collision_brushes: brushes,
        inline_models: Vec::new(),
        portal_areas: Vec::new(),
        bsp_prefabs: Vec::new(),
        territories: Vec::new(),
        materials: Vec::new(),
        grass_layers: Vec::new(),
    };
    EgwCollisionWorld::from_manifest(&manifest, vec![EgwHeightfieldData::new(tile, data)])
}

fn vehicle_test_world() -> EgwCollisionWorld {
    let entity_string = r#"
{
"classname" "team_CTF_redspawn"
"origin" "-710 0 32"
"angle" "0"
}
{
"classname" "team_CTF_bluespawn"
"origin" "710 0 32"
"angle" "180"
}
{
"classname" "vehicle_spawn"
"vehicle_type" "tank"
"team" "axis"
"origin" "-520 0 16"
"angle" "0"
"respawn_time" "2"
}
{
"classname" "vehicle_spawn"
"vehicle_type" "transport_truck"
"team" "allies"
"origin" "520 0 16"
"angle" "180"
"respawn_time" "2"
}
"#;
    custom_test_world(entity_string, Vec::new())
}

#[test]
fn multi_crew_tank_truck_combat_repair_wreck_and_los_exposed_occupants() {
    let mut bridge = TestBridge::new(vehicle_test_world());
    let mut host = test_host();
    host.init(0, 42, false, &mut bridge).expect("init");
    assert_eq!(host.vehicles().len(), 2);

    for cid in [0, 2, 1, 3, 5] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }

    let s0 = host
        .try_enter_nearest_vehicle(0, bridge.collision_world())
        .expect("driver enters tank");
    let s2 = host
        .try_enter_nearest_vehicle(2, bridge.collision_world())
        .expect("gunner enters tank");
    assert_eq!(s0.seat_index, 0);
    assert_eq!(s2.seat_index, 1);
    assert_eq!(s0.vehicle_entity_num, s2.vehicle_entity_num);

    let t1 = host
        .try_enter_nearest_vehicle(1, bridge.collision_world())
        .expect("truck driver");
    let t3 = host
        .try_enter_nearest_vehicle(3, bridge.collision_world())
        .expect("truck pass 1");
    let t5 = host
        .try_enter_nearest_vehicle(5, bridge.collision_world())
        .expect("truck pass 2");
    assert_eq!(t1.seat_index, 0);
    assert_eq!(t3.seat_index, 1);
    assert_eq!(t5.seat_index, 2);

    assert_eq!(
        decode_player_vehicle_seat(&host.client_player_state(0)),
        Some(s0)
    );
    let snap_ents = host.snapshot_entities();
    let es2 = snap_ents
        .iter()
        .find(|e| e.number == 2)
        .expect("client 2 entity");
    assert_eq!(decode_entity_vehicle_seat(es2), Some(s2));

    for step in 1..=20 {
        let t = step * 50;
        bridge.now_ms = t;
        bridge.cmds.insert(
            0,
            UserCmd {
                server_time: t,
                forward_move: 127,
                buttons: if step == 10 {
                    buttons::BUTTON_ATTACK
                } else {
                    0
                },
                angles: [0, angle2short(0.0) as i32, 0],
                ..Default::default()
            },
        );
        bridge.cmds.insert(
            2,
            UserCmd {
                server_time: t,
                buttons: buttons::BUTTON_ATTACK,
                angles: [0, angle2short(45.0) as i32, 0],
                ..Default::default()
            },
        );
        host.client_think(0, &mut bridge).expect("driver think");
        host.client_think(2, &mut bridge).expect("gunner think");
        host.run_frame(t, &mut bridge).expect("run_frame");
    }

    let tank = host.vehicle_by_entity(s0.vehicle_entity_num).expect("tank");
    assert!(tank.move_state.origin.x > -480.0, "tank should drive east");
    assert!(tank.top_mg_heat > 0.0, "top MG firing should build heat");
    assert!(!tank.antilag_history.is_empty());

    let tracked = host.tracked_entities(1000);
    let mut grid = SpatialGrid::new(DEFAULT_CELL_SIZE);
    grid.rebuild(&tracked);
    let observer = ObserverView {
        client_num: 1,
        eye_origin: Vec3::new(520.0, 0.0, 64.0),
        chase_camera: None,
        velocity: Vec3::ZERO,
        team: EntityTeam::Allies,
        view_distance: 4096.0,
        byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
    };
    let mut istate = ClientInterestState::new();
    let (selected, visible_enemies) = select_entities_for_observer(
        bridge.collision_world(),
        &grid,
        &tracked,
        &observer,
        &mut istate,
    );
    assert!(selected.iter().any(|e| e.number == s0.vehicle_entity_num));
    assert!(
        visible_enemies.contains(&2),
        "exposed tank top gunner must be visible"
    );

    let destroyed = host.damage_vehicle(t1.vehicle_entity_num, 500, 1000, bridge.collision_world());
    assert!(destroyed);
    assert!(host.player_seat(1).is_none());
    assert!(host.player_seat(3).is_none());
    assert!(host.player_seat(5).is_none());
    host.run_frame(3500, &mut bridge).expect("respawn frame");
    let truck = host
        .vehicle_by_entity(t1.vehicle_entity_num)
        .expect("truck");
    assert!(!truck.is_destroyed());
    assert_eq!(
        truck.health,
        vehicle_spec(VehicleType::TransportTruck).max_health
    );
}

#[test]
fn client_begin_seeds_clocks_from_level_time_not_process_uptime() {
    let mut bridge = TestBridge::new(vehicle_test_world());
    bridge.now_ms = 600_000;

    let mut host = test_host();
    host.init(100, 7, false, &mut bridge).expect("init");
    host.run_frame(200, &mut bridge).expect("settle frame");
    host.client_begin(0, &mut bridge).expect("client_begin");

    let player = host.players.get(&0).expect("player 0");
    assert_eq!(player.pm_ps.command_time, 200);
    assert_eq!(player.wire_ps.command_time, 200);
    assert_eq!(player.next_personal_fire_ms, 200);
    assert_eq!(player.last_cmd_time, 200);

    let start_x = player.wire_ps.origin.x;
    for step in 1..=5 {
        let t = 200 + step * 50;
        bridge.cmds.insert(
            0,
            UserCmd {
                server_time: t,
                forward_move: 127,
                angles: [0, angle2short(0.0) as i32, 0],
                ..Default::default()
            },
        );
        host.client_think(0, &mut bridge).expect("client_think");
    }
    let moved_ps = host.client_player_state(0);
    assert_eq!(moved_ps.command_time, 456);
    assert!(
        moved_ps.origin.x > start_x + 1.0,
        "player must move immediately when level_time < engine.milliseconds()"
    );
}

#[test]
fn antilag_hitscan_and_cannon_rewind_respects_clamp() {
    let ents = r#"
{ "classname" "team_CTF_redspawn" "origin" "-660 0 32" "angle" "0" }
{ "classname" "team_CTF_bluespawn" "origin" "140 0 32" "angle" "180" }
{ "classname" "vehicle_spawn" "vehicle_type" "tank" "team" "axis" "origin" "-520 0 16" "angle" "0" }
{ "classname" "vehicle_spawn" "vehicle_type" "tank" "team" "allies" "origin" "0 0 16" "angle" "0" }
"#;
    let mut bridge = TestBridge::new(custom_test_world(ents, Vec::new()));
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    for cid in [0, 1, 3] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }
    let s0 = host
        .try_enter_nearest_vehicle(0, bridge.collision_world())
        .expect("axis driver");
    let _s1 = host
        .try_enter_nearest_vehicle(1, bridge.collision_world())
        .expect("allies driver");
    let _s3 = host
        .try_enter_nearest_vehicle(3, bridge.collision_world())
        .expect("allies top gunner");

    host.vehicles[1].record_antilag_sample(100);
    let sample_100 = host.vehicles[1]
        .sample_antilag_at(200, 100)
        .expect("sample at 100");
    assert_eq!(sample_100.exposed_occupants_slice().len(), 1);
    assert_eq!(sample_100.exposed_occupants_slice()[0].0, 3);

    host.vehicles[1].move_state.origin = Vec3::new(0.0, 400.0, 0.0);
    bridge.link_entity(host.vehicles[1].to_linked_entity());
    host.sync_vehicle_occupants(1);
    host.vehicles[1].record_antilag_sample(200);
    host.vehicles[1].record_antilag_sample(250);
    host.last_frame_time = 200;

    GameHost::set_client_ping(&mut host, 0, 100);
    host.apply_hitscan_ray(
        0,
        s0.vehicle_entity_num,
        Vec3::new(-200.0, 16.0, 120.0),
        Vec3::X,
        20,
        200,
        bridge.collision_world(),
    );
    assert_eq!(host.player_health(3), Some(80));
    let events = host.drain_combat_events();
    assert!(events.iter().any(|e| e.attacker == 0
        && e.victim == 3
        && e.hit
        && !e.indirect
        && e.damage == 20));

    host.vehicles[1].record_antilag_sample(500);
    GameHost::set_client_ping(&mut host, 0, 500);
    host.apply_hitscan_ray(
        0,
        s0.vehicle_entity_num,
        Vec3::new(-200.0, 16.0, 120.0),
        Vec3::X,
        20,
        500,
        bridge.collision_world(),
    );
    assert_eq!(host.player_health(3), Some(80));

    host.vehicles[1].move_state.origin = Vec3::new(0.0, 0.0, 0.0);
    bridge.link_entity(host.vehicles[1].to_linked_entity());
    host.vehicles[0].move_state.turret_pitch = 4.0;
    let hp_before = host.vehicles[1].health;
    host.fire_tank_cannon(0, 0, 200, bridge.collision_world());
    assert_eq!(
        host.vehicles[1].health, hp_before,
        "tank cannon must launch a projectile rather than dealing instant hitscan damage"
    );
    for step in 1..=10 {
        host.run_ordnance(200 + step * 25, bridge.collision_world());
    }
    assert_eq!(
        host.vehicles[1].health,
        hp_before - vehicle_spec(VehicleType::Tank).main_cannon_damage
    );
}

#[test]
fn cannon_splash_respects_los_wall_and_enclosed_tank_driver() {
    let ents = r#"
{ "classname" "team_CTF_redspawn" "origin" "-440 0 32" "angle" "0" }
{ "classname" "team_CTF_bluespawn" "origin" "110 0 32" "angle" "180" }
{ "classname" "vehicle_spawn" "vehicle_type" "tank" "team" "axis" "origin" "-300 0 16" "angle" "0" }
{ "classname" "vehicle_spawn" "vehicle_type" "tank" "team" "allies" "origin" "0 -140 16" "angle" "0" }
"#;
    let wall = make_solid_brush([50.0, -200.0, 0.0], [70.0, 200.0, 128.0]);
    let mut bridge = TestBridge::new(custom_test_world(ents, vec![wall]));
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    for cid in [0, 1, 3, 5, 7] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }
    let _ = host
        .try_enter_nearest_vehicle(0, bridge.collision_world())
        .expect("axis driver");

    if let Some(p1) = host.players.get_mut(&1) {
        p1.pm_ps.origin = Vec3::new(110.0, 0.0, 24.0);
        p1.wire_ps.origin = Vec3::new(110.0, 0.0, 24.0);
    }
    if let Some(p3) = host.players.get_mut(&3) {
        p3.pm_ps.origin = Vec3::new(40.0, 100.0, 24.0);
        p3.wire_ps.origin = Vec3::new(40.0, 100.0, 24.0);
    }
    for cid in [5, 7] {
        if let Some(p) = host.players.get_mut(&cid) {
            p.pm_ps.origin = Vec3::new(-40.0, -140.0, 0.0);
            p.wire_ps.origin = Vec3::new(-40.0, -140.0, 0.0);
        }
        let _ = host
            .try_enter_nearest_vehicle(cid, bridge.collision_world())
            .expect("allies tank crew");
    }

    host.vehicles[0].move_state.turret_pitch = 12.0;
    host.fire_tank_cannon(0, 0, 100, bridge.collision_world());
    for step in 1..=10 {
        host.run_ordnance(100 + step * 25, bridge.collision_world());
    }

    assert_eq!(
        host.player_health(1),
        Some(100),
        "solid wall must block cannon splash"
    );
    assert!(
        host.player_health(3).unwrap_or(100) < 100,
        "unoccluded enemy infantry must take cannon splash"
    );
    assert_eq!(
        host.player_health(5),
        Some(100),
        "enclosed Tank driver inside intact tank must be protected from splash"
    );
    assert!(
        host.player_health(7).unwrap_or(100) < 100,
        "exposed Tank top MG gunner must take cannon splash"
    );
    let events = host.drain_combat_events();
    assert!(
        events
            .iter()
            .any(|e| e.attacker == 0 && e.victim == 3 && e.hit && e.indirect)
    );
}

#[test]
fn friendly_fire_blocked_for_occupied_vehicles_and_allowed_for_empty_vehicles() {
    let ents = r#"
{ "classname" "team_CTF_redspawn" "origin" "-660 0 32" "angle" "0" }
{ "classname" "vehicle_spawn" "vehicle_type" "tank" "team" "axis" "origin" "-520 0 16" "angle" "0" }
{ "classname" "vehicle_spawn" "vehicle_type" "tank" "team" "axis" "origin" "-150 0 16" "angle" "0" }
{ "classname" "vehicle_spawn" "vehicle_type" "transport_truck" "team" "axis" "origin" "-150 180 16" "angle" "0" }
"#;
    let mut bridge = TestBridge::new(custom_test_world(ents, Vec::new()));
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    host.client_begin(0, &mut bridge).expect("axis 0");
    host.client_begin(2, &mut bridge).expect("axis 2");
    host.client_begin(4, &mut bridge).expect("axis 4");
    host.client_begin(6, &mut bridge).expect("axis 6");
    let _ = host
        .try_enter_nearest_vehicle(0, bridge.collision_world())
        .expect("axis 0 tank");
    // Occupy friendly tank 1 and truck 2 first so friendly fire is blocked while crewed.
    if let Some(p4) = host.players.get_mut(&4) {
        p4.pm_ps.origin = Vec3::new(-150.0, -90.0, 24.0);
        p4.wire_ps.origin = Vec3::new(-150.0, -90.0, 24.0);
    }
    let _ = host
        .try_enter_nearest_vehicle(4, bridge.collision_world())
        .expect("axis 4 tank 1");
    if let Some(p6) = host.players.get_mut(&6) {
        p6.pm_ps.origin = Vec3::new(-150.0, 240.0, 24.0);
        p6.wire_ps.origin = Vec3::new(-150.0, 240.0, 24.0);
    }
    let _ = host
        .try_enter_nearest_vehicle(6, bridge.collision_world())
        .expect("axis 6 truck 2");

    host.vehicles[0].move_state.turret_pitch = 4.0;
    let friendly_tank_hp = host.vehicles[1].health;
    host.fire_tank_cannon(0, 0, 100, bridge.collision_world());
    for step in 1..=10 {
        host.run_ordnance(100 + step * 25, bridge.collision_world());
    }
    assert_eq!(
        host.vehicles[1].health, friendly_tank_hp,
        "occupied friendly tank must not take friendly cannon damage"
    );

    let friendly_truck_hp = host.vehicles[2].health;
    host.apply_hitscan_ray(
        2,
        2,
        Vec3::new(-320.0, 180.0, 48.0),
        Vec3::X,
        40,
        100,
        bridge.collision_world(),
    );
    assert_eq!(
        host.vehicles[2].health, friendly_truck_hp,
        "occupied friendly truck must not take friendly small-arms damage"
    );

    // Once nobody is inside the friendly vehicles, teammates can damage and blow them up.
    assert!(host.exit_vehicle(4, bridge.collision_world()));
    assert!(host.exit_vehicle(6, bridge.collision_world()));
    host.fire_tank_cannon(0, 0, 5_000, bridge.collision_world());
    for step in 1..=10 {
        host.run_ordnance(5_000 + step * 25, bridge.collision_world());
    }
    assert!(
        host.vehicles[1].health < friendly_tank_hp,
        "empty friendly tank must take friendly explosive damage"
    );
    host.apply_hitscan_ray(
        2,
        2,
        Vec3::new(-320.0, 180.0, 48.0),
        Vec3::X,
        40,
        5_000,
        bridge.collision_world(),
    );
    assert!(
        host.vehicles[2].health < friendly_truck_hp,
        "empty friendly truck must take friendly small-arms damage"
    );
}

#[test]
fn hitscan_hits_exposed_truck_bed_passenger_past_solid_hull_and_unseated_infantry_fires() {
    let ents = r#"
{ "classname" "team_CTF_redspawn" "origin" "-200 22 24" "angle" "0" }
{ "classname" "team_CTF_bluespawn" "origin" "150 0 32" "angle" "180" }
{ "classname" "vehicle_spawn" "vehicle_type" "transport_truck" "team" "allies" "origin" "0 0 16" "angle" "0" }
"#;
    let mut bridge = TestBridge::new(custom_test_world(ents, Vec::new()));
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    for cid in [0, 1, 3] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }
    let _ = host
        .try_enter_nearest_vehicle(1, bridge.collision_world())
        .expect("truck driver");
    let s3 = host
        .try_enter_nearest_vehicle(3, bridge.collision_world())
        .expect("truck bed passenger");
    assert_eq!(s3.seat_index, 1);

    host.bullet_spread = false;
    assert_eq!(host.client_player_state(0).weapon, WP_MP40);
    // `PMF_RESPAWNED`: a fresh spawn cannot fire until attack has been up for one command.
    bridge.cmds.insert(
        0,
        UserCmd {
            server_time: 25,
            weapon: WP_MP40 as u8,
            angles: [angle2short(-15.0) as i32, 0, 0],
            ..Default::default()
        },
    );
    host.client_think(0, &mut bridge)
        .expect("release attack after spawn");
    bridge.cmds.insert(
        0,
        UserCmd {
            server_time: 50,
            buttons: buttons::BUTTON_ATTACK,
            weapon: WP_MP40 as u8,
            // Aim slightly upward into the raised Opel Blitz truck bed (`local_offset.z = 74`)
            // while still passing through the solid truck hull (`z <= 122`).
            angles: [angle2short(-15.0) as i32, 0, 0],
            ..Default::default()
        },
    );
    host.client_think(0, &mut bridge).expect("infantry shoot");
    let events = host.drain_combat_events();
    let hit = events
        .iter()
        .find(|e| e.attacker == 0 && e.victim == 3 && e.hit && !e.indirect)
        .expect("unseated infantry weapon must hit exposed truck bed passenger past hull");
    assert!(
        hit.damage == 18 || (hit.headshot && hit.damage == 40),
        "{hit:?}"
    );
    assert_eq!(host.player_health(3), Some(100 - hit.damage));
    assert_eq!(host.client_player_state(0).ammoclip[WP_MP40 as usize], 29);
}

#[test]
fn top_mg_steps_without_driver_packets_clock_reconciles_and_cooldowns_use_server_time() {
    let mut bridge = TestBridge::new(vehicle_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    for cid in [0, 2, 4] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }
    let s0 = host
        .try_enter_nearest_vehicle(0, bridge.collision_world())
        .expect("driver");
    let _s2 = host
        .try_enter_nearest_vehicle(2, bridge.collision_world())
        .expect("gunner");

    for step in 1..=5 {
        let t = step * 50;
        bridge.cmds.insert(
            2,
            UserCmd {
                server_time: t,
                angles: [0, angle2short(90.0) as i32, 0],
                ..Default::default()
            },
        );
        host.client_think(2, &mut bridge).expect("gunner think");
    }
    let tank = host.vehicle_by_entity(s0.vehicle_entity_num).expect("tank");
    assert!(
        tank.move_state.top_mg_yaw > 30.0,
        "top MG must slew independently even while driver sends no packets"
    );

    bridge.cmds.insert(
        2,
        UserCmd {
            server_time: 300,
            buttons: buttons::BUTTON_ATTACK,
            angles: [0, angle2short(90.0) as i32, 0],
            ..Default::default()
        },
    );
    host.client_think(2, &mut bridge).expect("gunner fire 1");
    let heat_after_1 = host.client_player_state(2).cur_weap_heat;
    assert!(heat_after_1 > 0);
    assert_eq!(host.client_player_state(0).cur_weap_heat, 0);

    host.last_frame_time = 50;
    bridge.cmds.insert(
        2,
        UserCmd {
            server_time: 50_000,
            buttons: buttons::BUTTON_ATTACK,
            angles: [0, angle2short(90.0) as i32, 0],
            ..Default::default()
        },
    );
    host.client_think(2, &mut bridge)
        .expect("gunner fire spoofed");
    assert_eq!(
        host.client_player_state(2).cur_weap_heat,
        heat_after_1,
        "spoofed leading cmd.server_time must not fire early"
    );

    assert!(host.exit_vehicle(2, bridge.collision_world()));
    assert_eq!(host.client_player_state(2).cur_weap_heat, 0);

    assert!(host.exit_vehicle(0, bridge.collision_world()));
    host.run_frame(2000, &mut bridge).expect("unoccupied frame");
    if let Some(p4) = host.players.get_mut(&4) {
        p4.last_cmd_time = 1850;
    }
    let _ = host
        .try_enter_nearest_vehicle(4, bridge.collision_world())
        .expect("new driver enters");
    let start_x = host
        .vehicle_by_entity(s0.vehicle_entity_num)
        .expect("tank")
        .move_state
        .origin
        .x;
    bridge.cmds.insert(
        4,
        UserCmd {
            server_time: 1900,
            forward_move: 127,
            angles: [0, 0, 0],
            ..Default::default()
        },
    );
    host.client_think(4, &mut bridge)
        .expect("lagging driver think");
    let tank = host.vehicle_by_entity(s0.vehicle_entity_num).expect("tank");
    assert!(
        tank.move_state.origin.x > start_x && tank.move_state.velocity.x > 5.0,
        "lagging driver must advance vehicle immediately after unoccupied/driver swap"
    );
}

#[test]
fn enter_repair_los_engineer_ceiling_exit_wreck_lethality_pad_chat_and_team_switch_limbo() {
    let ents = r#"
{ "classname" "team_CTF_redspawn" "origin" "-520 160 32" "angle" "0" }
{ "classname" "team_CTF_bluespawn" "origin" "660 0 32" "angle" "180" }
{ "classname" "vehicle_spawn" "vehicle_type" "tank" "team" "axis" "origin" "-520 0 16" "angle" "0" "respawn_time" "1" }
{ "classname" "vehicle_spawn" "vehicle_type" "transport_truck" "team" "allies" "origin" "520 0 16" "angle" "180" "respawn_time" "1" }
"#;
    let wall = make_solid_brush([-640.0, 90.0, 0.0], [-400.0, 110.0, 128.0]);
    let ceiling = make_solid_brush([-700.0, -120.0, 200.0], [-340.0, 120.0, 230.0]);
    let mut bridge = TestBridge::new(custom_test_world(ents, vec![wall, ceiling]));
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    for cid in [0, 1, 2] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }

    assert!(
        host.try_enter_nearest_vehicle(0, bridge.collision_world())
            .is_none(),
        "solid wall must block vehicle entry"
    );

    host.vehicles[0].health = 500;
    if let Some(p0) = host.players.get_mut(&0) {
        p0.pm_ps.origin = Vec3::new(-520.0, -140.0, 24.0);
        p0.wire_ps.origin = Vec3::new(-520.0, -140.0, 24.0);
    }
    assert!(
        host.repair_nearest_vehicle(0, 1.0, 100, bridge.collision_world())
            .is_none(),
        "non-engineer must not repair vehicles"
    );

    bridge.set_argv(&["class", "engineer"]);
    host.client_command(0, &mut bridge).expect("class cmd");
    assert_eq!(host.player_class(0), Some(PC_ENGINEER));
    assert!(owns_weapon(host.client_player_state(0).weapons, WP_PLIERS));
    if let Some(p0) = host.players.get_mut(&0) {
        p0.pm_ps.origin = Vec3::new(-520.0, 160.0, 24.0);
        p0.wire_ps.origin = Vec3::new(-520.0, 160.0, 24.0);
    }
    assert!(
        host.repair_nearest_vehicle(0, 1.0, 100, bridge.collision_world())
            .is_none(),
        "solid wall must block vehicle repair"
    );
    if let Some(p0) = host.players.get_mut(&0) {
        p0.pm_ps.origin = Vec3::new(-520.0, -140.0, 24.0);
        p0.wire_ps.origin = Vec3::new(-520.0, -140.0, 24.0);
    }
    let repaired = host
        .repair_nearest_vehicle(0, 1.0, 100, bridge.collision_world())
        .expect("engineer with clear LOS repairs");
    assert!(repaired > 500);

    let fallback_pos =
        ceiling_checked_exit_fallback(&host.vehicles[0], 0, bridge.collision_world());
    assert!(
        fallback_pos.z + STAND_MAXS.z <= 200.5,
        "exit fallback must not clip into ceiling: z={}, maxs.z={}",
        fallback_pos.z,
        STAND_MAXS.z
    );
    let tank_state = &host.vehicles[0].move_state;
    let tank_spec = vehicle_spec(tank_state.vehicle_type);
    let in_hull = etgold_physics::trace_oriented_box(
        fallback_pos,
        fallback_pos,
        STAND_MINS,
        STAND_MAXS,
        tank_state.origin,
        tank_state.hull_angles,
        tank_spec.hull_mins,
        tank_spec.hull_maxs,
        CONTENTS_SOLID,
        false,
    );
    assert!(
        !in_hull.start_solid,
        "exit fallback {fallback_pos:?} inside the hull"
    );

    let truck_seat = host
        .try_enter_nearest_vehicle(1, bridge.collision_world())
        .expect("allies enters truck");
    if let Some(p1) = host.players.get_mut(&1) {
        p1.health = 40;
        p1.wire_ps.stats[STAT_HEALTH] = 40;
    }
    assert!(host.damage_vehicle(
        truck_seat.vehicle_entity_num,
        500,
        100,
        bridge.collision_world()
    ));
    // 40 health - 50 ejection damage: wounded at negative health.
    assert!(host.player_health(1).is_some_and(|h| h <= 0));
    assert_eq!(host.client_player_state(1).pm_type, PmType::Dead as i32);

    if let Some(p2) = host.players.get_mut(&2) {
        p2.pm_ps.origin = Vec3::new(520.0, 0.0, 24.0);
        p2.wire_ps.origin = Vec3::new(520.0, 0.0, 24.0);
    }
    host.run_frame(2000, &mut bridge).expect("blocked respawn");
    assert!(
        host.vehicle_by_entity(truck_seat.vehicle_entity_num)
            .expect("truck")
            .is_destroyed(),
        "occupied spawn pad must defer vehicle respawn"
    );
    if let Some(p2) = host.players.get_mut(&2) {
        p2.pm_ps.origin = Vec3::new(800.0, 0.0, 0.0);
        p2.wire_ps.origin = Vec3::new(800.0, 0.0, 0.0);
    }
    host.run_frame(2050, &mut bridge).expect("clear respawn");
    assert!(
        !host
            .vehicle_by_entity(truck_seat.vehicle_entity_num)
            .expect("truck")
            .is_destroyed(),
        "vehicle must respawn once spawn pad clears"
    );

    bridge.server_commands.clear();
    bridge.set_argv(&["say", "hello", "arena"]);
    host.client_command(0, &mut bridge).expect("say");
    assert!(
        bridge
            .server_commands
            .iter()
            .any(|(dst, line)| *dst == -1 && line == "chat \"^7Player0^7: ^2hello arena\" 0")
    );

    bridge.server_commands.clear();
    bridge.set_argv(&["say_team", "push", "east"]);
    host.client_command(0, &mut bridge).expect("say_team");
    assert!(
        bridge
            .server_commands
            .iter()
            .any(|(dst, line)| *dst == 2 && line.starts_with("tchat \"^5push east\" 0 "))
    );
    assert!(
        !bridge.server_commands.iter().any(|(dst, _)| *dst == 1),
        "say_team must not leak to opposing team"
    );

    if let Some(p0) = host.players.get_mut(&0) {
        p0.health = 50;
        p0.wire_ps.stats[STAT_HEALTH] = 50;
    }
    bridge.set_argv(&["team", "axis"]);
    host.client_command(0, &mut bridge).expect("same team");
    assert_eq!(host.player_health(0), Some(50));

    // `SetTeam`: switching while alive is a `MOD_SWITCHTEAM` death straight into limbo on the
    // new team (no corpse, no free heal or respawn) until that team's reinforcement wave.
    host.last_frame_time = 2050;
    bridge.set_argv(&["team", "allies"]);
    host.client_command(0, &mut bridge).expect("switch allies");
    let in_limbo = |host: &NativeVehicleGameHost| {
        let p = host.players.get(&0).expect("p0");
        p.health <= 0 && p.pm_ps.pm_flags.contains(etgold_physics::PmFlags::LIMBO)
    };
    assert_eq!(host.players.get(&0).expect("p0").team, EntityTeam::Allies);
    assert!(in_limbo(&host), "team switch kills into limbo");
    assert!(!host.snapshot_entities().iter().any(|e| e.number == 0));

    // ET has no team-switch cooldown: switching back right away is allowed, still in limbo.
    host.last_frame_time = 3000;
    bridge.set_argv(&["team", "axis"]);
    host.client_command(0, &mut bridge).expect("switch back");
    assert_eq!(host.players.get(&0).expect("p0").team, EntityTeam::Axis);
    assert!(in_limbo(&host));
}

#[test]
fn o1_lookup_sleep_gate_cs_players_ext_and_gamehost_trait_hooks() {
    let mut bridge = TestBridge::new(vehicle_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");

    assert!(host.vehicle_by_entity(VEHICLE_ENTITY_BASE).is_some());
    assert!(host.vehicle_by_entity(VEHICLE_ENTITY_BASE + 1).is_some());
    assert!(host.vehicle_by_entity(VEHICLE_ENTITY_BASE - 1).is_none());
    assert!(host.vehicle_by_entity(VEHICLE_ENTITY_BASE + 2).is_none());
    assert!(host.vehicle_by_entity(-1).is_none());
    assert!(host.vehicle_by_entity(ENTITYNUM_WORLD).is_none());
    assert!(host.vehicle_by_entity(ENTITYNUM_NONE).is_none());

    let links_after_init = bridge.link_entity_calls;
    assert_eq!(links_after_init, 2);
    for step in 1..=10 {
        host.run_frame(step * 50, &mut bridge).expect("idle frame");
    }
    assert_eq!(
        bridge.link_entity_calls, links_after_init,
        "stationary unoccupied vehicles must sleep and skip link_entity"
    );

    host.client_begin(64, &mut bridge).expect("slot 64");
    host.client_begin(127, &mut bridge).expect("slot 127");
    assert!(!bridge.get_configstring(CS_PLAYERS_EXT).is_empty());
    assert!(!bridge.get_configstring(CS_PLAYERS_EXT + 63).is_empty());
    assert!(bridge.get_configstring(689 + 64).is_empty());
    host.client_disconnect(64, &mut bridge)
        .expect("disconnect 64");
    assert!(bridge.get_configstring(CS_PLAYERS_EXT).is_empty());

    host.client_begin(0, &mut bridge).expect("client 0");
    let _ = host
        .try_enter_nearest_vehicle(0, bridge.collision_world())
        .expect("enter tank");
    host.vehicles[0].move_state.turret_pitch = 12.0;
    host.fire_tank_cannon(0, 0, 500, bridge.collision_world());
    for step in 1..=12 {
        host.run_ordnance(500 + step * 25, bridge.collision_world());
    }
    let dyn_host: &mut dyn GameHost = &mut host;
    assert!(
        dyn_host
            .tracked_entities()
            .iter()
            .any(|e| e.state.number == VEHICLE_ENTITY_BASE)
    );
    assert!(
        dyn_host
            .last_sound_events()
            .iter()
            .any(|s| s.kind == VehicleSoundKind::MainCannonFire)
    );
    let drained = dyn_host.drain_combat_events();
    assert!(!drained.is_empty());
    assert!(dyn_host.drain_combat_events().is_empty());
}

#[test]
fn territory_preferred_spawn_rally_consumption_and_cutoff_resupply_blocking() {
    let mut bridge = TestBridge::new(vehicle_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    host.client_begin(0, &mut bridge).expect("client 0");

    let rally_origin = Vec3::new(128.0, -256.0, 40.0);
    host.set_preferred_spawn(0, Some((rally_origin, 90.0)), true);
    host.kill_player(0, 100, bridge.collision_world());
    host.force_limbo(0, 100);
    // Limbo players respawn (at the rally) with their team's next reinforcement wave.
    let wave = run_to_next_wave(&mut host, &mut bridge, 0, 100);
    let ps = host.client_player_state(0);
    assert_eq!(ps.origin, rally_origin);
    assert_eq!(ps.viewangles.y, 90.0);
    assert!(
        bridge
            .territory_events
            .contains(&TerritoryHostEvent::PlayerDied { client_num: 0 })
    );
    assert!(
        bridge
            .territory_events
            .contains(&TerritoryHostEvent::RallyConsumed { client_num: 0 })
    );

    let mp40 = WP_MP40 as usize;
    assert_eq!(host.client_player_state(0).weapon, WP_MP40);
    if let Some(p0) = host.players.get_mut(&0) {
        p0.health = 50;
        p0.wire_ps.stats[STAT_HEALTH] = 50;
        p0.wire_ps.ammo[mp40] = 20;
        p0.pm_ps.ammo[mp40] = 20;
    }
    host.set_client_supplied(0, false);
    assert!(!host.resupply_player(0, 25, 30));
    bridge.server_commands.clear();
    bridge.set_argv(&["resupply"]);
    host.client_command(0, &mut bridge)
        .expect("resupply blocked");
    assert_eq!(host.player_health(0), Some(50));
    assert_eq!(host.client_player_state(0).ammo[mp40], 20);
    assert!(
        bridge
            .server_commands
            .iter()
            .any(|(dst, cmd)| *dst == 0 && cmd.contains("cut off from HQ"))
    );

    host.set_client_supplied(0, true);
    assert!(host.resupply_player(0, 25, 30));
    assert_eq!(host.player_health(0), Some(75));
    assert_eq!(host.client_player_state(0).ammo[mp40], 50);
    assert!(host.resupply_player(0, 0, 500));
    assert_eq!(host.client_player_state(0).ammo[mp40], 90);

    let forward_origin = Vec3::new(-300.0, 200.0, 32.0);
    bridge.territory_sync.insert(
        0,
        TerritoryClientSync {
            supplied: false,
            preferred_spawn: Some((forward_origin, 180.0, false)),
        },
    );
    bridge.territory_events.clear();
    let died = wave + 1_000;
    host.kill_player(0, died, bridge.collision_world());
    host.force_limbo(0, died);
    run_to_next_wave(&mut host, &mut bridge, 0, died);
    assert_eq!(host.client_player_state(0).origin, forward_origin);
    assert!(!host.client_supplied(0));
    assert!(
        !bridge
            .territory_events
            .contains(&TerritoryHostEvent::RallyConsumed { client_num: 0 }),
        "forward spawn must not emit rally_consumed"
    );
}

fn duel_test_world() -> EgwCollisionWorld {
    let ents = r#"
{ "classname" "team_CTF_redspawn" "origin" "-200 0 24" "angle" "0" }
{ "classname" "team_CTF_bluespawn" "origin" "200 0 24" "angle" "180" }
"#;
    custom_test_world(ents, Vec::new())
}

fn think(host: &mut NativeVehicleGameHost, bridge: &mut TestBridge, cid: i32, cmd: UserCmd) {
    bridge.cmds.insert(cid, cmd);
    host.client_think(cid, bridge).expect("client_think");
}

/// Run the two frames around `cid`'s next reinforcement wave after `from` (the frame just before
/// it, then the wave frame on which `SpectatorClientEndFrame`'s phase wraps) and return the wave
/// time. A limbo player respawns on the second frame.
fn run_to_next_wave(
    host: &mut NativeVehicleGameHost,
    bridge: &mut TestBridge,
    cid: i32,
    from: i32,
) -> i32 {
    let team = host.players[&cid].team;
    let wave = host.next_reinforce_ms(team, from).expect("team wave");
    host.run_frame(wave - 1, bridge)
        .expect("frame before the wave");
    host.run_frame(wave, bridge).expect("wave frame");
    wave
}

#[test]
fn spawn_loadouts_follow_team_and_class_tables() {
    let mut bridge = TestBridge::new(duel_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    host.client_begin(0, &mut bridge).expect("axis");
    host.client_begin(1, &mut bridge).expect("allies");

    let axis = host.client_player_state(0);
    assert_eq!(axis.weapon, WP_MP40);
    assert_eq!(i32::from(axis.stats[STAT_PLAYER_CLASS]), PC_SOLDIER);
    assert_eq!((axis.ammoclip[3], axis.ammo[3]), (30, 60));
    for w in [WP_KNIFE, WP_LUGER, WP_MP40, WP_GRENADE_LAUNCHER] {
        assert!(owns_weapon(axis.weapons, w), "axis soldier missing {w}");
    }
    let allies = host.client_player_state(1);
    assert_eq!(allies.weapon, WP_THOMPSON);
    for w in [WP_KNIFE_KABAR, WP_COLT, WP_THOMPSON, WP_GRENADE_PINEAPPLE] {
        assert!(owns_weapon(allies.weapons, w), "allied soldier missing {w}");
    }
    assert!(bridge.get_configstring(689).contains("\\t\\1\\c\\0"));

    let ents = host.snapshot_entities();
    assert_eq!(
        ents.iter().find(|e| e.number == 1).map(|e| e.weapon),
        Some(WP_THOMPSON)
    );

    // `PMF_RESPAWNED` (bg_pmove): a fresh spawn ignores weapon changes until one command
    // carries the current weapon with attack released, as a real client sends after spawning.
    let mut t = 50;
    let current = host.client_player_state(0).weapon as u8;
    think(
        &mut host,
        &mut bridge,
        0,
        UserCmd {
            server_time: t,
            weapon: current,
            ..Default::default()
        },
    );
    for _ in 0..40 {
        t += 50;
        think(
            &mut host,
            &mut bridge,
            0,
            UserCmd {
                server_time: t,
                weapon: WP_LUGER as u8,
                ..Default::default()
            },
        );
    }
    assert_eq!(host.client_player_state(0).weapon, WP_LUGER);
    for weapon in [WP_K43 as u8, WP_PANZERFAUST as u8, 200, 255] {
        for _ in 0..20 {
            t += 50;
            think(
                &mut host,
                &mut bridge,
                0,
                UserCmd {
                    server_time: t,
                    weapon,
                    ..Default::default()
                },
            );
        }
        assert_eq!(host.client_player_state(0).weapon, WP_LUGER, "{weapon}");
    }
}

#[test]
fn pmove_fire_events_drive_hitscan_damage_ammo_and_entity_events() {
    let mut bridge = TestBridge::new(duel_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    host.bullet_spread = false;
    host.client_begin(0, &mut bridge).expect("axis shooter");
    host.client_begin(1, &mut bridge).expect("allied target");

    if let Some(p1) = host.players.get_mut(&1) {
        p1.pm_ps.origin = Vec3::new(200.0, 0.0, 40.0);
        p1.wire_ps.origin = Vec3::new(200.0, 0.0, 40.0);
    }
    let attack = |server_time| UserCmd {
        server_time,
        buttons: buttons::BUTTON_ATTACK,
        weapon: WP_MP40 as u8,
        ..Default::default()
    };
    // `PMF_RESPAWNED` blocks fire until attack is released once after spawning.
    let release = UserCmd {
        server_time: 25,
        weapon: WP_MP40 as u8,
        ..Default::default()
    };
    think(&mut host, &mut bridge, 0, release);
    assert!(
        (host.client_player_state(0).pm_flags & etgold_physics::PmFlags::RESPAWNED.bits() as i32)
            == 0,
        "released attack clears PMF_RESPAWNED"
    );
    think(&mut host, &mut bridge, 0, attack(50));
    assert_eq!(host.player_health(1), Some(100 - 18), "MP40 body shot");
    // `G_DamageExt` knockback along the shot: `18 * g_knockback / 200` u/s plus
    // `PMF_TIME_KNOCKBACK`.
    let victim = host.client_player_state(1);
    assert!(
        (victim.velocity.length() - 18.0 * 1000.0 / 200.0).abs() < 0.5 && victim.velocity.x > 85.0,
        "{:?}",
        victim.velocity
    );
    assert!(victim.pm_flags & etgold_physics::PmFlags::TIME_KNOCKBACK.bits() as i32 != 0);
    let ps = host.client_player_state(0);
    assert_eq!(ps.ammoclip[3], 29, "the shot comes out of the clip");
    assert!(ps.events.contains(&EV_FIRE_WEAPON));
    let shooter = host
        .snapshot_entities()
        .into_iter()
        .find(|e| e.number == 0)
        .expect("shooter entity");
    assert_eq!(shooter.weapon, WP_MP40);
    assert!(shooter.event_sequence > 0);
    assert!(shooter.events.contains(&EV_FIRE_WEAPON));
    // Feedback survives culling the distant impact and never plays twice.
    assert!(ps.events.iter().zip(&ps.event_parms).any(|(&evt, &parm)| {
        evt == super::hitbox::EV_PLAYER_HIT && parm == super::hitbox::HIT_BODYSHOT
    }));
    let bullet = host
        .snapshot_entities()
        .into_iter()
        .find(|e| e.e_type == super::ordnance::ET_EVENTS + super::hitbox::EV_BULLET)
        .expect("EV_BULLET temp entity");
    assert_eq!(
        (
            bullet.other_entity_num,
            bullet.other_entity_num2,
            bullet.modelindex,
            bullet.weapon
        ),
        (0, 1, super::hitbox::HIT_NONE, WP_MP40)
    );

    let mut t = 50;
    while t < 1050 {
        t += 50;
        think(&mut host, &mut bridge, 0, attack(t));
    }
    let fired = 30 - i32::from(host.client_player_state(0).ammoclip[3]);
    assert!((6..=9).contains(&fired), "fired {fired} rounds in ~1 s");
    // Rounds after the kill keep hitting the wounded body, but bullets never gib it.
    assert!(
        host.player_health(1)
            .is_some_and(|h| h <= 0 && h > GIB_HEALTH),
        "six body shots kill"
    );

    host.respawn_player(1, t);
    if let Some(p1) = host.players.get_mut(&1) {
        p1.pm_ps.origin = Vec3::new(200.0, 0.0, 24.0);
        p1.wire_ps.origin = Vec3::new(200.0, 0.0, 24.0);
    }
    let _ = host.drain_combat_events();
    for _ in 0..10 {
        t += 50;
        think(&mut host, &mut bridge, 0, attack(t));
    }
    let events = host.drain_combat_events();
    // First head shot: max(50, 36) less the helmet's 20%; the hat is lost (`EV_LOSE_HAT`,
    // `EF_HEADSHOT`), so the next ones do the full 50.
    let head_damage: Vec<i32> = events
        .iter()
        .filter(|e| e.victim == 1 && e.headshot)
        .map(|e| e.damage)
        .collect();
    assert_eq!(head_damage.first(), Some(&40), "{events:?}");
    assert!(head_damage[1..].contains(&50), "{events:?}");
    let target = host.client_player_state(1);
    assert!(target.e_flags & etgold_physics::EntityFlags::HEADSHOT.bits() as i32 != 0);
    assert!(target.events.contains(&super::hitbox::EV_LOSE_HAT));
}

#[test]
fn limbo_team_and_class_commands_latch_join_and_spectate() {
    let mut bridge = TestBridge::new(duel_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    host.client_begin(0, &mut bridge).expect("begin");
    let spawn_count =
        |host: &NativeVehicleGameHost| host.client_player_state(0).persistant[PERS_SPAWN_COUNT];
    let first_spawn = spawn_count(&host);

    bridge.set_argv(&["team", "r", "1", "0", "0"]);
    host.client_command(0, &mut bridge).expect("medic");
    assert_eq!(host.player_class(0), Some(PC_MEDIC));
    let ps = host.client_player_state(0);
    assert!(owns_weapon(ps.weapons, WP_MEDIC_SYRINGE));
    assert_eq!(i32::from(ps.stats[STAT_PLAYER_CLASS]), PC_MEDIC);
    assert!(
        spawn_count(&host) != first_spawn,
        "re-equip is a cgame respawn"
    );
    assert!(bridge.get_configstring(689).contains("\\c\\1"));

    // A live class change right after spawning only latches (`Cmd_Team_f`, no grace window).
    bridge.set_argv(&["team", "r", "2", "0", "0"]);
    host.client_command(0, &mut bridge).expect("engineer");
    assert_eq!(host.player_class(0), Some(PC_MEDIC));
    assert!(!owns_weapon(host.client_player_state(0).weapons, WP_PLIERS));
    assert!(bridge.get_configstring(689).contains("\\c\\1\\lc\\2"));

    host.last_frame_time = 10_000;
    bridge.set_argv(&["team", "r", "4", &WP_K43.to_string(), "0"]);
    host.client_command(0, &mut bridge).expect("covert ops");
    assert_eq!(host.player_class(0), Some(PC_MEDIC));
    assert!(owns_weapon(
        host.client_player_state(0).weapons,
        WP_MEDIC_SYRINGE
    ));
    host.kill_player(0, 10_000, bridge.collision_world());
    host.force_limbo(0, 10_000);
    let wave = run_to_next_wave(&mut host, &mut bridge, 0, 10_000);
    assert_eq!(host.player_class(0), Some(PC_COVERTOPS));
    let ps = host.client_player_state(0);
    assert_eq!(ps.weapon, WP_K43);
    for w in [WP_K43, BG_WP_K43_SCOPE, WP_SILENCER, WP_SATCHEL] {
        assert!(owns_weapon(ps.weapons, w), "covert ops missing {w}");
    }

    let now = wave + 10_000;
    host.last_frame_time = now;
    bridge.set_argv(&["team", "r", "99", "-7", "4096"]);
    host.client_command(0, &mut bridge).expect("garbage");
    bridge.set_argv(&["class", "c", "999999999999", "x"]);
    host.client_command(0, &mut bridge).expect("garbage class");
    assert_eq!(host.player_class(0), Some(PC_COVERTOPS));

    bridge.set_argv(&["team", "s", "0", "0", "0"]);
    host.client_command(0, &mut bridge).expect("spectate");
    let ps = host.client_player_state(0);
    assert_eq!(i32::from(ps.persistant[PERS_TEAM]), TEAM_SPECTATOR);
    assert_eq!(ps.pm_type, PmType::Noclip as i32);
    assert_eq!(ps.weapons, [0, 0]);
    assert!(!host.snapshot_entities().iter().any(|e| e.number == 0));
    assert!(bridge.get_configstring(689).contains("\\t\\3"));

    // Joining a team mid-match starts in limbo (`ClientBegin`), deployed by the next wave.
    let joined = now + 1_000;
    host.last_frame_time = joined;
    bridge.set_argv(&["team", "b", "2", &WP_CARBINE.to_string(), "0"]);
    host.client_command(0, &mut bridge).expect("join allies");
    assert_eq!(
        host.players.get(&0).map(|p| p.team),
        Some(EntityTeam::Allies)
    );
    assert_eq!(host.player_class(0), Some(PC_ENGINEER));
    let ps = host.client_player_state(0);
    assert_eq!(i32::from(ps.persistant[PERS_TEAM]), 2);
    assert_ne!(
        ps.pm_flags & etgold_physics::PmFlags::LIMBO.bits() as i32,
        0
    );
    assert!(!host.snapshot_entities().iter().any(|e| e.number == 0));
    run_to_next_wave(&mut host, &mut bridge, 0, joined);
    let ps = host.client_player_state(0);
    assert_eq!(ps.weapon, WP_CARBINE);
    assert_eq!(ps.pm_type, PmType::Normal as i32);
    for w in [WP_CARBINE, WP_M7, WP_PLIERS, WP_DYNAMITE, WP_COLT] {
        assert!(owns_weapon(ps.weapons, w), "allied engineer missing {w}");
    }
    assert!(host.snapshot_entities().iter().any(|e| e.number == 0));
}

#[test]
fn weapon_params_parsing_and_damage_rules() {
    assert_eq!(
        parse_team_command("r"),
        Some(TeamChoice::Team(EntityTeam::Axis))
    );
    assert_eq!(
        parse_team_command("Allies"),
        Some(TeamChoice::Team(EntityTeam::Allies))
    );
    assert_eq!(parse_team_command("s"), Some(TeamChoice::Spectator));
    assert_eq!(parse_team_command("auto"), Some(TeamChoice::Auto));
    assert_eq!(parse_team_command("purple"), None);
    assert_eq!(parse_weapon_arg(" 23 "), WP_KAR98);
    for junk in ["", "-1", "0", "56", "65536", "abc"] {
        assert_eq!(parse_weapon_arg(junk), 0, "{junk}");
    }

    let mp40 = bullet_weapon_params(WP_MP40).expect("mp40");
    assert_eq!((mp40.damage, mp40.falloff, mp40.scoped), (18, true, false));
    let k43 = bullet_weapon_params(BG_WP_K43_SCOPE).expect("scoped k43");
    assert_eq!((k43.damage, k43.scoped), (50, true));
    assert_eq!(bullet_weapon_params(WP_KAR98).map(|b| b.damage), Some(34));
    assert_eq!(bullet_weapon_params(WP_FG42).map(|b| b.damage), Some(16));
    assert!(bullet_weapon_params(WP_PLIERS).is_none());
    assert!(bullet_weapon_params(WP_MEDIC_SYRINGE).is_none());
    assert!(ordnance_spec(WP_PANZERFAUST).is_some());
    assert!(ordnance_spec(WP_MP40).is_none());

    let shot = HitscanShot {
        damage: 18,
        range: BULLET_RANGE,
        falloff: true,
        headshot_bonus: true,
        antilag: true,
        cause: DamageCause::default(),
    };
    // `G_DamageFalloff(dist, 0.5)` is linear: 75% at 2000 u, floor 50% from 2500 u.
    assert_eq!(hitscan_player_damage(shot, 1000.0, false, true), 18);
    assert_eq!(hitscan_player_damage(shot, 2000.0, false, true), 13);
    assert_eq!(hitscan_player_damage(shot, 4000.0, false, true), 9);
    // Head shots: max(50, 2x), then the helmet takes 20% off the first one.
    assert_eq!(hitscan_player_damage(shot, 100.0, true, false), 50);
    assert_eq!(hitscan_player_damage(shot, 100.0, true, true), 40);
    // Long-range SMG head shots also get `G_DamageFalloff(dist, 0.8)` after the doubling.
    assert_eq!(hitscan_player_damage(shot, 4000.0, true, false), 9);
    assert_eq!(hitscan_player_damage(shot, 4000.0, true, true), 7);
    let rifle = HitscanShot {
        damage: 34,
        falloff: false,
        ..shot
    };
    assert_eq!(hitscan_player_damage(rifle, 4000.0, true, false), 68);
    assert_eq!(hitscan_player_damage(rifle, 4000.0, true, true), 54);
    let scoped = HitscanShot {
        damage: 50,
        falloff: false,
        cause: DamageCause::new(
            super::ordnance::means_of_death::MOD_K43_SCOPE,
            BG_WP_K43_SCOPE,
        ),
        ..shot
    };
    // The scoped K43 / Garand ignore the helmet.
    assert_eq!(hitscan_player_damage(scoped, 4000.0, true, true), 100);
    // No head-shot bonus when the MOD has no head shots (knife, MGs).
    let mg = HitscanShot {
        headshot_bonus: false,
        ..rifle
    };
    assert_eq!(hitscan_player_damage(mg, 100.0, true, true), 34);
    assert!(
        !HitscanShot::for_bullet_weapon(WP_KNIFE, bullet_weapon_params(WP_KNIFE).expect("knife"))
            .headshot_bonus
    );
    assert!(HitscanShot::for_bullet_weapon(WP_MP40, mp40).headshot_bonus);
}

const CUSTOM_JEEP_TOML: &str = r#"
schema_version = 1
name = "jeep"
display_name = "Recon Jeep"
class = "wheeled"

[hull]
mins = [-76.0, -38.0, 0.0]
maxs = [76.0, 38.0, 68.0]
mass_kg = 1100.0
ground_clearance = 14.0
deck_height = 56.0
superstructure_half_length = 0.0

[handling]
max_forward_speed = 520.0
max_reverse_speed = 160.0
acceleration = 360.0
brake_decel = 480.0
rolling_drag = 1.2
lateral_grip = 8.5
turn_rate_deg_per_sec = 82.0
max_steer_angle_deg = 36.0
wheel_radius = 16.0
step_height = 20.0
max_climb_deg = 32.0

[suspension]
probes = [
    [52.0, 30.0],
    [52.0, -30.0],
    [-52.0, 30.0],
    [-52.0, -30.0],
]
sag = 6.0
travel = 12.0
droop = 10.0
damping = 0.4
tilt_rate = 11.0
body_pitch_per_g = 5.0
body_roll_per_g = 6.0

[health]
max_health = 180
default_respawn_ms = 20000

[health.damage_multipliers]
bullet = 0.5
explosive = 1.0
anti_tank = 1.5
satchel = 1.5
landmine = 1.5
airstrike = 1.0
artillery = 1.0
flamethrower = 0.8

[[seats]]
label = "Driver"
role = "driver"
attach_tag = "tag_seat_driver"
local_offset = [10.0, 14.0, 28.0]
eye_offset = [0.0, 0.0, 24.0]
exposed = true
attached_to_turret = false
can_fire_personal_weapon = false
pitch_min_deg = -35.0
pitch_max_deg = 35.0
exit_local_offset = [10.0, 68.0, 0.0]

[[seats]]
label = "Rear MG"
role = "gunner"
attach_tag = "tag_seat_mg"
local_offset = [-36.0, 0.0, 36.0]
eye_offset = [0.0, 0.0, 28.0]
exposed = true
attached_to_turret = false
can_fire_personal_weapon = false
weapon_slot = "top_mg"
pitch_min_deg = -45.0
pitch_max_deg = 15.0
exit_local_offset = [-104.0, 0.0, 0.0]

[[seats]]
label = "Shotgun"
role = "passenger"
attach_tag = "tag_seat_pass_1"
local_offset = [10.0, -14.0, 28.0]
eye_offset = [0.0, 0.0, 24.0]
exposed = true
attached_to_turret = false
can_fire_personal_weapon = true
pitch_min_deg = -70.0
pitch_max_deg = 55.0
exit_local_offset = [10.0, -68.0, 0.0]

[weapons.top_mg]
weapon_ref = "mg42"
pivot_offset = [-36.0, 0.0, 56.0]
muzzle_tag = "tag_muzzle_top_mg"
fire_interval_ms = 90
damage = 18
heat_per_shot = 10
cool_per_sec = 70.0
slew_deg_per_sec = 210.0

[render]
model_lod0 = "models/vehicles/jeep_lod0.glb"
model_lod1 = "models/vehicles/jeep_lod1.glb"
hull_node = "hull"
top_mg_node = "top_mg_mount"
wheel_nodes = ["wheel_fl", "wheel_fr", "wheel_rl", "wheel_rr"]
steerable_wheel_nodes = ["wheel_fl", "wheel_fr"]
"#;

#[test]
fn custom_vehicle_toml_spawns_drives_guns_exits_and_skips_unknown_types() {
    let ents = r#"
{ "classname" "team_CTF_redspawn" "origin" "-140 0 32" "angle" "0" }
{ "classname" "team_CTF_bluespawn" "origin" "420 0 32" "angle" "180" }
{ "classname" "vehicle_spawn" "vehicle_type" "jeep" "team" "axis" "origin" "0 0 16" "angle" "0" }
{ "classname" "vehicle_spawn" "vehicle_type" "hovercraft" "team" "allies" "origin" "260 0 16" }
"#;
    let mut bridge = TestBridge::new(custom_test_world(ents, Vec::new()));
    bridge.add_vfs_file("vehicles/jeep.vehicle.toml", CUSTOM_JEEP_TOML.as_bytes());
    bridge.add_vfs_file("vehicles/broken.vehicle.toml", b"not valid toml {{{");

    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");

    // Unknown `hovercraft` spawn was skipped cleanly without panicking; only `jeep` spawned.
    assert_eq!(host.vehicles().len(), 1);
    let jeep = &host.vehicles()[0];
    assert_eq!(jeep.def_id, VehicleDefId(VehicleDefId::FIRST_CUSTOM_ID));
    assert_eq!(jeep.spawn.vehicle_type_name, "jeep");
    assert_eq!(jeep.health, 180);
    assert_eq!(jeep.seat_count(), 3);

    // Configstring publication contains custom `jeep` with exact VFS path & canonical hash.
    let cs_slots: Vec<(u16, String)> = (CS_VEHICLE_DEFS_BASE..CS_VEHICLE_DEFS_END)
        .map(|i| (i, bridge.get_configstring(i)))
        .collect();
    let decoded = decode_vehicle_def_configstrings(cs_slots.iter().map(|(i, s)| (*i, s.as_str())))
        .expect("decode vehicle def configstrings");
    assert_eq!(decoded.len(), 1);
    assert_eq!(decoded[0].id, VehicleDefId::FIRST_CUSTOM_ID);
    assert_eq!(decoded[0].name, "jeep");
    assert_eq!(decoded[0].vfs_path, "vehicles/jeep.vehicle.toml");
    assert_eq!(
        decoded[0].content_hash,
        format_vehicle_def_hash(CUSTOM_JEEP_TOML)
    );

    // Wire EntityState encodes custom `def_id` (`2` -> `modelindex = 3`).
    let jeep_es = jeep.to_entity_state(0);
    assert_eq!(
        decode_entity_vehicle_def_id(&jeep_es),
        Some(VehicleDefId::FIRST_CUSTOM_ID)
    );
    assert_eq!(jeep_es.modelindex, 3);

    // Board, drive forward through `vmove_with_spec`, fire rear MG, and exit safely.
    host.client_begin(0, &mut bridge).expect("axis driver");
    host.client_begin(2, &mut bridge).expect("axis gunner");
    if let Some(p0) = host.players.get_mut(&0) {
        p0.pm_ps.origin = Vec3::new(0.0, 70.0, 24.0);
        p0.wire_ps.origin = p0.pm_ps.origin;
    }
    if let Some(p2) = host.players.get_mut(&2) {
        p2.pm_ps.origin = Vec3::new(-40.0, 70.0, 24.0);
        p2.wire_ps.origin = p2.pm_ps.origin;
    }
    let s0 = host
        .try_enter_nearest_vehicle(0, bridge.collision_world())
        .expect("driver boards jeep");
    let s2 = host
        .try_enter_nearest_vehicle(2, bridge.collision_world())
        .expect("gunner boards jeep");
    assert_eq!(s0.seat_index, 0);
    assert_eq!(s2.seat_index, 1);

    let start_x = host.vehicles()[0].move_state.origin.x;
    for step in 1..=25 {
        let t = step * 40;
        host.last_frame_time = t;
        let cmd = UserCmd {
            server_time: t,
            forward_move: 127,
            ..UserCmd::default()
        };
        think(&mut host, &mut bridge, 0, cmd);
    }
    assert!(
        host.vehicles()[0].move_state.origin.x > start_x + 25.0,
        "custom jeep must accelerate forward via vmove_with_spec"
    );

    // Rear MG gunner fires and builds heat according to custom `[weapons.top_mg]`.
    let gunner_cmd = UserCmd {
        server_time: 1040,
        buttons: buttons::BUTTON_ATTACK,
        ..UserCmd::default()
    };
    host.last_frame_time = 1040;
    think(&mut host, &mut bridge, 2, gunner_cmd);
    assert!(host.vehicles()[0].top_mg_heat >= 10.0);

    // Custom `damage_multipliers.bullet = 0.5` scales enemy small-arms hits on the jeep hood.
    host.client_begin(1, &mut bridge).expect("allies shooter");
    let hp_before = host.vehicles()[0].health;
    let jeep_pos = host.vehicles()[0].move_state.origin;
    host.apply_hitscan_ray(
        1,
        1,
        Vec3::new(jeep_pos.x + 56.0, jeep_pos.y + 180.0, jeep_pos.z + 24.0),
        -Vec3::Y,
        40,
        1080,
        bridge.collision_world(),
    );
    assert_eq!(host.vehicles()[0].health, hp_before - 20);

    // Driver exits cleanly outside the custom hull.
    assert!(host.exit_vehicle(0, bridge.collision_world()));
    assert!(host.player_seat(0).is_none());

    // Bot vehicle snapshot exposes custom `def_id` and `spec`.
    let snaps = host.bot_vehicle_snapshots(&|_| false);
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0].def_id, VehicleDefId(VehicleDefId::FIRST_CUSTOM_ID));
    assert_eq!(snaps[0].spec.name, "jeep");
    assert_eq!(snaps[0].seats.len(), 3);
}

#[test]
fn moving_tank_crushes_enemy_infantry_and_pushes_teammates_aside() {
    use super::ordnance::{ET_EVENTS, EV_OBITUARY, means_of_death};

    let mut bridge = TestBridge::new(vehicle_test_world());
    let mut host = test_host();
    host.init(0, 42, false, &mut bridge).expect("init");
    for cid in [0, 1, 2] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }
    let seat = host
        .try_enter_nearest_vehicle(0, bridge.collision_world())
        .expect("axis driver enters tank");
    assert_eq!(seat.seat_index, 0);

    // Allied infantry (1) and an Axis teammate (2) stand ~60 units ahead of the tank's nose.
    let ahead_x = host.vehicles[0].move_state.origin.x + 144.0 + 18.0 + 60.0;
    for (cid, y) in [(1, 30.0), (2, -40.0)] {
        if let Some(p) = host.players.get_mut(&cid) {
            p.pm_ps.origin = Vec3::new(ahead_x, y, 25.0);
            p.wire_ps.origin = p.pm_ps.origin;
        }
    }

    let mut crushed_obituary = None;
    for step in 1..=40 {
        let t = step * 50;
        bridge.now_ms = t;
        bridge.cmds.insert(
            0,
            UserCmd {
                server_time: t,
                forward_move: 127,
                angles: [0, angle2short(0.0) as i32, 0],
                ..Default::default()
            },
        );
        host.client_think(0, &mut bridge).expect("driver think");
        host.run_frame(t, &mut bridge).expect("run_frame");
        if crushed_obituary.is_none() && host.player_health(1).is_some_and(|h| h <= 0) {
            crushed_obituary = host
                .snapshot_entities()
                .into_iter()
                .find(|e| e.e_type == ET_EVENTS + EV_OBITUARY && e.other_entity_num == 1);
        }
    }

    assert_eq!(
        host.player_health(1),
        Some(GIB_HEALTH - 1),
        "enemy run over by the tank is gibbed"
    );
    assert!(
        host.players[&1]
            .pm_ps
            .pm_flags
            .contains(etgold_physics::PmFlags::LIMBO),
        "a crushed body cannot be revived"
    );
    let obituary = crushed_obituary.expect("crush obituary");
    assert_eq!(
        (obituary.other_entity_num2, obituary.event_parm),
        (0, means_of_death::MOD_CRUSH),
        "crush kill credited to the driver"
    );

    // No friendly fire: the teammate is shoved along in front of the nose instead.
    assert_eq!(host.player_health(2), Some(100));
    let tank = &host.vehicles[0];
    let nose_x = tank.move_state.origin.x + 144.0;
    let mate = host.players[&2].pm_ps.origin;
    assert!(
        mate.x > ahead_x + 40.0,
        "teammate pushed forward, got {mate:?}"
    );
    assert!(
        mate.x - 18.0 >= nose_x - 2.0,
        "teammate kept out of the hull: player {mate:?}, nose x {nose_x}"
    );
}

#[test]
fn client_observer_eyes_returns_chase_camera_for_tank_driver_only() {
    let mut bridge = TestBridge::new(vehicle_test_world());
    let mut host = test_host();
    host.init(0, 42, false, &mut bridge).expect("init");
    for cid in [0, 1, 2, 4] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }

    // Client 0 -> Tank driver (seat 0); Client 2 -> Tank top MG gunner (seat 1);
    // Client 1 -> Transport truck driver (seat 0); Client 4 -> stays on foot.
    let s0 = host
        .try_enter_nearest_vehicle(0, bridge.collision_world())
        .expect("tank driver");
    let s2 = host
        .try_enter_nearest_vehicle(2, bridge.collision_world())
        .expect("tank gunner");
    let t1 = host
        .try_enter_nearest_vehicle(1, bridge.collision_world())
        .expect("truck driver");
    assert_eq!(s0.seat_index, 0);
    assert_eq!(s2.seat_index, 1);
    assert_eq!(t1.seat_index, 0);

    let world = bridge.collision_world();

    let ps0 = host.client_player_state(0);
    let (eye0, chase0) = host.client_observer_eyes(&ps0, world);
    let chase0 = chase0.expect("tank driver must receive a third-person chase camera");
    let tank = host.vehicle_by_entity(s0.vehicle_entity_num).expect("tank");
    assert!(
        chase0.eye_origin.z > eye0.z,
        "tank chase camera ({:?}) should sit above the 1P turret optic ({:?})",
        chase0.eye_origin,
        eye0
    );
    assert!(
        chase0
            .pivot_origin
            .is_some_and(|p| p.z > tank.move_state.origin.z + 100.0),
        "tank chase pivot should be elevated above hull: {:?}",
        chase0.pivot_origin
    );

    let ps2 = host.client_player_state(2);
    let (_, chase2) = host.client_observer_eyes(&ps2, world);
    assert!(
        chase2.is_none(),
        "tank top MG gunner stays first-person with no chase camera"
    );

    let ps1 = host.client_player_state(1);
    let (eye1, chase1) = host.client_observer_eyes(&ps1, world);
    let truck = host
        .vehicle_by_entity(t1.vehicle_entity_num)
        .expect("truck");
    let truck_pose =
        etgold_physics::vehicle_seat_world_transform_with_spec(&truck.move_state, &truck.spec, 0)
            .expect("truck driver seat pose");
    assert!(
        (eye1 - truck_pose.eye_origin).length() < 1e-3,
        "truck driver primary eye must match seat eye"
    );
    assert!(
        chase1.is_none(),
        "wheeled transport truck driver stays first-person with no chase camera"
    );

    let ps4 = host.client_player_state(4);
    let (eye4, chase4) = host.client_observer_eyes(&ps4, world);
    assert_eq!(
        eye4,
        ps4.origin + Vec3::new(0.0, 0.0, ps4.viewheight as f32)
    );
    assert!(chase4.is_none(), "on-foot player has no chase camera");
}

#[test]
fn unoccupied_enemy_vehicle_can_be_driven_and_fights_for_its_crew() {
    let ents = r#"
{ "classname" "team_CTF_redspawn" "origin" "-680 0 32" "angle" "0" }
{ "classname" "team_CTF_bluespawn" "origin" "-380 0 32" "angle" "180" }
{ "classname" "vehicle_spawn" "vehicle_type" "transport_truck" "team" "axis" "origin" "-520 0 16" "angle" "0" }
"#;
    let mut bridge = TestBridge::new(custom_test_world(ents, Vec::new()));
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    // Even clients are Axis (0, 2); odd clients are Allies (1, 3, 5).
    for cid in [0, 1, 2, 3, 5] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }

    // Place Axis 0 and Allies 1/3 right beside the Axis truck, and shooters 2/5 fore and aft.
    for (cid, pos) in [
        (0, Vec3::new(-520.0, -140.0, 24.0)),
        (1, Vec3::new(-520.0, 140.0, 24.0)),
        (3, Vec3::new(-440.0, 140.0, 24.0)),
        (2, Vec3::new(-320.0, 0.0, 48.0)),
        (5, Vec3::new(-720.0, 0.0, 48.0)),
    ] {
        if let Some(p) = host.players.get_mut(&cid) {
            p.pm_ps.origin = pos;
            p.wire_ps.origin = pos;
        }
    }

    // Allies 1 commandeers the unoccupied Axis truck.
    let stolen = host
        .try_enter_nearest_vehicle(1, bridge.collision_world())
        .expect("allies player boards unoccupied axis truck");
    assert_eq!(stolen.seat_index, 0);
    assert_eq!(
        host.vehicle_effective_team(&host.vehicles[0]),
        EntityTeam::Allies
    );

    // Axis 0 cannot climb into the truck while Allies 1 is driving it,
    // while Allied teammate 3 can join the passenger seat.
    assert!(
        host.try_enter_nearest_vehicle(0, bridge.collision_world())
            .is_none(),
        "enemy must not board an occupied vehicle"
    );
    let passenger = host
        .try_enter_nearest_vehicle(3, bridge.collision_world())
        .expect("teammate joins stolen vehicle");
    assert_eq!(passenger.seat_index, 1);

    // Friendly fire is blocked for Allied shooters, while Axis weapons damage the stolen truck.
    assert!(host.is_occupied_friendly_vehicle(0, EntityTeam::Allies));
    assert!(!host.is_occupied_friendly_vehicle(0, EntityTeam::Axis));
    let hp_before = host.vehicles[0].health;
    // Aim at the lower truck chassis (`y = -24, z = 32`), clear of the exposed Allied crew
    // seated above `z = 45` on the left side (`y >= 0`).
    host.apply_hitscan_ray(
        5,
        2,
        Vec3::new(-720.0, -24.0, 32.0),
        Vec3::X,
        40,
        100,
        bridge.collision_world(),
    );
    assert_eq!(
        host.vehicles[0].health, hp_before,
        "allied teammates must not damage a friendly-crewed stolen truck"
    );
    host.apply_hitscan_ray(
        2,
        2,
        Vec3::new(-320.0, -24.0, 32.0),
        -Vec3::X,
        40,
        100,
        bridge.collision_world(),
    );
    assert!(
        host.vehicles[0].health < hp_before,
        "axis shooters must damage an allied-crewed stolen axis truck"
    );

    // Allied engineer can repair the commandeered truck; Axis engineer cannot while Allied-crewed.
    host.vehicles[0].health = 200;
    bridge.set_argv(&["class", "engineer"]);
    host.client_command(0, &mut bridge).expect("axis eng");
    host.client_command(5, &mut bridge).expect("allies eng");
    if let Some(p0) = host.players.get_mut(&0) {
        p0.pm_ps.origin = Vec3::new(-520.0, -130.0, 24.0);
        p0.wire_ps.origin = p0.pm_ps.origin;
    }
    if let Some(p5) = host.players.get_mut(&5) {
        p5.pm_ps.origin = Vec3::new(-520.0, 130.0, 24.0);
        p5.wire_ps.origin = p5.pm_ps.origin;
    }
    assert!(
        host.repair_nearest_vehicle(0, 1.0, 200, bridge.collision_world())
            .is_none(),
        "axis engineer must not repair a truck currently crewed by allies"
    );
    let repaired = host
        .repair_nearest_vehicle(5, 1.0, 200, bridge.collision_world())
        .expect("allied engineer repairs stolen truck");
    assert!(repaired > 200);

    // Once both Allied occupants exit, Axis 0 can reclaim the truck.
    assert!(host.exit_vehicle(1, bridge.collision_world()));
    assert!(host.exit_vehicle(3, bridge.collision_world()));
    assert_eq!(
        host.vehicle_effective_team(&host.vehicles[0]),
        EntityTeam::Axis
    );
    let reclaimed = host
        .try_enter_nearest_vehicle(0, bridge.collision_world())
        .expect("axis reclaims unoccupied truck");
    assert_eq!(reclaimed.seat_index, 0);
}
