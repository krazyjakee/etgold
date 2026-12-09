//! `etgold-bridge32` out-of-process native module worker binary (#247).

use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use etgold_bridge32::{SandboxConfig, WorkerConfig, run_stdio_worker};

fn parse_args() -> Result<WorkerConfig, String> {
    let mut cfg = WorkerConfig {
        mod_name: "etmain".to_owned(),
        ..WorkerConfig::default()
    };
    let mut enable_sandbox = false;
    let mut work_dir: Option<PathBuf> = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--mod" => {
                cfg.mod_name = args
                    .next()
                    .ok_or_else(|| "--mod requires a value".to_owned())?;
            }
            "--module" => {
                let p = args
                    .next()
                    .ok_or_else(|| "--module requires a path".to_owned())?;
                cfg.module_path = Some(PathBuf::from(p));
            }
            "--expect-sha256" => {
                cfg.module_sha256 = Some(
                    args.next()
                        .ok_or_else(|| "--expect-sha256 requires a digest".to_owned())?,
                );
            }
            "--work-dir" => {
                let p = args
                    .next()
                    .ok_or_else(|| "--work-dir requires a path".to_owned())?;
                work_dir = Some(PathBuf::from(p));
            }
            "--sandbox" => {
                enable_sandbox = true;
            }
            other => return Err(format!("unknown argument '{other}'")),
        }
    }

    if enable_sandbox || work_dir.is_some() {
        cfg.sandbox = Some(SandboxConfig {
            work_dir,
            no_new_privs: enable_sandbox,
            disable_core_dumps: enable_sandbox,
            max_memory_bytes: None,
        });
    }
    Ok(cfg)
}

/// Diagnostics go to stderr, which the host reads and logs; stdout carries IPC frames only.
fn report_error(err: &dyn std::fmt::Display) {
    let _ = writeln!(io::stderr(), "etgold-bridge32: {err}");
}

fn main() -> ExitCode {
    let cfg = match parse_args() {
        Ok(cfg) => cfg,
        Err(err) => {
            report_error(&err);
            return ExitCode::from(2);
        }
    };
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();
    if let Err(err) = run_stdio_worker(&cfg, &mut reader, &mut writer) {
        report_error(&err);
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
