//! Server-side `sv_pure 1` pak manifest, `cp` pure-checksum verification (`SV_VerifyPaks_f`),
//! and `.pk3` download streaming (`SV_BeginDownload_f` / `SV_WriteDownloadToClient`).

use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use etgold_net::{DL_FLAG_DISCON, DL_FLAG_URL, DownloadBlock, DownloadMessage};
use etgold_vfs::{PakInfo, Vfs};

/// UDP download block payload size (`MAX_DOWNLOAD_BLKSIZE` safe under `FRAGMENT_SIZE = 1300`).
pub const MAX_DOWNLOAD_BLOCK_SIZE: usize = 1024;
/// Maximum number of unacknowledged UDP download blocks allowed in flight (`MAX_DOWNLOAD_WINDOW`,
/// `48` as in ET:Legacy / ioquake3). Each block is acknowledged with its own reliable `nextdl`,
/// so ET:Legacy notes that a larger window overflows clients' reliable command buffers.
pub const MAX_DOWNLOAD_WINDOW: usize = 48;
/// Maximum `.pk3` size eligible for UDP block streaming (`65534` data blocks + trailing 0-byte EOF
/// block at index `65534`, strictly below `65535 == DLTYPE_WWW as u16` so block indices never wrap
/// or collide with `DLTYPE_WWW = -1`). Larger files require HTTP (`sv_wwwDownload`).
pub const MAX_UDP_DOWNLOAD_FILE_BYTES: u64 = 65_534 * (MAX_DOWNLOAD_BLOCK_SIZE as u64);
/// Maximum file size the server will offer to a client (512 MiB cap against OOM / abuse).
pub const MAX_DOWNLOAD_FILE_BYTES: u64 = 512 * 1024 * 1024;
/// Retransmission timeout for unacknowledged in-flight UDP download blocks.
pub const UDP_DOWNLOAD_RETRANSMIT_TIMEOUT: Duration = Duration::from_secs(1);
/// Stock base `.pk3` names in `etmain/` that servers never offer for download.
const STOCK_ETMAIN_PAKS: [&str; 4] = ["pak0", "pak1", "pak2", "mp_bin"];

/// Server `sv_pure` pak manifest published via `CS_SYSTEMINFO` and used to verify client `cp`
/// commands.
#[derive(Debug, Clone, Default)]
pub struct PureManifest {
    /// Server `checksumFeed` sent in `svc_gamestate`.
    pub checksum_feed: i32,
    /// All server-authorized `.pk3` archives in precedence order.
    pub paks: Vec<PakInfo>,
    /// Subset of `paks` referenced by the active map / mod (`sv_referencedPaks`).
    pub referenced_paks: Vec<PakInfo>,
    /// Fast lookup set of valid keyed `pure_checksum` values for `cp` validation.
    valid_pure_checksums: HashSet<i32>,
}

/// Outcome of validating a client's `cp` pure-checksum response (`SV_VerifyPaks_f`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PureVerifyResult {
    /// Client's `cp` command matched `server_id`, all pak checksums, and the XOR digest.
    Valid,
    /// Client sent a stale `server_id` (e.g. from a previous map) — ignore without kicking.
    StaleServerId { got: i32, expected: i32 },
    /// Client failed pure verification and should be dropped with the given reason.
    Invalid(String),
}

impl PureManifest {
    /// Build a server `sv_pure` manifest from `vfs`, re-keying all mounted paks with
    /// `checksum_feed` without enabling client-side `is_pure` filtering on the server's own VFS.
    #[must_use]
    pub fn from_vfs(vfs: &mut Vfs, checksum_feed: i32, _active_map: Option<&str>) -> Self {
        // Rekey every mounted pak in `vfs` with `checksum_feed` so `PakInfo::pure_checksum`
        // matches `Com_BlockChecksumKey(crc_bytes, checksum_feed)` while keeping loose server
        // files (maps, mapscripts, Lua scripts, configs) readable.
        vfs.rekey_server_paks(checksum_feed);

        let paks: Vec<PakInfo> = vfs
            .paks()
            .into_iter()
            .filter(|p| !is_quarantined_dlcache(&p.path))
            .collect();
        let referenced_paks = collect_referenced_paks(vfs);

        let valid_pure_checksums = paks.iter().map(|p| p.pure_checksum).collect();
        Self {
            checksum_feed,
            paks,
            referenced_paks,
            valid_pure_checksums,
        }
    }

