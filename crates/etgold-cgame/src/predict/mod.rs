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
//! - `cg_optimizePrediction` (`backupStates` + [`prediction_ok`]), `cg_nopredict`, and
//!   `cg_showmiss` diagnostics, configured through [`PredictionConfig`];
//! - `CG_TouchTriggerPrediction` via [`touch_trigger_prediction`].

use std::sync::Arc;

use etgold_cvar::c_atoi;
use etgold_net::{CMD_BACKUP, CMD_MASK, EntityState, PlayerState, UserCmd};
use etgold_physics::{
    ClipMap, CompositeWorld, DynamicEntityCollider, EntityFlags, ForcedWeaponSelect,
    HOLDBREATHTIME, MAX_SPRINT_TIME, PM_JUMP_DELAY, PmFlags, PmType, PmoveConfig, PmoveExt,
    PmovePlayerState, STAT_HEALTH, pmove, pmove_final_time,
};
use glam::Vec3;
use tracing::info;

use crate::interp::{
    EF_TELEPORT_BIT, ENTITYNUM_MAX_NORMAL, ET_MOVER, InterpolatedEntity, SOLID_BMODEL,
    adjust_position_for_mover_num, carry_point_with_mover, entity_angles_at, entity_transform_at,
    interpolate_player_state, is_prediction_solid,
};
use crate::splines::SplinePaths;

/// Default prediction error decay window in milliseconds (`cg_errordecay = 100`).
pub const DEFAULT_ERROR_DECAY_MS: i32 = 100;

/// Prediction error threshold (Quake units) above which the client snaps immediately instead of
/// smoothing (`> 128.0` units, e.g. server teleports or respawn warps).
pub const MAX_PREDICT_ERROR_UNITS: f32 = 128.0;

/// Minimum reconciliation mismatch (Quake units) below which tiny float noise is ignored.
pub const MIN_PREDICT_ERROR_UNITS: f32 = 0.1;

/// Saved predicted states for `cg_optimizePrediction` (`MAX_BACKUP_STATES = CMD_BACKUP + 2`).
pub const MAX_BACKUP_STATES: usize = CMD_BACKUP + 2;

pub use crate::entity_const::{ET_CONSTRUCTIBLE, ET_OID_TRIGGER};

/// `cg_showmiss` bit: report prediction misses, errors and resets.
pub const SHOWMISS_ERRORS: i32 = 1;
/// `cg_showmiss` bit: report predicted / played-back command counts per frame.
pub const SHOWMISS_COUNTS: i32 = 2;
/// `cg_showmiss` bit: trace `[cmd serverTime : cg.time]` per frame.
pub const SHOWMISS_TIMES: i32 = 4;
/// `cg_showmiss` bit: detail which `CG_PredictionOk` check failed.
pub const SHOWMISS_DETAIL: i32 = 8;

/// Human-readable [`prediction_ok`] codes (`predictionStrings[]`).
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
    /// `cg_optimizePrediction`: reuse saved states and only predict new commands. ET:Legacy
    /// only: vanilla 2.60b `cg_predict.c` has no such cvar (its `CG_PredictionOk` is never
    /// called) and replays every command from the snapshot, so a server state within the
    /// 0.1-unit tolerance always replaces the client's own.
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
    /// Last non-zero [`prediction_ok`] code that forced a full predict (`0` if none).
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
    pub entities: &'a [EntityState],
}

mod convert;
#[cfg(test)]
mod tests;

pub use convert::{
    apply_pmove_to_player_state, net_pm_type_to_physics, physics_pm_type_to_net,
    player_state_to_pmove, pmove_input_to_usercmd, prediction_ok, usercmd_to_pmove_input,
};
use convert::{delta_angle_to_wire, delta_angles_of, saved_prediction_ok};

/// A trigger volume considered by [`touch_trigger_prediction`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TriggerVolume {
    /// Entity number.
    pub entity_num: i32,
    pub e_type: i32,
    /// World-space bounds minimum (model bounds + lerp origin).
    pub mins: Vec3,
    /// World-space bounds maximum.
    pub maxs: Vec3,
    /// `ET_CONSTRUCTIBLE` already built (`aiState`); skipped.
    pub constructed: bool,
}

/// Whether `ps` is eligible to touch objective / constructible triggers
/// (`CG_TouchTriggerPrediction`).
#[inline]
pub(crate) fn can_touch_triggers(ps: &PlayerState) -> bool {
    if ps.stats[STAT_HEALTH] <= 0 {
        return false;
    }
    let spectator =
        ps.pm_type == 2 || PmFlags::from_bits_retain(ps.pm_flags as u32).contains(PmFlags::LIMBO);
    ps.pm_type == 0 || spectator
}

/// Whether a player box `(pmins, pmaxs)` touches `trigger` expanded by 48 units
/// (`BG_BBoxCollision`).
#[inline]
pub(crate) fn trigger_volume_touched(pmins: Vec3, pmaxs: Vec3, trigger: &TriggerVolume) -> bool {
    if trigger.e_type != ET_OID_TRIGGER
        && !(trigger.e_type == ET_CONSTRUCTIBLE && !trigger.constructed)
    {
        return false;
    }
    let mins = trigger.mins - Vec3::splat(48.0);
    let maxs = trigger.maxs + Vec3::splat(48.0);
    // `BG_BBoxCollision`.
    pmins.cmple(maxs).all() && pmaxs.cmpge(mins).all()
}

/// Predicted trigger contacts (`CG_TouchTriggerPrediction`): objective / constructible trigger
/// volumes (expanded by 48 units) overlapping the predicted player box.
///
/// Returns the touched trigger entity numbers. Dead players and non-normal, non-spectator
/// movement modes touch nothing.
#[must_use]
pub fn touch_trigger_prediction(ps: &PlayerState, triggers: &[TriggerVolume]) -> Vec<i32> {
    if !can_touch_triggers(ps) {
        return Vec::new();
    }

    let pmins = ps.origin + ps.mins;
    let pmaxs = ps.origin + ps.maxs;
    triggers
        .iter()
        .filter(|t| trigger_volume_touched(pmins, pmaxs, t))
        .map(|t| t.entity_num)
        .collect()
}

