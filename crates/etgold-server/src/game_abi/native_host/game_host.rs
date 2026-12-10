use std::ffi::c_int;
use std::path::{Path, PathBuf};

use etgold_net::{EntityState, PlayerState};
use etgold_physics::CollisionWorld;
use glam::Vec3;

use super::bot_observe;
use super::world_trace::{cluster_areas_visible_in_pvs, collect_box_cluster_areas};
use super::{
    ActiveCallGuard, DllEntryFn, NativeHostContext, VmMainFn, etgold_qagame_syscall,
    etgold_vm_call_guarded, read_c_str, validated_strided_mut_ptr, validated_strided_ptr,
};
use crate::config::CLASSIC_MAX_CLIENTS;
use crate::error::ServerError;
use crate::game_abi::ffi_types::{
    CPlayerState, CSharedEntity, ET_LEGACY_SERVER_VERSION_INT, GameExport, SVF_BROADCAST,
    SVF_CLIENTMASK, SVF_NOCLIENT, SVF_NOTSINGLECLIENT, SVF_SINGLECLIENT, SnapshotEntityEntry,
};
use crate::game_abi::traits::{GameEngineBridge, GameHost};

/// Active loaded `qagame` dynamic library handle and its `vmMain` entry point.
pub(in crate::game_abi) struct LoadedQagame {
    _library: libloading::Library,
    vm_main: VmMainFn,
}

impl LoadedQagame {
    fn open(path: &Path) -> Result<Self, ServerError> {
        let arch = crate::game_abi::bridge_host::inspect_file_arch(path);
        if arch.requires_32bit_bridge() {
            return Err(ServerError::GameAbi(format!(
                "{} is a {} binary and cannot be loaded in-process into this {} etgold-ded host; \
                 use the optional 32-bit qagame bridge (BridgeGameHost, #241) for legacy 32-bit mods",
                path.display(),
                arch.as_str(),
                crate::game_abi::bridge_host::BinaryArch::host().as_str()
            )));
        }
        // SAFETY: Loading a dynamic game module shared library (`qagame.mp.*`) explicitly
        // configured or discovered from the server installation. Lifetime is bound to `Self`.
        let library = unsafe { libloading::Library::new(path) }.map_err(|err| {
            ServerError::GameAbi(format!("failed to load {}: {err}", path.display()))
        })?;

        // SAFETY: `dllEntry` is the standard id Tech 3 / W:ET game module entry symbol.
        let dll_entry: DllEntryFn = unsafe {
            let sym: libloading::Symbol<'_, DllEntryFn> =
                library.get(b"dllEntry\0").map_err(|err| {
                    ServerError::GameAbi(format!("missing dllEntry in {}: {err}", path.display()))
                })?;
            *sym
        };

        // SAFETY: `vmMain` is the standard id Tech 3 / W:ET game module dispatch symbol.
        let vm_main: VmMainFn = unsafe {
            let sym: libloading::Symbol<'_, VmMainFn> =
                library.get(b"vmMain\0").map_err(|err| {
                    ServerError::GameAbi(format!("missing vmMain in {}: {err}", path.display()))
                })?;
            *sym
        };

        // SAFETY: Registering our true C variadic `etgold_qagame_syscall` trampoline via
        // `dllEntry` per the id Tech 3 / W:ET ABI.
        unsafe {
            dll_entry(etgold_qagame_syscall);
        }

        tracing::info!(path = %path.display(), "loaded native qagame module");

        Ok(Self {
            _library: library,
            vm_main,
        })
    }
}

/// Native dynamic library host for `qagame.mp.*` (`dllEntry` + `vmMain`).
///
/// Unloads the shared library on [`GameHost::shutdown`] and reloads it fresh on [`GameHost::init`]
/// (matching id Tech 3 / ET:Legacy `VM_Free` + `VM_Create`) so map changes and Classic ↔ Native
/// host switches always start with clean C static/BSS state.
pub struct NativeGameHost {
    pub(in crate::game_abi) path: PathBuf,
    pub(in crate::game_abi) loaded: Option<LoadedQagame>,
    pub(in crate::game_abi) host_ctx: NativeHostContext,
    pub(in crate::game_abi) fatal_error: Option<String>,
}

