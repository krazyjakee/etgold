use etgold_cvar::CmdArgs;
use etgold_net::{EntityState, PlayerState, UserCmd};
use etgold_physics::bg_classes::SK_NUM_SKILLS;
use etgold_physics::{CollisionWorld, LinkedEntity, TraceResult};
use glam::Vec3;

use super::ffi_types::{HostCombatEvent, SnapshotEntityEntry, game_import};
use crate::error::ServerError;
use crate::interest::{EntityTeam, ObserverChaseCamera, TrackedEntity};
use crate::territory::{TerritoryClientSync, TerritoryHostEvent};
use crate::vehicles::VehicleSoundEvent;
use crate::world_bounds::BoundsVehicleObservation;

/// Engine callback surface exposed to both native `qagame` libraries and pure-Rust game hosts.
pub trait GameEngineBridge {
    /// `G_PRINT`: log/print text from the game module.
    fn print(&mut self, text: &str);
    /// `G_ERROR`: record a fatal game-module error (must never silently corrupt server state).
    fn error(&mut self, text: &str);
    /// `G_MILLISECONDS`: monotonic server clock in milliseconds.
    fn milliseconds(&self) -> i32;
    /// `G_CVAR_REGISTER`: register/lookup a cvar and return `(handle, mod_count, float, int, string)`.
    fn cvar_register(
        &mut self,
        name: &str,
        default_value: &str,
        _flags: u32,
    ) -> (i32, i32, f32, i32, String) {
        let val = self.cvar_string(name);
        let eff = if val.is_empty() {
            default_value.to_owned()
        } else {
            val
        };
        let f = eff.parse::<f32>().unwrap_or(0.0);
        let i = eff.parse::<i32>().unwrap_or(f as i32);
        (0, 0, f, i, eff)
    }
    /// Fast `O(1)` lookup of a registered `vmCvar_t` handle's current `modification_count` so
    /// `G_CVAR_UPDATE` can short-circuit with zero allocation when unchanged.
    fn cvar_modification_count(&self, _handle: i32) -> Option<i32> {
        None
    }
    /// `G_CVAR_UPDATE`: refresh a registered `vmCvar_t` by handle.
    fn cvar_update(&self, _handle: i32) -> Option<(i32, f32, i32, String)> {
        None
    }
    /// `G_CVAR_SET`: set a server cvar.
    fn cvar_set(&mut self, name: &str, value: &str);
    /// `G_CVAR_VARIABLE_INTEGER_VALUE`: read an integer cvar value.
    fn cvar_integer(&self, name: &str) -> i32;
    /// `G_CVAR_VARIABLE_STRING_BUFFER`: read a string cvar value.
    fn cvar_string(&self, name: &str) -> String;
    /// `G_CVAR_LATCHED_VARIABLE_STRING_BUFFER`: read a cvar's pending latched string value if
    /// present, otherwise its active string value (`Cvar_LatchedVariableStringBuffer`).
    fn cvar_latched_string(&self, name: &str) -> String {
        self.cvar_string(name)
    }
    /// `G_ARGC`: number of tokens in the currently dispatched command.
    fn argc(&self) -> usize;
    /// `G_ARGV`: token `index` of the currently dispatched command.
    fn argv(&self, index: usize) -> String;
    /// `G_SEND_CONSOLE_COMMAND`: queue a server console command.
    fn send_console_command(&mut self, exec_when: i32, text: &str);
    /// `G_DROP_CLIENT`: disconnect `client_num` with `reason`.
    fn drop_client(&mut self, client_num: i32, reason: &str);
    /// `G_SEND_SERVER_COMMAND`: queue a reliable server command (`client_num == -1` broadcasts).
    fn send_server_command(&mut self, client_num: i32, text: &str);
    /// `G_SEND_SERVER_COMMAND` raw byte variant preserving legacy Latin-1 / Windows-1252 bytes.
    fn send_server_command_bytes(&mut self, client_num: i32, raw: &[u8]) {
        let decoded = etgold_vfs::decode_et_wire_text(raw);
        self.send_server_command(client_num, &decoded);
    }
    /// `G_SET_CONFIGSTRING`: update configstring `index`.
    fn set_configstring(&mut self, index: u16, value: &str);
    /// `G_GET_CONFIGSTRING`: read configstring `index`.
    fn get_configstring(&self, index: u16) -> String;
    /// `G_GET_USERINFO`: read client `client_num`'s userinfo string.
    fn get_userinfo(&self, client_num: i32) -> String;
    /// `G_SET_USERINFO`: update client `client_num`'s userinfo string.
    fn set_userinfo(&mut self, client_num: i32, value: &str);
    /// `G_GET_SERVERINFO`: read `CS_SERVERINFO`.
    fn get_serverinfo(&self) -> String;
    /// `G_TRACE` / `G_TRACECAPSULE`: swept collision trace against world + linked entities.
    #[allow(clippy::too_many_arguments)]
    fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        pass_entity_num: i32,
        content_mask: u32,
        capsule: bool,
    ) -> TraceResult;
    /// `G_POINT_CONTENTS`: combined world + linked entity contents at `point`.
    fn point_contents(&self, point: Vec3, pass_entity_num: i32) -> u32;
    /// `G_IN_PVS`: PVS + area portal visibility query.
    fn in_pvs(&self, p1: Vec3, p2: Vec3) -> bool;
    /// `G_IN_PVS_IGNORE_PORTALS`: PVS-only visibility query.
    fn in_pvs_ignore_portals(&self, p1: Vec3, p2: Vec3) -> bool;
    /// `G_ADJUST_AREA_PORTAL_STATE`: toggle an area portal between two areas.
    fn adjust_area_portal_state(&mut self, area1: i32, area2: i32, open: bool);
    /// `G_AREAS_CONNECTED`: query area connectivity.
    fn areas_connected(&self, area1: i32, area2: i32) -> bool;
    /// `G_ENTITIES_IN_BOX`: query linked entity numbers overlapping `[mins, maxs]`.
    fn entities_in_box(&self, mins: Vec3, maxs: Vec3, max_count: usize) -> Vec<i32>;
    /// Scratch-buffer variant of [`Self::entities_in_box`] avoiding per-call `Vec` allocation
    /// inside `G_ENTITIES_IN_BOX`.
    fn entities_in_box_into(&self, mins: Vec3, maxs: Vec3, out: &mut Vec<i32>, max_count: usize) {
        out.clear();
        if max_count == 0 {
            return;
        }
        out.extend(self.entities_in_box(mins, maxs, max_count));
    }
    /// `G_GET_USERCMD`: read the most recent `usercmd_t` for `client_num`.
    fn get_usercmd(&self, client_num: i32) -> UserCmd;
    /// `G_BOT_ALLOCATE_CLIENT`: allocate a server client slot for a game-module-managed bot
    /// (e.g. Omni-Bot on Classic maps). Values `<= 0` request any free slot; values `> 0`
    /// request that specific slot. Returns the allocated slot index, or `-1` if unavailable.
    fn bot_allocate_client(&mut self, _client_num: i32) -> i32 {
        -1
    }
    /// `G_BOT_FREE_CLIENT`: release a previously allocated game-module bot client slot.
    fn bot_free_client(&mut self, _client_num: i32) {}
    /// `BOTLIB_USER_COMMAND`: store a bot `usercmd_t` on `client_num` (`SV_ClientThink`) and
    /// return `true` if `client_num` is in bounds and active so `GAME_CLIENT_THINK` should run.
    fn bot_user_command(&mut self, _client_num: i32, _cmd: UserCmd) -> bool {
        false
    }
    /// `BOTLIB_EA_COMMAND`: return `true` if `client_num` is in bounds and primed/active so
    /// game-level client commands may be dispatched (`SV_ExecuteClientCommand`).
    fn bot_command_target_ready(&self, _client_num: i32) -> bool {
        false
    }
    /// Replace the engine's active tokenized command buffer (`G_ARGC`/`G_ARGV`), returning the
    /// previous buffer so re-entrant `BOTLIB_EA_COMMAND` calls restore the caller's arguments.
    fn replace_cmd_args(&mut self, _args: CmdArgs) -> CmdArgs {
        CmdArgs::tokenize("")
    }
    /// `G_GET_ENTITY_TOKEN`: read the next token from the map's entity lump string.
    fn next_entity_token(&mut self) -> Option<String>;
    /// `G_FS_GETFILELIST`: list files in a VFS directory.
    fn fs_get_file_list(&self, dir: &str, ext: &str) -> Vec<String>;
    /// `G_FS_FOPEN_FILE` (read-only VFS open returning handle and byte length).
    fn fs_open_read(&mut self, path: &str) -> Option<(i32, i32)>;
    /// `G_FS_FOPEN_FILE` (writable open under `fs_homepath/<fs_game>` for `FS_WRITE` / `FS_APPEND` /
    /// `FS_APPEND_SYNC`).
    fn fs_open_write(&mut self, _path: &str, _append: bool, _sync: bool) -> Option<i32> {
        None
    }
    /// `G_FS_READ`: read bytes from an open VFS file handle.
    fn fs_read(&mut self, handle: i32, len: usize) -> Vec<u8>;
    /// `G_FS_WRITE`: write bytes to an open writable file handle, returning bytes written.
    fn fs_write(&mut self, _handle: i32, _data: &[u8]) -> usize {
        0
    }
    /// `G_FS_RENAME`: rename a file within `fs_homepath/<fs_game>`.
    fn fs_rename(&mut self, _from: &str, _to: &str) -> bool {
        false
    }
    /// `TRAP_FS_SEEK`: seek an open file handle (`0 = CUR`, `1 = END`, `2 = SET`); returns `0` on
    /// success or `-1` on error.
    fn fs_seek(&mut self, _handle: i32, _offset: i64, _origin: i32) -> i32 {
        -1
    }
    /// `TRAP_FS_TELL`: return the current byte offset of an open file handle, or `-1` on error.
    fn fs_tell(&mut self, _handle: i32) -> i32 {
        -1
    }
    /// `G_FS_FCLOSE_FILE`: close an open VFS file handle.
    fn fs_close(&mut self, handle: i32);
    /// `G_SET_BRUSH_MODEL`: resolve an inline brush model `*N` and return `(index, mins, maxs)`.
    fn set_brush_model(
        &mut self,
        _entity_num: i32,
        _model_name: &str,
    ) -> Option<(i32, Vec3, Vec3)> {
        None
    }
    /// `G_LINKENTITY`: register/update a linked entity collider in the active [`CollisionWorld`].
    fn link_entity(&mut self, _entity: LinkedEntity) {}
    /// `G_UNLINKENTITY`: remove a linked entity collider from the active [`CollisionWorld`].
    fn unlink_entity(&mut self, _entity_num: i32) {}
    /// `G_REGISTERTAG`: load a `.tag` file from VFS and return its 1-based handle (`0` on failure).
    fn register_tag(&mut self, _filename: &str) -> i32 {
        0
    }
    /// `G_GETTAG`: look up a named tag inside a registered `.tag` file handle.
    fn get_tag(
        &self,
        _client_num: i32,
        _tag_file_num: i32,
        _tag_name: &str,
    ) -> Option<([f32; 3], [[f32; 3]; 3])> {
        None
    }
    /// `G_REGISTERSOUND`: register a sound asset and return its 1-based `sfxHandle_t` (`0` on
    /// failure).
    fn register_sound(&mut self, _sample: &str, _compressed: bool) -> i32 {
        0
    }
    /// `G_PB_STAT_REPORT` (syscall 584): forward a game-module PunkBuster stat report to the
    /// server's PunkBuster host (`PbSvStatReport`).
    fn pb_stat_report(&mut self, _client_num: i32, _category: &str, _values: &str) {}
    /// `G_GET_SOUND_LENGTH`: return the playback duration of `sfx_handle` in milliseconds (`0` if
    /// unknown).
    fn get_sound_length(&self, _sfx_handle: i32) -> i32 {
        0
    }
    /// `G_CVAR_SETDESCRIPTION`: attach a human-readable description to a cvar (ET:Legacy
    /// `vm_ext.h`).
    fn cvar_set_description(&mut self, _name: &str, _description: &str) {}
    /// `vm_ext.h` `trap_GetValue`: query ET:Legacy server engine extension trap IDs by name.
    fn vm_ext_get_value(&self, key: &str) -> Option<String> {
        default_vm_ext_get_value(key)
    }
    /// Direct typed lookup of a client's current [`TerritoryClientSync`] state across the
    /// in-process Rust bridge.
    fn territory_client_sync(&self, _client_num: i32) -> Option<TerritoryClientSync> {
        None
    }
    /// Drain dirty `(client_num, TerritoryClientSync)` updates into `out` when supported by the
    /// bridge implementation. Returns `true` if dirty tracking is supported (even when
    /// `out` is empty because nothing changed this tick), or `false` if the caller should fall
    /// back to per-client polling via [`Self::territory_client_sync`].
    fn take_dirty_territory_client_syncs(
        &mut self,
        _out: &mut Vec<(i32, TerritoryClientSync)>,
    ) -> bool {
        false
    }
    /// Push a typed [`TerritoryHostEvent`] from an in-process game host to the server's territory
    /// engine.
    fn push_territory_host_event(&mut self, _event: TerritoryHostEvent) {}
    /// Immutable rules survive in-place map restarts.
    fn scenario(&self) -> Option<std::sync::Arc<etgold_bsp::scenario::Definition>> {
        None
    }
    /// Effective slot count of the loaded ETGold World, or `None` for BSP maps.
    fn egw_max_clients(&self) -> Option<usize> {
        None
    }
    /// Direct immutable access to the active [`CollisionWorld`] for pure-Rust hosts.
    fn collision_world(&self) -> &dyn CollisionWorld;
    /// Return any fatal error raised via [`Self::error`].
    fn fatal_error(&self) -> Option<&str>;
}

