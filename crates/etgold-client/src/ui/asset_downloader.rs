//! Official Wolfenstein: Enemy Territory EULA text and verified in-app PK3 asset downloader.
//!
//! Mirrors the ET:Legacy installer workflow directly inside ETGold: once the player reads and
//! accepts the official id Software Limited Use Software License Agreement, ETGold streams
//! `pak0.pk3`, `pak1.pk3`, and `pak2.pk3` from official mirrors on a background thread, verifies
//! each archive's SHA-256 digest against the canonical W:ET 2.60b hashes, and atomically installs
//! them into `<fs_homepath>/etmain/`.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use etgold_vfs::{file_sha256_hex, hex_lower};
use sha2::{Digest, Sha256};

/// Official id Software Limited Use Software License Agreement for Wolfenstein: Enemy Territory.
pub const OFFICIAL_WET_EULA_TEXT: &str =
    include_str!("../../assets/EULA_Wolfenstein_Enemy_Territory.txt");

/// Marker file written to `fs_homepath` once the player explicitly accepts the W:ET EULA.
pub const EULA_MARKER_FILE: &str = "eula_accepted.txt";

/// Optional environment variable overriding the mirror base URL (local mirrors and tests).
pub const PK3_MIRROR_ENV: &str = "ETGOLD_PK3_MIRROR_URL";

/// Default HTTPS mirror base URLs serving canonical W:ET 2.60b `etmain/pak{0,1,2}.pk3` files.
pub const DEFAULT_PK3_MIRRORS: &[&str] = &["https://mirror.etlegacy.com/etmain"];

/// Expected size and cryptographic SHA-256 hash of a required official W:ET base archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfficialPakSpec {
    /// Canonical lowercase filename under `etmain/` (e.g. `pak0.pk3`).
    pub filename: String,
    /// Expected exact file size in bytes (for progress totals and sanity checks).
    pub expected_bytes: u64,
    /// Expected lowercase hex SHA-256 digest.
    pub sha256_hex: String,
}

/// Returns the canonical Wolfenstein: Enemy Territory 2.60b base archive specifications.
#[must_use]
pub fn official_wet_pak_specs() -> Vec<OfficialPakSpec> {
    vec![
        OfficialPakSpec {
            filename: "pak0.pk3".to_owned(),
            expected_bytes: 228_138_631,
            sha256_hex: "712966b20e06523fe81419516500e499c86b2b4fec823856ddbd333fcb3d26e5"
                .to_owned(),
        },
        OfficialPakSpec {
            filename: "pak1.pk3".to_owned(),
            expected_bytes: 51_616,
            sha256_hex: "5610fd749024405b4425a7ce6397e58187b941d22092ef11d4844b427df53e5d"
                .to_owned(),
        },
        OfficialPakSpec {
            filename: "pak2.pk3".to_owned(),
            expected_bytes: 89_910,
            sha256_hex: "a48ab749a1a12ab4d9137286b1f23d642c29da59845b2bafc8f64e052cf06f3e"
                .to_owned(),
        },
    ]
}

/// Resolves the ordered list of mirror base URLs (honoring [`PK3_MIRROR_ENV`] first if set).
#[must_use]
pub fn resolve_pk3_mirrors() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(raw) = std::env::var(PK3_MIRROR_ENV) {
        for entry in raw.split(',') {
            let trimmed = entry.trim().trim_end_matches('/');
            if !trimmed.is_empty() {
                out.push(trimmed.to_owned());
            }
        }
    }
    if out.is_empty() {
        out.extend(DEFAULT_PK3_MIRRORS.iter().map(|s| (*s).to_owned()));
    }
    out
}

/// Path of the persisted EULA acceptance marker under `home_path`.
#[must_use]
pub fn eula_marker_path(home_path: &Path) -> PathBuf {
    home_path.join(EULA_MARKER_FILE)
}

/// Returns `true` when the player has previously accepted the official W:ET EULA in `home_path`.
#[must_use]
pub fn is_eula_accepted(home_path: &Path) -> bool {
    eula_marker_path(home_path).is_file()
}

