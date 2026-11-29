//! HTTP/HTTPS `.pk3` autodownload (`ureq`) and id Tech 3 UDP `svc_download` block reassembly.

use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sha2::{Digest, Sha256};
use ureq::http::Uri;
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};

use crate::error::VfsError;
use crate::path::{sanitize_download_path, sanitize_local_download_path};
use crate::vfs::pk3_file_checksum;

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
    /// Maximum number of HTTP redirects to follow. Every hop is re-validated (scheme, userinfo,
    /// destination address policy) and `https://` -> `http://` downgrades are refused.
    pub max_redirects: u32,
    /// Optional `Referer` header (W:ET sends `ET://<server_ip>:<port>`).
    pub referer: Option<String>,
    /// HTTP `User-Agent` header value.
    pub user_agent: String,
    /// Allow loopback, private (RFC 1918 / ULA), link-local and other non-public destinations.
    ///
    /// Off by default so a game server cannot point the client at internal services (SSRF);
    /// callers enable it only when the game server itself is on such a network (LAN play).
    pub allow_private_hosts: bool,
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
            allow_private_hosts: false,
        }
    }
}

/// One `.pk3` to fetch over HTTP: the server-side name used in the URL, the local destination,
/// and what the finished file must match before it is moved into place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pk3DownloadTarget<'a> {
    /// `<mod>/<file>.pk3` appended to the base URL.
    pub remote: &'a str,
    /// `<mod>/<file>.pk3` destination under `home_path` (may differ from `remote` when a pak
    /// with the same name but another checksum already exists).
    pub local: &'a str,
    /// Size announced by the game server, if known.
    pub expected_size: Option<u64>,
    /// Unkeyed pak checksum from `sv_referencedPaks`, if known.
    pub expected_checksum: Option<i32>,
}

impl<'a> Pk3DownloadTarget<'a> {
    /// Target fetching and storing `rel_path` without size or checksum expectations.
    #[must_use]
    pub fn new(rel_path: &'a str) -> Self {
        Self {
            remote: rel_path,
            local: rel_path,
            expected_size: None,
            expected_checksum: None,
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
        // Redirects are followed manually so every hop can be validated.
        let agent_config = ureq::Agent::config_builder()
            .timeout_connect(Some(config.connect_timeout))
            .timeout_per_read(Some(config.read_timeout))
            .max_redirects(0)
            .user_agent(config.user_agent.as_str())
            .build();
        let resolver = DestinationResolver {
            inner: DefaultResolver::default(),
            allow_private: config.allow_private_hosts,
        };
        let agent = ureq::Agent::with_parts(agent_config, DefaultConnector::default(), resolver);
        Self { agent, config }
    }

    /// Returns the downloader configuration.
    #[must_use]
    pub fn config(&self) -> &HttpDownloadConfig {
        &self.config
    }

    /// Download `rel_path` (`<mod>/<filename>.pk3`) from `base_url` into `home_path`.
    ///
    /// Shorthand for [`Self::download_pk3_to`] with the same remote and local name and no
    /// size or checksum expectation (the result must still be a valid `.pk3`).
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
        self.download_pk3_to(
            base_url,
            &Pk3DownloadTarget::new(rel_path),
            home_path,
            cancel,
            on_progress,
        )
    }

