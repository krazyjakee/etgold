//! Client-side movement prediction, 64-slot `UserCmd` replay (`CMD_BACKUP = 64`), and
//! `cg_errordecay` smoothing for Issue #23.
//!
//! Converts `etgold_net::PlayerState` ↔ `etgold_physics::PmovePlayerState`, replays all
//! unacknowledged `UserCmd` frames (`server_time > ps.command_time`) through
//! `etgold_physics::pmove` against `&ClipMap` + dynamic entity colliders, and smoothly decays
//! reconciliation errors over `100ms` (snapping immediately on `EF_TELEPORT_BIT` or errors
//! `> 128` Quake units).

use etgold_net::{CMD_BACKUP, CMD_MASK, PlayerState, UserCmd, short2angle};
use etgold_physics::{
    Buttons, ClipMap, CompositeWorld, DynamicEntityCollider, EntityFlags, MAX_STATS, PmFlags,
    PmType, PmoveConfig, PmoveInput, PmovePlayerState, STAND_MAXS, STAND_MINS, STAND_VIEWHEIGHT,
    STAT_SPRINTTIME, WButtons, pmove,
};
use glam::Vec3;

use crate::interp::EF_TELEPORT_BIT;

/// Default prediction error decay window in milliseconds (`cg_errordecay = 100`).
pub const DEFAULT_ERROR_DECAY_MS: i32 = 100;

/// Prediction error threshold (Quake units) above which the client snaps immediately instead of
/// smoothing (`> 128.0` units, e.g. server teleports or respawn warps).
pub const MAX_PREDICT_ERROR_UNITS: f32 = 128.0;

/// Minimum reconciliation mismatch (Quake units) below which tiny float noise is ignored.
pub const MIN_PREDICT_ERROR_UNITS: f32 = 0.1;

/// Convert a wire `playerState_t.pm_type` integer into [`PmType`].
#[must_use]
pub const fn net_pm_type_to_physics(pm_type: i32) -> PmType {
    match pm_type {
        1 => PmType::Noclip,
        2 => PmType::Spectator,
        3 => PmType::Dead,
        4 => PmType::Freeze,
        5 => PmType::Intermission,
        _ => PmType::Normal,
    }
}

/// Convert a [`PmType`] back into its Protocol 84 wire `pm_type` integer.
#[must_use]
pub const fn physics_pm_type_to_net(pm_type: PmType) -> i32 {
    match pm_type {
        PmType::Normal => 0,
        PmType::Noclip => 1,
        PmType::Spectator => 2,
        PmType::Dead => 3,
        PmType::Freeze => 4,
        PmType::Intermission => 5,
    }
}

/// Convert a networked [`etgold_net::PlayerState`] into an [`etgold_physics::PmovePlayerState`].
#[must_use]
pub fn player_state_to_pmove(ps: &PlayerState) -> PmovePlayerState {
    let mut stats = [0_i32; MAX_STATS];
    for (dst, &src) in stats.iter_mut().zip(ps.stats.iter()) {
        *dst = i32::from(src);
    }

    let mins = if ps.mins == Vec3::ZERO && ps.maxs == Vec3::ZERO {
        STAND_MINS
    } else {
        ps.mins
    };
    let maxs = if ps.mins == Vec3::ZERO && ps.maxs == Vec3::ZERO {
        STAND_MAXS
    } else {
        ps.maxs
    };
    let view_height = if ps.viewheight == 0 && ps.mins == Vec3::ZERO && ps.maxs == Vec3::ZERO {
        STAND_VIEWHEIGHT
    } else {
        ps.viewheight
    };

    let delta_angles = Vec3::new(
        short2angle(ps.delta_angles[0] as i16),
        short2angle(ps.delta_angles[1] as i16),
        short2angle(ps.delta_angles[2] as i16),
    );

    PmovePlayerState {
        origin: ps.origin,
        velocity: ps.velocity,
        view_angles: ps.viewangles,
        mins,
        maxs,
        view_height,
        pm_type: net_pm_type_to_physics(ps.pm_type),
        // Retain every reference `PMF_*` bit (including any not modelled locally) so a
        // predict/apply round-trip never drops server-owned flags.
        pm_flags: PmFlags::from_bits_retain(ps.pm_flags as u32),
        pm_time: ps.pm_time,
        command_time: ps.command_time,
        ground_entity_num: ps.ground_entity_num,
        water_level: 0,
        water_type: 0,
        sprint_time: stats[STAT_SPRINTTIME],
        sprinting: false,
        eflags: EntityFlags::from_bits_truncate(ps.e_flags as u32),
        leanf: ps.leanf,
        stats,
        speed: if ps.speed <= 0 { 320 } else { ps.speed },
        gravity: if ps.gravity == 0 { 800 } else { ps.gravity },
        powerups: ps.powerups,
        delta_angles,
        old_buttons: Buttons::empty(),
        old_wbuttons: WButtons::empty(),
    }
}

