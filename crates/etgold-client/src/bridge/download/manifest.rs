//! Referenced-pak manifest filtering, download history, URL/offer helpers, and transfer rate/ETA.

use std::collections::HashSet;
use std::net::SocketAddr;

use etgold_cvar::InfoString;
use etgold_quicdl::QuicDlOffer;
use etgold_vfs::{DLCACHE_DIR, VfsError, validate_http_url};
use tracing::warn;

/// One file to fetch: the server-side name and the local destination (both `<mod>/<file>.pk3`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDownload {
    /// Name requested from the server (`download <remote>`).
    pub remote: String,
    /// Destination under `fs_homepath` (differs when a pak with the same name already exists).
    pub local: String,
    /// Pak checksum from `sv_referencedPaks` the downloaded file must match.
    pub checksum: i32,
}

/// `(checksum, name)` pairs from `sv_referencedPaks` / `sv_referencedPakNames`.
#[must_use]
pub fn referenced_paks(system_info: &InfoString) -> Vec<(i32, String)> {
    let sums = system_info.get("sv_referencedPaks").unwrap_or_default();
    let names = system_info.get("sv_referencedPakNames").unwrap_or_default();
    sums.split_whitespace()
        .zip(names.split_whitespace())
        .filter_map(|(sum, name)| Some((sum.parse::<i32>().ok()?, name.to_owned())))
        .collect()
}

/// `FS_idPak` for W:ET: the stock `etmain/pak0..pak2` and `etmain/mp_bin` archives are never
/// downloaded (a server must not be able to replace or plant them).
pub(super) fn is_id_pak(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "etmain/pak0" | "etmain/pak1" | "etmain/pak2" | "etmain/mp_bin"
    )
}

/// `FS_CheckDirTraversal` plus the `<mod>/<file>` shape required for a download target, limited
/// to `etmain` or the server's (already validated) `fs_game`. Returns `(dir, file)` with `dir`
/// spelled as mounted locally, used to place the downloaded archive inside
/// `<dir>/dlcache/<file>.pk3`.
fn safe_pak_name<'a>(name: &'a str, fs_game: &'a str) -> Option<(&'a str, &'a str)> {
    let mut parts = name.split('/');
    let (Some(dir), Some(file), None) = (parts.next(), parts.next(), parts.next()) else {
        return None;
    };
    // Community paks use `~`, `+`, `!`, parentheses... (`~` sorts after `zzz`).
    if !etgold_vfs::is_valid_download_segment(dir) || !etgold_vfs::is_valid_download_segment(file) {
        return None;
    }
    let dir = if dir.eq_ignore_ascii_case("etmain") {
        "etmain"
    } else if !fs_game.is_empty() && dir.eq_ignore_ascii_case(fs_game) {
        fs_game
    } else {
        return None;
    };
    Some((dir, file))
}

/// Paks fetched on one connection (kept across `DL_FLAG_DISCON` reconnects).
///
/// A batch is only mounted once every file in it has finished, so a gamestate the server
/// resends mid-batch (`wwwdl fail` / `chkfail` fallback to UDP) still sees the old mount: paks
/// verified in the running batch count as present until then.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DownloadHistory {
    /// Remote names of paks installed by a finished (remounted) batch.
    pub(super) mounted: Vec<String>,
    /// `(remote name, checksum)` of paks verified and installed in the running batch.
    pub(super) unmounted: Vec<(String, i32)>,
}

impl DownloadHistory {
    /// Whether nothing was fetched.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.mounted.is_empty() && self.unmounted.is_empty()
    }

    /// Remote names of every fetched pak, in download order.
    #[must_use]
    pub fn names(&self) -> Vec<&str> {
        self.mounted
            .iter()
            .map(String::as_str)
            .chain(self.unmounted.iter().map(|(name, _)| name.as_str()))
            .collect()
    }

    /// Whether a pak with `checksum` was verified in the running batch (on disk, not mounted).
    #[must_use]
    pub fn awaits_mount(&self, checksum: i32) -> bool {
        self.unmounted.iter().any(|&(_, sum)| sum == checksum)
    }

    /// Whether `remote` was installed by a batch that has since been remounted.
    #[must_use]
    pub fn was_mounted(&self, remote: &str) -> bool {
        self.mounted.iter().any(|name| name == remote)
    }

    pub(super) fn record(&mut self, file: PendingDownload) {
        self.unmounted.push((file.remote, file.checksum));
    }

    /// The batch finished: the caller remounts the VFS with every installed pak.
    pub(super) fn mark_mounted(&mut self) {
        self.mounted
            .extend(self.unmounted.drain(..).map(|(name, _)| name));
    }
}

/// `FS_ComparePaks(dlstring = qtrue)`: the paks to download, in server order.
///
/// `have` holds the checksums of mounted paks; `fs_game` is the server's mounted game folder
/// (downloads may only target `<mod>/dlcache/` for it or `etmain`, matching ET:Legacy 2.77+'s
/// download container isolation); `exists(local)` reports whether a file named
/// `<mod>/dlcache/<file>.pk3` already exists in `fs_homepath`, in which case the download goes to
/// `<mod>/dlcache/<file>.<checksum hex>.pk3` instead. `history` holds the paks fetched earlier on
/// this connection: one verified in the still-running batch counts as present (it is mounted with
/// the rest of the batch), while needing a pak again after its batch was mounted means the
/// server's checksum never matched, which is reported as an error instead of looping forever.
/// Maximum number of `.pk3` downloads queued from a single server `CS_SYSTEMINFO`, preventing
/// unbounded `dlcache` disk exhaustion from malicious servers listing hundreds of missing paks.
const MAX_DOWNLOAD_QUEUE_FILES: usize = 64;

