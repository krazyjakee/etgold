//! Client-side movement prediction (`CG_PredictPlayerState`), 64-slot `UserCmd` replay
//! (`CMD_BACKUP = 64`), and `cg_errordecay` smoothing.
//!
//! Converts `etgold_net::PlayerState` ↔ `etgold_physics::PmovePlayerState` (movement, events,
//! weapon state), replays all unacknowledged `UserCmd` frames through `etgold_physics::pmove`
//! against `&ClipMap` + dynamic entity colliders, and decays reconciliation errors over `100ms`
//! (snapping immediately on `EF_TELEPORT_BIT` or errors `> 128` Quake units).
//!
//! ET:Legacy parity features:
//! - per-command `pmoveExt_t` history (`oldpmext[]`, bug #166) so replays start from the same
//!   jump / prone / heat state the first prediction saw, carried forward across the replay;
//! - mounted MG42 / AA gun / tank MG view limits (`pmext->harc`, `varc`, `centerangles`) read
//!   from the mounted entity before every command;
//! - `CG_AdjustPositionForMover` for the predicted player (lifts, tanks) — movers collide at the
//!   snapshot time and the result is carried along to `cg.time`;
//! - `cg_optimizePrediction` (`backupStates` + `prediction_ok`), `cg_nopredict`, and
//!   `cg_showmiss` diagnostics, configured through [`PredictionConfig`];
//! - `CG_TouchTriggerPrediction` trigger volumes ([`TriggerVolume`]).

use std::sync::Arc;

use etgold_net::{
    CMD_BACKUP, CMD_MASK, EntityState, MAX_PS_EVENTS, NATIVE_MAX_GENTITIES, PlayerState, UserCmd,
    angle2short, short2angle,
};
use etgold_physics::bg_classes::{PC_COVERTOPS, WP_SILENCED_COLT, WP_SILENCER};
use etgold_physics::weapon::{
    ATTRIBUT_AKIMBO, ATTRIBUT_SILENCED, WEAPON_TYPE_MELEE, WEAPON_TYPE_PISTOL, WEAPON_TYPE_RIFLE,
    WEAPON_TYPE_RIFLENADE,
};
use etgold_physics::{
    Buttons, ClipMap, CompositeColliderIndex, CompositeWorld, DynamicEntityCollider, EntityFlags,
    ForcedWeaponSelect, GameProfile, HOLDBREATHTIME, MAX_PERSISTANT, MAX_SPRINT_TIME, MAX_STATS,
    MAX_WEAPONS, PERS_TEAM, PM_JUMP_DELAY, PmFlags, PmType, PmoveConfig, PmoveExt, PmoveInput,
    PmovePlayerState, STAND_MAXS, STAND_MINS, STAND_VIEWHEIGHT, STAT_AIRLEFT, STAT_HEALTH,
    STAT_PLAYER_CLASS, STAT_SPRINTTIME, TEAM_SPECTATOR, WButtons, WP_NUM_WEAPONS,
    etjump_map_has_jump_delay_bug, owns_weapon, pmove, pmove_final_time, weapon_entry_for,
    weapon_has_type,
};
use glam::Vec3;
use tracing::info;

use crate::bg_public::{
    EF_TELEPORT_BIT, ET_CONSTRUCTIBLE, ET_MOVER, ET_OID_TRIGGER, PERS_SPAWN_COUNT,
    STAT_ANTIWARP_DELAY,
};
use crate::interp::{
    ENTITYNUM_MAX_NORMAL, InterpolatedEntity, SOLID_BMODEL, adjust_position_for_mover_num,
    carry_point_with_mover, entity_angles_at, entity_transform_at, interpolate_player_state,
    is_prediction_solid,
};
use crate::splines::SplinePaths;
use etgold_cvar::{atoi, info_value};

mod convert;
mod movers;
mod prediction_ok;
mod replay;
mod triggers;

pub use convert::{
    apply_pmove_to_player_state, net_pm_type_to_physics, physics_pm_type_to_net,
    player_state_to_pmove, pmove_input_to_usercmd, usercmd_to_pmove_input,
};
use convert::{delta_angle_to_wire, delta_angles_of};
use prediction_ok::saved_prediction_ok;
pub use triggers::TriggerVolume;
pub(crate) use triggers::{can_touch_triggers, trigger_volume_touched};