/// Write simulated [`PmovePlayerState`] physics fields back into a [`PlayerState`].
pub fn apply_pmove_to_player_state(pm: &PmovePlayerState, ps: &mut PlayerState) {
    ps.origin = pm.origin;
    ps.velocity = pm.velocity;
    ps.viewangles = pm.view_angles;
    ps.mins = pm.mins;
    ps.maxs = pm.maxs;
    ps.viewheight = pm.view_height;
    ps.pm_type = physics_pm_type_to_net(pm.pm_type);
    ps.pm_flags = pm.pm_flags.bits() as i32;
    ps.pm_time = pm.pm_time;
    ps.command_time = pm.command_time;
    ps.ground_entity_num = pm.ground_entity_num;
    ps.leanf = pm.leanf;
    ps.speed = pm.speed;
    ps.gravity = pm.gravity;

    // Preserve non-pmove eFlags bits (e.g. EF_TELEPORT_BIT) while syncing physics-owned flags.
    let pmove_owned_mask = (EntityFlags::DEAD
        | EntityFlags::MG42_ACTIVE
        | EntityFlags::PRONE
        | EntityFlags::PRONE_MOVING)
        .bits();
    let preserved = (ps.e_flags as u32) & !pmove_owned_mask;
    ps.e_flags = (preserved | (pm.eflags.bits() & pmove_owned_mask)) as i32;

    ps.stats[STAT_SPRINTTIME] = pm
        .sprint_time
        .clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
}

/// Convert a wire [`UserCmd`] into an [`etgold_physics::PmoveInput`].
#[must_use]
pub fn usercmd_to_pmove_input(cmd: &UserCmd) -> PmoveInput {
    PmoveInput {
        server_time: cmd.server_time,
        buttons: Buttons::from_bits_truncate(u32::from(cmd.buttons)),
        wbuttons: WButtons::from_bits_truncate(u32::from(cmd.wbuttons)),
        forward_move: cmd.forward_move,
        right_move: cmd.right_move,
        up_move: cmd.up_move,
        angles: Vec3::new(
            short2angle(cmd.angles[0] as i16),
            short2angle(cmd.angles[1] as i16),
            short2angle(cmd.angles[2] as i16),
        ),
    }
}

/// Convert a [`PmoveInput`] into a quantized wire [`UserCmd`] (useful for client input sampling
/// and deterministic tests).
#[must_use]
pub fn pmove_input_to_usercmd(input: &PmoveInput, weapon: u8) -> UserCmd {
    let mut cmd = UserCmd {
        server_time: input.server_time,
        buttons: (input.buttons.bits() & 0xff) as u8,
        wbuttons: (input.wbuttons.bits() & 0xff) as u8,
        weapon,
        flags: 0,
        angles: [0; 3],
        forward_move: input.forward_move,
        right_move: input.right_move,
        up_move: input.up_move,
        double_tap: 0,
        ident_client: 0,
    };
    cmd.set_view_angles(input.angles.x, input.angles.y, input.angles.z);
    cmd
}

