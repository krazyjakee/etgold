//! `PostUpdate` cgame frame loop: server clock, usercmd pacing, packet sending, and cgame tick.

use bevy::platform::time::Instant;
use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use etgold_cgame::{CGameFrameInput, CGameModule, CGameOutput};
use etgold_net::pacing::{DEFAULT_MAX_PACKETS, UserCmdPacing};
use etgold_net::{
    ConnectionState, INTERRUPTED_PROBE_INTERVAL, NetClient, UserCmd,
    create_new_usercmds_with_interval, send_packet_if_ready,
};
use etgold_physics::PmFlags;
use glam::Vec2;
use tracing::{debug, warn};

use super::connection::print_console;
use super::{FrozenLinkState, LinkPhase, LiveFrame};
use crate::bridge::{ClientGameSession, cgame_in_intermission};
use crate::input::{ConsoleCommandEvent, InputState};
use crate::ui::console::ConsolePrintEvent;
use crate::ui::{CvarStore, HudViewModel};

/// `PostUpdate`: server clock, usercmd, packet pacing and the cgame frame.
#[allow(clippy::too_many_arguments)]
pub fn net_frame_system(
    time: Res<Time<Real>>,
    mut cvars: ResMut<CvarStore>,
    mut input: ResMut<InputState>,
    windows: Query<&Window, With<PrimaryWindow>>,
    mut session: ResMut<ClientGameSession>,
    mut console: MessageWriter<ConsolePrintEvent>,
    mut cbuf: MessageWriter<ConsoleCommandEvent>,
    mut frame: ResMut<LiveFrame>,
    hud: Res<HudViewModel>,
    (mut frame_scratch, mut last_interrupt_log_secs): (Local<CGameOutput>, Local<Option<f64>>),
) {
    if frame.active
        || frame.synthetic
        || frame.interrupted
        || frame.interrupted_remaining_secs.is_some()
        || !frame.output.is_empty()
    {
        frame.active = false;
        frame.synthetic = false;
        frame.cg_time_sub_ms = 0.0;
        frame.interrupted = false;
        frame.interrupted_remaining_secs = None;
        frame.output.clear();
    }
    // `cl.cgameSensitivity` only applies while the cgame runs.
    if input.cgame_sensitivity != 1.0 {
        input.cgame_sensitivity = 1.0;
    }

    if session.link.pending_password.is_none()
        && session
            .net
            .as_ref()
            .is_none_or(|net| net.state() < ConnectionState::Connected)
    {
        return;
    }

    let session = &mut *session;
    // `CL_Connect_f`: `Cvar_Set("password", ...)` for an `et://host/password` target.
    if let Some(password) = session.link.pending_password.take()
        && let Err(err) = cvars.0.set("password", &password)
    {
        warn!(%err, "failed to store the et:// password in the password cvar");
    }
    let Some(net) = session.net.as_mut() else {
        return;
    };
    let state = net.state();
    if state < ConnectionState::Connected {
        return;
    }
    let cgame_running = session.link.phase == LinkPhase::Active;
    // `CL_ReadyToSendPacket` skips the one-packet-a-second limit while downloading.
    let downloading = session.download.is_active();

    // CL_SetCGameTime (decoupled from render FPS: `com_maxfps` sets the fixed usercmd/tick cadence
    // while `elapsed_ms_f64` supplies sub-millisecond interpolation precision for high-FPS renders).
    let max_fps = cvars.0.get_i32("com_maxfps").unwrap_or(125);
    let tick_msec = crate::input::pacing::tick_interval_msec(max_fps) as i32;
    // `cls.realtime`: never older than the snapshots just parsed (see `LinkState::net_realtime`).
    let sampled = session
        .link
        .net_realtime
        .take()
        .unwrap_or_else(Instant::now);
    let origin = time.first_update().unwrap_or_else(|| time.startup());
    let elapsed_ms_f64 = sampled.saturating_duration_since(origin).as_secs_f64() * 1000.0;
    let realtime_ms = elapsed_ms_f64.floor() as i32;
    let sub_ms = (elapsed_ms_f64 - elapsed_ms_f64.floor()).clamp(0.0, 0.9999) as f32;
    // `com_timescale` (`CVAR_CHEAT`: forced back to 1 unless the server allows cheats).
    let timescale = cvars.0.get_f32("timescale").unwrap_or(1.0);
    // Pass the actual render frame delta (`cls.frametime`) to `ServerClock` so
    // `CL_FindIncrementThreshold` computes the true server/client cadence recovery threshold
    // rather than pinning it to `tick_msec` (8 ms -> 48 ms threshold against `sv_fps 20`).
    let raw_frame_ms = time.delta_secs_f64() * 1000.0;
    let clock_frame_msec = if raw_frame_ms > 0.0 && raw_frame_ms.is_finite() {
        raw_frame_ms.round().clamp(1.0, 200.0) as i32
    } else {
        tick_msec
    };
    let clock = match net.set_cgame_time(realtime_ms, clock_frame_msec, timescale) {
        Ok(clock) => clock,
        Err(err) => {
            let _ = net.disconnect();
            session.link.drop_reason = Some(err.to_string());
            return;
        }
    };
    if let Some(debug) = clock.as_ref().and_then(|c| c.debug.as_deref()) {
        print_console(&mut console, debug);
    }
    let cg_time = clock.as_ref().map(|c| c.server_time);

    let in_intermission = cgame_in_intermission(&session.cgame);
    let server_unresponsive = cgame_running && net.is_server_unresponsive();
    // Only freeze movement and send neutral `MoveNoDelta` probes when the server has actually
    // stopped sending valid packets (`>= INTERRUPTED_SILENCE_THRESHOLD`). Transient `CMD_BACKUP`
    // rollover while the server is still answering (e.g. lag spike, `SNAPFLAG_RATE_DELAYED`, or
    // `g_antiwarp`) must keep streaming real usercmds and delta `Move` packets (matching
    // ET:Legacy `CG_DrawDisconnect`), otherwise injecting zero-input `MoveNoDelta` probes every
    // 100 ms brakes the player and triggers a self-sustaining uncompressed-snapshot rate storm.
    if server_unresponsive && let Some(live_cg_time) = cg_time {
        let now_secs = time.elapsed_secs_f64();
        let max_packets = cvars
            .0
            .get_i32("cl_maxpackets")
            .unwrap_or(DEFAULT_MAX_PACKETS);
        log_connection_interrupted(
            &mut last_interrupt_log_secs,
            now_secs,
            "server_unresponsive",
            net,
            live_cg_time,
            max_fps,
            tick_msec,
            max_packets,
        );
        let viewport = windows
            .single()
            .ok()
            .map(|w| (w.physical_width() as f32, w.physical_height() as f32));
        run_interrupted_frame(
            now_secs,
            live_cg_time,
            tick_msec,
            true,
            cvars.0.get_f32("cg_fov").unwrap_or(90.0),
            viewport,
            &mut input,
            session,
            &mut frame,
            &mut frame_scratch,
        );
        return;
    }

    if session.link.frozen.take().is_some() {
        // Connection recovered: clear pacing latches so we resume cleanly without a catch-up burst.
        session.link.cmd_pacing = UserCmdPacing::default();
    }

    // CL_CreateNewCommands (decoupled fixed-interval pacing): emit exact `tick_msec` usercmd steps
    // (e.g. 8 ms at `com_maxfps 125`) regardless of render FPS, latching taps across intermediate
    // render frames and catching up cleanly on slow render frames.
    let cgame = &mut session.cgame;
    if cgame_running && let Some(target) = &hud.feedback.crosshair_target {
        cgame.set_identify_client_request(target.client_num);
    }
    // `trap_SetUserCmdValue`: the cgame owns `usercmd_t.weapon` (`cg.weaponSelect`) and
    // `identClient` (`cg.identifyClientRequest`).
    let cmd_value = cgame.user_cmd_value();
    let emitted_cmds = create_new_usercmds_with_interval(
        net,
        &mut session.link.cmd_pacing,
        cgame_running,
        cg_time,
        tick_msec,
        |server_time| {
            let mut cmd = input.last_user_cmd;
            cmd.server_time = server_time;
            cmd.weapon = cmd_value.weapon;
            cmd.ident_client = cmd_value.ident_client;
            cmd
        },
        |cmd| {
            cgame.push_usercmd(cmd);
        },
    );

    // CL_ReadyToSendPacket + CL_WritePacket.
    // On LAN/loopback, avoid sending redundant duplicate packets on intermediate high-FPS render
    // frames that didn't emit a new usercmd.
    let max_packets = cvars
        .0
        .get_i32("cl_maxpackets")
        .unwrap_or(DEFAULT_MAX_PACKETS);
    let allow_send = emitted_cmds > 0
        || downloading
        || !cgame_running
        || net.ms_since_last_send() >= tick_msec as u64;
    if allow_send
        && let Err(err) = send_packet_if_ready(net, cgame_running || downloading, max_packets)
    {
        debug!(%err, "failed to send client packet");
    }

    // One cgame render/interpolation frame.
    let (true, Some(cg_time), Some(clipmap)) =
        (cgame_running, cg_time, session.link.clipmap.clone())
    else {
        return;
    };
    let angles = [input.view_angles_deg[0], input.view_angles_deg[1]];
    let look_delta = Vec2::new(
        angles[0] - session.link.last_view_angles[0],
        angles[1] - session.link.last_view_angles[1],
    );
    session.link.last_view_angles = angles;
    let frame_input = CGameFrameInput {
        cg_time_ms: cg_time,
        sub_ms,
        tick_interval_ms: tick_msec,
        live_view_angles_deg: Some(input.view_angles_deg),
        dt_sec: time.delta_secs(),
        look_delta_deg: look_delta,
        base_fov_deg: cvars.0.get_f32("cg_fov").unwrap_or(90.0),
    };
    // `cgs.glconfig.vidWidth/Height` for the Hor+ FOV, then `CG_UpdateCvars`.
    if let Ok(window) = windows.single() {
        session.cgame.set_viewport(
            window.physical_width() as f32,
            window.physical_height() as f32,
        );
    }
    let cvar_gen = cvars.0.generation();
    let uinfo = {
        let reg = &cvars.0;
        session
            .cgame
            .update_cvars_if_changed(cvar_gen, |name| reg.get_str(name))
    };
    if let Some(uinfo) = uinfo {
        if let Err(err) = cvars.0.force_set("cg_uinfo", &uinfo) {
            debug!(%err, "failed to store cg_uinfo");
        } else {
            session.cgame.set_cvar_generation(cvars.0.generation());
        }
    }

    let out = &mut frame.output;
    if session.link.pending_output.is_empty() {
        if let Err(err) = session.cgame.tick_frame_into(&clipmap, frame_input, out) {
            debug!(%err, "cgame frame failed");
        }
    } else {
        out.append_from(&mut session.link.pending_output);
        let scratch = &mut *frame_scratch;
        match session
            .cgame
            .tick_frame_into(&clipmap, frame_input, scratch)
        {
            Ok(()) => out.append_from(scratch),
            Err(err) => debug!(%err, "cgame frame failed"),
        }
    }
    for command in out.client_commands.drain(..) {
        if let Err(err) = net.queue_reliable_command(command) {
            warn!(%err, "failed to queue cgame client command");
        }
    }
    // `trap_SendConsoleCommand` (`+reload` / `-reload`, `-zoom`, `+prone`, `followprev`).
    for command in out.console_commands.drain(..) {
        if command == "-zoom" {
            input.buttons.key_up("-zoom", None);
            input.last_user_cmd.wbuttons &= !etgold_net::buttons::WBUTTON_ZOOM;
        }
        cbuf.write(ConsoleCommandEvent(command));
    }
    input.cgame_sensitivity = session.cgame.user_cmd_value().sensitivity;

    frame.active = true;
    frame.cg_time_ms = cg_time;
    frame.cg_time_sub_ms = sub_ms;
    frame.local_client_num = session.cgame.state.local_client_num;
    // `CG_DrawDisconnect` skips intermission (the server stops running `Pmove`, so `ps.commandTime`
    // freezes) and follow-cam (`PMF_FOLLOW`, where `ps.commandTime` belongs to the followed player
    // rather than our own usercmds).
    let following = session.cgame.interpolator.snap().is_some_and(|s| {
        PmFlags::from_bits_truncate(s.player_state.pm_flags as u32).contains(PmFlags::FOLLOW)
    });
    let cmd_interrupted = !in_intermission && !following && net.connection_interrupted(cg_time);
    frame.interrupted = cmd_interrupted;
    frame.interrupted_remaining_secs = None;
    if cmd_interrupted {
        log_connection_interrupted(
            &mut last_interrupt_log_secs,
            time.elapsed_secs_f64(),
            "unacked_usercmds",
            net,
            cg_time,
            max_fps,
            tick_msec,
            max_packets,
        );
    } else {
        *last_interrupt_log_secs = None;
    }
}