pub fn missing_downloads(
    referenced: &[(i32, String)],
    have: &HashSet<i32>,
    fs_game: &str,
    exists: impl Fn(&str) -> bool,
    history: &DownloadHistory,
) -> Result<Vec<PendingDownload>, String> {
    let mut out = Vec::new();
    for (checksum, name) in referenced {
        if is_id_pak(name) || have.contains(checksum) || history.awaits_mount(*checksum) {
            continue;
        }
        let Some((local_dir, local_file)) = safe_pak_name(name, fs_game) else {
            warn!(name = %name, "invalid download name");
            continue;
        };
        let remote = format!("{name}.pk3");
        if history.was_mounted(&remote) {
            return Err(format!(
                "Downloaded {remote}, but it does not match the server's checksum."
            ));
        }
        let local_base = format!("{local_dir}/{DLCACHE_DIR}/{local_file}");
        let local = format!("{local_base}.pk3");
        let local = if exists(&local) {
            format!("{local_base}.{:08x}.pk3", *checksum as u32)
        } else {
            local
        };
        if out.len() >= MAX_DOWNLOAD_QUEUE_FILES {
            return Err(format!(
                "Server requested more than {MAX_DOWNLOAD_QUEUE_FILES} missing .pk3 downloads."
            ));
        }
        out.push(PendingDownload {
            remote,
            local,
            checksum: *checksum,
        });
    }
    Ok(out)
}

/// Names (without `.pk3`) of the referenced paks that are not mounted (`com_missingFiles`).
#[must_use]
pub fn missing_pak_names(referenced: &[(i32, String)], have: &HashSet<i32>) -> Vec<String> {
    referenced
        .iter()
        .filter(|(sum, name)| !is_id_pak(name) && !have.contains(sum))
        .map(|(_, name)| name.clone())
        .collect()
}

/// Splits a `DLTYPE_WWW` URL (`<sv_wwwBaseURL>/<remote>`) into its base URL.
///
/// The base must be a plain `http(s)://host[:port][/path]` URL: userinfo, queries and fragments
/// are rejected (destination address policy is enforced by the downloader on every hop).
#[must_use]
pub fn www_base_url(url: &str, remote: &str) -> Option<String> {
    let base = url.strip_suffix(remote)?.strip_suffix('/')?;
    validate_http_url(base).ok()?;
    Some(base.to_owned())
}

/// The QuicDL offer of the server at `server` (`etgold_quicdl` in `CS_SYSTEMINFO`) for our game
/// connection, if it advertises a version this client speaks.
#[must_use]
pub fn quicdl_offer(
    system_info: &InfoString,
    server: Option<SocketAddr>,
    client_num: i32,
    challenge: i32,
) -> Option<QuicDlOffer> {
    let fingerprint = etgold_quicdl::parse_offer(system_info.get(etgold_quicdl::SYSTEMINFO_KEY)?)?;
    Some(QuicDlOffer {
        server: server?,
        fingerprint,
        client_num: u16::try_from(client_num).ok()?,
        challenge,
    })
}

/// Console / drop message for a failed download.
pub(super) fn failure_message(remote: &str, err: &VfsError) -> String {
    match err {
        VfsError::ChecksumMismatch { .. } => {
            format!("Downloaded {remote}, but it does not match the server's checksum.")
        }
        _ => format!("Download of {remote} failed: {err}"),
    }
}

/// Exponentially smoothed transfer rate for the download modal's speed and ETA.
#[derive(Debug, Clone, Default)]
pub struct RateEstimator {
    last: Option<(f64, u64)>,
    bytes_per_sec: f64,
}

impl RateEstimator {
    /// Smoothing window in seconds.
    const WINDOW_SECS: f64 = 2.0;

    /// Forgets all samples (new file).
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Records `bytes` received in total at `now_secs`; returns the smoothed rate.
    pub fn sample(&mut self, now_secs: f64, bytes: u64) -> f64 {
        match self.last {
            Some((t, b)) if now_secs > t => {
                let dt = now_secs - t;
                let inst = bytes.saturating_sub(b) as f64 / dt;
                let alpha = (dt / Self::WINDOW_SECS).min(1.0);
                self.bytes_per_sec = if self.bytes_per_sec == 0.0 {
                    inst
                } else {
                    self.bytes_per_sec + alpha * (inst - self.bytes_per_sec)
                };
                self.last = Some((now_secs, bytes));
            }
            Some(_) => {}
            None => self.last = Some((now_secs, bytes)),
        }
        self.bytes_per_sec
    }

    /// Current rate in bytes per second.
    #[must_use]
    pub fn rate(&self) -> f64 {
        self.bytes_per_sec
    }
}

/// Estimated seconds remaining, if the total and a rate are known.
#[must_use]
pub fn eta_secs(received: u64, total: Option<u64>, bytes_per_sec: f64) -> Option<f64> {
    let total = total?;
    (bytes_per_sec > 1.0 && received < total).then(|| (total - received) as f64 / bytes_per_sec)
}
