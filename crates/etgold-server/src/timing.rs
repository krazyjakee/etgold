//! Server-side command timing guard, forced 125 Hz `pmove_fixed` configuration, speedhack
//! detection, command-rate limiting, ET-style antiwarp burst smoothing, and lag-compensation
//! rewind clamping.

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

/// Maximum bounded low-pass adjustment rate (parts per million) applied to the calibrated client
/// clock offset. Tolerates legitimate ±200 ppm hardware crystal drift and initial packet jitter
/// over long matches while still catching sustained speedhacks (>500 ppm).
pub const MAX_CLOCK_DRIFT_PPM: i64 = 500;

/// Sliding window duration (milliseconds) for per-second command-rate limiting.
const RATE_WINDOW_MS: i64 = 1_000;

/// Nanoseconds per millisecond for fixed-point clock-offset filtering (`1 ppm = 1 ns/ms`).
const NS_PER_MS: i64 = 1_000_000;

/// First-order low-pass filter time constant (milliseconds) for client clock-offset tracking.
/// With `tau = 20 s`, a ±200 ppm crystal has only ~4 ms steady-state tracking lag.
const CLOCK_FILTER_TAU_MS: i64 = 20_000;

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

/// Real time (milliseconds since calibration) during which a late-joining / post-load client
/// that is still converging from behind `level_time_ms` re-anchors instead of being judged
/// against its stale pre-load timestamps (a 23 MB pack download plus map load can take well over
/// 10 s, more on slow links, before the client's command clock settles). The anchor only moves
/// forward while the client is still behind `level_time_ms`, so the most a client can ever be
/// forgiven is its own initial lag; antiwarp keeps movement bounded by real time throughout.
const LATE_JOIN_RESYNC_WINDOW_MS: i64 = 120_000;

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