/// Rate-limited diagnostic log emitted on `Connection Interrupted` entry and every 2 s while
/// active so packet silence, `CMD_BACKUP` rollover, antiwarp lag, or packet loss are immediately
/// distinguishable from client logs.
#[allow(clippy::too_many_arguments)]
fn log_connection_interrupted(
    last_log_secs: &mut Option<f64>,
    now_secs: f64,
    reason: &'static str,
    net: &NetClient,
    cg_time: i32,
    com_maxfps: i32,
    tick_msec: i32,
    cl_maxpackets: i32,
) {
    const LOG_INTERVAL_SECS: f64 = 2.0;
    if last_log_secs.is_some_and(|prev| now_secs - prev < LOG_INTERVAL_SECS) {
        return;
    }
    *last_log_secs = Some(now_secs);
    if let Some(d) = net.interruption_diagnostics(cg_time) {
        warn!(
            reason,
            cg_time = d.cg_time,
            snap_msg = d.snap_message_num,
            snap_delta = d.snap_delta_num,
            snap_time = d.snap_server_time,
            ps_cmd_time = d.ps_command_time,
            cmd_lag_ms = d.cmd_lag_ms,
            oldest_cmd_time = d.oldest_cmd_time,
            newest_cmd_time = d.newest_cmd_time,
            cmd_number = d.cmd_number,
            pm_type = d.pm_type,
            pm_flags = format_args!("{:#x}", d.pm_flags),
            client_num = d.client_num,
            since_last_pkt_ms = d.since_last_pkt_ms,
            since_last_send_ms = d.since_last_send_ms,
            ping_ms = ?d.ping_ms,
            dropped_packets = ?d.dropped_packets,
            rate_delayed = ?d.rate_delayed,
            com_maxfps,
            tick_msec,
            cl_maxpackets,
            "Connection Interrupted active"
        );
    } else {
        warn!(
            reason,
            cg_time,
            since_last_pkt_ms = net.time_since_last_packet().as_millis() as u64,
            since_last_send_ms = net.ms_since_last_send(),
            com_maxfps,
            tick_msec,
            cl_maxpackets,
            "Connection Interrupted active (no snapshot)"
        );
    }
}

