//! Stdin and opt-in local Unix-socket control channel, command parsing, and console command
//! execution for `--watch` sessions.

#[cfg(any(unix, test))]
use std::io::BufReader;
#[cfg(unix)]
use std::io::Write as _;
use std::io::{self, BufRead};
#[cfg(unix)]
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
#[cfg(unix)]
use std::time::Duration;

use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use etgold_cgame::is_valid_scene_ident;
use etgold_cgame::scene_plan::{MAX_SCENE_FOV_DEG, MIN_SCENE_FOV_DEG};
use etgold_cvar::{CmdArgs, strip_colors};
use tracing::debug;
#[cfg(unix)]
use tracing::info;
#[cfg(unix)]
use tracing::warn;

use super::status::{ReplySink, format_reply_error};
use crate::bridge::ClientGameSession;
use crate::cmd::{
    CmdContext, CommandBuffer, CommandRegistry, ForwardToServerCommand, LocalCommandEvent,
    execute_frame,
};
use crate::input::{InputState, KeyBindTable};
use crate::ui::ConsoleState;

/// Maximum length of a single control-channel command line (64 KiB) to guard against OOM.
const MAX_CONTROL_LINE_BYTES: usize = 64 * 1024;
/// Maximum concurrent local Unix socket control clients.
#[cfg(unix)]
const MAX_CONTROL_CLIENTS: usize = 16;

/// One raw command line queued in strict FIFO order from stdin or a local `--control` socket.
pub(super) struct ControlRequest {
    pub(super) line: String,
    pub(super) reply: ReplySink,
}

enum BoundedLine {
    Eof,
    Line(String),
    TooLong,
}

fn read_bounded_line<R: BufRead>(reader: &mut R, max_bytes: usize) -> io::Result<BoundedLine> {
    let mut buf = Vec::new();
    let mut too_long = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if buf.is_empty() && !too_long {
                return Ok(BoundedLine::Eof);
            }
            break;
        }
        let newline_pos = available.iter().position(|&b| b == b'\n');
        let consume_len = newline_pos.map_or(available.len(), |p| p + 1);
        if !too_long {
            let chunk = &available[..newline_pos.unwrap_or(available.len())];
            if buf.len() + chunk.len() > max_bytes {
                too_long = true;
                buf.clear();
            } else {
                buf.extend_from_slice(chunk);
            }
        }
        reader.consume(consume_len);
        if newline_pos.is_some() {
            break;
        }
    }
    if too_long {
        return Ok(BoundedLine::TooLong);
    }
    while buf.last() == Some(&b'\r') {
        buf.pop();
    }
    Ok(BoundedLine::Line(
        String::from_utf8_lossy(&buf).into_owned(),
    ))
}

#[cfg(unix)]
struct ActiveClientGuard(Arc<AtomicUsize>);

#[cfg(unix)]
impl Drop for ActiveClientGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

pub(super) fn read_stream_loop<R: BufRead>(
    mut reader: R,
    tx: &mpsc::Sender<ControlRequest>,
    sink: &ReplySink,
    source_label: &str,
) {
    loop {
        match read_bounded_line(&mut reader, MAX_CONTROL_LINE_BYTES) {
            Ok(BoundedLine::Eof) => {
                debug!(source = source_label, "Control channel reader reached EOF");
                break;
            }
            Ok(BoundedLine::TooLong) => {
                let msg = format!(
                    "control command exceeds maximum length ({MAX_CONTROL_LINE_BYTES} bytes)"
                );
                sink.send_json_line(&format_reply_error(&msg, None));
            }
            Ok(BoundedLine::Line(line)) => {
                if tx
                    .send(ControlRequest {
                        line,
                        reply: sink.clone(),
                    })
                    .is_err()
                {
                    break;
                }
            }
            Err(err) => {
                debug!(source = source_label, %err, "Control channel reader stopped");
                break;
            }
        }
    }
}

/// Active stdin + optional local Unix domain socket control channel for `--watch` sessions.
///
/// Dropping this resource signals background listeners to stop and unlinks any `--control` socket.
#[derive(Resource)]
pub(crate) struct WatchControlChannel {
    rx: Mutex<mpsc::Receiver<ControlRequest>>,
    shutdown: Arc<AtomicBool>,
    #[cfg(unix)]
    socket_path: Option<PathBuf>,
}

