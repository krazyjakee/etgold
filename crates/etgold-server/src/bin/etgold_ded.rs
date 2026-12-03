//! `etgold-ded`: Bevy-free Wolfenstein: Enemy Territory & ETGold dedicated server binary.

use std::io::{self, BufRead};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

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

    for cfg_name in parsed.exec_cfgs {
        let now = Instant::now();
        let out = server.execute_console_command(&format!("exec {cfg_name}"), now);
        if !out.is_empty() {
            for l in out.lines() {
                tracing::info!(target: "console", "{l}");
            }
        }
        server.drain_pending_console_commands(now);
    }

    if let Some(map_name) = parsed.initial_map {
        let desc = server.map_descriptor(&map_name);
        if let Err(err) = server.load_map_from_vfs(&desc) {
            tracing::warn!(%err, "could not load initial map from VFS; running with empty world");
            server.load_map_with_world(
                &desc,
                Box::new(etgold_physics::IbspCollisionWorld::empty()),
            )?;
        }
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

struct ParsedCli {
    config: ServerConfig,
    initial_map: Option<String>,
    exec_cfgs: Vec<String>,
    qagame_path: Option<PathBuf>,
    fs_game_explicit: bool,
}

fn parse_cli_args(args: &[String]) -> Result<ParsedCli, String> {
    let mut config = ServerConfig::default();
    let mut port = PORT_SERVER;
    let mut initial_map = None;
    let mut exec_cfgs = Vec::new();
    let mut qagame_path = None;
    let mut fs_game_explicit = false;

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
            "+map" => {
                i += 1;
                let val = args.get(i).ok_or("+map requires a map name")?;
                initial_map = Some(val.clone());
            }
            "+exec" => {
                i += 1;
                let val = args.get(i).ok_or("+exec requires a config filename")?;
                exec_cfgs.push(val.clone());
            }
            "+set" => {
                let key = args.get(i + 1).ok_or("+set requires <cvar> <value>")?;
                let val = args.get(i + 2).ok_or("+set requires <cvar> <value>")?;
                if key.eq_ignore_ascii_case("fs_game") {
                    fs_game_explicit = true;
                }
                apply_cvar_arg(&mut config, &mut port, key, val)?;
                i += 2;
            }
            other => {
                tracing::warn!(arg = other, "ignoring unrecognized CLI argument");
            }
        }
        i += 1;
    }

    config.bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port);
    // Rebuild rotation entries with the final limits/gametype (`+set` order doesn't matter).
    let rotation: Vec<String> = config.map_rotation.iter().map(|m| m.name.clone()).collect();
    config.map_rotation = rotation
        .into_iter()
        .map(|name| config.descriptor_for_map(name, false, false))
        .collect();
    if initial_map.is_none() {
        initial_map = config.map_rotation.first().map(|m| m.name.clone());
    }
    Ok(ParsedCli {
        config,
        initial_map,
        exec_cfgs,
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
    if key.eq_ignore_ascii_case("net_port") {
        *port = val
            .parse::<u16>()
            .map_err(|_| format!("invalid net_port '{val}'"))?;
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
            .parse::<usize>()
            .map_err(|_| format!("invalid sv_maxclients '{val}'"))?;
    } else if key.eq_ignore_ascii_case("g_gametype") {
        config.gametype = val
            .parse::<i32>()
            .map_err(|_| format!("invalid g_gametype '{val}'"))?;
    } else if key.eq_ignore_ascii_case("sv_pure") {
        config.sv_pure = val.trim() != "0";
    } else if key.eq_ignore_ascii_case("sv_allowDownload") {
        config.sv_allow_download = val.trim() != "0";
    } else if key.eq_ignore_ascii_case("sv_wwwDownload") {
        config.sv_www_download = val.trim() != "0";
    } else if key.eq_ignore_ascii_case("sv_wwwBaseURL") {
        config.sv_www_base_url = val.to_owned();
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
    } else if key.to_ascii_lowercase().starts_with("sv_master") && !val.trim().is_empty() {
        config.master_servers.push(val.to_owned());
    }
    Ok(())
}
