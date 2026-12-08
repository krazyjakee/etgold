//! HTTP/HTTPS `.pk3` autodownload (`ureq`) and id Tech 3 UDP `svc_download` block reassembly.

use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sha2::{Digest, Sha256};
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::DefaultConnector;

use crate::error::VfsError;
use crate::path::{sanitize_download_path, sanitize_local_download_path};
use crate::vfs::pk3_file_checksum;

mod sink;
mod udp;
mod url;

pub use sink::Pk3DownloadSink;
pub use udp::{UdpBlockStatus, UdpDownloadSession};
pub(crate) use url::parse_http_url;
use url::{DestinationResolver, ParsedUrl, percent_encode_path, resolve_redirect};
pub use url::{is_public_ip, validate_http_url};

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
        let mut builder = ureq::Agent::config_builder();
        if !config.allow_private_hosts {
            // An environment proxy (`HTTP(S)_PROXY`) resolves host names itself, so
            // `DestinationResolver` would never see the address and a server-supplied URL such
            // as `http://intranet.corp/` could reach the player's LAN. Game traffic is direct
            // UDP anyway, so server-chosen downloads connect directly too.
            builder = builder.proxy(None);
        }
        let agent_config = builder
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
            let file = create_exclusive_temp_file(&tmp_path)?;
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

pub(crate) fn temp_path_for(target_path: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();

    let name = target_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("download");
    let unique = if let Some(stem) = name
        .strip_suffix(".pk3")
        .or_else(|| name.strip_suffix(".PK3"))
    {
        format!("{stem}.{pid}.{seq}.pk3.tmp")
    } else {
        format!("{name}.{pid}.{seq}.tmp")
    };
    target_path.with_file_name(unique)
}

/// Atomically creates a brand-new temporary file (`O_EXCL` / `create_new`), refusing to follow
/// pre-existing symlinks or overwrite an existing sibling file.
pub(crate) fn create_exclusive_temp_file(path: &Path) -> std::io::Result<File> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

/// Lowercase hexadecimal encoding of `bytes` (e.g. a streamed SHA-256 digest).
#[must_use]
pub fn hex_lower(bytes: &[u8]) -> String {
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
