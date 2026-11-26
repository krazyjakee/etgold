//! Per-frame usercmd creation and packet pacing (`CL_CreateNewCommands`,
//! `CL_ReadyToSendPacket` + `CL_WritePacket`) shared by the Bevy client loop and the headless
//! live harness, so both drive a [`NetClient`] through the same connect path.
//!
//! One client frame is:
//!
//! 1. [`NetClient::set_cgame_time`] (`CL_SetCGameTime`): `Some(cg_time)` once the clock runs,
//! 2. [`create_new_usercmd`]: at most one usercmd for the frame,
//! 3. [`send_packet_if_ready`]: one `clc_move` packet when `CL_ReadyToSendPacket` allows it.

use std::net::IpAddr;

use crate::client::{ConnectionState, NetClient};
use crate::error::NetError;
use crate::protocol::UserCmd;

/// Default `cl_maxpackets` (ET:Legacy).
pub const DEFAULT_MAX_PACKETS: i32 = 125;
/// `cl_maxpackets` lower clamp (`CL_ReadyToSendPacket`).
pub const MIN_MAX_PACKETS: i32 = 15;
/// `cl_maxpackets` upper clamp (`CL_ReadyToSendPacket`).
pub const MAX_MAX_PACKETS: i32 = 125;
/// Before the cgame runs, only one packet a second is sent (`CL_ReadyToSendPacket`).
pub const PRE_GAMESTATE_PACKET_INTERVAL_MS: u64 = 1000;

/// Keeps sub-millisecond frames (`com_maxfps 0`, or `cl_timeNudge` holding the server clock)
/// from queueing several usercmds with the same `server_time`.
///
/// ET:Legacy never runs frames shorter than a millisecond, and the server ignores a usercmd
/// whose `serverTime` is not newer than the last one (`SV_UserMove`), so duplicates only fill
/// `CMD_BACKUP` and `MAX_PACKET_USERCMDS`. Instead, the buttons pressed during the skipped
/// frames, and the strongest movement of a skipped frame (a scroll-wheel `+moveup` jump), are
/// carried into the next usercmd so short taps are not lost.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UserCmdPacing {
    last_server_time: Option<i32>,
    held_buttons: u8,
    held_wbuttons: u8,
    held_double_tap: u8,
    held_forward: i8,
    held_right: i8,
    held_up: i8,
}

impl UserCmdPacing {
    /// Returns the usercmd to push for this frame, or `None` when `cmd.server_time` repeats the
    /// last pushed usercmd's (its buttons are then held for the next one).
    pub fn next(&mut self, mut cmd: UserCmd) -> Option<UserCmd> {
        if self.last_server_time == Some(cmd.server_time) {
            self.held_buttons |= cmd.buttons;
            self.held_wbuttons |= cmd.wbuttons;
            if cmd.double_tap != 0 {
                self.held_double_tap = cmd.double_tap;
            }
            // Movement taps (a wheel `+moveup` jump) last one frame; keep the strongest move.
            let keep = |held: &mut i8, v: i8| {
                if v.unsigned_abs() > held.unsigned_abs() {
                    *held = v;
                }
            };
            keep(&mut self.held_forward, cmd.forward_move);
            keep(&mut self.held_right, cmd.right_move);
            keep(&mut self.held_up, cmd.up_move);
            return None;
        }
        cmd.buttons |= std::mem::take(&mut self.held_buttons);
        cmd.wbuttons |= std::mem::take(&mut self.held_wbuttons);
        let double_tap = std::mem::take(&mut self.held_double_tap);
        if cmd.double_tap == 0 {
            cmd.double_tap = double_tap;
        }
        for (v, held) in [
            (&mut cmd.forward_move, &mut self.held_forward),
            (&mut cmd.right_move, &mut self.held_right),
            (&mut cmd.up_move, &mut self.held_up),
        ] {
            let held = std::mem::take(held);
            if *v == 0 {
                *v = held;
            }
        }
        self.last_server_time = Some(cmd.server_time);
        Some(cmd)
    }
}

/// The usercmd [`create_new_usercmd`] added this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewUserCmd {
    /// None: the cgame is not running, the client is not primed yet, or the frame shares its
    /// `server_time` millisecond with the previous usercmd ([`UserCmdPacing`]).
    None,
    /// Queued while the clock is stopped (primed, before the first active snapshot). It lets
    /// the server put the client into the world; the cgame does not predict it.
    Unpredicted(UserCmd),
    /// Queued with the running clock; the cgame predicts it (`CG_PredictPlayerState`).
    Predicted(UserCmd),
}

impl NewUserCmd {
    /// The usercmd to feed to the cgame's prediction, if any.
    #[must_use]
    pub const fn predicted(self) -> Option<UserCmd> {
        match self {
            Self::Predicted(cmd) => Some(cmd),
            Self::None | Self::Unpredicted(_) => None,
        }
    }

    /// The usercmd queued on the [`NetClient`], if any.
    #[must_use]
    pub const fn queued(self) -> Option<UserCmd> {
        match self {
            Self::Predicted(cmd) | Self::Unpredicted(cmd) => Some(cmd),
            Self::None => None,
        }
    }
}

