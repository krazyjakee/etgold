//! Client view of server time (issue #50): `CL_AdjustTimeDelta`, `CL_FirstSnapshot`,
//! `CL_SetCGameTime` and `CL_FindIncrementThreshold` from ET:Legacy `client/cl_cgame.c`, plus the
//! usercmd clock-drift flag bits from `client/cl_input.c`.
//!
//! All times are integer milliseconds on the caller's monotonic clock (`cls.realtime`).

use crate::protocol::UserCmd;

/// Delta jumps larger than this reset the clock (`RESET_TIME`).
pub const RESET_TIME: i32 = 500;
/// Delta jumps larger than this halve the difference (`HALVE_TIME`).
pub const HALVE_TIME: i32 = 100;
/// `cl_timeNudge` is clamped to `-CL_TIMENUDGE_LIMIT..=CL_TIMENUDGE_LIMIT`.
pub const CL_TIMENUDGE_LIMIT: i32 = 30;
/// Default `cl_extrapolationMargin`.
pub const DEFAULT_EXTRAPOLATION_MARGIN: i32 = 1;

/// `usercmd_t.flags` bit owned by the cgame (`MASK_CGAMEFLAGS_SHOWGAMEVIEW`).
pub const MASK_CGAMEFLAGS_SHOWGAMEVIEW: u8 = 0x1;
/// Set on the next usercmd after `serverTimeDelta` was incremented (`+1 ms`).
pub const MASK_CGAMEFLAGS_SERVERTIMEDELTA_FORWARD: u8 = 0x2;
/// Set on the next usercmd after `serverTimeDelta` was decremented (`-2 ms`).
pub const MASK_CGAMEFLAGS_SERVERTIMEDELTA_BACKWARD: u8 = 0x4;
/// Both drift bits (`MASK_CGAMEFLAGS_SERVERTIMEDELTA`).
pub const MASK_CGAMEFLAGS_SERVERTIMEDELTA: u8 = 0x6;

/// `SNAPFLAG_RATE_DELAYED`.
pub const SNAPFLAG_RATE_DELAYED: u8 = 1;
/// `SNAPFLAG_NOT_ACTIVE`: snapshot used during connection and for zombies.
pub const SNAPFLAG_NOT_ACTIVE: u8 = 2;
/// `SNAPFLAG_SERVERCOUNT`: toggled every `map_restart`.
pub const SNAPFLAG_SERVERCOUNT: u8 = 4;

/// Which `CL_AdjustTimeDelta` branch ran for a new snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeDeltaAdjustment {
    /// `deltaDelta > RESET_TIME`: snapped to the snapshot time.
    Reset,
    /// `deltaDelta > HALVE_TIME`: moved halfway.
    Halve,
    /// A frame since the last snapshot was extrapolated: `-2 ms`, backward flag set.
    Backward,
    /// Enough spare time: `+1 ms`, forward flag set.
    Forward,
    /// Within tolerance, no change.
    None,
    /// `timescale` is neither 0 nor 1, so slow drift is disabled.
    Disabled,
}

impl TimeDeltaAdjustment {
    fn debug_label(self) -> &'static str {
        match self {
            Self::Reset => "^1(reset",
            Self::Halve => "^1(halve",
            Self::Backward => "^6(-2 ms",
            Self::Forward => "^5(+1 ms",
            Self::None => "^o(none",
            Self::Disabled => "^9(disabled",
        }
    }
}

/// Tunables mirrored from cvars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerClockConfig {
    /// `cl_timeNudge` (clamped to ±30 when applied).
    pub time_nudge: i32,
    /// `cl_extrapolationMargin`.
    pub extrapolation_margin: i32,
    /// `cl_showTimeDelta` bit field (1: adjustments, 2: every frame, 4: newline-terminated).
    pub show_time_delta: i32,
}

impl Default for ServerClockConfig {
    fn default() -> Self {
        Self {
            time_nudge: 0,
            extrapolation_margin: DEFAULT_EXTRAPOLATION_MARGIN,
            show_time_delta: 0,
        }
    }
}

