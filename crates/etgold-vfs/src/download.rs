//! HTTP/HTTPS `.pk3` autodownload (`ureq`) and id Tech 3 UDP `svc_download` block reassembly.

use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::error::VfsError;
use crate::path::sanitize_download_path;

/// Default maximum size for a single downloaded `.pk3` (512 MiB).
pub const DEFAULT_MAX_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;

/// Streaming progress snapshot reported during HTTP or UDP `.pk3` downloads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadProgress {
    /// Sanitized relative path being downloaded (e.g. `"etmain/custom.pk3"`).
    pub file: String,
    /// Number of bytes written to the temporary file so far.
    pub bytes_received: u64,
    /// Total expected file size in bytes (from HTTP `Content-Length`), if known.
    pub total_bytes: Option<u64>,
}

/// Configuration for [`HttpDownloader`].
#[derive(Debug, Clone)]
pub struct HttpDownloadConfig {
    /// Maximum allowed download size in bytes.
    pub max_bytes: u64,
    /// Connection establishment timeout.
    pub connect_timeout: Duration,
    /// Per-read socket timeout.
    pub read_timeout: Duration,
    /// Maximum number of HTTP redirects to follow.
    pub max_redirects: u32,
    /// Optional `Referer` header (W:ET sends `ET://<server_ip>:<port>`).
    pub referer: Option<String>,
    /// HTTP `User-Agent` header value.
    pub user_agent: String,
}

impl Default for HttpDownloadConfig {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_MAX_DOWNLOAD_BYTES,
            connect_timeout: Duration::from_secs(15),
            read_timeout: Duration::from_secs(30),
            max_redirects: 5,
            referer: None,
            user_agent: "ETGold/0.1".to_owned(),
        }
    }
}

/// Streaming HTTP/HTTPS `.pk3` downloader backed by `ureq`.
///
/// Validates download paths strictly via [`sanitize_download_path`], streams payloads to a
/// sibling `.tmp` file under `home_path`, enforces maximum size limits and cancellation, and
/// atomically renames the completed file to its final `.pk3` destination.
#[derive(Clone)]
pub struct HttpDownloader {
    agent: ureq::Agent,
    config: HttpDownloadConfig,
}

impl std::fmt::Debug for HttpDownloader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpDownloader")
            .field("config", &self.config)
            .finish()
    }
}

impl Default for HttpDownloader {
    fn default() -> Self {
        Self::new(HttpDownloadConfig::default())
    }
}

impl HttpDownloader {
    /// Create a new [`HttpDownloader`] with the given configuration.
    #[must_use]
    pub fn new(config: HttpDownloadConfig) -> Self {
        let agent_config = ureq::Agent::config_builder()
            .timeout_connect(Some(config.connect_timeout))
            .timeout_per_read(Some(config.read_timeout))
            .max_redirects(config.max_redirects)
            .user_agent(config.user_agent.as_str())
            .build();
        let agent = ureq::Agent::new_with_config(agent_config);
        Self { agent, config }
    }

    /// Returns the downloader configuration.
    #[must_use]
    pub fn config(&self) -> &HttpDownloadConfig {
        &self.config
    }

    /// Download `rel_path` (`<mod>/<filename>.pk3`) from `base_url` into `home_path`.
    ///
    /// - Only `http://` and `https://` base URLs are permitted.
    /// - `rel_path` is strictly sanitized via [`sanitize_download_path`].
    /// - Streams into `<target>.tmp` and atomically renames to `<target>` on success.
    /// - Cleans up `<target>.tmp` on cancellation, size-limit violation, or I/O error.
    /// - Calls `on_progress` after each received chunk.
    pub fn download_pk3<F>(
        &self,
        base_url: &str,
        rel_path: &str,
        home_path: &Path,
        cancel: &AtomicBool,
        on_progress: F,
    ) -> Result<PathBuf, VfsError>
    where
        F: FnMut(&DownloadProgress),
    {
        validate_http_url(base_url)?;
        let sanitized = sanitize_download_path(rel_path)?;
        let rel_display = sanitized_to_forward_slash(&sanitized);

        if cancel.load(Ordering::Relaxed) {
            return Err(VfsError::DownloadCancelled);
        }

        let url = format!("{}/{}", base_url.trim().trim_end_matches('/'), rel_display);
        let mut request = self.agent.get(&url);
        if let Some(referer) = &self.config.referer {
            request = request.header("Referer", referer.as_str());
        }

        let response = request.call()?;
        let total_bytes = response.body().content_length();
        if let Some(len) = total_bytes
            && len > self.config.max_bytes
        {
            return Err(VfsError::DownloadTooLarge {
                received: len,
                limit: self.config.max_bytes,
            });
        }

        let reader = response.into_body().into_reader();
        self.stream_reader_to_pk3(
            reader,
            &sanitized,
            &rel_display,
            home_path,
            total_bytes,
            cancel,
            on_progress,
        )
    }

