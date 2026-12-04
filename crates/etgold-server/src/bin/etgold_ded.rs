//! `etgold-ded`: Bevy-free Wolfenstein: Enemy Territory & ETGold dedicated server binary.

use std::io::{self, BufRead, IsTerminal, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use etgold_cvar::CvarFlags;
use etgold_net::{EtGoldServerMode, PORT_SERVER};
use etgold_server::{
    BuiltinClassicGameHost, DEFAULT_SV_FPS, DedicatedServer, GameHost, MapDescriptor,
    NATIVE_SV_FPS, NativeGameHost, NativeVehicleGameHost, ServerConfig, discover_qagame_library,
};
use glam::Vec3;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;

const LOG_CHANNEL_CAPACITY: usize = 4096;
const MAX_CATCHUP_TICKS: u32 = 5;

enum LogMessage {
    Write(Vec<u8>),
    #[cfg(test)]
    Flush(mpsc::SyncSender<()>),
    Shutdown,
}

#[derive(Clone)]
struct NonBlockingMakeWriter {
    tx: mpsc::SyncSender<LogMessage>,
    dropped_total: Arc<AtomicU64>,
}

impl NonBlockingMakeWriter {
    #[cfg(test)]
    fn dropped_count(&self) -> u64 {
        self.dropped_total.load(Ordering::Relaxed)
    }
}

impl<'a> MakeWriter<'a> for NonBlockingMakeWriter {
    type Writer = NonBlockingLogWriter;

    fn make_writer(&'a self) -> Self::Writer {
        NonBlockingLogWriter {
            tx: self.tx.clone(),
            dropped_total: Arc::clone(&self.dropped_total),
            buf: Vec::with_capacity(256),
        }
    }
}

struct NonBlockingLogWriter {
    tx: mpsc::SyncSender<LogMessage>,
    dropped_total: Arc<AtomicU64>,
    buf: Vec<u8>,
}

impl NonBlockingLogWriter {
    fn dispatch_buf(&mut self) {
        if self.buf.is_empty() {
            return;
        }
        let bytes = std::mem::take(&mut self.buf);
        if let Err(mpsc::TrySendError::Full(_)) = self.tx.try_send(LogMessage::Write(bytes)) {
            self.dropped_total.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl io::Write for NonBlockingLogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.dispatch_buf();
        Ok(())
    }
}

impl Drop for NonBlockingLogWriter {
    fn drop(&mut self) {
        self.dispatch_buf();
    }
}

struct NonBlockingLogGuard {
    tx: mpsc::SyncSender<LogMessage>,
    handle: Option<thread::JoinHandle<()>>,
}

impl NonBlockingLogGuard {
    fn spawn<W: io::Write + Send + 'static>(
        sink: W,
        capacity: usize,
    ) -> (NonBlockingMakeWriter, Self) {
        let (tx, rx) = mpsc::sync_channel::<LogMessage>(capacity.max(1));
        let dropped_total = Arc::new(AtomicU64::new(0));
        let thread_dropped = Arc::clone(&dropped_total);

        let handle = thread::Builder::new()
            .name("etgold-ded-log".to_owned())
            .spawn(move || run_log_writer_thread(sink, rx, &thread_dropped))
            .ok();

        let make_writer = NonBlockingMakeWriter {
            tx: tx.clone(),
            dropped_total,
        };
        let guard = Self { tx, handle };
        (make_writer, guard)
    }

    #[cfg(test)]
    fn flush(&self) {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if self.tx.send(LogMessage::Flush(ack_tx)).is_ok() {
            let _ = ack_rx.recv();
        }
    }

    fn shutdown(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = self.tx.send(LogMessage::Shutdown);
            let _ = handle.join();
        }
    }
}