/// Result of one [`ServerClock::set_cgame_time`] frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClockFrame {
    /// `cl.serverTime` to hand to the cgame and stamp on usercmds.
    pub server_time: i32,
    /// Spare time before the latest snapshot (`snapLerp.serverTime - (realtime + delta)`).
    pub spare_time: i32,
    /// `spare_time <= cl_extrapolationMargin` (frame is extrapolating past the latest snapshot).
    pub extrapolating: bool,
    /// Adjustment applied this frame, if a new snapshot was consumed.
    pub adjustment: Option<TimeDeltaAdjustment>,
    /// `true` on the frame that ran `CL_FirstSnapshot`.
    pub first_snapshot: bool,
    /// `cl_showTimeDelta` console output for this frame (color-coded like the C client).
    pub debug: Option<String>,
}

/// Errors that drop the connection (`Com_Error(ERR_DROP, ...)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockError {
    /// `cl.snap.serverTime < cl.oldFrameServerTime`.
    SnapshotTimeWentBackwards {
        /// Latest snapshot time.
        snap: i32,
        /// Previous frame's snapshot time.
        previous: i32,
    },
}

impl std::fmt::Display for ClockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SnapshotTimeWentBackwards { snap, previous } => write!(
                f,
                "cl.snap.serverTime < cl.oldFrameServerTime ({snap} < {previous})"
            ),
        }
    }
}

impl std::error::Error for ClockError {}

/// Client view of server time (`cl.serverTimeDelta`, `cl.oldServerTime`, extrapolation state).
#[derive(Debug, Clone)]
pub struct ServerClock {
    /// Cvar-backed tunables.
    pub config: ServerClockConfig,
    active: bool,
    server_time_delta: i32,
    baseline_delta: i32,
    server_time: i32,
    old_server_time: i32,
    old_frame_server_time: i32,
    extrapolated_snapshot: bool,
    new_snapshots: bool,
    has_snapshot: bool,
    snap_server_time: i32,
    snap_flags: u8,
    prev_snap_server_time: i32,
    threshold: i32,
    sv_frame_time: i32,
    cl_frame_time: i32,
    cgame_flags: u8,
}

impl Default for ServerClock {
    fn default() -> Self {
        Self::new(ServerClockConfig::default())
    }
}

impl ServerClock {
    /// New inactive clock.
    #[must_use]
    pub fn new(config: ServerClockConfig) -> Self {
        Self {
            config,
            active: false,
            server_time_delta: 0,
            baseline_delta: 0,
            server_time: 0,
            old_server_time: 0,
            old_frame_server_time: 0,
            extrapolated_snapshot: false,
            new_snapshots: false,
            has_snapshot: false,
            snap_server_time: 0,
            snap_flags: 0,
            prev_snap_server_time: 0,
            threshold: -1,
            sv_frame_time: 0,
            cl_frame_time: 0,
            cgame_flags: 0,
        }
    }

    /// Forget all timing state (`CL_ClearState` on a new gamestate / disconnect). Keeps config.
    pub fn reset(&mut self) {
        *self = Self::new(self.config);
    }

    /// `true` once the first active snapshot has been consumed (`CA_ACTIVE`).
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// `cl.serverTimeDelta`.
    #[must_use]
    pub fn server_time_delta(&self) -> i32 {
        self.server_time_delta
    }

    /// `cl.serverTimeDelta - cl.baselineDelta` (`cl_showTimeDelta` drift column).
    #[must_use]
    pub fn drift(&self) -> i32 {
        self.server_time_delta.saturating_sub(self.baseline_delta)
    }

    /// Latest `cl.serverTime`.
    #[must_use]
    pub fn server_time(&self) -> i32 {
        self.server_time
    }

    /// Server time of the latest snapshot.
    #[must_use]
    pub fn snapshot_server_time(&self) -> i32 {
        self.snap_server_time
    }

    /// Current increment threshold (`CL_FindIncrementThreshold`), `-1` before first use.
    #[must_use]
    pub fn increment_threshold(&self) -> i32 {
        self.threshold
    }

