//! `etgold-modkit` command-line interface.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "\
etgold-modkit - build and validate ETGold mod packs and world packs

USAGE:
    etgold-modkit build [OPTIONS] --out <DIR> <PACK_DIR>...
    etgold-modkit validate <PACK_DIR>...
    etgold-modkit terrain-preview [OPTIONS] --out <PATH.GLB> <PACK_DIR>

ARGS:
    <PACK_DIR>...       Pack directories, each holding a pack.toml and a src/ tree (classic
                        [[model]] or [world] packs), or a built-in ETGold World directory
                        (maps/tank_arena, maps/iron_valley)

OPTIONS:
    -o, --out <PATH>    Output directory (for 'build') or output .glb file (for 'terrain-preview')
    -r, --resolution <N>
                        Max vertices per tile axis for 'terrain-preview' (default 129, 2..=1025)
    -h, --help          Print this help
    -V, --version       Print the version

Diagnostics go to stderr (RUST_LOG controls verbosity); written pk3 / preview / validated paths go
to stdout. See mods/README.md for the pack.toml reference.";

/// Parsed CLI command.
#[derive(Debug, PartialEq, Eq)]
enum Command {
    Build {
        packs: Vec<PathBuf>,
        out: PathBuf,
    },
    Validate {
        packs: Vec<PathBuf>,
    },
    TerrainPreview {
        pack: PathBuf,
        out: PathBuf,
        resolution: Option<u32>,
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
        Command::Validate { packs } => {
            for pack in &packs {
                match etgold_modkit::validate_pack(pack) {
                    Ok(manifest) => {
                        tracing::info!(
                            pack = manifest.pack.name,
                            version = manifest.pack.version,
                            world = manifest.world.is_some(),
                            "manifest and assets valid"
                        );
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
    }
    ExitCode::SUCCESS
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Subcommand {
    Build,
    Validate,
    TerrainPreview,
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
    let mut args = args.into_iter();
    let command = args
        .next()
        .ok_or("missing command (expected 'build', 'validate', or 'terrain-preview')")?;
    let subcommand = match command.to_string_lossy().as_ref() {
        "build" => Subcommand::Build,
        "validate" => Subcommand::Validate,
        "terrain-preview" => Subcommand::TerrainPreview,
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
                "unknown command '{other}' (expected 'build', 'validate', or 'terrain-preview')"
            ));
        }
    };
    let allows_out = subcommand != Subcommand::Validate;
    let allows_res = subcommand == Subcommand::TerrainPreview;
    let mut packs = Vec::new();
    let mut out = None;
    let mut resolution = None;
    let mut only_packs = false;
    while let Some(arg) = args.next() {
        let text = arg.to_string_lossy().into_owned();
        if only_packs || !text.starts_with('-') {
            packs.push(PathBuf::from(arg));
            continue;
        }
        match text.split_once('=') {
            Some(("--out", value)) if allows_out => out = Some(PathBuf::from(value)),
            Some(("--resolution", value)) if allows_res => {
                resolution = Some(parse_resolution(value)?);
            }
            _ => match text.as_str() {
                "--" => only_packs = true,
                "-o" | "--out" if allows_out => {
                    out = Some(PathBuf::from(args.next().ok_or("--out needs a value")?));
                }
                "-r" | "--resolution" if allows_res => {
                    let raw = args
                        .next()
                        .ok_or("--resolution needs a value")?
                        .to_string_lossy()
                        .into_owned();
                    resolution = Some(parse_resolution(&raw)?);
                }
                "-h" | "--help" => {
                    println!("{USAGE}");
                    return Ok(None);
                }
                other => return Err(format!("unknown option '{other}'")),
            },
        }
    }
    if packs.is_empty() {
        return Err("no pack directory given".to_owned());
    }
    match subcommand {
        Subcommand::Validate => Ok(Some(Command::Validate { packs })),
        Subcommand::Build => {
            let out = out.ok_or("missing --out <DIR>")?;
            Ok(Some(Command::Build { packs, out }))
        }
        Subcommand::TerrainPreview => {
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
}
