//! `etgold-modkit` command-line interface.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "\
etgold-modkit - build, validate, and scaffold ETGold mod packs and world packs

USAGE:
    etgold-modkit build [OPTIONS] --out <DIR> <PACK_DIR>...
    etgold-modkit build --loose <OUT_DIR> [--watch] <PACK_DIR>...
    etgold-modkit validate <PACK_DIR>...
    etgold-modkit terrain-preview [OPTIONS] --out <PATH.GLB> <PACK_DIR>
    etgold-modkit bake-nav --out <PATH.EGWNAV> <PACK_DIR_OR_EGW>
    etgold-modkit bake-bsp-nav [--out <PATH.EGWNAV>] [--cell-size <UNITS>] <MAP.BSP>
    etgold-modkit import-omnibot [--way <WAY>] [--goals <GM>] [--out <BOT.TOML>] [<INPUT>...]
    etgold-modkit init-world [--force] <DIR>

ARGS:
    <PACK_DIR>...       Pack directories, each holding a pack.toml and a src/ tree (classic
                        [[model]] or [world] packs), or a built-in ETGold World directory
                        (maps/ironvalley)

OPTIONS:
    -o, --out <PATH>    Output directory (for 'build'), .glb (for 'terrain-preview'), .egwnav
                        file (for 'bake-nav' / 'bake-bsp-nav'; defaults to <MAP>.egwnav for
                        'bake-bsp-nav'), or .bot.toml file (for 'import-omnibot')
    --way <PATH.WAY>    Omni-Bot .way waypoint file for 'import-omnibot'
    --goals <PATH.GM>   Omni-Bot <map>_goals.gm file for 'import-omnibot'
    --loose <OUT_DIR>   Write compiled files directly into <OUT_DIR> without ZIP compression
    -w, --watch         Poll for edits and incrementally rebuild (requires --loose)
    -r, --resolution <N>
                        Max vertices per tile axis for 'terrain-preview' (default 129, 2..=1025)
    -c, --cell-size <N> Horizontal rasterization cell spacing in Quake units for 'bake-bsp-nav'
                        (default 24, 8..=256)
    -f, --force         Allow 'init-world' to write into a non-empty directory
    -h, --help          Print this help
    -V, --version       Print the version

Diagnostics and budget reports go to stderr (RUST_LOG controls verbosity); written paths go to
stdout. See mods/README.md and docs/modding/world-authoring.md for the pack.toml reference.";

