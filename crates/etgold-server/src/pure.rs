//! Server-side `sv_pure 1` pak manifest, `cp` pure-checksum verification (`SV_VerifyPaks_f`),
//! and `.pk3` download streaming (`SV_BeginDownload_f` / `SV_WriteDownloadToClient`).

use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use etgold_net::{DL_FLAG_DISCON, DL_FLAG_URL, DownloadBlock, DownloadMessage};
use etgold_vfs::{PakInfo, Vfs};

/// UDP download block payload size (`MAX_DOWNLOAD_BLKSIZE` safe under `FRAGMENT_SIZE = 1300`).
pub const MAX_DOWNLOAD_BLOCK_SIZE: usize = 1024;
/// Maximum file size the server will stream to a client (512 MiB cap against OOM / abuse).
pub const MAX_DOWNLOAD_FILE_BYTES: u64 = 512 * 1024 * 1024;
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
        }

        // Tokens after `@` are `<ref_pure_0> ... <ref_pure_N-1> <digest>`.
        let after_at = &rest[at_pos + 1..];
        let Some((digest_tok, ref_toks)) = after_at.split_last() else {
            return PureVerifyResult::Invalid("missing pure checksum digest".to_owned());
        };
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
            xor ^= pure;
        }

        let expected_digest = self.checksum_feed ^ xor ^ (ref_toks.len() as i32);
        if client_digest != expected_digest {
            return PureVerifyResult::Invalid(
                "Unpure client detected. Invalid .PK3 files referenced!".to_owned(),
            );
        }

        PureVerifyResult::Valid
    }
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
    /// Next sequential block index to transmit (`0`, `1`, ...).
    pub next_block: u16,
    /// Highest block index acknowledged by client `nextdl <block>`, or `None` before block 0.
    pub client_acked_block: Option<u16>,
    /// `true` once the trailing EOF block has been sent.
    pub eof_sent: bool,
    /// Pending one-shot HTTP redirect or error message instead of UDP blocks.
    pub pending_oneshot: Option<DownloadMessage>,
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

        if www_enabled && client_www_capable && !www_base_url.trim().is_empty() {
            let mut flags = 0i32;
            if www_disconnected {
                flags |= DL_FLAG_DISCON;
            }
            let url = if !www_fallback_url.trim().is_empty() {
                flags |= DL_FLAG_URL;
                www_fallback_url.trim().to_owned()
            } else {
                format!(
                    "{}/{}",
                    www_base_url.trim().trim_end_matches('/'),
                    canonical_rel
                )
            };
            return Self {
                remote_name: canonical_rel,
                file_path: pak.path.clone(),
                total_size,
                next_block: 0,
                client_acked_block: None,
                eof_sent: true,
                pending_oneshot: Some(DownloadMessage::WwwRedirect {
                    url,
                    size: total_size,
                    flags,
                }),
            };
        }

        Self {
            remote_name: canonical_rel,
            file_path: pak.path.clone(),
            total_size,
            next_block: 0,
            client_acked_block: None,
            eof_sent: false,
            pending_oneshot: None,
        }
    }

    fn error(requested_path: &str, reason: &str) -> Self {
        Self {
            remote_name: requested_path.to_owned(),
            file_path: PathBuf::new(),
            total_size: 0,
            next_block: 0,
            client_acked_block: None,
            eof_sent: true,
            pending_oneshot: Some(DownloadMessage::Error(reason.to_owned())),
        }
    }

    /// Record a client `nextdl <block>` acknowledgement.
    pub fn ack_block(&mut self, block: u16) {
        self.client_acked_block = Some(block);
        let expected_next = block.wrapping_add(1);
        if expected_next != self.next_block {
            self.next_block = expected_next;
            self.eof_sent = false;
        }
    }

    /// Produce the next `svc_download` message to include in a server packet, if ready.
    pub fn next_message(&mut self) -> Option<DownloadMessage> {
        if let Some(msg) = self.pending_oneshot.take() {
            return Some(msg);
        }
        if self.eof_sent {
            return None;
        }
        // Wait for the client to acknowledge the previous block before advancing past block 0.
        if self.next_block > 0 {
            let expected_ack = self.next_block.wrapping_sub(1);
            if self.client_acked_block != Some(expected_ack) {
                return None;
            }
        }

        let block_idx = self.next_block;
        let offset = u64::from(block_idx) * (MAX_DOWNLOAD_BLOCK_SIZE as u64);
        let total = self.total_size as u64;

        let data = if offset >= total {
            self.eof_sent = true;
            Vec::new()
        } else {
            let to_read = (total - offset).min(MAX_DOWNLOAD_BLOCK_SIZE as u64) as usize;
            let Ok(mut file) = File::open(&self.file_path) else {
                self.eof_sent = true;
                return Some(DownloadMessage::Error(
                    "Server failed to read download file.".to_owned(),
                ));
            };
            if file.seek(SeekFrom::Start(offset)).is_err() {
                self.eof_sent = true;
                return Some(DownloadMessage::Error(
                    "Server failed to seek download file.".to_owned(),
                ));
            }
            let mut buf = vec![0u8; to_read];
            if file.read_exact(&mut buf).is_err() {
                self.eof_sent = true;
                return Some(DownloadMessage::Error(
                    "Server failed to read download block.".to_owned(),
                ));
            }
            if offset + (to_read as u64) >= total && to_read < MAX_DOWNLOAD_BLOCK_SIZE {
                self.eof_sent = true;
            }
            buf
        };

        self.next_block = self.next_block.wrapping_add(1);
        Some(DownloadMessage::Block(DownloadBlock {
            block: block_idx,
            total_size: (block_idx == 0).then_some(self.total_size),
            data,
        }))
    }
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
mod tests {
    use super::*;
    use etgold_vfs::PureState;