/// Persists explicit W:ET EULA acceptance atomically inside `home_path`.
pub fn record_eula_accepted(home_path: &Path) -> io::Result<()> {
    fs::create_dir_all(home_path)?;
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let body = format!(
        "accepted=true\n\
         client=ETGold {}\n\
         timestamp_unix={now_secs}\n\
         agreement=Wolfenstein: Enemy Territory Limited Use Software License Agreement\n",
        env!("CARGO_PKG_VERSION")
    );
    let target = eula_marker_path(home_path);
    let tmp = home_path.join(format!(".{EULA_MARKER_FILE}.part"));
    fs::write(&tmp, body)?;
    fs::rename(&tmp, &target)?;
    Ok(())
}

/// Current stage of an active official asset download.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadStage {
    /// Connecting to a mirror and streaming bytes.
    Downloading,
    /// Checking the cryptographic SHA-256 digest.
    Verifying,
    /// Atomically moving the verified archive into `etmain/`.
    Installing,
}

/// Live snapshot of an in-progress official PK3 download.
#[derive(Debug, Clone, PartialEq)]
pub struct DownloadProgress {
    /// 0-based index of the archive currently being processed.
    pub file_index: usize,
    /// Total number of archives in this job.
    pub file_count: usize,
    /// Filename currently being downloaded or verified (e.g. `pak0.pk3`).
    pub current_file: String,
    /// Active mirror base URL.
    pub active_mirror: String,
    /// Current processing stage.
    pub stage: DownloadStage,
    /// Bytes downloaded for the current file.
    pub file_bytes: u64,
    /// Total expected bytes for the current file.
    pub file_total: u64,
    /// Bytes completed across all files in this job.
    pub overall_bytes: u64,
    /// Total expected bytes across all files in this job.
    pub overall_total: u64,
    /// Smoothed transfer rate in bytes/sec.
    pub bytes_per_sec: f64,
    /// Archives that have already passed SHA-256 verification and been installed.
    pub completed_files: Vec<String>,
}

impl DownloadProgress {
    /// Overall completion fraction clamped to `0.0..=1.0`.
    #[must_use]
    pub fn overall_fraction(&self) -> f32 {
        if self.overall_total == 0 {
            return 0.0;
        }
        (self.overall_bytes as f64 / self.overall_total as f64).clamp(0.0, 1.0) as f32
    }

    /// Estimated remaining seconds based on `bytes_per_sec`, if transfer rate is positive.
    #[must_use]
    pub fn eta_secs(&self) -> Option<u64> {
        if self.bytes_per_sec <= 1.0 {
            return None;
        }
        let rem = self.overall_total.saturating_sub(self.overall_bytes);
        Some((rem as f64 / self.bytes_per_sec).ceil() as u64)
    }
}

/// Messages sent from the background downloader thread to the UI thread.
#[derive(Debug, Clone, PartialEq)]
pub enum DownloadUpdate {
    /// Incremental progress update.
    Progress(DownloadProgress),
    /// All required archives downloaded, verified, and installed under `base_path/etmain/`.
    Completed { base_path: PathBuf },
    /// Download was cancelled by the user.
    Cancelled,
    /// Download or verification failed with a user-readable reason.
    Failed(String),
}

/// Handle to an active background official-PK3 download task.
pub struct OfficialAssetDownloader {
    cancel: Arc<AtomicBool>,
    rx: std::sync::Mutex<Receiver<DownloadUpdate>>,
}

impl std::fmt::Debug for OfficialAssetDownloader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OfficialAssetDownloader")
            .field("cancelled", &self.cancel.load(Ordering::Relaxed))
            .finish()
    }
}

impl OfficialAssetDownloader {
    /// Starts downloading the canonical official W:ET 2.60b PK3 files into `dest_base/etmain/`.
    #[must_use]
    pub fn start_official(dest_base: PathBuf) -> Self {
        Self::start_with_specs(dest_base, resolve_pk3_mirrors(), official_wet_pak_specs())
    }

    /// Starts downloading `specs` from `mirrors` into `dest_base/etmain/` on a background thread.
    #[must_use]
    pub fn start_with_specs(
        dest_base: PathBuf,
        mirrors: Vec<String>,
        specs: Vec<OfficialPakSpec>,
    ) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_worker = Arc::clone(&cancel);
        let (tx, rx) = mpsc::channel();