impl WatchControlChannel {
    /// Starts the stdin reader thread and, when `control_socket` is `Some`, binds the opt-in
    /// local Unix domain socket (`0o600`, no network/TCP listener).
    pub(crate) fn start(control_socket: Option<&Path>) -> Result<Self, String> {
        let (tx, rx) = mpsc::channel::<ControlRequest>();
        let shutdown = Arc::new(AtomicBool::new(false));

        #[cfg(unix)]
        let socket_path = match control_socket {
            Some(path) => {
                let listener = bind_local_unix_socket(path)?;
                let accept_tx = tx.clone();
                let accept_shutdown = Arc::clone(&shutdown);
                let active_clients = Arc::new(AtomicUsize::new(0));
                let sock_label = path.display().to_string();
                std::thread::Builder::new()
                    .name("etgold-watch-control".to_owned())
                    .spawn(move || {
                        while !accept_shutdown.load(Ordering::Relaxed) {
                            match listener.accept() {
                                Ok((stream, _addr)) => {
                                    let prev = active_clients.fetch_add(1, Ordering::Relaxed);
                                    if prev >= MAX_CONTROL_CLIENTS {
                                        active_clients.fetch_sub(1, Ordering::Relaxed);
                                        let mut s = stream;
                                        let msg = format_reply_error(
                                            "too many concurrent control clients",
                                            None,
                                        );
                                        let _ = writeln!(s, "{msg}");
                                        let _ = s.flush();
                                        continue;
                                    }
                                    let _ = stream.set_nonblocking(false);
                                    let Ok(writer_stream) = stream.try_clone() else {
                                        active_clients.fetch_sub(1, Ordering::Relaxed);
                                        continue;
                                    };
                                    let client_tx = accept_tx.clone();
                                    let guard = ActiveClientGuard(Arc::clone(&active_clients));
                                    let sink =
                                        ReplySink::Socket(Arc::new(Mutex::new(writer_stream)));
                                    let label = sock_label.clone();
                                    let _ = std::thread::Builder::new()
                                        .name("etgold-watch-client".to_owned())
                                        .spawn(move || {
                                            let _guard = guard;
                                            read_stream_loop(
                                                BufReader::new(stream),
                                                &client_tx,
                                                &sink,
                                                &label,
                                            );
                                        });
                                }
                                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                                    std::thread::sleep(Duration::from_millis(25));
                                }
                                Err(err) => {
                                    warn!(%err, "Error accepting --control Unix socket client");
                                    std::thread::sleep(Duration::from_millis(50));
                                }
                            }
                        }
                    })
                    .map_err(|err| format!("failed to spawn --control listener thread: {err}"))?;
                info!(path = %path.display(), "Listening on local --control Unix socket");
                Some(path.to_owned())
            }
            None => None,
        };

        #[cfg(not(unix))]
        if control_socket.is_some() {
            return Err(
                "--control Unix domain sockets are only supported on Unix platforms \
                 (stdin control channel is still available with --watch)"
                    .to_owned(),
            );
        }

        let stdin_tx = tx;
        std::thread::Builder::new()
            .name("etgold-watch-stdin".to_owned())
            .spawn(move || {
                let stdin = io::stdin();
                let locked = stdin.lock();
                read_stream_loop(locked, &stdin_tx, &ReplySink::Stdout, "stdin");
            })
            .map_err(|err| format!("failed to spawn --watch stdin reader thread: {err}"))?;

        Ok(Self {
            rx: Mutex::new(rx),
            shutdown,
            #[cfg(unix)]
            socket_path,
        })
    }

    /// Pops the next queued command in strict FIFO order, if any.
    pub(super) fn try_recv(&self) -> Option<ControlRequest> {
        self.rx.lock().ok().and_then(|rx| rx.try_recv().ok())
    }

    #[cfg(test)]
    pub(super) fn from_receiver(rx: mpsc::Receiver<ControlRequest>) -> Self {
        Self {
            rx: Mutex::new(rx),
            shutdown: Arc::new(AtomicBool::new(false)),
            #[cfg(unix)]
            socket_path: None,
        }
    }
}

impl Drop for WatchControlChannel {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        #[cfg(unix)]
        if let Some(ref path) = self.socket_path {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(unix)]
fn bind_local_unix_socket(path: &Path) -> Result<UnixListener, String> {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if !meta.file_type().is_socket() {
            return Err(format!(
                "refusing to overwrite non-socket --control path '{}'",
                path.display()
            ));
        }
        if UnixStream::connect(path).is_ok() {
            return Err(format!(
                "--control socket '{}' is already in use by another process",
                path.display()
            ));
        }
        std::fs::remove_file(path).map_err(|err| {
            format!(
                "failed to remove stale --control socket '{}': {err}",
                path.display()
            )
        })?;
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|err| {
            format!(
                "failed to create parent directory for --control socket '{}': {err}",
                path.display()
            )
        })?;
    }
    let listener = UnixListener::bind(path).map_err(|err| {
        format!(
            "failed to bind local --control Unix socket '{}': {err}",
            path.display()
        )
    })?;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    listener.set_nonblocking(true).map_err(|err| {
        format!(
            "failed to configure non-blocking --control socket '{}': {err}",
            path.display()
        )
    })?;
    Ok(listener)
}