    #[test]
    fn verify_cp_command_matches_vfs_pure_state_builder() {
        let feed = 0x1234_5678_i32;
        let paks = vec![
            PakInfo {
                name: "pak0".to_owned(),
                game_dir: "etmain".to_owned(),
                path: PathBuf::from("/et/etmain/pak0.pk3"),
                checksum: 100,
                pure_checksum: 1001,
                entry_count: 10,
            },
            PakInfo {
                name: "legacy_v2.83".to_owned(),
                game_dir: "legacy".to_owned(),
                path: PathBuf::from("/et/legacy/legacy_v2.83.pk3"),
                checksum: 200,
                pure_checksum: 2002,
                entry_count: 20,
            },
        ];
        let manifest = PureManifest::from_paks(feed, paks.clone(), paks);

        let mut client_pure = PureState::new();
        client_pure.set_pure_server(
            feed as u32,
            &[100, 200],
            &["pak0".into(), "legacy_v2.83".into()],
        );
        client_pure.record_referenced_pak(100, 1001);
        client_pure.record_referenced_pak(200, 2002);

        let cp = client_pure.build_cp_command_with_modules(77, Some(2002), Some(2002));
        assert_eq!(manifest.verify_cp_command(&cp, 77), PureVerifyResult::Valid);
        assert_eq!(
            manifest.verify_cp_command(&cp, 88),
            PureVerifyResult::StaleServerId {
                got: 77,
                expected: 88
            }
        );

        // Tampered digest fails verification.
        let bad_cp = "cp 77 2002 2002 @ 1001 2002 999999";
        assert!(matches!(
            manifest.verify_cp_command(bad_cp, 77),
            PureVerifyResult::Invalid(_)
        ));

        // Unknown pak checksum fails verification.
        let bad_pak_digest = feed ^ 5555 ^ 1;
        let bad_pak_cp = format!("cp 77 @ 5555 {bad_pak_digest}");
        assert!(matches!(
            manifest.verify_cp_command(&bad_pak_cp, 77),
            PureVerifyResult::Invalid(_)
        ));
    }

    #[test]
    fn download_path_validation_blocks_traversal_and_stock_paks() {
        let paks = vec![
            PakInfo {
                name: "pak0".to_owned(),
                game_dir: "etmain".to_owned(),
                path: PathBuf::from("/et/etmain/pak0.pk3"),
                checksum: 1,
                pure_checksum: 11,
                entry_count: 1,
            },
            PakInfo {
                name: "custom_map".to_owned(),
                game_dir: "etmain".to_owned(),
                path: PathBuf::from("/et/etmain/custom_map.pk3"),
                checksum: 2,
                pure_checksum: 22,
                entry_count: 1,
            },
        ];
        let manifest = PureManifest::from_paks(42, paks.clone(), paks);

        assert!(
            manifest
                .resolve_downloadable_pak("etmain/pak0.pk3")
                .is_none()
        );
        assert!(
            manifest
                .resolve_downloadable_pak("../etmain/custom_map.pk3")
                .is_none()
        );
        assert!(
            manifest
                .resolve_downloadable_pak("etmain/server.cfg")
                .is_none()
        );
        assert!(manifest.resolve_downloadable_pak("/etc/passwd").is_none());
        assert_eq!(
            manifest
                .resolve_downloadable_pak("etmain/custom_map.pk3")
                .map(|p| p.name.as_str()),
            Some("custom_map")
        );
    }