/// Default prediction error decay window in milliseconds (`cg_errordecay = 100`).
pub const DEFAULT_ERROR_DECAY_MS: i32 = 100;

/// Prediction error threshold (Quake units) above which the client snaps immediately instead of
/// smoothing (`> 128.0` units, e.g. server teleports or respawn warps).
pub const MAX_PREDICT_ERROR_UNITS: f32 = 128.0;

/// Minimum reconciliation mismatch (Quake units) below which tiny float noise is ignored.
pub const MIN_PREDICT_ERROR_UNITS: f32 = 0.1;

/// Saved predicted states for `cg_optimizePrediction` (`MAX_BACKUP_STATES = CMD_BACKUP + 2`).
pub const MAX_BACKUP_STATES: usize = CMD_BACKUP + 2;

/// `cg_showmiss` bit: report prediction misses, errors and resets.
pub const SHOWMISS_ERRORS: i32 = 1;
/// `cg_showmiss` bit: report predicted / played-back command counts per frame.
pub const SHOWMISS_COUNTS: i32 = 2;
/// `cg_showmiss` bit: trace `[cmd serverTime : cg.time]` per frame.
pub const SHOWMISS_TIMES: i32 = 4;

/// Human-readable `prediction_ok` codes (`predictionStrings[]`).
pub const PREDICTION_STRINGS: [&str; 28] = [
    "OK",
    "PM TYPE FLAGS TIME",
    "origin",
    "velocity",
    "eFlags",
    "weapon time",
    "groundEntityNum",
    "--",
    "speed || delta_angles",
    "anim || timer",
    "--",
    "eventSequence",
    "events || eventParms",
    "externalEvent",
    "clientNum",
    "weapon || weaponState",
    "viewangles",
    "viewheight",
    "damage event ...",
    "stats",
    "persistant",
    "powerups",
    "ammo",
    "viewlocked",
    "onFireStart",
    "--",
    "--",
    "grenadeTimeLeft",
];

/// Prediction cvars (`cg_optimizePrediction`, `cg_nopredict`, `cg_showmiss`), set by callers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PredictionConfig {
    /// `cg_optimizePrediction`: reuse saved states and only predict new commands.
    ///
    /// On ET:Legacy, saved states bridge both intermediate frames and new snapshots (when
    /// `saved_prediction_ok` matches within the 0.1-unit tolerance). On `etmain`-derived mods,
    /// saved states are reused incrementally between snapshots (`physics_time` unchanged), while
    /// every new snapshot still replays from the authoritative server state (vanilla 2.60b never
    /// calls `CG_PredictionOk`, so a server state within 0.1 units always replaces the client's).
    pub optimize_prediction: bool,
    /// `cg_nopredict`: show the snapshot state with the latest command's view angles.
    pub no_predict: bool,
    /// `cg_showmiss` bitmask ([`SHOWMISS_ERRORS`] ...); messages go to `tracing` and
    /// [`PredictionStats::messages`].
    pub show_miss: i32,
    /// `cg.demoPlayback`: demo playback just copies the moves (interpolated snapshot
    /// playerstates, like following).
    pub demo_playback: bool,
}

/// Per-pass diagnostics (`numPredicted`, `numPlayedBack`, `cg_showmiss` output).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PredictionStats {
    /// Commands simulated with `Pmove` on the last pass.
    pub num_predicted: usize,
    /// Commands restored from `backupStates` on the last pass.
    pub num_played_back: usize,
    /// Last non-zero `prediction_ok` code that forced a full predict (`0` if none).
    pub last_mismatch: i32,
    /// The last pass could not replay from the snapshot: the commands right after its
    /// `commandTime` already left the `CMD_BACKUP` ring ("exceeded PACKET_BACKUP on commands",
    /// e.g. while a map change stalls the snapshots). Like ET:Legacy (and vanilla, which
    /// comments the freeze out), prediction still runs from the oldest buffered command.
    pub exceeded_cmd_backup: bool,
    /// `cg_showmiss` messages produced by the last pass.
    pub messages: Vec<String>,
}

