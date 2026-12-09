//! Optional out-of-process 32-bit native `cgame` module bridge protocol and host abstraction
//! (#241). Experimental: the worker does not implement the engine trap table yet, so real mod
//! binaries cannot run on it (see `etgold-bridge32`).
//!
//! Legacy closed-source W:ET mods (`etpro`, `jaymod`, `silent`, `nitmod`) distribute 32-bit x86
//! (`i386` / `x86`) native binaries that cannot be `dlopen`ed inside a 64-bit ETGold process and
//! should never execute in-process. This module defines:
//!
//! - [`BinaryArch`] and pure-Rust ELF/PE header inspection ([`inspect_binary_arch`]) so the host
//!   can detect 32-bit vs 64-bit module binaries before attempting execution.
//! - [`NativeBridgeTrustPolicy`] enforcing fail-closed user consent / hash pinning before any
//!   downloaded or third-party native module binary is spawned.
//! - Versioned, size-bounded IPC framing ([`BridgeIpcRequest`], [`BridgeIpcResponse`],
//!   [`encode_ipc_frame`], [`decode_ipc_frame`]) designed for an out-of-process 32-bit worker.
//! - [`BridgeCGameModule`], which implements [`CGameModule`] over any [`BridgeTransport`] while
//!   preserving the ADR #2 [`ClientEngineApi`] boundary and containing worker crashes/timeouts.

use std::collections::BTreeSet;
use std::sync::Arc;

use etgold_net::{Gamestate, Snapshot, UserCmd};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::engine_api::{CGameError, CGameFrameInput, CGameModule, CGameOutput, ClientEngineApi};
use crate::interp::InterpolatedEntity;

/// Current IPC wire protocol version for the out-of-process native module bridge.
pub const BRIDGE_IPC_VERSION: u32 = 1;
/// Strict upper bound (1 MiB) on any single IPC frame to prevent OOM from a compromised worker.
pub const MAX_BRIDGE_IPC_FRAME_BYTES: usize = 1024 * 1024;
/// Maximum number of synchronous engine callback round-trips permitted inside a single
/// [`CGameModule::frame`] or lifecycle call before aborting as a runaway worker.
pub const MAX_ENGINE_CALLBACKS_PER_CALL: usize = 512;

/// Detected executable / shared-library CPU architecture from an ELF or PE binary header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BinaryArch {
    /// 32-bit x86 (`EM_386` / `IMAGE_FILE_MACHINE_I386`).
    X86_32,
    /// 64-bit x86_64 (`EM_X86_64` / `IMAGE_FILE_MACHINE_AMD64`).
    X86_64,
    /// 64-bit ARM64 (`EM_AARCH64` / `IMAGE_FILE_MACHINE_ARM64`).
    Aarch64,
    /// Unrecognized, truncated, or unsupported binary format.
    Unknown,
}

impl BinaryArch {
    /// Returns the architecture of the currently running ETGold process.
    #[must_use]
    pub const fn host() -> Self {
        #[cfg(target_arch = "x86")]
        {
            Self::X86_32
        }
        #[cfg(target_arch = "x86_64")]
        {
            Self::X86_64
        }
        #[cfg(target_arch = "aarch64")]
        {
            Self::Aarch64
        }
        #[cfg(not(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")))]
        {
            Self::Unknown
        }
    }

    /// Returns `true` when this binary requires an out-of-process 32-bit bridge on the current
    /// host architecture.
    #[must_use]
    pub const fn requires_32bit_bridge(self) -> bool {
        matches!(self, Self::X86_32) && !matches!(Self::host(), Self::X86_32)
    }

    /// Human-readable architecture label for diagnostics and dialogs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::X86_32 => "x86 (32-bit)",
            Self::X86_64 => "x86_64 (64-bit)",
            Self::Aarch64 => "arm64 (64-bit)",
            Self::Unknown => "unknown",
        }
    }
}

