//! OS-level process hardening applied inside `etgold-bridge32` before loading any third-party
//! or server-downloaded native module binary (#247).
//!
//! This is hardening, not a sandbox: on Linux it sets `PR_SET_NO_NEW_PRIVS`, `RLIMIT_CORE = 0`
//! and an optional `RLIMIT_AS`, and changes the working directory. It does **not** restrict
//! filesystem or network access, so a loaded module still runs with the user's permissions. The
//! main protection is process isolation: a crash or hang in the module cannot take down the host.
//!
//! No hardening is implemented on other platforms yet, so requesting any of it there fails
//! closed instead of silently running unhardened.

use std::path::PathBuf;

/// Configuration for worker-side OS hardening.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxConfig {
    /// Optional working directory to chdir into (typically `<fs_homepath>/<fs_game>`).
    pub work_dir: Option<PathBuf>,
    /// Set `PR_SET_NO_NEW_PRIVS` on Linux so the worker cannot escalate privileges.
    pub no_new_privs: bool,
    /// Disable core dumps (`RLIMIT_CORE = 0`) so process memory is never dumped to disk.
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

impl SandboxConfig {
    /// Whether any OS hardening (beyond the working directory) is requested.
    #[must_use]
    pub const fn requests_os_hardening(&self) -> bool {
        self.no_new_privs || self.disable_core_dumps || self.max_memory_bytes.is_some()
    }
}

/// Summary of hardening successfully applied to the worker process.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SandboxReport {
    /// Whether `PR_SET_NO_NEW_PRIVS` was enabled.
    pub no_new_privs_applied: bool,
    /// Whether `RLIMIT_CORE = 0` was applied.
    pub core_dumps_disabled: bool,
    /// Whether `RLIMIT_AS` was applied.
    pub memory_limit_applied: bool,
    /// Whether the working directory was changed.
    pub work_dir_applied: bool,
}

impl SandboxReport {
    /// Whether every protection requested by `cfg` was applied.
    #[must_use]
    pub const fn satisfies(&self, cfg: &SandboxConfig) -> bool {
        (!cfg.no_new_privs || self.no_new_privs_applied)
            && (!cfg.disable_core_dumps || self.core_dumps_disabled)
            && (cfg.max_memory_bytes.is_none() || self.memory_limit_applied)
            && (cfg.work_dir.is_none() || self.work_dir_applied)
    }
}

/// Whether [`apply_worker_sandbox`] can apply OS hardening on this platform.
#[must_use]
pub const fn os_hardening_supported() -> bool {
    cfg!(target_os = "linux")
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

/// Apply OS hardening to the current worker process before `dlopen`ing any third-party shared
/// library. Fails when a requested protection cannot be applied, including every OS protection
/// on platforms where [`os_hardening_supported`] is `false`.
pub fn apply_worker_sandbox(cfg: &SandboxConfig) -> Result<SandboxReport, String> {
    let mut report = SandboxReport::default();

    if !os_hardening_supported() && cfg.requests_os_hardening() {
        return Err(format!(
            "worker OS hardening is not implemented on {}; refusing to run unhardened",
            std::env::consts::OS
        ));
    }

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

    if !report.satisfies(cfg) {
        return Err(format!(
            "worker hardening incomplete: requested {cfg:?}, applied {report:?}"
        ));
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_applies_requested_hardening_or_fails_closed() {
        let cfg = SandboxConfig {
            work_dir: Some(std::env::temp_dir()),
            no_new_privs: false,
            disable_core_dumps: true,
            max_memory_bytes: None,
        };
        let result = apply_worker_sandbox(&cfg);
        if os_hardening_supported() {
            let report = result.expect("sandbox should apply cleanly");
            assert!(report.work_dir_applied);
            assert!(report.core_dumps_disabled);
            assert!(report.satisfies(&cfg));
        } else {
            assert!(result.is_err(), "unsupported hardening must fail closed");
        }
    }

    #[test]
    fn report_satisfies_only_when_every_request_was_applied() {
        let cfg = SandboxConfig::default();
        assert!(!SandboxReport::default().satisfies(&cfg));
        let full = SandboxReport {
            no_new_privs_applied: true,
            core_dumps_disabled: true,
            memory_limit_applied: false,
            work_dir_applied: false,
        };
        assert!(full.satisfies(&cfg));
    }
}