    /// Record a new valid snapshot (`cl.newSnapshots = qtrue` in `CL_ParseSnapshot`).
    pub fn on_snapshot(&mut self, server_time: i32, snap_flags: u8) {
        if self.has_snapshot {
            self.prev_snap_server_time = self.snap_server_time;
        } else {
            self.prev_snap_server_time = server_time;
        }
        self.snap_server_time = server_time;
        self.snap_flags = snap_flags;
        self.has_snapshot = true;
        self.new_snapshots = true;
    }

    /// Per-frame time update (`CL_SetCGameTime`, non-demo path).
    ///
    /// `realtime` is `cls.realtime`, `frame_msec` is `cls.frametime`, `timescale` is
    /// `com_timescale`. Returns `Ok(None)` until the first active snapshot has arrived.
    pub fn set_cgame_time(
        &mut self,
        realtime: i32,
        frame_msec: i32,
        timescale: f32,
    ) -> Result<Option<ClockFrame>, ClockError> {
        let mut first_snapshot = false;
        if !self.active {
            if !self.has_snapshot {
                return Ok(None);
            }
            if self.new_snapshots {
                self.new_snapshots = false;
                first_snapshot = self.first_snapshot(realtime);
            }
            if !self.active {
                return Ok(None);
            }
        }

        if self.snap_server_time < self.old_frame_server_time {
            return Err(ClockError::SnapshotTimeWentBackwards {
                snap: self.snap_server_time,
                previous: self.old_frame_server_time,
            });
        }
        self.old_frame_server_time = self.snap_server_time;

        let tn = self
            .config
            .time_nudge
            .clamp(-CL_TIMENUDGE_LIMIT, CL_TIMENUDGE_LIMIT);
        self.server_time =
            saturate_i32(i64::from(realtime) + i64::from(self.server_time_delta) - i64::from(tn));
        // Time never flows backwards, even if serverTimeDelta or cl_timeNudge changed.
        if self.server_time < self.old_server_time {
            self.server_time = self.old_server_time;
        }
        self.old_server_time = self.server_time;

        let margin = self.config.extrapolation_margin;
        let spare_time = saturate_i32(
            i64::from(self.snap_server_time)
                - (i64::from(realtime) + i64::from(self.server_time_delta)),
        );
        let extrapolating = spare_time <= margin;
        if extrapolating {
            self.extrapolated_snapshot = true;
        }

        let show = self.config.show_time_delta;
        let mut debug = String::new();
        if show != 0 && (show & 2 != 0 || self.new_snapshots) {
            let color = if spare_time > margin {
                '7'
            } else if spare_time == margin {
                '2'
            } else if spare_time >= 0 {
                '3'
            } else {
                '1'
            };
            debug.push_str(&format!("^{color}{spare_time:+03} "));
        }

        let mut adjustment = None;
        if self.new_snapshots {
            let (adj, delta_delta) = self.adjust_time_delta(realtime, frame_msec, timescale);
            adjustment = Some(adj);
            if show != 0 {
                let terminator = if show & 4 != 0 { '\n' } else { ' ' };
                debug.push_str(&format!(
                    "{} | {} {} {}){terminator}",
                    adj.debug_label(),
                    self.server_time_delta,
                    delta_delta,
                    self.drift()
                ));
            }
        }

        Ok(Some(ClockFrame {
            server_time: self.server_time,
            spare_time,
            extrapolating,
            adjustment,
            first_snapshot,
            debug: (!debug.is_empty()).then_some(debug),
        }))
    }

    /// `CL_FirstSnapshot`: returns `true` if the clock became active.
    fn first_snapshot(&mut self, realtime: i32) -> bool {
        if self.snap_flags & SNAPFLAG_NOT_ACTIVE != 0 {
            return false;
        }
        self.active = true;
        self.server_time_delta =
            saturate_i32(i64::from(self.snap_server_time) - i64::from(realtime));
        self.baseline_delta = self.server_time_delta;
        self.old_server_time = self.snap_server_time;
        true
    }