    /// Refresh [`Self::referenced_paks`] from the `.pk3` archives actually read through `vfs`
    /// (typically called after map load + `GAME_INIT` to publish `sv_referencedPaks` and
    /// `sv_referencedPakNames`).
    ///
    /// Includes any non-quarantined pak that was actually read (including multi-map asset packs)
    /// and leaves [`Self::referenced_paks`] empty when no `.pk3` assets were read.
    pub fn refresh_referenced_from_vfs(&mut self, vfs: &Vfs) {
        self.referenced_paks = collect_referenced_paks(vfs);
    }

    /// Build a manifest directly from precomputed [`PakInfo`] entries (useful for unit tests).
    #[must_use]
    pub fn from_paks(
        checksum_feed: i32,
        paks: Vec<PakInfo>,
        referenced_paks: Vec<PakInfo>,
    ) -> Self {
        let valid_pure_checksums = paks.iter().map(|p| p.pure_checksum).collect();
        Self {
            checksum_feed,
            paks,
            referenced_paks,
            valid_pure_checksums,
        }
    }

    /// Space-separated `sv_paks` string (`FS_LoadedPakChecksums`).
    #[must_use]
    pub fn sv_paks_string(&self) -> String {
        join_i32s(self.paks.iter().map(|p| p.checksum))
    }