    /// Stream from an arbitrary [`Read`] source into `<home_path>/<sanitized>` using the same
    /// atomic `.tmp` -> `.pk3`, progress callback, max-size guard, and cancellation logic.
    #[allow(clippy::too_many_arguments)]
    fn stream_reader_to_pk3<R, F>(
        &self,
        mut reader: R,
        sanitized: &Path,
        rel_display: &str,
        home_path: &Path,
        total_bytes: Option<u64>,
        cancel: &AtomicBool,
        mut on_progress: F,
    ) -> Result<PathBuf, VfsError>
    where
        R: Read,
        F: FnMut(&DownloadProgress),
    {
        let target_path = home_path.join(sanitized);
        if let Some(parent) = target_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp_path = temp_path_for(&target_path);

        let stream_result = (|| -> Result<(), VfsError> {
            let file = File::create(&tmp_path)?;
            let mut writer = BufWriter::new(file);
            let mut buf = [0u8; 16 * 1024];
            let mut bytes_received = 0u64;

            loop {
                if cancel.load(Ordering::Relaxed) {
                    return Err(VfsError::DownloadCancelled);
                }

                let n = reader.read(&mut buf)?;
                if n == 0 {
                    break;
                }

                bytes_received = bytes_received.saturating_add(n as u64);
                if bytes_received > self.config.max_bytes {
                    return Err(VfsError::DownloadTooLarge {
                        received: bytes_received,
                        limit: self.config.max_bytes,
                    });
                }

                writer.write_all(&buf[..n])?;
                on_progress(&DownloadProgress {
                    file: rel_display.to_owned(),
                    bytes_received,
                    total_bytes,
                });
            }

            writer.flush()?;
            Ok(())
        })();

        if let Err(err) = stream_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }

        if let Err(err) = fs::rename(&tmp_path, &target_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err.into());
        }

        Ok(target_path)
    }
}

/// Outcome of feeding one `svc_download` block into [`UdpDownloadSession`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UdpBlockStatus {
    /// Block was accepted and appended; caller should acknowledge and request `next_block`.
    InProgress {
        /// Next sequential block index expected.
        next_block: u32,
        /// Cumulative bytes written so far.
        bytes_received: u64,
    },
    /// Duplicate/retransmitted block (`block_num < expected_block`); safely ignored.
    Duplicate {
        /// Next sequential block index still expected.
        expected_block: u32,
    },
    /// Empty EOF block received: temporary file flushed and atomically renamed to `.pk3`.
    Completed {
        /// Final `.pk3` path on disk.
        path: PathBuf,
        /// Total bytes written.
        bytes_received: u64,
    },
}

/// Sequential id Tech 3 `svc_download` UDP block reassembler.
///
/// Writes incoming blocks to a `.tmp` file under `home_path` and atomically renames it to the
/// sanitized `<mod>/<filename>.pk3` destination upon receiving an empty EOF block. If dropped
/// before completion, any partial `.tmp` file is automatically removed.
pub struct UdpDownloadSession {
    rel_display: String,
    target_path: PathBuf,
    tmp_path: PathBuf,
    writer: Option<BufWriter<File>>,
    expected_block: u32,
    bytes_received: u64,
    max_bytes: u64,
    completed: bool,
}

impl std::fmt::Debug for UdpDownloadSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UdpDownloadSession")
            .field("file", &self.rel_display)
            .field("target_path", &self.target_path)
            .field("expected_block", &self.expected_block)
            .field("bytes_received", &self.bytes_received)
            .field("max_bytes", &self.max_bytes)
            .field("completed", &self.completed)
            .finish()
    }
}

impl UdpDownloadSession {
    /// Begin a new UDP download session for `rel_path` (`<mod>/<filename>.pk3`) under `home_path`.
    pub fn start(home_path: &Path, rel_path: &str, max_bytes: u64) -> Result<Self, VfsError> {
        let sanitized = sanitize_download_path(rel_path)?;
        let rel_display = sanitized_to_forward_slash(&sanitized);
        let target_path = home_path.join(&sanitized);
        if let Some(parent) = target_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp_path = temp_path_for(&target_path);
        let file = File::create(&tmp_path)?;

        Ok(Self {
            rel_display,
            target_path,
            tmp_path,
            writer: Some(BufWriter::new(file)),
            expected_block: 0,
            bytes_received: 0,
            max_bytes,
            completed: false,
        })
    }

