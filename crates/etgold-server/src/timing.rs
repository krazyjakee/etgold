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
    /// Calibrated `cmd.server_time - server_time_ms` rounded to whole milliseconds.
    clock_offset_ms: Option<i64>,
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
            clock_offset_ns: None,
            awaiting_late_join_resync: false,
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

    /// Re-anchor and clear clock calibration state against the server's current `level_time_ms`
    /// while preserving existing sliding-window rate history (pruned to `level_time_ms`).
    ///
    /// Call this on late-joiner activation or map changes so `last_real_server_time_ms` matches
    /// the active map clock instead of remaining stuck at `0`.
    pub fn calibrate(&mut self, level_time_ms: i32) {
        self.last_real_server_time_ms = level_time_ms;
        self.clock_offset_ms = None;
        self.clock_offset_ns = None;
        self.awaiting_late_join_resync = false;
        self.last_raw_cmd_time_ms = None;
        self.last_effective_cmd_time_ms = None;
        self.accumulated_cmd_time_ms = 0;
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

    /// Update fixed-point nanosecond offset and its rounded whole-millisecond mirror.
    fn set_clock_offset_ns(&mut self, offset_ns: i64) {
        self.clock_offset_ns = Some(offset_ns);
        let half = if offset_ns >= 0 {
            NS_PER_MS / 2
        } else {
            -(NS_PER_MS / 2)
        };
        self.clock_offset_ms = Some(offset_ns.saturating_add(half) / NS_PER_MS);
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
            self.set_clock_offset_ns(initial_skew.saturating_mul(NS_PER_MS));
            self.awaiting_late_join_resync =
                initial_skew < -i64::from(SPEEDHACK_DRIFT_LIMIT_MS / 2);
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
            self.set_clock_offset_ns(measured_offset_ns);
            let max_allowed = self.antiwarp_budget_ms.min(i64::from(MAX_SINGLE_CMD_MSEC));
            let clamped_delta = real_delta_ms.min(max_allowed).max(0);
            self.antiwarp_budget_ms = (self.antiwarp_budget_ms - clamped_delta).max(0);
            self.last_raw_cmd_time_ms = Some(cmd.server_time);
            self.last_effective_cmd_time_ms = Some(cmd.server_time);
            self.accumulated_cmd_time_ms =
                self.accumulated_cmd_time_ms.saturating_add(clamped_delta);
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
            self.set_clock_offset_ns(clock_offset_ns.saturating_add(clamped_step_ns));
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

    #[test]
    fn late_joiner_on_running_map_with_near_zero_cmd_is_not_kicked() {
        // Server has been running for 60 seconds (> MAX_INITIAL_CLOCK_SKEW_MS = 5 s).
        let mut guard = ClientTimingGuard::new(0);
        guard.reset_for_active(60_000);

        // Pre-snapshot usercmd arrives near 0 while level_time_ms is 60_000.
        let v1 = guard.validate_usercmd(&cmd_at(16), 60_000);
        assert!(
            matches!(v1, CommandTimingVerdict::Accept { .. }),
            "late-joiner near-zero pre-snapshot cmd must not be kicked: {v1:?}"
        );
        let v2 = guard.validate_usercmd(&cmd_at(24), 60_008);
        assert!(matches!(v2, CommandTimingVerdict::Accept { .. }));

        // Client receives its first snapshot and snaps usercmd.server_time to level_time_ms.
        let v3 = guard.validate_usercmd(&cmd_at(60_050), 60_050);
        assert!(
            matches!(
                v3,
                CommandTimingVerdict::Accept {
                    effective_server_time: 60_050,
                    ..
                }
            ),
            "late-joiner first-snapshot resync must succeed: {v3:?}"
        );

        // Subsequent normal 8 ms commands run cleanly without drift errors.
        for i in 1..=20_i32 {
            let t = 60_050 + i * 8;
            assert!(matches!(
                guard.validate_usercmd(&cmd_at(t), t),
                CommandTimingVerdict::Accept { .. }
            ));
        }

        // Far-future initial timestamp still triggers DropViolation.
        let mut future_guard = ClientTimingGuard::new(0);
        future_guard.calibrate(60_000);
        assert!(matches!(
            future_guard.validate_usercmd(&cmd_at(80_000), 60_000),
            CommandTimingVerdict::DropViolation(_)
        ));
    }

    #[test]
    fn post_load_client_converging_from_behind_is_not_kicked() {
        // Replays a real drop (2026-12-04): the client received the gamestate 25.6 s into the
        // map, then spent ~14 s downloading the pack and loading. Its primed usercmds carry the
        // frozen gamestate time, so the guard calibrates ~13.65 s behind at level time 39,250.
        let mut guard = ClientTimingGuard::new(0);
        guard.reset_for_active(39_250);
        assert!(matches!(
            guard.validate_usercmd(&cmd_at(25_600), 39_250),
            CommandTimingVerdict::Accept { .. }
        ));

        // 700 ms later its first active snapshot is still ~7 s stale: measured -6,950 ms, which
        // the old one-shot resync (needs |offset| <= 500) judged "6,700 ms ahead" and kicked.
        let v = guard.validate_usercmd(&cmd_at(33_000), 39_950);
        assert!(
            matches!(v, CommandTimingVerdict::Accept { .. }),
            "stale-but-converging post-load client kicked: {v:?}"
        );

        // The next snapshots reset its clock to ~600 ms behind, then it converges.
        let mut t_server = 40_000;
        let mut lag = 600;
        while lag > 40 {
            let v = guard.validate_usercmd(&cmd_at(t_server - lag), t_server);
            assert!(
                !matches!(v, CommandTimingVerdict::DropViolation(_)),
                "converging post-load client kicked at lag {lag}: {v:?}"
            );
            t_server += 16;
            lag -= 20;
        }
        for i in 1..=50_i32 {
            let t = t_server + i * 8;
            assert!(!matches!(
                guard.validate_usercmd(&cmd_at(t - 40), t),
                CommandTimingVerdict::DropViolation(_)
            ));
        }

        // A settled client that then runs far ahead of the server clock is still caught.
        let t = t_server + 1_000;
        assert!(matches!(
            guard.validate_usercmd(&cmd_at(t + 2_000), t),
            CommandTimingVerdict::DropViolation(_)
        ));
    }

    #[test]
    fn post_stall_antiwarp_reconverges_without_permanent_lag_offset() {
        let mut guard = ClientTimingGuard::new(1_000);
        for i in 1..=25_i32 {
            let t = 1_000 + i * 8;
            assert!(matches!(
                guard.validate_usercmd(&cmd_at(t), t),
                CommandTimingVerdict::Accept { .. }
            ));
        }

        // 600 ms stall followed by 30 buffered 20 ms commands in one frame -> exhausts budget.
        let mut saw_rate_limited = false;
        for step in 1..=30_i32 {
            if matches!(
                guard.validate_usercmd(&cmd_at(1_200 + step * 20), 1_800),
                CommandTimingVerdict::RateLimited
            ) {
                saw_rate_limited = true;
            }
        }
        assert!(saw_rate_limited);
        let lagged = guard.last_effective_server_time().unwrap_or(0);
        assert!(
            lagged < 1_800,
            "antiwarp should lag immediately after stall"
        );

        // Resume normal 20 Hz (50 ms) commands; effective_server_time must smoothly re-converge
        // to level_time_ms without locking in a permanent 500 ms lag offset.
        let mut last_eff = lagged;
        for frame in 1..=40_i32 {
            let t = 1_800 + frame * 50;
            match guard.validate_usercmd(&cmd_at(t), t) {
                CommandTimingVerdict::Accept {
                    effective_server_time,
                    clamped_delta_ms,
                } => {
                    assert!(clamped_delta_ms <= MAX_SINGLE_CMD_MSEC);
                    assert!(effective_server_time > last_eff);
                    last_eff = effective_server_time;
                }
                other => panic!("post-stall recovery frame {frame} failed: {other:?}"),
            }
        }
        assert_eq!(
            last_eff,
            1_800 + 40 * 50,
            "effective_server_time must fully re-converge to server time"
        );
    }

    #[test]
    fn single_post_hitch_command_stays_synced_to_client_clock_while_clamping_delta() {
        let mut guard = ClientTimingGuard::new(1_000);
        for i in 1..=25_i32 {
            let t = 1_000 + i * 8;
            assert!(matches!(
                guard.validate_usercmd(&cmd_at(t), t),
                CommandTimingVerdict::Accept { .. }
            ));
        }

        // Client freezes for 900 ms and resumes with one up-to-date command at t = 2100.
        match guard.validate_usercmd(&cmd_at(2_100), 2_100) {
            CommandTimingVerdict::Accept {
                effective_server_time,
                clamped_delta_ms,
            } => {
                assert_eq!(effective_server_time, 2_100);
                assert!(
                    clamped_delta_ms > 0 && clamped_delta_ms <= 100,
                    "clamped_delta_ms was {clamped_delta_ms}"
                );
            }
            other => panic!("single post-hitch command should be accepted: {other:?}"),
        }
    }

    #[test]
    fn crystal_drift_200ppm_over_45_min_tolerated_while_speedhack_caught() {
        // 45 minutes = 2,700,000 ms; +200 ppm crystal drift accumulates +540 ms (> 500 ms static
        // limit), which must NOT kick thanks to the bounded ±500 ppm low-pass filter.
        let mut honest = ClientTimingGuard::new(1_000);
        let total_frames = 45 * 60 * 20; // 54,000 frames at 20 Hz (50 ms/frame).
        for frame in 1..=total_frames {
            let real_t = 1_000 + frame * 50;
            // +200 ppm => +1 ms every 5,000 ms (100 frames).
            let drift_ms = (frame * 50) / 5_000;
            let cmd_t = real_t + drift_ms;
            let verdict = honest.validate_usercmd(&cmd_at(cmd_t), real_t);
            assert!(
                !matches!(verdict, CommandTimingVerdict::DropViolation(_)),
                "legitimate +200 ppm crystal drift kicked at frame {frame}: {verdict:?}"
            );
        }

        // Sustained +2000 ppm (+0.2%, well above ±500 ppm filter clamp) speedhack MUST still drop.
        let mut cheater = ClientTimingGuard::new(1_000);
        let mut kicked = false;
        for frame in 1..=12_000_i32 {
            let real_t = 1_000 + frame * 50;
            // +2000 ppm => +1 ms every 500 ms (10 frames).
            let cheat_ms = (frame * 50) / 500;
            let cmd_t = real_t + cheat_ms;
            if let CommandTimingVerdict::DropViolation(reason) =
                cheater.validate_usercmd(&cmd_at(cmd_t), real_t)
            {
                assert!(reason.contains("speedhack"), "unexpected reason: {reason}");
                kicked = true;
                break;
            }
        }
        assert!(kicked, "sustained >500 ppm speedhack must be caught");
    }

    #[test]
    fn i32_wraparound_in_rate_window_and_deltas_stays_safe() {
        let start = i32::MAX - 500;
        let mut guard = ClientTimingGuard::new(start);

        // Advance 200 frames of 10 ms crossing i32::MAX -> i32::MIN smoothly.
        for step in 1..=200_i32 {
            let t = start.wrapping_add(step * 10);
            let verdict = guard.validate_usercmd(&cmd_at(t), t);
            assert!(
                matches!(verdict, CommandTimingVerdict::Accept { .. }),
                "wraparound step {step} (t={t}) rejected: {verdict:?}"
            );
        }
        // Sliding 1-second window must have pruned entries across the wrap boundary.
        assert!(
            guard.commands_in_window() <= 105,
            "stale pre-wrap entries were not pruned: {}",
            guard.commands_in_window()
        );
    }

    #[test]
    fn classic_mode_enforces_fields_and_flood_without_rewriting_clock() {
        let mut guard = ClientTimingGuard::new(50_000);

        // Valid command with Classic-controlled timestamp far from level_time is accepted verbatim.
        let verdict = guard.validate_usercmd_classic(&cmd_at(123), 50_000);
        assert_eq!(
            verdict,
            CommandTimingVerdict::Accept {
                effective_server_time: 123,
                clamped_delta_ms: 0,
            }
        );

        // Out-of-range wire fields are rejected in Classic mode.
        let mut bad_angles = cmd_at(130);
        bad_angles.angles = [0, 99_999, 0];
        assert!(matches!(
            guard.validate_usercmd_classic(&bad_angles, 50_010),
            CommandTimingVerdict::DropViolation(_)
        ));
        let mut bad_dt = cmd_at(140);
        bad_dt.double_tap = 8;
        assert!(matches!(
            guard.validate_usercmd_classic(&bad_dt, 50_020),
            CommandTimingVerdict::DropViolation(_)
        ));

        // Command flood in Classic mode hits RateLimited then DropViolation.
        let mut saw_rate_limit = false;
        let mut saw_drop = false;
        for i in 0..2_000_i32 {
            let t = 60_000 + i / 20;
            match guard.validate_usercmd_classic(&cmd_at(t), t) {
                CommandTimingVerdict::Accept { .. } => {}
                CommandTimingVerdict::RateLimited => saw_rate_limit = true,
                CommandTimingVerdict::DropViolation(reason) => {
                    assert!(reason.contains("flood"));
                    saw_drop = true;
                    break;
                }
            }
        }
        assert!(saw_rate_limit && saw_drop);
    }
}
