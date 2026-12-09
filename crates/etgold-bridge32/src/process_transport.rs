//! Host-side subprocess [`BridgeTransport`] spawning `etgold-bridge32` with fail-closed
//! [`NativeBridgeTrustPolicy`] verification, a per-reply deadline, and kill-on-drop teardown
//! (#241, #247).
//!
//! Pipes are serviced by helper threads so a hung worker can never block the host: each
//! [`BridgeTransport::round_trip`] waits at most [`ProcessBridgeConfig::response_timeout`] for
//! the reply, then kills the worker and returns [`BridgeError::Timeout`].

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use etgold_cgame::{
    BridgeError, BridgeIpcRequest, BridgeIpcResponse, BridgeTransport, MAX_BRIDGE_IPC_FRAME_BYTES,
    NativeBridgeTrustPolicy, TrustDecision, decode_ipc_frame, encode_ipc_frame,
};

use crate::loader::sha256_file_hex;

/// Default per-reply deadline for [`ProcessBridgeConfig::response_timeout`].
pub const DEFAULT_RESPONSE_TIMEOUT: Duration = Duration::from_secs(5);

/// Most worker stderr kept for error messages (the tail is kept).
const STDERR_TAIL_BYTES: usize = 4096;

/// Configuration for spawning an `etgold-bridge32` child worker process.
#[derive(Debug, Clone)]
pub struct ProcessBridgeConfig {
    /// Path to the `etgold-bridge32` helper executable.
    pub worker_binary: PathBuf,
    /// Target mod name (`"etpro"`, `"jaymod"`, `"silent"`, `"nitmod"`).
    pub mod_name: String,
    /// Optional path to a native module shared library to load inside the worker.
    pub module_path: Option<PathBuf>,
    /// Optional working directory for the worker.
    pub work_dir: Option<PathBuf>,
    /// Request worker OS hardening (Linux: `PR_SET_NO_NEW_PRIVS`, `RLIMIT_CORE = 0`). The worker
    /// refuses to start where that hardening is not implemented.
    pub enable_sandbox: bool,
    /// Fail-closed trust policy governing module execution.
    pub trust_policy: NativeBridgeTrustPolicy,
    /// Whether the user interactively confirmed executing `module_path` (used under `PromptUser`).
    pub user_approved: bool,
    /// Longest wait for any single worker reply before the worker is killed as hung.
    pub response_timeout: Duration,
}

/// Live out-of-process [`BridgeTransport`] backed by a spawned `etgold-bridge32` subprocess.
/// Automatically terminates and reaps the child worker on [`Drop`].
pub struct ProcessBridgeTransport {
    child: Child,
    requests: SyncSender<Vec<u8>>,
    replies: Receiver<Result<Vec<u8>, String>>,
    stderr_tail: Arc<Mutex<String>>,
    response_timeout: Duration,
    dead: Option<String>,
    module_sha256: Option<String>,
}

impl ProcessBridgeTransport {
    /// Validate `config.trust_policy` (when a native `module_path` is requested) and spawn the
    /// isolated `etgold-bridge32` child worker process.
    ///
    /// The module path is canonicalised before hashing, and the worker receives that absolute
    /// path together with the approved SHA-256, which it re-checks on the exact bytes it loads.
    pub fn spawn(config: &ProcessBridgeConfig) -> Result<Self, BridgeError> {
        let module = if let Some(ref path) = config.module_path {
            let path = std::fs::canonicalize(path).map_err(|e| {
                BridgeError::Disconnected(format!("cannot resolve {}: {e}", path.display()))
            })?;
            let hash = sha256_file_hex(&path)?;
            match config.trust_policy.authorize(&hash, config.user_approved) {
                TrustDecision::Allowed => Some((path, hash)),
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
        if let Some((ref path, ref hash)) = module {
            cmd.arg("--module")
                .arg(path)
                .arg("--expect-sha256")
                .arg(hash);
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
            .stderr(Stdio::piped());

        let mut child = cmd.spawn().map_err(|e| {
            BridgeError::Disconnected(format!(
                "failed to spawn worker {}: {e}",
                config.worker_binary.display()
            ))
        })?;

        let pipes = (child.stdin.take(), child.stdout.take(), child.stderr.take());
        let (Some(stdin), Some(stdout), Some(stderr)) = pipes else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(BridgeError::Disconnected(
                "worker stdio pipes unavailable".to_owned(),
            ));
        };

        // Capacity 1: requests and replies are strictly alternating, and the bound gives
        // back-pressure so a misbehaving worker cannot queue unbounded frames in host memory.
        let (requests, request_rx) = sync_channel::<Vec<u8>>(1);
        let (reply_tx, replies) = sync_channel::<Result<Vec<u8>, String>>(1);
        let stderr_tail = Arc::new(Mutex::new(String::new()));
        spawn_pipe_thread("etgold-bridge32-stdin", move || {
            write_requests(stdin, &request_rx);
        });
        spawn_pipe_thread("etgold-bridge32-stdout", move || {
            read_replies(stdout, &reply_tx);
        });
        let tail = Arc::clone(&stderr_tail);
        spawn_pipe_thread("etgold-bridge32-stderr", move || {
            collect_stderr(stderr, &tail);
        });

        Ok(Self {
            child,
            requests,
            replies,
            stderr_tail,
            response_timeout: config.response_timeout,
            dead: None,
            module_sha256: module.map(|(_, hash)| hash),
        })
    }

    /// Lowercase SHA-256 hex digest of the loaded module, if a native module was specified.
    #[must_use]
    pub fn module_sha256(&self) -> Option<&str> {
        self.module_sha256.as_deref()
    }

    /// Last output the worker wrote to stderr (diagnostics), at most a few KiB.
    #[must_use]
    pub fn stderr_tail(&self) -> String {
        self.stderr_tail
            .lock()
            .map(|s| s.trim().to_owned())
            .unwrap_or_default()
    }

    fn kill(&mut self, reason: String) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.dead = Some(reason);
    }

    /// Error for a worker that closed its pipes, with its last stderr output once it has exited.
    fn disconnected(&mut self, cause: &str) -> BridgeError {
        // Give the exiting worker a moment so its final stderr line has been collected.
        let deadline = Instant::now() + Duration::from_millis(250);
        while Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(20));
        let stderr = self.stderr_tail();
        let msg = if stderr.is_empty() {
            format!("worker {cause}")
        } else {
            format!("worker {cause}: {stderr}")
        };
        self.kill(msg.clone());
        BridgeError::Disconnected(msg)
    }
}