impl Drop for NonBlockingLogGuard {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn emit_dropped_notice<W: io::Write>(
    sink: &mut W,
    dropped_total: &AtomicU64,
    reported_dropped: &mut u64,
) {
    let total = dropped_total.load(Ordering::Relaxed);
    if total > *reported_dropped {
        let delta = total - *reported_dropped;
        *reported_dropped = total;
        let _ = writeln!(
            sink,
            "[etgold-ded] dropped {delta} log line(s) due to slow log output"
        );
    }
}

fn run_log_writer_thread<W: io::Write>(
    mut sink: W,
    rx: mpsc::Receiver<LogMessage>,
    dropped_total: &AtomicU64,
) {
    let mut reported_dropped = 0u64;
    while let Ok(msg) = rx.recv() {
        match msg {
            LogMessage::Write(bytes) => {
                emit_dropped_notice(&mut sink, dropped_total, &mut reported_dropped);
                let _ = sink.write_all(&bytes);
            }
            #[cfg(test)]
            LogMessage::Flush(ack) => {
                emit_dropped_notice(&mut sink, dropped_total, &mut reported_dropped);
                let _ = sink.flush();
                let _ = ack.send(());
            }
            LogMessage::Shutdown => {
                emit_dropped_notice(&mut sink, dropped_total, &mut reported_dropped);
                let _ = sink.flush();
                break;
            }
        }
    }
}

fn main() -> ExitCode {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let (log_writer, mut log_guard) =
        NonBlockingLogGuard::spawn(io::stdout(), LOG_CHANNEL_CAPACITY);
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(io::stdout().is_terminal())
        .with_writer(log_writer)
        .init();

    let exit_code = match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!(%err, "etgold-ded exited with error");
            ExitCode::FAILURE
        }
    };
    log_guard.shutdown();
    exit_code
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut parsed = parse_cli_args(&args)?;
    if parsed.show_help {
        writeln!(io::stdout(), "{}", cli_help_text())?;
        return Ok(());
    }

    // Install a SIGINT/SIGTERM handler so Ctrl+C and `systemctl stop` exit the tick loop cleanly
    // and invoke `server.shutdown()` (#67).
    let shutdown_requested = Arc::new(AtomicBool::new(false));
    {
        let flag = Arc::clone(&shutdown_requested);
        if let Err(err) = ctrlc::set_handler(move || {
            flag.store(true, Ordering::SeqCst);
        }) {
            tracing::warn!(%err, "failed to install SIGINT/SIGTERM handler");
        }
    }

    // Classic maps use `qagame.mp.*` (explicit `--qagame` or auto-discovered from basepath/homepath)
    // with a built-in fallback; Native `.egw` / vehicle / >64-player maps automatically activate
    // `NativeVehicleGameHost` per loaded map with no mode flags required.
    let classic_game: Box<dyn GameHost> = if let Some(ref qagame_path) = parsed.qagame_path {
        Box::new(NativeGameHost::load(qagame_path)?)
    } else if let Some((discovered, inferred_fs_game)) =
        discover_qagame_library(&parsed.config, parsed.fs_game_explicit)
    {
        if let Some(mod_dir) = inferred_fs_game {
            tracing::info!(
                fs_game = %mod_dir,
                qagame = %discovered.display(),
                "auto-discovered qagame module"
            );
            parsed.config.fs_game = mod_dir;
        }
        match NativeGameHost::load(&discovered) {
            Ok(host) => Box::new(host),
            Err(err) => {
                tracing::warn!(
                    path = %discovered.display(),
                    %err,
                    "failed to load auto-discovered qagame module; falling back to built-in Classic host"
                );
                Box::new(BuiltinClassicGameHost::new(Vec3::ZERO))
            }
        }
    } else {
        tracing::info!(
            "no qagame module found; Classic maps will use the built-in Classic host and Native maps will use NativeVehicleGameHost"
        );
        Box::new(BuiltinClassicGameHost::new(Vec3::ZERO))
    };

    let mut server = DedicatedServer::bind_with_hosts(
        parsed.config,
        classic_game,
        Box::new(NativeVehicleGameHost::new()),
    )?;
    tracing::info!(
        addr = %server.local_addr(),
        mode = %server.mode(),
        "etgold-ded listening"
    );

    // Execute all ordered CLI `+cmd ...` startup commands (`+exec`, `+vstr`, `+map`, `+devmap`,
    // `+map_restart`, trailing `+set*`, etc.) in exact Quake command-buffer order (#67).
    for item in parsed.startup_commands {
        match item {
            StartupCommand::Command(line) => {
                let now = Instant::now();
                let out = server.execute_console_command(&line, now);
                if !out.is_empty() {
                    for l in out.lines() {
                        tracing::info!(target: "console", "{l}");
                    }
                }
                server.drain_pending_console_commands(now);
            }
            StartupCommand::Map(map_name) => {
                load_startup_map(&mut server, &map_name, parsed.allow_empty_world)?;
            }
        }
    }

    if server.map_name().is_empty()
        && let Some(map_name) = parsed.fallback_rotation_map
    {
        load_startup_map(&mut server, &map_name, parsed.allow_empty_world)?;
    }

    // Background stdin reader so server operators can issue console commands interactively.
    let (cmd_tx, cmd_rx) = mpsc::channel::<String>();
    let _stdin_thread = thread::Builder::new()
        .name("etgold-ded-stdin".to_owned())
        .spawn(move || {
            let stdin = io::stdin();
            for line in stdin.lock().lines().map_while(Result::ok) {
                if cmd_tx.send(line).is_err() {
                    break;
                }
            }
        });

    let mut next_deadline = Instant::now();
    while !server.is_shutting_down() {
        if shutdown_requested.load(Ordering::SeqCst) {
            tracing::info!("received termination signal; shutting down server cleanly");
            server.shutdown(Instant::now());
            break;
        }
        let now = Instant::now();
        while let Ok(line) = cmd_rx.try_recv() {
            let output = server.execute_console_command(&line, now);
            if !output.is_empty() {
                for l in output.lines() {
                    tracing::info!(target: "console", "{l}");
                }
            }
        }
        let (frame_dur, dt_ms) = tick_step_for_fps(effective_sv_fps(&server));
        server.tick(dt_ms, now)?;
        let (updated_deadline, sleep_dur) =
            step_tick_deadline(next_deadline, frame_dur, Instant::now());
        next_deadline = updated_deadline;
        if let Some(dur) = sleep_dur {
            thread::sleep(dur);
        }
    }

    Ok(())
}

