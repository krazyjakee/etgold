//! `sv_pure 1` manifest metadata, pure-server enforcement state, and `cp` handshake formatting.

use std::path::PathBuf;

/// Longest `cp` command a client sends: `CL_SendPureChecksums` formats it into
/// `cMsg[MAX_INFO_VALUE]` (1024 bytes including the terminator).
pub const MAX_CP_COMMAND_LEN: usize = 1023;

/// Metadata and id Tech 3 checksums for a mounted `.pk3` archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PakInfo {
    /// Archive basename without the `.pk3` extension (e.g. `"pak0"`), matching `sv_pakNames`.
    pub name: String,
    /// Game directory containing this archive (e.g. `"etmain"`, `"legacy"`).
    pub game_dir: String,
    /// Full filesystem path to the `.pk3` file.
    pub path: PathBuf,
    /// Unkeyed id Tech 3 archive checksum (`Com_BlockChecksum` of entry CRC32 table as `i32`).
    pub checksum: i32,
    /// Keyed pure checksum (`Com_BlockChecksumKey` with server `checksum_feed` as `i32`).
    pub pure_checksum: i32,
    /// Number of non-directory file entries indexed from this archive.
    pub entry_count: usize,
}

impl PakInfo {
    /// Returns the archive filename including extension (e.g. `"pak0.pk3"`), if available.
    #[must_use]
    pub fn file_name(&self) -> Option<&str> {
        self.path.file_name().and_then(|n| n.to_str())
    }
}

/// Tracks `sv_pure 1` server pak restrictions and referenced paks for the `cp` handshake command.
#[derive(Debug, Clone, Default)]
pub struct PureState {
    pure_enabled: bool,
    checksum_feed: u32,
    sv_paks: Vec<i32>,
    sv_pak_names: Vec<String>,
    sv_referenced_paks: Vec<i32>,
    referenced_paks: Vec<i32>,
    referenced_pure_checksums: Vec<i32>,
}

impl PureState {
    /// Create a new non-pure state (`sv_pure 0`).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Configure pure server mode from server systeminfo (`sv_pure`, `checksumFeed`, `sv_paks`,
    /// `sv_pakNames`).
    ///
    /// If `sv_paks` is non-empty, `sv_pure 1` enforcement is enabled and only archives whose
    /// `checksum` is listed in `sv_paks` are readable. If `sv_paks` is empty, pure restriction
    /// is disabled. Calling this method resets previously tracked `referenced_paks`.
    pub fn set_pure_server(
        &mut self,
        checksum_feed: u32,
        sv_paks: &[i32],
        sv_pak_names: &[String],
    ) {
        self.set_pure_server_with_referenced(checksum_feed, sv_paks, sv_pak_names, &[]);
    }

    /// Configure pure server mode together with the server's `sv_referencedPaks` list for the
    /// active map, used to prevent unreferenced custom map `.pk3`s from overriding stock assets.
    pub fn set_pure_server_with_referenced(
        &mut self,
        checksum_feed: u32,
        sv_paks: &[i32],
        sv_pak_names: &[String],
        sv_referenced_paks: &[i32],
    ) {
        self.checksum_feed = checksum_feed;
        self.sv_paks = sv_paks.to_vec();
        self.sv_pak_names = sv_pak_names.to_vec();
        self.sv_referenced_paks = sv_referenced_paks.to_vec();
        self.pure_enabled = !sv_paks.is_empty();
        self.referenced_paks.clear();
        self.referenced_pure_checksums.clear();
    }

    /// Disable `sv_pure 1` enforcement and clear server pak lists and referenced paks.
    pub fn clear_pure_server(&mut self) {
        self.pure_enabled = false;
        self.checksum_feed = 0;
        self.sv_paks.clear();
        self.sv_pak_names.clear();
        self.sv_referenced_paks.clear();
        self.referenced_paks.clear();
        self.referenced_pure_checksums.clear();
    }

    /// Returns `true` if `sv_pure 1` enforcement is currently active.
    #[must_use]
    pub fn is_pure(&self) -> bool {
        self.pure_enabled
    }

    /// Current server `checksum_feed` used to key `pure_checksum`.
    #[must_use]
    pub fn checksum_feed(&self) -> u32 {
        self.checksum_feed
    }

    /// Server-authorized pak checksums (`sv_paks`) in server precedence order.
    #[must_use]
    pub fn sv_paks(&self) -> &[i32] {
        &self.sv_paks
    }

    /// Server-authorized pak names (`sv_pakNames`).
    #[must_use]
    pub fn sv_pak_names(&self) -> &[String] {
        &self.sv_pak_names
    }

    /// Server-referenced pak checksums (`sv_referencedPaks`) for the current map, if announced.
    #[must_use]
    pub fn sv_referenced_paks(&self) -> &[i32] {
        &self.sv_referenced_paks
    }