    /// Space-separated `sv_pakNames` string (`FS_LoadedPakNames`).
    #[must_use]
    pub fn sv_pak_names_string(&self) -> String {
        self.paks
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Space-separated `sv_referencedPaks` string (`FS_ReferencedPakChecksums`).
    #[must_use]
    pub fn sv_referenced_paks_string(&self) -> String {
        join_i32s(self.referenced_paks.iter().map(|p| p.checksum))
    }

    /// Space-separated `sv_referencedPakNames` string (`FS_ReferencedPakNames`, `"<game>/<name>"`).
    #[must_use]
    pub fn sv_referenced_pak_names_string(&self) -> String {
        self.referenced_paks
            .iter()
            .map(|p| format!("{}/{}", p.game_dir, p.name))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Resolve a client-requested `.pk3` download path (`"<game_dir>/<name>.pk3"`) to an authorized
    /// on-disk `.pk3` file, rejecting path traversal, non-`.pk3` paths, and stock `etmain` base
    /// archives.
    #[must_use]
    pub fn resolve_downloadable_pak(&self, requested_path: &str) -> Option<&PakInfo> {
        let normalized = normalize_download_pak_path(requested_path)?;
        self.paks.iter().find(|pak| {
            let pak_rel = format!("{}/{}.pk3", pak.game_dir, pak.name);
            pak_rel.eq_ignore_ascii_case(&normalized) && !is_stock_base_pak(pak)
        })
    }

    /// Verify a client `cp` reliable command (`SV_VerifyPaks_f`).
    ///
    /// Canonical id Tech 3 format:
    /// `"cp <server_id> [<cgame_pure> [<ui_pure>]] @ [<ref_pure>...] <digest>"`
    /// where `digest = checksum_feed ^ xor(ref_pures) ^ (ref_pures.len() as i32)`.
    #[must_use]
    pub fn verify_cp_command(&self, command: &str, expected_server_id: i32) -> PureVerifyResult {
        let mut tokens = command.split_whitespace();
        let Some(cmd) = tokens.next() else {
            return PureVerifyResult::Invalid("empty pure checksum response".to_owned());
        };
        if !cmd.eq_ignore_ascii_case("cp") {
            return PureVerifyResult::Invalid(format!("unexpected command '{cmd}'"));
        }
        let Some(server_id_str) = tokens.next() else {
            return PureVerifyResult::Invalid("missing server_id in cp command".to_owned());
        };
        let Ok(server_id) = server_id_str.parse::<i32>() else {
            return PureVerifyResult::Invalid("malformed server_id in cp command".to_owned());
        };
        if server_id != expected_server_id {
            return PureVerifyResult::StaleServerId {
                got: server_id,
                expected: expected_server_id,
            };
        }

        // If the server has no paks loaded (e.g. loose-dir test server), accept bare `cp <id>`.
        if self.paks.is_empty() {
            return PureVerifyResult::Valid;
        }

        let rest: Vec<&str> = tokens.collect();
        let Some(at_pos) = rest.iter().position(|&t| t == "@") else {
            return PureVerifyResult::Invalid(
                "Unpure client detected. Invalid .PK3 files referenced!".to_owned(),
            );
        };

        let mut attested_pures = HashSet::new();

        // Check module pure checksums before `@` (cgame / ui).
        for &tok in &rest[..at_pos] {
            let Ok(pure) = tok.parse::<i32>() else {
                return PureVerifyResult::Invalid("malformed module checksum in cp".to_owned());
            };
            if !self.valid_pure_checksums.contains(&pure) {
                return PureVerifyResult::Invalid(
                    "Unpure client detected. Invalid .PK3 files referenced!".to_owned(),
                );
            }
            attested_pures.insert(pure);
        }

        // Tokens after `@` are `<ref_pure_0> ... <ref_pure_N-1> <digest>`.
        let after_at = &rest[at_pos + 1..];
        let Some((digest_tok, ref_toks)) = after_at.split_last() else {
            return PureVerifyResult::Invalid("missing pure checksum digest".to_owned());
        };
        // Reject empty attested pak lists (`cp <server_id> @ <checksum_feed>`) whenever the server
        // has paks loaded so unpure clients cannot bypass verification using the public feed.
        if ref_toks.is_empty() {
            return PureVerifyResult::Invalid(
                "Unpure client detected. No referenced .PK3 files attested!".to_owned(),
            );
        }
        let Ok(client_digest) = digest_tok.parse::<i32>() else {
            return PureVerifyResult::Invalid("malformed pure checksum digest".to_owned());
        };

        let mut xor = 0i32;
        for &tok in ref_toks {
            let Ok(pure) = tok.parse::<i32>() else {
                return PureVerifyResult::Invalid("malformed referenced checksum in cp".to_owned());
            };
            if !self.valid_pure_checksums.contains(&pure) {
                return PureVerifyResult::Invalid(
                    "Unpure client detected. Invalid .PK3 files referenced!".to_owned(),
                );
            }
            attested_pures.insert(pure);
            xor ^= pure;
        }

        let expected_digest = self.checksum_feed ^ xor ^ (ref_toks.len() as i32);
        if client_digest != expected_digest {
            return PureVerifyResult::Invalid(
                "Unpure client detected. Invalid .PK3 files referenced!".to_owned(),
            );
        }

        // Verify the client attested every active map/mod pak referenced by the server.
        if !self.referenced_paks.is_empty()
            && !self
                .referenced_paks
                .iter()
                .all(|pak| attested_pures.contains(&pak.pure_checksum))
        {
            return PureVerifyResult::Invalid(
                "Unpure client detected. Missing required .PK3 files!".to_owned(),
            );
        }

        PureVerifyResult::Valid
    }
}

/// Explicit state machine for an active per-client `.pk3` download.
#[derive(Debug)]
pub enum ClientDownloadState {
    /// Streaming UDP blocks with sliding window (`MAX_DOWNLOAD_WINDOW`) and retransmission.
    Udp {
        /// Next sequential block index to transmit (`0..=eof_block + 1`).
        next_block: u32,
        /// Highest block index acknowledged by client `nextdl <block>`, or `None` before block 0.
        client_acked_block: Option<u32>,
        /// Block index of the mandatory trailing 0-byte EOF block.
        eof_block: u32,
        /// `true` once the trailing 0-byte EOF block has been emitted for the current pass.
        eof_sent: bool,
        /// Timestamp when the most recent UDP block was sent (drives retransmission timeout).
        last_send_at: Option<Instant>,
    },
    /// HTTP (`DLTYPE_WWW`) download redirect awaiting `wwwdl` lifecycle commands.
    WwwPending {
        /// One-shot `DownloadMessage::WwwRedirect` queued for transmission.
        pending_redirect: Option<DownloadMessage>,
        /// `true` once the client sent `wwwdl ack`.
        acked: bool,
        /// `true` if the active redirect already used `sv_wwwFallbackURL` (`DL_FLAG_URL`).
        is_fallback: bool,
        /// Optional fallback web page URL (`sv_wwwFallbackURL`) for `wwwdl fail`.
        fallback_url: String,
        /// Whether `DL_FLAG_DISCON` is enabled (`sv_wwwDlDisconnected`).
        disconnected: bool,
    },
    /// Terminal error state (emits one-shot `DownloadMessage::Error`, then remains idle).
    Error {
        /// One-shot `DownloadMessage::Error` queued for transmission.
        pending_error: Option<DownloadMessage>,
    },
}

/// Action for the server to execute after processing a client `wwwdl <subcmd>` command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WwwdlAction {
    /// Keep the download session active (e.g. `ack`, or transitioned to fallback URL / UDP).
    Continue,
    /// Download finished; clear `client.download = None` (e.g. `done`).
    ClearDownload,
    /// Drop the client cleanly with the given reason and clear `client.download`.
    Disconnect(&'static str),
    /// Command ignored (unknown subcommand or download is not in `WwwPending` state).
    Ignored,
}

/// Active per-client `.pk3` download state (`SV_WriteDownloadToClient`).
#[derive(Debug)]
pub struct ClientDownload {
    /// Relative requested path (`"<game_dir>/<name>.pk3"`).
    pub remote_name: String,
    /// Authorized on-disk path.
    pub file_path: PathBuf,
    /// Total file size in bytes.
    pub total_size: i32,
    /// Explicit transfer state (`Udp`, `WwwPending`, or `Error`).
    pub state: ClientDownloadState,
    /// Persistent open file handle for UDP streaming (avoids `File::open` on every 1 KiB block).
    file: Option<File>,
    /// Tracked byte position of [`Self::file`] so sequential block reads skip redundant seeks.
    file_offset: u64,
}

impl ClientDownload {
    /// Start a download session for `requested_path` against `manifest`.
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn begin(
        requested_path: &str,
        manifest: &PureManifest,
        allow_download: bool,
        www_enabled: bool,
        www_base_url: &str,
        www_disconnected: bool,
        www_fallback_url: &str,
        client_www_capable: bool,
    ) -> Self {
        if !allow_download {
            return Self::error(requested_path, "Server has downloads disabled.");
        }
        let Some(pak) = manifest.resolve_downloadable_pak(requested_path) else {
            return Self::error(
                requested_path,
                &format!("File \"{requested_path}\" not found on server for autodownloading."),
            );
        };
        let Ok(meta) = std::fs::metadata(&pak.path) else {
            return Self::error(requested_path, "Could not open requested file on server.");
        };
        let len = meta.len();
        if len == 0 || len > MAX_DOWNLOAD_FILE_BYTES || len > i32::MAX as u64 {
            return Self::error(requested_path, "Requested file size is out of bounds.");
        }
        let total_size = len as i32;
        let canonical_rel = format!("{}/{}.pk3", pak.game_dir, pak.name);

        if www_enabled {
            let base = www_base_url.trim().trim_end_matches('/');
            let fallback = www_fallback_url.trim();
            let discon_flag = if www_disconnected { DL_FLAG_DISCON } else { 0 };

            // Automated HTTP redirect (`sv_wwwBaseURL/<file>`) goes first for `cl_wwwDownload 1`
            // clients; `sv_wwwFallbackURL` + `DL_FLAG_URL` is reserved for `!client_www_capable`
            // clients or explicit `wwwdl fail` / `chkfail`.
            if client_www_capable && !base.is_empty() {
                let url = format!("{base}/{canonical_rel}");
                return Self {
                    remote_name: canonical_rel,
                    file_path: pak.path.clone(),
                    total_size,
                    state: ClientDownloadState::WwwPending {
                        pending_redirect: Some(DownloadMessage::WwwRedirect {
                            url,
                            size: total_size,
                            flags: discon_flag,
                        }),
                        acked: false,
                        is_fallback: false,
                        fallback_url: fallback.to_owned(),
                        disconnected: www_disconnected,
                    },
                    file: None,
                    file_offset: 0,
                };
            }
            if !client_www_capable && !fallback.is_empty() {
                return Self {
                    remote_name: canonical_rel,
                    file_path: pak.path.clone(),
                    total_size,
                    state: ClientDownloadState::WwwPending {
                        pending_redirect: Some(DownloadMessage::WwwRedirect {
                            url: fallback.to_owned(),
                            size: total_size,
                            flags: discon_flag | DL_FLAG_URL,
                        }),
                        acked: false,
                        is_fallback: true,
                        fallback_url: fallback.to_owned(),
                        disconnected: www_disconnected,
                    },
                    file: None,
                    file_offset: 0,
                };
            }
        }

        if len > MAX_UDP_DOWNLOAD_FILE_BYTES {
            return Self::error(
                requested_path,
                "Requested file exceeds maximum UDP download size; HTTP download (sv_wwwDownload) is required.",
            );
        }

        let Ok(file) = File::open(&pak.path) else {
            return Self::error(requested_path, "Could not open requested file on server.");
        };

        let eof_block = len.div_ceil(MAX_DOWNLOAD_BLOCK_SIZE as u64) as u32;
        Self {
            remote_name: canonical_rel,
            file_path: pak.path.clone(),
            total_size,
            state: ClientDownloadState::Udp {
                next_block: 0,
                client_acked_block: None,
                eof_block,
                eof_sent: false,
                last_send_at: None,
            },
            file: Some(file),
            file_offset: 0,
        }
    }

    fn error(requested_path: &str, reason: &str) -> Self {
        Self {
            remote_name: requested_path.to_owned(),
            file_path: PathBuf::new(),
            total_size: 0,
            state: ClientDownloadState::Error {
                pending_error: Some(DownloadMessage::Error(reason.to_owned())),
            },
            file: None,
            file_offset: 0,
        }
    }

    /// Returns `true` when this download currently holds an open on-disk file handle.
    #[must_use]
    pub const fn has_open_file(&self) -> bool {
        self.file.is_some()
    }

    /// Returns `true` while UDP blocks are being streamed (`SV_WriteDownloadToClient`); the
    /// client gets no snapshots meanwhile.
    #[must_use]
    pub const fn is_udp_streaming(&self) -> bool {
        matches!(self.state, ClientDownloadState::Udp { .. })
    }

    /// Returns `true` once a UDP download's trailing 0-byte EOF block has been acknowledged.
    #[must_use]
    pub const fn is_udp_complete(&self) -> bool {
        matches!(
            self.state,
            ClientDownloadState::Udp {
                client_acked_block: Some(ack),
                eof_block,
                ..
            } if ack >= eof_block
        )
    }

    /// Record a client `nextdl <block>` acknowledgement.
    ///
    /// Ignored unless the download is in [`ClientDownloadState::Udp`], preventing `nextdl` from
    /// bypassing `WwwPending` redirects or `Error` states. A duplicate `nextdl` rewinds
    /// `next_block` to immediately retransmit the missing block.
    pub fn ack_block(&mut self, block: u16) {
        let ClientDownloadState::Udp {
            next_block,
            client_acked_block,
            eof_block,
            eof_sent,
            last_send_at,
        } = &mut self.state
        else {
            return;
        };

        let ack = u32::from(block);
        if ack > *eof_block || ack >= *next_block {
            return;
        }
        if *client_acked_block == Some(ack) {
            // Duplicate `nextdl <block>` signals packet loss on `block + 1`: rewind immediately.
            let target = ack + 1;
            if target <= *eof_block {
                *next_block = target;
                *eof_sent = false;
                *last_send_at = None;
            }
            return;
        }
        if client_acked_block.is_none_or(|prev| ack > prev) {
            *client_acked_block = Some(ack);
            let min_next = ack + 1;
            if *next_block < min_next {
                *next_block = min_next;
            }
            if ack >= *eof_block {
                // Transfer complete: release the file descriptor immediately.
                self.file = None;
                self.file_offset = 0;
            }
        }
    }

    /// Handle a client `wwwdl <subcmd>` command (`ack`, `done`, `fail`, `bbl8r`, `chkfail`).
    pub fn handle_wwwdl(&mut self, subcmd: &str, allow_udp_fallback: bool) -> WwwdlAction {
        let ClientDownloadState::WwwPending {
            pending_redirect,
            acked,
            is_fallback,
            fallback_url,
            disconnected,
        } = &mut self.state
        else {
            return WwwdlAction::Ignored;
        };

        if subcmd.eq_ignore_ascii_case("ack") {
            *acked = true;
            return WwwdlAction::Continue;
        }
        if subcmd.eq_ignore_ascii_case("done") {
            return WwwdlAction::ClearDownload;
        }
        if subcmd.eq_ignore_ascii_case("bbl8r") {
            return WwwdlAction::Disconnect("Disconnected for HTTP download");
        }
        if subcmd.eq_ignore_ascii_case("fail") || subcmd.eq_ignore_ascii_case("chkfail") {
            if !*is_fallback && !fallback_url.is_empty() {
                let flags = DL_FLAG_URL | if *disconnected { DL_FLAG_DISCON } else { 0 };
                *pending_redirect = Some(DownloadMessage::WwwRedirect {
                    url: fallback_url.clone(),
                    size: self.total_size,
                    flags,
                });
                *is_fallback = true;
                *acked = false;
                return WwwdlAction::Continue;
            }
            if allow_udp_fallback
                && self.total_size > 0
                && (self.total_size as u64) <= MAX_UDP_DOWNLOAD_FILE_BYTES
                && let Ok(opened) = File::open(&self.file_path)
            {
                let eof_block =
                    (self.total_size as u64).div_ceil(MAX_DOWNLOAD_BLOCK_SIZE as u64) as u32;
                self.file = Some(opened);
                self.file_offset = 0;
                self.state = ClientDownloadState::Udp {
                    next_block: 0,
                    client_acked_block: None,
                    eof_block,
                    eof_sent: false,
                    last_send_at: None,
                };
                return WwwdlAction::Continue;
            }
            self.file = None;
            self.file_offset = 0;
            self.state = ClientDownloadState::Error {
                pending_error: Some(DownloadMessage::Error("HTTP download failed.".to_owned())),
            };
            return WwwdlAction::Disconnect("HTTP download failed");
        }

        WwwdlAction::Ignored
    }

    /// Produce the next `svc_download` message to include in a server packet at `now`, if ready.
    ///
    /// Enforces [`MAX_DOWNLOAD_WINDOW`] in-flight blocks, always emits the mandatory trailing
    /// 0-byte EOF block when `offset >= total`, and retransmits from the first unacknowledged
    /// block after [`UDP_DOWNLOAD_RETRANSMIT_TIMEOUT`] on packet loss.
    pub fn next_message_at(&mut self, now: Instant) -> Option<DownloadMessage> {
        let outcome = match &mut self.state {
            ClientDownloadState::WwwPending {
                pending_redirect, ..
            } => return pending_redirect.take(),
            ClientDownloadState::Error { pending_error } => return pending_error.take(),
            ClientDownloadState::Udp {
                next_block,
                client_acked_block,
                eof_block,
                eof_sent,
                last_send_at,
            } => {
                let first_unacked = client_acked_block.map_or(0, |b| b + 1);
                if first_unacked > *eof_block {
                    return None;
                }

                let in_flight = next_block.saturating_sub(first_unacked);
                let stalled = *eof_sent || in_flight >= MAX_DOWNLOAD_WINDOW as u32;
                if stalled {
                    if last_send_at.is_some_and(|t| {
                        now.saturating_duration_since(t) >= UDP_DOWNLOAD_RETRANSMIT_TIMEOUT
                    }) {
                        *next_block = first_unacked;
                        *eof_sent = false;
                    } else {
                        return None;
                    }
                }

                let block_idx = *next_block;
                let offset = u64::from(block_idx) * (MAX_DOWNLOAD_BLOCK_SIZE as u64);
                let total = self.total_size as u64;

                let data_res = if offset >= total {
                    *eof_sent = true;
                    Ok(Vec::new())
                } else {
                    let to_read = (total - offset).min(MAX_DOWNLOAD_BLOCK_SIZE as u64) as usize;
                    read_download_block_from_handle(
                        &mut self.file,
                        &mut self.file_offset,
                        &self.file_path,
                        offset,
                        to_read,
                    )
                };

                match data_res {
                    Ok(data) => {
                        *next_block = block_idx + 1;
                        *last_send_at = Some(now);
                        Ok(DownloadMessage::Block(DownloadBlock {
                            block: block_idx as u16,
                            total_size: (block_idx == 0).then_some(self.total_size),
                            data,
                        }))
                    }
                    Err(err_msg) => Err(err_msg),
                }
            }
        };

        match outcome {
            Ok(msg) => Some(msg),
            Err(err_msg) => {
                self.file = None;
                self.file_offset = 0;
                self.state = ClientDownloadState::Error {
                    pending_error: None,
                };
                Some(DownloadMessage::Error(err_msg.to_owned()))
            }
        }
    }
}

/// Server-wide UDP download bandwidth budget (`sv_dlRate` in KB/s, `SV_SendQueuedPackets`).
///
/// Refilled once per server frame; every UDP download datagram spends its size. Unused allowance
/// carries over for at most [`Self::MAX_CARRY`] so an idle server does not burst.
#[derive(Debug, Clone, Default)]
pub struct DownloadRateLimiter {
    /// Remaining bytes this frame (may dip one datagram below zero); `None` = unlimited.
    allowance: Option<i64>,
    last_refill: Option<Instant>,
}

impl DownloadRateLimiter {
    /// Longest stretch of unused allowance kept (at least one frame at the `sv_fps 10` minimum).
    pub const MAX_CARRY: Duration = Duration::from_millis(100);

    /// Adds the allowance earned since the previous refill at `rate_kbps` KB/s (`0` = unlimited).
    pub fn refill(&mut self, now: Instant, rate_kbps: u32) {
        let elapsed = self
            .last_refill
            .map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
        self.last_refill = Some(now);
        if rate_kbps == 0 {
            self.allowance = None;
            return;
        }
        let bytes_per_sec = u128::from(rate_kbps) * 1024;
        let bytes_in = |d: Duration| {
            i64::try_from(bytes_per_sec * d.as_micros() / 1_000_000).unwrap_or(i64::MAX)
        };
        let earned = self
            .allowance
            .unwrap_or(0)
            .saturating_add(bytes_in(elapsed));
        self.allowance = Some(earned.min(bytes_in(Self::MAX_CARRY)));
    }

    /// Whether another download datagram may be sent this frame.
    #[must_use]
    pub fn has_allowance(&self) -> bool {
        self.allowance.is_none_or(|bytes| bytes > 0)
    }

    /// Spends `bytes` of the allowance.
    pub fn spend(&mut self, bytes: usize) {
        if let Some(allowance) = self.allowance.as_mut() {
            *allowance = allowance.saturating_sub(i64::try_from(bytes).unwrap_or(i64::MAX));
        }
    }
}

fn read_download_block_from_handle(
    file_slot: &mut Option<File>,
    file_offset: &mut u64,
    path: &Path,
    offset: u64,
    to_read: usize,
) -> Result<Vec<u8>, &'static str> {
    if file_slot.is_none() {
        let opened = File::open(path).map_err(|_| "Server failed to read download file.")?;
        *file_slot = Some(opened);
        *file_offset = 0;
    }
    let file = file_slot.as_mut().expect("file handle initialized above");
    if *file_offset != offset {
        file.seek(SeekFrom::Start(offset))
            .map_err(|_| "Server failed to seek download file.")?;
        *file_offset = offset;
    }
    let mut buf = vec![0u8; to_read];
    file.read_exact(&mut buf)
        .map_err(|_| "Server failed to read download block.")?;
    *file_offset = offset.saturating_add(to_read as u64);
    Ok(buf)
}

fn collect_referenced_paks(vfs: &Vfs) -> Vec<PakInfo> {
    vfs.referenced_pak_infos()
        .into_iter()
        .filter(|p| !is_quarantined_dlcache(&p.path))
        .collect()
}

fn join_i32s(iter: impl Iterator<Item = i32>) -> String {
    iter.map(|v| v.to_string()).collect::<Vec<_>>().join(" ")
}

fn is_quarantined_dlcache(path: &Path) -> bool {
    path.parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("dlcache"))
}

fn is_stock_base_pak(pak: &PakInfo) -> bool {
    pak.game_dir.eq_ignore_ascii_case("etmain")
        && STOCK_ETMAIN_PAKS
            .iter()
            .any(|stock| pak.name.eq_ignore_ascii_case(stock))
}

/// Strictly validate and normalize a client-requested download path (`<game_dir>/<name>.pk3`).
fn normalize_download_pak_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty()
        || trimmed.len() > 256
        || trimmed.contains('\0')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.starts_with('/')
    {
        return None;
    }
    let mut parts = trimmed.split('/');
    let game_dir = parts.next()?;
    let file_name = parts.next()?;
    if parts.next().is_some() || game_dir.is_empty() || file_name.is_empty() {
        return None;
    }
    if !file_name
        .get(file_name.len().saturating_sub(4)..)
        .is_some_and(|ext| ext.eq_ignore_ascii_case(".pk3"))
    {
        return None;
    }
    Some(format!("{game_dir}/{file_name}"))
}

#[cfg(test)]
mod tests;
