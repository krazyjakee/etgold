//! Server-side command timing guard, forced 125 Hz `pmove_fixed` configuration, speedhack
//! detection, command-rate limiting, ET-style antiwarp burst smoothing, and lag-compensation
//! rewind clamping (issue #51).

use std::collections::VecDeque;

use etgold_net::UserCmd;
use etgold_physics::PmoveConfig;

/// Native ETGold server simulation tick rate in Hz (`sv_fps = 20`, 50 ms server frame).
pub const NATIVE_SV_FPS: u32 = 20;

/// Forced fixed player movement step in milliseconds (`pmove_fixed 1`, `pmove_msec 8` = 125 Hz).
pub const NATIVE_PMOVE_MSEC: i32 = 8;

/// Maximum sustained `usercmd_t` rate per client in a 1-second sliding window before soft
/// throttling engages.
///
/// The server only executes cmds whose `serverTime` advances (ET:Legacy `SV_UserMove`), so an
/// honest client tops out at one cmd per millisecond whatever its `com_maxfps` (125, 250, 333
/// and higher are all common in ET). Claimed time running ahead of real time is the speedhack
/// check's job, not this one.
pub const MAX_COMMANDS_PER_SECOND: u32 = 1_000;

/// Maximum lag-compensation (antilag) rewind window in milliseconds.
pub const MAX_ANTILAG_REWIND_MS: i32 = 250;

/// Maximum cumulative positive clock lead (claimed command time ahead of real elapsed server time)
/// before dropping the client for speedhacking.
pub const SPEEDHACK_DRIFT_LIMIT_MS: i32 = 500;

/// Maximum movement step duration (milliseconds) accepted from a single `usercmd_t`.
pub const MAX_SINGLE_CMD_MSEC: i32 = 200;

/// Sliding window duration (milliseconds) for per-second command-rate limiting.
const RATE_WINDOW_MS: i64 = 1_000;

/// Hard command-rate flood threshold above [`MAX_COMMANDS_PER_SECOND`] that triggers an immediate
/// protocol violation drop rather than soft throttling.
/// The extra headroom matches [`SPEEDHACK_DRIFT_LIMIT_MS`]: a client catching up after a stall
/// (for example the map load) may legally send that many extra 1 ms cmds at once.
const HARD_FLOOD_COMMANDS_PER_SECOND: u32 =
    MAX_COMMANDS_PER_SECOND + SPEEDHACK_DRIFT_LIMIT_MS as u32;

/// Maximum antiwarp movement burst budget (milliseconds) that may be consumed in a single server
/// frame after a client stall (2 server frames at 20 Hz, strictly `<= MAX_SINGLE_CMD_MSEC`).
const MAX_ANTIWARP_BURST_MS: i64 = 100;

/// Maximum initial absolute skew (milliseconds) accepted between a client's first `usercmd_t`
/// timestamp and the server clock.
const MAX_INITIAL_CLOCK_SKEW_MS: i64 = 5_000;

/// Maximum backward timestamp delta (milliseconds) tolerated as duplicate/reordered UDP backup
/// before treating the timestamp as an impossible protocol violation.
const MAX_BACKWARD_CMD_MS: i64 = 2_000;

/// Maximum legal 16-bit wire angle magnitude in `usercmd_t.angles` (accepting both signed
/// `-32768..=32767` and unsigned `0..=65535` encodings).
const MAX_ANGLE_MAGNITUDE: i32 = 65_536;

/// Maximum legal 3-bit value for `usercmd_t.double_tap` (`0..=7`).
const MAX_DOUBLE_TAP: u8 = 7;

/// Verdict returned by [`ClientTimingGuard::validate_usercmd`] for each incoming `usercmd_t`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandTimingVerdict {
    /// Command is valid and should be simulated with `effective_server_time` and
    /// `clamped_delta_ms` (`0..=MAX_SINGLE_CMD_MSEC`).
    Accept {
        /// Monotonic effective command timestamp after antiwarp smoothing.
        effective_server_time: i32,
        /// Clamped movement step delta in milliseconds applied to this command.
        clamped_delta_ms: i32,
    },
    /// Soft throttle (transient rate burst, stale/duplicate command, or exhausted antiwarp burst
    /// budget for this server frame). Skip movement execution without dropping the client.
    RateLimited,
    /// Hard protocol violation (speedhack, impossible timestamp, out-of-range fields, or sustained
    /// command flooding). The server should drop the client and log the reason.
    DropViolation(String),
}

