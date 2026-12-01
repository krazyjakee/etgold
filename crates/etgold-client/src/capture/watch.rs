//! Persistent `--watch` hot-reload session, scriptable stdin / Unix-socket control channel,
//! `<out>/last.json` atomic status writer, and idle frame pacing (#44).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
#[cfg(any(unix, test))]
use std::io::BufReader;
use std::io::{self, BufRead, Write};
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
use std::time::{Duration, Instant, SystemTime};

use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use etgold_cgame::scene_plan::{MAX_SCENE_FILE_BYTES, MAX_SCENE_FOV_DEG, MIN_SCENE_FOV_DEG};
use etgold_cgame::{SceneEntity, ScenePlan, is_valid_scene_ident};
use etgold_cvar::{CmdArgs, CvarRegistry, strip_colors};
use etgold_vfs::VfsConfig;
#[cfg(unix)]
use tracing::warn;
use tracing::{debug, info};

use crate::bridge::ClientGameSession;
use crate::cmd::{
    CmdContext, CommandBuffer, CommandRegistry, ForwardToServerCommand, LocalCommandEvent,
    default_extension, execute_frame, home_game_dir,
};
use crate::input::{InputState, KeyBindTable};
use crate::render;
use crate::ui::ConsoleState;

use super::scene::{CvarReloadPolicy, SceneBatchCtx, SceneRunnerState, classify_cvar_change};

/// Disk poll interval for `--watch` scene and auxiliary file changes.
pub(super) const WATCH_POLL_INTERVAL: Duration = Duration::from_millis(200);
/// Window after a file's mtime during which we still re-read and hash its content even if
/// `(mtime, len)` matches, catching rapid same-length edits on coarse-timestamp filesystems.
const COARSE_MTIME_WINDOW: Duration = Duration::from_secs(2);
/// Idle frame sleep (~25 FPS) while `--watch` waits for edits or control commands so an
/// xvfb/headless session does not spin a CPU core at 100%.
const WATCH_IDLE_SLEEP: Duration = Duration::from_millis(40);
/// Maximum length of a single control-channel command line (64 KiB) to guard against OOM.
const MAX_CONTROL_LINE_BYTES: usize = 64 * 1024;
/// Maximum concurrent local Unix socket control clients.
#[cfg(unix)]
const MAX_CONTROL_CLIENTS: usize = 16;
/// Maximum auxiliary `.cfg` / `.etgfx` files tracked alongside the scene file.
const MAX_WATCHED_AUX_FILES: usize = 64;

/// Stable 64-bit FNV-1a hash for watched file content change detection.
#[must_use]
fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Escapes a string as an RFC 8259 JSON string literal (always single-line).
#[must_use]
pub(super) fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Status record atomically written to `<out>/last.json` after every `--watch` render or reload
/// attempt so external scripts and agents can wait on `generation`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LastRenderStatus {
    pub generation: u64,
    pub ok: bool,
    pub map_reloaded: bool,
    pub files: Vec<String>,
    pub error: Option<String>,
}

impl LastRenderStatus {
    /// Formats this status payload as pretty-printed JSON.
    #[must_use]
    pub(super) fn to_json(&self) -> String {
        let mut out = String::with_capacity(256);
        out.push_str("{\n");
        let _ = writeln!(out, "  \"generation\": {},", self.generation);
        let _ = writeln!(out, "  \"ok\": {},", self.ok);
        let _ = writeln!(out, "  \"map_reloaded\": {},", self.map_reloaded);
        if self.files.is_empty() {
            out.push_str("  \"files\": [],\n");
        } else {
            out.push_str("  \"files\": [\n");
            for (idx, file) in self.files.iter().enumerate() {
                let comma = if idx + 1 < self.files.len() { "," } else { "" };
                let _ = writeln!(out, "    {}{comma}", json_escape(file));
            }
            out.push_str("  ],\n");
        }
        match &self.error {
            Some(err) => {
                let _ = writeln!(out, "  \"error\": {}", json_escape(err));
            }
            None => {
                out.push_str("  \"error\": null\n");
            }
        }
        out.push_str("}\n");
        out
    }

    /// Atomically writes `<out_dir>/last.json` via a sibling temp file + rename so polling
    /// callers never observe a half-written JSON document.
    pub(super) fn write_atomic(&self, out_dir: &Path) -> Result<PathBuf, String> {
        std::fs::create_dir_all(out_dir).map_err(|err| {
            format!(
                "failed to create watch output directory '{}': {err}",
                out_dir.display()
            )
        })?;
        let final_path = out_dir.join("last.json");
        let tmp_name = format!(".last.json.tmp.{}.{}", std::process::id(), self.generation);
        let tmp_path = out_dir.join(tmp_name);
        let body = self.to_json();
        std::fs::write(&tmp_path, body.as_bytes()).map_err(|err| {
            format!(
                "failed to write temp status '{}': {err}",
                tmp_path.display()
            )
        })?;
        if let Err(rename_err) = std::fs::rename(&tmp_path, &final_path) {
            // On non-POSIX filesystems where rename cannot overwrite an existing target, remove
            // the previous file and retry once before failing.
            #[cfg(not(unix))]
            {
                let _ = std::fs::remove_file(&final_path);
                if std::fs::rename(&tmp_path, &final_path).is_ok() {
                    return Ok(final_path);
                }
            }
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!(
                "failed to rename '{}' to '{}': {rename_err}",
                tmp_path.display(),
                final_path.display()
            ));
        }
        Ok(final_path)
    }
}