    /// Returns `true` if a pak with the given unkeyed `checksum` is permitted to be read.
    ///
    /// When `sv_pure` is disabled, all paks are allowed. When `sv_pure 1` is active, only paks
    /// whose checksum appears in `sv_paks` are allowed.
    #[must_use]
    pub fn is_pak_allowed(&self, checksum: i32) -> bool {
        if !self.pure_enabled {
            return true;
        }
        self.sv_paks.contains(&checksum)
    }

    /// Record that an asset was read from a pak with the given `(checksum, pure_checksum)`.
    ///
    /// Duplicate references to the same pak `checksum` are ignored, preserving first-reference
    /// order.
    pub fn record_referenced_pak(&mut self, checksum: i32, pure_checksum: i32) {
        if !self.referenced_paks.contains(&checksum) {
            self.referenced_paks.push(checksum);
            self.referenced_pure_checksums.push(pure_checksum);
        }
    }

    /// Clear tracked referenced paks (e.g. on map restart or server change).
    pub fn clear_referenced_paks(&mut self) {
        self.referenced_paks.clear();
        self.referenced_pure_checksums.clear();
    }

    /// Unkeyed checksums of paks referenced during asset reads.
    #[must_use]
    pub fn referenced_paks(&self) -> &[i32] {
        &self.referenced_paks
    }

    /// Keyed `pure_checksum` values of paks referenced during asset reads.
    #[must_use]
    pub fn referenced_pure_checksum_values(&self) -> &[i32] {
        &self.referenced_pure_checksums
    }

    /// Format space-separated `pure_checksum` values of all referenced paks, matching id Tech 3
    /// `FS_ReferencedPakPureChecksums`.
    #[must_use]
    pub fn referenced_pak_pure_checksums(&self) -> String {
        self.referenced_pure_checksums
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Build the W:ET client `cp` pure-checksum verification command for the given `server_id`,
    /// matching id Tech 3 / ET:Legacy `FS_ReferencedPakPureChecksums` + `SV_VerifyPaks_f`.
    ///
    /// Canonical id Tech 3 order: `"cp <server_id> <cgame_pure> <ui_pure> @ [<ref_pure>...] <digest>"`
    /// where `digest = checksum_feed ^ xor(ref_pures) ^ num_ref_pures`.
    ///
    /// `CL_SendPureChecksums` formats into `cMsg[MAX_INFO_VALUE]`, so the command never exceeds
    /// [`MAX_CP_COMMAND_LEN`] bytes. The engine simply truncates there, which on pak-heavy servers
    /// cuts off the trailing digest and gets the client kicked as unpure. Instead, referenced
    /// checksums that would not fit are left out and the digest covers only the emitted ones:
    /// `SV_VerifyPaks_f` only requires every sent checksum to be a server pak and the digest to
    /// match what was sent.
    #[must_use]
    pub fn build_cp_command_with_modules(
        &self,
        server_id: i32,
        cgame_pure_checksum: Option<i32>,
        ui_pure_checksum: Option<i32>,
    ) -> String {
        let mut command = format!("cp {server_id}");
        for pure in [cgame_pure_checksum, ui_pure_checksum]
            .into_iter()
            .flatten()
        {
            command.push_str(&format!(" {pure}"));
        }
        command.push_str(" @");

        let checksum_feed = self.checksum_feed as i32;
        let mut xor = 0i32;
        let mut emitted = 0usize;
        for &pure in &self.referenced_pure_checksums {
            let next_xor = xor ^ pure;
            let next_digest = checksum_feed ^ next_xor ^ (emitted as i32 + 1);
            let token = format!(" {pure}");
            let tail = format!(" {next_digest}");
            if command.len() + token.len() + tail.len() > MAX_CP_COMMAND_LEN {
                break;
            }
            command.push_str(&token);
            xor = next_xor;
            emitted += 1;
        }
        let digest = checksum_feed ^ xor ^ emitted as i32;
        command.push_str(&format!(" {digest}"));
        // Only reachable with an absurd prefix; never emit more than the engine buffer holds.
        command.truncate(MAX_CP_COMMAND_LEN);
        command
    }

    /// Build the W:ET client `cp` pure-checksum verification command for the given `server_id`.
    #[must_use]
    pub fn build_cp_command(&self, server_id: i32) -> String {
        self.build_cp_command_with_modules(server_id, None, None)
    }

    /// Identify required server paks (`sv_paks` / `sv_pak_names`) not currently present among
    /// `loaded_paks`.
    ///
    /// Returns `(pak_name, checksum)` pairs for each missing pak so the autodownload layer can
    /// fetch them.
    #[must_use]
    pub fn missing_paks(&self, loaded_paks: &[PakInfo]) -> Vec<(String, i32)> {
        let mut missing = Vec::new();
        for (idx, &checksum) in self.sv_paks.iter().enumerate() {
            let have_it = loaded_paks.iter().any(|p| p.checksum == checksum);
            if !have_it {
                let name = self
                    .sv_pak_names
                    .get(idx)
                    .cloned()
                    .unwrap_or_else(|| format!("unknown_{checksum}"));
                missing.push((name, checksum));
            }
        }
        missing
    }
}