/// Per-client command timing validator implementing clock-offset calibration, speedhack drift
/// detection, sliding 1-second command-rate limiting, and ET-style antiwarp burst smoothing.
#[derive(Debug, Clone)]
pub struct ClientTimingGuard {
    /// Server timestamp when the guard was created or last advanced.
    last_real_server_time_ms: i32,
    /// Calibrated `cmd.server_time - server_time_ms` established on the first valid command.
    clock_offset_ms: Option<i64>,
    /// Last accepted raw `cmd.server_time` reported by the client.
    last_raw_cmd_time_ms: Option<i32>,
    /// Last monotonic effective server time emitted to `pmove` after antiwarp smoothing.
    last_effective_cmd_time_ms: Option<i32>,
    /// Total accepted (antiwarp-clamped) movement milliseconds executed for this client.
    accumulated_cmd_time_ms: i64,
    /// Total real elapsed server milliseconds observed since calibration.
    accumulated_real_time_ms: i64,
    /// ET-style antiwarp burst budget (milliseconds) available to execute in the current frame.
    antiwarp_budget_ms: i64,
    /// Bounded sliding 1-second queue of server arrival timestamps for received `usercmd_t`s.
    recent_cmd_times: VecDeque<i32>,
}

impl ClientTimingGuard {
    /// Construct a new [`ClientTimingGuard`] anchored at `initial_server_time_ms`.
    #[must_use]
    pub fn new(initial_server_time_ms: i32) -> Self {
        Self {
            last_real_server_time_ms: initial_server_time_ms,
            clock_offset_ms: None,
            last_raw_cmd_time_ms: None,
            last_effective_cmd_time_ms: None,
            accumulated_cmd_time_ms: 0,
            accumulated_real_time_ms: 0,
            antiwarp_budget_ms: MAX_ANTIWARP_BURST_MS,
            recent_cmd_times: VecDeque::with_capacity(
                (HARD_FLOOD_COMMANDS_PER_SECOND as usize).min(256),
            ),
        }
    }

    /// Calibrated client-to-server clock offset in milliseconds, if established.
    #[must_use]
    pub const fn clock_offset_ms(&self) -> Option<i64> {
        self.clock_offset_ms
    }

    /// Remaining antiwarp burst budget in milliseconds.
    #[must_use]
    pub const fn antiwarp_budget_ms(&self) -> i64 {
        self.antiwarp_budget_ms
    }

    /// Total accepted movement milliseconds accumulated for this client.
    #[must_use]
    pub const fn accumulated_cmd_time_ms(&self) -> i64 {
        self.accumulated_cmd_time_ms
    }

    /// Total real elapsed server milliseconds observed since first command calibration.
    #[must_use]
    pub const fn accumulated_real_time_ms(&self) -> i64 {
        self.accumulated_real_time_ms
    }

    /// Number of commands currently counted inside the 1-second sliding rate window.
    #[must_use]
    pub fn commands_in_window(&self) -> usize {
        self.recent_cmd_times.len()
    }

    /// Most recent monotonic effective command timestamp emitted to movement simulation.
    #[must_use]
    pub const fn last_effective_server_time(&self) -> Option<i32> {
        self.last_effective_cmd_time_ms
    }