impl NativeGameHost {
    /// Load a native `qagame.mp.*` shared library from `path` and bind its `dllEntry` / `vmMain`.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, ServerError> {
        let path = path.as_ref().to_path_buf();
        let loaded = LoadedQagame::open(&path)?;

        Ok(Self {
            path,
            loaded: Some(loaded),
            host_ctx: NativeHostContext::default(),
            fatal_error: None,
        })
    }

    /// Invoke `vmMain` with an installed [`ActiveCallGuard`] and C `setjmp`/`longjmp` `G_ERROR`
    /// containment (`etgold_vm_call_guarded`).
    fn call_vm(
        &mut self,
        export: GameExport,
        args: [c_int; 12],
        engine: &mut dyn GameEngineBridge,
    ) -> Result<isize, ServerError> {
        if let Some(ref err) = self.fatal_error {
            return Err(ServerError::GameAbi(err.clone()));
        }
        let vm_main = self
            .loaded
            .as_ref()
            .ok_or_else(|| ServerError::GameAbi("qagame module is not loaded".to_owned()))?
            .vm_main;
        let _guard = ActiveCallGuard::install_with_vm(engine, &mut self.host_ctx, Some(vm_main));
        let mut ret: isize = 0;
        // SAFETY: `vm_main` was resolved from `self.loaded._library` (kept alive by `self`),
        // `args` contains 12 initialized `c_int` values, `ret` is writable, and `ActiveCallGuard`
        // provides the scoped thread-local engine + host context for any syscall callbacks.
        let ok =
            unsafe { etgold_vm_call_guarded(vm_main, export as c_int, args.as_ptr(), &mut ret) };
        drop(_guard);
        if let Some(err) = engine.fatal_error() {
            let owned = err.to_owned();
            self.fatal_error = Some(owned.clone());
            return Err(ServerError::GameAbi(owned));
        }
        if ok == 0 {
            let owned = "qagame vmMain unwound via G_ERROR or exceeded call depth".to_owned();
            self.fatal_error = Some(owned.clone());
            return Err(ServerError::GameAbi(owned));
        }
        Ok(ret)
    }
}

impl GameHost for NativeGameHost {
    fn init(
        &mut self,
        level_time: i32,
        random_seed: i32,
        restart: bool,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        if self.loaded.is_none() {
            self.loaded = Some(LoadedQagame::open(&self.path)?);
        }
        self.fatal_error = None;
        self.host_ctx.reset();
        self.host_ctx.last_level_time_ms = level_time;

        let mut args = [0 as c_int; 12];
        args[0] = level_time as c_int;
        args[1] = random_seed as c_int;
        args[2] = c_int::from(restart);
        // ET:Legacy `G_InitGame(levelTime, randomSeed, restart, etLegacyServer, etLegacyVersion)`.
        // Vanilla ET 2.60b mods ignore extra args beyond `restart`.
        args[3] = 1;
        args[4] = ET_LEGACY_SERVER_VERSION_INT as c_int;
        self.call_vm(GameExport::Init, args, engine)?;
        Ok(())
    }

    fn shutdown(&mut self, restart: bool, engine: &mut dyn GameEngineBridge) {
        if self.loaded.is_some() {
            let mut args = [0 as c_int; 12];
            args[0] = c_int::from(restart);
            let _ = self.call_vm(GameExport::Shutdown, args, engine);
        }
        self.host_ctx.reset();
        self.fatal_error = None;
        if !restart {
            self.loaded = None;
        }
    }

