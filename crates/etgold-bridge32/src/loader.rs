//! Dynamic module loader (`dllEntry` / `vmMain`) and SHA-256 verification for `etgold-bridge32`.

use std::ffi::c_int;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use etgold_cgame::BridgeError;
use sha2::{Digest, Sha256};

/// Maximum accepted native module file size (64 MiB anti-OOM cap).
pub const MAX_MODULE_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// id Tech 3 / W:ET `cgame` `vmMain` export opcodes (`cg_public.h`).
pub mod cgame_export {
    use std::ffi::c_int;

    /// `CG_INIT(int serverMessageNum, int serverCommandSequence, int clientNum, qboolean demoPlayback)`
    pub const CG_INIT: c_int = 0;
    /// `CG_SHUTDOWN(void)`
    pub const CG_SHUTDOWN: c_int = 1;
    /// `CG_CONSOLE_COMMAND(void)`
    pub const CG_CONSOLE_COMMAND: c_int = 2;
    /// `CG_DRAW_ACTIVE_FRAME(int serverTime, stereoFrame_t stereoView, qboolean demoPlayback)`
    pub const CG_DRAW_ACTIVE_FRAME: c_int = 3;
}

/// C syscall callback signature passed to a native module's `dllEntry`.
pub type CGameSyscallFn = unsafe extern "C" fn(isize, ...) -> isize;
type DllEntryFn = unsafe extern "C" fn(CGameSyscallFn);
type VmMainFn = unsafe extern "C" fn(
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
) -> isize;

// SAFETY: Minimal C ABI variadic syscall stub registered with `dllEntry` for loaded native
// modules inside the isolated worker process. Returns `0` for unhandled opcodes without
// dereferencing untrusted pointers.
unsafe extern "C" fn worker_cgame_syscall(_cmd: isize, _: ...) -> isize {
    0
}

/// Compute the lowercase 64-character hex SHA-256 digest of a native module file on disk.
/// Enforces [`MAX_MODULE_FILE_BYTES`] to avoid unbounded reads.
pub fn sha256_file_hex(path: &Path) -> Result<String, BridgeError> {
    let meta = std::fs::metadata(path)
        .map_err(|e| BridgeError::Disconnected(format!("cannot stat {}: {e}", path.display())))?;
    if meta.len() > MAX_MODULE_FILE_BYTES {
        return Err(BridgeError::FrameTooLarge {
            len: meta.len().min(usize::MAX as u64) as usize,
        });
    }
    let mut file = File::open(path)
        .map_err(|e| BridgeError::Disconnected(format!("cannot open {}: {e}", path.display())))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf).map_err(|e| {
            BridgeError::Disconnected(format!("read error {}: {e}", path.display()))
        })?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > MAX_MODULE_FILE_BYTES {
            return Err(BridgeError::FrameTooLarge {
                len: total.min(usize::MAX as u64) as usize,
            });
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    Ok(hex)
}

/// Loaded native `cgame` shared library (`dllEntry` + `vmMain`) hosted inside `etgold-bridge32`.
pub struct LoadedNativeCGame {
    _library: libloading::Library,
    vm_main: VmMainFn,
}

impl LoadedNativeCGame {
    /// Load `path` via `libloading`, resolve `dllEntry` and `vmMain`, and register the worker's
    /// syscall callback.
    pub fn load(path: &Path) -> Result<Self, BridgeError> {
        // SAFETY: Loading a native module explicitly authorized by `NativeBridgeTrustPolicy`
        // inside the isolated `etgold-bridge32` child process. Lifetime is bound to `Self`.
        let library = unsafe { libloading::Library::new(path) }.map_err(|e| {
            BridgeError::Disconnected(format!("failed to load {}: {e}", path.display()))
        })?;

        // SAFETY: `dllEntry` is the standard id Tech 3 / W:ET module entry point symbol.
        let dll_entry: DllEntryFn = unsafe {
            let sym: libloading::Symbol<'_, DllEntryFn> =
                library.get(b"dllEntry\0").map_err(|e| {
                    BridgeError::Disconnected(format!(
                        "missing dllEntry in {}: {e}",
                        path.display()
                    ))
                })?;
            *sym
        };

        // SAFETY: `vmMain` is the standard id Tech 3 / W:ET module dispatch symbol.
        let vm_main: VmMainFn = unsafe {
            let sym: libloading::Symbol<'_, VmMainFn> = library.get(b"vmMain\0").map_err(|e| {
                BridgeError::Disconnected(format!("missing vmMain in {}: {e}", path.display()))
            })?;
            *sym
        };

        // SAFETY: Registering our C ABI variadic syscall callback per W:ET `dllEntry` contract.
        unsafe {
            dll_entry(worker_cgame_syscall);
        }

        Ok(Self {
            _library: library,
            vm_main,
        })
    }

    /// Invoke `vmMain(cmd, a0, a1, a2, a3, 0, ...)`.
    #[must_use]
    pub fn call(&self, cmd: c_int, a0: c_int, a1: c_int, a2: c_int, a3: c_int) -> isize {
        // SAFETY: `self.vm_main` points to the resolved symbol inside `self._library` which is
        // kept alive for the lifetime of `&self`.
        unsafe { (self.vm_main)(cmd, a0, a1, a2, a3, 0, 0, 0, 0, 0, 0, 0, 0) }
    }
}