    /// Validate a single incoming [`UserCmd`] at authoritative `server_time_ms`.
    ///
    /// Enforces:
    /// 1. Field sanity (non-negative timestamp, legal 16-bit angle range, 3-bit `double_tap`).
    /// 2. Sliding 1-second command-rate window (`RateLimited` past [`MAX_COMMANDS_PER_SECOND`],
    ///    `DropViolation` on sustained flood).
    /// 3. Speedhack drift detection comparing client command timestamps against real elapsed
    ///    server time (`SPEEDHACK_DRIFT_LIMIT_MS`).
    /// 4. ET-style antiwarp burst smoothing capping post-stall movement execution per server frame
    ///    and capping every individual command delta to [`MAX_SINGLE_CMD_MSEC`].
    pub fn validate_usercmd(&mut self, cmd: &UserCmd, server_time_ms: i32) -> CommandTimingVerdict {
        // 1. Validate wire field ranges so malformed/untrusted commands never panic or corrupt
        //    downstream movement math.
        if cmd.server_time < 0 {
            let reason = format!(
                "impossible negative usercmd server_time: {}",
                cmd.server_time
            );
            tracing::warn!(%reason, server_time_ms, "dropping client for timing violation");
            return CommandTimingVerdict::DropViolation(reason);
        }
        if cmd
            .angles
            .iter()
            .any(|&a| !(-MAX_ANGLE_MAGNITUDE..=MAX_ANGLE_MAGNITUDE).contains(&a))
        {
            let reason = format!("out-of-range usercmd angles: {:?}", cmd.angles);
            tracing::warn!(%reason, server_time_ms, "dropping client for invalid usercmd");
            return CommandTimingVerdict::DropViolation(reason);
        }
        if cmd.double_tap > MAX_DOUBLE_TAP {
            let reason = format!("out-of-range usercmd double_tap: {}", cmd.double_tap);
            tracing::warn!(%reason, server_time_ms, "dropping client for invalid usercmd");
            return CommandTimingVerdict::DropViolation(reason);
        }

        // 2. Maintain bounded 1-second sliding command-rate window.
        let now_i64 = i64::from(server_time_ms);
        while let Some(&front) = self.recent_cmd_times.front() {
            if now_i64 - i64::from(front) >= RATE_WINDOW_MS {
                self.recent_cmd_times.pop_front();
            } else {
                break;
            }
        }
        if self.recent_cmd_times.len() <= HARD_FLOOD_COMMANDS_PER_SECOND as usize {
            self.recent_cmd_times.push_back(server_time_ms);
        }

        let cmds_in_sec = self.recent_cmd_times.len() as u32;
        if cmds_in_sec > HARD_FLOOD_COMMANDS_PER_SECOND {
            let reason = format!(
                "command-rate flood: {cmds_in_sec} cmds/s exceeds hard limit \
                 {HARD_FLOOD_COMMANDS_PER_SECOND} (soft limit {MAX_COMMANDS_PER_SECOND})"
            );
            tracing::warn!(%reason, server_time_ms, "dropping client for command flood");
            return CommandTimingVerdict::DropViolation(reason);
        }
        if cmds_in_sec > MAX_COMMANDS_PER_SECOND {
            tracing::debug!(
                cmds_in_sec,
                limit = MAX_COMMANDS_PER_SECOND,
                server_time_ms,
                "soft rate-limiting client usercmd burst"
            );
            return CommandTimingVerdict::RateLimited;
        }

        // Advance real server clock monotonically and refill antiwarp burst budget.
        let real_delta_ms =
            (i64::from(server_time_ms) - i64::from(self.last_real_server_time_ms)).max(0);
        if server_time_ms > self.last_real_server_time_ms {
            self.last_real_server_time_ms = server_time_ms;
        }
        self.antiwarp_budget_ms =
            (self.antiwarp_budget_ms + real_delta_ms).min(MAX_ANTIWARP_BURST_MS);

        // 3. First-command clock calibration.
        let Some(clock_offset_ms) = self.clock_offset_ms else {
            let initial_skew = i64::from(cmd.server_time) - i64::from(server_time_ms);
            if initial_skew.abs() > MAX_INITIAL_CLOCK_SKEW_MS {
                let reason = format!(
                    "impossible initial usercmd timestamp {} (server_time={}, skew={} ms)",
                    cmd.server_time, server_time_ms, initial_skew
                );
                tracing::warn!(%reason, "dropping client for impossible timestamp");
                return CommandTimingVerdict::DropViolation(reason);
            }

            let initial_delta = real_delta_ms
                .min(self.antiwarp_budget_ms)
                .min(i64::from(MAX_SINGLE_CMD_MSEC));
            self.antiwarp_budget_ms = (self.antiwarp_budget_ms - initial_delta).max(0);
            self.clock_offset_ms = Some(initial_skew);
            self.last_raw_cmd_time_ms = Some(cmd.server_time);
            self.last_effective_cmd_time_ms = Some(cmd.server_time);
            self.accumulated_cmd_time_ms = initial_delta;
            self.accumulated_real_time_ms = real_delta_ms;

            return CommandTimingVerdict::Accept {
                effective_server_time: cmd.server_time,
                clamped_delta_ms: initial_delta as i32,
            };
        };

        self.accumulated_real_time_ms = self.accumulated_real_time_ms.saturating_add(real_delta_ms);

        // 4. Speedhack drift detection: compare claimed client command time against the
        //    calibrated real server clock timeline (`server_time_ms + clock_offset_ms`).
        let expected_cmd_time = i64::from(server_time_ms) + clock_offset_ms;
        let clock_lead_ms = i64::from(cmd.server_time) - expected_cmd_time;
        if clock_lead_ms > i64::from(SPEEDHACK_DRIFT_LIMIT_MS) {
            let reason = format!(
                "speedhack detected: command clock ahead by {clock_lead_ms} ms \
                 (limit {SPEEDHACK_DRIFT_LIMIT_MS} ms)"
            );
            tracing::warn!(%reason, server_time_ms, "dropping client for speedhack");
            return CommandTimingVerdict::DropViolation(reason);
        }

        // Check monotonicity against the previously accepted raw command timestamp.
        let prev_raw = self.last_raw_cmd_time_ms.unwrap_or(cmd.server_time);
        let raw_delta_ms = i64::from(cmd.server_time) - i64::from(prev_raw);
        if raw_delta_ms < -MAX_BACKWARD_CMD_MS {
            let reason = format!(
                "impossible backward usercmd timestamp jump: {} -> {} ({} ms)",
                prev_raw, cmd.server_time, raw_delta_ms
            );
            tracing::warn!(%reason, server_time_ms, "dropping client for timestamp rewind");
            return CommandTimingVerdict::DropViolation(reason);
        }
        if raw_delta_ms <= 0 {
            return CommandTimingVerdict::RateLimited;
        }

        // 5. ET-style antiwarp burst budget smoothing and single-command delta cap.
        let max_allowed = self.antiwarp_budget_ms.min(i64::from(MAX_SINGLE_CMD_MSEC));
        if max_allowed <= 0 {
            tracing::debug!(
                raw_delta_ms,
                server_time_ms,
                "antiwarp burst budget exhausted; throttling post-stall command"
            );
            return CommandTimingVerdict::RateLimited;
        }

        let clamped_delta = raw_delta_ms.min(max_allowed);
        self.antiwarp_budget_ms -= clamped_delta;
        self.last_raw_cmd_time_ms = Some(cmd.server_time);

        let prev_effective = self.last_effective_cmd_time_ms.unwrap_or(cmd.server_time);
        let effective_server_time = prev_effective.saturating_add(clamped_delta as i32);
        self.last_effective_cmd_time_ms = Some(effective_server_time);
        self.accumulated_cmd_time_ms = self.accumulated_cmd_time_ms.saturating_add(clamped_delta);

        CommandTimingVerdict::Accept {
            effective_server_time,
            clamped_delta_ms: clamped_delta as i32,
        }
    }