    /// Download `target.remote` from `base_url` into `home_path/target.local`.
    ///
    /// - `base_url` must be a plain `http://` / `https://` URL (no userinfo, query or fragment)
    ///   and, unless [`HttpDownloadConfig::allow_private_hosts`] is set, must not point at a
    ///   loopback / private / link-local destination. Redirects are re-checked on every hop and
    ///   may not downgrade `https://` to `http://`.
    /// - Both paths are strictly sanitized via [`sanitize_download_path`].
    /// - Streams into `<local>.tmp`; the file is only renamed to `<local>` after its size matches
    ///   the announced size, it opens as a ZIP archive, and its pak checksum matches
    ///   `target.expected_checksum` (when given).
    /// - Cleans up `<local>.tmp` on cancellation, size-limit violation, verification failure, or
    ///   I/O error.
    /// - Calls `on_progress` after each received chunk.
    pub fn download_pk3_to<F>(
        &self,
        base_url: &str,
        target: &Pk3DownloadTarget<'_>,
        home_path: &Path,
        cancel: &AtomicBool,
        on_progress: F,
    ) -> Result<PathBuf, VfsError>
    where
        F: FnMut(&DownloadProgress),
    {
        validate_http_url(base_url)?;
        let remote = sanitize_download_path(target.remote)?;
        let remote_display = sanitized_to_forward_slash(&remote);
        let sanitized = sanitize_local_download_path(target.local)?;
        let rel_display = sanitized_to_forward_slash(&sanitized);

        if cancel.load(Ordering::Relaxed) {
            return Err(VfsError::DownloadCancelled);
        }
        if let Some(len) = target.expected_size
            && len > self.config.max_bytes
        {
            return Err(VfsError::DownloadTooLarge {
                received: len,
                limit: self.config.max_bytes,
            });
        }

        let url = format!(
            "{}/{}",
            base_url.trim().trim_end_matches('/'),
            percent_encode_path(&remote_display)
        );
        let headers: Vec<(&str, &str)> = self
            .config
            .referer
            .as_deref()
            .map(|referer| ("Referer", referer))
            .into_iter()
            .collect();
        let response = self.get_validated(&url, &headers, cancel)?;

        let content_length = response.body().content_length();
        if let Some(len) = content_length
            && len > self.config.max_bytes
        {
            return Err(VfsError::DownloadTooLarge {
                received: len,
                limit: self.config.max_bytes,
            });
        }
        if let (Some(len), Some(announced)) = (content_length, target.expected_size)
            && len != announced
        {
            return Err(VfsError::IncompleteDownload {
                received: len,
                expected: announced,
            });
        }
        let total_bytes = content_length.or(target.expected_size);

        let reader = response.into_body().into_reader();
        self.stream_reader_to_pk3(
            reader,
            &sanitized,
            &rel_display,
            home_path,
            total_bytes,
            target.expected_checksum,
            None,
            cancel,
            on_progress,
        )
    }

