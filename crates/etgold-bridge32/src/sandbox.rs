//! OS-level process hardening applied inside `etgold-bridge32` before loading any third-party
//! or server-downloaded native module binary (#247).

use std::path::PathBuf;

/// Configuration for worker-side OS sandboxing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxConfig {
    /// Optional working directory to chdir into (typically `<fs_homepath>/<fs_game>`).
    pub work_dir: Option<PathBuf>,
    /// Set `PR_SET_NO_NEW_PRIVS` on Linux so the worker cannot escalate privileges.
    pub no_new_privs: bool,
    /// Disable core dumps (`RLIMIT_CORE = 0` on Unix) so process memory is never dumped to disk.
    pub disable_core_dumps: bool,
    /// Optional virtual address space ceiling in bytes (`RLIMIT_AS` on Linux).
    pub max_memory_bytes: Option<u64>,
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            work_dir: None,
            no_new_privs: true,
            disable_core_dumps: true,
            max_memory_bytes: None,
        }
    }
}

/// Summary of sandbox protections successfully applied to the worker process.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SandboxReport {
    /// Whether `PR_SET_NO_NEW_PRIVS` was enabled.
    pub no_new_privs_applied: bool,
    /// Whether `RLIMIT_CORE = 0` was applied.
    pub core_dumps_disabled: bool,
    /// Whether `RLIMIT_AS` was applied.
    pub memory_limit_applied: bool,
    /// Whether working directory confinement was applied.
    pub work_dir_applied: bool,
}

#[cfg(target_os = "linux")]
mod linux_sys {
    use std::ffi::{c_int, c_ulong};

    pub const PR_SET_NO_NEW_PRIVS: c_int = 38;
    pub const RLIMIT_CORE: c_int = 4;
    pub const RLIMIT_AS: c_int = 9;

    #[repr(C)]
    pub struct RLimit {
        pub rlim_cur: c_ulong,
        pub rlim_max: c_ulong,
    }

    unsafe extern "C" {
        pub fn prctl(
            option: c_int,
            arg2: c_ulong,
            arg3: c_ulong,
            arg4: c_ulong,
            arg5: c_ulong,
        ) -> c_int;
        pub fn setrlimit(resource: c_int, rlim: *const RLimit) -> c_int;
    }
}

/// Apply OS-level sandbox restrictions to the current worker process before `dlopen`ing any
/// third-party shared library.
pub fn apply_worker_sandbox(cfg: &SandboxConfig) -> Result<SandboxReport, String> {
    let mut report = SandboxReport::default();

    if let Some(ref dir) = cfg.work_dir {
        std::env::set_current_dir(dir)
            .map_err(|e| format!("failed to chdir worker to {}: {e}", dir.display()))?;
        report.work_dir_applied = true;
    }

    #[cfg(target_os = "linux")]
    {
        if cfg.no_new_privs {
            // SAFETY: `prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0)` is a process-local Linux kernel
            // hardening call that takes integer arguments only and cannot violate memory safety.
            let rc = unsafe { linux_sys::prctl(linux_sys::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) };
            if rc != 0 {
                return Err(format!(
                    "prctl(PR_SET_NO_NEW_PRIVS) failed: {}",
                    std::io::Error::last_os_error()
                ));
            }
            report.no_new_privs_applied = true;
        }
        if cfg.disable_core_dumps {
            let zero = linux_sys::RLimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            // SAFETY: `zero` is a valid stack-allocated `rlimit` struct for `RLIMIT_CORE`.
            let rc = unsafe { linux_sys::setrlimit(linux_sys::RLIMIT_CORE, &zero) };
            if rc != 0 {
                return Err(format!(
                    "setrlimit(RLIMIT_CORE) failed: {}",
                    std::io::Error::last_os_error()
                ));
            }
            report.core_dumps_disabled = true;
        }
        if let Some(limit) = cfg.max_memory_bytes {
            let capped = std::ffi::c_ulong::try_from(limit).unwrap_or(std::ffi::c_ulong::MAX);
            let rlim = linux_sys::RLimit {
                rlim_cur: capped,
                rlim_max: capped,
            };
            // SAFETY: `rlim` is a valid stack-allocated `rlimit` struct for `RLIMIT_AS`.
            let rc = unsafe { linux_sys::setrlimit(linux_sys::RLIMIT_AS, &rlim) };
            if rc != 0 {
                return Err(format!(
                    "setrlimit(RLIMIT_AS) failed: {}",
                    std::io::Error::last_os_error()
                ));
            }
            report.memory_limit_applied = true;
        }
    }

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_applies_safely_in_current_process_with_cwd() {
        let dir = std::env::temp_dir();
        let cfg = SandboxConfig {
            work_dir: Some(dir),
            no_new_privs: false,
            disable_core_dumps: true,
            max_memory_bytes: None,
        };
        let report = apply_worker_sandbox(&cfg).expect("sandbox should apply cleanly");
        assert!(report.work_dir_applied);
        #[cfg(target_os = "linux")]
        assert!(report.core_dumps_disabled);
    }
}