fn effective_sv_fps(server: &DedicatedServer) -> u32 {
    if server.mode() == EtGoldServerMode::Native {
        NATIVE_SV_FPS
    } else {
        let raw = server
            .cvars()
            .get_i32("sv_fps")
            .unwrap_or(DEFAULT_SV_FPS as i32);
        raw.clamp(10, 125) as u32
    }
}

fn tick_step_for_fps(sv_fps: u32) -> (Duration, i32) {
    let fps = sv_fps.clamp(10, 125);
    let dt_ms = (1000 / fps).max(1);
    (Duration::from_millis(u64::from(dt_ms)), dt_ms as i32)
}

fn step_tick_deadline(
    next_deadline: Instant,
    frame_dur: Duration,
    now: Instant,
) -> (Instant, Option<Duration>) {
    let mut next = next_deadline + frame_dur;
    let max_lag = frame_dur.saturating_mul(MAX_CATCHUP_TICKS);
    if let Some(lag) = now.checked_duration_since(next)
        && lag > max_lag
    {
        next = now;
    }
    let sleep_dur = next.checked_duration_since(now).filter(|d| !d.is_zero());
    (next, sleep_dur)
}

fn load_startup_map(
    server: &mut DedicatedServer,
    map_name: &str,
    allow_empty_world: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    match server.load_map_by_name(map_name) {
        Ok(()) => Ok(()),
        Err(err) if allow_empty_world => {
            tracing::warn!(
                %err,
                map = map_name,
                "could not load map from VFS; running with empty world (--allow-empty-world)"
            );
            let desc = server.map_descriptor(map_name);
            server.load_map_with_world(
                &desc,
                Box::new(etgold_physics::IbspCollisionWorld::empty()),
            )?;
            Ok(())
        }
        Err(err) => Err(format!(
            "failed to load map '{map_name}' from VFS: {err} \
             (pass --allow-empty-world to boot an empty world when testing without map assets)"
        )
        .into()),
    }
}

fn cli_help_text() -> &'static str {
    concat!(
        "etgold-ded ",
        env!("CARGO_PKG_VERSION"),
        "\nWolfenstein: Enemy Territory & ETGold dedicated server\n\n",
        "USAGE:\n  ",
        "etgold-ded [OPTIONS] [+command args...]\n\n",
        "OPTIONS:\n  ",
        "-h, --help                Print this help information and exit\n  ",
        "--port <PORT>             UDP listen port (default: 27960)\n  ",
        "--basepath <DIR>          Base game directory containing etmain/ (fs_basepath)\n  ",
        "--homepath <DIR>          Writable server home directory (fs_homepath)\n  ",
        "--fs-game <MOD>           Mod directory name (fs_game, default: etmain)\n  ",
        "--qagame <PATH>           Explicit path to qagame.mp.* shared library\n  ",
        "--allow-empty-world       Boot an empty world if +map fails to load from VFS\n\n",
        "STARTUP COMMANDS:\n  ",
        "+set[a|s|u|l] <k> <v>     Set an initial cvar before GAME_INIT\n  ",
        "+map <name>               Load a map from VFS (fails fast if missing)\n  ",
        "+devmap <name>            Enable sv_cheats 1 and load a map from VFS\n  ",
        "+exec <file.cfg>          Execute a config script\n  ",
        "+vstr <cvar>              Execute a vstr command chain",
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum StartupCommand {
    Command(String),
    Map(String),
}

struct ParsedCli {
    config: ServerConfig,
    startup_commands: Vec<StartupCommand>,
    fallback_rotation_map: Option<String>,
    qagame_path: Option<PathBuf>,
    fs_game_explicit: bool,
    allow_empty_world: bool,
    show_help: bool,
}

fn is_cli_flag_token(tok: &str) -> bool {
    matches!(
        tok,
        "-h" | "--help"
            | "--port"
            | "--basepath"
            | "--homepath"
            | "--fs-game"
            | "--qagame"
            | "--allow-empty-world"
            | "--native"
    )
}

fn set_command_flags(cmd: &str) -> Option<CvarFlags> {
    if cmd.eq_ignore_ascii_case("set") {
        Some(CvarFlags::empty())
    } else if cmd.eq_ignore_ascii_case("seta") {
        Some(CvarFlags::ARCHIVE)
    } else if cmd.eq_ignore_ascii_case("sets") {
        Some(CvarFlags::SERVERINFO)
    } else if cmd.eq_ignore_ascii_case("setu") {
        Some(CvarFlags::USERINFO)
    } else if cmd.eq_ignore_ascii_case("setl") {
        Some(CvarFlags::LATCH)
    } else {
        None
    }
}

fn format_quake_cmd(cmd: &str, args: &[String]) -> String {
    let mut out = String::from(cmd);
    for arg in args {
        out.push(' ');
        if arg.is_empty()
            || arg
                .bytes()
                .any(|b| b.is_ascii_whitespace() || b == b';' || b == b'"')
        {
            let sanitized = arg.replace('"', "");
            out.push('"');
            out.push_str(&sanitized);
            out.push('"');
        } else {
            out.push_str(arg);
        }
    }
    out
}

fn default_homepath(basepath: &Path) -> PathBuf {
    #[cfg(unix)]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|s| !s.is_empty()) {
            return PathBuf::from(xdg).join("etgold");
        }
        if let Some(home) = std::env::var_os("HOME").filter(|s| !s.is_empty()) {
            return PathBuf::from(home).join(".local/share/etgold");
        }
    }
    #[cfg(windows)]
    {
        if let Some(appdata) = std::env::var_os("APPDATA")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .filter(|s| !s.is_empty())
        {
            return PathBuf::from(appdata).join("etgold");
        }
    }
    basepath.to_path_buf()
}