        let _ = std::thread::Builder::new()
            .name("etgold-pk3-dl".to_owned())
            .spawn(move || {
                run_download_job(&dest_base, &mirrors, &specs, &cancel_worker, &tx);
            });

        Self {
            cancel,
            rx: std::sync::Mutex::new(rx),
        }
    }

    /// Signals the background download to abort cleanly and delete any partial `.part` file.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// Drains all pending updates from the background thread without blocking.
    pub fn poll(&self) -> Vec<DownloadUpdate> {
        let mut updates = Vec::new();
        if let Ok(rx) = self.rx.lock() {
            while let Ok(msg) = rx.try_recv() {
                updates.push(msg);
            }
        }
        updates
    }
}

/// Returns `true` only for plain `http://` URLs targeting a loopback host (`127.0.0.1`, `[::1]`,
/// or `localhost`), used by local mock servers in tests. All other mirrors enforce HTTPS-only.
fn is_loopback_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    if authority.contains('@') {
        return false;
    }
    if let Some(after_bracket) = authority.strip_prefix("[::1]") {
        return after_bracket.is_empty()
            || after_bracket
                .strip_prefix(':')
                .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    }
    let host = match authority.split_once(':') {
        Some((h, port)) => {
            if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
            h
        }
        None => authority,
    };
    host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost")
}

fn run_download_job(
    dest_base: &Path,
    mirrors: &[String],
    specs: &[OfficialPakSpec],
    cancel: &AtomicBool,
    tx: &mpsc::Sender<DownloadUpdate>,
) {
    if mirrors.is_empty() {
        let _ = tx.send(DownloadUpdate::Failed(
            "No download mirrors are configured.".to_owned(),
        ));
        return;
    }

    let etmain = dest_base.join("etmain");
    if let Err(err) = fs::create_dir_all(&etmain) {
        let _ = tx.send(DownloadUpdate::Failed(format!(
            "Could not create game data folder {}: {err}",
            etmain.display()
        )));
        return;
    }

    let overall_total: u64 = specs.iter().map(|s| s.expected_bytes).sum();
    let mut completed_bytes: u64 = 0;
    let mut completed_files: Vec<String> = Vec::new();

    for (idx, spec) in specs.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            let _ = tx.send(DownloadUpdate::Cancelled);
            return;
        }

        let target_path = etmain.join(&spec.filename);
        if target_path.is_file() {
            let _ = tx.send(DownloadUpdate::Progress(DownloadProgress {
                file_index: idx,
                file_count: specs.len(),
                current_file: spec.filename.clone(),
                active_mirror: "local cache".to_owned(),
                stage: DownloadStage::Verifying,
                file_bytes: spec.expected_bytes,
                file_total: spec.expected_bytes,
                overall_bytes: completed_bytes,
                overall_total,
                bytes_per_sec: 0.0,
                completed_files: completed_files.clone(),
            }));
            if file_sha256_hex(&target_path)
                .is_ok_and(|digest| digest.eq_ignore_ascii_case(&spec.sha256_hex))
            {
                completed_bytes = completed_bytes.saturating_add(spec.expected_bytes);
                completed_files.push(spec.filename.clone());
                continue;
            }
        }

        let part_path = etmain.join(format!(".{}.part", spec.filename));
        let mut last_error: Option<String> = None;
        let mut installed = false;

        for mirror in mirrors {
            if cancel.load(Ordering::Relaxed) {
                let _ = fs::remove_file(&part_path);
                let _ = tx.send(DownloadUpdate::Cancelled);
                return;
            }

            let url = format!("{}/{}", mirror.trim_end_matches('/'), spec.filename);
            let agent = ureq::Agent::config_builder()
                .https_only(!is_loopback_url(&url))
                .max_redirects(5)
                .timeout_connect(Some(Duration::from_secs(15)))
                .timeout_recv_response(Some(Duration::from_secs(30)))
                .timeout_recv_body(Some(Duration::from_secs(600)))
                .build()
                .new_agent();
            match download_single_pak(
                &agent,
                &url,
                mirror,
                idx,
                specs.len(),
                spec,
                &part_path,
                &target_path,
                completed_bytes,
                overall_total,
                &completed_files,
                cancel,
                tx,
            ) {
                Ok(()) => {
                    installed = true;
                    break;
                }
                Err(DownloadFileError::Cancelled) => {
                    let _ = fs::remove_file(&part_path);
                    let _ = tx.send(DownloadUpdate::Cancelled);
                    return;
                }
                Err(DownloadFileError::Failed(msg)) => {
                    let _ = fs::remove_file(&part_path);
                    last_error = Some(msg);
                }
            }
        }

        if !installed {
            let err = last_error.unwrap_or_else(|| {
                format!("Failed to download {} from all mirrors.", spec.filename)
            });
            let _ = tx.send(DownloadUpdate::Failed(err));
            return;
        }

        completed_bytes = completed_bytes.saturating_add(spec.expected_bytes);
        completed_files.push(spec.filename.clone());
    }

    let _ = tx.send(DownloadUpdate::Completed {
        base_path: dest_base.to_path_buf(),
    });
}