/// Inputs describing the frame being predicted.
#[derive(Debug, Clone, Copy)]
pub struct PredictionFrame<'a> {
    /// `cg.physicsTime`: server time of the snapshot the authoritative state came from.
    pub physics_time: i32,
    /// `cg.time`.
    pub cg_time: i32,
    /// Snapshot entities; brush models are used for collision at `physics_time` and for
    /// `CG_AdjustPositionForMover`.
    pub entities: &'a [EntityState],
}

/// One `cg_optimizePrediction` saved state (`cg.backupStates[]`).
///
/// `ps` is only populated on `GameProfile::Legacy` where `saved_prediction_ok` compares snapshot
/// playerstates; `etmain`-derived incremental passes only need `pm`.
#[derive(Debug, Clone)]
struct BackupState {
    ps: Option<PlayerState>,
    pm: PmovePlayerState,
}

/// Cached non-mover prediction result reused on intermediate render frames when the authoritative
/// snapshot, `UserCmd` stream, physics configuration, and dynamic colliders have not changed.
#[derive(Debug, Clone)]
struct PredictIdleCache {
    physics_time: i32,
    auth_ps: PlayerState,
    cmd_number: i32,
    latest_cmd: UserCmd,
    pmove_config: PmoveConfig,
    local_tag_parent: Option<i32>,
    local_tag_mover: Option<i32>,
    has_entities: bool,
    dynamic_colliders: Vec<DynamicEntityCollider>,
    base_pm: PmovePlayerState,
    played_back_count: usize,
}

/// World-space `(origin, angles_deg)` pose of a moving brush entity (id Tech 3 Z-up).
pub type MoverPose = (Vec3, Vec3);