/// One `cg_optimizePrediction` saved state (`cg.backupStates[]`).
#[derive(Debug, Clone)]
struct BackupState {
    ps: PlayerState,
    pm: PmovePlayerState,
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
    valid: bool,
    // Reusable scratch buffer and per-snapshot cache for `SOLID_BMODEL` mover colliders.
    mover_colliders_scratch: Vec<DynamicEntityCollider>,
    cached_movers: Vec<DynamicEntityCollider>,
    cached_mover_mask: [u64; 16],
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
    /// Whether `CS_MODINFO` explicitly supplied `fp` (`g_fixedphysics`), taking precedence over
    /// `CS_SERVERINFO` mod keys (`b_fixedphysics` / `g_fixedphysics`).
    modinfo_sets_fixed_physics: bool,
}

/// Mounted-weapon view limits refreshed before every command (`CG_PredictPlayerState` sets
/// them on `cg.pmext`; the server re-reads them in `ClientThink_real`).
#[derive(Debug, Clone, Copy, PartialEq)]
enum MountedArcs {
    /// MG42 / AA gun (`ps.viewlocked_entNum`): `harc = origin2[0]`, `varc = origin2[1]`,
    /// `centerangles = AngleNormalize180(angles2)`.
    Gun {
        harc: f32,
        varc: f32,
        centerangles: Vec3,
    },
    /// Tank MG: the tank's yaw and pitch (`tank->lerpAngles`).
    Tank { yaw: f32, pitch: f32 },
}

impl MountedArcs {
    fn apply(self, ext: &mut PmoveExt) {
        match self {
            Self::Gun {
                harc,
                varc,
                centerangles,
            } => {
                ext.harc = harc;
                ext.varc = varc;
                ext.centerangles = centerangles;
            }
            Self::Tank { yaw, pitch } => {
                ext.centerangles.y = yaw;
                ext.centerangles.x = pitch;
            }
        }
    }
}

fn angle_normalize_360(angle: f32) -> f32 {
    (360.0_f32 / 65536.0) * (((angle * (65536.0_f32 / 360.0)) as i32 & 65535) as f32)
}