/// Inspects the header bytes of an ELF (`.so`) or PE (`.dll`) module binary and returns its
/// [`BinaryArch`]. Never panics on truncated, malformed, or hostile inputs.
#[must_use]
pub fn inspect_binary_arch(bytes: &[u8]) -> BinaryArch {
    // ELF: 0x7F 'E' 'L' 'F', e_ident[4] = class (1=32, 2=64), e_ident[5] = data (1=LE, 2=BE),
    // e_machine at offset 18..20.
    if bytes.len() >= 20 && &bytes[0..4] == b"\x7fELF" {
        let class = bytes[4];
        let endian = bytes[5];
        let machine = match endian {
            1 => u16::from_le_bytes([bytes[18], bytes[19]]),
            2 => u16::from_be_bytes([bytes[18], bytes[19]]),
            _ => return BinaryArch::Unknown,
        };
        return match (class, machine) {
            (1, 3) => BinaryArch::X86_32,    // ELFCLASS32 + EM_386
            (2, 62) => BinaryArch::X86_64,   // ELFCLASS64 + EM_X86_64
            (2, 183) => BinaryArch::Aarch64, // ELFCLASS64 + EM_AARCH64
            _ => BinaryArch::Unknown,
        };
    }

    // PE / COFF: 'M' 'Z', e_lfanew (u32 LE) at 0x3C..0x40, "PE\0\0" + u16 LE Machine.
    if bytes.len() >= 0x40 && &bytes[0..2] == b"MZ" {
        let pe_off =
            u32::from_le_bytes([bytes[0x3c], bytes[0x3d], bytes[0x3e], bytes[0x3f]]) as usize;
        if let Some(pe_hdr) = bytes.get(pe_off..pe_off.saturating_add(6))
            && &pe_hdr[0..4] == b"PE\0\0"
        {
            let machine = u16::from_le_bytes([pe_hdr[4], pe_hdr[5]]);
            return match machine {
                0x014c => BinaryArch::X86_32,  // IMAGE_FILE_MACHINE_I386
                0x8664 => BinaryArch::X86_64,  // IMAGE_FILE_MACHINE_AMD64
                0xaa64 => BinaryArch::Aarch64, // IMAGE_FILE_MACHINE_ARM64
                _ => BinaryArch::Unknown,
            };
        }
    }

    BinaryArch::Unknown
}

/// Fail-closed trust policy controlling whether ETGold may launch an external native module
/// binary (e.g. a server-downloaded 32-bit `cgame` or user-supplied PunkBuster library).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum NativeBridgeTrustPolicy {
    /// Never launch third-party native module binaries (safest default).
    #[default]
    Deny,
    /// Require explicit interactive user approval for the specific module SHA-256 hash.
    PromptUser,
    /// Allow launching only binaries whose lowercase hex SHA-256 digest is in `allowed_sha256`.
    AllowPinnedHashes {
        /// Lowercase 64-char hex SHA-256 digests explicitly trusted by the user/admin.
        allowed_sha256: BTreeSet<String>,
    },
}

/// Decision returned by [`NativeBridgeTrustPolicy::authorize`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustDecision {
    /// Execution is authorized under the current policy.
    Allowed,
    /// Execution requires an interactive user confirmation dialog.
    NeedsUserConsent,
    /// Execution is denied by policy.
    Denied,
}

impl NativeBridgeTrustPolicy {
    /// Evaluate whether a native binary identified by `sha256_hex` may be spawned.
    #[must_use]
    pub fn authorize(&self, sha256_hex: &str, user_approved: bool) -> TrustDecision {
        let normalized = sha256_hex.trim().to_ascii_lowercase();
        let valid_hash =
            normalized.len() == 64 && normalized.bytes().all(|b| b.is_ascii_hexdigit());
        if !valid_hash {
            return TrustDecision::Denied;
        }
        match self {
            Self::Deny => TrustDecision::Denied,
            Self::PromptUser => {
                if user_approved {
                    TrustDecision::Allowed
                } else {
                    TrustDecision::NeedsUserConsent
                }
            }
            Self::AllowPinnedHashes { allowed_sha256 } => {
                if allowed_sha256.contains(&normalized) {
                    TrustDecision::Allowed
                } else {
                    TrustDecision::Denied
                }
            }
        }
    }
}