    /// `GET url` with `headers`, following up to [`HttpDownloadConfig::max_redirects`]
    /// redirects. Every hop is re-validated (scheme, userinfo, destination address policy) and
    /// `https://` -> `http://` downgrades are refused. `304 Not Modified` is returned like any
    /// other final response; `4xx` / `5xx` statuses are errors.
    pub(crate) fn get_validated(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        cancel: &AtomicBool,
    ) -> Result<ureq::http::Response<ureq::Body>, VfsError> {
        let mut url = url.to_owned();
        let mut current = parse_http_url(&url, false).map_err(|reason| VfsError::InvalidUrl {
            url: url.clone(),
            reason,
        })?;
        let mut redirects = 0u32;
        loop {
            self.check_destination(&current, &url)?;
            if cancel.load(Ordering::Relaxed) {
                return Err(VfsError::DownloadCancelled);
            }
            let mut request = self.agent.get(&url);
            for &(name, value) in headers {
                request = request.header(name, value);
            }
            let response = request.call()?;
            let status = response.status();
            if !status.is_redirection() || status == ureq::http::StatusCode::NOT_MODIFIED {
                return Ok(response);
            }
            if redirects >= self.config.max_redirects {
                return Err(VfsError::DownloadProtocol(format!(
                    "too many HTTP redirects (limit {})",
                    self.config.max_redirects
                )));
            }
            redirects += 1;
            let location = response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| {
                    VfsError::DownloadProtocol("HTTP redirect without a Location header".to_owned())
                })?;
            let next_url = resolve_redirect(&current, location);
            let next = parse_http_url(&next_url, true).map_err(|reason| VfsError::InvalidUrl {
                url: next_url.clone(),
                reason,
            })?;
            if current.https && !next.https {
                return Err(VfsError::InvalidUrl {
                    url: next_url,
                    reason: "HTTPS to HTTP redirect downgrade is not allowed",
                });
            }
            url = next_url;
            current = next;
        }
    }

    fn check_destination(&self, parsed: &ParsedUrl, url: &str) -> Result<(), VfsError> {
        if self.config.allow_private_hosts {
            return Ok(());
        }
        let blocked = match parsed.host.parse::<IpAddr>() {
            Ok(ip) => !is_public_ip(ip),
            Err(_) => parsed.host == "localhost" || parsed.host.ends_with(".localhost"),
        };
        if blocked {
            return Err(VfsError::InvalidUrl {
                url: url.to_owned(),
                reason: "download destination is a loopback, private, or link-local address",
            });
        }
        Ok(())
    }

    /// Stream from an arbitrary [`Read`] source into `<home_path>/<sanitized>` using the same
    /// atomic `.tmp` -> `.pk3`, progress callback, max-size guard, cancellation, and
    /// size / ZIP / checksum verification logic. With `expected_sha256` (lowercase hex) the
    /// received bytes must also hash to that SHA-256 digest before anything is renamed.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn stream_reader_to_pk3<R, F>(
        &self,
        mut reader: R,
        sanitized: &Path,
        rel_display: &str,
        home_path: &Path,
        total_bytes: Option<u64>,
        expected_checksum: Option<i32>,
        expected_sha256: Option<&str>,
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

        let stream_result = (|| -> Result<(u64, Option<String>), VfsError> {
            let file = File::create(&tmp_path)?;
            let mut writer = BufWriter::new(file);
            let mut buf = [0u8; 16 * 1024];
            let mut bytes_received = 0u64;
            let mut hasher = expected_sha256.map(|_| Sha256::new());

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
                if let Some(hasher) = hasher.as_mut() {
                    hasher.update(&buf[..n]);
                }
                on_progress(&DownloadProgress {
                    file: rel_display.to_owned(),
                    bytes_received,
                    total_bytes,
                });
            }

            writer.flush()?;
            Ok((bytes_received, hasher.map(|h| hex_lower(&h.finalize()))))
        })();

        let committed = stream_result.and_then(|(bytes_received, digest)| {
            if let (Some(expected), Some(actual)) = (expected_sha256, digest)
                && !expected.eq_ignore_ascii_case(&actual)
            {
                return Err(VfsError::Sha256Mismatch {
                    path: rel_display.to_owned(),
                    expected: expected.to_ascii_lowercase(),
                    actual,
                });
            }
            verify_and_commit(
                &tmp_path,
                &target_path,
                rel_display,
                bytes_received,
                total_bytes,
                expected_checksum,
                true,
            )
        });
        if let Err(err) = committed {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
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
    /// Empty EOF block received: temporary file flushed, verified (announced size, non-empty, and
    /// ZIP structure + checksum when a checksum is expected) and atomically renamed to `.pk3`.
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
    expected_size: Option<u64>,
    expected_checksum: Option<i32>,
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
            .field("expected_size", &self.expected_size)
            .field("expected_checksum", &self.expected_checksum)
            .field("completed", &self.completed)
            .finish()
    }
}

