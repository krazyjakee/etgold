//! `etgold-modkit` command-line interface.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "\
etgold-modkit - build ETGold mod packs into .pk3 files

USAGE:
    etgold-modkit build [OPTIONS] --out <DIR> <PACK_DIR>...

ARGS:
    <PACK_DIR>...       Pack directories, each holding a pack.toml and a src/ tree, or a
                        built-in ETGold World map directory (maps/tank_arena -> tank_arena.pk3)

OPTIONS:
    -o, --out <DIR>     Output directory; each pack becomes <DIR>/<name>_v<version>.pk3
    -h, --help          Print this help
    -V, --version       Print the version

Diagnostics go to stderr (RUST_LOG controls verbosity); the written pk3 paths go to stdout.
See mods/README.md for the pack.toml reference.";

/// Parsed `build` command.
struct BuildArgs {
    packs: Vec<PathBuf>,
    out: PathBuf,
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args = match parse_args(std::env::args_os().skip(1).collect()) {
        Ok(Some(args)) => args,
        Ok(None) => return ExitCode::SUCCESS,
        Err(message) => {
            tracing::error!("{message}");
            eprintln!("\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    for pack in &args.packs {
        let built = if pack.join(etgold_modkit::MANIFEST_FILE).exists() {
            None
        } else {
            etgold_modkit::world::build_builtin_world(pack, &args.out)
        };
        match built.unwrap_or_else(|| etgold_modkit::build_pack(pack, &args.out)) {
            Ok(report) => println!("{}", report.pk3.display()),
            Err(err) => {
                tracing::error!(pack = %pack.display(), "{err}");
                return ExitCode::FAILURE;
            }
        }
    }
    ExitCode::SUCCESS
}

/// Parses the command line; `Ok(None)` means help or version was printed.
fn parse_args(args: Vec<OsString>) -> Result<Option<BuildArgs>, String> {
    let mut args = args.into_iter();
    let command = args.next().ok_or("missing command (expected 'build')")?;
    match command.to_string_lossy().as_ref() {
        "build" => {}
        "-h" | "--help" | "help" => {
            println!("{USAGE}");
            return Ok(None);
        }
        "-V" | "--version" => {
            println!("etgold-modkit {}", env!("CARGO_PKG_VERSION"));
            return Ok(None);
        }
        other => return Err(format!("unknown command '{other}' (expected 'build')")),
    }
    let mut packs = Vec::new();
    let mut out = None;
    let mut only_packs = false;
    while let Some(arg) = args.next() {
        let text = arg.to_string_lossy().into_owned();
        if only_packs || !text.starts_with('-') {
            packs.push(PathBuf::from(arg));
            continue;
        }
        match text.split_once('=') {
            Some(("--out", value)) => out = Some(PathBuf::from(value)),
            _ => match text.as_str() {
                "--" => only_packs = true,
                "-o" | "--out" => {
                    out = Some(PathBuf::from(args.next().ok_or("--out needs a value")?));
                }
                "-h" | "--help" => {
                    println!("{USAGE}");
                    return Ok(None);
                }
                other => return Err(format!("unknown option '{other}'")),
            },
        }
    }
    let out = out.ok_or("missing --out <DIR>")?;
    if packs.is_empty() {
        return Err("no pack directory given".to_owned());
    }
    Ok(Some(BuildArgs { packs, out }))
}