enum DownloadFileError {
    Cancelled,
    Failed(String),
}

#[allow(clippy::too_many_arguments)]
fn download_single_pak(
    agent: &ureq::Agent,
    url: &str,
    mirror: &str,
    file_index: usize,
    file_count: usize,
    spec: &OfficialPakSpec,
    part_path: &Path,
    target_path: &Path,
    completed_bytes: u64,
    overall_total: u64,
    completed_files: &[String],
    cancel: &AtomicBool,
    tx: &mpsc::Sender<DownloadUpdate>,
) -> Result<(), DownloadFileError> {
    let mut response = agent
        .get(url)
        .header("User-Agent", concat!("ETGold/", env!("CARGO_PKG_VERSION")))
        .call()
        .map_err(|e| DownloadFileError::Failed(format!("Download error for {url}: {e}")))?;

    let content_len = response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(spec.expected_bytes);
    if content_len > spec.expected_bytes {
        return Err(DownloadFileError::Failed(format!(
            "Download for {} advertised {} bytes (expected at most {}).",
            spec.filename, content_len, spec.expected_bytes
        )));
    }

    let mut out_file = File::create(part_path).map_err(|e| {
        DownloadFileError::Failed(format!(
            "Could not create temp file {}: {e}",
            part_path.display()
        ))
    })?;

    let mut reader = response.body_mut().as_reader();
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut downloaded: u64 = 0;
    let started = Instant::now();
    let mut last_emit = Instant::now() - Duration::from_secs(1);

    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(DownloadFileError::Cancelled);
        }
        let n = reader
            .read(&mut buf)
            .map_err(|e| DownloadFileError::Failed(format!("Read error from {url}: {e}")))?;
        if n == 0 {
            break;
        }
        downloaded = downloaded.saturating_add(n as u64);
        if downloaded > spec.expected_bytes {
            drop(out_file);
            let _ = fs::remove_file(part_path);
            return Err(DownloadFileError::Failed(format!(
                "Download for {} exceeded expected size of {} bytes.",
                spec.filename, spec.expected_bytes
            )));
        }
        out_file
            .write_all(&buf[..n])
            .map_err(|e| DownloadFileError::Failed(format!("Disk write error: {e}")))?;
        hasher.update(&buf[..n]);

        if last_emit.elapsed() >= Duration::from_millis(80) {
            let elapsed = started.elapsed().as_secs_f64().max(0.001);
            let _ = tx.send(DownloadUpdate::Progress(DownloadProgress {
                file_index,
                file_count,
                current_file: spec.filename.clone(),
                active_mirror: mirror.to_owned(),
                stage: DownloadStage::Downloading,
                file_bytes: downloaded,
                file_total: content_len,
                overall_bytes: completed_bytes.saturating_add(downloaded),
                overall_total,
                bytes_per_sec: downloaded as f64 / elapsed,
                completed_files: completed_files.to_vec(),
            }));
            last_emit = Instant::now();
        }
    }

    out_file
        .flush()
        .map_err(|e| DownloadFileError::Failed(format!("Disk flush error: {e}")))?;
    drop(out_file);

    let _ = tx.send(DownloadUpdate::Progress(DownloadProgress {
        file_index,
        file_count,
        current_file: spec.filename.clone(),
        active_mirror: mirror.to_owned(),
        stage: DownloadStage::Verifying,
        file_bytes: downloaded,
        file_total: content_len,
        overall_bytes: completed_bytes.saturating_add(downloaded),
        overall_total,
        bytes_per_sec: 0.0,
        completed_files: completed_files.to_vec(),
    }));

    let actual_hex = hex_lower(&hasher.finalize());
    if !actual_hex.eq_ignore_ascii_case(&spec.sha256_hex) {
        return Err(DownloadFileError::Failed(format!(
            "SHA-256 integrity check failed for {} (expected {}, got {}).",
            spec.filename, spec.sha256_hex, actual_hex
        )));
    }

    let _ = tx.send(DownloadUpdate::Progress(DownloadProgress {
        file_index,
        file_count,
        current_file: spec.filename.clone(),
        active_mirror: mirror.to_owned(),
        stage: DownloadStage::Installing,
        file_bytes: downloaded,
        file_total: content_len,
        overall_bytes: completed_bytes.saturating_add(downloaded),
        overall_total,
        bytes_per_sec: 0.0,
        completed_files: completed_files.to_vec(),
    }));

    // Replace any existing target cleanly (rename fails on Windows if target exists).
    if target_path.exists() {
        let _ = fs::remove_file(target_path);
    }
    fs::rename(part_path, target_path).map_err(|e| {
        DownloadFileError::Failed(format!("Could not install {}: {e}", target_path.display()))
    })?;

    Ok(())
}