fn spawn_pipe_thread(name: &str, body: impl FnOnce() + Send + 'static) {
    // If the thread cannot be spawned its pipe end is dropped, which surfaces as a disconnect.
    let _ = std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(body);
}

fn write_requests(mut stdin: ChildStdin, requests: &Receiver<Vec<u8>>) {
    while let Ok(frame) = requests.recv() {
        if stdin
            .write_all(&frame)
            .and_then(|()| stdin.flush())
            .is_err()
        {
            break;
        }
    }
}

fn read_replies(mut stdout: ChildStdout, replies: &SyncSender<Result<Vec<u8>, String>>) {
    loop {
        let mut len_buf = [0u8; 4];
        if let Err(e) = stdout.read_exact(&mut len_buf) {
            let _ = replies.send(Err(format!("closed stdout (crashed or exited): {e}")));
            return;
        }
        let len = u32::from_le_bytes(len_buf) as usize;
        if len > MAX_BRIDGE_IPC_FRAME_BYTES {
            let _ = replies.send(Err(format!(
                "sent an oversized frame ({len} > {MAX_BRIDGE_IPC_FRAME_BYTES} bytes)"
            )));
            return;
        }
        let mut frame = vec![0u8; 4 + len];
        frame[..4].copy_from_slice(&len_buf);
        if let Err(e) = stdout.read_exact(&mut frame[4..]) {
            let _ = replies.send(Err(format!("truncated reply: {e}")));
            return;
        }
        if replies.send(Ok(frame)).is_err() {
            return;
        }
    }
}

fn collect_stderr(mut stderr: impl Read, tail: &Mutex<String>) {
    let mut buf = [0u8; 1024];
    while let Ok(n) = stderr.read(&mut buf) {
        if n == 0 {
            return;
        }
        let Ok(mut text) = tail.lock() else {
            return;
        };
        text.push_str(&String::from_utf8_lossy(&buf[..n]));
        if text.len() > STDERR_TAIL_BYTES {
            let mut cut = text.len() - STDERR_TAIL_BYTES;
            while !text.is_char_boundary(cut) {
                cut += 1;
            }
            text.drain(..cut);
        }
    }
}

impl BridgeTransport for ProcessBridgeTransport {
    fn round_trip(&mut self, request: &BridgeIpcRequest) -> Result<BridgeIpcResponse, BridgeError> {
        if let Some(ref reason) = self.dead {
            return Err(BridgeError::Disconnected(reason.clone()));
        }
        let encoded = encode_ipc_frame(request)?;
        match self.requests.try_send(encoded) {
            Ok(()) => {}
            // A previous request is still unwritten: the worker stopped reading.
            Err(TrySendError::Full(_)) => {
                let ms = u64::try_from(self.response_timeout.as_millis()).unwrap_or(u64::MAX);
                self.kill(format!(
                    "worker stopped reading requests (killed after {ms} ms)"
                ));
                return Err(BridgeError::Timeout { ms });
            }
            Err(TrySendError::Disconnected(_)) => {
                return Err(self.disconnected("closed stdin"));
            }
        }

        match self.replies.recv_timeout(self.response_timeout) {
            Ok(Ok(frame)) => {
                let (resp, _) = decode_ipc_frame(&frame)?;
                Ok(resp)
            }
            Ok(Err(cause)) => Err(self.disconnected(&cause)),
            Err(RecvTimeoutError::Timeout) => {
                let ms = u64::try_from(self.response_timeout.as_millis()).unwrap_or(u64::MAX);
                self.kill(format!(
                    "worker did not reply within {ms} ms and was terminated"
                ));
                Err(BridgeError::Timeout { ms })
            }
            Err(RecvTimeoutError::Disconnected) => Err(self.disconnected("reply pipe closed")),
        }
    }
}

impl Drop for ProcessBridgeTransport {
    fn drop(&mut self) {
        // Killing the child closes its pipes, which ends all three helper threads.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