    /// Clamp a requested lag-compensation (antilag) rewind duration to
    /// `0..=MAX_ANTILAG_REWIND_MS`.
    #[must_use]
    pub fn clamp_antilag_rewind_ms(requested_rewind_ms: i32) -> i32 {
        clamp_antilag_rewind_ms(requested_rewind_ms)
    }

    /// Build the canonical ETGold Native [`PmoveConfig`] forcing `pmove_fixed = true` and
    /// `pmove_msec = 8` (125 Hz movement physics independent of client FPS).
    #[must_use]
    pub fn native_pmove_config() -> PmoveConfig {
        native_pmove_config()
    }
}

/// Clamp a requested lag-compensation (antilag) rewind duration to `0..=MAX_ANTILAG_REWIND_MS`.
#[must_use]
pub fn clamp_antilag_rewind_ms(requested_rewind_ms: i32) -> i32 {
    requested_rewind_ms.clamp(0, MAX_ANTILAG_REWIND_MS)
}

/// Build the canonical ETGold Native [`PmoveConfig`] forcing `pmove_fixed = true` and
/// `pmove_msec = 8` (125 Hz movement physics independent of client FPS).
#[must_use]
pub fn native_pmove_config() -> PmoveConfig {
    PmoveConfig {
        pmove_fixed: true,
        pmove_msec: NATIVE_PMOVE_MSEC,
        ..PmoveConfig::default()
    }
}

#[cfg(test)]
mod tests {
    use etgold_net::UserCmd;