    /// `CL_AdjustTimeDelta`; returns the branch taken and `deltaDelta`.
    fn adjust_time_delta(
        &mut self,
        realtime: i32,
        frame_msec: i32,
        timescale: f32,
    ) -> (TimeDeltaAdjustment, i32) {
        self.new_snapshots = false;

        // Server times are untrusted wire values: widen to i64 so crafted extremes
        // (`i32::MIN` / `i32::MAX`) can neither panic nor wrap.
        let new_delta = saturate_i32(i64::from(self.snap_server_time) - i64::from(realtime));
        let delta_delta =
            saturate_i32((i64::from(new_delta) - i64::from(self.server_time_delta)).abs());

        let adj = if delta_delta > RESET_TIME {
            self.server_time_delta = new_delta;
            self.baseline_delta = new_delta;
            self.old_server_time = self.snap_server_time;
            self.server_time = self.snap_server_time;
            TimeDeltaAdjustment::Reset
        } else if delta_delta > HALVE_TIME {
            self.server_time_delta =
                saturate_i32((i64::from(self.server_time_delta) + i64::from(new_delta)) >> 1);
            TimeDeltaAdjustment::Halve
        } else if timescale == 0.0 || timescale == 1.0 {
            if self.extrapolated_snapshot {
                self.extrapolated_snapshot = false;
                self.server_time_delta = self.server_time_delta.saturating_sub(2);
                self.cgame_flags |= MASK_CGAMEFLAGS_SERVERTIMEDELTA_BACKWARD;
                TimeDeltaAdjustment::Backward
            } else {
                let sv_old_frame_time = self.sv_frame_time;
                self.sv_frame_time = saturate_i32(
                    i64::from(self.snap_server_time) - i64::from(self.prev_snap_server_time),
                );
                if self.threshold == -1
                    || self.sv_frame_time != sv_old_frame_time
                    || self.cl_frame_time != frame_msec
                {
                    self.threshold = self.find_increment_threshold(frame_msec);
                }
                let spare_time = saturate_i32(
                    i64::from(self.snap_server_time)
                        - (i64::from(realtime) + i64::from(self.server_time_delta))
                        - i64::from(self.config.extrapolation_margin),
                );
                if spare_time > self.threshold {
                    self.server_time_delta = self.server_time_delta.saturating_add(1);
                    self.cgame_flags |= MASK_CGAMEFLAGS_SERVERTIMEDELTA_FORWARD;
                    TimeDeltaAdjustment::Forward
                } else {
                    TimeDeltaAdjustment::None
                }
            }
        } else {
            TimeDeltaAdjustment::Disabled
        };
        (adj, delta_delta)
    }

    /// `CL_FindIncrementThreshold`: worst client over-run across one LCM period of client and
    /// server frame times, so `+1` steps never eat into `cl_extrapolationMargin`.
    ///
    /// The C loop takes `min((k * cl / sv) * sv - k * cl) = -max((k * cl) % sv)` over one LCM
    /// period; the multiples of `cl` modulo `sv` cover every multiple of `gcd(cl, sv)` below
    /// `sv`, so the result is the closed form `sv - gcd(cl, sv)`. Computing it in O(1) keeps a
    /// hostile `sv_frame_time` (two snapshots ~1e9 ms apart) from hanging the main thread.
    fn find_increment_threshold(&mut self, frame_msec: i32) -> i32 {
        self.cl_frame_time = frame_msec;
        let cl = self.cl_frame_time;
        let sv = self.sv_frame_time;
        if cl <= 0 || sv <= 0 {
            return 0;
        }
        sv - gcd(cl, sv)
    }

    /// Replace the cgame-owned flag bits (`CL_SetUserCmdValue` `flags`/`mask`).
    pub fn set_cgame_flags(&mut self, flags: u8, mask: u8) {
        self.cgame_flags = (self.cgame_flags & !mask) | (flags & mask);
    }