impl UdpDownloadSession {
    /// Begin a new UDP download session for `rel_path` (`<mod>/<filename>.pk3` or
    /// `<mod>/dlcache/<filename>.pk3`) under `home_path`.
    pub fn start(home_path: &Path, rel_path: &str, max_bytes: u64) -> Result<Self, VfsError> {
        let sanitized = sanitize_local_download_path(rel_path)?;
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
            expected_size: None,
            expected_checksum: None,
            completed: false,
        })
    }

    /// Sets the file size announced by the server (`svc_download` block 0); the finished file
    /// must match it exactly. Sizes above `max_bytes` fail immediately.
    pub fn set_expected_size(&mut self, size: Option<u64>) -> Result<(), VfsError> {
        if let Some(len) = size
            && len > self.max_bytes
        {
            self.abort();
            return Err(VfsError::DownloadTooLarge {
                received: len,
                limit: self.max_bytes,
            });
        }
        self.expected_size = size;
        Ok(())
    }

    /// Sets the unkeyed pak checksum (`sv_referencedPaks`) the finished file must match; with a
    /// checksum set, the finished file must also open as a ZIP archive.
    pub fn set_expected_checksum(&mut self, checksum: Option<i32>) {
        self.expected_checksum = checksum;
    }

    /// Process an incoming `svc_download` block `(block_num, data)`.
    ///
    /// - If `block_num < expected_block`, returns [`UdpBlockStatus::Duplicate`].
    /// - If `block_num > expected_block`, returns [`VfsError::UnexpectedDownloadBlock`] without
    ///   aborting the session so the caller can re-request `expected_block`.
    /// - If `block_num == expected_block` and `data` is empty, flushes, verifies the announced
    ///   size, that the file is non-empty and (with an expected checksum) its ZIP structure and
    ///   checksum, and atomically renames `.tmp` -> `.pk3`, returning
    ///   [`UdpBlockStatus::Completed`]. A verification failure deletes the `.tmp` file.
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
            let committed = (|| -> Result<(), VfsError> {
                if let Some(mut writer) = self.writer.take() {
                    writer.flush()?;
                }
                verify_and_commit(
                    &self.tmp_path,
                    &self.target_path,
                    &self.rel_display,
                    self.bytes_received,
                    self.expected_size,
                    self.expected_checksum,
                    self.expected_checksum.is_some(),
                )
            })();
            if let Err(err) = committed {
                self.abort();
                return Err(err);
            }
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

    /// Current progress snapshot (total size as announced by the server, if any).
    #[must_use]
    pub fn progress(&self) -> DownloadProgress {
        DownloadProgress {
            file: self.rel_display.clone(),
            bytes_received: self.bytes_received,
            total_bytes: self.expected_size,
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

/// Checks the finished `.tmp` file and atomically renames it to `target`.
///
/// Rejects size mismatches against the announced size, empty files, files that are not ZIP
/// archives (e.g. an HTML error page served with `200 OK`; checked when `validate_zip` is set or
/// a checksum is expected), and paks whose checksum differs from the one the server referenced.
pub(crate) fn verify_and_commit(
    tmp_path: &Path,
    target_path: &Path,
    rel_display: &str,
    bytes_received: u64,
    expected_size: Option<u64>,
    expected_checksum: Option<i32>,
    validate_zip: bool,
) -> Result<(), VfsError> {
    if let Some(expected) = expected_size
        && bytes_received != expected
    {
        return Err(VfsError::IncompleteDownload {
            received: bytes_received,
            expected,
        });
    }
    if bytes_received == 0 {
        return Err(VfsError::DownloadProtocol(format!(
            "download of {rel_display} is empty"
        )));
    }
    if validate_zip || expected_checksum.is_some() {
        let actual = pk3_file_checksum(tmp_path)?;
        if let Some(expected) = expected_checksum
            && expected != actual
        {
            return Err(VfsError::ChecksumMismatch {
                path: rel_display.to_owned(),
                expected,
                actual,
            });
        }
    }
    fs::rename(tmp_path, target_path)?;
    Ok(())
}

/// Validates a download base URL (e.g. `sv_wwwBaseURL`).
///
/// Accepts only `http://` / `https://` URLs with a well-formed host (DNS name, IPv4, or bracketed
/// IPv6) and optional port; rejects userinfo (`user@host`), queries, fragments, whitespace,
/// control characters, backslashes and non-ASCII text. Destination address policy is enforced
/// separately when the download starts.
pub fn validate_http_url(base_url: &str) -> Result<(), VfsError> {
    parse_http_url(base_url, false)
        .map(|_| ())
        .map_err(|reason| VfsError::InvalidUrl {
            url: base_url.to_owned(),
            reason,
        })
}

/// Returns `true` for globally routable unicast addresses.
///
/// Loopback, unspecified, RFC 1918 / unique-local, link-local (including cloud metadata
/// `169.254.169.254`), carrier-grade NAT, multicast, broadcast, documentation, benchmarking and
/// reserved ranges are not public. IPv4-mapped / NAT64 IPv6 addresses are judged by their
/// embedded IPv4 address.
#[must_use]
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => is_public_ipv6(v6),
    }
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(a == 0
        || a == 10
        || a == 127
        || (a == 100 && (64..128).contains(&b))
        || (a == 169 && b == 254)
        || (a == 172 && (16..32).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        || (a == 192 && b == 0 && c == 2)
        || (a == 192 && b == 168)
        || (a == 198 && (b == 18 || b == 19))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
        || a >= 224)
}

fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_ipv4(v4);
    }
    let seg = ip.segments();
    // NAT64 well-known prefix 64:ff9b::/96.
    if seg[0] == 0x64 && seg[1] == 0xff9b && seg[2..6].iter().all(|&s| s == 0) {
        let [.., hi, lo] = seg;
        let v4 = Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8);
        return is_public_ipv4(v4);
    }
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_multicast()
        // Deprecated IPv4-compatible ::a.b.c.d.
        || seg[..6].iter().all(|&s| s == 0)
        // Unique local fc00::/7.
        || (seg[0] & 0xfe00) == 0xfc00
        // Link-local fe80::/10 and deprecated site-local fec0::/10.
        || (seg[0] & 0xffc0) == 0xfe80
        || (seg[0] & 0xffc0) == 0xfec0
        // Documentation 2001:db8::/32.
        || (seg[0] == 0x2001 && seg[1] == 0x0db8))
}