/// Client-side movement predictor with a 64-slot `UserCmd` ring buffer (`CMD_BACKUP = 64`),
/// authoritative snapshot reconciliation, and `cg_errordecay` smoothing.
#[derive(Debug, Clone)]
pub struct PredictionState {
    cmd_buffer: [UserCmd; CMD_BACKUP],
    /// `oldpmext[]`: `pmoveExt_t` as it was just before each buffered command first ran.
    ext_history: Box<[PmoveExt; CMD_BACKUP]>,
    ext_captured_cmd: i32,
    latest_ext: PmoveExt,
    cmd_number: i32,
    predicted_ps: PlayerState,
    predicted_pmove: PmovePlayerState,
    predicted_error: Vec3,
    predicted_error_time: i32,
    /// Raw reconciliation shift measured by the latest prediction pass (`old - new` at the
    /// previous prediction's command time; zero when no error was measured). Lets render-side
    /// sub-tick interpolation move its cached previous-tick origin onto the corrected chain.
    frame_correction: Vec3,
    /// `(mover_num, render_origin, render_angles)` used to carry the predicted player at the end
    /// of the previous prediction pass. Keeps error measurement and sub-tick interpolation
    /// aligned across snapshot promotions, spline node transitions, and sub-ms render steps.
    last_mover_pose: Option<(i32, Vec3, Vec3)>,
    /// Frame-to-frame `(prev_pose, curr_pose)` of the mover the player rode on both the previous
    /// and current prediction passes, for [`Self::take_frame_mover_step`].
    frame_mover_step: Option<(MoverPose, MoverPose)>,
    /// Smoothing decay window in milliseconds (`cg_errordecay`, default `100`).
    pub error_decay_ms: i32,
    /// Magnitude (Quake units) of the latest server-vs-client prediction error (for netgraph).
    pub last_prediction_error: f32,
    /// How often this level's error checks missed ([`crate::compat`]). Cleared by
    /// [`Self::reset`]; [`crate::CGameRuntime`] collects it into its [`crate::CompatLog`] first.
    pub miss_stats: crate::compat::PredictionMissStats,
    /// Physics configuration (`pmove_fixed`, `pmove_msec`, gravity, etc.).
    pub pmove_config: PmoveConfig,
    /// Prediction cvars (`cg_optimizePrediction`, `cg_nopredict`, `cg_showmiss`).
    pub config: PredictionConfig,
    /// Diagnostics of the latest prediction pass.
    pub stats: PredictionStats,
    last_snapshot_eflags: i32,
    last_replayed_count: usize,
    last_cg_time: i32,
    // `cg_optimizePrediction` state.
    backup_states: Vec<Option<BackupState>>,
    backup_state_top: usize,
    backup_state_tail: usize,
    last_predicted_command: i32,
    last_physics_time: i32,
    last_auth_command_time: i32,
    valid: bool,
    // Reusable scratch buffer, spatial index, and per-snapshot cache for `SOLID_BMODEL` mover
    // colliders.
    mover_colliders_scratch: Vec<DynamicEntityCollider>,
    collider_index: CompositeColliderIndex,
    cached_movers: Vec<DynamicEntityCollider>,
    cached_mover_mask: [u64; NATIVE_MAX_GENTITIES / 64],
    cached_mover_has_extra: bool,
    cached_movers_key: Option<(i32, i32, usize, usize, usize)>,
    /// Map spline paths for `TR_SPLINE` / `TR_LINEAR_PATH` movers (collision, rider carry and
    /// the mounted tank's angles); kept across [`Self::reset`].
    pub splines: Arc<SplinePaths>,
    /// `cg_entities[ps.clientNum].tagParent` (`CS_TAGCONNECTS`): the tank the local player's
    /// entity is attached to, whose angles centre the tank MG (`EF_MOUNTEDTANK`).
    pub local_tag_parent: Option<i32>,
    /// Root `ET_MOVER` entity carrying [`Self::local_tag_parent`] (usually the same entity, or
    /// the tank hull when the player is tag-connected to a turret child). Used to carry an
    /// `EF_MOUNTEDTANK` gunner smoothly when `ground_entity_num` is `ENTITYNUM_NONE`.
    pub local_tag_mover: Option<i32>,
    /// Latest forced weapon switch's `cg.weaponSelect` update from the commands predicted in
    /// the last pass ([`Self::take_forced_weapon_select`]).
    forced_weapon_select: Option<ForcedWeaponSelect>,
    /// The previous snapshot's local player was dead (vanilla stamina reset on respawn).
    last_snapshot_dead: bool,
    /// Whether the last snapshot's playerstate had `PMF_RESPAWNED`.
    last_snapshot_respawned: bool,
    /// Last non-following alive `persistant[PERS_SPAWN_COUNT]` observed, used to seed
    /// `pmext.silenced_side_arm` on spawn / respawn (`SetWolfSpawnWeapons` / `CG_Respawn`).
    last_spawn_count: Option<i16>,
    /// Last non-following alive `stats[STAT_PLAYER_CLASS]` observed, so class swaps reset
    /// `pmext.silenced_side_arm` even if `PERS_SPAWN_COUNT` does not increment.
    last_player_class: Option<i16>,
    /// Whether `CS_MODINFO` explicitly supplied `fp` (`g_fixedphysics`), taking precedence over
    /// `CS_SERVERINFO` mod keys (`b_fixedphysics` / `g_fixedphysics`).
    modinfo_sets_fixed_physics: bool,
    /// Whether ETJump `CS_ETJUMP_WS_KEYS` explicitly supplied `njd`, taking precedence over the
    /// legacy pre-3.5 `CS_SYSTEMINFO` `shared` bitmask.
    etjump_ws_keys_sets_njd: bool,
    /// Native drivable-vehicle driver prediction (`bg_vmove` replay, #58).
    vehicle_predictor: crate::vehicles::ClientVehiclePredictor,
    /// The vehicle seat the local player occupied on the latest prediction pass.
    seated_vehicle: Option<crate::vehicles::LocalSeatedVehicle>,
    /// Idle-frame cache skipping redundant `pmove` replay & collider sync between physics ticks.
    idle_cache: Option<PredictIdleCache>,
}

impl Default for PredictionState {
    fn default() -> Self {
        Self::new(PmoveConfig::default())
    }
}

