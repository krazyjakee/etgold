//! Host-side subprocess [`BridgeTransport`] spawning `etgold-bridge32` with fail-closed
//! [`NativeBridgeTrustPolicy`] verification and clean kill-on-drop teardown (#241, #247).

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use etgold_cgame::{
    BridgeError, BridgeIpcRequest, BridgeIpcResponse, BridgeTransport, MAX_BRIDGE_IPC_FRAME_BYTES,
    NativeBridgeTrustPolicy, TrustDecision, decode_ipc_frame, encode_ipc_frame,
};

use crate::loader::sha256_file_hex;

/// Configuration for spawning a sandboxed `etgold-bridge32` child worker process.
#[derive(Debug, Clone)]
pub struct ProcessBridgeConfig {
    /// Path to the `etgold-bridge32` helper executable.
    pub worker_binary: PathBuf,
    /// Target mod name (`"etpro"`, `"jaymod"`, `"silent"`, `"nitmod"`).
    pub mod_name: String,
    /// Optional path to a native module shared library to load inside the worker.
    pub module_path: Option<PathBuf>,
    /// Optional working directory confinement for the worker.
    pub work_dir: Option<PathBuf>,
    /// Enable OS-level worker sandbox hardening (`PR_SET_NO_NEW_PRIVS`, `RLIMIT_CORE = 0`).
    pub enable_sandbox: bool,
    /// Fail-closed trust policy governing module execution.
    pub trust_policy: NativeBridgeTrustPolicy,
    /// Whether the user interactively confirmed executing `module_path` (used under `PromptUser`).
    pub user_approved: bool,
}

/// Live out-of-process [`BridgeTransport`] backed by a spawned `etgold-bridge32` subprocess.
/// Automatically terminates and reaps the child worker on [`Drop`].
pub struct ProcessBridgeTransport {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    module_sha256: Option<String>,
}

impl ProcessBridgeTransport {
    /// Validate `config.trust_policy` (when a native `module_path` is requested) and spawn the
    /// isolated `etgold-bridge32` child worker process.
    pub fn spawn(config: &ProcessBridgeConfig) -> Result<Self, BridgeError> {
        let module_sha256 = if let Some(ref path) = config.module_path {
            let hash = sha256_file_hex(path)?;
            match config.trust_policy.authorize(&hash, config.user_approved) {
                TrustDecision::Allowed => Some(hash),
                TrustDecision::NeedsUserConsent => {
                    return Err(BridgeError::Disconnected(format!(
                        "native module {} (sha256:{hash}) requires explicit user consent",
                        path.display()
                    )));
                }
                TrustDecision::Denied => {
                    return Err(BridgeError::Disconnected(format!(
                        "native module {} (sha256:{hash}) denied by NativeBridgeTrustPolicy",
                        path.display()
                    )));
                }
            }
        } else {
            None
        };

        let mut cmd = Command::new(&config.worker_binary);
        cmd.arg("--mod").arg(&config.mod_name);
        if let Some(ref path) = config.module_path {
            cmd.arg("--module").arg(path);
        }
        if let Some(ref dir) = config.work_dir {
            cmd.arg("--work-dir").arg(dir);
        }
        if config.enable_sandbox {
            cmd.arg("--sandbox");
        }
        // Strip dynamic-linker injection variables before spawning the worker.
        cmd.env_remove("LD_PRELOAD")
            .env_remove("LD_AUDIT")
            .env_remove("DYLD_INSERT_LIBRARIES")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let mut child = cmd.spawn().map_err(|e| {
            BridgeError::Disconnected(format!(
                "failed to spawn worker {}: {e}",
                config.worker_binary.display()
            ))
        })?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| BridgeError::Disconnected("worker stdin unavailable".to_owned()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| BridgeError::Disconnected("worker stdout unavailable".to_owned()))?;

        Ok(Self {
            child,
            stdin,
            stdout,
            module_sha256,
        })
    }

    /// Lowercase SHA-256 hex digest of the loaded module, if a native module was specified.
    #[must_use]
    pub fn module_sha256(&self) -> Option<&str> {
        self.module_sha256.as_deref()
    }
}

impl BridgeTransport for ProcessBridgeTransport {
    fn round_trip(&mut self, request: &BridgeIpcRequest) -> Result<BridgeIpcResponse, BridgeError> {
        let encoded = encode_ipc_frame(request)?;
        self.stdin
            .write_all(&encoded)
            .map_err(|e| BridgeError::Disconnected(format!("worker write failed: {e}")))?;
        self.stdin
            .flush()
            .map_err(|e| BridgeError::Disconnected(format!("worker flush failed: {e}")))?;

        let mut len_buf = [0u8; 4];
        self.stdout.read_exact(&mut len_buf).map_err(|e| {
            BridgeError::Disconnected(format!("worker closed stdout (crashed or exited): {e}"))
        })?;
        let len = u32::from_le_bytes(len_buf) as usize;
        if len > MAX_BRIDGE_IPC_FRAME_BYTES {
            return Err(BridgeError::FrameTooLarge { len });
        }
        let mut frame = vec![0u8; 4 + len];
        frame[..4].copy_from_slice(&len_buf);
        self.stdout
            .read_exact(&mut frame[4..])
            .map_err(|e| BridgeError::Disconnected(format!("worker truncated reply: {e}")))?;
        let (resp, _) = decode_ipc_frame(&frame)?;
        Ok(resp)
    }
}

impl Drop for ProcessBridgeTransport {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