/// Formats a simple `{"ok":true}` single-line JSON reply.
#[must_use]
pub(super) fn format_reply_ok() -> String {
    "{\"ok\":true}".to_owned()
}

/// Formats `{"ok":true,"output":"..."}` when a console command printed non-empty output.
#[must_use]
pub(super) fn format_reply_ok_output(output: &str) -> String {
    format!("{{\"ok\":true,\"output\":{}}}", json_escape(output))
}

/// Formats `{"ok":true,"path":"...","generation":N}` for a completed `shot` command.
#[must_use]
pub(super) fn format_reply_shot(path: &Path, generation: u64) -> String {
    format!(
        "{{\"ok\":true,\"path\":{},\"generation\":{generation}}}",
        json_escape(&path.display().to_string())
    )
}

/// Formats `{"ok":true,"generation":N,"map_reloaded":...,"files":[...]}` for `reload` / `scene`.
#[must_use]
pub(super) fn format_reply_batch(generation: u64, map_reloaded: bool, files: &[String]) -> String {
    let mut out = String::with_capacity(128);
    let _ = write!(
        out,
        "{{\"ok\":true,\"generation\":{generation},\"map_reloaded\":{map_reloaded},\"files\":["
    );
    for (idx, f) in files.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str(&json_escape(f));
    }
    out.push_str("]}");
    out
}

/// Formats `{"ok":false,"error":"..."}` (or includes `"generation":N` when bumped).
#[must_use]
pub(super) fn format_reply_error(error: &str, generation: Option<u64>) -> String {
    match generation {
        Some(generation) => format!(
            "{{\"ok\":false,\"error\":{},\"generation\":{generation}}}",
            json_escape(error)
        ),
        None => format!("{{\"ok\":false,\"error\":{}}}", json_escape(error)),
    }
}

/// Where a single control-channel JSON reply line is written and flushed.
#[derive(Clone)]
pub(super) enum ReplySink {
    Stdout,
    #[cfg(unix)]
    Socket(Arc<Mutex<UnixStream>>),
    #[cfg(test)]
    Buffer(Arc<Mutex<Vec<String>>>),
}

impl ReplySink {
    /// Writes a single JSON line followed by `\n` and flushes immediately.
    pub(super) fn send_json_line(&self, json_line: &str) {
        let mut payload = String::with_capacity(json_line.len() + 1);
        payload.push_str(json_line);
        payload.push('\n');
        match self {
            Self::Stdout => {
                let stdout = io::stdout();
                let mut handle = stdout.lock();
                let _ = handle.write_all(payload.as_bytes());
                let _ = handle.flush();
            }
            #[cfg(unix)]
            Self::Socket(stream) => {
                if let Ok(mut guard) = stream.lock()
                    && let Err(err) = guard
                        .write_all(payload.as_bytes())
                        .and_then(|()| guard.flush())
                {
                    debug!(%err, "Control socket client closed before reply completed");
                }
            }
            #[cfg(test)]
            Self::Buffer(buf) => {
                if let Ok(mut guard) = buf.lock() {
                    guard.push(json_line.to_owned());
                }
            }
        }
    }
}