fn angle_normalize_180(angle: f32) -> f32 {
    let a = angle_normalize_360(angle);
    if a > 180.0 { a - 360.0 } else { a }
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
            valid: false,
            mover_colliders_scratch: Vec::new(),
            cached_movers: Vec::new(),
            cached_mover_mask: [0; 16],
            cached_mover_has_extra: false,
            cached_movers_key: None,
            splines: Arc::default(),
            local_tag_parent: None,
            local_tag_mover: None,
            forced_weapon_select: None,
            last_snapshot_dead: false,
            last_snapshot_respawned: false,
            modinfo_sets_fixed_physics: false,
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
        *self = Self::new(pmove_config);
        self.config = config;
        self.error_decay_ms = error_decay_ms;
        self.splines = splines;
        self.local_tag_parent = local_tag_parent;
        self.local_tag_mover = local_tag_mover;
    }

    /// Invalidate cached `SOLID_BMODEL` prediction colliders (call when a new snapshot arrives
    /// or map splines are replaced).
    pub fn invalidate_mover_cache(&mut self) {
        self.cached_movers_key = None;
    }

    /// Refresh the cached `SOLID_BMODEL` colliders evaluated at `time` when the snapshot,
    /// `local_client`, or map splines changed; returns `true` if any solid brush model exists.
    fn update_mover_cache(
        &mut self,
        entities: &[EntityState],
        time: i32,
        local_client: i32,
    ) -> bool {
        let key = (
            time,
            local_client,
            entities.as_ptr() as usize,
            entities.len(),
            Arc::as_ptr(&self.splines) as usize,
        );
        if self.cached_movers_key != Some(key) {
            self.cached_movers.clear();
            self.cached_mover_mask = [0; 16];
            self.cached_mover_has_extra = false;
            for m in entities {
                if m.solid == SOLID_BMODEL
                    && m.modelindex > 0
                    && m.number != local_client
                    && is_prediction_solid(m)
                {
                    // `EF_PATH_LINK` train cars sit behind their parents.
                    let (origin, angles_deg) =
                        entity_transform_at(m, time, entities, &self.splines);
                    self.cached_movers.push(DynamicEntityCollider::InlineModel {
                        entity_num: m.number,
                        model_idx: m.modelindex as usize,
                        origin,
                        angles_deg,
                    });
                    if let Ok(u) = usize::try_from(m.number)
                        && u < 1024
                    {
                        self.cached_mover_mask[u >> 6] |= 1u64 << (u & 63);
                    } else {
                        self.cached_mover_has_extra = true;
                    }
                }
            }
            self.cached_movers_key = Some(key);
        }
        !self.cached_movers.is_empty()
    }

    /// The mounted weapon's view limits for `ps` (`BG_PlayerMounted`), if any.
    fn mounted_arcs(
        &self,
        ps: &PlayerState,
        frame: &PredictionFrame<'_>,
        rendered_entities: &[InterpolatedEntity],
    ) -> Option<MountedArcs> {
        let flags = EntityFlags::from_bits_truncate(ps.e_flags as u32);
        let find = |num: i32| find_entity_by_num(frame.entities, num);
        if flags.intersects(EntityFlags::MG42_ACTIVE | EntityFlags::AAGUN_ACTIVE) {
            let gun = find(ps.viewlocked_ent_num)?;
            let a = gun.angles2;
            return Some(MountedArcs::Gun {
                harc: gun.origin2.x,
                varc: gun.origin2.y,
                centerangles: Vec3::new(
                    angle_normalize_180(a.x),
                    angle_normalize_180(a.y),
                    angle_normalize_180(a.z),
                ),
            });
        }
        if flags.contains(EntityFlags::MOUNTEDTANK) {
            let parent = self.local_tag_parent?;
            let angles = find_interpolated_by_num(rendered_entities, parent)
                .map(|e| e.angles)
                .or_else(|| {
                    find(parent).map(|tank| entity_angles_at(tank, frame.cg_time, &self.splines))
                })?;
            return Some(MountedArcs::Tank {
                yaw: angles.y,
                pitch: angles.x,
            });
        }
        None
    }

    /// Apply the `CS_MODINFO` configstring (`CG_ParseModInfo`): `fp` (`g_fixedphysics`),
    /// `fpv` (`g_fixedphysicsfps`) and `pd` (`g_pronedelay`) feed `Pmove`. Absent keys (e.g.
    /// vanilla `etmain`) mean `0`, like `Q_c_atoi("")`.
    pub fn apply_modinfo(&mut self, info: &str) {
        let find = |key: &str| -> Option<&str> {
            let mut it = info.trim_start_matches('\\').split('\\');
            while let (Some(k), Some(v)) = (it.next(), it.next()) {
                if k.eq_ignore_ascii_case(key) {
                    return Some(v);
                }
            }
            None
        };
        let get = |key: &str| find(key).map_or(0, c_atoi);
        self.modinfo_sets_fixed_physics = find("fp").is_some();
        self.pmove_config.fixed_physics = get("fp") != 0;
        self.pmove_config.fixed_physics_fps = get("fpv");
        self.pmove_config.pronedelay = get("pd");
    }

    /// Apply mod-specific movement physics hints from `CS_SERVERINFO` (`b_fixedphysics` /
    /// `g_fixedphysics` / `g_fixedphysicsfps`, ETJump no-jump-delay, and explicit `g_jumpDelay` /
    /// `b_jumpDelay`) without altering stock `etmain` or ET:Legacy (`CS_MODINFO` `fp`) behavior.
    pub fn apply_serverinfo(&mut self, info: &str, gamename: Option<&str>, fs_game: Option<&str>) {
        let find = |key: &str| -> Option<&str> {
            let mut it = info.trim_start_matches('\\').split('\\');
            while let (Some(k), Some(v)) = (it.next(), it.next()) {
                if k.eq_ignore_ascii_case(key) {
                    return Some(v);
                }
            }
            None
        };
        if !self.modinfo_sets_fixed_physics
            && let Some(fp) = find("g_fixedphysics").or_else(|| find("b_fixedphysics"))
        {
            let enabled = c_atoi(fp) != 0;
            self.pmove_config.fixed_physics = enabled;
            if enabled {
                let fps = find("g_fixedphysicsfps")
                    .or_else(|| find("b_fixedphysicsfps"))
                    .map(c_atoi)
                    .filter(|&v| v > 0)
                    .unwrap_or(125);
                self.pmove_config.fixed_physics_fps = fps;
            }
        }
        let is_etjump = gamename
            .into_iter()
            .chain(fs_game)
            .any(|g| g.trim().eq_ignore_ascii_case("etjump"));
        self.pmove_config.jump_delay_ms =
            if let Some(delay) = find("g_jumpDelay").or_else(|| find("b_jumpDelay")) {
                c_atoi(delay).max(0)
            } else if is_etjump
                || find("g_noJumpDelay")
                    .or_else(|| find("b_noJumpDelay"))
                    .is_some_and(|v| c_atoi(v) != 0)
            {
                0
            } else {
                PM_JUMP_DELAY
            };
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
        self.cmd_number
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

    /// Current remaining un-decayed error vector stored at `predicted_error_time`.
    #[must_use]
    pub const fn raw_error(&self) -> Vec3 {
        self.predicted_error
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

    /// Reconcile against `authoritative_ps` and replay all buffered `UserCmd`s with
    /// `cmd.server_time > authoritative_ps.command_time` through `etgold_physics::pmove`.
    ///
    /// Compatibility wrapper around [`Self::predict`] without mover information; the snapshot
    /// time is approximated by `authoritative_ps.command_time`.
    pub fn predict_player_state(
        &mut self,
        authoritative_ps: &PlayerState,
        cg_time_ms: i32,
        clipmap: &ClipMap,
        dynamic_colliders: &[DynamicEntityCollider],
    ) -> &PlayerState {
        let frame = PredictionFrame {
            physics_time: authoritative_ps.command_time,
            cg_time: cg_time_ms,
            entities: &[],
        };
        self.predict(authoritative_ps, &frame, clipmap, dynamic_colliders)
    }

    fn miss(&mut self, bit: i32, msg: impl FnOnce() -> String) {
        if self.config.show_miss & bit != 0 {
            let text = msg();
            info!(target: "cg_showmiss", "{text}");
            self.stats.messages.push(text);
        }
    }

    /// Full `CG_PredictPlayerState`: replay unacknowledged commands from `authoritative_ps`,
    /// reuse saved states with `cg_optimizePrediction`, measure and decay prediction errors, and
    /// carry the result along with the ground mover to `frame.cg_time`.
    pub fn predict(
        &mut self,
        authoritative_ps: &PlayerState,
        frame: &PredictionFrame<'_>,
        clipmap: &ClipMap,
        dynamic_colliders: &[DynamicEntityCollider],
    ) -> &PlayerState {
        self.predict_interpolated(authoritative_ps, None, frame, clipmap, dynamic_colliders)
    }

    /// [`Self::predict`] with the next snapshot's playerstate (`(next_ps, next_server_time)`,
    /// `cg.nextSnap`) so following (`PMF_FOLLOW`), `cg_nopredict` and intermission blend the
    /// two snapshots (`CG_InterpolatePlayerState`) instead of showing `authoritative_ps` as is.
    /// Pass `None` across a hard cut (`cg.nextFrameTeleport`: follow switch, server restart or
    /// teleport). Following never replays usercmds.
    pub fn predict_interpolated(
        &mut self,
        authoritative_ps: &PlayerState,
        next: Option<(&PlayerState, i32)>,
        frame: &PredictionFrame<'_>,
        clipmap: &ClipMap,
        dynamic_colliders: &[DynamicEntityCollider],
    ) -> &PlayerState {
        self.predict_interpolated_with_rendered(
            authoritative_ps,
            next,
            frame,
            &[],
            clipmap,
            dynamic_colliders,
        )
    }

    /// [`Self::predict_interpolated`] using the frame's already-interpolated `rendered_entities`
    /// (`SnapshotInterpolator::interpolate_entities_into`) as the target mover poses for
    ///
    /// Aligning mover carry with `rendered_entities` eliminates:
    /// - spline-node / `TR_LINEAR_STOP` backwards-carry clamping when `pred_snap == next_snap`
    ///   (`cg_time < physics_time`) and the vehicle started a new trajectory at `next_snap`;
    /// - 1 ms staircase mismatch against sub-ms rendered movers;
    /// - missing carry on `TR_INTERPOLATE` movers;
    /// - 20 Hz snapshot stepping for `EF_MOUNTEDTANK` gunners (`ground_entity_num == NONE`).
    #[allow(clippy::too_many_lines)]
    pub fn predict_interpolated_with_rendered(
        &mut self,
        authoritative_ps: &PlayerState,
        next: Option<(&PlayerState, i32)>,
        frame: &PredictionFrame<'_>,
        rendered_entities: &[InterpolatedEntity],
        clipmap: &ClipMap,
        dynamic_colliders: &[DynamicEntityCollider],
    ) -> &PlayerState {
        let cg_time = frame.cg_time;
        let cg_old_time = if self.valid {
            self.last_cg_time
        } else {
            cg_time
        };
        self.last_cg_time = cg_time;
        self.stats.num_predicted = 0;
        self.stats.num_played_back = 0;
        self.stats.last_mismatch = 0;
        self.stats.exceeded_cmd_backup = false;
        self.stats.messages.clear();
        self.frame_correction = Vec3::ZERO;
        self.frame_mover_step = None;

        // `cg.thisFrameTeleport` (`CG_TransitionSnapshot`): the teleport bit flipped between the
        // previous snapshot and this one. A snapshot keeps its `eFlags` for every frame it is
        // current, so comparing with the last seen value detects each flip exactly once, even
        // when the teleport snapshot repeats `ps.commandTime` (respawn / `setviewpos` in limbo,
        // packet loss, `sv_fps 20`).
        let teleported = self.valid
            && ((authoritative_ps.e_flags ^ self.last_snapshot_eflags) & EF_TELEPORT_BIT) != 0;
        self.last_snapshot_eflags = authoritative_ps.e_flags;
        self.forced_weapon_select = None;
        let game = self.pmove_config.game;

        // Vanilla `etmain` stamina, breath and the jump delay only live in the predicted
        // `pmext`; `ClientSpawn` clears the server's (`memset(client, 0, ...)`, then a full
        // `sprintTime`), so do the same when the snapshot shows the player alive again or
        // freshly spawned (`PMF_RESPAWNED`, also after `map_restart`).
        let dead = authoritative_ps.stats[STAT_HEALTH] <= 0
            || authoritative_ps.pm_type == physics_pm_type_to_net(PmType::Dead)
            || PmFlags::from_bits_retain(authoritative_ps.pm_flags as u32).contains(PmFlags::LIMBO);
        let respawned = PmFlags::from_bits_retain(authoritative_ps.pm_flags as u32)
            .contains(PmFlags::RESPAWNED);
        if !game.is_legacy()
            && ((self.last_snapshot_dead && !dead) || (respawned && !self.last_snapshot_respawned))
        {
            for ext in std::iter::once(&mut self.latest_ext).chain(self.ext_history.iter_mut()) {
                ext.sprint_time = MAX_SPRINT_TIME as f32;
                ext.air_left = HOLDBREATHTIME;
                ext.jump_time = 0;
            }
        }
        self.last_snapshot_dead = dead;
        self.last_snapshot_respawned = respawned;

        // First frame: guarantee a valid predicted state (`cg.validPPS`).
        if !self.valid {
            self.predicted_ps.clone_from(authoritative_ps);
            self.predicted_pmove = player_state_to_pmove(authoritative_ps);
            self.predicted_error = Vec3::ZERO;
            self.predicted_error_time = cg_time;
            self.last_prediction_error = 0.0;
            self.last_mover_pose = None;
        }
        if teleported {
            self.predicted_error = Vec3::ZERO;
            self.predicted_error_time = cg_time;
            self.last_prediction_error = 0.0;
            self.last_mover_pose = None;
            self.miss(SHOWMISS_ERRORS, || {
                "CG_PredictPlayerState: PredictionTeleport".to_owned()
            });
        }

        let pm_flags = PmFlags::from_bits_retain(authoritative_ps.pm_flags as u32);

        // Following another player (or demo playback) just shows the snapshot; `cg_nopredict`
        // and intermission use the snapshot with the latest command's view angles.
        let following = pm_flags.contains(PmFlags::FOLLOW) || self.config.demo_playback;
        if following
            || self.config.no_predict
            || authoritative_ps.pm_type == physics_pm_type_to_net(PmType::Intermission)
        {
            let mut ps = match next {
                Some((next_ps, next_time)) if next_time > frame.physics_time => {
                    // `cg.frameInterpolation` stays inside the snapshot pair: never
                    // extrapolate a followed / demo / nopredict playerstate.
                    let frac = ((cg_time - frame.physics_time) as f32
                        / (next_time - frame.physics_time) as f32)
                        .clamp(0.0, 1.0);
                    interpolate_player_state(authoritative_ps, next_ps, frac, !following)
                }
                _ => authoritative_ps.clone(),
            };
            if following {
                // The followed player's view is the server's; no local error to smooth.
                self.predicted_error = Vec3::ZERO;
                self.predicted_error_time = cg_time;
            }
            if !following && self.cmd_number > 0 {
                let cmd = self.cmd_buffer[(self.cmd_number as usize) & CMD_MASK];
                let input = usercmd_to_pmove_input(&cmd);
                let mut pm = player_state_to_pmove(&ps);
                pm.ext = self.latest_ext;
                if let Some(mount) = self.mounted_arcs(authoritative_ps, frame, rendered_entities) {
                    mount.apply(&mut pm.ext);
                }
                // The latest command covers everything since the snapshot's last processed
                // command; that span bounds the mounted MG42 / set mortar turn rate.
                let frametime = (cmd.server_time - ps.command_time).clamp(0, 1000) as f32 * 0.001;
                etgold_physics::wet_move::pm_update_view_angles_with_world(
                    &mut pm,
                    &input,
                    frametime,
                    clipmap,
                    etgold_physics::MASK_PLAYERSOLID,
                );
                ps.viewangles = pm.view_angles;
                self.latest_ext = pm.ext;
            }
            self.last_mover_pose = None;
            self.predicted_pmove = player_state_to_pmove(&ps);
            self.predicted_ps = ps;
            self.last_replayed_count = 0;
            self.valid = true;
            return &self.predicted_ps;
        }

        // Save only the fields needed to detect prediction errors before running pmove.
        let old_command_time = self.predicted_ps.command_time;
        let old_origin = self.predicted_ps.origin;
        let current = self.cmd_number;

        // If we don't have the commands right after the snapshot, we can't accurately predict a
        // current position. ET:Legacy only reports it (`cg_showmiss`) and predicts on from the
        // oldest command; the map_restart check keeps commands newer than `cg.time` out.
        let oldest_buffered = current - CMD_BACKUP as i32 + 1;
        if oldest_buffered >= 1 {
            let oldest = self.cmd_buffer[(oldest_buffered as usize) & CMD_MASK].server_time;
            if oldest > authoritative_ps.command_time && oldest < cg_time {
                self.stats.exceeded_cmd_backup = true;
                self.miss(SHOWMISS_ERRORS, || {
                    "CG_PredictPlayerState: exceeded PACKET_BACKUP on commands".to_owned()
                });
            }
        }

        // Fill in the current cmd with the latest prediction from `cg.pmext`, once per
        // command number. `cg.pmext` is the state after the last predicted command, i.e. the
        // one every command recorded since then starts from (several commands may have been
        // recorded between two predictions); the replay below refines the later ones.
        if current > 0 && self.ext_captured_cmd != current {
            let oldest = current - CMD_BACKUP as i32 + 1;
            let first = if self.ext_captured_cmd != i32::MIN && self.ext_captured_cmd < current {
                (self.ext_captured_cmd + 1).max(oldest)
            } else {
                current
            };
            for cmd_num in first..=current {
                self.ext_history[(cmd_num as usize) & CMD_MASK] = self.latest_ext;
            }
            self.ext_captured_cmd = current;
        }
        let mount = self.mounted_arcs(authoritative_ps, frame, rendered_entities);

        // Brush models collide at the snapshot time (`CG_ClipMoveToEntities` evaluates them at
        // `cg.physicsTime`); boxes such as players use their interpolated origin.
        // `cg_pmove.trace` is `CG_TraceCapsule` (world + entities, capsule), except spectators
        // use `CG_TraceCapsule_World` (world only); `CompositeWorld` sweeps capsules.
        let spectator = authoritative_ps.pm_type == physics_pm_type_to_net(PmType::Spectator);
        let use_mover_colliders = !spectator
            && !frame.entities.is_empty()
            && self.update_mover_cache(
                frame.entities,
                frame.physics_time,
                authoritative_ps.client_num,
            );
        let mut mover_colliders = std::mem::take(&mut self.mover_colliders_scratch);
        if use_mover_colliders {
            mover_colliders.clear();
            mover_colliders.reserve(dynamic_colliders.len() + self.cached_movers.len());
            for &c in dynamic_colliders {
                let num = match c {
                    DynamicEntityCollider::TempBox { entity_num, .. }
                    | DynamicEntityCollider::InlineModel { entity_num, .. } => entity_num,
                };
                let shadowed = if let Ok(u) = usize::try_from(num)
                    && u < 1024
                {
                    (self.cached_mover_mask[u >> 6] & (1u64 << (u & 63))) != 0
                } else if self.cached_mover_has_extra {
                    self.cached_movers.iter().any(|m| match *m {
                        DynamicEntityCollider::InlineModel { entity_num, .. }
                        | DynamicEntityCollider::TempBox { entity_num, .. } => entity_num == num,
                    })
                } else {
                    false
                };
                if !shadowed {
                    mover_colliders.push(c);
                }
            }
            mover_colliders.extend_from_slice(&self.cached_movers);
        }
        let colliders: &[DynamicEntityCollider] = if spectator {
            &[]
        } else if use_mover_colliders {
            &mover_colliders
        } else {
            dynamic_colliders
        };
        let world = CompositeWorld {
            clipmap,
            entities: colliders,
        };

        let mut cfg = self.pmove_config;
        cfg.client_prediction = true;

        let mut pm_state = player_state_to_pmove(authoritative_ps);
        pm_state.ext = self.latest_ext;
        let physics_time = frame.physics_time;

        // `cg_optimizePrediction` (ET:Legacy): decide which command to start predicting from.
        let optimize = self.config.optimize_prediction && game.is_legacy();
        let mut predict_cmd = 0;
        let mut state_index = 0;
        let full_predict_from = current - CMD_BACKUP as i32 + 1;
        if optimize {
            if teleported || self.stats.exceeded_cmd_backup {
                self.last_predicted_command = 0;
                self.backup_state_tail = self.backup_state_top;
                predict_cmd = full_predict_from;
            } else if physics_time == self.last_physics_time {
                // No new information: incremental predict.
                predict_cmd = self.last_predicted_command + 1;
            } else {
                let mut error = true;
                let mut i = self.backup_state_top;
                while i != self.backup_state_tail {
                    let code = self.backup_states[i]
                        .as_ref()
                        .filter(|saved| saved.ps.command_time == authoritative_ps.command_time)
                        .map(|saved| saved_prediction_ok(authoritative_ps, &saved.ps, game));
                    if let Some(code) = code {
                        if code != 0 {
                            self.stats.last_mismatch = code;
                            self.miss(SHOWMISS_ERRORS, || {
                                let what = PREDICTION_STRINGS.get(code as usize).unwrap_or(&"--");
                                format!(
                                    "CG_PredictPlayerState: errorcode {code} '{what}' at cg.time: {cg_time}"
                                )
                            });
                            break;
                        }
                        // Almost exact: use it as the starting point (clone only on match).
                        if let Some(saved) = self.backup_states[i].as_ref() {
                            pm_state.clone_from(&saved.pm);
                        }
                        self.backup_state_top = (i + 1) % MAX_BACKUP_STATES;
                        predict_cmd = self.last_predicted_command + 1;
                        error = false;
                        break;
                    }
                    i = (i + 1) % MAX_BACKUP_STATES;
                }
                if error {
                    self.last_predicted_command = 0;
                    self.backup_state_tail = self.backup_state_top;
                    predict_cmd = full_predict_from;
                }
            }
            self.last_physics_time = physics_time;
            state_index = self.backup_state_top;
        }

        // The latest command tells us which commands are from a previous map_restart.
        let latest_server_time = self.cmd_buffer[(current.max(0) as usize) & CMD_MASK].server_time;

        // Run cmds.
        let mut moved = false;
        let mut predict_error = self.valid && !teleported;
        let mut replayed = 0usize;
        let mut snapshot_ps: Option<PlayerState> = None;
        let oldest = full_predict_from.max(1);
        let mut ext_seeded = false;
        let mut pending_playback_idx: Option<usize> = None;
        for cmd_num in oldest..=current.max(0) {
            let idx = (cmd_num as usize) & CMD_MASK;
            let cmd = self.cmd_buffer[idx];

            let (cur_command_time, cur_mounted, cur_origin, cur_ground, cur_ext) =
                match pending_playback_idx
                    .and_then(|saved_idx| self.backup_states[saved_idx].as_ref())
                {
                    Some(saved) => (
                        saved.pm.command_time,
                        saved.pm.is_mounted(),
                        saved.pm.origin,
                        saved.pm.ground_entity_num,
                        saved.pm.ext,
                    ),
                    None => (
                        pm_state.command_time,
                        pm_state.is_mounted(),
                        pm_state.origin,
                        pm_state.ground_entity_num,
                        pm_state.ext,
                    ),
                };

            // Check for a prediction error from last frame once the replay reaches the time
            // the previous prediction ended at.
            if predict_error && cur_command_time == old_command_time {
                predict_error = false;
                self.measure_error(
                    cur_mounted,
                    cur_origin,
                    cur_ground,
                    old_origin,
                    frame,
                    authoritative_ps,
                    cg_old_time,
                );
            }

            // Don't do anything if the time is before the snapshot player time.
            if cmd.server_time <= cur_command_time {
                if cmd.server_time == cur_command_time {
                    if let Some(saved_idx) = pending_playback_idx.take()
                        && let Some(saved) = self.backup_states[saved_idx].as_ref()
                    {
                        pm_state.clone_from(&saved.pm);
                    }
                    // Seed edge-triggered state from the acknowledged command.
                    let acked = usercmd_to_pmove_input(&cmd);
                    pm_state.old_buttons = acked.buttons;
                    pm_state.old_wbuttons = acked.wbuttons;
                    pm_state.old_cmd = Some((acked.server_time, acked.angles));
                }
                continue;
            }
            // Don't do anything if the command was from a previous map_restart.
            if cmd.server_time > latest_server_time {
                continue;
            }

            let input = usercmd_to_pmove_input(&cmd);

            // A missing or misaligned saved state is re-predicted from here forward rather than
            // playing back a stale saved pose (which causes local rubber-banding when `CMD_BACKUP`
            // rolls or `pmove_fixed` changes).
            let mut run = !optimize
                || cmd_num >= predict_cmd
                || (state_index + 1) % MAX_BACKUP_STATES == self.backup_state_top;
            if !run {
                match self.backup_states[state_index].as_ref() {
                    Some(saved)
                        if saved.ps.command_time == pmove_final_time(&cfg, input.server_time) => {}
                    Some(_) => {
                        self.miss(SHOWMISS_ERRORS, || "saved state miss".to_owned());
                        predict_cmd = cmd_num;
                        self.backup_state_tail = state_index;
                        run = true;
                    }
                    None => {
                        run = true;
                    }
                }
            }
            if run {
                if let Some(saved_idx) = pending_playback_idx.take()
                    && let Some(saved) = self.backup_states[saved_idx].as_ref()
                {
                    pm_state.clone_from(&saved.pm);
                }
                // `oldpmext`: start from the ext saved just before the first unacknowledged
                // command ran, then carry what `Pmove` produces across the replay (recording it for
                // later frames), so a corrected command's jump / prone / heat state reaches the
                // commands after it instead of being replaced by stale history.
                if ext_seeded {
                    self.ext_history[idx] = pm_state.ext;
                } else {
                    pm_state.ext = self.ext_history[idx];
                    ext_seeded = true;
                }
                if let Some(mount) = mount {
                    mount.apply(&mut pm_state.ext);
                }
                // `cg_pmove.oldcmd = trap_GetUserCmd(cmdNum - 1)`: always the previous usercmd,
                // even when that one was skipped (`pmove_fixed` rounding) and never ran `Pmove`.
                // The oldest replayed command's predecessor slot has been overwritten, so it
                // keeps the seeded / saved `old_cmd`.
                if cmd_num > 1 && (cmd_num > full_predict_from || pm_state.old_cmd.is_none()) {
                    let prev =
                        usercmd_to_pmove_input(&self.cmd_buffer[(idx + CMD_MASK) & CMD_MASK]);
                    pm_state.old_cmd = Some((prev.server_time, prev.angles));
                }
                // `g_debugMove`-style tracing keeps only the newest command's slices.
                if etgold_physics::pm_debug::level() > 0 {
                    etgold_physics::pm_debug::clear();
                }
                pm_state.forced_weapon_select = None;
                pmove(&mut pm_state, &input, &world, &cfg);
                if let Some(forced) = pm_state.forced_weapon_select {
                    self.forced_weapon_select = Some(forced);
                }
                pm_state.old_buttons = input.buttons;
                pm_state.old_wbuttons = input.wbuttons;
                replayed += 1;
                self.stats.num_predicted += 1;

                if optimize {
                    self.last_predicted_command = cmd_num;
                    if (state_index + 1) % MAX_BACKUP_STATES != self.backup_state_top {
                        let snap_ps = snapshot_ps.get_or_insert_with(|| authoritative_ps.clone());
                        apply_pmove_to_player_state(&pm_state, snap_ps);
                        match &mut self.backup_states[state_index] {
                            Some(slot) => {
                                slot.ps.clone_from(snap_ps);
                                slot.pm.clone_from(&pm_state);
                            }
                            slot @ None => {
                                *slot = Some(BackupState {
                                    ps: snap_ps.clone(),
                                    pm: pm_state.clone(),
                                });
                            }
                        }
                        state_index = (state_index + 1) % MAX_BACKUP_STATES;
                        self.backup_state_tail = state_index;
                    }
                }
            } else {
                if ext_seeded {
                    self.ext_history[idx] = cur_ext;
                } else {
                    ext_seeded = true;
                }
                self.stats.num_played_back += 1;
                if self.backup_states[state_index].is_some() {
                    pending_playback_idx = Some(state_index);
                }
                state_index = (state_index + 1) % MAX_BACKUP_STATES;
            }
            moved = true;
        }

        if let Some(saved_idx) = pending_playback_idx.take()
            && let Some(saved) = self.backup_states[saved_idx].as_ref()
        {
            pm_state.clone_from(&saved.pm);
        }

        // Release `world`'s borrow of `mover_colliders` and return the scratch allocation.
        self.mover_colliders_scratch = mover_colliders;

        // The last command may have brought the replay to the time last frame's prediction
        // ended at (fewer commands than frames): compare there too, still once per frame. A
        // snapshot that acknowledges commands beyond everything we predicted has no state at
        // a common time to compare, so (like the reference) it measures no error.
        if predict_error && pm_state.command_time == old_command_time {
            self.measure_error(
                pm_state.is_mounted(),
                pm_state.origin,
                pm_state.ground_entity_num,
                old_origin,
                frame,
                authoritative_ps,
                cg_old_time,
            );
        }

        let stats = (self.stats.num_predicted, self.stats.num_played_back);
        self.miss(SHOWMISS_COUNTS, || {
            format!(
                "cg.time: {cg_time}, numPredicted: {}, numPlayedBack: {}",
                stats.0, stats.1
            )
        });
        self.miss(SHOWMISS_TIMES, || {
            format!("[{} : {cg_time}]", pm_state.command_time)
        });

        self.last_replayed_count = replayed;
        self.valid = true;

        if !moved {
            self.miss(SHOWMISS_ERRORS, || {
                "CG_PredictPlayerState: not moved".to_owned()
            });
            // Every command is acknowledged: show the snapshot, still carried along with the
            // ground mover to `cg.time` so riders do not snap back to `cg.physicsTime` on the
            // frames where no new command was recorded.
            self.apply_mover_carry(&mut pm_state, frame, rendered_entities);
            self.predicted_ps.clone_from(authoritative_ps);
            self.predicted_ps.origin = pm_state.origin;
            if pm_state.delta_angles.y != delta_angles_of(authoritative_ps).y {
                self.predicted_ps.viewangles.y = pm_state.view_angles.y;
                self.predicted_ps.delta_angles[1] = delta_angle_to_wire(pm_state.delta_angles.y);
            }
            self.predicted_pmove = pm_state;
            return &self.predicted_ps;
        }

        // Restore pmext.
        self.latest_ext = pm_state.ext;

        // Adjust for the movement of the ground entity (or mounted tank hull).
        self.apply_mover_carry(&mut pm_state, frame, rendered_entities);

        self.predicted_ps.clone_from(authoritative_ps);
        apply_pmove_to_player_state(&pm_state, &mut self.predicted_ps);
        self.predicted_pmove = pm_state;
        &self.predicted_ps
    }

    /// Active mover `(entity_num, apply_yaw)` carrying `pm_state`: the ground entity when standing
    /// on a mover, or the tank's root mover when `EF_MOUNTEDTANK` leaves `ground_entity_num` as
    /// `ENTITYNUM_NONE` (tank gunners aim in world yaw, so `apply_yaw` is `false`).
    fn active_rider_mover(
        &self,
        eflags: EntityFlags,
        ground_entity_num: i32,
    ) -> Option<(i32, bool)> {
        let mounted_tank = eflags.contains(EntityFlags::MOUNTEDTANK);
        if ground_entity_num > 0 && ground_entity_num < ENTITYNUM_MAX_NORMAL {
            Some((ground_entity_num, !mounted_tank))
        } else if mounted_tank {
            self.local_tag_mover
                .or(self.local_tag_parent)
                .filter(|&n| n > 0 && n < ENTITYNUM_MAX_NORMAL)
                .map(|n| (n, false))
        } else {
            None
        }
    }

    /// Mover `(origin, angles)` at `frame.physics_time` from `frame.entities` (where `pmove`
    /// collided and `authoritative_ps` originated).
    fn mover_pose_at_physics_time(
        &self,
        mover_num: i32,
        frame: &PredictionFrame<'_>,
    ) -> Option<MoverPose> {
        if mover_num <= 0 || mover_num >= ENTITYNUM_MAX_NORMAL {
            return None;
        }
        let mover =
            find_entity_by_num(frame.entities, mover_num).filter(|e| e.e_type == ET_MOVER)?;
        Some(entity_transform_at(
            mover,
            frame.physics_time,
            frame.entities,
            &self.splines,
        ))
    }

    /// `(old_pose_at_physics_time, new_pose_at_render_time)` for `mover_num`.
    ///
    /// Prefers the frame's already-interpolated `rendered_entities` pose so riders stay locked to
    /// the rendered vehicle across spline node transitions, `TR_INTERPOLATE` movers, and sub-ms
    /// render frames; falls back to evaluating `frame.entities` at `frame.cg_time` when no
    /// rendered list was supplied.
    fn resolve_mover_poses(
        &self,
        mover_num: i32,
        frame: &PredictionFrame<'_>,
        rendered_entities: &[InterpolatedEntity],
    ) -> Option<(MoverPose, MoverPose)> {
        let old_pose = self.mover_pose_at_physics_time(mover_num, frame)?;
        let new_pose = find_interpolated_by_num(rendered_entities, mover_num)
            .filter(|e| e.e_type == ET_MOVER)
            .map(|e| (e.origin, e.angles))
            .unwrap_or_else(|| {
                let mover = find_entity_by_num(frame.entities, mover_num)
                    .expect("validated in mover_pose_at_physics_time");
                entity_transform_at(mover, frame.cg_time, frame.entities, &self.splines)
            });
        Some((old_pose, new_pose))
    }

    /// Carry `pm_state` along with its ground mover / mounted tank to the rendered pose and record
    /// the frame-to-frame mover step for sub-tick interpolation.
    fn apply_mover_carry(
        &mut self,
        pm_state: &mut PmovePlayerState,
        frame: &PredictionFrame<'_>,
        rendered_entities: &[InterpolatedEntity],
    ) {
        let current_mover = self.carry_with_ground_mover(pm_state, frame, rendered_entities);
        self.frame_mover_step = match (self.last_mover_pose, current_mover) {
            (Some((prev_num, prev_orig, prev_ang)), Some((curr_num, curr_orig, curr_ang)))
                if prev_num == curr_num =>
            {
                Some(((prev_orig, prev_ang), (curr_orig, curr_ang)))
            }
            _ => None,
        };
        self.last_mover_pose = current_mover;
    }

    /// `CG_AdjustPositionForMover` from `cg.physicsTime` to the rendered mover pose for the
    /// predicted player's ground entity or mounted tank hull.
    fn carry_with_ground_mover(
        &self,
        pm_state: &mut PmovePlayerState,
        frame: &PredictionFrame<'_>,
        rendered_entities: &[InterpolatedEntity],
    ) -> Option<(i32, Vec3, Vec3)> {
        if frame.entities.is_empty() {
            return None;
        }
        let (mover_num, apply_yaw) =
            self.active_rider_mover(pm_state.eflags, pm_state.ground_entity_num)?;
        let (old_pose, new_pose) = self.resolve_mover_poses(mover_num, frame, rendered_entities)?;
        let (origin, delta_angles) = carry_point_with_mover(pm_state.origin, old_pose, new_pose);
        pm_state.origin = origin;
        if apply_yaw && delta_angles.y != 0.0 {
            pm_state.delta_angles.y += delta_angles.y;
            pm_state.view_angles.y += delta_angles.y;
        }
        Some((mover_num, new_pose.0, new_pose.1))
    }

    /// `cg_errordecay` bookkeeping shared by both error paths.
    fn apply_error(&mut self, delta: Vec3, cg_time: i32, cg_old_time: i32) {
        let len = delta.length();
        self.last_prediction_error = len;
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

fn find_entity_by_num(entities: &[EntityState], number: i32) -> Option<&EntityState> {
    match entities.binary_search_by_key(&number, |e| e.number) {
        Ok(idx) => Some(&entities[idx]),
        Err(_) => entities.iter().find(|e| e.number == number),
    }
}

fn find_interpolated_by_num(
    entities: &[InterpolatedEntity],
    number: i32,
) -> Option<&InterpolatedEntity> {
    match entities.binary_search_by_key(&number, |e| e.number) {
        Ok(idx) => Some(&entities[idx]),
        Err(_) => entities.iter().find(|e| e.number == number),
    }
}

/// Replace / add colliders for solid brush-model entities (`SOLID_BMODEL`, any `eType`)
/// positioned at `time`: `CG_ClipMoveToEntities` evaluates their `currentState` trajectories at
/// `cg.physicsTime`, while boxes keep their interpolated origin. Entities `CG_BuildSolidList`
/// leaves out ([`is_prediction_solid`]) are never added. Reuses scratch buffers; returns
/// `false` if `entities` contains no such brush model (allowing the caller to borrow `base`
/// directly with zero copies).
#[cfg(test)]
fn fill_colliders_with_movers_at(
    base: &[DynamicEntityCollider],
    entities: &[EntityState],
    time: i32,
    local_client: i32,
    splines: &SplinePaths,
    mover_indices: &mut Vec<usize>,
    out: &mut Vec<DynamicEntityCollider>,
) -> bool {
    mover_indices.clear();
    for (idx, e) in entities.iter().enumerate() {
        if e.solid == SOLID_BMODEL
            && e.modelindex > 0
            && e.number != local_client
            && is_prediction_solid(e)
        {
            mover_indices.push(idx);
        }
    }
    if mover_indices.is_empty() {
        return false;
    }

    // Ensure mover indices are ordered by ascending `entity.number` for O(log M) binary search.
    if mover_indices
        .windows(2)
        .any(|w| entities[w[0]].number > entities[w[1]].number)
    {
        mover_indices.sort_unstable_by_key(|&idx| entities[idx].number);
    }

    out.clear();
    out.reserve(base.len() + mover_indices.len());
    for &c in base {
        let num = match c {
            DynamicEntityCollider::TempBox { entity_num, .. }
            | DynamicEntityCollider::InlineModel { entity_num, .. } => entity_num,
        };
        if mover_indices
            .binary_search_by_key(&num, |&idx| entities[idx].number)
            .is_err()
        {
            out.push(c);
        }
    }
    for &idx in &*mover_indices {
        let m = &entities[idx];
        // `EF_PATH_LINK` train cars sit behind their parents.
        let (origin, angles_deg) = entity_transform_at(m, time, entities, splines);
        out.push(DynamicEntityCollider::InlineModel {
            entity_num: m.number,
            model_idx: m.modelindex as usize,
            origin,
            angles_deg,
        });
    }
    true
}