    /// Process an incoming `svc_download` block `(block_num, data)`.
    ///
    /// - If `block_num < expected_block`, returns [`UdpBlockStatus::Duplicate`].
    /// - If `block_num > expected_block`, returns [`VfsError::UnexpectedDownloadBlock`] without
    ///   aborting the session so the caller can re-request `expected_block`.
    /// - If `block_num == expected_block` and `data` is empty, flushes and atomically renames
    ///   `.tmp` -> `.pk3`, returning [`UdpBlockStatus::Completed`].
    /// - Otherwise writes `data`, advances `expected_block`, and returns
    ///   [`UdpBlockStatus::InProgress`].
    pub fn receive_block(
        &mut self,
        block_num: u32,
        data: &[u8],
    ) -> Result<UdpBlockStatus, VfsError> {
        if self.completed {
            return Err(VfsError::DownloadProtocol(
                "UDP download session is already completed".to_owned(),
            ));
        }

        if block_num < self.expected_block {
            return Ok(UdpBlockStatus::Duplicate {
                expected_block: self.expected_block,
            });
        }

        if block_num > self.expected_block {
            return Err(VfsError::UnexpectedDownloadBlock {
                expected: self.expected_block,
                got: block_num,
            });
        }

        if data.is_empty() {
            if let Some(mut writer) = self.writer.take() {
                writer.flush()?;
            }
            fs::rename(&self.tmp_path, &self.target_path)?;
            self.completed = true;
            return Ok(UdpBlockStatus::Completed {
                path: self.target_path.clone(),
                bytes_received: self.bytes_received,
            });
        }

        let new_total = self.bytes_received.saturating_add(data.len() as u64);
        if new_total > self.max_bytes {
            self.abort();
            return Err(VfsError::DownloadTooLarge {
                received: new_total,
                limit: self.max_bytes,
            });
        }

        let writer = self.writer.as_mut().ok_or_else(|| {
            VfsError::DownloadProtocol("UDP download session writer is closed".to_owned())
        })?;
        writer.write_all(data)?;

        self.bytes_received = new_total;
        self.expected_block = self.expected_block.checked_add(1).ok_or_else(|| {
            VfsError::DownloadProtocol("UDP download block counter overflowed".to_owned())
        })?;

        Ok(UdpBlockStatus::InProgress {
            next_block: self.expected_block,
            bytes_received: self.bytes_received,
        })
    }

    /// Abort the session, closing and deleting any partial `.tmp` file.
    pub fn abort(&mut self) {
        self.writer.take();
        if !self.completed {
            let _ = fs::remove_file(&self.tmp_path);
        }
    }

    /// Next sequential block number expected from the server.
    #[must_use]
    pub fn expected_block(&self) -> u32 {
        self.expected_block
    }

    /// Total payload bytes written so far.
    #[must_use]
    pub fn bytes_received(&self) -> u64 {
        self.bytes_received
    }

    /// Final `.pk3` path on disk once completed.
    #[must_use]
    pub fn target_path(&self) -> &Path {
        &self.target_path
    }

    /// Temporary `.tmp` file path used while downloading.
    #[must_use]
    pub fn tmp_path(&self) -> &Path {
        &self.tmp_path
    }

    /// Returns `true` once the EOF block has been received and the file renamed.
    #[must_use]
    pub fn is_completed(&self) -> bool {
        self.completed
    }

    /// Current progress snapshot (total size is unknown for UDP `svc_download`).
    #[must_use]
    pub fn progress(&self) -> DownloadProgress {
        DownloadProgress {
            file: self.rel_display.clone(),
            bytes_received: self.bytes_received,
            total_bytes: None,
        }
    }
}

impl Drop for UdpDownloadSession {
    fn drop(&mut self) {
        if !self.completed {
            self.abort();
        }
    }
}

fn validate_http_url(base_url: &str) -> Result<(), VfsError> {
    let trimmed = base_url.trim();
    if trimmed.is_empty() {
        return Err(VfsError::InvalidUrl {
            url: base_url.to_owned(),
            reason: "base URL is empty",
        });
    }
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err(VfsError::InvalidUrl {
            url: base_url.to_owned(),
            reason: "only http:// and https:// URLs are allowed",
        });
    }
    let after_scheme = if lower.starts_with("https://") {
        &trimmed["https://".len()..]
    } else {
        &trimmed["http://".len()..]
    };
    if after_scheme.is_empty() || after_scheme.starts_with('/') {
        return Err(VfsError::InvalidUrl {
            url: base_url.to_owned(),
            reason: "base URL is missing a host",
        });
    }
    Ok(())
}

fn temp_path_for(target_path: &Path) -> PathBuf {
    let mut os = target_path.as_os_str().to_os_string();
    os.push(".tmp");
    PathBuf::from(os)
}

fn sanitized_to_forward_slash(path: &Path) -> String {
    path.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}