    fn client_connect(
        &mut self,
        client_num: i32,
        first_time: bool,
        is_bot: bool,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<Option<String>, ServerError> {
        let mut args = [0 as c_int; 12];
        args[0] = client_num as c_int;
        args[1] = c_int::from(first_time);
        args[2] = c_int::from(is_bot);
        let ptr = self.call_vm(GameExport::ClientConnect, args, engine)?;
        if ptr == 0 {
            Ok(None)
        } else {
            // SAFETY: Non-zero return from `GAME_CLIENT_CONNECT` is a static C rejection reason.
            let msg = unsafe { read_c_str(ptr, 512) }.into_owned();
            Ok(Some(msg))
        }
    }

    fn client_begin(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let mut args = [0 as c_int; 12];
        args[0] = client_num as c_int;
        self.call_vm(GameExport::ClientBegin, args, engine)?;
        Ok(())
    }

    fn client_userinfo_changed(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let mut args = [0 as c_int; 12];
        args[0] = client_num as c_int;
        self.call_vm(GameExport::ClientUserinfoChanged, args, engine)?;
        Ok(())
    }

    fn client_disconnect(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let mut args = [0 as c_int; 12];
        args[0] = client_num as c_int;
        self.call_vm(GameExport::ClientDisconnect, args, engine)?;
        Ok(())
    }

    fn client_command(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let mut args = [0 as c_int; 12];
        args[0] = client_num as c_int;
        self.call_vm(GameExport::ClientCommand, args, engine)?;
        Ok(())
    }

    fn client_think(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let mut args = [0 as c_int; 12];
        args[0] = client_num as c_int;
        self.call_vm(GameExport::ClientThink, args, engine)?;
        Ok(())
    }

    fn run_frame(
        &mut self,
        level_time: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        self.host_ctx.entity_client_masks.clear();
        self.host_ctx.last_level_time_ms = level_time;
        let mut args = [0 as c_int; 12];
        args[0] = level_time as c_int;
        self.call_vm(GameExport::RunFrame, args, engine)?;
        Ok(())
    }

    fn console_command(&mut self, engine: &mut dyn GameEngineBridge) -> Result<bool, ServerError> {
        let ret = self.call_vm(GameExport::ConsoleCommand, [0 as c_int; 12], engine)?;
        Ok(ret != 0)
    }

    fn client_player_state(&self, client_num: i32) -> PlayerState {
        let loc = self.host_ctx.located;
        let idx = usize::try_from(client_num).unwrap_or(usize::MAX);
        if idx < CLASSIC_MAX_CLIENTS
            && let Some(ptr) =
                validated_strided_ptr::<CPlayerState>(loc.clients, loc.client_size, idx)
        {
            // SAFETY: `G_LOCATE_GAME_DATA` registered the `gclient_t` table owned by
            // `self.loaded` with stride `loc.client_size >= size_of::<CPlayerState>()`, whose
            // prefix is `playerState_t`, and `validated_strided_ptr` verified alignment and
            // overflow-free indexing within `CLASSIC_MAX_CLIENTS`.
            let raw = unsafe { &*ptr };
            return PlayerState::from(raw);
        }
        PlayerState {
            client_num,
            ..Default::default()
        }
    }

    fn snapshot_entities(&self) -> Vec<EntityState> {
        self.snapshot_entities_with_meta()
            .into_iter()
            .map(|entry| entry.entity)
            .collect()
    }

    fn snapshot_entities_with_meta(&self) -> Vec<SnapshotEntityEntry> {
        let loc = self.host_ctx.located;
        if loc.gentities == 0 || loc.gentity_size < std::mem::size_of::<CSharedEntity>() {
            return Vec::new();
        }
        let count = loc.num_gentities.min(8192);
        let mut ents = Vec::new();
        for idx in 0..count {
            let Some(ptr) =
                validated_strided_ptr::<CSharedEntity>(loc.gentities, loc.gentity_size, idx)
            else {
                break;
            };
            // SAFETY: `G_LOCATE_GAME_DATA` registered the `gentity_t` table owned by
            // `self.loaded` with `num_gentities` entries and stride
            // `gentity_size >= size_of::<CSharedEntity>()`, and `validated_strided_ptr` verified
            // alignment and overflow-free address arithmetic.
            let ent = unsafe { &*ptr };
            if ent.r.linked == 0 || (ent.r.sv_flags & SVF_NOCLIENT) != 0 {
                continue;
            }
            let ent_num = idx as i32;
            let mut es = EntityState::from(&ent.s);
            es.number = ent_num;
            let client_mask = self
                .host_ctx
                .entity_client_masks
                .get(&ent_num)
                .copied()
                .unwrap_or_else(|| {
                    if (ent.r.sv_flags & SVF_CLIENTMASK) != 0 {
                        u64::from(ent.r.single_client as u32)
                    } else {
                        0
                    }
                });
            ents.push(SnapshotEntityEntry {
                entity: es,
                sv_flags: ent.r.sv_flags,
                single_client: ent.r.single_client,
                client_mask,
                absmin: Vec3::from_array(ent.r.absmin),
                absmax: Vec3::from_array(ent.r.absmax),
                snapshot_callback: ent.r.snapshot_callback != 0,
            });
        }
        ents
    }

    fn snapshot_callback(
        &mut self,
        entity_num: i32,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> bool {
        self.snapshot_callback_ext(entity_num, client_num, client_num, engine)
    }

    fn snapshot_callback_ext(
        &mut self,
        entity_num: i32,
        view_client_num: i32,
        real_client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> bool {
        if self.loaded.is_none() {
            return true;
        }
        let mut args = [0 as c_int; 12];
        args[0] = entity_num as c_int;
        args[1] = view_client_num as c_int;
        let export = if self.host_ctx.snapshot_callback_ext {
            args[2] = real_client_num as c_int;
            GameExport::SnapshotCallbackExt
        } else {
            GameExport::SnapshotCallback
        };
        match self.call_vm(export, args, engine) {
            Ok(ret) => ret != 0,
            Err(_) => false,
        }
    }

    fn snapshot_client_mask(&self, client_num: i32) -> u64 {
        self.host_ctx
            .entity_client_masks
            .get(&client_num)
            .copied()
            .unwrap_or(0)
    }

    fn set_client_ping(&mut self, client_num: i32, ping_ms: i32) {
        let loc = self.host_ctx.located;
        let idx = usize::try_from(client_num).unwrap_or(usize::MAX);
        if idx < CLASSIC_MAX_CLIENTS
            && let Some(ptr) =
                validated_strided_mut_ptr::<CPlayerState>(loc.clients, loc.client_size, idx)
        {
            // SAFETY: `G_LOCATE_GAME_DATA` registered the writable `gclient_t` table owned by
            // `self.loaded` with stride `loc.client_size >= size_of::<CPlayerState>()`, whose
            // prefix is `playerState_t`. `validated_strided_mut_ptr` verified alignment and
            // overflow-free indexing within `CLASSIC_MAX_CLIENTS`, and `&mut self` ensures
            // exclusive access.
            unsafe {
                (*ptr).ping = ping_ms;
            }
        }
    }

    fn snapshot_entities_for_client(
        &self,
        client_num: i32,
        observer_origin: Vec3,
        world: &dyn CollisionWorld,
    ) -> Vec<EntityState> {
        let loc = self.host_ctx.located;
        if loc.gentities == 0 || loc.gentity_size < std::mem::size_of::<CSharedEntity>() {
            return Vec::new();
        }

        let obs_leaf = world.point_leafnum(observer_origin);
        let obs_cluster = world.leaf_cluster(obs_leaf);
        let obs_area = world.leaf_area(obs_leaf);
        let obs_pvs = world.cluster_pvs(obs_cluster);

        let count = loc.num_gentities.min(8192);
        let mut ents = Vec::new();
        let mut fallback_scratch = Vec::new();
        for idx in 0..count {
            if idx as i32 == client_num {
                continue;
            }
            let Some(ptr) =
                validated_strided_ptr::<CSharedEntity>(loc.gentities, loc.gentity_size, idx)
            else {
                break;
            };
            // SAFETY: `G_LOCATE_GAME_DATA` registered the `gentity_t` table owned by `self.loaded`
            // with `num_gentities` entries and stride `gentity_size >= size_of::<CSharedEntity>()`,
            // and `validated_strided_ptr` verified alignment and overflow-free address arithmetic.
            let ent = unsafe { &*ptr };
            if ent.r.linked == 0 || (ent.r.sv_flags & SVF_NOCLIENT) != 0 {
                continue;
            }
            if (ent.r.sv_flags & SVF_SINGLECLIENT) != 0 && ent.r.single_client != client_num {
                continue;
            }
            if (ent.r.sv_flags & SVF_NOTSINGLECLIENT) != 0 && ent.r.single_client == client_num {
                continue;
            }
            if (ent.r.sv_flags & SVF_CLIENTMASK) != 0 {
                let mask = self
                    .host_ctx
                    .entity_client_masks
                    .get(&(idx as i32))
                    .copied()
                    .unwrap_or_else(|| u64::from(ent.r.single_client as u32));
                if !(0..64).contains(&client_num) || (mask & (1u64 << client_num)) == 0 {
                    continue;
                }
            }

            let visible = if (ent.r.sv_flags & SVF_BROADCAST) != 0 {
                true
            } else {
                let fallback_origin = Vec3::from_array(ent.r.current_origin);
                if let Some(cached) = self.host_ctx.entity_pvs.get(&(idx as i32))
                    && cached.absmin == ent.r.absmin
                    && cached.absmax == ent.r.absmax
                {
                    cluster_areas_visible_in_pvs(
                        world,
                        observer_origin,
                        obs_area,
                        obs_pvs,
                        fallback_origin,
                        &cached.cluster_areas,
                    )
                } else {
                    let absmin = Vec3::from_array(ent.r.absmin);
                    let absmax = Vec3::from_array(ent.r.absmax);
                    fallback_scratch.clear();
                    if absmin.x < absmax.x && absmin.y < absmax.y && absmin.z < absmax.z {
                        collect_box_cluster_areas(world, absmin, absmax, &mut fallback_scratch);
                    }
                    cluster_areas_visible_in_pvs(
                        world,
                        observer_origin,
                        obs_area,
                        obs_pvs,
                        fallback_origin,
                        &fallback_scratch,
                    )
                }
            };

            if !visible {
                continue;
            }
            let mut es = EntityState::from(&ent.s);
            es.number = idx as i32;
            ents.push(es);
        }
        ents
    }

    fn bot_observed_shared_entities(
        &self,
    ) -> Vec<crate::bots::classic_modes::ObservedSharedEntity> {
        bot_observe::extract_shared_entities(self.host_ctx.located)
    }

    fn bot_armed_dynamite(&self) -> Vec<crate::bots::ArmedDynamite> {
        let ents = bot_observe::extract_shared_entities(self.host_ctx.located);
        bot_observe::classify_armed_dynamite(&ents, self.host_ctx.last_level_time_ms)
    }

    fn bot_smoke_clouds(&self) -> Vec<crate::bots::SmokeCloud> {
        let ents = bot_observe::extract_shared_entities(self.host_ctx.located);
        bot_observe::classify_smoke_clouds(&ents)
    }

    fn bot_world_hazards(&self) -> Vec<crate::bots::WorldHazard> {
        let ents = bot_observe::extract_shared_entities(self.host_ctx.located);
        bot_observe::classify_world_hazards(&ents, self.host_ctx.last_level_time_ms)
    }

    fn bot_world_pickups(&self) -> Vec<crate::bots::WorldPickup> {
        let ents = bot_observe::extract_shared_entities(self.host_ctx.located);
        bot_observe::classify_world_pickups(&ents)
    }

    fn bot_team_active_landmines(&self, team: crate::interest::EntityTeam) -> usize {
        let ents = bot_observe::extract_shared_entities(self.host_ctx.located);
        bot_observe::count_team_active_landmines(&ents, team)
    }

    fn bot_mg42_emplacements(&self) -> Vec<crate::bots::mg42::BotMg42Emplacement> {
        let ents = bot_observe::extract_shared_entities(self.host_ctx.located);
        bot_observe::classify_mg42_emplacements(&ents)
    }
}