fn parse_cli_args(args: &[String]) -> Result<ParsedCli, String> {
    let mut config = ServerConfig::default();
    let mut port = PORT_SERVER;
    let mut startup_commands = Vec::new();
    let mut qagame_path = None;
    let mut fs_game_explicit = false;
    let mut allow_empty_world = false;
    let mut show_help = false;
    let mut seen_runtime_cmd = false;

    let mut i = 0usize;
    while i < args.len() {
        let tok = args[i].as_str();
        match tok {
            "-h" | "--help" => {
                show_help = true;
            }
            "--port" => {
                i += 1;
                let val = args.get(i).ok_or("--port requires a value")?;
                port = val
                    .parse::<u16>()
                    .map_err(|_| format!("invalid port '{val}'"))?;
            }
            "--basepath" => {
                i += 1;
                let val = args.get(i).ok_or("--basepath requires a value")?;
                config.fs_basepath = PathBuf::from(val);
            }
            "--homepath" => {
                i += 1;
                let val = args.get(i).ok_or("--homepath requires a value")?;
                config.fs_homepath = PathBuf::from(val);
            }
            "--fs-game" => {
                i += 1;
                let val = args.get(i).ok_or("--fs-game requires a value")?;
                config.fs_game = val.clone();
                fs_game_explicit = true;
            }
            "--qagame" => {
                i += 1;
                let val = args.get(i).ok_or("--qagame requires a value")?;
                qagame_path = Some(PathBuf::from(val));
            }
            "--allow-empty-world" => {
                allow_empty_world = true;
            }
            "--native" => {
                tracing::warn!(
                    "--native is deprecated and ignored; Classic vs Native mode is selected automatically per map"
                );
            }
            other if other.starts_with('+') && other.len() > 1 => {
                let cmd = &other[1..];
                let mut cmd_args = Vec::new();
                while let Some(next) = args.get(i + 1) {
                    if (next.starts_with('+') && next.len() > 1) || is_cli_flag_token(next) {
                        break;
                    }
                    cmd_args.push(next.clone());
                    i += 1;
                }

                if let Some(flags) = set_command_flags(cmd) {
                    if cmd_args.len() < 2 {
                        return Err(format!("+{cmd} requires <cvar> <value>"));
                    }
                    let key = &cmd_args[0];
                    let val = cmd_args[1..].join(" ");
                    if key.eq_ignore_ascii_case("fs_game") {
                        fs_game_explicit = true;
                    }
                    config.set_initial_cvar(key.clone(), val.clone(), flags.bits());
                    apply_cvar_arg(&mut config, &mut port, key, &val)?;
                    if seen_runtime_cmd {
                        startup_commands.push(StartupCommand::Command(format_quake_cmd(
                            cmd,
                            &[key.clone(), val],
                        )));
                    }
                } else if cmd.eq_ignore_ascii_case("map") || cmd.eq_ignore_ascii_case("devmap") {
                    let map_name = cmd_args
                        .first()
                        .ok_or_else(|| format!("+{cmd} requires a map name"))?
                        .clone();
                    if cmd.eq_ignore_ascii_case("devmap") {
                        config.set_initial_cvar("sv_cheats", "1", CvarFlags::empty().bits());
                    }
                    seen_runtime_cmd = true;
                    startup_commands.push(StartupCommand::Map(map_name));
                } else {
                    seen_runtime_cmd = true;
                    startup_commands
                        .push(StartupCommand::Command(format_quake_cmd(cmd, &cmd_args)));
                }
            }
            other => {
                tracing::warn!(arg = other, "ignoring unrecognized CLI argument");
            }
        }
        i += 1;
    }

    if config.fs_basepath.as_os_str().is_empty() {
        config.fs_basepath = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    }
    if config.fs_homepath.as_os_str().is_empty() {
        config.fs_homepath = default_homepath(&config.fs_basepath);
    }

    config.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port);
    config.bind_addr = config.resolved_bind_addr()?;

    // Rebuild rotation entries with the final limits/gametype (`+set` order doesn't matter).
    let rotation: Vec<String> = config.map_rotation.iter().map(|m| m.name.clone()).collect();
    config.map_rotation = rotation
        .into_iter()
        .map(|name| config.descriptor_for_map(name, false, false))
        .collect();
    let fallback_rotation_map = config.map_rotation.first().map(|m| m.name.clone());

    Ok(ParsedCli {
        config,
        startup_commands,
        fallback_rotation_map,
        qagame_path,
        fs_game_explicit,
        allow_empty_world,
        show_help,
    })
}