/// Parsed CLI command.
#[derive(Debug, PartialEq)]
enum Command {
    Build {
        packs: Vec<PathBuf>,
        out: PathBuf,
    },
    BuildLoose {
        packs: Vec<PathBuf>,
        out: PathBuf,
        watch: bool,
    },
    Validate {
        packs: Vec<PathBuf>,
    },
    TerrainPreview {
        pack: PathBuf,
        out: PathBuf,
        resolution: Option<u32>,
    },
    BakeNav {
        pack: PathBuf,
        out: PathBuf,
    },
    BakeBspNav {
        bsp: PathBuf,
        out: Option<PathBuf>,
        cell_size: Option<f32>,
    },
    ImportOmnibot {
        way: Option<PathBuf>,
        goals: Option<PathBuf>,
        out: Option<PathBuf>,
    },
    InitWorld {
        dir: PathBuf,
        force: bool,
    },
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cmd = match parse_args(std::env::args_os().skip(1).collect()) {
        Ok(Some(cmd)) => cmd,
        Ok(None) => return ExitCode::SUCCESS,
        Err(message) => {
            tracing::error!("{message}");
            eprintln!("\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match cmd {
        Command::Build { packs, out } => {
            for pack in &packs {
                let built = if pack.join(etgold_modkit::MANIFEST_FILE).exists() {
                    None
                } else {
                    etgold_modkit::world::build_builtin_world(pack, &out)
                };
                match built.unwrap_or_else(|| etgold_modkit::build_pack(pack, &out)) {
                    Ok(report) => println!("{}", report.pk3.display()),
                    Err(err) => {
                        tracing::error!(pack = %pack.display(), "{err}");
                        return ExitCode::FAILURE;
                    }
                }
            }
        }
        Command::BuildLoose { packs, out, watch } => {
            if watch {
                let interval = etgold_modkit::loose::DEFAULT_WATCH_POLL_INTERVAL;
                if let Err(err) = etgold_modkit::watch_packs_loose(&packs, &out, interval) {
                    tracing::error!("{err}");
                    return ExitCode::FAILURE;
                }
            } else {
                for pack in &packs {
                    match etgold_modkit::build_pack_loose(pack, &out) {
                        Ok(report) => {
                            tracing::info!(
                                pack = %pack.display(),
                                written = report.written,
                                skipped = report.skipped,
                                "wrote loose directory"
                            );
                            if let Some(budget) = &report.world_budget {
                                eprintln!("{budget}");
                            }
                            println!("{}", report.out_dir.display());
                        }
                        Err(err) => {
                            tracing::error!(pack = %pack.display(), "{err}");
                            return ExitCode::FAILURE;
                        }
                    }
                }
            }
        }
        Command::Validate { packs } => {
            for pack in &packs {
                match etgold_modkit::validate_pack_report(pack) {
                    Ok(report) => {
                        tracing::info!(
                            pack = report.manifest.pack.name,
                            version = report.manifest.pack.version,
                            world = report.manifest.world.is_some(),
                            "manifest and assets valid"
                        );
                        if let Some(budget) = &report.world_budget {
                            eprintln!("{budget}");
                        }
                        println!("{}", pack.display());
                    }
                    Err(err) => {
                        tracing::error!(pack = %pack.display(), "{err}");
                        return ExitCode::FAILURE;
                    }
                }
            }
        }
        Command::TerrainPreview {
            pack,
            out,
            resolution,
        } => match etgold_modkit::build_terrain_preview_for_pack(&pack, &out, resolution) {
            Ok(written) => println!("{}", written.display()),
            Err(err) => {
                tracing::error!(pack = %pack.display(), "{err}");
                return ExitCode::FAILURE;
            }
        },
        Command::BakeNav { pack, out } => match etgold_modkit::bake_nav_for_pack(&pack, &out) {
            Ok(report) => {
                tracing::info!(
                    map = report.map_name,
                    tiles = report.tile_count,
                    polys = report.poly_count,
                    links = report.link_count,
                    cross_tile = report.cross_tile_link_count,
                    offmesh = report.offmesh_link_count,
                    bytes = report.byte_size,
                    "baked navmesh"
                );
                println!("{}", report.out_path.display());
            }
            Err(err) => {
                tracing::error!(pack = %pack.display(), "{err}");
                return ExitCode::FAILURE;
            }
        },
        Command::BakeBspNav {
            bsp,
            out,
            cell_size,
        } => {
            let mut cfg = etgold_modkit::NavBakeConfig::for_bsp();
            if let Some(cs) = cell_size {
                cfg.cell_size = cs;
            }
            match etgold_modkit::navmesh::bake_bsp_nav_file(&bsp, out.as_deref(), &cfg) {
                Ok((report, stats)) => {
                    tracing::info!(
                        map = report.map_name,
                        tiles = report.tile_count,
                        polys = report.poly_count,
                        links = report.link_count,
                        cross_tile = report.cross_tile_link_count,
                        offmesh = report.offmesh_link_count,
                        outdoor = stats.outdoor_polys,
                        mineable = stats.mineable_polys,
                        crouch = stats.crouch_polys,
                        prone = stats.prone_polys,
                        water = stats.water_polys,
                        stairs = stats.stair_polys,
                        doorways = stats.doorway_polys,
                        gates = stats.distinct_dynamic_gates,
                        ladders = stats.ladder_links,
                        bytes = report.byte_size,
                        "baked and validated IBSP v47 navmesh"
                    );
                    println!("{}", report.out_path.display());
                }
                Err(err) => {
                    tracing::error!(bsp = %bsp.display(), "{err}");
                    return ExitCode::FAILURE;
                }
            }
        }
        Command::ImportOmnibot { way, goals, out } => {
            match etgold_modkit::import_omnibot_files(
                way.as_deref(),
                goals.as_deref(),
                out.as_deref(),
            ) {
                Ok(report) => {
                    tracing::info!(
                        map = report.map_name,
                        spots = report.spot_count,
                        routes = report.route_count,
                        waypoints = report.way_waypoint_count,
                        way_links = report.way_link_count,
                        way_gates = report.way_gate_count,
                        "imported Omni-Bot assets to .bot.toml"
                    );
                    println!("{}", report.out_path.display());
                }
                Err(err) => {
                    tracing::error!("{err}");
                    return ExitCode::FAILURE;
                }
            }
        }
        Command::InitWorld { dir, force } => match etgold_modkit::init_world(&dir, force) {
            Ok(report) => {
                tracing::info!(
                    map = report.map_name,
                    files = report.created.len(),
                    "scaffolded starter world pack"
                );
                println!("{}", report.dir.display());
            }
            Err(err) => {
                tracing::error!(dir = %dir.display(), "{err}");
                return ExitCode::FAILURE;
            }
        },
    }
    ExitCode::SUCCESS
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Subcommand {
    Build,
    Validate,
    TerrainPreview,
    BakeNav,
    BakeBspNav,
    ImportOmnibot,
    InitWorld,
}

fn parse_cell_size(raw: &str) -> Result<f32, String> {
    let val: f32 = raw
        .parse()
        .map_err(|_| format!("invalid --cell-size '{raw}' (expected number in 8..=256)"))?;
    if !val.is_finite() || !(8.0..=256.0).contains(&val) {
        return Err(format!("--cell-size {val} must be finite and in 8..=256"));
    }
    Ok(val)
}

fn parse_resolution(raw: &str) -> Result<u32, String> {
    let val: u32 = raw
        .parse()
        .map_err(|_| format!("invalid --resolution '{raw}' (expected integer 2..=1025)"))?;
    let max_res = etgold_modkit::trenchbroom::MAX_PREVIEW_RESOLUTION;
    if !(2..=max_res).contains(&val) {
        return Err(format!("--resolution {val} must be in 2..={max_res}"));
    }
    Ok(val)
}

/// Parses the command line; `Ok(None)` means help or version was printed.
fn parse_args(args: Vec<OsString>) -> Result<Option<Command>, String> {
    let mut args = args.into_iter().peekable();
    let command = args.next().ok_or(
        "missing command (expected 'build', 'validate', 'terrain-preview', 'bake-nav', \
         'bake-bsp-nav', 'import-omnibot', or 'init-world')",
    )?;
    let subcommand = match command.to_string_lossy().as_ref() {
        "build" => Subcommand::Build,
        "validate" => Subcommand::Validate,
        "terrain-preview" => Subcommand::TerrainPreview,
        "bake-nav" => Subcommand::BakeNav,
        "bake-bsp-nav" => Subcommand::BakeBspNav,
        "import-omnibot" => Subcommand::ImportOmnibot,
        "init-world" => Subcommand::InitWorld,
        "-h" | "--help" | "help" => {
            println!("{USAGE}");
            return Ok(None);
        }
        "-V" | "--version" => {
            println!("etgold-modkit {}", env!("CARGO_PKG_VERSION"));
            return Ok(None);
        }
        other => {
            return Err(format!(
                "unknown command '{other}' (expected 'build', 'validate', 'terrain-preview', \
                 'bake-nav', 'bake-bsp-nav', 'import-omnibot', or 'init-world')"
            ));
        }
    };
    let allows_out = matches!(
        subcommand,
        Subcommand::Build
            | Subcommand::TerrainPreview
            | Subcommand::BakeNav
            | Subcommand::BakeBspNav
            | Subcommand::ImportOmnibot
    );
    let allows_res = subcommand == Subcommand::TerrainPreview;
    let allows_cell_size = subcommand == Subcommand::BakeBspNav;
    let allows_omnibot = subcommand == Subcommand::ImportOmnibot;
    let allows_loose = subcommand == Subcommand::Build;
    let allows_force = subcommand == Subcommand::InitWorld;
    let mut packs = Vec::new();
    let mut out = None;
    let mut way = None;
    let mut goals = None;
    let mut loose = false;
    let mut loose_arg: Option<PathBuf> = None;
    let mut watch = false;
    let mut force = false;
    let mut resolution = None;
    let mut cell_size = None;
    let mut only_packs = false;
    while let Some(arg) = args.next() {
        let text = arg.to_string_lossy().into_owned();
        if only_packs || !text.starts_with('-') {
            packs.push(PathBuf::from(arg));
            continue;
        }
        match text.split_once('=') {
            Some(("--out", value)) if allows_out => out = Some(PathBuf::from(value)),
            Some(("--way", value)) if allows_omnibot => way = Some(PathBuf::from(value)),
            Some(("--goals", value)) if allows_omnibot => goals = Some(PathBuf::from(value)),
            Some(("--loose", value)) if allows_loose => {
                loose = true;
                out = Some(PathBuf::from(value));
            }
            Some(("--resolution", value)) if allows_res => {
                resolution = Some(parse_resolution(value)?);
            }
            Some(("--cell-size", value)) if allows_cell_size => {
                cell_size = Some(parse_cell_size(value)?);
            }
            _ => match text.as_str() {
                "--" => only_packs = true,
                "-o" | "--out" if allows_out => {
                    out = Some(PathBuf::from(args.next().ok_or("--out needs a value")?));
                }
                "--way" if allows_omnibot => {
                    way = Some(PathBuf::from(args.next().ok_or("--way needs a value")?));
                }
                "--goals" if allows_omnibot => {
                    goals = Some(PathBuf::from(args.next().ok_or("--goals needs a value")?));
                }
                "--loose" if allows_loose => {
                    loose = true;
                    if out.is_none()
                        && loose_arg.is_none()
                        && args
                            .peek()
                            .is_some_and(|next| !next.to_string_lossy().starts_with('-'))
                        && let Some(val) = args.next()
                    {
                        loose_arg = Some(PathBuf::from(val));
                    }
                }
                "-w" | "--watch" if allows_loose => watch = true,
                "-f" | "--force" if allows_force => force = true,
                "-r" | "--resolution" if allows_res => {
                    let raw = args
                        .next()
                        .ok_or("--resolution needs a value")?
                        .to_string_lossy()
                        .into_owned();
                    resolution = Some(parse_resolution(&raw)?);
                }
                "-c" | "--cell-size" if allows_cell_size => {
                    let raw = args
                        .next()
                        .ok_or("--cell-size needs a value")?
                        .to_string_lossy()
                        .into_owned();
                    cell_size = Some(parse_cell_size(&raw)?);
                }
                "-h" | "--help" => {
                    println!("{USAGE}");
                    return Ok(None);
                }
                other => return Err(format!("unknown option '{other}'")),
            },
        }
    }
    match subcommand {
        Subcommand::Validate => {
            if packs.is_empty() {
                return Err("no pack directory given".to_owned());
            }
            Ok(Some(Command::Validate { packs }))
        }
        Subcommand::Build => {
            if watch && !loose {
                return Err("--watch requires --loose".to_owned());
            }
            if loose {
                let resolved_out = if let Some(explicit_out) = out {
                    if let Some(arg) = loose_arg {
                        packs.insert(0, arg);
                    }
                    explicit_out
                } else if let Some(arg) = loose_arg {
                    arg
                } else if packs.len() >= 2 {
                    packs.remove(0)
                } else {
                    return Err("missing --loose <OUT_DIR> and <PACK_DIR>".to_owned());
                };
                if packs.is_empty() {
                    return Err("no pack directory given".to_owned());
                }
                Ok(Some(Command::BuildLoose {
                    packs,
                    out: resolved_out,
                    watch,
                }))
            } else {
                if packs.is_empty() {
                    return Err("no pack directory given".to_owned());
                }
                let out = out.ok_or("missing --out <DIR>")?;
                Ok(Some(Command::Build { packs, out }))
            }
        }
        Subcommand::TerrainPreview => {
            if packs.is_empty() {
                return Err("no pack directory given".to_owned());
            }
            if packs.len() != 1 {
                return Err("terrain-preview takes exactly one pack directory".to_owned());
            }
            let out = out.ok_or("missing --out <PATH.GLB>")?;
            let pack = packs.into_iter().next().ok_or("no pack directory given")?;
            Ok(Some(Command::TerrainPreview {
                pack,
                out,
                resolution,
            }))
        }
        Subcommand::BakeNav => {
            if packs.is_empty() {
                return Err("no pack directory or .egw file given".to_owned());
            }
            if packs.len() != 1 {
                return Err("bake-nav takes exactly one pack directory or .egw file".to_owned());
            }
            let out = out.ok_or("missing --out <PATH.EGWNAV>")?;
            let pack = packs
                .into_iter()
                .next()
                .ok_or("no pack directory or .egw file given")?;
            Ok(Some(Command::BakeNav { pack, out }))
        }
        Subcommand::BakeBspNav => {
            if packs.is_empty() {
                return Err("no .bsp map file given".to_owned());
            }
            if packs.len() != 1 {
                return Err("bake-bsp-nav takes exactly one .bsp map file".to_owned());
            }
            let bsp = packs.into_iter().next().ok_or("no .bsp map file given")?;
            Ok(Some(Command::BakeBspNav {
                bsp,
                out,
                cell_size,
            }))
        }
        Subcommand::ImportOmnibot => {
            for p in packs {
                let ext = p
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_ascii_lowercase);
                match ext.as_deref() {
                    Some("way") => {
                        if way.is_some() {
                            return Err("import-omnibot accepts at most one .way file".to_owned());
                        }
                        way = Some(p);
                    }
                    Some("gm") => {
                        if goals.is_some() {
                            return Err(
                                "import-omnibot accepts at most one _goals.gm file".to_owned()
                            );
                        }
                        goals = Some(p);
                    }
                    _ => {
                        return Err(format!(
                            "unrecognized import-omnibot input '{}' (expected .way or .gm)",
                            p.display()
                        ));
                    }
                }
            }
            if way.is_none() && goals.is_none() {
                return Err(
                    "import-omnibot requires at least one --way <MAP.WAY> or --goals \
                     <MAP_GOALS.GM> input"
                        .to_owned(),
                );
            }
            Ok(Some(Command::ImportOmnibot { way, goals, out }))
        }
        Subcommand::InitWorld => {
            if packs.is_empty() {
                return Err("init-world requires a target directory".to_owned());
            }
            if packs.len() != 1 {
                return Err("init-world takes exactly one target directory".to_owned());
            }
            let dir = packs
                .into_iter()
                .next()
                .ok_or("init-world requires a target directory")?;
            Ok(Some(Command::InitWorld { dir, force }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os_args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn parses_build_and_validate_commands() {
        assert_eq!(
            parse_args(os_args(&["build", "maps/my_world", "--out", "dist"])).expect("build"),
            Some(Command::Build {
                packs: vec![PathBuf::from("maps/my_world")],
                out: PathBuf::from("dist"),
            })
        );
        assert_eq!(
            parse_args(os_args(&["validate", "a", "b"])).expect("validate"),
            Some(Command::Validate {
                packs: vec![PathBuf::from("a"), PathBuf::from("b")],
            })
        );
        assert!(parse_args(os_args(&["validate", "--out", "dist", "maps/my_world"])).is_err());
        assert!(parse_args(os_args(&["validate"])).is_err());
        assert!(parse_args(os_args(&["build", "maps/my_world"])).is_err());
    }

    #[test]
    fn parses_terrain_preview_command_and_options() {
        let basic = os_args(&["terrain-preview", "maps/my_world", "--out", "preview.glb"]);
        assert_eq!(
            parse_args(basic).expect("terrain-preview"),
            Some(Command::TerrainPreview {
                pack: PathBuf::from("maps/my_world"),
                out: PathBuf::from("preview.glb"),
                resolution: None,
            })
        );
        let with_eq = os_args(&[
            "terrain-preview",
            "--out=out/terrain.glb",
            "--resolution=65",
            "maps/my_world",
        ]);
        assert_eq!(
            parse_args(with_eq).expect("terrain-preview with resolution"),
            Some(Command::TerrainPreview {
                pack: PathBuf::from("maps/my_world"),
                out: PathBuf::from("out/terrain.glb"),
                resolution: Some(65),
            })
        );
        let short = os_args(&[
            "terrain-preview",
            "-o",
            "out.glb",
            "-r",
            "129",
            "maps/my_world",
        ]);
        assert_eq!(
            parse_args(short).expect("short flags"),
            Some(Command::TerrainPreview {
                pack: PathBuf::from("maps/my_world"),
                out: PathBuf::from("out.glb"),
                resolution: Some(129),
            })
        );
        assert!(parse_args(os_args(&["terrain-preview", "maps/my_world"])).is_err());
        let two_packs = os_args(&["terrain-preview", "--out", "p.glb", "maps/a", "maps/b"]);
        assert!(parse_args(two_packs).is_err());
        let bad_res = os_args(&[
            "terrain-preview",
            "--out",
            "p.glb",
            "--resolution",
            "1",
            "maps/a",
        ]);
        assert!(parse_args(bad_res).is_err());
        let build_res = os_args(&["build", "--out", "dist", "--resolution", "65", "maps/a"]);
        assert!(parse_args(build_res).is_err());
    }

    #[test]
    fn parses_init_world_and_loose_watch_commands() {
        assert_eq!(
            parse_args(os_args(&["init-world", "maps/my_map"])).expect("init-world"),
            Some(Command::InitWorld {
                dir: PathBuf::from("maps/my_map"),
                force: false,
            })
        );
        let init_force = os_args(&["init-world", "--force", "maps/my_map"]);
        assert_eq!(
            parse_args(init_force).expect("init-world force"),
            Some(Command::InitWorld {
                dir: PathBuf::from("maps/my_map"),
                force: true,
            })
        );
        assert!(parse_args(os_args(&["init-world"])).is_err());
        assert!(parse_args(os_args(&["init-world", "a", "b"])).is_err());

        let loose_basic = os_args(&["build", "--loose", "out/etmain", "maps/my_map"]);
        assert_eq!(
            parse_args(loose_basic).expect("build --loose"),
            Some(Command::BuildLoose {
                packs: vec![PathBuf::from("maps/my_map")],
                out: PathBuf::from("out/etmain"),
                watch: false,
            })
        );
        let loose_watch = os_args(&["build", "--loose", "out/etmain", "--watch", "maps/my_map"]);
        assert_eq!(
            parse_args(loose_watch).expect("build --loose --watch"),
            Some(Command::BuildLoose {
                packs: vec![PathBuf::from("maps/my_map")],
                out: PathBuf::from("out/etmain"),
                watch: true,
            })
        );
        let loose_eq = os_args(&["build", "--loose=out/etmain", "-w", "maps/a", "maps/b"]);
        assert_eq!(
            parse_args(loose_eq).expect("build --loose= -w"),
            Some(Command::BuildLoose {
                packs: vec![PathBuf::from("maps/a"), PathBuf::from("maps/b")],
                out: PathBuf::from("out/etmain"),
                watch: true,
            })
        );
        let loose_with_out = os_args(&["build", "--loose", "--out", "out/etmain", "maps/my_map"]);
        assert_eq!(
            parse_args(loose_with_out).expect("build --loose --out"),
            Some(Command::BuildLoose {
                packs: vec![PathBuf::from("maps/my_map")],
                out: PathBuf::from("out/etmain"),
                watch: false,
            })
        );
        let watch_no_loose = os_args(&["build", "--watch", "--out", "dist", "maps/my_map"]);
        assert!(parse_args(watch_no_loose).is_err());
        assert!(parse_args(os_args(&["build", "--loose", "out/etmain"])).is_err());
    }

    #[test]
    fn parses_bake_nav_command() {
        let basic = os_args(&["bake-nav", "maps/ironvalley", "--out", "ironvalley.egwnav"]);
        assert_eq!(
            parse_args(basic).expect("bake-nav"),
            Some(Command::BakeNav {
                pack: PathBuf::from("maps/ironvalley"),
                out: PathBuf::from("ironvalley.egwnav"),
            })
        );
        let short = os_args(&["bake-nav", "-o", "out.egwnav", "maps/my_world"]);
        assert_eq!(
            parse_args(short).expect("bake-nav short"),
            Some(Command::BakeNav {
                pack: PathBuf::from("maps/my_world"),
                out: PathBuf::from("out.egwnav"),
            })
        );
        let eq = os_args(&["bake-nav", "--out=out/map.egwnav", "maps/my_world.egw"]);
        assert_eq!(
            parse_args(eq).expect("bake-nav eq"),
            Some(Command::BakeNav {
                pack: PathBuf::from("maps/my_world.egw"),
                out: PathBuf::from("out/map.egwnav"),
            })
        );
        assert!(parse_args(os_args(&["bake-nav", "maps/ironvalley"])).is_err());
        assert!(parse_args(os_args(&["bake-nav", "--out", "a.egwnav"])).is_err());
        let two = os_args(&["bake-nav", "--out", "a.egwnav", "maps/a", "maps/b"]);
        assert!(parse_args(two).is_err());
        let bad_flag = os_args(&[
            "bake-nav",
            "--out",
            "a.egwnav",
            "--resolution",
            "65",
            "maps/a",
        ]);
        assert!(parse_args(bad_flag).is_err());
    }

    #[test]
    fn parses_bake_bsp_nav_command() {
        let default_out = os_args(&["bake-bsp-nav", "maps/oasis.bsp"]);
        assert_eq!(
            parse_args(default_out).expect("bake-bsp-nav default out"),
            Some(Command::BakeBspNav {
                bsp: PathBuf::from("maps/oasis.bsp"),
                out: None,
                cell_size: None,
            })
        );
        let explicit = os_args(&[
            "bake-bsp-nav",
            "--out",
            "out/oasis.egwnav",
            "--cell-size",
            "32",
            "maps/oasis.bsp",
        ]);
        assert_eq!(
            parse_args(explicit).expect("bake-bsp-nav explicit"),
            Some(Command::BakeBspNav {
                bsp: PathBuf::from("maps/oasis.bsp"),
                out: Some(PathBuf::from("out/oasis.egwnav")),
                cell_size: Some(32.0),
            })
        );
        let eq = os_args(&[
            "bake-bsp-nav",
            "--out=out/goldrush.egwnav",
            "--cell-size=24",
            "maps/goldrush.bsp",
        ]);
        assert_eq!(
            parse_args(eq).expect("bake-bsp-nav eq"),
            Some(Command::BakeBspNav {
                bsp: PathBuf::from("maps/goldrush.bsp"),
                out: Some(PathBuf::from("out/goldrush.egwnav")),
                cell_size: Some(24.0),
            })
        );
        assert!(parse_args(os_args(&["bake-bsp-nav"])).is_err());
        assert!(parse_args(os_args(&["bake-bsp-nav", "a.bsp", "b.bsp"])).is_err());
        assert!(parse_args(os_args(&["bake-bsp-nav", "--cell-size", "2", "a.bsp"])).is_err());
        assert!(parse_args(os_args(&["bake-bsp-nav", "--resolution", "65", "a.bsp"])).is_err());
    }

    #[test]
    fn parses_import_omnibot_command() {
        let positional = os_args(&[
            "import-omnibot",
            "maps/oasis.way",
            "maps/oasis_goals.gm",
            "--out",
            "oasis.bot.toml",
        ]);
        assert_eq!(
            parse_args(positional).expect("import-omnibot positional"),
            Some(Command::ImportOmnibot {
                way: Some(PathBuf::from("maps/oasis.way")),
                goals: Some(PathBuf::from("maps/oasis_goals.gm")),
                out: Some(PathBuf::from("oasis.bot.toml")),
            })
        );
        let flagged = os_args(&[
            "import-omnibot",
            "--way=oasis.way",
            "--goals",
            "oasis_goals.gm",
        ]);
        assert_eq!(
            parse_args(flagged).expect("import-omnibot flagged"),
            Some(Command::ImportOmnibot {
                way: Some(PathBuf::from("oasis.way")),
                goals: Some(PathBuf::from("oasis_goals.gm")),
                out: None,
            })
        );
        assert!(parse_args(os_args(&["import-omnibot"])).is_err());
        assert!(parse_args(os_args(&["import-omnibot", "maps/oasis.bsp"])).is_err());
        assert!(parse_args(os_args(&["import-omnibot", "a.way", "b.way"])).is_err());
    }
}