/// Default `vm_ext.h` `trap_GetValue` lookup used by [`GameEngineBridge::vm_ext_get_value`].
pub(crate) fn default_vm_ext_get_value(key: &str) -> Option<String> {
    match key {
        "trap_GetValue" => Some(game_import::TRAP_GETVALUE.to_string()),
        "trap_DemoSupport_Game" => Some(game_import::G_DEMOSUPPORT.to_string()),
        "trap_SnapshotCallbackExt_Game" => Some(game_import::G_SNAPSHOT_CALLBACK_EXT.to_string()),
        "trap_SnapshotSetClientMask_Game" => {
            Some(game_import::G_SNAPSHOT_SETCLIENTMASK.to_string())
        }
        "trap_Cvar_SetDescription_Game" => Some(game_import::G_CVAR_SETDESCRIPTION.to_string()),
        "engine_version" => Some(format!(
            "ET Legacy v2.83.2 ETGold/{}",
            env!("CARGO_PKG_VERSION")
        )),
        "trap_FS_Seek" => Some(game_import::TRAP_FS_SEEK.to_string()),
        "trap_FS_Tell" => Some(game_import::TRAP_FS_TELL.to_string()),
        _ => None,
    }
}

/// Abstract game logic host driven by [`crate::DedicatedServer`].
pub trait GameHost {
    /// `GAME_INIT`.
    fn init(
        &mut self,
        level_time: i32,
        random_seed: i32,
        restart: bool,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError>;
    /// `GAME_SHUTDOWN`.
    fn shutdown(&mut self, restart: bool, engine: &mut dyn GameEngineBridge);
    /// `GAME_CLIENT_CONNECT` (returns `Ok(None)` to accept, `Ok(Some(reason))` to reject).
    fn client_connect(
        &mut self,
        client_num: i32,
        first_time: bool,
        is_bot: bool,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<Option<String>, ServerError>;
    /// `GAME_CLIENT_BEGIN`.
    fn client_begin(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError>;
    /// `GAME_CLIENT_USERINFO_CHANGED`.
    fn client_userinfo_changed(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError>;
    /// `GAME_CLIENT_DISCONNECT`.
    fn client_disconnect(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError>;
    /// `GAME_CLIENT_COMMAND`.
    fn client_command(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError>;
    /// `GAME_CLIENT_THINK`.
    fn client_think(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError>;
    /// `GAME_RUN_FRAME`.
    fn run_frame(
        &mut self,
        level_time: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError>;
    /// `GAME_CONSOLE_COMMAND`.
    fn console_command(&mut self, engine: &mut dyn GameEngineBridge) -> Result<bool, ServerError>;
    /// Build the current `PlayerState` for `client_num` to embed in an `svc_snapshot`.
    fn client_player_state(&self, client_num: i32) -> PlayerState;
    /// Borrow `client_num`'s current `PlayerState` without cloning when the host stores it in
    /// Rust memory (returns `None` for FFI hosts that materialize on demand).
    fn client_player_state_ref(&self, _client_num: i32) -> Option<&PlayerState> {
        None
    }
    /// The `PlayerState` `client_num`'s own snapshot carries. Game logic keeps reading
    /// [`Self::client_player_state`]; hosts with a chase cam return the followed client's state
    /// here (g_active.c:SpectatorClientEndFrame copies it with `PMF_FOLLOW`).
    fn client_view_state(&self, client_num: i32) -> PlayerState {
        self.client_player_state(client_num)
    }
    /// Compute the primary eye origin and optional third-person chase camera viewpoint used by
    /// server-side interest/LOS/PVS culling for the viewer represented by `ps`.
    ///
    /// On-foot players use `ps.origin + (0, 0, ps.viewheight)` with no chase camera. Seated
    /// vehicle occupants use their seat's exact world eye origin. Drivers with a fixed or
    /// switchable chase view additionally return their wall-clamped third-person camera.
    fn client_observer_eyes(
        &self,
        ps: &PlayerState,
        _world: &dyn CollisionWorld,
    ) -> (Vec3, Option<ObserverChaseCamera>) {
        (ps.origin + Vec3::new(0.0, 0.0, ps.viewheight as f32), None)
    }
    /// Collect current active `EntityState`s sorted by ascending entity number.
    fn snapshot_entities(&self) -> Vec<EntityState>;
    /// Collect current active entities paired with server visibility metadata (`SVF_*`, AABB
    /// bounds, client masks, and `snapshotCallback` flag) sorted by ascending entity number.
    fn snapshot_entities_with_meta(&self) -> Vec<SnapshotEntityEntry> {
        self.snapshot_entities()
            .into_iter()
            .map(|entity| {
                let origin = entity.pos.tr_base;
                SnapshotEntityEntry {
                    entity,
                    sv_flags: 0,
                    single_client: 0,
                    client_mask: 0,
                    absmin: origin,
                    absmax: origin,
                    snapshot_callback: false,
                }
            })
            .collect()
    }
    /// `GAME_SNAPSHOT_CALLBACK` / `GAME_SNAPSHOT_CALLBACK_EXT`: ask the game module whether
    /// `entity_num` should be included in `client_num`'s snapshot.
    fn snapshot_callback(
        &mut self,
        _entity_num: i32,
        _client_num: i32,
        _engine: &mut dyn GameEngineBridge,
    ) -> bool {
        true
    }
    /// Extended snapshot callback passing both `view_client_num` (`ps.client_num`) and
    /// `real_client_num` (receiving client slot) for ET:Legacy `GAME_SNAPSHOT_CALLBACK_EXT`.
    fn snapshot_callback_ext(
        &mut self,
        entity_num: i32,
        view_client_num: i32,
        _real_client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> bool {
        self.snapshot_callback(entity_num, view_client_num, engine)
    }
    /// Return any per-client visibility bitmask set via `G_SNAPSHOT_SETCLIENTMASK` for the
    /// current frame (`0` if unset).
    fn snapshot_client_mask(&self, _client_num: i32) -> u64 {
        0
    }
    /// Write a client's measured ping in milliseconds into `playerState_t::ping` (`SV_UpdatePing`).
    fn set_client_ping(&mut self, _client_num: i32, _ping_ms: i32) {}
    /// Update per-entity sparse interpolation delays (ms) for Native client `client_num` (#196).
    fn set_client_sparse_interp_delays(&mut self, _client_num: i32, _delays: &[(i32, i32)]) {}
    /// Collect entities visible to `client_num` at `observer_origin`, honoring server visibility
    /// flags (`SVF_BROADCAST`, `SVF_SINGLECLIENT`, `SVF_NOTSINGLECLIENT`, `SVF_CLIENTMASK`) and
    /// PVS/area checks.
    fn snapshot_entities_for_client(
        &self,
        client_num: i32,
        observer_origin: Vec3,
        world: &dyn CollisionWorld,
    ) -> Vec<EntityState> {
        self.snapshot_entities()
            .into_iter()
            .filter(|e| e.number != client_num && world.in_pvs(observer_origin, e.pos.tr_base))
            .collect()
    }
    /// Export tracked entities (with team, player/vehicle flags, bounds, and exposed vehicle
    /// occupants) for [`crate::interest::SpatialGrid`] and LOS interest management.
    fn tracked_entities(&self) -> Vec<TrackedEntity> {
        Vec::new()
    }
    /// Reusable-buffer variant of [`Self::tracked_entities`] that clears and populates `out`.
    fn tracked_entities_into(&self, out: &mut Vec<TrackedEntity>) {
        out.clear();
        out.extend(self.tracked_entities());
    }
    /// Export spatial sound events emitted on the most recent frame for LOS-aware coarse audio
    /// quantization.
    fn last_sound_events(&self) -> Vec<VehicleSoundEvent> {
        Vec::new()
    }
    /// Drain server-observed combat events recorded since the last call so
    /// [`crate::DedicatedServer`] can feed [`crate::SuspicionTracker`].
    fn drain_combat_events(&mut self) -> Vec<HostCombatEvent> {
        Vec::new()
    }
    /// Export active drivable vehicle positions and seated client slots for server-side
    /// [`crate::world_bounds::WorldBoundsTracker`] enforcement.
    fn bounds_vehicle_observations(&self) -> Vec<BoundsVehicleObservation> {
        Vec::new()
    }
    /// Enforce an out-of-bounds lethal kill on `client_num`.
    ///
    /// Returns `true` when the host handled the kill directly; `false` instructs
    /// [`crate::DedicatedServer`] to issue a `kill` client command (for C `qagame`).
    fn enforce_out_of_bounds_kill(
        &mut self,
        _client_num: i32,
        _level_time: i32,
        _engine: &mut dyn GameEngineBridge,
    ) -> bool {
        false
    }
    /// Eject occupants and destroy/respawn an out-of-bounds drivable vehicle.
    fn enforce_out_of_bounds_vehicle(
        &mut self,
        _vehicle_id: i32,
        _level_time: i32,
        _engine: &mut dyn GameEngineBridge,
    ) -> bool {
        false
    }
    /// Time until the player's next deployment. External hosts may use configstrings instead.
    fn bot_reinforce_remaining_ms(&self, _client_num: i32, _now: i32) -> Option<u32> {
        None
    }
    /// Export live drivable vehicle snapshots for multi-crew bot AI.
    fn bot_vehicle_snapshots(
        &self,
        _is_human_client: &dyn Fn(i32) -> bool,
    ) -> Vec<crate::bots::BotVehicleSnapshot> {
        Vec::new()
    }
    /// Reusable-buffer variant of [`Self::bot_vehicle_snapshots`].
    fn bot_vehicle_snapshots_into(
        &self,
        is_human_client: &dyn Fn(i32) -> bool,
        out: &mut Vec<crate::bots::BotVehicleSnapshot>,
    ) {
        out.clear();
        out.extend(self.bot_vehicle_snapshots(is_human_client));
    }
    /// Export active `WP_SMOKE_BOMB` occlusion spheres for bot perception.
    fn bot_smoke_clouds(&self) -> Vec<crate::bots::SmokeCloud> {
        Vec::new()
    }
    /// Reusable-buffer variant of [`Self::bot_smoke_clouds`].
    fn bot_smoke_clouds_into(&self, out: &mut Vec<crate::bots::SmokeCloud>) {
        out.clear();
        out.extend(self.bot_smoke_clouds());
    }
    /// Export active explosive/strike world hazards for bot evasion.
    fn bot_world_hazards(&self) -> Vec<crate::bots::WorldHazard> {
        Vec::new()
    }
    /// Reusable-buffer variant of [`Self::bot_world_hazards`].
    fn bot_world_hazards_into(&self, out: &mut Vec<crate::bots::WorldHazard>) {
        out.clear();
        out.extend(self.bot_world_hazards());
    }
    /// Export dropped health/ammo supply packs for bot sustain detours.
    fn bot_world_pickups(&self) -> Vec<crate::bots::WorldPickup> {
        Vec::new()
    }
    /// Reusable-buffer variant of [`Self::bot_world_pickups`].
    fn bot_world_pickups_into(&self, out: &mut Vec<crate::bots::WorldPickup>) {
        out.clear();
        out.extend(self.bot_world_pickups());
    }
    /// Return a player's active vehicle seat binding for multi-crew bot AI.
    fn bot_player_seat(&self, _client_num: i32) -> Option<etgold_net::PlayerVehicleSeat> {
        None
    }
    /// Return a player's current `pmove` water level (`0..=3`) when tracked by the host so bot
    /// observations avoid redundant `point_contents` collision queries.
    fn bot_player_water_level(&self, _client_num: i32) -> Option<i32> {
        None
    }
    /// Count active landmines owned by `team` for Engineer `team_maxLandmines` capping.
    fn bot_team_active_landmines(&self, _team: EntityTeam) -> usize {
        0
    }
    /// Export both stages of the engineer objective interaction in one pass.
    fn bot_dynamite(&self) -> crate::bots::BotDynamite {
        crate::bots::BotDynamite::default()
    }
    /// Reusable-buffer variant of [`Self::bot_dynamite`].
    fn bot_dynamite_into(&self, out: &mut crate::bots::BotDynamite) {
        let fresh = self.bot_dynamite();
        out.armed.clear();
        out.armed.extend(fresh.armed);
        out.unarmed.clear();
        out.unarmed.extend(fresh.unarmed);
    }
    /// Current scenario-specific route or interaction for a bot on foot.
    fn bot_scenario_goal(&self, _client_num: i32) -> Option<crate::bots::BotScenarioGoal> {
        None
    }
    /// Export `.egw` map objectives engineers can build or destroy now (S2).
    fn bot_map_objectives(&self) -> Vec<crate::objectives::BotMapObjective> {
        Vec::new()
    }
    /// Reusable-buffer variant of [`Self::bot_map_objectives`].
    fn bot_map_objectives_into(&self, out: &mut Vec<crate::objectives::BotMapObjective>) {
        out.clear();
        out.extend(self.bot_map_objectives());
    }
    /// Export unlocked `egw_capture_flag` forward spawns bots can contest or defend.
    fn bot_capture_flags(&self) -> Vec<crate::objectives::BotCaptureFlag> {
        Vec::new()
    }
    /// Reusable-buffer variant of [`Self::bot_capture_flags`].
    fn bot_capture_flags_into(&self, out: &mut Vec<crate::objectives::BotCaptureFlag>) {
        out.clear();
        out.extend(self.bot_capture_flags());
    }
    /// Export unlocked `egw_carryable` / `egw_dropoff_zone` tasks for bot carry/deliver/return AI.
    fn bot_carryable_tasks(&self) -> Vec<crate::objectives::BotCarryableTask> {
        Vec::new()
    }
    /// Reusable-buffer variant of [`Self::bot_carryable_tasks`].
    fn bot_carryable_tasks_into(&self, out: &mut Vec<crate::objectives::BotCarryableTask>) {
        out.clear();
        out.extend(self.bot_carryable_tasks());
    }
    /// Export live `effect "bridge"` objectives so bot dynamic navmesh gating toggles spans as
    /// they are built or destroyed.
    fn bot_dynamic_bridges(&self) -> Vec<crate::objectives::BotDynamicBridge> {
        Vec::new()
    }
    /// Reusable-buffer variant of [`Self::bot_dynamic_bridges`].
    fn bot_dynamic_bridges_into(&self, out: &mut Vec<crate::objectives::BotDynamicBridge>) {
        out.clear();
        out.extend(self.bot_dynamic_bridges());
    }
    /// Export Native `misc_mg42` emplacements (pose, arc, team lock, damage, gunner) for bot
    /// gunners (R4).
    fn bot_mg42_emplacements(&self) -> Vec<crate::bots::mg42::BotMg42Emplacement> {
        Vec::new()
    }
    /// Reusable-buffer variant of [`Self::bot_mg42_emplacements`].
    fn bot_mg42_emplacements_into(&self, out: &mut Vec<crate::bots::mg42::BotMg42Emplacement>) {
        out.clear();
        out.extend(self.bot_mg42_emplacements());
    }
    /// Export ABI-stable [`crate::bots::classic_modes::ObservedSharedEntity`] records (including
    /// `entityShared_t` `linked`, `contents`, `bmodel`, `svFlags`, and unlinked or `SVF_NOCLIENT`
    /// brush entities) for the mod-agnostic Classic World Observer (#217).
    fn bot_observed_shared_entities(
        &self,
    ) -> Vec<crate::bots::classic_modes::ObservedSharedEntity> {
        self.snapshot_entities_with_meta()
            .into_iter()
            .map(|entry| {
                crate::bots::classic_modes::ObservedSharedEntity::from_snapshot_entry(&entry)
            })
            .collect()
    }
    /// Reusable-buffer variant of [`Self::bot_observed_shared_entities`].
    fn bot_observed_shared_entities_into(
        &self,
        out: &mut Vec<crate::bots::classic_modes::ObservedSharedEntity>,
    ) {
        out.clear();
        out.extend(self.bot_observed_shared_entities());
    }
    /// Award XP in `skill` (`0..7`) to `client_num` for an engine-level event (e.g. territory
    /// sector capture, forward spawn construction, squad rally deployment).
    fn award_xp(
        &mut self,
        _client_num: i32,
        _skill: usize,
        _points: f32,
        _reason: &str,
        _engine: &mut dyn GameEngineBridge,
    ) {
    }
    /// Read a connected client's current 7-tree skill XP (`[f32; SK_NUM_SKILLS]`) for built-in
    /// XP save. Returns `None` if the host does not manage XP directly or the client is not yet
    /// in-game.
    fn client_skill_xp(&self, _client_num: i32) -> Option<[f32; SK_NUM_SKILLS]> {
        None
    }
    /// Restore saved 7-tree skill XP onto a connected client without firing promotion banners,
    /// recomputing skill levels, rank, medals, playerstate fields, and `CS_PLAYERS`.
    /// Returns `true` if the host applied the XP.
    fn restore_client_skill_xp(
        &mut self,
        _client_num: i32,
        _skill_xp: [f32; SK_NUM_SKILLS],
        _engine: &mut dyn GameEngineBridge,
    ) -> bool {
        false
    }
    /// Reset a connected client's 7-tree skill XP back to zero (e.g. `xpsave_reset`).
    /// Returns `true` if the host cleared the client's XP.
    fn reset_client_skill_xp(
        &mut self,
        _client_num: i32,
        _engine: &mut dyn GameEngineBridge,
    ) -> bool {
        false
    }
    /// Notify the host that an engine-level intermission has started (e.g. Territory victory) so
    /// it can publish endgame awards, team XP configstrings, and final scores.
    fn on_intermission(&mut self, _engine: &mut dyn GameEngineBridge) {}
}

/// Platform filename for the native ET / ET:Legacy `qagame` shared library.
#[must_use]
pub const fn qagame_library_name() -> &'static str {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "qagame.mp.x86_64.so"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "qagame.mp.aarch64.so"
    }
    #[cfg(all(
        target_os = "linux",
        not(any(target_arch = "x86_64", target_arch = "aarch64"))
    ))]
    {
        "qagame.mp.i386.so"
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "qagame_mp_x64.dll"
    }
    #[cfg(all(target_os = "windows", not(target_arch = "x86_64")))]
    {
        "qagame_mp_x86.dll"
    }
    #[cfg(target_os = "macos")]
    {
        "qagame.mp.mac.dylib"
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        "qagame.mp.so"
    }
}

/// Ordered candidate relative paths for the native W:ET / ET:Legacy `qagame` shared library on
/// the current platform (including `qagame_mac` and `.bundle` layouts on macOS).
#[must_use]
pub const fn qagame_library_candidates() -> &'static [&'static str] {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        &["qagame.mp.x86_64.so"]
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        &["qagame.mp.aarch64.so"]
    }
    #[cfg(all(
        target_os = "linux",
        not(any(target_arch = "x86_64", target_arch = "aarch64"))
    ))]
    {
        &["qagame.mp.i386.so"]
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        &["qagame_mp_x64.dll"]
    }
    #[cfg(all(target_os = "windows", not(target_arch = "x86_64")))]
    {
        &["qagame_mp_x86.dll"]
    }
    #[cfg(target_os = "macos")]
    {
        &[
            "qagame_mac",
            "qagame_mac.bundle/Contents/MacOS/qagame_mac",
            "qagame.mp.mac.dylib",
        ]
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        &["qagame.mp.so"]
    }
}