    fn write_stored_pk3(path: &Path, entries: &[(&str, &[u8])]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let mut out = Vec::new();
        let mut cd = Vec::new();
        for &(name, data) in entries {
            let offset = out.len() as u32;
            let crc = etgold_vfs::crc32_bytes(data);
            let size = data.len() as u32;
            let name_bytes = name.as_bytes();
            let name_len = name_bytes.len() as u16;

            out.extend_from_slice(&0x0403_4B50_u32.to_le_bytes());
            out.extend_from_slice(&20_u16.to_le_bytes());
            out.extend_from_slice(&0_u16.to_le_bytes());
            out.extend_from_slice(&0_u16.to_le_bytes());
            out.extend_from_slice(&0_u16.to_le_bytes());
            out.extend_from_slice(&0_u16.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&name_len.to_le_bytes());
            out.extend_from_slice(&0_u16.to_le_bytes());
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(data);

            cd.extend_from_slice(&0x0201_4B50_u32.to_le_bytes());
            cd.extend_from_slice(&20_u16.to_le_bytes());
            cd.extend_from_slice(&20_u16.to_le_bytes());
            cd.extend_from_slice(&0_u16.to_le_bytes());
            cd.extend_from_slice(&0_u16.to_le_bytes());
            cd.extend_from_slice(&0_u16.to_le_bytes());
            cd.extend_from_slice(&0_u16.to_le_bytes());
            cd.extend_from_slice(&crc.to_le_bytes());
            cd.extend_from_slice(&size.to_le_bytes());
            cd.extend_from_slice(&size.to_le_bytes());
            cd.extend_from_slice(&name_len.to_le_bytes());
            cd.extend_from_slice(&0_u16.to_le_bytes());
            cd.extend_from_slice(&0_u16.to_le_bytes());
            cd.extend_from_slice(&0_u16.to_le_bytes());
            cd.extend_from_slice(&0_u16.to_le_bytes());
            cd.extend_from_slice(&0_u32.to_le_bytes());
            cd.extend_from_slice(&offset.to_le_bytes());
            cd.extend_from_slice(name_bytes);
        }
        let cd_offset = out.len() as u32;
        let cd_size = cd.len() as u32;
        let count = entries.len() as u16;
        out.extend_from_slice(&cd);
        out.extend_from_slice(&0x0605_4B50_u32.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        std::fs::write(path, out).unwrap();
    }

    #[test]
    fn from_vfs_keeps_server_loose_files_readable_and_refreshes_referenced_paks() {
        let dir = std::env::temp_dir().join(format!(
            "etgold-server-pure-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);

        write_stored_pk3(&dir.join("etmain/pak0.pk3"), &[("maps/oasis.bsp", b"oasis-bsp")]);
        write_stored_pk3(
            &dir.join("etmain/shared_maps.pk3"),
            &[
                ("maps/other_map.bsp", b"other-bsp"),
                ("models/shared/crate.md3", b"crate-md3"),
            ],
        );
        write_stored_pk3(&dir.join("etmain/unused_map.pk3"), &[("maps/unused.bsp", b"unused-bsp")]);
        std::fs::create_dir_all(dir.join("etmain/mapscripts")).unwrap();
        std::fs::write(dir.join("etmain/mapscripts/oasis.script"), b"loose-script").unwrap();
        std::fs::write(dir.join("etmain/maps_loose.lua"), b"loose-lua").unwrap();

        let mut vfs = Vfs::mount(etgold_vfs::VfsConfig::new(&dir, "", "etmain")).unwrap();

        let feed = 0x55AA_1234_i32;
        let mut manifest = PureManifest::from_vfs(&mut vfs, feed, Some("oasis"));

        // Server VFS must NOT be put in client-side `is_pure` lockdown.
        assert!(!vfs.is_pure());
        assert_eq!(manifest.paks.len(), 3);
        // No pak assets have been read yet -> graceful empty referenced list.
        assert!(manifest.referenced_paks.is_empty());
        assert_eq!(manifest.sv_referenced_paks_string(), "");

        // Loose server files remain readable.
        assert_eq!(vfs.read_bytes("mapscripts/oasis.script").unwrap(), b"loose-script");
        assert_eq!(vfs.read_bytes("maps_loose.lua").unwrap(), b"loose-lua");

        // Map load + GAME_INIT read from stock pak0 and a multi-map asset pack.
        assert_eq!(vfs.read_bytes("maps/oasis.bsp").unwrap(), b"oasis-bsp");
        assert_eq!(vfs.read_bytes("models/shared/crate.md3").unwrap(), b"crate-md3");

        manifest.refresh_referenced_from_vfs(&vfs);
        let ref_names: Vec<&str> = manifest
            .referenced_paks
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(ref_names, vec!["shared_maps", "pak0"]);
        assert_eq!(
            manifest.sv_referenced_pak_names_string(),
            "etmain/shared_maps etmain/pak0"
        );

        // `verify_cp_command` accepts client `cp` built with the rekeyed `pure_checksum`s.
        let p0 = manifest.referenced_paks[0].pure_checksum;
        let p1 = manifest.referenced_paks[1].pure_checksum;
        let digest = feed ^ p0 ^ p1 ^ 2;
        let cp = format!("cp 42 @ {p0} {p1} {digest}");
        assert_eq!(manifest.verify_cp_command(&cp, 42), PureVerifyResult::Valid);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