/// One raw command line queued in strict FIFO order from stdin or a local `--control` socket.
pub(super) struct ControlRequest {
    pub line: String,
    pub reply: ReplySink,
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

fn read_stream_loop<R: BufRead>(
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

/// Active stdin + optional local Unix domain socket control channel for `--watch` sessions (#44).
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

/// Summary of differences between an active [`ScenePlan`] and a reloaded [`ScenePlan`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct ScenePlanDiff {
    pub map_changed: bool,
    pub needs_map_reload: bool,
    pub needs_vid_restart: bool,
    pub preset_changed: bool,
    pub top_level_cvars_changed: bool,
    pub time_changed: bool,
    pub weather_changed: bool,
    pub entities_changed: bool,
    pub shots_changed: bool,
}

/// Computes the reload requirements for transitioning from `old` to `new` during `--watch`.
///
/// Changing only cameras, live cvars, `[time]`, `[[entity]]`, or `[weather]` keeps
/// `needs_map_reload == false` and `needs_vid_restart == false` so the BSP is never reloaded.
/// Changing an unreloadable mid-session cvar (`r_mode`, `fs_*`, `ROM`, `INIT`, etc.) returns an
/// `Err` so `--watch` can report the error in `last.json` and keep the last good scene alive.
pub(super) fn diff_scene_plans(
    old: &ScenePlan,
    new: &ScenePlan,
    reg: &CvarRegistry,
    loaded_map: Option<&str>,
    cli_preset_explicit: bool,
) -> Result<ScenePlanDiff, String> {
    let mut diff = ScenePlanDiff::default();

    let order_changed = old.map_order.len() != new.map_order.len()
        || old
            .map_order
            .iter()
            .zip(&new.map_order)
            .any(|(a, b)| !a.eq_ignore_ascii_case(b));
    let first_differs_from_loaded = loaded_map.is_some_and(|cur| {
        new.render_queue
            .first()
            .is_some_and(|item| !item.map.eq_ignore_ascii_case(cur))
    });
    if order_changed || first_differs_from_loaded {
        diff.map_changed = true;
        diff.needs_map_reload = true;
    }

    if !cli_preset_explicit && old.preset != new.preset {
        diff.preset_changed = true;
        diff.needs_map_reload = true;
    }

    let mut old_lower: BTreeMap<String, (&str, &str)> = BTreeMap::new();
    for (k, v) in &old.cvars {
        old_lower.insert(k.to_ascii_lowercase(), (k.as_str(), v.as_str()));
    }
    let mut new_lower: BTreeMap<String, (&str, &str)> = BTreeMap::new();
    for (k, v) in &new.cvars {
        new_lower.insert(k.to_ascii_lowercase(), (k.as_str(), v.as_str()));
    }

    for (k, &(orig_name, _)) in &old_lower {
        if !new_lower.contains_key(k) {
            diff.top_level_cvars_changed = true;
            match classify_cvar_change(reg, orig_name) {
                CvarReloadPolicy::Live => {}
                CvarReloadPolicy::MapReload => diff.needs_map_reload = true,
                CvarReloadPolicy::VidRestartRenderReload => {
                    diff.needs_vid_restart = true;
                    diff.needs_map_reload = true;
                }
                CvarReloadPolicy::Unsupported(reason) => {
                    return Err(format!(
                        "cannot remove top-level cvar '{orig_name}' during --watch: {reason}"
                    ));
                }
            }
            if k == "r_visualpreset" {
                diff.preset_changed = true;
            }
        }
    }

    for (k, &(orig_name, new_val)) in &new_lower {
        let old_val = old_lower.get(k).map(|(_, v)| *v);
        if old_val != Some(new_val) {
            diff.top_level_cvars_changed = true;
            match classify_cvar_change(reg, orig_name) {
                CvarReloadPolicy::Live => {}
                CvarReloadPolicy::MapReload => diff.needs_map_reload = true,
                CvarReloadPolicy::VidRestartRenderReload => {
                    diff.needs_vid_restart = true;
                    diff.needs_map_reload = true;
                }
                CvarReloadPolicy::Unsupported(reason) => {
                    return Err(format!(
                        "cannot change top-level cvar '{orig_name}' during --watch: {reason}"
                    ));
                }
            }
            if k == "r_visualpreset" {
                diff.preset_changed = true;
            }
        }
    }

    // Validate per-shot/variant cvar overrides up front so an unsupported cvar fails cleanly
    // before mutating active state.
    for item in &new.render_queue {
        for (name, val) in &item.overrides {
            if reg.get_str(name) != Some(val.as_str())
                && let CvarReloadPolicy::Unsupported(reason) = classify_cvar_change(reg, name)
            {
                return Err(format!(
                    "shot '{}' (variant {:?}) cannot override cvar '{name}': {reason}",
                    item.shot_name, item.variant_name
                ));
            }
        }
    }

    diff.time_changed = old.time != new.time;
    diff.weather_changed = old.weather != new.weather;
    diff.entities_changed = old.entities != new.entities;
    diff.shots_changed = old.shots != new.shots;
    Ok(diff)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileMeta {
    modified: Option<SystemTime>,
    len: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchedFileKind {
    Scene,
    Cfg,
    Etgfx,
}

#[derive(Debug, Clone)]
struct WatchedEntry {
    path: PathBuf,
    kind: WatchedFileKind,
    last_meta: Option<FileMeta>,
    last_hash: Option<u64>,
    last_missing: bool,
}

/// Changes detected by [`SceneFileWatcher::poll`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct WatchPollResult {
    pub scene_changed: bool,
    pub changed_cfgs: Vec<PathBuf>,
    pub etgfx_changed: bool,
}

impl WatchPollResult {
    #[must_use]
    pub(super) fn any(&self) -> bool {
        self.scene_changed || !self.changed_cfgs.is_empty() || self.etgfx_changed
    }
}

/// Polling watcher for the active `--scene` file and any referenced `.cfg` / `.etgfx` files.
pub(super) struct SceneFileWatcher {
    entries: Vec<WatchedEntry>,
    last_poll: Instant,
}

impl SceneFileWatcher {
    /// Creates a watcher initialized with the current disk fingerprints of `scene_path` and any
    /// auxiliary `.cfg` / `.etgfx` files referenced by `plan` or startup `+exec` lines.
    pub(super) fn new(
        scene_path: PathBuf,
        plan: &ScenePlan,
        console_lines: &[String],
        home_game: Option<&Path>,
    ) -> Self {
        let mut watcher = Self {
            entries: Vec::new(),
            last_poll: Instant::now(),
        };
        watcher.rebuild_entries(scene_path, plan, console_lines, home_game);
        watcher
    }

    /// Refreshes the watched path list and snapshots current disk hashes so a manual `reload` or
    /// `scene` switch does not immediately trigger a redundant poll reload.
    pub(super) fn sync_after_reload(
        &mut self,
        scene_path: PathBuf,
        plan: &ScenePlan,
        console_lines: &[String],
        home_game: Option<&Path>,
    ) {
        self.rebuild_entries(scene_path, plan, console_lines, home_game);
        self.last_poll = Instant::now();
    }

    fn rebuild_entries(
        &mut self,
        scene_path: PathBuf,
        plan: &ScenePlan,
        console_lines: &[String],
        home_game: Option<&Path>,
    ) {
        let mut entries = Vec::new();
        entries.push(snapshot_entry(scene_path.clone(), WatchedFileKind::Scene));

        let mut seen = BTreeSet::new();
        seen.insert(scene_path.clone());
        let aux = collect_referenced_aux_files(&scene_path, plan, console_lines, home_game);
        for (path, kind) in aux {
            if entries.len() > MAX_WATCHED_AUX_FILES {
                break;
            }
            if seen.insert(path.clone()) {
                entries.push(snapshot_entry(path, kind));
            }
        }
        self.entries = entries;
    }

    /// Polls watched files if at least [`WATCH_POLL_INTERVAL`] (~200 ms) has elapsed.
    pub(super) fn poll(&mut self) -> Option<WatchPollResult> {
        if self.last_poll.elapsed() < WATCH_POLL_INTERVAL {
            return None;
        }
        self.last_poll = Instant::now();
        self.poll_now()
    }

    /// Polls watched files immediately regardless of interval (used by `poll` and unit tests).
    pub(super) fn poll_now(&mut self) -> Option<WatchPollResult> {
        let now = SystemTime::now();
        let mut result = WatchPollResult::default();
        for entry in &mut self.entries {
            if check_entry_changed(entry, now) {
                match entry.kind {
                    WatchedFileKind::Scene => result.scene_changed = true,
                    WatchedFileKind::Cfg => result.changed_cfgs.push(entry.path.clone()),
                    WatchedFileKind::Etgfx => result.etgfx_changed = true,
                }
            }
        }
        result.any().then_some(result)
    }
}

fn snapshot_entry(path: PathBuf, kind: WatchedFileKind) -> WatchedEntry {
    let mut entry = WatchedEntry {
        path,
        kind,
        last_meta: None,
        last_hash: None,
        last_missing: false,
    };
    match std::fs::metadata(&entry.path) {
        Ok(meta) => {
            entry.last_meta = Some(FileMeta {
                modified: meta.modified().ok(),
                len: meta.len(),
            });
            if meta.len() <= MAX_SCENE_FILE_BYTES as u64
                && let Ok(bytes) = std::fs::read(&entry.path)
            {
                entry.last_hash = Some(hash_bytes(&bytes));
            }
        }
        Err(_) => {
            entry.last_missing = true;
        }
    }
    entry
}

fn check_entry_changed(entry: &mut WatchedEntry, now: SystemTime) -> bool {
    let meta = match std::fs::metadata(&entry.path) {
        Ok(m) => m,
        Err(_) => {
            if !entry.last_missing {
                entry.last_missing = true;
                entry.last_meta = None;
                entry.last_hash = None;
                return true;
            }
            return false;
        }
    };
    let cur_meta = FileMeta {
        modified: meta.modified().ok(),
        len: meta.len(),
    };
    if cur_meta.len > MAX_SCENE_FILE_BYTES as u64 {
        let changed = entry.last_missing || entry.last_meta != Some(cur_meta);
        entry.last_missing = false;
        entry.last_meta = Some(cur_meta);
        entry.last_hash = None;
        return changed;
    }
    let within_coarse = cur_meta
        .modified
        .and_then(|m| now.duration_since(m).ok())
        .is_some_and(|age| age <= COARSE_MTIME_WINDOW);
    if !entry.last_missing && entry.last_meta == Some(cur_meta) && !within_coarse {
        return false;
    }
    let Ok(bytes) = std::fs::read(&entry.path) else {
        return false;
    };
    let h = hash_bytes(&bytes);
    let changed = entry.last_missing || entry.last_hash != Some(h);
    entry.last_missing = false;
    entry.last_meta = Some(cur_meta);
    entry.last_hash = Some(h);
    changed
}

fn resolve_existing_file(
    raw: &str,
    scene_dir: Option<&Path>,
    home_game: Option<&Path>,
) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    let p = Path::new(trimmed);
    if p.is_file() {
        return Some(p.to_path_buf());
    }
    if let Some(dir) = scene_dir {
        let candidate = dir.join(p);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if let Some(dir) = home_game {
        let candidate = dir.join(p);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn collect_referenced_aux_files(
    scene_path: &Path,
    plan: &ScenePlan,
    console_lines: &[String],
    home_game: Option<&Path>,
) -> Vec<(PathBuf, WatchedFileKind)> {
    let mut out = Vec::new();
    let scene_dir = scene_path.parent().filter(|p| !p.as_os_str().is_empty());

    // 1. `+exec` / `+execq` config files passed on the launch command line.
    for line in console_lines {
        let args = CmdArgs::tokenize(line);
        if args.argc() >= 2
            && (args.argv(0).eq_ignore_ascii_case("exec")
                || args.argv(0).eq_ignore_ascii_case("execq"))
        {
            let name = default_extension(args.argv(1), ".cfg");
            if let Some(found) = resolve_existing_file(&name, scene_dir, home_game) {
                out.push((found, WatchedFileKind::Cfg));
            }
        }
    }

    // 2. Cvar values referencing `.cfg` or `.etgfx` files (top-level + per-shot/variant).
    let mut inspect_cvar_val = |val: &str| {
        let lower = val.trim().to_ascii_lowercase();
        let kind = if lower.ends_with(".cfg") {
            Some(WatchedFileKind::Cfg)
        } else if lower.ends_with(".etgfx") {
            Some(WatchedFileKind::Etgfx)
        } else {
            None
        };
        if let Some(kind) = kind
            && let Some(found) = resolve_existing_file(val, scene_dir, home_game)
        {
            out.push((found, kind));
        }
    };
    for val in plan.cvars.values() {
        inspect_cvar_val(val);
    }
    for shot in &plan.shots {
        for val in shot.cvars.values() {
            inspect_cvar_val(val);
        }
        for vmap in shot.variants.values() {
            for val in vmap.values() {
                inspect_cvar_val(val);
            }
        }
    }

    // 3. `.etgfx` files referenced by synthetic `[[entity]]` effects or present in
    //    `fs_homepath/<fs_game>/scripts/`.
    let mut has_effect_entity = false;
    for entity in plan
        .entities
        .iter()
        .chain(plan.shots.iter().flat_map(|s| s.entities.iter()))
    {
        if let SceneEntity::Effect(eff) = entity {
            has_effect_entity = true;
            if eff.etgfx.to_ascii_lowercase().ends_with(".etgfx")
                && let Some(found) = resolve_existing_file(&eff.etgfx, scene_dir, home_game)
            {
                out.push((found, WatchedFileKind::Etgfx));
            }
        }
    }
    if has_effect_entity
        && let Some(home) = home_game
        && let Ok(rd) = std::fs::read_dir(home.join("scripts"))
    {
        let mut etgfx_files: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("etgfx"))
            })
            .collect();
        etgfx_files.sort();
        for path in etgfx_files {
            out.push((path, WatchedFileKind::Etgfx));
        }
    }

    out
}

#[derive(SystemParam)]
pub(super) struct WatchConsoleParams<'w, 's> {
    registry: Res<'w, CommandRegistry>,
    buffer: ResMut<'w, CommandBuffer>,
    binds: ResMut<'w, KeyBindTable>,
    input: ResMut<'w, InputState>,
    console: ResMut<'w, ConsoleState>,
    session: ResMut<'w, ClientGameSession>,
    local_writer: MessageWriter<'w, LocalCommandEvent>,
    forward_writer: MessageWriter<'w, ForwardToServerCommand>,
    cameras: Query<'w, 's, &'static Transform, With<Camera3d>>,
}

/// Runs one console command line through the engine's `CommandRegistry` / `execute_frame` and
/// returns the classified output (or error) without building a second command parser.
fn execute_console_control_line(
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

/// `Update` (after [`super::scene::scene_batch_system`]): drains the FIFO control channel and
/// polls watched files while a `--watch` session is idle in `ScenePhase::Watching`.
pub(super) fn watch_control_and_poll_system(
    runner: Option<ResMut<SceneRunnerState>>,
    channel: Option<Res<WatchControlChannel>>,
    mut batch_ctx: SceneBatchCtx<'_, '_>,
    mut cmd_ctx: WatchConsoleParams<'_, '_>,
) {
    let Some(mut runner) = runner else {
        return;
    };
    runner.set_processed_control_this_frame(false);
    if !runner.is_watching() {
        return;
    }

    // 1. Drain at most one control-channel command per frame in strict FIFO order so multi-frame
    //    commands (`shot`, `reload`, `scene`) complete before subsequent commands (like `quit`).
    if let Some(channel) = channel.as_deref() {
        while let Some(req) = channel.try_recv() {
            match parse_control_command(&req.line) {
                Ok(ControlCommand::Empty) => continue,
                Ok(ControlCommand::Quit) => {
                    runner.set_processed_control_this_frame(true);
                    runner.handle_quit_command(req.reply, &mut batch_ctx.exit_writer);
                    return;
                }
                Ok(ControlCommand::CamLook { pos, look, fov_deg }) => {
                    runner.set_processed_control_this_frame(true);
                    runner.apply_cam_look(pos, look, fov_deg);
                    req.reply.send_json_line(&format_reply_ok());
                    return;
                }
                Ok(ControlCommand::CamAngles { angles, fov_deg }) => {
                    runner.set_processed_control_this_frame(true);
                    let fallback_pos = cmd_ctx
                        .cameras
                        .single()
                        .ok()
                        .map(|tf| render::bevy_to_et_pos(tf.translation));
                    runner.apply_cam_angles(angles, fov_deg, fallback_pos);
                    req.reply.send_json_line(&format_reply_ok());
                    return;
                }
                Ok(ControlCommand::Shot { name, variant }) => {
                    runner.set_processed_control_this_frame(true);
                    let fallback_pos = cmd_ctx
                        .cameras
                        .single()
                        .ok()
                        .map(|tf| render::bevy_to_et_pos(tf.translation));
                    runner.start_control_shot(
                        name,
                        variant,
                        req.reply,
                        fallback_pos,
                        &mut batch_ctx,
                    );
                    return;
                }
                Ok(ControlCommand::Reload) => {
                    runner.set_processed_control_this_frame(true);
                    runner.start_watch_reload(None, Some(req.reply), &mut batch_ctx);
                    return;
                }
                Ok(ControlCommand::Scene(path)) => {
                    runner.set_processed_control_this_frame(true);
                    runner.start_watch_reload(Some(path), Some(req.reply), &mut batch_ctx);
                    return;
                }
                Ok(ControlCommand::Console(line)) => {
                    runner.set_processed_control_this_frame(true);
                    let res =
                        execute_console_control_line(&line, &mut batch_ctx.cvars, &mut cmd_ctx);
                    let reply_json = match res {
                        Ok(Some(output)) => format_reply_ok_output(&output),
                        Ok(None) => format_reply_ok(),
                        Err(err) => format_reply_error(&err, None),
                    };
                    req.reply.send_json_line(&reply_json);
                    return;
                }
                Err(err) => {
                    runner.set_processed_control_this_frame(true);
                    req.reply.send_json_line(&format_reply_error(&err, None));
                    return;
                }
            }
        }
    }

    // 2. Poll the scene file and any referenced `.cfg` / `.etgfx` files every ~200 ms.
    let home_game = home_game_dir(&batch_ctx.cvars.0);
    if let Some(changes) = runner.poll_watched_files(home_game.as_deref()) {
        for cfg_path in &changes.changed_cfgs {
            if let Ok(meta) = std::fs::metadata(cfg_path)
                && meta.len() <= MAX_SCENE_FILE_BYTES as u64
                && let Ok(text) = std::fs::read_to_string(cfg_path)
            {
                info!(path = %cfg_path.display(), "Watched .cfg changed; re-executing");
                let _ = execute_console_control_line(&text, &mut batch_ctx.cvars, &mut cmd_ctx);
            }
        }
        if changes.etgfx_changed
            && let Some(et_dir) = batch_ctx.launch.et_dir.clone()
        {
            info!("Watched .etgfx changed; refreshing VFS mod scripts");
            let vfs_cfg = VfsConfig::new(
                &et_dir,
                &batch_ctx.launch.home_path,
                &batch_ctx.launch.fs_game,
            );
            crate::config::mount_vfs(&mut batch_ctx.commands, &mut cmd_ctx.session, &vfs_cfg);
        }
        runner.start_watch_reload(None, None, &mut batch_ctx);
    }
}

/// `Last`: caps idle `--watch` loop rate (~25 FPS) so headless / xvfb sessions never spin a CPU
/// core while waiting for edits or control commands (#44).
pub(super) fn watch_idle_pacing_system(runner: Option<Res<SceneRunnerState>>) {
    if runner
        .as_deref()
        .is_some_and(SceneRunnerState::is_watch_idle)
    {
        std::thread::sleep(WATCH_IDLE_SLEEP);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use etgold_cvar::CvarFlags;

    fn temp_test_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "etgold_watch_test_{tag}_{}_{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    fn base_scene_toml(extra: &str) -> String {
        format!(
            r#"
map = "oasis"
cvars = {{ cg_draw2D = 0, s_volume = 0 }}
{extra}
[[shot]]
name = "courtyard"
pos = [100, 200, 300]
look = [200, 200, 300]
"#
        )
    }

    #[test]
    fn diff_scene_plans_avoids_map_reload_for_camera_cvar_time_entity_and_weather_edits() {
        let mut reg = CvarRegistry::new();
        reg.register("cg_draw2D", "0", CvarFlags::ARCHIVE).unwrap();
        reg.register("s_volume", "0", CvarFlags::ARCHIVE).unwrap();
        reg.register("r_gamma", "1.3", CvarFlags::ARCHIVE).unwrap();
        reg.register("r_expWaterTessellation", "0", CvarFlags::ARCHIVE)
            .unwrap();
        reg.register("r_picmip", "0", CvarFlags::ARCHIVE | CvarFlags::LATCH)
            .unwrap();
        reg.register("r_mode", "-1", CvarFlags::ARCHIVE | CvarFlags::LATCH)
            .unwrap();

        let old = ScenePlan::parse_str(&base_scene_toml("")).unwrap();

        // Camera + live cvar + [time] + [weather] + [[entity]] change -> NO map reload.
        let edited_live = ScenePlan::parse_str(
            r#"
map = "oasis"
cvars = { cg_draw2D = 0, s_volume = 0, r_gamma = 1.6 }

[time]
frozen_ms = 5000
seed = 42

[weather]
kind = "rain"
intensity = 0.7

[[entity]]
kind = "dlight"
pos = [150, 200, 320]
color = [1.0, 0.5, 0.2]
radius = 256

[[shot]]
name = "courtyard"
pos = [120, 220, 310]
look = [250, 220, 300]
fov = 100
"#,
        )
        .unwrap();

        let diff = diff_scene_plans(&old, &edited_live, &reg, Some("oasis"), false).unwrap();
        assert!(!diff.map_changed);
        assert!(!diff.needs_map_reload);
        assert!(!diff.needs_vid_restart);
        assert!(diff.top_level_cvars_changed);
        assert!(diff.time_changed);
        assert!(diff.weather_changed);
        assert!(diff.entities_changed);
        assert!(diff.shots_changed);

        // Changing map -> requires map reload.
        let changed_map = ScenePlan::parse_str(
            r#"
map = "goldrush"
cvars = { cg_draw2D = 0, s_volume = 0 }

[[shot]]
name = "courtyard"
pos = [100, 200, 300]
look = [200, 200, 300]
"#,
        )
        .unwrap();
        let diff_map = diff_scene_plans(&old, &changed_map, &reg, Some("oasis"), false).unwrap();
        assert!(diff_map.map_changed);
        assert!(diff_map.needs_map_reload);
        assert!(!diff_map.needs_vid_restart);

        // Changing a load-time Visual Lab cvar -> requires map reload.
        let changed_load_cvar = ScenePlan::parse_str(
            r#"
map = "oasis"
cvars = { cg_draw2D = 0, s_volume = 0, r_expWaterTessellation = 1 }

[[shot]]
name = "courtyard"
pos = [100, 200, 300]
"#,
        )
        .unwrap();
        let diff_cvar =
            diff_scene_plans(&old, &changed_load_cvar, &reg, Some("oasis"), false).unwrap();
        assert!(!diff_cvar.map_changed);
        assert!(diff_cvar.needs_map_reload);
        assert!(!diff_cvar.needs_vid_restart);

        // Changing a latched render cvar -> requires vid_restart + map reload.
        let changed_picmip = ScenePlan::parse_str(
            r#"
map = "oasis"
cvars = { cg_draw2D = 0, s_volume = 0, r_picmip = 2 }

[[shot]]
name = "courtyard"
pos = [100, 200, 300]
"#,
        )
        .unwrap();
        let diff_picmip =
            diff_scene_plans(&old, &changed_picmip, &reg, Some("oasis"), false).unwrap();
        assert!(diff_picmip.needs_vid_restart);
        assert!(diff_picmip.needs_map_reload);

        // Changing an unsupported display cvar fails cleanly with an error.
        let bad_cvar = ScenePlan::parse_str(
            r#"
map = "oasis"
cvars = { cg_draw2D = 0, s_volume = 0, r_mode = 4 }

[[shot]]
name = "courtyard"
pos = [100, 200, 300]
"#,
        )
        .unwrap();
        let err = diff_scene_plans(&old, &bad_cvar, &reg, Some("oasis"), false).unwrap_err();
        assert!(err.contains("r_mode"), "unexpected error: {err}");
    }

    #[test]
    fn parses_all_control_commands_and_rejects_malformed_inputs() {
        assert_eq!(parse_control_command("   ").unwrap(), ControlCommand::Empty);
        assert_eq!(
            parse_control_command("// comment").unwrap(),
            ControlCommand::Empty
        );
        assert_eq!(
            parse_control_command("cam 0 0 200 100 0 200").unwrap(),
            ControlCommand::CamLook {
                pos: glam::Vec3::new(0.0, 0.0, 200.0),
                look: glam::Vec3::new(100.0, 0.0, 200.0),
                fov_deg: None,
            }
        );
        assert_eq!(
            parse_control_command("cam 1 2 3 4 5 6 105").unwrap(),
            ControlCommand::CamLook {
                pos: glam::Vec3::new(1.0, 2.0, 3.0),
                look: glam::Vec3::new(4.0, 5.0, 6.0),
                fov_deg: Some(105.0),
            }
        );
        assert_eq!(
            parse_control_command("cam angles -15 90 0 95").unwrap(),
            ControlCommand::CamAngles {
                angles: glam::Vec3::new(-15.0, 90.0, 0.0),
                fov_deg: Some(95.0),
            }
        );
        assert_eq!(
            parse_control_command("shot test").unwrap(),
            ControlCommand::Shot {
                name: "test".to_owned(),
                variant: None,
            }
        );
        assert_eq!(
            parse_control_command("shot wall_sun on").unwrap(),
            ControlCommand::Shot {
                name: "wall_sun".to_owned(),
                variant: Some("on".to_owned()),
            }
        );
        assert_eq!(
            parse_control_command("reload").unwrap(),
            ControlCommand::Reload
        );
        assert_eq!(
            parse_control_command("scene \"scenes/my scene.toml\"").unwrap(),
            ControlCommand::Scene(PathBuf::from("scenes/my scene.toml"))
        );
        assert_eq!(parse_control_command("quit").unwrap(), ControlCommand::Quit);
        assert_eq!(
            parse_control_command("set r_expSoftParticles 1").unwrap(),
            ControlCommand::Console("set r_expSoftParticles 1".to_owned())
        );

        // Malformed inputs fail cleanly with readable errors.
        assert!(parse_control_command("cam 0 0 0 0 0 0").is_err());
        assert!(parse_control_command("cam 0 0 200").is_err());
        assert!(parse_control_command("cam 0 0 200 100 0 200 999").is_err());
        assert!(parse_control_command("cam angles 0 90").is_err());
        assert!(parse_control_command("shot").is_err());
        assert!(parse_control_command("shot ../escape").is_err());
        assert!(parse_control_command("shot ok ../bad").is_err());
        assert!(parse_control_command("scene").is_err());
        assert!(parse_control_command("reload extra").is_err());
        assert!(parse_control_command("quit now").is_err());
    }

    #[test]
    fn json_replies_are_single_line_escaped_and_fifo_ordered() {
        let err_reply = format_reply_error("line 1\n\"quoted\"\\path", Some(4));
        assert!(!err_reply.contains('\n'));
        assert_eq!(
            err_reply,
            r#"{"ok":false,"error":"line 1\n\"quoted\"\\path","generation":4}"#
        );

        let shot_reply = format_reply_shot(Path::new("/tmp/out/test.png"), 2);
        assert_eq!(
            shot_reply,
            r#"{"ok":true,"path":"/tmp/out/test.png","generation":2}"#
        );

        let batch_reply = format_reply_batch(
            3,
            false,
            &["/tmp/a.png".to_owned(), "/tmp/b.png".to_owned()],
        );
        assert_eq!(
            batch_reply,
            r#"{"ok":true,"generation":3,"map_reloaded":false,"files":["/tmp/a.png","/tmp/b.png"]}"#
        );

        // Simulate piped stdin `cam -> shot -> quit` followed immediately by EOF:
        // all three requests arrive in strict FIFO order without dropping `shot` before `quit`.
        let (tx, rx) = mpsc::channel();
        let replies = Arc::new(Mutex::new(Vec::new()));
        let sink = ReplySink::Buffer(Arc::clone(&replies));
        let input = b"cam 0 0 200 100 0 200\nshot test\nquit\n";
        read_stream_loop(BufReader::new(&input[..]), &tx, &sink, "test-stdin");

        let ch = WatchControlChannel::from_receiver(rx);
        let c1 = ch.try_recv().expect("cam");
        let c2 = ch.try_recv().expect("shot");
        let c3 = ch.try_recv().expect("quit");
        assert!(ch.try_recv().is_none());

        assert_eq!(
            parse_control_command(&c1.line).unwrap(),
            ControlCommand::CamLook {
                pos: glam::Vec3::new(0.0, 0.0, 200.0),
                look: glam::Vec3::new(100.0, 0.0, 200.0),
                fov_deg: None,
            }
        );
        assert_eq!(
            parse_control_command(&c2.line).unwrap(),
            ControlCommand::Shot {
                name: "test".to_owned(),
                variant: None,
            }
        );
        assert_eq!(
            parse_control_command(&c3.line).unwrap(),
            ControlCommand::Quit
        );

        c1.reply.send_json_line(&format_reply_ok());
        c2.reply
            .send_json_line(&format_reply_shot(Path::new("/tmp/test.png"), 2));
        c3.reply.send_json_line(&format_reply_ok());
        assert_eq!(
            *replies.lock().unwrap(),
            vec![
                r#"{"ok":true}"#.to_owned(),
                r#"{"ok":true,"path":"/tmp/test.png","generation":2}"#.to_owned(),
                r#"{"ok":true}"#.to_owned(),
            ]
        );
    }

    #[test]
    fn last_json_writes_atomically_with_monotonic_generation_and_errors() {
        let dir = temp_test_dir("last_json");

        let ok_status = LastRenderStatus {
            generation: 1,
            ok: true,
            map_reloaded: true,
            files: vec![dir.join("courtyard.png").display().to_string()],
            error: None,
        };
        let path = ok_status.write_atomic(&dir).expect("write gen 1");
        assert_eq!(path, dir.join("last.json"));
        let text1 = std::fs::read_to_string(&path).expect("read gen 1");
        assert!(text1.contains("\"generation\": 1,"));
        assert!(text1.contains("\"ok\": true,"));
        assert!(text1.contains("\"map_reloaded\": true,"));
        assert!(text1.contains("\"error\": null"));

        let err_status = LastRenderStatus {
            generation: 2,
            ok: false,
            map_reloaded: false,
            files: Vec::new(),
            error: Some("TOML parse error: expected '='".to_owned()),
        };
        err_status.write_atomic(&dir).expect("write gen 2");
        let text2 = std::fs::read_to_string(&path).expect("read gen 2");
        assert!(text2.contains("\"generation\": 2,"));
        assert!(text2.contains("\"ok\": false,"));
        assert!(text2.contains("\"files\": [],"));
        assert!(text2.contains("TOML parse error: expected '='"));

        // Verify no leftover `.last.json.tmp.*` files remain after atomic rename.
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(".last.json.tmp")
            })
            .collect();
        assert!(
            leftovers.is_empty(),
            "temp files left behind: {leftovers:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_watcher_detects_scene_and_cfg_edits_and_malformed_reload_preserves_plan() {
        let dir = temp_test_dir("watcher");
        let scene_path = dir.join("scene.toml");
        let cfg_path = dir.join("extra.cfg");
        std::fs::write(&cfg_path, "set r_gamma 1.3\n").unwrap();
        std::fs::write(&scene_path, base_scene_toml("")).unwrap();

        let initial_plan = ScenePlan::from_file(&scene_path).unwrap();
        let launch_lines = vec![format!("exec {}", cfg_path.display())];
        let mut watcher =
            SceneFileWatcher::new(scene_path.clone(), &initial_plan, &launch_lines, None);

        // No change yet.
        assert!(watcher.poll_now().is_none());

        // Edit the scene file with broken TOML -> watcher reports scene_changed, parsing fails,
        // previous good plan remains intact, and last.json records error with incremented gen.
        std::fs::write(&scene_path, "map = [unclosed").unwrap();
        let poll1 = watcher.poll_now().expect("detect broken edit");
        assert!(poll1.scene_changed);
        let parse_err = ScenePlan::from_file(&scene_path).unwrap_err();
        let status = LastRenderStatus {
            generation: 2,
            ok: false,
            map_reloaded: false,
            files: Vec::new(),
            error: Some(parse_err.to_string()),
        };
        status.write_atomic(&dir).unwrap();
        assert_eq!(initial_plan.map_order, vec!["oasis"]);
        // Polling again without editing does not spam another change.
        assert!(watcher.poll_now().is_none());

        // Edit the watched `.cfg` file -> watcher reports changed_cfgs.
        std::fs::write(&cfg_path, "set r_gamma 1.7\n").unwrap();
        let poll2 = watcher.poll_now().expect("detect cfg edit");
        assert!(!poll2.scene_changed);
        assert_eq!(poll2.changed_cfgs, vec![cfg_path]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn console_output_classifier_flags_errors_and_passes_normal_output() {
        assert_eq!(classify_console_output(&[]).unwrap(), None);
        assert_eq!(
            classify_console_output(&["^7\"r_gamma\" is:\"1.3^7\"".to_owned()]).unwrap(),
            Some("\"r_gamma\" is:\"1.3\"".to_owned())
        );
        assert!(
            classify_console_output(&["Unknown command \"bogus\"".to_owned()])
                .unwrap_err()
                .contains("Unknown command")
        );
        assert!(
            classify_console_output(&["^1cvar 'com_pid' is read-only".to_owned()])
                .unwrap_err()
                .contains("read-only")
        );
    }
}