    use super::{
        ClientTimingGuard, CommandTimingVerdict, MAX_ANTILAG_REWIND_MS, MAX_COMMANDS_PER_SECOND,
        MAX_SINGLE_CMD_MSEC, NATIVE_PMOVE_MSEC, NATIVE_SV_FPS,
    };

    fn cmd_at(server_time: i32) -> UserCmd {
        UserCmd {
            server_time,
            ..UserCmd::default()
        }
    }

    #[test]
    fn native_pmove_config_forces_125hz_fixed_physics() {
        let cfg = ClientTimingGuard::native_pmove_config();
        assert_eq!(NATIVE_SV_FPS, 20);
        assert!(cfg.pmove_fixed);
        assert_eq!(cfg.pmove_msec, NATIVE_PMOVE_MSEC);
        assert_eq!(cfg.pmove_msec, 8);
    }

    #[test]
    fn honest_125hz_client_is_accepted_smoothly() {
        let mut guard = ClientTimingGuard::new(1_000);
        let mut last_effective = 1_000;

        // Simulate 2 seconds of honest 125 Hz input (250 commands, 8 ms apart) delivered on 20 Hz
        // (50 ms) server frames.
        for i in 1..=250_i32 {
            let cmd_time = 1_000 + i * NATIVE_PMOVE_MSEC;
            // Quantize server receipt time to 50 ms (20 Hz) server frames.
            let frame_server_time = 1_000 + ((cmd_time - 1_000 + 49) / 50) * 50;
            let verdict = guard.validate_usercmd(&cmd_at(cmd_time), frame_server_time);
            match verdict {
                CommandTimingVerdict::Accept {
                    effective_server_time,
                    clamped_delta_ms,
                } => {
                    assert!(effective_server_time >= last_effective);
                    if i > 1 {
                        assert_eq!(clamped_delta_ms, NATIVE_PMOVE_MSEC);
                    }
                    last_effective = effective_server_time;
                }
                other => panic!("honest 125 Hz command {i} rejected: {other:?}"),
            }
        }
    }

    #[test]
    fn speedhack_running_2x_real_time_triggers_drop_violation() {
        let mut guard = ClientTimingGuard::new(1_000);
        let mut dropped_reason: Option<String> = None;

        // Client claims 16 ms per 8 ms of real server time (2x speedhack) at a normal 125 cmds/s.
        for i in 1..=100_i32 {
            let real_server_time = 1_000 + i * 8;
            let claimed_cmd_time = 1_000 + i * 16;
            if let CommandTimingVerdict::DropViolation(reason) =
                guard.validate_usercmd(&cmd_at(claimed_cmd_time), real_server_time)
            {
                dropped_reason = Some(reason);
                break;
            }
        }

        let reason = dropped_reason.expect("2x speedhack must trigger DropViolation");
        assert!(
            reason.contains("speedhack"),
            "unexpected drop reason: {reason}"
        );
    }

    #[test]
    fn post_stall_burst_is_smoothed_by_antiwarp() {
        let mut guard = ClientTimingGuard::new(1_000);

        // Normal warmup up to t = 1200 ms.
        for i in 1..=25_i32 {
            let t = 1_000 + i * 8;
            let v = guard.validate_usercmd(&cmd_at(t), t);
            assert!(matches!(v, CommandTimingVerdict::Accept { .. }));
        }

        // Client stalls for 600 ms (no commands until server_time = 1800), then dumps a burst of
        // 30 buffered commands (20 ms each = 600 ms total) in a single server frame.
        let mut total_accepted_delta = 0_i32;
        let mut throttled_count = 0_usize;
        for step in 1..=30_i32 {
            let cmd_time = 1_200 + step * 20;
            match guard.validate_usercmd(&cmd_at(cmd_time), 1_800) {
                CommandTimingVerdict::Accept {
                    clamped_delta_ms, ..
                } => {
                    assert!(clamped_delta_ms <= MAX_SINGLE_CMD_MSEC);
                    total_accepted_delta += clamped_delta_ms;
                }
                CommandTimingVerdict::RateLimited => {
                    throttled_count += 1;
                }
                CommandTimingVerdict::DropViolation(reason) => {
                    panic!("honest post-stall burst should be smoothed, not dropped: {reason}");
                }
            }
        }

        // Antiwarp must smooth the 600 ms stall burst to a bounded frame budget rather than
        // allowing an instant 600 ms warp.
        assert!(
            total_accepted_delta > 0 && total_accepted_delta <= 100,
            "total_accepted_delta was {total_accepted_delta}"
        );
        assert!(
            throttled_count > 0,
            "excess post-stall commands must be throttled"
        );
    }