/// Holds local movement, view angles, and world interpolation frozen while the connection is
/// interrupted, periodically transmitting neutral `MoveNoDelta` probes so a temporarily stalled
/// server replies with a fresh uncompressed snapshot while a dead or restarted server stays
/// silent until `cl_activeTimeout` returns us to the main menu.
#[allow(clippy::too_many_arguments)]
fn run_interrupted_frame(
    now_secs: f64,
    live_cg_time: i32,
    tick_msec: i32,
    server_unresponsive: bool,
    base_fov_deg: f32,
    viewport: Option<(f32, f32)>,
    input: &mut InputState,
    session: &mut ClientGameSession,
    frame: &mut LiveFrame,
    frame_scratch: &mut CGameOutput,
) {
    let Some(net) = session.net.as_mut() else {
        return;
    };
    let cmd_value = session.cgame.user_cmd_value();
    let (frozen_cg_time, frozen_angles) = {
        let frozen = session.link.frozen.get_or_insert(FrozenLinkState {
            cg_time: live_cg_time,
            view_angles_deg: input.view_angles_deg,
            weapon: cmd_value.weapon,
            last_probe_secs: None,
        });
        let probe_interval = INTERRUPTED_PROBE_INTERVAL.as_secs_f64();
        let probe_due = frozen
            .last_probe_secs
            .is_none_or(|last| now_secs - last >= probe_interval);
        if probe_due {
            let mut probe_cmd = UserCmd {
                server_time: live_cg_time,
                weapon: frozen.weapon,
                ..UserCmd::default()
            };
            probe_cmd.set_view_angles(
                frozen.view_angles_deg[0],
                frozen.view_angles_deg[1],
                frozen.view_angles_deg[2],
            );
            net.push_usercmd(probe_cmd);
            if let Err(err) = net.send_packet(true) {
                debug!(%err, "failed to send connection probe packet");
            }
            frozen.last_probe_secs = Some(now_secs);
        }
        (frozen.cg_time, frozen.view_angles_deg)
    };
    let remaining_secs = server_unresponsive
        .then(|| net.timeout_remaining().map(|d| d.as_secs_f32()))
        .flatten();

    // Hold view angles at the moment the interruption started so mouse input cannot spin the
    // camera or accumulate deltas that would snap on recovery.
    input.view_angles_deg = frozen_angles;
    session.link.last_view_angles = [frozen_angles[0], frozen_angles[1]];

    let Some(clipmap) = session.link.clipmap.clone() else {
        return;
    };
    let frame_input = CGameFrameInput {
        cg_time_ms: frozen_cg_time,
        sub_ms: 0.0,
        tick_interval_ms: tick_msec,
        live_view_angles_deg: None,
        dt_sec: 0.0,
        look_delta_deg: Vec2::ZERO,
        base_fov_deg,
    };
    if let Some((w, h)) = viewport {
        session.cgame.set_viewport(w, h);
    }
    let out = &mut frame.output;
    if session.link.pending_output.is_empty() {
        if let Err(err) = session.cgame.tick_frame_into(&clipmap, frame_input, out) {
            debug!(%err, "cgame frame failed");
        }
    } else {
        out.append_from(&mut session.link.pending_output);
        match session
            .cgame
            .tick_frame_into(&clipmap, frame_input, frame_scratch)
        {
            Ok(()) => out.append_from(frame_scratch),
            Err(err) => debug!(%err, "cgame frame failed"),
        }
    }
    if out.console_commands.iter().any(|c| c == "-zoom") {
        input.buttons.key_up("-zoom", None);
        input.last_user_cmd.wbuttons &= !etgold_net::buttons::WBUTTON_ZOOM;
    }
    out.client_commands.clear();
    out.console_commands.clear();

    frame.active = true;
    frame.cg_time_ms = frozen_cg_time;
    frame.cg_time_sub_ms = 0.0;
    frame.local_client_num = session.cgame.state.local_client_num;
    frame.interrupted = true;
    frame.interrupted_remaining_secs = remaining_secs;
}

