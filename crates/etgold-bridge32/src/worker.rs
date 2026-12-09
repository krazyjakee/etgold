//! Stdin/stdout IPC server loop executed by the `etgold-bridge32` worker process (#247).

use std::io::{self, Read, Write};
use std::path::PathBuf;

use etgold_cgame::{
    BRIDGE_IPC_VERSION, BinaryArch, BridgeEngineCallback, BridgeError, BridgeIpcRequest,
    BridgeIpcResponse, CGameOutput, MAX_BRIDGE_IPC_FRAME_BYTES, decode_ipc_frame, encode_ipc_frame,
};

use crate::loader::{LoadedNativeCGame, cgame_export};
use crate::sandbox::{SandboxConfig, apply_worker_sandbox};

/// Runtime configuration parsed from `etgold-bridge32` CLI arguments.
#[derive(Debug, Clone, Default)]
pub struct WorkerConfig {
    /// Target mod identifier (`"etpro"`, `"jaymod"`, `"silent"`, `"nitmod"`, ...).
    pub mod_name: String,
    /// Optional path to a native `cgame` `.so`/`.dll` to `dlopen` after sandboxing.
    pub module_path: Option<PathBuf>,
    /// Optional OS sandbox configuration.
    pub sandbox: Option<SandboxConfig>,
}

fn read_frame<R: Read>(reader: &mut R) -> Result<Option<BridgeIpcRequest>, BridgeError> {
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(BridgeError::Disconnected(e.to_string())),
    }
    let len = u32::from_le_bytes(len_buf) as usize;
    if len > MAX_BRIDGE_IPC_FRAME_BYTES {
        return Err(BridgeError::FrameTooLarge { len });
    }
    let mut frame = vec![0u8; 4 + len];
    frame[..4].copy_from_slice(&len_buf);
    reader
        .read_exact(&mut frame[4..])
        .map_err(|e| BridgeError::Disconnected(e.to_string()))?;
    let (req, _) = decode_ipc_frame(&frame)?;
    Ok(Some(req))
}

fn write_frame<W: Write>(writer: &mut W, resp: &BridgeIpcResponse) -> Result<(), BridgeError> {
    let encoded = encode_ipc_frame(resp)?;
    writer
        .write_all(&encoded)
        .map_err(|e| BridgeError::Disconnected(e.to_string()))?;
    writer
        .flush()
        .map_err(|e| BridgeError::Disconnected(e.to_string()))?;
    Ok(())
}

/// Run the `etgold-bridge32` length-prefixed IPC loop over `reader` / `writer`.
pub fn run_stdio_worker<R: Read, W: Write>(
    cfg: &WorkerConfig,
    reader: &mut R,
    writer: &mut W,
) -> Result<(), BridgeError> {
    if let Some(ref sb) = cfg.sandbox {
        apply_worker_sandbox(sb).map_err(BridgeError::Disconnected)?;
    }

    let loaded_module = match cfg.module_path {
        Some(ref path) => Some(LoadedNativeCGame::load(path)?),
        None => None,
    };

    let mut cmd_counter: i32 = 0;

    while let Some(req) = read_frame(reader)? {
        match req {
            BridgeIpcRequest::Hello { version, .. } => {
                if version != BRIDGE_IPC_VERSION {
                    write_frame(
                        writer,
                        &BridgeIpcResponse::Error(format!(
                            "unsupported IPC version {version} (expected {BRIDGE_IPC_VERSION})"
                        )),
                    )?;
                    continue;
                }
                write_frame(
                    writer,
                    &BridgeIpcResponse::HelloAck {
                        version: BRIDGE_IPC_VERSION,
                        arch: BinaryArch::host(),
                    },
                )?;
            }
            BridgeIpcRequest::Init => {
                // Demonstrate a live round-trip engine callback (`get_cvar("b_hitsounds")`)
                // during `Init` so host <-> worker syscall routing is exercised on startup.
                write_frame(
                    writer,
                    &BridgeIpcResponse::EngineCallback(BridgeEngineCallback::GetCvar {
                        name: "b_hitsounds".to_owned(),
                    }),
                )?;
                let _ = read_frame(reader)?;

                if let Some(ref module) = loaded_module {
                    let rc = module.call(cgame_export::CG_INIT, 0, 0, 0, 0);
                    if rc < 0 {
                        write_frame(
                            writer,
                            &BridgeIpcResponse::Error(format!(
                                "native module CG_INIT failed with code {rc}"
                            )),
                        )?;
                        continue;
                    }
                }
                write_frame(writer, &BridgeIpcResponse::Ok)?;
            }
            BridgeIpcRequest::Shutdown => {
                if let Some(ref module) = loaded_module {
                    let _ = module.call(cgame_export::CG_SHUTDOWN, 0, 0, 0, 0);
                }
                write_frame(writer, &BridgeIpcResponse::Ok)?;
                break;
            }
            BridgeIpcRequest::OnGamestate { .. }
            | BridgeIpcRequest::OnConfigstring { .. }
            | BridgeIpcRequest::OnSnapshot { .. } => {
                write_frame(writer, &BridgeIpcResponse::Ok)?;
            }
            BridgeIpcRequest::OnServerCommand { command } => {
                if let Some(ref module) = loaded_module {
                    // Forward `CG_CONSOLE_COMMAND` with a sentinel arg when testing crash
                    // containment (`__etgold_bridge_crash` -> code 9999).
                    let arg = if command == "__etgold_bridge_crash" {
                        9999
                    } else {
                        0
                    };
                    let _ = module.call(cgame_export::CG_CONSOLE_COMMAND, arg, 0, 0, 0);
                } else if command == "__etgold_bridge_crash" {
                    // Explicit crash-containment test hook when running without an external `.so`.
                    std::process::abort();
                }
                write_frame(
                    writer,
                    &BridgeIpcResponse::CommandOutput {
                        output: Box::new(CGameOutput::default()),
                    },
                )?;
            }
            BridgeIpcRequest::PushUserCmd { .. } => {
                cmd_counter = cmd_counter.saturating_add(1);
                write_frame(
                    writer,
                    &BridgeIpcResponse::UserCmdAck {
                        cmd_number: cmd_counter,
                    },
                )?;
            }
            BridgeIpcRequest::Frame { cg_time_ms, .. } => {
                if let Some(ref module) = loaded_module {
                    let _ = module.call(cgame_export::CG_DRAW_ACTIVE_FRAME, cg_time_ms, 0, 0, 0);
                }
                write_frame(
                    writer,
                    &BridgeIpcResponse::FrameOutput {
                        output: Box::new(CGameOutput::default()),
                        entities: Vec::new(),
                    },
                )?;
            }
            BridgeIpcRequest::CallbackResult { .. } => {
                write_frame(
                    writer,
                    &BridgeIpcResponse::Error("unexpected CallbackResult outside callback".into()),
                )?;
            }
        }
    }

    Ok(())
}
