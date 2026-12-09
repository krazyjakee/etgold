//! Architecture inspection and out-of-process 32-bit `qagame` bridge host abstraction (#241).
//!
//! Classic closed-source W:ET mods (`etpro`, `jaymod`, `silent`, `nitmod`) ship 32-bit x86
//! `qagame.mp.i386.so` / `qagame_mp_x86.dll` libraries. Before attempting an in-process
//! `libloading::Library::new`, `etgold-server` inspects the binary's ELF/PE header via
//! [`inspect_file_arch`] so 32-bit modules on a 64-bit host produce a clear diagnostic and can
//! be routed through [`BridgeGameHost`] (implementing [`GameHost`]).

use std::fs::File;
use std::io::Read;
use std::path::Path;

use etgold_net::{EntityState, PlayerState};

use super::ffi_types::SnapshotEntityEntry;
use super::traits::{GameEngineBridge, GameHost};
use crate::error::ServerError;

/// Detected executable / shared-library CPU architecture from an ELF or PE binary header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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
    /// Returns the architecture of the running `etgold-server` process.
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

    /// Returns `true` when this binary is 32-bit x86 and the current server host is not 32-bit x86.
    #[must_use]
    pub const fn requires_32bit_bridge(self) -> bool {
        matches!(self, Self::X86_32) && !matches!(Self::host(), Self::X86_32)
    }

    /// Human-readable label for diagnostics and logs.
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

/// Inspects an in-memory ELF (`.so`) or PE (`.dll`) binary header without panicking on
/// truncated or hostile inputs.
#[must_use]
pub fn inspect_binary_arch(bytes: &[u8]) -> BinaryArch {
    if bytes.len() >= 20 && &bytes[0..4] == b"\x7fELF" {
        let class = bytes[4];
        let endian = bytes[5];
        let machine = match endian {
            1 => u16::from_le_bytes([bytes[18], bytes[19]]),
            2 => u16::from_be_bytes([bytes[18], bytes[19]]),
            _ => return BinaryArch::Unknown,
        };
        return match (class, machine) {
            (1, 3) => BinaryArch::X86_32,
            (2, 62) => BinaryArch::X86_64,
            (2, 183) => BinaryArch::Aarch64,
            _ => BinaryArch::Unknown,
        };
    }

    if bytes.len() >= 0x40 && &bytes[0..2] == b"MZ" {
        let pe_off =
            u32::from_le_bytes([bytes[0x3c], bytes[0x3d], bytes[0x3e], bytes[0x3f]]) as usize;
        if let Some(pe_hdr) = bytes.get(pe_off..pe_off.saturating_add(6))
            && &pe_hdr[0..4] == b"PE\0\0"
        {
            let machine = u16::from_le_bytes([pe_hdr[4], pe_hdr[5]]);
            return match machine {
                0x014c => BinaryArch::X86_32,
                0x8664 => BinaryArch::X86_64,
                0xaa64 => BinaryArch::Aarch64,
                _ => BinaryArch::Unknown,
            };
        }
    }

    BinaryArch::Unknown
}

/// Read up to 4 KiB from `path` and inspect its ELF/PE architecture.
#[must_use]
pub fn inspect_file_arch(path: &Path) -> BinaryArch {
    let Ok(mut file) = File::open(path) else {
        return BinaryArch::Unknown;
    };
    let mut header = vec![0u8; 4096];
    let Ok(n) = file.read(&mut header) else {
        return BinaryArch::Unknown;
    };
    inspect_binary_arch(&header[..n])
}