/// Parsed control-channel command (tokenized via `etgold_cvar::CmdArgs::tokenize`).
#[derive(Debug, Clone, PartialEq)]
pub(super) enum ControlCommand {
    /// Blank or comment-only line (no action or reply).
    Empty,
    /// `shot <name> [variant]`
    Shot {
        name: String,
        variant: Option<String>,
    },
    /// `cam <x> <y> <z> <lx> <ly> <lz> [fov]` (ET Z-up coordinates)
    CamLook {
        pos: glam::Vec3,
        look: glam::Vec3,
        fov_deg: Option<f32>,
    },
    /// `cam angles <pitch> <yaw> <roll> [fov]` (ET Z-up Euler degrees)
    CamAngles {
        angles: glam::Vec3,
        fov_deg: Option<f32>,
    },
    /// `reload`
    Reload,
    /// `scene <path>`
    Scene(PathBuf),
    /// `quit`
    Quit,
    /// Any other console command (`set <cvar> <value>`, `r_gamma 1.3`, `exec ...`, etc.).
    Console(String),
}

fn parse_finite_f32(raw: &str, label: &str) -> Result<f32, String> {
    let val = raw
        .parse::<f32>()
        .map_err(|_| format!("invalid float for {label}: '{raw}'"))?;
    if !val.is_finite() {
        return Err(format!("non-finite float for {label}: '{raw}'"));
    }
    Ok(val)
}

fn parse_optional_fov(raw: Option<&str>) -> Result<Option<f32>, String> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let fov = parse_finite_f32(raw, "fov")?;
    if !(MIN_SCENE_FOV_DEG..=MAX_SCENE_FOV_DEG).contains(&fov) {
        return Err(format!(
            "fov must be in {MIN_SCENE_FOV_DEG}..={MAX_SCENE_FOV_DEG} (got {fov})"
        ));
    }
    Ok(Some(fov))
}

/// Parses one line from stdin or `--control` using the engine's `CmdArgs::tokenize`.
pub(super) fn parse_control_command(line: &str) -> Result<ControlCommand, String> {
    let args = CmdArgs::tokenize(line);
    if args.is_empty() {
        return Ok(ControlCommand::Empty);
    }
    match args.argv(0).to_ascii_lowercase().as_str() {
        "quit" => {
            if args.argc() != 1 {
                return Err("usage: quit".to_owned());
            }
            Ok(ControlCommand::Quit)
        }
        "reload" => {
            if args.argc() != 1 {
                return Err("usage: reload".to_owned());
            }
            Ok(ControlCommand::Reload)
        }
        "scene" => {
            if args.argc() != 2 || args.argv(1).trim().is_empty() {
                return Err("usage: scene <path>".to_owned());
            }
            Ok(ControlCommand::Scene(PathBuf::from(args.argv(1))))
        }
        "shot" => {
            if args.argc() < 2 || args.argc() > 3 {
                return Err("usage: shot <name> [variant]".to_owned());
            }
            let name = args.argv(1);
            if !is_valid_scene_ident(name) {
                return Err(format!(
                    "invalid shot name '{name}' \
                     (use safe ASCII identifier; no '/', '\\\\', or '..')"
                ));
            }
            let variant = if args.argc() == 3 {
                let v = args.argv(2);
                if !is_valid_scene_ident(v) {
                    return Err(format!(
                        "invalid variant name '{v}' \
                         (use safe ASCII identifier; no '/', '\\\\', or '..')"
                    ));
                }
                Some(v.to_owned())
            } else {
                None
            };
            Ok(ControlCommand::Shot {
                name: name.to_owned(),
                variant,
            })
        }
        "cam" => {
            if args.argv(1).eq_ignore_ascii_case("angles") {
                if args.argc() != 5 && args.argc() != 6 {
                    return Err("usage: cam angles <pitch> <yaw> <roll> [fov]".to_owned());
                }
                let pitch = parse_finite_f32(args.argv(2), "pitch")?;
                let yaw = parse_finite_f32(args.argv(3), "yaw")?;
                let roll = parse_finite_f32(args.argv(4), "roll")?;
                let fov_deg = parse_optional_fov((args.argc() == 6).then(|| args.argv(5)))?;
                Ok(ControlCommand::CamAngles {
                    angles: glam::Vec3::new(pitch, yaw, roll),
                    fov_deg,
                })
            } else {
                if args.argc() != 7 && args.argc() != 8 {
                    return Err("usage: cam <x> <y> <z> <lx> <ly> <lz> [fov] | \
                         cam angles <pitch> <yaw> <roll> [fov]"
                        .to_owned());
                }
                let pos = glam::Vec3::new(
                    parse_finite_f32(args.argv(1), "x")?,
                    parse_finite_f32(args.argv(2), "y")?,
                    parse_finite_f32(args.argv(3), "z")?,
                );
                let look = glam::Vec3::new(
                    parse_finite_f32(args.argv(4), "lx")?,
                    parse_finite_f32(args.argv(5), "ly")?,
                    parse_finite_f32(args.argv(6), "lz")?,
                );
                if (look - pos).length_squared() <= 1e-6 {
                    return Err("cam look target must differ from camera position".to_owned());
                }
                let fov_deg = parse_optional_fov((args.argc() == 8).then(|| args.argv(7)))?;
                Ok(ControlCommand::CamLook { pos, look, fov_deg })
            }
        }
        _ => Ok(ControlCommand::Console(line.trim().to_owned())),
    }
}