/// Formats a byte count cleanly for UI labels (e.g. `217.6 MB`, `87.8 KB`).
#[must_use]
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Formats an estimated remaining time in seconds (`2m 15s`, `42s`).
#[must_use]
pub fn format_eta(secs: u64) -> String {
    if secs >= 60 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{secs}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    fn spawn_mock_mirror(files: Vec<(String, Vec<u8>)>) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock http");
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            for _ in 0..files.len() + 2 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).is_err() {
                    continue;
                }
                let path = request_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .trim_start_matches('/')
                    .to_owned();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
                        break;
                    }
                }
                if let Some((_, body)) = files.iter().find(|(name, _)| name == &path) {
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(body);
                } else {
                    let _ = stream.write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                }
            }
        });
        (format!("http://{addr}"), handle)
    }

    #[test]
    fn official_eula_and_pak_specs_are_populated() {
        assert!(OFFICIAL_WET_EULA_TEXT.contains("LIMITED USE SOFTWARE LICENSE AGREEMENT"));
        assert!(OFFICIAL_WET_EULA_TEXT.contains("WOLFENSTEIN: ENEMY TERRITORY"));
        let specs = official_wet_pak_specs();
        assert_eq!(specs.len(), 3);
        assert_eq!(specs[0].filename, "pak0.pk3");
        assert_eq!(specs[1].filename, "pak1.pk3");
        assert_eq!(specs[2].filename, "pak2.pk3");
        for spec in &specs {
            assert_eq!(spec.sha256_hex.len(), 64);
            assert!(spec.expected_bytes > 0);
        }
    }

    #[test]
    fn eula_acceptance_persists_in_home_path() {
        let dir = std::env::temp_dir().join(format!("etgold-eula-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        assert!(!is_eula_accepted(&dir));
        record_eula_accepted(&dir).unwrap();
        assert!(is_eula_accepted(&dir));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mock_http_download_verifies_sha256_and_installs_atomically() {
        let p0 = b"mock-pak0-payload-data".to_vec();
        let p1 = b"mock-pak1-payload".to_vec();
        let p2 = b"mock-pak2-payload-bytes".to_vec();
        let specs = vec![
            OfficialPakSpec {
                filename: "pak0.pk3".to_owned(),
                expected_bytes: p0.len() as u64,
                sha256_hex: etgold_vfs::sha256_hex(&p0),
            },
            OfficialPakSpec {
                filename: "pak1.pk3".to_owned(),
                expected_bytes: p1.len() as u64,
                sha256_hex: etgold_vfs::sha256_hex(&p1),
            },
            OfficialPakSpec {
                filename: "pak2.pk3".to_owned(),
                expected_bytes: p2.len() as u64,
                sha256_hex: etgold_vfs::sha256_hex(&p2),
            },
        ];

        let (mirror, _server) = spawn_mock_mirror(vec![
            ("pak0.pk3".to_owned(), p0.clone()),
            ("pak1.pk3".to_owned(), p1.clone()),
            ("pak2.pk3".to_owned(), p2.clone()),
        ]);

        let dest = std::env::temp_dir().join(format!("etgold-dl-ok-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dest);

        let dl = OfficialAssetDownloader::start_with_specs(dest.clone(), vec![mirror], specs);
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut completed = None;
        while Instant::now() < deadline {
            for ev in dl.poll() {
                if let DownloadUpdate::Completed { base_path } = ev {
                    completed = Some(base_path);
                } else if let DownloadUpdate::Failed(err) = ev {
                    panic!("unexpected failure: {err}");
                }
            }
            if completed.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }

        assert_eq!(completed.as_deref(), Some(dest.as_path()));
        assert_eq!(fs::read(dest.join("etmain/pak0.pk3")).unwrap(), p0);
        assert_eq!(fs::read(dest.join("etmain/pak1.pk3")).unwrap(), p1);
        assert_eq!(fs::read(dest.join("etmain/pak2.pk3")).unwrap(), p2);
        assert!(!dest.join("etmain/.pak0.pk3.part").exists());

        let _ = fs::remove_dir_all(&dest);
    }

    #[test]
    fn corrupted_download_fails_sha256_and_leaves_no_partial_file() {
        let good = b"expected-good-bytes".to_vec();
        let bad = b"corrupted-bad-bytes".to_vec();
        let specs = vec![OfficialPakSpec {
            filename: "pak0.pk3".to_owned(),
            expected_bytes: good.len() as u64,
            sha256_hex: etgold_vfs::sha256_hex(&good),
        }];

        let (mirror, _server) = spawn_mock_mirror(vec![("pak0.pk3".to_owned(), bad)]);
        let dest = std::env::temp_dir().join(format!("etgold-dl-bad-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dest);

        let dl = OfficialAssetDownloader::start_with_specs(dest.clone(), vec![mirror], specs);
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut failure = None;
        while Instant::now() < deadline {
            for ev in dl.poll() {
                if let DownloadUpdate::Failed(msg) = ev {
                    failure = Some(msg);
                }
            }
            if failure.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }

        let err = failure.expect("must reject corrupted payload");
        assert!(err.contains("SHA-256"), "got: {err}");
        assert!(!dest.join("etmain/pak0.pk3").exists());
        assert!(!dest.join("etmain/.pak0.pk3.part").exists());

        let _ = fs::remove_dir_all(&dest);
    }

    #[test]
    fn oversized_download_aborts_and_leaves_no_partial_file() {
        let oversized = vec![b'x'; 4096];
        let specs = vec![OfficialPakSpec {
            filename: "pak0.pk3".to_owned(),
            expected_bytes: 128,
            sha256_hex: etgold_vfs::sha256_hex(&oversized[..128]),
        }];

        let (mirror, _server) = spawn_mock_mirror(vec![("pak0.pk3".to_owned(), oversized)]);
        let dest = std::env::temp_dir().join(format!("etgold-dl-big-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dest);

        let dl = OfficialAssetDownloader::start_with_specs(dest.clone(), vec![mirror], specs);
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut failure = None;
        while Instant::now() < deadline {
            for ev in dl.poll() {
                if let DownloadUpdate::Failed(msg) = ev {
                    failure = Some(msg);
                }
            }
            if failure.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }

        let err = failure.expect("must reject oversized payload");
        assert!(
            err.contains("exceeded expected size") || err.contains("expected at most"),
            "got: {err}"
        );
        assert!(!dest.join("etmain/pak0.pk3").exists());
        assert!(!dest.join("etmain/.pak0.pk3.part").exists());

        let _ = fs::remove_dir_all(&dest);
    }

    #[test]
    fn loopback_url_check_enforces_https_for_non_loopback_hosts() {
        assert!(is_loopback_url("http://127.0.0.1:8080/pak0.pk3"));
        assert!(is_loopback_url("http://localhost/pak0.pk3"));
        assert!(is_loopback_url("http://[::1]:9000/pak0.pk3"));
        assert!(!is_loopback_url(
            "http://mirror.etlegacy.com/etmain/pak0.pk3"
        ));
        assert!(!is_loopback_url("http://127.0.0.1@evil.example/pak0.pk3"));
        assert!(!is_loopback_url("https://127.0.0.1:8080/pak0.pk3"));
    }
}
