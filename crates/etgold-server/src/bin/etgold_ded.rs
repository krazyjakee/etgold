//! `etgold-ded`: Bevy-free Wolfenstein: Enemy Territory & ETGold dedicated server binary.

use std::io::{self, BufRead};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use etgold_cvar::CvarFlags;
use etgold_net::PORT_SERVER;
use etgold_server::{
    BuiltinClassicGameHost, DedicatedServer, GameHost, MapDescriptor, NativeGameHost,
    NativeVehicleGameHost, ServerConfig, discover_qagame_library,
};
use glam::Vec3;
use tracing_subscriber::EnvFilter;

fn main() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    if let Err(err) = run() {
        tracing::error!(%err, "etgold-ded exited with error");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut parsed = parse_cli_args(&args)?;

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

    let frame_dur = parsed.config.frame_duration();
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
                load_map_with_empty_fallback(&mut server, &map_name)?;
            }
        }
    }

    if server.map_name().is_empty()
        && let Some(map_name) = parsed.fallback_rotation_map
    {
        load_map_with_empty_fallback(&mut server, &map_name)?;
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

    let dt_ms = frame_dur.as_millis().min(i32::MAX as u128) as i32;
    while !server.is_shutting_down() {
        if shutdown_requested.load(Ordering::SeqCst) {
            tracing::info!("received termination signal; shutting down server cleanly");
            server.shutdown(Instant::now());
            break;
        }
        let frame_start = Instant::now();
        while let Ok(line) = cmd_rx.try_recv() {
            let output = server.execute_console_command(&line, frame_start);
            if !output.is_empty() {
                for l in output.lines() {
                    tracing::info!(target: "console", "{l}");
                }
            }
        }
        server.tick(dt_ms, frame_start)?;
        let elapsed = frame_start.elapsed();
        if elapsed < frame_dur {
            thread::sleep(frame_dur - elapsed);
        } else {
            thread::sleep(Duration::from_millis(1));
        }
    }

    Ok(())
}

fn load_map_with_empty_fallback(
    server: &mut DedicatedServer,
    map_name: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let desc = server.map_descriptor(map_name);
    if let Err(err) = server.load_map_from_vfs(&desc) {
        tracing::warn!(%err, map = map_name, "could not load map from VFS; running with empty world");
        server.load_map_with_world(&desc, Box::new(etgold_physics::IbspCollisionWorld::empty()))?;
    }
    Ok(())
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
}

fn is_cli_flag_token(tok: &str) -> bool {
    matches!(
        tok,
        "--port" | "--basepath" | "--homepath" | "--fs-game" | "--qagame" | "--native"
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
    let mut seen_runtime_cmd = false;

    let mut i = 0usize;
    while i < args.len() {
        let tok = args[i].as_str();
        match tok {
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
                    startup_commands.push(StartupCommand::Command(format_quake_cmd(
                        cmd, &cmd_args,
                    )));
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
    }
}