/// `CL_CreateNewCommands`: queue this frame's usercmd on `net`.
///
/// `cgame_running` is whether the cgame has loaded the gamestate's map and `cp` is queued;
/// `cg_time` is this frame's [`NetClient::set_cgame_time`] result. `build` makes the usercmd
/// for a `server_time` (input, `trap_SetUserCmdValue` weapon / `identClient`); it only runs
/// when a usercmd is due.
///
/// One usercmd per frame, never two for the same `server_time` millisecond
/// ([`UserCmdPacing`]). Before the first active snapshot the clock is stopped; usercmds still
/// go out every frame (`cl.serverTime`: the latest snapshot's time or 0,
/// [`NetClient::usercmd_server_time`]) because the server only puts a primed client into the
/// world when its first usercmd arrives, and sends ET:Legacy clients no snapshot until then
/// (#225).
pub fn create_new_usercmd(
    net: &mut NetClient,
    pacing: &mut UserCmdPacing,
    cgame_running: bool,
    cg_time: Option<i32>,
    build: impl FnOnce(i32) -> UserCmd,
) -> NewUserCmd {
    if !cgame_running {
        return NewUserCmd::None;
    }
    let Some(server_time) = cg_time.or_else(|| net.usercmd_server_time()) else {
        return NewUserCmd::None;
    };
    let mut cmd = build(server_time);
    cmd.server_time = server_time;
    if cg_time.is_none() {
        // Clock stopped: the time repeats every frame, so pacing would keep a single usercmd
        // (lost with its packet). The cgame does not predict before a snapshot.
        net.push_usercmd(cmd);
        return NewUserCmd::Unpredicted(cmd);
    }
    match pacing.next(cmd) {
        Some(cmd) => {
            net.push_usercmd(cmd);
            NewUserCmd::Predicted(cmd)
        }
        None => NewUserCmd::None,
    }
}

/// `CL_ReadyToSendPacket`: whether a client packet may be sent this frame.
///
/// - nothing before the netchan exists (`< CA_CONNECTED`; the handshake retransmits itself),
/// - one packet a second until the cgame runs (`!CA_PRIMED && !CA_ACTIVE`),
/// - every frame for LAN / loopback servers,
/// - otherwise at most `cl_maxpackets` (clamped `15..=125`) packets a second.
#[must_use]
pub fn ready_to_send_packet(
    state: ConnectionState,
    cgame_running: bool,
    since_last_send_ms: u64,
    max_packets: i32,
    lan: bool,
) -> bool {
    if state < ConnectionState::Connected {
        return false;
    }
    if !(cgame_running && state >= ConnectionState::Primed) {
        return since_last_send_ms >= PRE_GAMESTATE_PACKET_INTERVAL_MS;
    }
    if lan {
        return true;
    }
    let max_packets = u64::from(
        max_packets
            .clamp(MIN_MAX_PACKETS, MAX_MAX_PACKETS)
            .unsigned_abs(),
    );
    since_last_send_ms >= 1000 / max_packets
}

/// `CL_ReadyToSendPacket` + `CL_WritePacket` for `net`'s current state: sends one packet when
/// [`ready_to_send_packet`] allows it and returns whether it did.
///
/// `cgame_running` also covers an active download (`CL_ReadyToSendPacket` skips the
/// one-packet-a-second limit while downloading).
///
/// # Errors
///
/// Propagates [`NetClient::send_packet`] failures.
pub fn send_packet_if_ready(
    net: &mut NetClient,
    cgame_running: bool,
    max_packets: i32,
) -> Result<bool, NetError> {
    let since_last_send_ms =
        u64::try_from(net.time_since_last_send().as_millis()).unwrap_or(u64::MAX);
    let lan = net.server_addr().is_some_and(|a| is_lan_address(a.ip()));
    if !ready_to_send_packet(
        net.state(),
        cgame_running,
        since_last_send_ms,
        max_packets,
        lan,
    ) {
        return Ok(false);
    }
    net.send_packet(false)?;
    Ok(true)
}

