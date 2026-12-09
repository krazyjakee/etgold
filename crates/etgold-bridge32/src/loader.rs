//! Dynamic module loader (`dllEntry` / `vmMain`) and SHA-256 verification for `etgold-bridge32`.
//!
//! The worker never loads a module by its original path. It reads the file once, checks the
//! bytes against the SHA-256 the host's trust policy approved, writes those exact bytes to a
//! private temporary directory and loads that copy. A file swapped after approval, or a relative
//! path that resolves differently after the worker changes directory, can therefore never run
//! under someone else's approval.
//!
//! **Experimental:** the engine trap table (`trap_*` syscalls) is not implemented. Any syscall a
//! module makes stops the worker with an "unimplemented cgame trap" message on stderr, which the
//! host reports, instead of handing the module zeroed results it would misread. Real mod
//! binaries call traps from `CG_Init` onwards, so they cannot run on the bridge yet.

use std::ffi::c_int;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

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

/// Prefix of the stderr line the worker prints before stopping on an unimplemented trap.
pub const UNIMPLEMENTED_TRAP_MESSAGE: &str = "unimplemented cgame trap";

// SAFETY: C ABI variadic syscall callback registered with `dllEntry`. It reads no variadic
// arguments and dereferences no module pointers; it reports the trap number on stderr and stops
// the worker process, so the module never continues with fabricated results.
unsafe extern "C" fn worker_cgame_syscall(cmd: isize, _: ...) -> isize {
    let _ = writeln!(
        std::io::stderr(),
        "etgold-bridge32: {UNIMPLEMENTED_TRAP_MESSAGE} {cmd}; the engine trap table is not \
         implemented, so native mod binaries cannot run on the bridge yet"
    );
    std::process::abort();
}

/// Lowercase 64-character hex SHA-256 digest of `bytes`.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Read a native module file into memory, enforcing [`MAX_MODULE_FILE_BYTES`].
pub fn read_module_file(path: &Path) -> Result<Vec<u8>, BridgeError> {
    let file = File::open(path)
        .map_err(|e| BridgeError::Disconnected(format!("cannot open {}: {e}", path.display())))?;
    let mut bytes = Vec::new();
    file.take(MAX_MODULE_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| BridgeError::Disconnected(format!("read error {}: {e}", path.display())))?;
    if bytes.len() as u64 > MAX_MODULE_FILE_BYTES {
        return Err(BridgeError::FrameTooLarge { len: bytes.len() });
    }
    Ok(bytes)
}

/// Compute the lowercase 64-character hex SHA-256 digest of a native module file on disk.
/// Enforces [`MAX_MODULE_FILE_BYTES`] to avoid unbounded reads.
pub fn sha256_file_hex(path: &Path) -> Result<String, BridgeError> {
    read_module_file(path).map(|bytes| sha256_hex(&bytes))
}

/// Private temporary directory holding the verified module copy; removed on drop.
struct PrivateModuleCopy {
    dir: PathBuf,
    path: PathBuf,
}

impl PrivateModuleCopy {
    fn create(bytes: &[u8], original: &Path) -> Result<Self, BridgeError> {
        let io_err = |what: &str, e: std::io::Error| {
            BridgeError::Disconnected(format!("cannot {what} verified module copy: {e}"))
        };
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir =
            std::env::temp_dir().join(format!("etgold-bridge32-{}-{nonce:x}", std::process::id()));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            builder.mode(0o700);
        }
        // `create` (not `create_all`) fails if the path already exists, so another user cannot
        // pre-create the directory and swap the file in.
        builder
            .create(&dir)
            .map_err(|e| io_err("create directory for", e))?;
        let file_name = original
            .file_name()
            .map_or_else(|| "module".into(), std::ffi::OsStr::to_os_string);
        let path = dir.join(file_name);
        let copy = Self { dir, path };
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o700);
        }
        let mut file = options.open(&copy.path).map_err(|e| io_err("create", e))?;
        file.write_all(bytes).map_err(|e| io_err("write", e))?;
        file.sync_all().map_err(|e| io_err("flush", e))?;
        Ok(copy)
    }
}

impl Drop for PrivateModuleCopy {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Loaded native `cgame` shared library (`dllEntry` + `vmMain`) hosted inside `etgold-bridge32`.
pub struct LoadedNativeCGame {
    vm_main: VmMainFn,
    // Field order matters: the library is unloaded before its private copy is deleted.
    _library: libloading::Library,
    _copy: PrivateModuleCopy,
}

impl LoadedNativeCGame {
    /// Read `path`, verify its bytes hash to `expected_sha256` (lowercase hex), then load a
    /// private copy of exactly those bytes, resolve `dllEntry` and `vmMain`, and register the
    /// worker's syscall callback.
    pub fn load(path: &Path, expected_sha256: &str) -> Result<Self, BridgeError> {
        let bytes = read_module_file(path)?;
        let actual = sha256_hex(&bytes);
        if !actual.eq_ignore_ascii_case(expected_sha256.trim()) {
            return Err(BridgeError::Disconnected(format!(
                "native module {} changed after approval (sha256:{actual}, approved \
                 sha256:{expected_sha256})",
                path.display()
            )));
        }
        let copy = PrivateModuleCopy::create(&bytes, path)?;

        // SAFETY: Loads the module bytes the host's `NativeBridgeTrustPolicy` approved (verified
        // above) from a private copy, inside the isolated `etgold-bridge32` child process. The
        // library lives as long as `Self`.
        let library = unsafe { libloading::Library::new(&copy.path) }.map_err(|e| {
            BridgeError::Disconnected(format!("failed to load {}: {e}", path.display()))
        })?;

        // SAFETY: `dllEntry` is the standard id Tech 3 / W:ET module entry point symbol, and
        // `DllEntryFn` matches its C signature.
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

        // SAFETY: `vmMain` is the standard id Tech 3 / W:ET module dispatch symbol, and
        // `VmMainFn` matches its C signature.
        let vm_main: VmMainFn = unsafe {
            let sym: libloading::Symbol<'_, VmMainFn> = library.get(b"vmMain\0").map_err(|e| {
                BridgeError::Disconnected(format!("missing vmMain in {}: {e}", path.display()))
            })?;
            *sym
        };

        // SAFETY: Registering our C ABI variadic syscall callback per the W:ET `dllEntry`
        // contract; the callback outlives the library because it is a static function.
        unsafe {
            dll_entry(worker_cgame_syscall);
        }

        Ok(Self {
            vm_main,
            _library: library,
            _copy: copy,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_rejects_bytes_that_do_not_match_the_approved_hash() {
        let dir = std::env::temp_dir().join(format!("etgold_bridge32_hash_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let module = dir.join("cgame.so");
        std::fs::write(&module, b"approved bytes").unwrap();
        let approved = sha256_file_hex(&module).unwrap();
        assert_eq!(approved, sha256_hex(b"approved bytes"));

        // Swapped after approval: refused before anything is loaded.
        std::fs::write(&module, b"swapped bytes").unwrap();
        let err = LoadedNativeCGame::load(&module, &approved)
            .err()
            .expect("swapped module must be refused");
        assert!(err.to_string().contains("changed after approval"), "{err}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