/// Transport trait implemented by an out-of-process 32-bit `qagame` worker bridge.
pub trait QagameBridgeTransport: Send {
    /// Initialize the remote 32-bit `qagame` module (`GAME_INIT`).
    fn init(
        &mut self,
        level_time: i32,
        random_seed: i32,
        restart: bool,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError>;
    /// Shut down the remote `qagame` module (`GAME_SHUTDOWN`).
    fn shutdown(&mut self, restart: bool, engine: &mut dyn GameEngineBridge);
    /// Forward `GAME_CLIENT_CONNECT`.
    fn client_connect(
        &mut self,
        client_num: i32,
        first_time: bool,
        is_bot: bool,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<Option<String>, ServerError>;
    /// Forward `GAME_CLIENT_BEGIN`.
    fn client_begin(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError>;
    /// Forward `GAME_CLIENT_USERINFO_CHANGED`.
    fn client_userinfo_changed(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError>;
    /// Forward `GAME_CLIENT_DISCONNECT`.
    fn client_disconnect(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError>;
    /// Forward `GAME_CLIENT_COMMAND`.
    fn client_command(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError>;
    /// Forward `GAME_CLIENT_THINK`.
    fn client_think(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError>;
    /// Forward `GAME_RUN_FRAME`.
    fn run_frame(
        &mut self,
        level_time: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError>;
    /// Forward `GAME_CONSOLE_COMMAND`.
    fn console_command(&mut self, engine: &mut dyn GameEngineBridge) -> Result<bool, ServerError>;
    /// Fetch playerstate for `client_num` from the worker.
    fn client_player_state(&self, client_num: i32) -> PlayerState;
    /// Fetch active snapshot entities from the worker.
    fn snapshot_entities(&self) -> Vec<EntityState>;
    /// Fetch active snapshot entities with visibility metadata from the worker.
    fn snapshot_entities_with_meta(&self) -> Option<Vec<SnapshotEntityEntry>> {
        None
    }
}

/// [`GameHost`] adapter delegating to an out-of-process 32-bit `qagame` worker over
/// [`QagameBridgeTransport`].
pub struct BridgeGameHost<T: QagameBridgeTransport> {
    mod_name: String,
    transport: T,
}

impl<T: QagameBridgeTransport> BridgeGameHost<T> {
    /// Construct a new [`BridgeGameHost`] for `mod_name` backed by `transport`.
    #[must_use]
    pub fn new(mod_name: impl Into<String>, transport: T) -> Self {
        Self {
            mod_name: mod_name.into(),
            transport,
        }
    }

    /// Mod identifier served by this bridged host (`"etpro"`, `"jaymod"`, `"silent"`, `"nitmod"`).
    #[must_use]
    pub fn mod_name(&self) -> &str {
        &self.mod_name
    }
}

impl<T: QagameBridgeTransport> GameHost for BridgeGameHost<T> {
    fn init(
        &mut self,
        level_time: i32,
        random_seed: i32,
        restart: bool,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        self.transport
            .init(level_time, random_seed, restart, engine)
    }

    fn shutdown(&mut self, restart: bool, engine: &mut dyn GameEngineBridge) {
        self.transport.shutdown(restart, engine);
    }

    fn client_connect(
        &mut self,
        client_num: i32,
        first_time: bool,
        is_bot: bool,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<Option<String>, ServerError> {
        self.transport
            .client_connect(client_num, first_time, is_bot, engine)
    }

    fn client_begin(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        self.transport.client_begin(client_num, engine)
    }

    fn client_userinfo_changed(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        self.transport.client_userinfo_changed(client_num, engine)
    }

    fn client_disconnect(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        self.transport.client_disconnect(client_num, engine)
    }

    fn client_command(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        self.transport.client_command(client_num, engine)
    }

    fn client_think(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        self.transport.client_think(client_num, engine)
    }

    fn run_frame(
        &mut self,
        level_time: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        self.transport.run_frame(level_time, engine)
    }

    fn console_command(&mut self, engine: &mut dyn GameEngineBridge) -> Result<bool, ServerError> {
        self.transport.console_command(engine)
    }

    fn client_player_state(&self, client_num: i32) -> PlayerState {
        self.transport.client_player_state(client_num)
    }

    fn snapshot_entities(&self) -> Vec<EntityState> {
        self.transport.snapshot_entities()
    }

    fn snapshot_entities_with_meta(&self) -> Vec<SnapshotEntityEntry> {
        if let Some(entries) = self.transport.snapshot_entities_with_meta() {
            return entries;
        }
        self.transport
            .snapshot_entities()
            .into_iter()
            .map(|entity| {
                let origin = entity.pos.tr_base;
                SnapshotEntityEntry {
                    entity,
                    sv_flags: 0,
                    single_client: 0,
                    client_mask: 0,
                    absmin: origin,
                    absmax: origin,
                    snapshot_callback: false,
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspect_binary_arch_identifies_32bit_and_64bit_qagame_headers() {
        let mut elf32 = vec![0u8; 20];
        elf32[0..4].copy_from_slice(b"\x7fELF");
        elf32[4] = 1;
        elf32[5] = 1;
        elf32[18..20].copy_from_slice(&3u16.to_le_bytes());
        assert_eq!(inspect_binary_arch(&elf32), BinaryArch::X86_32);

        let mut pe32 = vec![0u8; 0x80];
        pe32[0..2].copy_from_slice(b"MZ");
        pe32[0x3c..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        pe32[0x40..0x44].copy_from_slice(b"PE\0\0");
        pe32[0x44..0x46].copy_from_slice(&0x014cu16.to_le_bytes());
        assert_eq!(inspect_binary_arch(&pe32), BinaryArch::X86_32);
        assert_eq!(inspect_binary_arch(b"not-a-binary"), BinaryArch::Unknown);
    }
}