    #[test]
    fn command_rate_flooding_triggers_drop_violation() {
        let mut guard = ClientTimingGuard::new(5_000);
        let mut saw_rate_limit = false;
        let mut dropped_reason: Option<String> = None;

        // Flood 3000 commands within a 300 ms span (10000 cmds/s >> MAX_COMMANDS_PER_SECOND).
        for i in 1..=3_000_i32 {
            let t = 5_000 + i / 10;
            match guard.validate_usercmd(&cmd_at(t), t) {
                CommandTimingVerdict::Accept { .. } => {}
                CommandTimingVerdict::RateLimited => {
                    saw_rate_limit = true;
                }
                CommandTimingVerdict::DropViolation(reason) => {
                    dropped_reason = Some(reason);
                    break;
                }
            }
        }

        assert!(
            saw_rate_limit,
            "flood should first hit soft RateLimited above {MAX_COMMANDS_PER_SECOND} cmds/s"
        );
        let reason = dropped_reason.expect("sustained command flood must trigger DropViolation");
        assert!(
            reason.contains("flood"),
            "unexpected flood drop reason: {reason}"
        );
    }

    #[test]
    fn high_fps_client_catching_up_after_a_stall_is_not_dropped() {
        // `com_maxfps 333` (3 ms cmds) for 2 s, then a 400 ms stall (map load / hitch) whose
        // cmds all arrive in one server frame, then normal play again.
        let mut guard = ClientTimingGuard::new(1_000);
        let mut t = 1_000;
        let deliver = |guard: &mut ClientTimingGuard, cmd_time: i32, recv: i32| {
            let verdict = guard.validate_usercmd(&cmd_at(cmd_time), recv);
            assert!(
                !matches!(verdict, CommandTimingVerdict::DropViolation(_)),
                "honest cmd at {cmd_time} (received {recv}) dropped: {verdict:?}"
            );
        };
        while t < 3_000 {
            t += 3;
            deliver(&mut guard, t, t - t % 50 + 50);
        }
        let recv = t + 400;
        while t < recv {
            t += 3;
            deliver(&mut guard, t, recv);
        }
        while t < 5_000 {
            t += 3;
            deliver(&mut guard, t, t - t % 50 + 50);
        }
    }

    #[test]
    fn antilag_rewind_is_strictly_capped() {
        assert_eq!(ClientTimingGuard::clamp_antilag_rewind_ms(-50), 0);
        assert_eq!(ClientTimingGuard::clamp_antilag_rewind_ms(0), 0);
        assert_eq!(ClientTimingGuard::clamp_antilag_rewind_ms(120), 120);
        assert_eq!(
            ClientTimingGuard::clamp_antilag_rewind_ms(MAX_ANTILAG_REWIND_MS),
            MAX_ANTILAG_REWIND_MS
        );
        assert_eq!(
            ClientTimingGuard::clamp_antilag_rewind_ms(1_000),
            MAX_ANTILAG_REWIND_MS
        );
        assert_eq!(
            ClientTimingGuard::clamp_antilag_rewind_ms(i32::MAX),
            MAX_ANTILAG_REWIND_MS
        );
    }

    #[test]
    fn invalid_usercmd_fields_trigger_drop_violation() {
        let mut guard = ClientTimingGuard::new(1_000);

        assert!(matches!(
            guard.validate_usercmd(&cmd_at(-1), 1_000),
            CommandTimingVerdict::DropViolation(_)
        ));

        let mut bad_angles = cmd_at(1_008);
        bad_angles.angles = [100_000, 0, 0];
        assert!(matches!(
            guard.validate_usercmd(&bad_angles, 1_008),
            CommandTimingVerdict::DropViolation(_)
        ));

        let mut bad_dt = cmd_at(1_016);
        bad_dt.double_tap = 9;
        assert!(matches!(
            guard.validate_usercmd(&bad_dt, 1_016),
            CommandTimingVerdict::DropViolation(_)
        ));
    }
}