/// Errors produced by IPC framing or the out-of-process native bridge transport.
#[derive(Debug, Error)]
pub enum BridgeError {
    /// IPC frame exceeded [`MAX_BRIDGE_IPC_FRAME_BYTES`].
    #[error("bridge IPC frame length {len} exceeds max {MAX_BRIDGE_IPC_FRAME_BYTES}")]
    FrameTooLarge {
        /// Frame payload size in bytes.
        len: usize,
    },
    /// Truncated IPC frame header or payload.
    #[error("truncated bridge IPC frame: {0}")]
    TruncatedFrame(String),
    /// Serialization / deserialization failure.
    #[error("bridge IPC codec error: {0}")]
    Codec(String),
    /// Worker process exited, crashed, or closed its IPC channel.
    #[error("bridge worker disconnected: {0}")]
    Disconnected(String),
    /// Worker protocol version did not match [`BRIDGE_IPC_VERSION`].
    #[error("bridge protocol version mismatch: expected {BRIDGE_IPC_VERSION}, got {got}")]
    VersionMismatch {
        /// Version reported by the worker.
        got: u32,
    },
    /// Worker exceeded [`MAX_ENGINE_CALLBACKS_PER_CALL`].
    #[error("bridge worker exceeded engine callback limit ({MAX_ENGINE_CALLBACKS_PER_CALL})")]
    CallbackLimitExceeded,
    /// Worker did not reply in time (hung native module) and was terminated.
    #[error("bridge worker did not reply within {ms} ms and was terminated")]
    Timeout {
        /// Reply deadline that expired, in milliseconds.
        ms: u64,
    },
}

/// Host -> worker IPC request message.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum BridgeIpcRequest {
    /// Protocol version handshake sent immediately after spawning the worker.
    Hello {
        /// Host protocol version ([`BRIDGE_IPC_VERSION`]).
        version: u32,
        /// Target mod identifier (`"etpro"`, `"jaymod"`, `"silent"`, `"nitmod"`, ...).
        mod_name: String,
    },
    /// Initialize module state (`CGameModule::init`).
    Init,
    /// Release module state (`CGameModule::shutdown`).
    Shutdown,
    /// Apply `svc_gamestate` (`CGameModule::on_gamestate`).
    OnGamestate {
        /// Serialized gamestate payload.
        gamestate: Gamestate,
    },
    /// Apply a single configstring update (`CGameModule::on_configstring`).
    OnConfigstring {
        /// Configstring slot index.
        index: u16,
        /// New value.
        value: String,
    },
    /// Process a reliable server command (`CGameModule::on_server_command`).
    OnServerCommand {
        /// Server command text.
        command: String,
    },
    /// Ingest a decoded snapshot (`CGameModule::on_snapshot`).
    OnSnapshot {
        /// Snapshot data.
        snapshot: Box<Snapshot>,
    },
    /// Record a local `UserCmd` (`CGameModule::push_usercmd`).
    PushUserCmd {
        /// Sampled local command.
        cmd: UserCmd,
    },
    /// Advance one render/simulation frame (`CGameModule::frame`).
    Frame {
        /// Target render time in ms.
        cg_time_ms: i32,
        /// Sub-millisecond fraction `[0.0, 1.0)`.
        sub_ms: f32,
        /// Fixed tick interval in ms.
        tick_interval_ms: i32,
        /// Live mouse view angles `[pitch, yaw, roll]`, if any.
        live_view_angles_deg: Option<[f32; 3]>,
        /// Frame delta time in seconds.
        dt_sec: f32,
        /// Raw mouse angular delta `[pitch, yaw]`.
        look_delta_deg: [f32; 2],
        /// Base FOV in degrees.
        base_fov_deg: f32,
    },
    /// Reply from the host answering a [`BridgeIpcResponse::EngineCallback`].
    CallbackResult {
        /// Optional string return value (e.g. `get_cvar` / `get_configstring`).
        value: Option<String>,
        /// Optional integer return value (e.g. `server_time_ms`).
        int_value: Option<i32>,
    },
}

