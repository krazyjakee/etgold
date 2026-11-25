//! `etgold-mirror-pack` command-line interface.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use etgold_mirror_pack::{CompressMode, DenyList, LinkMode, PackOptions, pack};

const USAGE: &str = "\
etgold-mirror-pack - build a flat ETGold community .pk3 mirror

USAGE:
    etgold-mirror-pack [OPTIONS] --output <DIR> <INPUT>...

ARGS:
    <INPUT>...              Directories scanned recursively (<mod>/<name>.pk3 or flat), or
                            single .pk3 files

OPTIONS:
    -o, --output <DIR>      Output directory (<sha256>.pk3[.gz|.zst], index.tsv, index.tsv.gz)
        --compress <MODE>   none, gzip, zstd or auto (default): auto keeps the smaller of
                            gzip and zstd when it saves at least 5% over the raw .pk3
        --import-wrapped    Also accept .zip / .gz / .zst inputs holding a single .pk3
        --mode <MODE>       copy (default), hardlink or symlink (uncompressed objects only)
        --exclude <FILE>    Deny-list file: one <mod>/<name>.pk3, <name>.pk3 or SHA-256 per line
                            (repeatable; '#' starts a comment)
        --flat-mod <MOD>    Mod folder for .pk3 files directly inside an input (default: etmain)
        --prune             Delete objects that are no longer indexed (or stored differently)
    -h, --help              Print this help
    -V, --version           Print the version

Stock W:ET archives (pak0.pk3, pak1.pk3, pak2.pk3, mp_bin.pk3) are always excluded.
See docs/mirror-hosting.md for hosting instructions.";

fn main() -> ExitCode {
    let options = match parse_args(std::env::args_os().skip(1).collect()) {
        Ok(Some(options)) => options,
        Ok(None) => return ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match pack(&options) {
        Ok(report) => {
            for (path, reason) in &report.skipped {
                eprintln!("skipped {}: {reason}", path.display());
            }
            for (checksum, entries) in &report.collisions {
                eprintln!(
                    "warning: 32-bit checksum collision {:08x} ({} files kept):",
                    *checksum as u32,
                    entries.len()
                );
                for entry in entries {
                    eprintln!("    {}  {}", entry.sha256, entry.canonical_name);
                }
            }
            for sha in &report.pruned {
                println!("pruned {sha}.pk3");
            }
            println!(
                "{} index entries, {} new objects, {} reused, {} skipped; index {}",
                report.index.len(),
                report.added.len(),
                report.reused,
                report.skipped.len(),
                if report.index_changed {
                    "updated"
                } else {
                    "unchanged"
                }
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

/// Parses the command line; `Ok(None)` means help or version was printed.
fn parse_args(args: Vec<OsString>) -> Result<Option<PackOptions>, String> {
    let mut inputs = Vec::new();
    let mut output: Option<PathBuf> = None;
    let mut options = PackOptions::new(Vec::new(), PathBuf::new());
    options.compress = CompressMode::Auto;
    let mut args = args.into_iter();
    let mut only_inputs = false;
    while let Some(arg) = args.next() {
        let text = arg.to_string_lossy().into_owned();
        if only_inputs || !text.starts_with('-') || text == "-" {
            inputs.push(PathBuf::from(arg));
            continue;
        }
        let (flag, inline) = match text.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag.to_owned(), Some(value)),
            _ => (text.clone(), None),
        };
        let mut value = |name: &str| -> Result<OsString, String> {
            match inline {
                Some(v) => Ok(OsString::from(v)),
                None => args.next().ok_or_else(|| format!("{name} needs a value")),
            }
        };
        match flag.as_str() {
            "--" => only_inputs = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(None);
            }
            "-V" | "--version" => {
                println!("etgold-mirror-pack {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "-o" | "--output" => output = Some(PathBuf::from(value(&flag)?)),
            "--mode" => {
                options.mode = value(&flag)?.to_string_lossy().parse::<LinkMode>()?;
            }
            "--exclude" => {
                let path = PathBuf::from(value(&flag)?);
                let list = DenyList::load(&path)
                    .map_err(|err| format!("cannot read {}: {err}", path.display()))?;
                options.deny.extend(list);
            }
            "--flat-mod" => {
                options.flat_mod = value(&flag)?.to_string_lossy().into_owned();
            }
            "--compress" => {
                options.compress = value(&flag)?.to_string_lossy().parse::<CompressMode>()?;
            }
            "--import-wrapped" => options.import_wrapped = true,
            "--prune" => options.prune = true,
            other => return Err(format!("unknown option '{other}'")),
        }
    }
    options.output = output.ok_or("missing --output <DIR>")?;
    if inputs.is_empty() {
        return Err("no input directories given".to_owned());
    }
    options.inputs = inputs;
    Ok(Some(options))
}