impl PredictionState {
    /// Create a fresh [`PredictionState`] with the given [`PmoveConfig`].
    #[must_use]
    pub fn new(pmove_config: PmoveConfig) -> Self {
        Self {
            cmd_buffer: [UserCmd::default(); CMD_BACKUP],
            ext_history: Box::new([PmoveExt::default(); CMD_BACKUP]),
            ext_captured_cmd: i32::MIN,
            latest_ext: PmoveExt::default(),
            cmd_number: 0,
            predicted_ps: PlayerState::default(),
            predicted_pmove: PmovePlayerState::default(),
            predicted_error: Vec3::ZERO,
            predicted_error_time: 0,
            frame_correction: Vec3::ZERO,
            last_mover_pose: None,
            frame_mover_step: None,
            error_decay_ms: DEFAULT_ERROR_DECAY_MS,
            last_prediction_error: 0.0,
            miss_stats: crate::compat::PredictionMissStats::default(),
            pmove_config,
            config: PredictionConfig::default(),
            stats: PredictionStats::default(),
            last_snapshot_eflags: 0,
            last_replayed_count: 0,
            last_cg_time: 0,
            backup_states: vec![None; MAX_BACKUP_STATES],
            backup_state_top: 0,
            backup_state_tail: 0,
            last_predicted_command: 0,
            last_physics_time: i32::MIN,
            last_auth_command_time: i32::MIN,
            valid: false,
            mover_colliders_scratch: Vec::new(),
            collider_index: CompositeColliderIndex::new(),
            cached_movers: Vec::new(),
            cached_mover_mask: [0; NATIVE_MAX_GENTITIES / 64],
            cached_mover_has_extra: false,
            cached_movers_key: None,
            splines: Arc::default(),
            local_tag_parent: None,
            local_tag_mover: None,
            forced_weapon_select: None,
            last_snapshot_dead: false,
            last_snapshot_respawned: false,
            last_spawn_count: None,
            last_player_class: None,
            modinfo_sets_fixed_physics: false,
            etjump_ws_keys_sets_njd: false,
            vehicle_predictor: crate::vehicles::ClientVehiclePredictor::new(),
            seated_vehicle: None,
            idle_cache: None,
        }
    }

    /// Reset all prediction buffers and error smoothing state (e.g. on map load / disconnect).
    pub fn reset(&mut self) {
        let pmove_config = self.pmove_config;
        let config = self.config;
        let error_decay_ms = self.error_decay_ms;
        let splines = std::mem::take(&mut self.splines);
        let local_tag_parent = self.local_tag_parent;
        let local_tag_mover = self.local_tag_mover;
        let vehicle_defs = Arc::clone(self.vehicle_predictor.registry());
        *self = Self::new(pmove_config);
        self.config = config;
        self.error_decay_ms = error_decay_ms;
        self.splines = splines;
        self.local_tag_parent = local_tag_parent;
        self.local_tag_mover = local_tag_mover;
        self.vehicle_predictor.set_registry(vehicle_defs);
    }

    /// Install the active data-driven [`etgold_physics::VehicleDefRegistry`] for vehicle
    /// prediction (#168).
    pub fn set_vehicle_defs(&mut self, defs: Arc<etgold_physics::VehicleDefRegistry>) {
        self.vehicle_predictor.set_registry(defs);
    }

    /// Invalidate cached `SOLID_BMODEL` prediction colliders (call when a new snapshot arrives
    /// or map splines are replaced).
    pub fn invalidate_mover_cache(&mut self) {
        self.cached_movers_key = None;
        self.idle_cache = None;
    }

    /// Apply the `CS_MODINFO` configstring (`CG_ParseModInfo`): `fp` (`g_fixedphysics`),
    /// `fpv` (`g_fixedphysicsfps`) and `pd` (`g_pronedelay`) feed `Pmove`. Absent keys (e.g.
    /// vanilla `etmain`) mean `0`, like `Q_atoi("")`.
    pub fn apply_modinfo(&mut self, info: &str) {
        let find = |key: &str| info_value(info, key);
        let get = |key: &str| find(key).map_or(0, atoi);
        self.modinfo_sets_fixed_physics = find("fp").is_some();
        self.pmove_config.fixed_physics = get("fp") != 0;
        self.pmove_config.fixed_physics_fps = get("fpv");
        self.pmove_config.pronedelay = get("pd");
    }

