//! Strict `.dm_84` replay coverage audit (#112).
//!
//! ```text
//! cargo run -p etgold-cgame --example dm84_audit -- <demo.dm_84|dir>... [--strict]
//!     [--strict-coverage] [--dump-unknowns] [--et-dir DIR] [--profile auto|legacy|etmain]
//!     [--game auto|MOD] [--allow-missing FILE] [--min-duration-ms N] [--no-cgame]
//! ```
//!
//! `--profile` is the wire dialect the demo was recorded in (`auto` by default, detected from
//! the demo's gamestate via `DemoReader::detect_profile`). `--game` is the server's game
//! module, whose tables the wire values are checked against: `auto` (default) detects it from
//! the demo's `gamename` / `fs_game` like the client does; a mod name (`etmain`, `legacy`,
//! `etpro`, `jaymod`, `silent`, `nitmod`, `etjump`, `nq`) forces it.
//!
//! Exit status: `0` clean, `1` strict failures (unknown svc ops / EV_* / entityType_t / weapons /
//! means of death / CS indices, cgame errors, missing stock assets, or a demo shorter than
//! `--min-duration-ms`), `2` usage / IO errors. `ETGOLD_ET_DIR` (or `~/etlegacy`) enables asset
//! checks by default.

mod audit;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::ExitCode;

use audit::{AuditOptions, audit_demo_file};
use etgold_cgame::GameProfile;
use etgold_net::ProtocolProfile;

fn usage() -> ExitCode {
    eprintln!(
        "usage: dm84_audit <demo.dm_84|dir>... [--strict] [--strict-coverage] [--dump-unknowns] \
         [--et-dir DIR] [--profile auto|legacy|etmain] [--game auto|MOD] [--allow-missing FILE] \
         [--min-duration-ms N] [--no-cgame]"
    );
    ExitCode::from(2)
}

fn collect_demos(path: PathBuf, out: &mut Vec<PathBuf>) {
    if path.is_dir() {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(&path)
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .collect();
        entries.sort();
        for p in entries {
            collect_demos(p, out);
        }
    } else if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("dm_84"))
    {
        out.push(path);
    }
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let mut demos = Vec::new();
    let mut strict = false;
    let mut strict_coverage = false;
    let mut min_duration_ms = 0;
    let mut opts = AuditOptions::auto();
    opts.et_dir = std::env::var("ETGOLD_ET_DIR")
        .map(PathBuf::from)
        .ok()
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .map(|h| PathBuf::from(h).join("etlegacy"))
        })
        .filter(|d| d.join("etmain").is_dir());
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--strict" => strict = true,
            "--strict-coverage" => {
                strict = true;
                strict_coverage = true;
            }
            "--no-cgame" => opts.run_cgame = false,
            "--dump-unknowns" => opts.dump_unknowns = true,
            "--et-dir" => match args.next() {
                Some(d) => opts.et_dir = Some(PathBuf::from(d)),
                None => return usage(),
            },
            "--profile" => match args.next().as_deref() {
                Some("auto") => opts.auto_profile = true,
                Some("legacy" | "etl") => {
                    opts.auto_profile = false;
                    opts.profile = ProtocolProfile::EtLegacy;
                }
                Some("etmain" | "260b" | "2.60b") => {
                    opts.auto_profile = false;
                    opts.profile = ProtocolProfile::Et260b;
                }
                _ => return usage(),
            },
            "--game" => match args.next().as_deref() {
                Some("auto") => opts.game = None,
                Some(name) => {
                    let game = GameProfile::detect(Some(name), None);
                    // `detect` falls back to `etmain` for names it does not know.
                    if game == GameProfile::Etmain && !name.eq_ignore_ascii_case("etmain") {
                        eprintln!("--game {name}: unknown game module");
                        return usage();
                    }
                    opts.game = Some(game);
                }
                None => return usage(),
            },
            "--allow-missing" => {
                let Some(file) = args.next() else {
                    return usage();
                };
                match std::fs::read_to_string(&file) {
                    Ok(text) => {
                        opts.allow_missing = text
                            .lines()
                            .map(|l| l.split('#').next().unwrap_or_default().trim())
                            .filter(|l| !l.is_empty())
                            .map(str::to_ascii_lowercase)
                            .collect::<BTreeSet<_>>();
                    }
                    Err(e) => {
                        eprintln!("--allow-missing {file}: {e}");
                        return ExitCode::from(2);
                    }
                }
            }
            "--min-duration-ms" => match args.next().and_then(|v| v.parse().ok()) {
                Some(v) => min_duration_ms = v,
                None => return usage(),
            },
            "-h" | "--help" => return usage(),
            flag if flag.starts_with("--") => return usage(),
            path => collect_demos(PathBuf::from(path), &mut demos),
        }
    }
    if demos.is_empty() {
        eprintln!("no .dm_84 demos given");
        return usage();
    }

    let mut failed = false;
    for demo in &demos {
        println!("==== {} ====", demo.display());
        let report = match audit_demo_file(demo, &opts) {
            Ok(r) => r,
            Err(e) => {
                println!("ERROR: {e}");
                failed = true;
                continue;
            }
        };
        print!("{}", report.render());
        let mut problems = report.unknown_failures();
        if strict_coverage {
            problems.extend(report.coverage_gaps());
        }
        if report.duration_ms < min_duration_ms {
            problems.push(format!(
                "demo covers {} ms < --min-duration-ms {min_duration_ms}",
                report.duration_ms
            ));
        }
        if strict && !problems.is_empty() {
            println!("STRICT FAIL ({} problems)", problems.len());
            failed = true;
        } else {
            println!(
                "{}",
                if problems.is_empty() {
                    "CLEAN"
                } else {
                    "PASS (non-strict)"
                }
            );
        }
    }
    if failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}