#[cfg(test)]
mod frame_reuse_tests {
    use etgold_cgame::{CGameHudAlert, CGameRenderEvent, HudAlertChannel};

    use super::*;

    #[test]
    fn append_from_preserves_order_and_retains_capacities() {
        let mut frame_out = CGameOutput::new();
        frame_out.render.reserve(32);
        frame_out.alerts.reserve(8);
        let initial_render_cap = frame_out.render.capacity();

        let mut pending = CGameOutput::new();
        pending.alerts.push(CGameHudAlert {
            channel: HudAlertChannel::CenterPrint,
            message: "pending".to_owned(),
            team: None,
            duration_ms: 1000,
            icon: None,
        });

        let mut scratch = CGameOutput::new();
        scratch.render.reserve(64);
        let fade = CGameRenderEvent::ScreenFade { alpha: 0.5 };
        scratch.render.push(fade);
        let scratch_render_ptr = scratch.render.as_ptr();
        scratch.alerts.push(CGameHudAlert {
            channel: HudAlertChannel::ObjectivePrint,
            message: "frame".to_owned(),
            team: None,
            duration_ms: 250,
            icon: None,
        });

        frame_out.append_from(&mut pending);
        assert!(pending.is_empty());
        assert!(pending.alerts.capacity() >= 8);
        assert_eq!(frame_out.render.capacity(), initial_render_cap);

        frame_out.append_from(&mut scratch);
        assert!(scratch.is_empty());
        // Empty `frame_out.render` swapped headers with `scratch.render` (zero copy),
        // handing `initial_render_cap` back to `scratch.render` for the next frame.
        assert_eq!(frame_out.render.as_ptr(), scratch_render_ptr);
        assert_eq!(scratch.render.capacity(), initial_render_cap);
        assert_eq!(frame_out.alerts.len(), 2);
        assert_eq!(frame_out.alerts[0].message, "pending");
        assert_eq!(frame_out.alerts[1].message, "frame");
    }
}