/// Components of a validated `http(s)://` URL.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedUrl {
    https: bool,
    /// `host[:port]` as written (IPv6 hosts keep their brackets).
    authority: String,
    /// Lowercase host without IPv6 brackets.
    host: String,
    /// Path (and query, when allowed) after the authority; may be empty.
    path: String,
}

/// Strict `http(s)://host[:port][/path]` parser. `allow_query` permits a `?query` (redirect
/// targets such as signed CDN URLs); fragments and userinfo are always rejected.
fn parse_http_url(url: &str, allow_query: bool) -> Result<ParsedUrl, &'static str> {
    let url = url.trim();
    if url.is_empty() {
        return Err("URL is empty");
    }
    if url
        .bytes()
        .any(|b| !b.is_ascii() || b.is_ascii_control() || b == b' ' || b == b'\\')
    {
        return Err("URL contains whitespace, control, backslash, or non-ASCII characters");
    }
    let lower = url.to_ascii_lowercase();
    let (https, rest) = if lower.starts_with("https://") {
        (true, &url["https://".len()..])
    } else if lower.starts_with("http://") {
        (false, &url["http://".len()..])
    } else {
        return Err("only http:// and https:// URLs are allowed");
    };
    if rest.contains('#') {
        return Err("URL fragments are not allowed");
    }
    if !allow_query && rest.contains('?') {
        return Err("URL queries are not allowed");
    }
    let authority_end = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(authority_end);
    if authority.is_empty() {
        return Err("URL is missing a host");
    }
    if authority.contains('@') {
        return Err("URL userinfo is not allowed");
    }
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let (host, after) = v6.split_once(']').ok_or("malformed IPv6 host")?;
        if host.parse::<Ipv6Addr>().is_err() {
            return Err("malformed IPv6 host");
        }
        (host, after)
    } else {
        let host_end = authority.find(':').unwrap_or(authority.len());
        let host = &authority[..host_end];
        if host.is_empty()
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        {
            return Err("URL host contains invalid characters");
        }
        (host, &authority[host_end..])
    };
    if !port.is_empty() {
        let digits = port.strip_prefix(':').ok_or("malformed URL port")?;
        if digits.is_empty() || digits.parse::<u16>().is_err() {
            return Err("malformed URL port");
        }
    }
    Ok(ParsedUrl {
        https,
        authority: authority.to_owned(),
        host: host.to_ascii_lowercase(),
        path: path.to_owned(),
    })
}

/// Resolves an HTTP `Location` header against the current URL (fragments are dropped).
fn resolve_redirect(current: &ParsedUrl, location: &str) -> String {
    let location = location.trim();
    let location = location.split('#').next().unwrap_or_default();
    let scheme = if current.https { "https" } else { "http" };
    // Any `scheme:` prefix makes the location absolute; non-HTTP schemes are then rejected by
    // the parser instead of being glued onto the current path.
    let has_scheme = location.split_once(':').is_some_and(|(prefix, _)| {
        prefix.starts_with(|c: char| c.is_ascii_alphabetic())
            && prefix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    });
    if has_scheme {
        location.to_owned()
    } else if location.starts_with("//") {
        format!("{scheme}:{location}")
    } else if location.starts_with('/') {
        format!("{scheme}://{}{location}", current.authority)
    } else {
        let path = current.path.split('?').next().unwrap_or_default();
        let dir = path.rfind('/').map_or("", |i| &path[..i]);
        format!("{scheme}://{}{dir}/{location}", current.authority)
    }
}