fn apply_cvar_arg(
    config: &mut ServerConfig,
    port: &mut u16,
    key: &str,
    val: &str,
) -> Result<(), String> {
    if key.eq_ignore_ascii_case("net_ip") {
        let trimmed = val.trim();
        config.net_ip = (!trimmed.is_empty()).then(|| trimmed.to_owned());
    } else if key.eq_ignore_ascii_case("net_port") {
        *port = val
            .parse::<u16>()
            .map_err(|_| format!("invalid net_port '{val}'"))?;
    } else if key.eq_ignore_ascii_case("dedicated") {
        config.dedicated = val
            .trim()
            .parse::<u8>()
            .map_err(|_| format!("invalid dedicated '{val}'"))?;
    } else if key.eq_ignore_ascii_case("sv_hostname") {
        config.hostname = val.to_owned();
    } else if key.eq_ignore_ascii_case("fs_basepath") {
        config.fs_basepath = PathBuf::from(val);
    } else if key.eq_ignore_ascii_case("fs_homepath") {
        config.fs_homepath = PathBuf::from(val);
    } else if key.eq_ignore_ascii_case("fs_game") {
        config.fs_game = val.to_owned();
    } else if key.eq_ignore_ascii_case("fs_basegame") {
        config.fs_basegame = (!val.trim().is_empty()).then(|| val.to_owned());
    } else if key.eq_ignore_ascii_case("sv_maxclients") {
        config.max_clients = val
            .trim()
            .parse::<usize>()
            .map_err(|_| format!("invalid sv_maxclients '{val}'"))?;
    } else if key.eq_ignore_ascii_case("sv_maxClientsPerIp") {
        config.sv_max_clients_per_ip = val
            .trim()
            .parse::<usize>()
            .map_err(|_| format!("invalid sv_maxClientsPerIp '{val}'"))?;
    } else if key.eq_ignore_ascii_case("sv_privateClients") {
        config.sv_private_clients = val
            .trim()
            .parse::<usize>()
            .map_err(|_| format!("invalid sv_privateClients '{val}'"))?;
    } else if key.eq_ignore_ascii_case("sv_privatePassword") {
        config.sv_private_password = val.to_owned();
    } else if key.eq_ignore_ascii_case("g_password") {
        config.g_password = val.to_owned();
    } else if key.eq_ignore_ascii_case("g_gametype") {
        config.gametype = val
            .trim()
            .parse::<i32>()
            .map_err(|_| format!("invalid g_gametype '{val}'"))?;
    } else if key.eq_ignore_ascii_case("sv_fps") {
        config.sv_fps = val
            .trim()
            .parse::<u32>()
            .map_err(|_| format!("invalid sv_fps '{val}'"))?;
    } else if key.eq_ignore_ascii_case("sv_pure") {
        config.sv_pure = val.trim() != "0";
    } else if key.eq_ignore_ascii_case("sv_allowDownload") {
        config.sv_allow_download = val.trim() != "0";
    } else if key.eq_ignore_ascii_case("sv_quicDownload") {
        config.sv_quic_download = val.trim() != "0";
    } else if key.eq_ignore_ascii_case("sv_dlRate") {
        config.sv_dl_rate = val
            .trim()
            .parse::<u32>()
            .map_err(|_| format!("invalid sv_dlRate '{val}'"))?;
    } else if key.eq_ignore_ascii_case("sv_wwwDownload") {
        config.sv_www_download = val.trim() != "0";
    } else if key.eq_ignore_ascii_case("sv_wwwBaseURL") {
        config.sv_www_base_url = val.to_owned();
    } else if key.eq_ignore_ascii_case("sv_wwwDlDisconnected") {
        config.sv_www_dl_disconnected = val.trim() != "0";
    } else if key.eq_ignore_ascii_case("sv_wwwFallbackURL") {
        config.sv_www_fallback_url = val.to_owned();
    } else if key.eq_ignore_ascii_case("sv_timeout") {
        let secs = val
            .trim()
            .parse::<u64>()
            .map_err(|_| format!("invalid sv_timeout '{val}'"))?;
        config.client_timeout = Duration::from_secs(secs);
    } else if key.eq_ignore_ascii_case("sv_zombietime") {
        let secs = val
            .trim()
            .parse::<u64>()
            .map_err(|_| format!("invalid sv_zombietime '{val}'"))?;
        config.zombie_timeout = Duration::from_secs(secs);
    } else if key.eq_ignore_ascii_case("sv_maxRate") {
        config.sv_max_rate = val
            .trim()
            .parse::<u32>()
            .map_err(|_| format!("invalid sv_maxRate '{val}'"))?;
    } else if key.eq_ignore_ascii_case("sv_minPing") {
        config.sv_min_ping = val
            .trim()
            .parse::<i32>()
            .map_err(|_| format!("invalid sv_minPing '{val}'"))?;
    } else if key.eq_ignore_ascii_case("sv_maxPing") {
        config.sv_max_ping = val
            .trim()
            .parse::<i32>()
            .map_err(|_| format!("invalid sv_maxPing '{val}'"))?;
    } else if key.eq_ignore_ascii_case("sv_allowAnonymous") {
        config.sv_allow_anonymous = val.trim() != "0";
    } else if key.eq_ignore_ascii_case("rconPassword") {
        config.rcon_password = val.to_owned();
    } else if key.eq_ignore_ascii_case("sv_mapRotation") {
        // Space- or comma-separated map list, checked at startup for mixed Classic/Native maps.
        config.map_rotation = val
            .split([' ', ','])
            .filter(|name| !name.is_empty())
            .map(MapDescriptor::classic)
            .collect();
    } else if key.eq_ignore_ascii_case("sv_etgoldRequiredMessage") {
        config.etgold_required_message_override = Some(val.to_owned());
    } else if let Some(slot_str) = key
        .to_ascii_lowercase()
        .strip_prefix("sv_master")
        .map(str::to_owned)
        && let Ok(slot) = slot_str.parse::<usize>()
        && (1..=5).contains(&slot)
    {
        config.set_master_slot(slot, val);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|&v| v.to_owned()).collect()
    }

    #[test]
    fn parses_all_set_variants_arbitrary_cvars_and_ordered_commands() {
        let args = s(&[
            "+set",
            "net_ip",
            "127.0.0.1",
            "+set",
            "net_port",
            "27965",
            "+set",
            "dedicated",
            "1",
            "+seta",
            "sv_maxRate",
            "45000",
            "+sets",
            "timelimit",
            "20",
            "+setu",
            "custom_u",
            "val",
            "+setl",
            "omnibot_enable",
            "1",
            "+set",
            "sv_master1",
            "master1.example.com",
            "+set",
            "sv_master1",
            "2001:db8::1",
            "+set",
            "sv_master2",
            "master2.example.com",
            "+set",
            "sv_master2",
            "",
            "+exec",
            "server.cfg",
            "+vstr",
            "d1",
            "+devmap",
            "oasis",
            "+map_restart",
        ]);
        let parsed = parse_cli_args(&args).expect("parse cli args");

        assert_eq!(
            parsed.config.bind_addr,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 27965)
        );
        assert_eq!(parsed.config.net_ip.as_deref(), Some("127.0.0.1"));
        assert_eq!(parsed.config.dedicated, 1);
        assert_eq!(parsed.config.sv_max_rate, 45_000);
        assert_eq!(parsed.config.sv_masters[0].as_deref(), Some("2001:db8::1"));
        assert!(parsed.config.sv_masters[1].is_none());

        // Arbitrary mod cvars and all `+set*` flags reach `initial_cvars`.
        let find_cvar = |name: &str| {
            parsed
                .config
                .initial_cvars
                .iter()
                .find(|(k, _, _)| k.eq_ignore_ascii_case(name))
                .cloned()
        };
        assert_eq!(
            find_cvar("timelimit"),
            Some((
                "timelimit".to_owned(),
                "20".to_owned(),
                CvarFlags::SERVERINFO.bits()
            ))
        );
        assert_eq!(
            find_cvar("omnibot_enable"),
            Some((
                "omnibot_enable".to_owned(),
                "1".to_owned(),
                CvarFlags::LATCH.bits()
            ))
        );
        assert_eq!(
            find_cvar("sv_maxRate"),
            Some((
                "sv_maxRate".to_owned(),
                "45000".to_owned(),
                CvarFlags::ARCHIVE.bits()
            ))
        );
        assert_eq!(
            find_cvar("custom_u"),
            Some((
                "custom_u".to_owned(),
                "val".to_owned(),
                CvarFlags::USERINFO.bits()
            ))
        );

        assert_eq!(
            parsed.startup_commands,
            vec![
                StartupCommand::Command("exec server.cfg".to_owned()),
                StartupCommand::Command("vstr d1".to_owned()),
                StartupCommand::Map("oasis".to_owned()),
                StartupCommand::Command("map_restart".to_owned()),
            ]
        );

        // Defaulted paths are never empty.
        assert!(!parsed.config.fs_basepath.as_os_str().is_empty());
        assert!(!parsed.config.fs_homepath.as_os_str().is_empty());
        assert!(!parsed.allow_empty_world);
        assert!(!parsed.show_help);
    }

    #[test]
    fn parses_allow_empty_world_and_help_flags_without_swallowing_into_commands() {
        let default_parsed = parse_cli_args(&s(&["+map", "oasis"])).expect("parse default args");
        assert!(!default_parsed.allow_empty_world);
        assert!(!default_parsed.show_help);

        let opt_in = parse_cli_args(&s(&[
            "+exec",
            "server.cfg",
            "--allow-empty-world",
            "+map",
            "oasis",
            "--help",
        ]))
        .expect("parse opt-in args");
        assert!(opt_in.allow_empty_world);
        assert!(opt_in.show_help);
        assert_eq!(
            opt_in.startup_commands,
            vec![
                StartupCommand::Command("exec server.cfg".to_owned()),
                StartupCommand::Map("oasis".to_owned()),
            ]
        );
        assert!(cli_help_text().contains("--allow-empty-world"));
    }

    fn unique_temp_dir(label: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("etgold-ded-{label}-{}-{id}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    fn bind_test_server(temp_dir: &Path) -> DedicatedServer {
        let config = ServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            fs_basepath: temp_dir.to_path_buf(),
            fs_homepath: temp_dir.to_path_buf(),
            sv_pure: false,
            ..ServerConfig::default()
        };
        DedicatedServer::bind_with_hosts(
            config,
            Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)),
            Box::new(NativeVehicleGameHost::new()),
        )
        .expect("bind test server")
    }

    #[test]
    fn load_startup_map_fails_fast_by_default_and_allows_empty_world_on_opt_in() {
        let dir = unique_temp_dir("missing-map");
        let mut server = bind_test_server(&dir);

        let err = load_startup_map(&mut server, "nonexistent_map", false)
            .expect_err("missing map should fail fast when --allow-empty-world is not set");
        let msg = err.to_string();
        assert!(msg.contains("nonexistent_map"));
        assert!(msg.contains("--allow-empty-world"));
        assert!(server.map_name().is_empty());

        load_startup_map(&mut server, "nonexistent_map", true)
            .expect("missing map should fall back to empty world with --allow-empty-world");
        assert_eq!(server.map_name(), "nonexistent_map");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tick_pacing_deadline_avoids_cumulative_drift_and_overrun_sleep() {
        assert_eq!(tick_step_for_fps(20), (Duration::from_millis(50), 50));
        assert_eq!(tick_step_for_fps(125), (Duration::from_millis(8), 8));
        assert_eq!(tick_step_for_fps(0), (Duration::from_millis(100), 100));
        assert_eq!(tick_step_for_fps(500), (Duration::from_millis(8), 8));

        let t0 = Instant::now();
        let frame_dur = Duration::from_millis(50);

        // Normal frame: 5 ms of work leaves 45 ms until deadline.
        let (d1, sleep1) = step_tick_deadline(t0, frame_dur, t0 + Duration::from_millis(5));
        assert_eq!(d1, t0 + Duration::from_millis(50));
        assert_eq!(sleep1, Some(Duration::from_millis(45)));

        // OS oversleeps by 2 ms (wakes at 52 ms, does 5 ms work -> 57 ms); deadline still lands on
        // the exact t0 + 100 ms grid rather than drifting to t0 + 107 ms.
        let (d2, sleep2) = step_tick_deadline(d1, frame_dur, t0 + Duration::from_millis(57));
        assert_eq!(d2, t0 + Duration::from_millis(100));
        assert_eq!(sleep2, Some(Duration::from_millis(43)));

        // Overrun frame (70 ms > 50 ms): never sleeps (not even 1 ms), catches up next frame.
        let (d3, sleep3) = step_tick_deadline(t0, frame_dur, t0 + Duration::from_millis(70));
        assert_eq!(d3, t0 + Duration::from_millis(50));
        assert_eq!(sleep3, None);
        let (d4, sleep4) = step_tick_deadline(d3, frame_dur, t0 + Duration::from_millis(75));
        assert_eq!(d4, t0 + Duration::from_millis(100));
        assert_eq!(sleep4, Some(Duration::from_millis(25)));

        // Host stall > MAX_CATCHUP_TICKS (5 * 50 ms = 250 ms) resyncs deadline to `now`.
        let stall_now = t0 + Duration::from_millis(500);
        let (d5, sleep5) = step_tick_deadline(t0, frame_dur, stall_now);
        assert_eq!(d5, stall_now);
        assert_eq!(sleep5, None);
    }

    #[test]
    fn effective_sv_fps_tracks_classic_cvars_and_native_mode() {
        let dir = unique_temp_dir("sv-fps");
        let mut server = bind_test_server(&dir);

        assert_eq!(effective_sv_fps(&server), DEFAULT_SV_FPS);
        let _ = server.execute_console_command("set sv_fps 40", Instant::now());
        assert_eq!(effective_sv_fps(&server), 40);

        let _ = server.execute_console_command("set sv_fps 500", Instant::now());
        assert_eq!(effective_sv_fps(&server), 125);
        let _ = server.execute_console_command("set sv_fps 2", Instant::now());
        assert_eq!(effective_sv_fps(&server), 10);

        // Native maps always force NATIVE_SV_FPS (20 Hz).
        server
            .load_map_with_world(
                &MapDescriptor::native_world("native_test"),
                Box::new(etgold_physics::IbspCollisionWorld::empty()),
            )
            .expect("load native world");
        assert_eq!(effective_sv_fps(&server), NATIVE_SV_FPS);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn non_blocking_log_writer_flushes_on_clean_exit_and_drops_when_full() {
        use std::sync::Mutex;

        struct SharedSink(Arc<Mutex<Vec<u8>>>);

        impl io::Write for SharedSink {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.lock().expect("lock sink").extend_from_slice(buf);
                Ok(buf.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let buf = Arc::new(Mutex::new(Vec::new()));
        let (writer, mut guard) = NonBlockingLogGuard::spawn(SharedSink(Arc::clone(&buf)), 8);
        for i in 0..3 {
            let mut w = writer.make_writer();
            writeln!(w, "line {i}").expect("write line");
        }
        guard.flush();
        let after_flush = String::from_utf8(buf.lock().expect("lock").clone()).expect("utf8");
        assert!(after_flush.contains("line 0\n"));
        assert!(after_flush.contains("line 1\n"));
        assert!(after_flush.contains("line 2\n"));
        assert_eq!(writer.dropped_count(), 0);

        {
            let mut w = writer.make_writer();
            writeln!(w, "line 3").expect("write final line");
        }
        guard.shutdown();
        let after_shutdown = String::from_utf8(buf.lock().expect("lock").clone()).expect("utf8");
        assert!(after_shutdown.contains("line 3\n"));

        // Backpressure test: block the background thread on the first write, fill capacity=2,
        // then verify excess writes drop immediately with the drop counter instead of blocking.
        struct BlockedSink {
            started_tx: Option<mpsc::Sender<()>>,
            gate_rx: Option<mpsc::Receiver<()>>,
            out: Arc<Mutex<Vec<u8>>>,
        }

        impl io::Write for BlockedSink {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                if let Some(tx) = self.started_tx.take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = self.gate_rx.take() {
                    let _ = rx.recv();
                }
                self.out.lock().expect("lock out").extend_from_slice(buf);
                Ok(buf.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let (started_tx, started_rx) = mpsc::channel();
        let (gate_tx, gate_rx) = mpsc::channel();
        let blocked_out = Arc::new(Mutex::new(Vec::new()));
        let (bw, mut bguard) = NonBlockingLogGuard::spawn(
            BlockedSink {
                started_tx: Some(started_tx),
                gate_rx: Some(gate_rx),
                out: Arc::clone(&blocked_out),
            },
            2,
        );

        {
            let mut w = bw.make_writer();
            writeln!(w, "first").expect("write first");
        }
        started_rx.recv().expect("background thread entered sink");

        // Channel capacity is 2: next 2 lines enqueue, remaining 5 drop without stalling.
        for i in 0..7 {
            let mut w = bw.make_writer();
            writeln!(w, "queued-or-dropped {i}").expect("write");
        }
        assert_eq!(bw.dropped_count(), 5);

        gate_tx.send(()).expect("release sink gate");
        bguard.shutdown();

        let text = String::from_utf8(blocked_out.lock().expect("lock").clone()).expect("utf8");
        assert!(text.contains("first\n"));
        assert!(text.contains("queued-or-dropped 0\n"));
        assert!(text.contains("queued-or-dropped 1\n"));
        assert!(!text.contains("queued-or-dropped 2\n"));
        assert!(text.contains("dropped 5 log line(s)"));
    }
}