/// Inspects lines printed by executing one console command and distinguishes console errors
/// (unknown command, ROM/INIT/cheat cvar errors, failed `exec`, usage errors) from normal output.
pub(super) fn classify_console_output(raw_lines: &[String]) -> Result<Option<String>, String> {
    if raw_lines.is_empty() {
        return Ok(None);
    }
    let mut stripped_lines = Vec::with_capacity(raw_lines.len());
    let mut first_error: Option<String> = None;
    for raw in raw_lines {
        let clean = strip_colors(raw).trim().to_owned();
        if first_error.is_none()
            && (raw.starts_with("^1")
                || clean.starts_with("Unknown command ")
                || clean.starts_with("couldn't exec ")
                || clean.starts_with("usage: ")
                || clean == "Not connected to a server.")
        {
            first_error = Some(clean.clone());
        }
        if !clean.is_empty() {
            stripped_lines.push(clean);
        }
    }
    if let Some(err) = first_error {
        return Err(err);
    }
    if stripped_lines.is_empty() {
        Ok(None)
    } else {
        Ok(Some(stripped_lines.join("\n")))
    }
}

#[derive(SystemParam)]
pub(in crate::capture) struct WatchConsoleParams<'w, 's> {
    registry: Res<'w, CommandRegistry>,
    buffer: ResMut<'w, CommandBuffer>,
    binds: ResMut<'w, KeyBindTable>,
    input: ResMut<'w, InputState>,
    console: ResMut<'w, ConsoleState>,
    pub(super) session: ResMut<'w, ClientGameSession>,
    local_writer: MessageWriter<'w, LocalCommandEvent>,
    forward_writer: MessageWriter<'w, ForwardToServerCommand>,
    pub(super) cameras: Query<'w, 's, &'static Transform, With<Camera3d>>,
}

/// Runs one console command line through the engine's `CommandRegistry` / `execute_frame` and
/// returns the classified output (or error) without building a second command parser.
pub(super) fn execute_console_control_line(
    line: &str,
    cvars: &mut ResMut<'_, crate::ui::CvarStore>,
    cmd: &mut WatchConsoleParams<'_, '_>,
) -> Result<Option<String>, String> {
    let mut temp_buf = CommandBuffer::new();
    if !temp_buf.add_line(line) {
        return Err("command line exceeds console command buffer limit".to_owned());
    }
    let mut scratch_console = ConsoleState::default();
    scratch_console.scrollback.clear();
    scratch_console.notify.clear();

    let cvar_gen = cvars.0.generation();
    let mut ctx = CmdContext {
        buffer: &mut temp_buf,
        registry: &cmd.registry,
        cvars: &mut cvars.bypass_change_detection().0,
        binds: &mut cmd.binds,
        buttons: &mut cmd.input.buttons,
        console: &mut scratch_console,
        vfs: cmd.session.vfs.as_deref(),
        connected: cmd.session.is_connected(),
        dispatched: Vec::new(),
        forwarded: Vec::new(),
    };
    execute_frame(&mut ctx);
    let dispatched = ctx.dispatched;
    let forwarded = ctx.forwarded;

    if cvars.0.generation() != cvar_gen {
        cvars.set_changed();
    }
    // Preserve any commands deferred by `wait` into the shared command buffer.
    while let Some(remaining) = temp_buf.next_command() {
        cmd.buffer.add_line(&remaining);
    }
    for args in dispatched {
        cmd.local_writer.write(LocalCommandEvent(args));
    }
    for text in forwarded {
        cmd.forward_writer.write(ForwardToServerCommand(text));
    }

    let printed: Vec<String> = scratch_console.scrollback.into_iter().collect();
    for msg in &printed {
        cmd.console.push_line(msg.clone());
    }
    classify_console_output(&printed)
}