    /// Apply mod-specific movement physics hints from `CS_SERVERINFO` (`b_fixedphysics` /
    /// `g_fixedphysics` / `g_fixedphysicsfps`, ETJump surface jump-delay rules and `jumpDelayBug`
    /// map list, and explicit `g_jumpDelay` / `b_jumpDelay`) without altering stock `etmain` or
    /// ET:Legacy (`CS_MODINFO` `fp`) behavior.
    pub fn apply_serverinfo(&mut self, info: &str, gamename: Option<&str>, fs_game: Option<&str>) {
        let find = |key: &str| info_value(info, key);
        if !self.modinfo_sets_fixed_physics
            && let Some(fp) = find("g_fixedphysics").or_else(|| find("b_fixedphysics"))
        {
            let enabled = atoi(fp) != 0;
            self.pmove_config.fixed_physics = enabled;
            if enabled {
                let fps = find("g_fixedphysicsfps")
                    .or_else(|| find("b_fixedphysicsfps"))
                    .map(atoi)
                    .filter(|&v| v > 0)
                    .unwrap_or(125);
                self.pmove_config.fixed_physics_fps = fps;
            }
        }
        let is_etjump = self.pmove_config.game == GameProfile::Etjump
            || gamename
                .into_iter()
                .chain(fs_game)
                .any(|g| g.trim().to_ascii_lowercase().starts_with("etjump"));
        self.pmove_config.etjump_surface_jump_delay = is_etjump;
        self.pmove_config.jump_delay_bug =
            is_etjump && find("mapname").is_some_and(etjump_map_has_jump_delay_bug);
        if !is_etjump {
            self.pmove_config.worldspawn_no_jump_delay = false;
            self.etjump_ws_keys_sets_njd = false;
        }
        self.pmove_config.jump_delay_ms =
            if let Some(delay) = find("g_jumpDelay").or_else(|| find("b_jumpDelay")) {
                atoi(delay).max(0)
            } else if find("g_noJumpDelay")
                .or_else(|| find("b_noJumpDelay"))
                .is_some_and(|v| atoi(v) != 0)
            {
                0
            } else {
                PM_JUMP_DELAY
            };
        self.idle_cache = None;
    }

    /// Clear ETJump worldspawn jump-delay state before applying a new gamestate.
    pub fn reset_etjump_worldspawn(&mut self) {
        self.pmove_config.worldspawn_no_jump_delay = false;
        self.etjump_ws_keys_sets_njd = false;
        self.idle_cache = None;
    }

    /// Apply ETJump 3.7+ `CS_ETJUMP_WS_KEYS` (wire configstring `41`): parses `njd`
    /// (`worldspawn` `nojumpdelay`).
    pub fn apply_etjump_ws_keys(&mut self, info: &str) {
        if let Some(njd) = info_value(info, "njd") {
            self.etjump_ws_keys_sets_njd = true;
            self.pmove_config.worldspawn_no_jump_delay = atoi(njd) != 0;
        } else {
            self.etjump_ws_keys_sets_njd = false;
            self.pmove_config.worldspawn_no_jump_delay = false;
        }
        self.idle_cache = None;
    }

    /// Apply pre-3.5 ETJump `CS_SYSTEMINFO` `shared` bitmask (`BG_LEVEL_NO_JUMPDELAY = 1 << 1`)
    /// when `CS_ETJUMP_WS_KEYS` has not supplied `njd`.
    pub fn apply_etjump_systeminfo(&mut self, info: &str) {
        const BG_LEVEL_NO_JUMPDELAY: i32 = 1 << 1;
        if !self.etjump_ws_keys_sets_njd
            && let Some(shared) = info_value(info, "shared")
        {
            self.pmove_config.worldspawn_no_jump_delay =
                (atoi(shared) & BG_LEVEL_NO_JUMPDELAY) != 0;
            self.idle_cache = None;
        }
    }