/// Callback invoked by the 32-bit worker against [`ClientEngineApi`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeEngineCallback {
    /// Read [`ClientEngineApi::server_time_ms`].
    ServerTimeMs,
    /// Read [`ClientEngineApi::get_cvar`].
    GetCvar {
        /// Cvar name.
        name: String,
    },
    /// Write [`ClientEngineApi::set_cvar`].
    SetCvar {
        /// Cvar name.
        name: String,
        /// New cvar value.
        value: String,
    },
    /// Read [`ClientEngineApi::get_configstring`].
    GetConfigstring {
        /// Configstring index.
        index: u16,
    },
    /// Queue [`ClientEngineApi::send_client_command`].
    SendClientCommand {
        /// Reliable client command text.
        command: String,
    },
}

/// Worker -> host IPC response message.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum BridgeIpcResponse {
    /// Worker handshake reply.
    HelloAck {
        /// Worker protocol version.
        version: u32,
        /// Worker binary architecture.
        arch: BinaryArch,
    },
    /// Generic success acknowledgement.
    Ok,
    /// Returned command number for `PushUserCmd`.
    UserCmdAck {
        /// Monotonic command sequence number.
        cmd_number: i32,
    },
    /// Returned [`CGameOutput`] for `OnServerCommand`.
    CommandOutput {
        /// Emitted frame output.
        output: Box<CGameOutput>,
    },
    /// Returned frame output and interpolated entities for `Frame`.
    FrameOutput {
        /// Emitted frame output.
        output: Box<CGameOutput>,
        /// Interpolated entities for rendering.
        entities: Vec<InterpolatedEntity>,
    },
    /// Synchronous engine syscall callback from the worker during an active call.
    EngineCallback(BridgeEngineCallback),
    /// Non-fatal module error returned cleanly by the worker.
    Error(String),
}

#[derive(Serialize, Deserialize)]
struct IpcEnvelope<T> {
    version: u32,
    body: T,
}