/// DNS resolver that drops non-public addresses (unless allowed), so DNS names cannot be used to
/// reach loopback / private / link-local services. Applies to every connection, including
/// redirect hops; the user's own configured proxy is exempt.
#[derive(Debug)]
struct DestinationResolver {
    inner: DefaultResolver,
    allow_private: bool,
}

impl Resolver for DestinationResolver {
    fn resolve(
        &self,
        uri: &Uri,
        config: &ureq::config::Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let addrs = self.inner.resolve(uri, config, timeout)?;
        let is_proxy = config
            .proxy()
            .is_some_and(|proxy| uri.host() == Some(proxy.host()));
        if self.allow_private || is_proxy {
            return Ok(addrs);
        }
        let mut public = self.inner.empty();
        for addr in addrs.iter().filter(|addr| is_public_ip(addr.ip())) {
            public.push(*addr);
        }
        if public.is_empty() {
            return Err(ureq::Error::BadUri(format!(
                "{} resolves only to loopback, private, or link-local addresses",
                uri.host().unwrap_or_default()
            )));
        }
        Ok(public)
    }
}

pub(crate) fn temp_path_for(target_path: &Path) -> PathBuf {
    let mut os = target_path.as_os_str().to_os_string();
    os.push(".tmp");
    PathBuf::from(os)
}

/// Percent-encodes a sanitized `<mod>/<file>.pk3` path for an HTTP request line: RFC 3986
/// `pchar`s and `/` pass through, anything else (`#`, `%`, `^`...) becomes `%XX`.
fn percent_encode_path(path: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(path.len());
    for b in path.bytes() {
        if b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'/' | b'-'
                    | b'.'
                    | b'_'
                    | b'~'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
                    | b':'
                    | b'@'
            )
        {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

/// Lowercase hexadecimal encoding of `bytes`.
pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub(crate) fn sanitized_to_forward_slash(path: &Path) -> String {
    path.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(url: &str) -> ParsedUrl {
        parse_http_url(url, true).unwrap()
    }

    #[test]
    fn redirect_locations_resolve_against_the_current_url() {
        let cur = parsed("https://dl.example.com:8443/et/etmain/map.pk3");
        assert_eq!(
            resolve_redirect(&cur, "/mirror/etmain/map.pk3"),
            "https://dl.example.com:8443/mirror/etmain/map.pk3"
        );
        assert_eq!(
            resolve_redirect(&cur, "other.pk3#frag"),
            "https://dl.example.com:8443/et/etmain/other.pk3"
        );
        assert_eq!(
            resolve_redirect(&cur, "//cdn.example.net/x.pk3"),
            "https://cdn.example.net/x.pk3"
        );
        assert_eq!(
            resolve_redirect(&cur, "HTTP://cdn.example.net/x.pk3"),
            "HTTP://cdn.example.net/x.pk3"
        );
        // Foreign schemes stay absolute so the parser rejects them.
        let foreign = resolve_redirect(&cur, "file:///etc/passwd");
        assert!(parse_http_url(&foreign, true).is_err());
    }

    #[test]
    fn redirect_targets_allow_queries_but_never_userinfo_or_fragments() {
        let signed = parsed("https://cdn.example.net/x.pk3?sig=abc");
        assert_eq!(signed.host, "cdn.example.net");
        assert_eq!(signed.path, "/x.pk3?sig=abc");
        assert!(parse_http_url("https://cdn.example.net/x.pk3?sig=abc", false).is_err());
        assert!(parse_http_url("https://u:p@cdn.example.net/x.pk3", true).is_err());
        assert!(parse_http_url("https://cdn.example.net/x.pk3#f", true).is_err());
        let v6 = parsed("http://[FE80::1]:8080/a");
        assert_eq!((v6.host.as_str(), v6.https), ("fe80::1", false));
    }
}