/// Client-side movement predictor with a 64-slot `UserCmd` ring buffer (`CMD_BACKUP = 64`),
/// authoritative snapshot reconciliation, and `cg_errordecay` smoothing.
#[derive(Debug, Clone)]
pub struct PredictionState {
    cmd_buffer: [UserCmd; CMD_BACKUP],
    /// Predicted origin stored after each simulated `UserCmd` (`(server_time, origin)`), used to
    /// measure exact reconciliation error when the server acknowledges that `command_time`.
    predicted_history: [(i32, Vec3); CMD_BACKUP],
    cmd_number: i32,
    predicted_ps: PlayerState,
    predicted_pmove: PmovePlayerState,
    predicted_error: Vec3,
    predicted_error_time: i32,
    /// Smoothing decay window in milliseconds (`cg_errordecay`, default `100`).
    pub error_decay_ms: i32,
    /// Magnitude (Quake units) of the latest server-vs-client prediction error (for netgraph).
    pub last_prediction_error: f32,
    /// Physics configuration (`pmove_fixed`, `pmove_msec`, gravity, etc.).
    pub pmove_config: PmoveConfig,
    last_snapshot_command_time: i32,
    last_snapshot_eflags: i32,
    last_replayed_count: usize,
    valid: bool,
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
            predicted_history: [(i32::MIN, Vec3::ZERO); CMD_BACKUP],
            cmd_number: 0,
            predicted_ps: PlayerState::default(),
            predicted_pmove: PmovePlayerState::default(),
            predicted_error: Vec3::ZERO,
            predicted_error_time: 0,
            error_decay_ms: DEFAULT_ERROR_DECAY_MS,
            last_prediction_error: 0.0,
            pmove_config,
            last_snapshot_command_time: i32::MIN,
            last_snapshot_eflags: 0,
            last_replayed_count: 0,
            valid: false,
        }
    }

    /// Reset all prediction buffers and error smoothing state (e.g. on map load / disconnect).
    pub fn reset(&mut self) {
        self.cmd_buffer = [UserCmd::default(); CMD_BACKUP];
        self.predicted_history = [(i32::MIN, Vec3::ZERO); CMD_BACKUP];
        self.cmd_number = 0;
        self.predicted_ps = PlayerState::default();
        self.predicted_pmove = PmovePlayerState::default();
        self.predicted_error = Vec3::ZERO;
        self.predicted_error_time = 0;
        self.last_prediction_error = 0.0;
        self.last_snapshot_command_time = i32::MIN;
        self.last_snapshot_eflags = 0;
        self.last_replayed_count = 0;
        self.valid = false;
    }

    /// Record a locally generated [`UserCmd`] into the 64-slot ring buffer, returning its
    /// monotonic command number (`1..`).
    pub fn record_usercmd(&mut self, cmd: UserCmd) -> i32 {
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

    /// Number of unacknowledged `UserCmd`s replayed on the most recent prediction pass.
    #[must_use]
    pub const fn last_replayed_count(&self) -> usize {
        self.last_replayed_count
    }

    /// Borrow the latest raw predicted [`PlayerState`] (without `cg_errordecay` visual offset).
    #[must_use]
    pub const fn predicted_player_state(&self) -> &PlayerState {
        &self.predicted_ps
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

    /// Reconcile against `authoritative_ps` and replay all buffered `UserCmd`s with
    /// `cmd.server_time > authoritative_ps.command_time` through `etgold_physics::pmove`.
    ///
    /// Updates [`Self::last_prediction_error`] and the `cg_errordecay` smoothing offset when a new
    /// authoritative snapshot arrives.
    pub fn predict_player_state(
        &mut self,
        authoritative_ps: &PlayerState,
        cg_time_ms: i32,
        clipmap: &ClipMap,
        dynamic_colliders: &[DynamicEntityCollider],
    ) -> &PlayerState {
        let new_snapshot = authoritative_ps.command_time != self.last_snapshot_command_time;
        let teleported = self.valid
            && ((authoritative_ps.e_flags ^ self.last_snapshot_eflags) & EF_TELEPORT_BIT) != 0;

        // Reconcile when a new server-acknowledged PlayerState arrives.
        if new_snapshot {
            if teleported || !self.valid {
                self.predicted_error = Vec3::ZERO;
                self.predicted_error_time = cg_time_ms;
                self.last_prediction_error = 0.0;
            } else if let Some(prev_predicted_origin) =
                self.find_predicted_origin_at(authoritative_ps.command_time)
            {
                // Error vector added to the new authoritative origin so the visual camera starts
                // at `prev_predicted_origin` and decays smoothly to the corrected trajectory.
                let delta = prev_predicted_origin - authoritative_ps.origin;
                let err_len = delta.length();
                self.last_prediction_error = err_len;

                if err_len > MAX_PREDICT_ERROR_UNITS {
                    // Large warp / respawn / teleport: snap immediately.
                    self.predicted_error = Vec3::ZERO;
                    self.predicted_error_time = cg_time_ms;
                } else if err_len > MIN_PREDICT_ERROR_UNITS {
                    let current_offset = self.decayed_error_offset(cg_time_ms);
                    self.predicted_error = current_offset + delta;
                    self.predicted_error_time = cg_time_ms;
                }
            } else {
                // Authoritative command_time fell outside the 64-slot ring; check against current
                // predicted origin only if no newer commands were simulated.
                let delta = self.predicted_ps.origin - authoritative_ps.origin;
                let err_len = delta.length();
                self.last_prediction_error = err_len;
                if err_len > MAX_PREDICT_ERROR_UNITS {
                    self.predicted_error = Vec3::ZERO;
                    self.predicted_error_time = cg_time_ms;
                } else if err_len > MIN_PREDICT_ERROR_UNITS {
                    let current_offset = self.decayed_error_offset(cg_time_ms);
                    self.predicted_error = current_offset + delta;
                    self.predicted_error_time = cg_time_ms;
                }
            }

            self.last_snapshot_command_time = authoritative_ps.command_time;
            self.last_snapshot_eflags = authoritative_ps.e_flags;
        }

        // Start from the server-confirmed PlayerState and replay all unacknowledged commands.
        let mut next_ps = authoritative_ps.clone();
        let mut pm_state = player_state_to_pmove(authoritative_ps);
        let world = CompositeWorld {
            clipmap,
            entities: dynamic_colliders,
        };

        let mut replayed = 0usize;
        if self.cmd_number > 0 {
            let oldest = (self.cmd_number - CMD_BACKUP as i32 + 1).max(1);
            for seq in oldest..=self.cmd_number {
                let idx = (seq as usize) & CMD_MASK;
                let cmd = self.cmd_buffer[idx];
                if cmd.server_time < pm_state.command_time {
                    continue;
                }
                if cmd.server_time == pm_state.command_time {
                    // Seed edge-triggered button state from the exact server-acknowledged command.
                    let acked_input = usercmd_to_pmove_input(&cmd);
                    pm_state.old_buttons = acked_input.buttons;
                    pm_state.old_wbuttons = acked_input.wbuttons;
                    continue;
                }
                let input = usercmd_to_pmove_input(&cmd);
                pmove(&mut pm_state, &input, &world, &self.pmove_config);
                self.predicted_history[idx] = (pm_state.command_time, pm_state.origin);
                replayed += 1;
            }
        }

        apply_pmove_to_player_state(&pm_state, &mut next_ps);
        self.predicted_pmove = pm_state;
        self.predicted_ps = next_ps;
        self.last_replayed_count = replayed;
        self.valid = true;

        &self.predicted_ps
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

    /// Look up the previously predicted origin recorded for a specific `command_time`.
    fn find_predicted_origin_at(&self, command_time: i32) -> Option<Vec3> {
        if self.cmd_number <= 0 {
            return None;
        }
        let oldest = (self.cmd_number - CMD_BACKUP as i32 + 1).max(1);
        for seq in (oldest..=self.cmd_number).rev() {
            let idx = (seq as usize) & CMD_MASK;
            let (recorded_time, origin) = self.predicted_history[idx];
            if recorded_time == command_time {
                return Some(origin);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use etgold_physics::{ENTITYNUM_NONE, MAX_SPRINT_TIME};

    use super::*;

    fn standing_player_state(origin: Vec3, command_time: i32) -> PlayerState {
        let mut ps = PlayerState {
            origin,
            command_time,
            mins: STAND_MINS,
            maxs: STAND_MAXS,
            viewheight: STAND_VIEWHEIGHT,
            speed: 320,
            gravity: 800,
            ground_entity_num: ENTITYNUM_NONE,
            ..PlayerState::default()
        };
        ps.stats[STAT_SPRINTTIME] = MAX_SPRINT_TIME as i16;
        ps
    }

    #[test]
    fn prediction_replays_64_slot_ring_and_matches_exact_server_state() {
        let cm = ClipMap::empty();
        let cfg = PmoveConfig {
            pmove_fixed: true,
            pmove_msec: 8,
            ..PmoveConfig::default()
        };

        let initial_ps = standing_player_state(Vec3::new(0.0, 0.0, 1000.0), 0);
        let mut server_pm = player_state_to_pmove(&initial_ps);
        let mut predictor = PredictionState::new(cfg);

        // Push 70 commands (wrapping the 64-slot ring buffer!) while stepping an identical server.
        let mut all_cmds = Vec::with_capacity(70);
        for tick in 1..=70 {
            let input = PmoveInput {
                server_time: tick * 8,
                forward_move: 127,
                right_move: 64,
                angles: Vec3::new(0.0, 15.0, 0.0),
                ..PmoveInput::default()
            };
            let cmd = pmove_input_to_usercmd(&input, 3);
            all_cmds.push(cmd);
            predictor.record_usercmd(cmd);
            // Server uses the exact same quantized wire cmd!
            let server_input = usercmd_to_pmove_input(&cmd);
            pmove(&mut server_pm, &server_input, &cm, &cfg);

            // Feed initial snapshot at tick 1.
            if tick == 1 {
                predictor.predict_player_state(&initial_ps, tick * 8, &cm, &[]);
            }
        }

        // Now deliver an authoritative snapshot at tick 40 (30 unacked commands remain in buffer).
        let mut mid_pm = player_state_to_pmove(&initial_ps);
        for cmd in &all_cmds[..40] {
            let input = usercmd_to_pmove_input(cmd);
            pmove(&mut mid_pm, &input, &cm, &cfg);
        }
        let mut mid_ps = initial_ps.clone();
        apply_pmove_to_player_state(&mid_pm, &mut mid_ps);

        let predicted_origin = predictor
            .predict_player_state(&mid_ps, 70 * 8, &cm, &[])
            .origin;
        assert_eq!(predictor.last_replayed_count(), 30);
        assert!(
            (predicted_origin - server_pm.origin).length() < 1e-4,
            "predicted={:?} server={:?}",
            predicted_origin,
            server_pm.origin
        );
    }

    #[test]
    fn error_decay_smooths_over_100ms_and_snaps_on_teleport_or_large_error() {
        let cm = ClipMap::empty();
        let mut predictor = PredictionState::new(PmoveConfig::default());

        let base_ps = standing_player_state(Vec3::new(0.0, 0.0, 500.0), 1000);
        predictor.predict_player_state(&base_ps, 1000, &cm, &[]);

        // Push command at 1050ms and predict locally.
        let mut cmd = UserCmd {
            server_time: 1050,
            forward_move: 127,
            ..UserCmd::default()
        };
        cmd.set_view_angles(0.0, 0.0, 0.0);
        predictor.record_usercmd(cmd);
        let local_origin = predictor
            .predict_player_state(&base_ps, 1050, &cm, &[])
            .origin;

        // Server acknowledges 1050ms but nudged player by +20 units on X.
        let mut nudged_ps = predictor.predicted_player_state().clone();
        nudged_ps.origin.x += 20.0;
        predictor.predict_player_state(&nudged_ps, 1050, &cm, &[]);

        assert!((predictor.last_prediction_error - 20.0).abs() < 1e-3);
        // At t=1050 (0ms elapsed), smoothed origin equals previous local_origin.
        assert!((predictor.smoothed_origin(1050).x - local_origin.x).abs() < 1e-3);
        // At t=1100 (50ms elapsed = half of 100ms decay), error is halved (-10 units).
        assert!((predictor.decayed_error_offset(1100).x - (-10.0)).abs() < 1e-3);
        // At t=1150 (100ms elapsed), error is completely decayed to 0.
        assert_eq!(predictor.decayed_error_offset(1150), Vec3::ZERO);

        // Large error (> 128 units) snaps immediately without smoothing.
        let mut warped_ps = nudged_ps.clone();
        warped_ps.command_time = 1200;
        warped_ps.origin.x += 250.0;
        predictor.predict_player_state(&warped_ps, 1200, &cm, &[]);
        assert!(predictor.last_prediction_error > 128.0);
        assert_eq!(predictor.decayed_error_offset(1200), Vec3::ZERO);

        // EF_TELEPORT_BIT flip also snaps immediately even for small displacement.
        let mut tp_ps = warped_ps.clone();
        tp_ps.command_time = 1250;
        tp_ps.origin.x += 12.0;
        tp_ps.e_flags ^= EF_TELEPORT_BIT;
        predictor.predict_player_state(&tp_ps, 1250, &cm, &[]);
        assert_eq!(predictor.last_prediction_error, 0.0);
        assert_eq!(predictor.decayed_error_offset(1250), Vec3::ZERO);
    }
}