/// Encode a serializable IPC message into a 4-byte little-endian length-prefixed TOML frame.
pub fn encode_ipc_frame<T: Serialize>(msg: &T) -> Result<Vec<u8>, BridgeError> {
    let envelope = IpcEnvelope {
        version: BRIDGE_IPC_VERSION,
        body: msg,
    };
    let text = toml::to_string(&envelope).map_err(|e| BridgeError::Codec(e.to_string()))?;
    let payload = text.as_bytes();
    if payload.len() > MAX_BRIDGE_IPC_FRAME_BYTES {
        return Err(BridgeError::FrameTooLarge { len: payload.len() });
    }
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

/// Decode a single length-prefixed TOML IPC frame from `bytes`, returning `(message, consumed)`.
pub fn decode_ipc_frame<T: for<'de> Deserialize<'de>>(
    bytes: &[u8],
) -> Result<(T, usize), BridgeError> {
    if bytes.len() < 4 {
        return Err(BridgeError::TruncatedFrame(
            "missing 4-byte frame length prefix".to_owned(),
        ));
    }
    let len = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    if len > MAX_BRIDGE_IPC_FRAME_BYTES {
        return Err(BridgeError::FrameTooLarge { len });
    }
    let total = 4usize
        .checked_add(len)
        .ok_or(BridgeError::FrameTooLarge { len })?;
    if bytes.len() < total {
        return Err(BridgeError::TruncatedFrame(format!(
            "expected {len} payload bytes, have {}",
            bytes.len() - 4
        )));
    }
    let text =
        std::str::from_utf8(&bytes[4..total]).map_err(|e| BridgeError::Codec(e.to_string()))?;
    let envelope: IpcEnvelope<T> =
        toml::from_str(text).map_err(|e| BridgeError::Codec(e.to_string()))?;
    if envelope.version != BRIDGE_IPC_VERSION {
        return Err(BridgeError::VersionMismatch {
            got: envelope.version,
        });
    }
    Ok((envelope.body, total))
}

/// Transport abstraction connecting [`BridgeCGameModule`] to an out-of-process 32-bit worker
/// (Unix domain socket / named pipe / stdio pipe, or an in-memory mock in tests).
pub trait BridgeTransport {
    /// Send a single request frame to the worker and receive its next response frame.
    fn round_trip(&mut self, request: &BridgeIpcRequest) -> Result<BridgeIpcResponse, BridgeError>;
}

/// [`CGameModule`] implementation backed by an out-of-process native module worker over
/// [`BridgeTransport`]. Keeps the host crash-isolated and preserves ADR #2's
/// [`ClientEngineApi`] boundary.
pub struct BridgeCGameModule<T: BridgeTransport> {
    mod_name: String,
    transport: T,
    initialized: bool,
    worker_arch: Option<BinaryArch>,
    latest_entities: Vec<InterpolatedEntity>,
}

impl<T: BridgeTransport> BridgeCGameModule<T> {
    /// Construct a new bridge module targeting `mod_name` over `transport`.
    #[must_use]
    pub fn new(mod_name: impl Into<String>, transport: T) -> Self {
        Self {
            mod_name: mod_name.into(),
            transport,
            initialized: false,
            worker_arch: None,
            latest_entities: Vec::new(),
        }
    }

    /// Worker architecture reported during handshake, if initialized.
    #[must_use]
    pub const fn worker_arch(&self) -> Option<BinaryArch> {
        self.worker_arch
    }

    fn execute_with_callbacks(
        &mut self,
        initial: BridgeIpcRequest,
        engine: &mut dyn ClientEngineApi,
    ) -> Result<BridgeIpcResponse, CGameError> {
        let mut resp = self
            .transport
            .round_trip(&initial)
            .map_err(|e| CGameError::InvalidSnapshot(e.to_string()))?;
        for _ in 0..MAX_ENGINE_CALLBACKS_PER_CALL {
            let BridgeIpcResponse::EngineCallback(cb) = resp else {
                return Ok(resp);
            };
            let reply = match cb {
                BridgeEngineCallback::ServerTimeMs => BridgeIpcRequest::CallbackResult {
                    value: None,
                    int_value: Some(engine.server_time_ms()),
                },
                BridgeEngineCallback::GetCvar { name } => BridgeIpcRequest::CallbackResult {
                    value: engine.get_cvar(&name),
                    int_value: None,
                },
                BridgeEngineCallback::SetCvar { name, value } => {
                    engine.set_cvar(&name, &value);
                    BridgeIpcRequest::CallbackResult {
                        value: None,
                        int_value: None,
                    }
                }
                BridgeEngineCallback::GetConfigstring { index } => {
                    BridgeIpcRequest::CallbackResult {
                        value: engine.get_configstring(index).map(str::to_owned),
                        int_value: None,
                    }
                }
                BridgeEngineCallback::SendClientCommand { command } => {
                    engine.send_client_command(&command);
                    BridgeIpcRequest::CallbackResult {
                        value: None,
                        int_value: None,
                    }
                }
            };
            resp = self
                .transport
                .round_trip(&reply)
                .map_err(|e| CGameError::InvalidSnapshot(e.to_string()))?;
        }
        Err(CGameError::InvalidSnapshot(
            BridgeError::CallbackLimitExceeded.to_string(),
        ))
    }
}

impl<T: BridgeTransport> CGameModule for BridgeCGameModule<T> {
    fn init(&mut self, engine: &mut dyn ClientEngineApi) -> Result<(), CGameError> {
        let hello = BridgeIpcRequest::Hello {
            version: BRIDGE_IPC_VERSION,
            mod_name: self.mod_name.clone(),
        };
        match self
            .transport
            .round_trip(&hello)
            .map_err(|e| CGameError::InvalidSnapshot(e.to_string()))?
        {
            BridgeIpcResponse::HelloAck { version, arch } => {
                if version != BRIDGE_IPC_VERSION {
                    return Err(CGameError::InvalidSnapshot(
                        BridgeError::VersionMismatch { got: version }.to_string(),
                    ));
                }
                self.worker_arch = Some(arch);
            }
            BridgeIpcResponse::Error(msg) => return Err(CGameError::InvalidSnapshot(msg)),
            other => {
                return Err(CGameError::InvalidSnapshot(format!(
                    "unexpected bridge handshake response: {other:?}"
                )));
            }
        }
        match self.execute_with_callbacks(BridgeIpcRequest::Init, engine)? {
            BridgeIpcResponse::Ok => {
                self.initialized = true;
                Ok(())
            }
            BridgeIpcResponse::Error(msg) => Err(CGameError::InvalidSnapshot(msg)),
            other => Err(CGameError::InvalidSnapshot(format!(
                "unexpected bridge init response: {other:?}"
            ))),
        }
    }

    fn shutdown(&mut self) {
        if self.initialized {
            let _ = self.transport.round_trip(&BridgeIpcRequest::Shutdown);
        }
        self.initialized = false;
        self.latest_entities.clear();
    }

    fn on_gamestate(&mut self, gamestate: &Gamestate) -> Result<(), CGameError> {
        if !self.initialized {
            return Err(CGameError::NotInitialized);
        }
        match self
            .transport
            .round_trip(&BridgeIpcRequest::OnGamestate {
                gamestate: gamestate.clone(),
            })
            .map_err(|e| CGameError::InvalidSnapshot(e.to_string()))?
        {
            BridgeIpcResponse::Ok => Ok(()),
            BridgeIpcResponse::Error(msg) => Err(CGameError::InvalidSnapshot(msg)),
            other => Err(CGameError::InvalidSnapshot(format!(
                "unexpected bridge on_gamestate response: {other:?}"
            ))),
        }
    }

    fn on_configstring(&mut self, index: u16, value: &str) -> Result<(), CGameError> {
        if !self.initialized {
            return Err(CGameError::NotInitialized);
        }
        match self
            .transport
            .round_trip(&BridgeIpcRequest::OnConfigstring {
                index,
                value: value.to_owned(),
            })
            .map_err(|e| CGameError::InvalidConfigstring {
                index,
                reason: e.to_string(),
            })? {
            BridgeIpcResponse::Ok => Ok(()),
            BridgeIpcResponse::Error(reason) => {
                Err(CGameError::InvalidConfigstring { index, reason })
            }
            other => Err(CGameError::InvalidConfigstring {
                index,
                reason: format!("unexpected bridge response: {other:?}"),
            }),
        }
    }

    fn on_server_command(&mut self, command: &str) -> Result<CGameOutput, CGameError> {
        if !self.initialized {
            return Err(CGameError::NotInitialized);
        }
        match self
            .transport
            .round_trip(&BridgeIpcRequest::OnServerCommand {
                command: command.to_owned(),
            })
            .map_err(|e| CGameError::InvalidSnapshot(e.to_string()))?
        {
            BridgeIpcResponse::CommandOutput { output } => Ok(*output),
            BridgeIpcResponse::Ok => Ok(CGameOutput::default()),
            BridgeIpcResponse::Error(msg) => Err(CGameError::InvalidSnapshot(msg)),
            other => Err(CGameError::InvalidSnapshot(format!(
                "unexpected bridge on_server_command response: {other:?}"
            ))),
        }
    }

    fn on_snapshot(&mut self, snapshot: Arc<Snapshot>) -> Result<(), CGameError> {
        if !self.initialized {
            return Err(CGameError::NotInitialized);
        }
        match self
            .transport
            .round_trip(&BridgeIpcRequest::OnSnapshot {
                snapshot: Box::new((*snapshot).clone()),
            })
            .map_err(|e| CGameError::InvalidSnapshot(e.to_string()))?
        {
            BridgeIpcResponse::Ok => Ok(()),
            BridgeIpcResponse::Error(msg) => Err(CGameError::InvalidSnapshot(msg)),
            other => Err(CGameError::InvalidSnapshot(format!(
                "unexpected bridge on_snapshot response: {other:?}"
            ))),
        }
    }

    fn push_usercmd(&mut self, cmd: UserCmd) -> i32 {
        if !self.initialized {
            return 0;
        }
        match self
            .transport
            .round_trip(&BridgeIpcRequest::PushUserCmd { cmd })
        {
            Ok(BridgeIpcResponse::UserCmdAck { cmd_number }) => cmd_number,
            _ => 0,
        }
    }

    fn frame(
        &mut self,
        engine: &mut dyn ClientEngineApi,
        input: CGameFrameInput,
    ) -> Result<CGameOutput, CGameError> {
        if !self.initialized {
            return Err(CGameError::NotInitialized);
        }
        let req = BridgeIpcRequest::Frame {
            cg_time_ms: input.cg_time_ms,
            sub_ms: input.sub_ms,
            tick_interval_ms: input.tick_interval_ms,
            live_view_angles_deg: input.live_view_angles_deg,
            dt_sec: input.dt_sec,
            look_delta_deg: [input.look_delta_deg.x, input.look_delta_deg.y],
            base_fov_deg: input.base_fov_deg,
        };
        match self.execute_with_callbacks(req, engine)? {
            BridgeIpcResponse::FrameOutput { output, entities } => {
                self.latest_entities = entities;
                if engine.wants_submit_output() {
                    engine.submit_output((*output).clone());
                }
                Ok(*output)
            }
            BridgeIpcResponse::Error(msg) => Err(CGameError::InvalidSnapshot(msg)),
            other => Err(CGameError::InvalidSnapshot(format!(
                "unexpected bridge frame response: {other:?}"
            ))),
        }
    }

    fn interpolated_entities(&self) -> &[InterpolatedEntity] {
        &self.latest_entities
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;
    use crate::engine_api::RecordingEngineApi;

    #[test]
    fn inspect_binary_arch_detects_elf_and_pe_headers_safely() {
        // ELF32 x86 (i386)
        let mut elf32 = vec![0u8; 20];
        elf32[0..4].copy_from_slice(b"\x7fELF");
        elf32[4] = 1; // 32-bit
        elf32[5] = 1; // little-endian
        elf32[18..20].copy_from_slice(&3u16.to_le_bytes());
        assert_eq!(inspect_binary_arch(&elf32), BinaryArch::X86_32);

        // ELF64 x86_64
        let mut elf64 = vec![0u8; 20];
        elf64[0..4].copy_from_slice(b"\x7fELF");
        elf64[4] = 2;
        elf64[5] = 1;
        elf64[18..20].copy_from_slice(&62u16.to_le_bytes());
        assert_eq!(inspect_binary_arch(&elf64), BinaryArch::X86_64);

        // ELF64 aarch64
        elf64[18..20].copy_from_slice(&183u16.to_le_bytes());
        assert_eq!(inspect_binary_arch(&elf64), BinaryArch::Aarch64);

        // PE32 x86 (.dll)
        let mut pe32 = vec![0u8; 0x80];
        pe32[0..2].copy_from_slice(b"MZ");
        pe32[0x3c..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        pe32[0x40..0x44].copy_from_slice(b"PE\0\0");
        pe32[0x44..0x46].copy_from_slice(&0x014cu16.to_le_bytes());
        assert_eq!(inspect_binary_arch(&pe32), BinaryArch::X86_32);

        // PE32+ x86_64
        pe32[0x44..0x46].copy_from_slice(&0x8664u16.to_le_bytes());
        assert_eq!(inspect_binary_arch(&pe32), BinaryArch::X86_64);

        // Malicious / truncated headers never panic
        assert_eq!(inspect_binary_arch(&[]), BinaryArch::Unknown);
        assert_eq!(inspect_binary_arch(b"MZ"), BinaryArch::Unknown);
        let mut bad_pe = vec![0u8; 0x40];
        bad_pe[0..2].copy_from_slice(b"MZ");
        bad_pe[0x3c..0x40].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(inspect_binary_arch(&bad_pe), BinaryArch::Unknown);
    }

    #[test]
    fn trust_policy_fails_closed_by_default_and_honors_pinned_hashes() {
        let hash = "a".repeat(64);
        assert_eq!(
            NativeBridgeTrustPolicy::Deny.authorize(&hash, true),
            TrustDecision::Denied
        );
        assert_eq!(
            NativeBridgeTrustPolicy::PromptUser.authorize(&hash, false),
            TrustDecision::NeedsUserConsent
        );
        assert_eq!(
            NativeBridgeTrustPolicy::PromptUser.authorize(&hash, true),
            TrustDecision::Allowed
        );
        assert_eq!(
            NativeBridgeTrustPolicy::PromptUser.authorize("not-a-sha256", true),
            TrustDecision::Denied
        );

        let mut pinned = BTreeSet::new();
        pinned.insert(hash.clone());
        let policy = NativeBridgeTrustPolicy::AllowPinnedHashes {
            allowed_sha256: pinned,
        };
        assert_eq!(
            policy.authorize(&hash.to_ascii_uppercase(), false),
            TrustDecision::Allowed
        );
        assert_eq!(
            policy.authorize(&"b".repeat(64), true),
            TrustDecision::Denied
        );
    }

    #[test]
    fn ipc_frame_round_trips_and_rejects_oversized_frames() {
        let req = BridgeIpcRequest::Hello {
            version: BRIDGE_IPC_VERSION,
            mod_name: "etpro".to_owned(),
        };
        let encoded = encode_ipc_frame(&req).unwrap();
        let (decoded, consumed): (BridgeIpcRequest, usize) = decode_ipc_frame(&encoded).unwrap();
        assert_eq!(consumed, encoded.len());
        assert!(matches!(
            decoded,
            BridgeIpcRequest::Hello { version: 1, ref mod_name } if mod_name == "etpro"
        ));

        let bogus_len = ((MAX_BRIDGE_IPC_FRAME_BYTES as u32) + 1).to_le_bytes();
        assert!(matches!(
            decode_ipc_frame::<BridgeIpcRequest>(&bogus_len),
            Err(BridgeError::FrameTooLarge { .. })
        ));
        assert!(matches!(
            decode_ipc_frame::<BridgeIpcRequest>(&[1, 0]),
            Err(BridgeError::TruncatedFrame(_))
        ));
    }

    struct MockTransport {
        responses: VecDeque<Result<BridgeIpcResponse, BridgeError>>,
        received: Vec<BridgeIpcRequest>,
    }

    impl BridgeTransport for MockTransport {
        fn round_trip(
            &mut self,
            request: &BridgeIpcRequest,
        ) -> Result<BridgeIpcResponse, BridgeError> {
            self.received.push(request.clone());
            self.responses
                .pop_front()
                .unwrap_or_else(|| Err(BridgeError::Disconnected("eof".to_owned())))
        }
    }

    #[test]
    fn bridge_cgame_module_executes_callbacks_and_contains_worker_crash() {
        let transport = MockTransport {
            responses: VecDeque::from([
                Ok(BridgeIpcResponse::HelloAck {
                    version: BRIDGE_IPC_VERSION,
                    arch: BinaryArch::X86_32,
                }),
                Ok(BridgeIpcResponse::EngineCallback(
                    BridgeEngineCallback::GetCvar {
                        name: "b_hitsounds".to_owned(),
                    },
                )),
                Ok(BridgeIpcResponse::EngineCallback(
                    BridgeEngineCallback::SendClientCommand {
                        command: "etpro_ready".to_owned(),
                    },
                )),
                Ok(BridgeIpcResponse::Ok),
                Ok(BridgeIpcResponse::FrameOutput {
                    output: Box::default(),
                    entities: Vec::new(),
                }),
                Err(BridgeError::Disconnected("worker segfaulted".to_owned())),
            ]),
            received: Vec::new(),
        };

        let mut engine = RecordingEngineApi::default();
        engine.set_cvar("b_hitsounds", "1");

        let mut module = BridgeCGameModule::new("etpro", transport);
        module.init(&mut engine).unwrap();
        assert_eq!(module.worker_arch(), Some(BinaryArch::X86_32));
        assert_eq!(engine.sent_commands, vec!["etpro_ready".to_owned()]);

        let _ = module
            .frame(&mut engine, CGameFrameInput::default())
            .unwrap();
        assert_eq!(engine.submitted_outputs.len(), 1);

        // Simulated worker crash returns a clean CGameError instead of panicking.
        let err = module
            .on_server_command("cp \"test\"")
            .expect_err("crash must surface as error");
        assert!(err.to_string().contains("worker segfaulted"));
    }
}