    /// Pending `usercmd_t.flags` value (`cl.cgameFlags`).
    #[must_use]
    pub fn cgame_flags(&self) -> u8 {
        self.cgame_flags
    }

    /// `CL_FinishMove` + `CL_CreateCmd` flag handling: stamp `cmd.server_time` and `cmd.flags`,
    /// then clear the drift bits so each adjustment is reported exactly once.
    pub fn finish_usercmd(&mut self, cmd: &mut UserCmd) {
        cmd.server_time = self.server_time;
        self.apply_usercmd_flags(cmd);
    }

    /// Like [`Self::finish_usercmd`] but leaves `server_time` untouched. The caller's
    /// [`MASK_CGAMEFLAGS_SHOWGAMEVIEW`] bit is preserved.
    pub fn apply_usercmd_flags(&mut self, cmd: &mut UserCmd) {
        cmd.flags = (cmd.flags & !MASK_CGAMEFLAGS_SERVERTIMEDELTA) | self.cgame_flags;
        self.cgame_flags &= !MASK_CGAMEFLAGS_SERVERTIMEDELTA;
    }
}

/// Clamp a widened intermediate back into `i32` range.
fn saturate_i32(v: i64) -> i32 {
    v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

fn gcd(mut a: i32, mut b: i32) -> i32 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a.abs().max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Golden output of a verbatim C port of ET:Legacy `CL_SetCGameTime` / `CL_AdjustTimeDelta` /
    /// `CL_FindIncrementThreshold` (cl_cgame.c @ 9a1318e) driven by the same synthetic arrivals:
    /// `(realtime, branch, serverTimeDelta, serverTime, usercmd flags)` for every frame that
    /// consumed a snapshot.
    const C_GOLDEN: [(i32, &str, i32, i32, u8); 80] = [
        (10000, "first", -5000, 5000, 0),
        (10056, "-2", -5002, 5056, 4),
        (10104, "-2", -5004, 5102, 4),
        (10152, "reset", -4352, 5800, 0),
        (10200, "-2", -4354, 5848, 4),
        (10256, "halve", -4255, 5902, 0),
        (10304, "halve", -4205, 6049, 0),
        (10352, "-2", -4207, 6147, 4),
        (10504, "-2", -4209, 6297, 4),
        (10520, "-2", -4211, 6311, 4),
        (10552, "-2", -4213, 6341, 4),
        (10600, "-2", -4215, 6387, 4),
        (10656, "-2", -4217, 6441, 4),
        (10704, "-2", -4219, 6487, 4),
        (10752, "-2", -4221, 6533, 4),
        (10800, "-2", -4223, 6579, 4),
        (10856, "-2", -4225, 6633, 4),
        (10904, "-2", -4227, 6679, 4),
        (10952, "-2", -4229, 6725, 4),
        (11000, "-2", -4231, 6771, 4),
        (11056, "-2", -4233, 6825, 4),
        (11104, "-2", -4235, 6871, 4),
        (11152, "-2", -4237, 6917, 4),
        (11200, "-2", -4239, 6963, 4),
        (11256, "-2", -4241, 7017, 4),
        (11304, "-2", -4243, 7063, 4),
        (11352, "-2", -4245, 7109, 4),
        (11400, "none", -4245, 7155, 0),
        (11456, "-2", -4247, 7211, 4),
        (11504, "-2", -4249, 7257, 4),
        (11552, "none", -4249, 7303, 0),
        (11600, "none", -4249, 7351, 0),
        (11656, "-2", -4251, 7407, 4),
        (11704, "none", -4251, 7453, 0),
        (11752, "none", -4251, 7501, 0),
        (11800, "+1", -4250, 7549, 2),
        (11856, "none", -4250, 7606, 0),
        (11904, "none", -4250, 7654, 0),
        (11952, "none", -4250, 7702, 0),
        (12000, "+1", -4249, 7750, 2),
        (12056, "-2", -4251, 7807, 4),
        (12104, "none", -4251, 7853, 0),
        (12152, "none", -4251, 7901, 0),
        (12200, "+1", -4250, 7949, 2),
        (12256, "none", -4250, 8006, 0),
        (12304, "none", -4250, 8054, 0),
        (12352, "none", -4250, 8102, 0),
        (12400, "+1", -4249, 8150, 2),
        (12456, "-2", -4251, 8207, 4),
        (12504, "none", -4251, 8253, 0),
        (12552, "none", -4251, 8301, 0),
        (12600, "+1", -4250, 8349, 2),
        (12656, "none", -4250, 8406, 0),
        (12704, "none", -4250, 8454, 0),
        (12752, "none", -4250, 8502, 0),
        (12800, "+1", -4249, 8550, 2),
        (12856, "-2", -4251, 8607, 4),
        (12904, "none", -4251, 8653, 0),
        (12952, "none", -4251, 8701, 0),
        (13000, "+1", -4250, 8749, 2),
        (13056, "none", -4250, 8806, 0),
        (13104, "none", -4250, 8854, 0),
        (13152, "none", -4250, 8902, 0),
        (13200, "+1", -4249, 8950, 2),
        (13256, "-2", -4251, 9007, 4),
        (13304, "none", -4251, 9053, 0),
        (13352, "none", -4251, 9101, 0),
        (13400, "+1", -4250, 9149, 2),
        (13456, "none", -4250, 9206, 0),
        (13504, "none", -4250, 9254, 0),
        (13552, "none", -4250, 9302, 0),
        (13600, "+1", -4249, 9350, 2),
        (13656, "-2", -4251, 9407, 4),
        (13704, "none", -4251, 9453, 0),
        (13752, "none", -4251, 9501, 0),
        (13800, "+1", -4250, 9549, 2),
        (13856, "none", -4250, 9606, 0),
        (13904, "none", -4250, 9654, 0),
        (13952, "none", -4250, 9702, 0),
        (14000, "+1", -4249, 9750, 2),
    ];

    /// `(arrival realtime, snapshot serverTime)`; continued every 50 ms (sv_fps 20) to 80 entries.
    fn arrivals() -> Vec<(i32, i32)> {
        let mut v = vec![
            (10000, 5000),
            (10050, 5050),
            (10100, 5100),
            (10150, 5800), // server clock jumps +700 -> reset
            (10200, 5850),
            (10250, 6100), // +200 -> halve
            (10300, 6150),
            (10350, 6200),
            (10500, 6250), // late burst -> extrapolation -> -2
            (10520, 6300),
            (10550, 6350),
            (10600, 6400),
            (10650, 6450),
            (10700, 6500),
            (10750, 6550),
            (10800, 6600),
            (10850, 6650),
            (10900, 6700),
            (10950, 6750),
            (11000, 6800),
        ];
        while v.len() < 80 {
            let (rt, st) = *v.last().unwrap();
            v.push((rt + 50, st + 50));
        }
        v
    }

    fn label(adj: Option<TimeDeltaAdjustment>, first: bool) -> Option<&'static str> {
        if first {
            return Some("first");
        }
        adj.map(|a| match a {
            TimeDeltaAdjustment::Reset => "reset",
            TimeDeltaAdjustment::Halve => "halve",
            TimeDeltaAdjustment::Backward => "-2",
            TimeDeltaAdjustment::Forward => "+1",
            TimeDeltaAdjustment::None => "none",
            TimeDeltaAdjustment::Disabled => "disabled",
        })
    }

    #[test]
    fn reproduces_c_delta_sequence_and_usercmd_flags() {
        let arrivals = arrivals();
        let mut clock = ServerClock::default();
        let mut next = 0;
        let mut observed = Vec::new();
        let frame = 8;
        let mut realtime = 9992;
        while realtime <= 14000 {
            while next < arrivals.len() && arrivals[next].0 <= realtime {
                clock.on_snapshot(arrivals[next].1, 0);
                next += 1;
            }
            let out = clock.set_cgame_time(realtime, frame, 1.0).unwrap();
            let mut cmd = UserCmd::default();
            clock.finish_usercmd(&mut cmd);
            if let Some(out) = out {
                assert_eq!(cmd.server_time, out.server_time);
                if let Some(name) = label(out.adjustment, out.first_snapshot) {
                    observed.push((
                        realtime,
                        name,
                        clock.server_time_delta(),
                        out.server_time,
                        cmd.flags,
                    ));
                } else {
                    assert_eq!(cmd.flags & MASK_CGAMEFLAGS_SERVERTIMEDELTA, 0);
                }
            }
            realtime += frame;
        }
        assert_eq!(observed.len(), C_GOLDEN.len());
        for (got, want) in observed.iter().zip(C_GOLDEN.iter()) {
            assert_eq!(got, want);
        }
        // All four drift branches are exercised.
        for name in ["reset", "halve", "-2", "+1"] {
            assert!(C_GOLDEN.iter().any(|g| g.1 == name), "{name}");
        }
    }

    #[test]
    fn server_time_never_goes_backwards_and_nudge_is_clamped() {
        let mut clock = ServerClock::default();
        clock.on_snapshot(1000, 0);
        let f = clock.set_cgame_time(500, 16, 1.0).unwrap().unwrap();
        assert!(f.first_snapshot);
        assert_eq!(f.server_time, 1000);

        clock.config.time_nudge = 100; // clamped to 30
        let f = clock.set_cgame_time(516, 16, 1.0).unwrap().unwrap();
        assert_eq!(
            f.server_time, 1000,
            "would be 1016 - 30 = 986: held at old time"
        );
        let f = clock.set_cgame_time(560, 16, 1.0).unwrap().unwrap();
        assert_eq!(f.server_time, 1060 - 30);

        clock.config.time_nudge = -100; // clamped to -30
        let f = clock.set_cgame_time(576, 16, 1.0).unwrap().unwrap();
        assert_eq!(f.server_time, 1076 + 30);
    }

    #[test]
    fn not_active_snapshots_do_not_start_the_clock_and_backwards_snapshots_drop() {
        let mut clock = ServerClock::default();
        assert_eq!(clock.set_cgame_time(0, 16, 1.0).unwrap(), None);
        clock.on_snapshot(1000, SNAPFLAG_NOT_ACTIVE);
        assert_eq!(clock.set_cgame_time(16, 16, 1.0).unwrap(), None);
        clock.on_snapshot(1050, 0);
        assert!(clock.set_cgame_time(32, 16, 1.0).unwrap().is_some());
        clock.on_snapshot(900, 0);
        assert!(matches!(
            clock.set_cgame_time(48, 16, 1.0),
            Err(ClockError::SnapshotTimeWentBackwards { .. })
        ));
    }

    #[test]
    fn increment_threshold_matches_c_for_common_rates() {
        // Values from the C `CL_FindIncrementThreshold` (cl_cgame.c @ 9a1318e).
        let mut clock = ServerClock::default();
        for (sv, cl, want) in [
            (50, 8, 48),
            (25, 8, 24),
            (50, 16, 48),
            (50, 50, 0),
            (50, 0, 0),
            (50, 7, 49),
            (33, 16, 32),
        ] {
            clock.sv_frame_time = sv;
            assert_eq!(clock.find_increment_threshold(cl), want, "sv {sv} cl {cl}");
        }
    }

    /// Brute-force port of the C loop, used to cross-check the closed form.
    fn c_find_increment_threshold(cl: i32, sv: i32) -> i32 {
        if cl <= 0 || sv <= 0 {
            return 0;
        }
        let lcm = i64::from(cl) / i64::from(gcd(cl, sv)) * i64::from(sv);
        let mut min = 0i64;
        let mut cl_time = 0i64;
        while cl_time <= lcm {
            let sv_time = (cl_time / i64::from(sv)) * i64::from(sv);
            min = min.min(sv_time - cl_time);
            cl_time += i64::from(cl);
        }
        min.unsigned_abs() as i32
    }

    #[test]
    fn increment_threshold_closed_form_matches_c_loop() {
        let mut clock = ServerClock::default();
        for sv in 1..=120 {
            for cl in 1..=60 {
                clock.sv_frame_time = sv;
                assert_eq!(
                    clock.find_increment_threshold(cl),
                    c_find_increment_threshold(cl, sv),
                    "sv {sv} cl {cl}"
                );
            }
        }
    }

    #[test]
    fn huge_server_frame_time_is_constant_time() {
        // Regression for #174: two snapshots ~1e9 ms apart used to spin ~1e9 iterations.
        let mut clock = ServerClock {
            sv_frame_time: 1_000_000_007,
            ..ServerClock::default()
        };
        assert_eq!(clock.find_increment_threshold(16), 1_000_000_006);
        clock.sv_frame_time = i32::MAX;
        assert_eq!(clock.find_increment_threshold(i32::MAX), 0);

        let mut clock = ServerClock::default();
        clock.on_snapshot(1000, 0);
        clock.set_cgame_time(0, 16, 1.0).unwrap(); // first snapshot, delta 1000
        clock.on_snapshot(1050, 0);
        let f = clock.set_cgame_time(10, 16, 1.0).unwrap().unwrap();
        assert_eq!(f.adjustment, Some(TimeDeltaAdjustment::Backward));
        // Two snapshots in one poll: a hostile far-past one, then a plausible one.
        clock.on_snapshot(-1_000_000_000, 0);
        clock.on_snapshot(1100, 0);
        let start = std::time::Instant::now();
        let f = clock.set_cgame_time(60, 16, 1.0).unwrap().unwrap();
        assert!(start.elapsed() < std::time::Duration::from_secs(1));
        assert_eq!(f.adjustment, Some(TimeDeltaAdjustment::None));
        // sv_frame_time = 1_000_001_100, gcd(16, sv) = 4.
        assert_eq!(clock.increment_threshold(), 1_000_001_096);
    }

    #[test]
    fn extreme_snapshot_times_do_not_overflow() {
        // Regression for #174: untrusted `i32::MIN` / `i32::MAX` server times.
        for (first, second, realtime) in [
            (i32::MAX, i32::MAX, i32::MIN),
            (i32::MIN, i32::MAX, i32::MAX),
            (i32::MAX, i32::MIN, 0),
            (0, i32::MAX, i32::MIN),
        ] {
            let mut clock = ServerClock::default();
            clock.on_snapshot(first, 0);
            let _ = clock.set_cgame_time(realtime, 16, 1.0);
            clock.on_snapshot(second, 0);
            let _ = clock.set_cgame_time(realtime.wrapping_add(16), 16, 1.0);
            clock.on_snapshot(second, 0);
            let _ = clock.set_cgame_time(i32::MAX, 16, 1.0);
            let _ = clock.drift();
        }
    }

    #[test]
    fn drift_flags_are_reported_once_and_showgameview_is_kept() {
        let mut clock = ServerClock::default();
        clock.set_cgame_flags(MASK_CGAMEFLAGS_SHOWGAMEVIEW, MASK_CGAMEFLAGS_SHOWGAMEVIEW);
        clock.cgame_flags |= MASK_CGAMEFLAGS_SERVERTIMEDELTA_FORWARD;
        let mut cmd = UserCmd::default();
        clock.apply_usercmd_flags(&mut cmd);
        assert_eq!(cmd.flags, 0x3);
        let mut cmd = UserCmd::default();
        clock.apply_usercmd_flags(&mut cmd);
        assert_eq!(cmd.flags, 0x1);
    }

    #[test]
    fn show_time_delta_produces_debug_text() {
        let mut clock = ServerClock::new(ServerClockConfig {
            show_time_delta: 1,
            ..ServerClockConfig::default()
        });
        clock.on_snapshot(1000, 0);
        clock.set_cgame_time(0, 16, 1.0).unwrap();
        clock.on_snapshot(1050, 0);
        let f = clock.set_cgame_time(50, 16, 1.0).unwrap().unwrap();
        let text = f.debug.unwrap();
        assert!(text.contains(" | "), "{text}");
    }
}