    /// Record a locally generated [`UserCmd`] into the 64-slot ring buffer, returning its
    /// monotonic command number (`1..`).
    ///
    /// `cmd.weapon` is in the server's numbering (it is the usercmd sent on the wire); it is
    /// stored in the internal (ET:Legacy) numbering pmove uses.
    pub fn record_usercmd(&mut self, mut cmd: UserCmd) -> i32 {
        let weapon = self
            .pmove_config
            .game
            .weapon_from_wire(i32::from(cmd.weapon));
        cmd.weapon = u8::try_from(weapon).unwrap_or(0);
        self.cmd_number += 1;
        let idx = (self.cmd_number as usize) & CMD_MASK;
        self.cmd_buffer[idx] = cmd;
        self.idle_cache = None;
        self.cmd_number
    }

    /// The vehicle seat the local player occupied on the latest prediction pass (`None` on
    /// foot), with the vehicle state the camera and vehicle renderer share.
    #[must_use]
    pub const fn seated_vehicle(&self) -> Option<&crate::vehicles::LocalSeatedVehicle> {
        self.seated_vehicle.as_ref()
    }

    /// Copy buffered commands newer than `command_time` (oldest first) into `buf` without heap
    /// allocation and return the populated prefix slice.
    fn unacked_cmds_into<'a>(
        &self,
        command_time: i32,
        buf: &'a mut [UserCmd; CMD_BACKUP],
    ) -> &'a [UserCmd] {
        let current = self.cmd_number;
        let oldest = current.saturating_sub(CMD_BACKUP as i32 - 1).max(1);
        let mut len = 0;
        for n in oldest..=current {
            let cmd = self.cmd_buffer[(n as usize) & CMD_MASK];
            if cmd.server_time > command_time && len < buf.len() {
                buf[len] = cmd;
                len += 1;
            }
        }
        &buf[..len]
    }

    /// Current monotonic `UserCmd` sequence number (`0` if none recorded).
    #[must_use]
    pub const fn current_cmd_number(&self) -> i32 {
        self.cmd_number
    }

    /// Number of `UserCmd`s simulated with `Pmove` on the most recent prediction pass.
    #[must_use]
    pub const fn last_replayed_count(&self) -> usize {
        self.last_replayed_count
    }

    /// Borrow the latest raw predicted [`PlayerState`] (without `cg_errordecay` visual offset).
    #[must_use]
    pub const fn predicted_player_state(&self) -> &PlayerState {
        &self.predicted_ps
    }

    /// `cg.pmext.silencedSideArm` from the latest prediction (bit 0 silenced pistol, bit 1
    /// rifle grenade attached), used to keep weapon selection in sync with attachments.
    #[must_use]
    pub const fn silenced_side_arm(&self) -> i32 {
        self.latest_ext.silenced_side_arm
    }

    /// The `cg.weaponSelect` update of the latest forced weapon switch (set MG without prone,
    /// scoped rifle unscope, empty satchel detonator) the last prediction pass ran into, if
    /// any (`PmoveSingle`'s `#ifdef CGAMEDLL` blocks). Taking it clears it.
    pub fn take_forced_weapon_select(&mut self) -> Option<ForcedWeaponSelect> {
        self.forced_weapon_select.take()
    }

    /// Borrow the latest [`PmovePlayerState`] produced by `etgold_physics::pmove`.
    #[must_use]
    pub const fn predicted_pmove_state(&self) -> &PmovePlayerState {
        &self.predicted_pmove
    }

    /// Raw origin shift (`old - new`) the latest prediction pass applied when it reconciled
    /// last frame's prediction with the replay (zero if nothing was measured this pass).
    ///
    /// The visible part of this shift is hidden by [`Self::decayed_error_offset`]; render-side
    /// caches of earlier predicted origins (sub-tick interpolation) must subtract it so they
    /// stay on the same chain as [`Self::predicted_player_state`]. Taking it clears it, so a
    /// frame without a prediction pass never re-applies a stale shift.
    pub fn take_frame_correction(&mut self) -> Vec3 {
        std::mem::take(&mut self.frame_correction)
    }

    /// Frame-to-frame `(prev_pose, curr_pose)` of the mover the player rode on both the previous
    /// and current prediction passes (`None` when not riding a mover or when switching movers).
    ///
    /// Render-side sub-tick interpolation carries its cached tick origins by this step so the
    /// vehicle's continuous motion is never lagged or beat-aliased by `com_maxfps` tick blending
    /// while the player's own movement on the vehicle stays sub-tick smooth. Taking it clears it.
    pub fn take_frame_mover_step(&mut self) -> Option<(MoverPose, MoverPose)> {
        self.frame_mover_step.take()
    }

    /// `cg_errordecay` bookkeeping shared by both error paths.
    fn apply_error(&mut self, delta: Vec3, cg_time: i32, cg_old_time: i32) {
        let len = delta.length();
        self.last_prediction_error = len;
        self.miss_stats.record(
            len,
            len > MIN_PREDICT_ERROR_UNITS,
            len > MAX_PREDICT_ERROR_UNITS,
        );
        if len > MAX_PREDICT_ERROR_UNITS {
            // Large warp / respawn: snap immediately.
            self.predicted_error = Vec3::ZERO;
            self.predicted_error_time = cg_time;
            return;
        }
        if len > MIN_PREDICT_ERROR_UNITS {
            self.miss(SHOWMISS_ERRORS, || format!("Prediction miss: {len}"));
            if self.error_decay_ms > 0 {
                let t = cg_time - self.predicted_error_time;
                let f = ((self.error_decay_ms - t) as f32 / self.error_decay_ms as f32).max(0.0);
                if f > 0.0 {
                    self.miss(SHOWMISS_ERRORS, || format!("Double prediction decay: {f}"));
                }
                self.predicted_error *= f;
            } else {
                self.predicted_error = Vec3::ZERO;
            }
            self.predicted_error += delta;
            self.predicted_error_time = cg_old_time;
        }
    }

    /// Compare last frame's final prediction with the replay at the same command time,
    /// adjusted for the ground mover (`CG_PredictPlayerState` error check).
    #[allow(clippy::too_many_arguments)]
    fn measure_error(
        &mut self,
        is_mounted: bool,
        origin: Vec3,
        ground_entity_num: i32,
        old_origin: Vec3,
        frame: &PredictionFrame<'_>,
        authoritative_ps: &PlayerState,
        cg_old_time: i32,
    ) {
        if is_mounted {
            // No prediction errors here, we're locked in place.
            self.predicted_error = Vec3::ZERO;
            self.last_prediction_error = 0.0;
            return;
        }
        let adjusted = if let Some((prev_mover, prev_origin, prev_angles)) = self.last_mover_pose
            && prev_mover == ground_entity_num
            && let Some(old_pose) = self.mover_pose_at_physics_time(ground_entity_num, frame)
        {
            carry_point_with_mover(origin, old_pose, (prev_origin, prev_angles)).0
        } else {
            adjust_position_for_mover_num(
                origin,
                ground_entity_num,
                frame.entities,
                frame.physics_time,
                cg_old_time,
                authoritative_ps.origin,
                &self.splines,
            )
            .0
        };
        if old_origin != adjusted {
            self.miss(SHOWMISS_ERRORS, || "Prediction error.".to_owned());
        }
        self.frame_correction = old_origin - adjusted;
        self.apply_error(old_origin - adjusted, frame.cg_time, cg_old_time);
    }

    /// Compute the remaining linear `cg_errordecay` visual offset at `cg_time_ms`.
    #[must_use]
    pub fn decayed_error_offset(&self, cg_time_ms: i32) -> Vec3 {
        if self.error_decay_ms <= 0 || self.predicted_error == Vec3::ZERO {
            return Vec3::ZERO;
        }
        let elapsed = cg_time_ms - self.predicted_error_time;
        if elapsed <= 0 {
            return self.predicted_error;
        }
        if elapsed >= self.error_decay_ms {
            return Vec3::ZERO;
        }
        let remaining_frac = (self.error_decay_ms - elapsed) as f32 / self.error_decay_ms as f32;
        self.predicted_error * remaining_frac
    }

    /// Return the visually smoothed player origin (`predicted_ps.origin + decayed_error_offset`).
    #[must_use]
    pub fn smoothed_origin(&self, cg_time_ms: i32) -> Vec3 {
        self.predicted_ps.origin + self.decayed_error_offset(cg_time_ms)
    }
}

#[cfg(test)]
mod tests;