/// `Sys_IsLANAddress`: loopback, RFC 1918 / link-local IPv4, and loopback / ULA / link-local IPv6.
#[must_use]
pub fn is_lan_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            v6.is_loopback() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use super::*;
    use crate::client::NetClientConfig;

    #[test]
    fn wheel_jump_on_a_repeated_millisecond_reaches_the_next_usercmd() {
        let mut pacing = UserCmdPacing::default();
        let cmd = |server_time, up_move| UserCmd {
            server_time,
            up_move,
            ..UserCmd::default()
        };
        assert!(pacing.next(cmd(100, 0)).is_some());
        assert!(pacing.next(cmd(100, 127)).is_none(), "same ms: held");
        assert_eq!(pacing.next(cmd(101, 0)).unwrap().up_move, 127);
        assert_eq!(
            pacing.next(cmd(102, 0)).unwrap().up_move,
            0,
            "consumed once"
        );
        // A move already in the new usercmd wins over the held tap.
        assert!(pacing.next(cmd(102, -127)).is_none());
        assert_eq!(pacing.next(cmd(103, 64)).unwrap().up_move, 64);
    }

    #[test]
    fn usercmds_are_not_duplicated_within_a_server_millisecond() {
        let cmd = |server_time, buttons| UserCmd {
            server_time,
            buttons,
            ..UserCmd::default()
        };
        let mut pacing = UserCmdPacing::default();
        assert_eq!(pacing.next(cmd(100, 0)).map(|c| c.server_time), Some(100));
        // Two more frames in the same millisecond: no new usercmd, but their taps are kept.
        assert!(pacing.next(cmd(100, 1)).is_none());
        assert!(
            pacing
                .next(UserCmd {
                    server_time: 100,
                    wbuttons: 4,
                    double_tap: 2,
                    ..UserCmd::default()
                })
                .is_none()
        );
        let next = pacing.next(cmd(101, 0)).unwrap();
        assert_eq!(next.server_time, 101);
        assert_eq!((next.buttons, next.wbuttons, next.double_tap), (1, 4, 2));
        assert_eq!(pacing.next(cmd(102, 0)).unwrap().buttons, 0, "merged once");

        // `com_maxfps 0`: 1000 frames inside 10 ms make 10 usercmds, well inside `CMD_BACKUP`.
        let mut pacing = UserCmdPacing::default();
        let pushed = (0..1000)
            .filter(|i| pacing.next(cmd(5_000 + i / 100, 0)).is_some())
            .count();
        assert_eq!(pushed, 10);
    }

    #[test]
    fn packet_pacing_follows_cl_ready_to_send_packet() {
        use ConnectionState::{Active, Challenging, Connected, Primed};
        // Handshake retransmits are NetClient's job.
        assert!(!ready_to_send_packet(Challenging, false, 5_000, 125, false));
        // Before the cgame runs: one packet a second.
        assert!(!ready_to_send_packet(Connected, false, 999, 125, true));
        assert!(ready_to_send_packet(Connected, false, 1000, 125, true));
        assert!(!ready_to_send_packet(Primed, false, 500, 125, true));
        // LAN: every frame.
        assert!(ready_to_send_packet(Active, true, 0, 30, true));
        // Internet: 1000 / cl_maxpackets ms between packets.
        assert!(!ready_to_send_packet(Active, true, 32, 30, false));
        assert!(ready_to_send_packet(Active, true, 33, 30, false));
        // cl_maxpackets is clamped to 15..=125.
        assert!(!ready_to_send_packet(Active, true, 65, 1, false));
        assert!(ready_to_send_packet(Active, true, 66, 1, false));
        assert!(ready_to_send_packet(Active, true, 8, 1000, false));
        assert!(!ready_to_send_packet(Active, true, 7, 1000, false));
    }

    #[test]
    fn lan_detection() {
        assert!(is_lan_address(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        assert!(is_lan_address(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 144))));
        assert!(is_lan_address(IpAddr::V6(Ipv6Addr::LOCALHOST)));
        assert!(!is_lan_address(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))));
    }

    #[test]
    fn no_usercmds_before_the_cgame_runs_or_before_primed() {
        let mut net = NetClient::bind_ephemeral(NetClientConfig::default()).expect("bind");
        let mut pacing = UserCmdPacing::default();
        let build = |_| -> UserCmd { panic!("no usercmd is due") };
        // Disconnected: no `cl.serverTime` yet, even with the cgame flag set.
        assert_eq!(
            create_new_usercmd(&mut net, &mut pacing, true, None, build),
            NewUserCmd::None
        );
        assert_eq!(
            create_new_usercmd(&mut net, &mut pacing, false, Some(10), build),
            NewUserCmd::None
        );
        assert_eq!(net.cmd_number(), 0);
        // Nothing is sent before the netchan exists.
        assert!(!send_packet_if_ready(&mut net, true, DEFAULT_MAX_PACKETS).expect("send"));
    }

    #[test]
    fn running_clock_usercmds_are_paced_and_predicted() {
        let mut net = NetClient::bind_ephemeral(NetClientConfig::default()).expect("bind");
        let mut pacing = UserCmdPacing::default();
        let build = |t| UserCmd {
            server_time: t + 1000, // overwritten with the frame's server time
            forward_move: 127,
            ..UserCmd::default()
        };
        let first = create_new_usercmd(&mut net, &mut pacing, true, Some(500), build);
        let cmd = first.predicted().expect("predicted usercmd");
        assert_eq!((cmd.server_time, cmd.forward_move), (500, 127));
        assert_eq!(first.queued(), Some(cmd));
        assert_eq!(net.cmd_number(), 1);
        // Same millisecond: merged into the next usercmd.
        assert_eq!(
            create_new_usercmd(&mut net, &mut pacing, true, Some(500), build),
            NewUserCmd::None
        );
        assert_eq!(net.cmd_number(), 1);
        assert!(
            create_new_usercmd(&mut net, &mut pacing, true, Some(501), build)
                .predicted()
                .is_some()
        );
        assert_eq!(net.cmd_number(), 2);
    }
}