/// Per-client command timing validator implementing clock-offset calibration, bounded low-pass
/// crystal-drift tracking, speedhack drift detection, sliding 1-second command-rate limiting,
/// ET-style antiwarp burst smoothing with lag re-convergence, and Classic-mode flood/field checks.
#[derive(Debug, Clone)]
pub struct ClientTimingGuard {
    /// Server timestamp when the guard was created or last advanced.
    last_real_server_time_ms: i32,
    /// High-precision fixed-point calibrated offset in nanoseconds (`1 ms = 1_000_000 ns`) so the
    /// bounded `±MAX_CLOCK_DRIFT_PPM` low-pass filter tracks sub-millisecond crystal drift cleanly.
    clock_offset_ns: Option<i64>,
    /// Set when a late-joiner's first pre-snapshot command arrives with `cmd.server_time` far
    /// behind a long-running map's `level_time_ms`; allows a single bounded re-anchor once the
    /// client receives its first snapshot and synchronizes to `level_time_ms`.
    awaiting_late_join_resync: bool,
    /// Last seen raw `cmd.server_time` reported by the client (passing validation + speedhack).
    last_raw_cmd_time_ms: Option<i32>,
    /// Last monotonic effective server time emitted to `pmove` after antiwarp smoothing.
    last_effective_cmd_time_ms: Option<i32>,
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
            clock_offset_ns: None,
            awaiting_late_join_resync: false,
            last_raw_cmd_time_ms: None,
            last_effective_cmd_time_ms: None,
            accumulated_real_time_ms: 0,
            antiwarp_budget_ms: MAX_ANTIWARP_BURST_MS,
            recent_cmd_times: VecDeque::with_capacity(
                (HARD_FLOOD_COMMANDS_PER_SECOND as usize).min(256),
            ),
        }
    }

    /// Re-anchor and clear clock calibration state against the server's current `level_time_ms`
    /// while preserving existing sliding-window rate history (pruned to `level_time_ms`).
    ///
    /// Call this on late-joiner activation or map changes so `last_real_server_time_ms` matches
    /// the active map clock instead of remaining stuck at `0`.
    pub fn calibrate(&mut self, level_time_ms: i32) {
        self.last_real_server_time_ms = level_time_ms;
        self.clock_offset_ns = None;
        self.awaiting_late_join_resync = false;
        self.last_raw_cmd_time_ms = None;
        self.last_effective_cmd_time_ms = None;
        self.accumulated_real_time_ms = 0;
        self.antiwarp_budget_ms = MAX_ANTIWARP_BURST_MS;
        self.prune_rate_window(level_time_ms);
    }

    /// Reset all timing, calibration, and rate-window state for a client entering `Active` state
    /// at the server's current `level_time_ms` (e.g. `Primed -> Active` or after `map_restart`).
    pub fn reset_for_active(&mut self, level_time_ms: i32) {
        self.recent_cmd_times.clear();
        self.calibrate(level_time_ms);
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

    /// Prune commands older than [`RATE_WINDOW_MS`] (or from after a backward/wrapped jump) using
    /// wraparound-safe 32-bit signed arithmetic.
    fn prune_rate_window(&mut self, server_time_ms: i32) {
        while let Some(&front) = self.recent_cmd_times.front() {
            let age = server_time_ms.wrapping_sub(front);
            if age < 0 || i64::from(age) >= RATE_WINDOW_MS {
                self.recent_cmd_times.pop_front();
            } else {
                break;
            }
        }
    }

    /// Enforce wire field sanity on an incoming [`UserCmd`], returning `Err(DropViolation)` if
    /// any field is out of range or carries an impossible negative timestamp.
    fn validate_usercmd_fields(
        &self,
        cmd: &UserCmd,
        server_time_ms: i32,
    ) -> Result<(), CommandTimingVerdict> {
        let wrap_boundary = i32::MAX - MAX_INITIAL_CLOCK_SKEW_MS as i32;
        let wrapped_clock_active = server_time_ms < 0
            || server_time_ms > wrap_boundary
            || self.last_real_server_time_ms < 0
            || self.last_real_server_time_ms > wrap_boundary
            || self
                .last_raw_cmd_time_ms
                .is_some_and(|t| t < 0 || t > wrap_boundary);
        if cmd.server_time < 0 && !wrapped_clock_active {
            let reason = format!(
                "impossible negative usercmd server_time: {}",
                cmd.server_time
            );
            tracing::warn!(%reason, server_time_ms, "dropping client for timing violation");
            return Err(CommandTimingVerdict::DropViolation(reason));
        }
        if cmd
            .angles
            .iter()
            .any(|&a| !(-MAX_ANGLE_MAGNITUDE..=MAX_ANGLE_MAGNITUDE).contains(&a))
        {
            let reason = format!("out-of-range usercmd angles: {:?}", cmd.angles);
            tracing::warn!(%reason, server_time_ms, "dropping client for invalid usercmd");
            return Err(CommandTimingVerdict::DropViolation(reason));
        }
        if cmd.double_tap > MAX_DOUBLE_TAP {
            let reason = format!("out-of-range usercmd double_tap: {}", cmd.double_tap);
            tracing::warn!(%reason, server_time_ms, "dropping client for invalid usercmd");
            return Err(CommandTimingVerdict::DropViolation(reason));
        }
        Ok(())
    }

    /// Record a command arrival in the wraparound-safe 1-second sliding window and enforce soft
    /// throttling / hard flood protection.
    fn check_rate_limit(&mut self, server_time_ms: i32) -> Result<(), CommandTimingVerdict> {
        self.prune_rate_window(server_time_ms);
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
            return Err(CommandTimingVerdict::DropViolation(reason));
        }
        if cmds_in_sec > MAX_COMMANDS_PER_SECOND {
            tracing::debug!(
                cmds_in_sec,
                limit = MAX_COMMANDS_PER_SECOND,
                server_time_ms,
                "soft rate-limiting client usercmd burst"
            );
            return Err(CommandTimingVerdict::RateLimited);
        }
        Ok(())
    }

    /// Advance the tracked real server clock monotonically using wraparound-safe `i32` arithmetic
    /// and return the non-negative elapsed milliseconds.
    fn advance_real_clock(&mut self, server_time_ms: i32) -> i64 {
        let signed_delta = server_time_ms.wrapping_sub(self.last_real_server_time_ms);
        let real_delta_ms = i64::from(signed_delta).max(0);
        if signed_delta > 0 {
            self.last_real_server_time_ms = server_time_ms;
        }
        real_delta_ms
    }

    /// Classic-mode validation path enforcing [`UserCmd`] wire field sanity and sliding 1-second
    /// command-flood protection without rewriting `cmd.server_time` or interfering with Classic
    /// `qagame` clock rules.
    pub fn validate_usercmd_classic(
        &mut self,
        cmd: &UserCmd,
        level_time_ms: i32,
    ) -> CommandTimingVerdict {
        if let Err(verdict) = self.validate_usercmd_fields(cmd, level_time_ms) {
            return verdict;
        }
        if let Err(verdict) = self.check_rate_limit(level_time_ms) {
            return verdict;
        }
        let _ = self.advance_real_clock(level_time_ms);
        self.last_raw_cmd_time_ms = Some(cmd.server_time);
        self.last_effective_cmd_time_ms = Some(cmd.server_time);

        CommandTimingVerdict::Accept {
            effective_server_time: cmd.server_time,
            clamped_delta_ms: 0,
        }
    }

    /// Validate a single incoming [`UserCmd`] at authoritative `server_time_ms` (Native mode).
    ///
    /// Enforces:
    /// 1. Field sanity (impossible negative timestamp, legal 16-bit angle range, 3-bit
    ///    `double_tap`).
    /// 2. Wraparound-safe sliding 1-second command-rate window (`RateLimited` past
    ///    [`MAX_COMMANDS_PER_SECOND`], `DropViolation` on sustained flood).
    /// 3. Late-joiner-safe calibration and bounded `±MAX_CLOCK_DRIFT_PPM` low-pass offset tracking
    ///    for speedhack drift detection (`SPEEDHACK_DRIFT_LIMIT_MS`).
    /// 4. ET-style antiwarp burst smoothing with smooth lag re-convergence and per-command delta
    ///    capping to [`MAX_SINGLE_CMD_MSEC`].
    pub fn validate_usercmd(&mut self, cmd: &UserCmd, server_time_ms: i32) -> CommandTimingVerdict {
        // 1. Validate wire field ranges so malformed/untrusted commands never panic or corrupt
        //    downstream movement math.
        if let Err(verdict) = self.validate_usercmd_fields(cmd, server_time_ms) {
            return verdict;
        }

        // 2. Maintain wraparound-safe bounded 1-second sliding command-rate window.
        if let Err(verdict) = self.check_rate_limit(server_time_ms) {
            return verdict;
        }

        // Advance real server clock monotonically and refill antiwarp burst budget (including a
        // bounded catch-up allowance when `effective_server_time` is lagging after a stall).
        let real_delta_ms = self.advance_real_clock(server_time_ms);
        let effective_lag_ms = match (self.last_raw_cmd_time_ms, self.last_effective_cmd_time_ms) {
            (Some(raw), Some(eff)) => i64::from(raw.wrapping_sub(eff)).max(0),
            _ => 0,
        };
        let catchup_refill_ms = if effective_lag_ms > 0 {
            (real_delta_ms / 2).min(effective_lag_ms)
        } else {
            0
        };
        self.antiwarp_budget_ms = (self.antiwarp_budget_ms + real_delta_ms + catchup_refill_ms)
            .min(MAX_ANTIWARP_BURST_MS);

        // 3. First-command clock calibration.
        let Some(clock_offset_ns) = self.clock_offset_ns else {
            let initial_skew = i64::from(cmd.server_time.wrapping_sub(server_time_ms));
            // Reject commands claiming timestamps far ahead of the server clock. Late-joiners
            // arriving on a map running >5 s with pre-snapshot `cmd.server_time` near 0 have a
            // large negative skew and must NOT be falsely kicked.
            if initial_skew > MAX_INITIAL_CLOCK_SKEW_MS {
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
            self.clock_offset_ns = Some(initial_skew.saturating_mul(NS_PER_MS));
            self.awaiting_late_join_resync =
                initial_skew < -i64::from(SPEEDHACK_DRIFT_LIMIT_MS / 2);
            self.last_raw_cmd_time_ms = Some(cmd.server_time);
            self.last_effective_cmd_time_ms = Some(cmd.server_time);
            self.accumulated_real_time_ms = real_delta_ms;

            return CommandTimingVerdict::Accept {
                effective_server_time: cmd.server_time,
                clamped_delta_ms: initial_delta as i32,
            };
        };

        self.accumulated_real_time_ms = self.accumulated_real_time_ms.saturating_add(real_delta_ms);

        let measured_offset_ms = i64::from(cmd.server_time.wrapping_sub(server_time_ms));
        let measured_offset_ns = measured_offset_ms.saturating_mul(NS_PER_MS);

        // Bounded re-anchor when a joining or post-load client whose initial commands arrived
        // behind `level_time_ms` receives its snapshots and aligns with `level_time_ms`. A client
        // that just finished a long download / map load often converges gradually (still a few
        // hundred ms to seconds behind for a while), so during the settling window the anchor
        // follows it forward while it is still *behind* the server clock; it never forgives a
        // client running ahead of `level_time_ms`, and antiwarp still caps movement to real time.
        let in_resync_window = self.accumulated_real_time_ms <= LATE_JOIN_RESYNC_WINDOW_MS;
        let still_behind = measured_offset_ms < 0;
        let within_limit = measured_offset_ms.abs() <= i64::from(SPEEDHACK_DRIFT_LIMIT_MS);
        let catching_up = in_resync_window && still_behind && measured_offset_ns > clock_offset_ns;
        if self.awaiting_late_join_resync && (catching_up || within_limit) {
            // Keep following the client until it reaches the server clock (or the window ends),
            // so a client that settles from -480 ms to 0 is not then judged 480 ms "ahead".
            if !(in_resync_window && still_behind) {
                self.awaiting_late_join_resync = false;
            }
            self.clock_offset_ns = Some(measured_offset_ns);
            let max_allowed = self.antiwarp_budget_ms.min(i64::from(MAX_SINGLE_CMD_MSEC));
            let clamped_delta = real_delta_ms.min(max_allowed).max(0);
            self.antiwarp_budget_ms = (self.antiwarp_budget_ms - clamped_delta).max(0);
            self.last_raw_cmd_time_ms = Some(cmd.server_time);
            self.last_effective_cmd_time_ms = Some(cmd.server_time);
            return CommandTimingVerdict::Accept {
                effective_server_time: cmd.server_time,
                clamped_delta_ms: clamped_delta as i32,
            };
        }

        // 4. Speedhack drift detection: compare claimed client command time against the
        //    calibrated real server clock timeline (`server_time_ms + clock_offset`).
        let clock_lead_ns = measured_offset_ns.saturating_sub(clock_offset_ns);
        if clock_lead_ns > i64::from(SPEEDHACK_DRIFT_LIMIT_MS).saturating_mul(NS_PER_MS) {
            let clock_lead_ms = clock_lead_ns / NS_PER_MS;
            let reason = format!(
                "speedhack detected: command clock ahead by {clock_lead_ms} ms \
                 (limit {SPEEDHACK_DRIFT_LIMIT_MS} ms)"
            );
            tracing::warn!(
                %reason,
                server_time_ms,
                cmd_server_time = cmd.server_time,
                measured_offset_ms,
                calibrated_offset_ms = clock_offset_ns / NS_PER_MS,
                awaiting_resync = self.awaiting_late_join_resync,
                real_ms_since_calibration = self.accumulated_real_time_ms,
                "dropping client for speedhack"
            );
            return CommandTimingVerdict::DropViolation(reason);
        }

        // Check monotonicity against the previously seen raw command timestamp.
        let prev_raw = self.last_raw_cmd_time_ms.unwrap_or(cmd.server_time);
        let raw_delta_ms = i64::from(cmd.server_time.wrapping_sub(prev_raw));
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

        // Apply bounded slow low-pass filter (clamped to `±MAX_CLOCK_DRIFT_PPM`) so legitimate
        // ±200 ppm hardware crystal drift and initial packet jitter never cause false kicks.
        if real_delta_ms > 0 {
            let error_ns = measured_offset_ns.saturating_sub(clock_offset_ns);
            let max_step_ns = real_delta_ms.saturating_mul(MAX_CLOCK_DRIFT_PPM);
            let raw_step_ns = (i128::from(error_ns) * i128::from(real_delta_ms))
                / i128::from(CLOCK_FILTER_TAU_MS);
            let clamped_step_ns =
                raw_step_ns.clamp(-i128::from(max_step_ns), i128::from(max_step_ns)) as i64;
            self.clock_offset_ns = Some(clock_offset_ns.saturating_add(clamped_step_ns));
        }

        // 5. ET-style antiwarp burst budget smoothing and smooth post-stall re-convergence.
        let max_allowed = self.antiwarp_budget_ms.min(i64::from(MAX_SINGLE_CMD_MSEC));
        if max_allowed <= 0 {
            // Advance raw command clock so subsequent frames measure the true lag between
            // `cmd.server_time` and `last_effective_cmd_time_ms` and smoothly re-converge.
            self.last_raw_cmd_time_ms = Some(cmd.server_time);
            tracing::debug!(
                raw_delta_ms,
                server_time_ms,
                "antiwarp burst budget exhausted; throttling post-stall command"
            );
            return CommandTimingVerdict::RateLimited;
        }

        let prev_effective = self.last_effective_cmd_time_ms.unwrap_or(cmd.server_time);
        let gap_ms = i64::from(cmd.server_time.wrapping_sub(prev_effective)).max(0);
        // A single command jumping across a >`MAX_SINGLE_CMD_MSEC` silence means the client froze
        // (hitch/alt-tab) rather than dumping a buffered burst: bound the accounted movement delta
        // to `max_allowed` while advancing `effective_server_time` to `cmd.server_time` so
        // `ps.command_time` stays synced instead of lagging hundreds of ms behind and tripping
        // client `Connection Interrupted` / `CMD_BACKUP` overflow during slow catch-up.
        let (clamped_delta, effective_server_time) =
            if raw_delta_ms > i64::from(MAX_SINGLE_CMD_MSEC) {
                let delta = raw_delta_ms.min(max_allowed);
                (delta, cmd.server_time)
            } else {
                let desired_delta = if gap_ms > raw_delta_ms {
                    let catchup = (raw_delta_ms / 2).max(1);
                    raw_delta_ms.saturating_add(catchup).min(gap_ms)
                } else {
                    gap_ms.min(raw_delta_ms)
                };
                let delta = desired_delta.min(max_allowed);
                (delta, prev_effective.wrapping_add(delta as i32))
            };
        self.antiwarp_budget_ms -= clamped_delta;
        self.last_raw_cmd_time_ms = Some(cmd.server_time);
        self.last_effective_cmd_time_ms = Some(effective_server_time);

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
mod tests;
