use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use tracing::warn;

use crate::codec::{
    MIRROR_ACCEPT_ENCODING, MirrorEncoding, decode_mirror_object, http_content_coding,
};
use crate::download::{
    DownloadProgress, HttpDownloader, sanitized_to_forward_slash, temp_path_for, validate_http_url,
    verify_and_commit,
};
use crate::error::VfsError;
use crate::path::sanitize_local_download_path;

use super::fingerprint::sha256_hex;
use super::index::{
    MAX_MIRROR_INDEX_BYTES, MIRROR_INDEX_GZ, MIRROR_INDEX_TSV, MirrorEntry, MirrorIndex,
    is_sha256_hex, is_stock_pak,
};

/// Where a fetched index came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MirrorIndexSource {
    /// Downloaded (`200 OK`) and cached.
    Downloaded,
    /// `304 Not Modified`: the cached copy is current.
    NotModified,
    /// The mirror could not be reached; an older cached copy is used.
    StaleCache,
}

/// Result of [`HttpDownloader::fetch_mirror_index`].
#[derive(Debug, Clone)]
pub struct FetchedMirrorIndex {
    /// The parsed index.
    pub index: MirrorIndex,
    /// Where it came from.
    pub source: MirrorIndexSource,
}

/// On-disk copy of one mirror's index plus its `ETag`.
struct IndexCache {
    dir: PathBuf,
}

struct CachedIndex {
    index: MirrorIndex,
    /// `(index file name, ETag)` of the cached response.
    etag: Option<(String, String)>,
}

impl IndexCache {
    fn new(root: &Path, base_url: &str) -> Self {
        let key = sha256_hex(base_url.to_ascii_lowercase().as_bytes());
        Self {
            dir: root.join(&key[..16]),
        }
    }

    fn load(&self) -> Option<CachedIndex> {
        let text = fs::read_to_string(self.dir.join(MIRROR_INDEX_TSV)).ok()?;
        let index = MirrorIndex::parse_tsv(&text).ok()?;
        let etag = fs::read_to_string(self.dir.join("etag"))
            .ok()
            .and_then(|raw| {
                let (variant, etag) = raw.trim_end().split_once('\t')?;
                let valid = !etag.is_empty()
                    && etag.len() <= 512
                    && etag.bytes().all(|b| (0x20..0x7f).contains(&b));
                (valid && (variant == MIRROR_INDEX_GZ || variant == MIRROR_INDEX_TSV))
                    .then(|| (variant.to_owned(), etag.to_owned()))
            });
        Some(CachedIndex { index, etag })
    }

    fn store(&self, index: &MirrorIndex, variant: &str, etag: Option<&str>) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        write_atomic(&self.dir.join(MIRROR_INDEX_TSV), index.to_tsv().as_bytes())?;
        let etag_path = self.dir.join("etag");
        match etag {
            Some(etag) => write_atomic(&etag_path, format!("{variant}\t{etag}\n").as_bytes()),
            None => match fs::remove_file(&etag_path) {
                Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
                _ => Ok(()),
            },
        }
    }
}

fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    use std::io::Write as _;

    let tmp = temp_path_for(path);
    let write_res =
        crate::download::create_exclusive_temp_file(&tmp).and_then(|mut file| file.write_all(data));
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

/// Whether an HTTP error means "this index variant does not exist here".
fn is_missing_object(err: &VfsError) -> bool {
    match err {
        VfsError::Http(inner) => matches!(**inner, ureq::Error::StatusCode(403 | 404 | 410)),
        _ => false,
    }
}

impl HttpDownloader {
    /// Fetches `<base_url>/index.tsv.gz` (falling back to `index.tsv`) and parses it.
    ///
    /// With `cache_dir`, the last good index and its `ETag` are kept on disk; the next fetch
    /// sends `If-None-Match` and reuses the cached copy on `304 Not Modified`, and an
    /// unreachable mirror falls back to the cached copy. The response body and the decompressed
    /// index are limited to [`MAX_MIRROR_INDEX_BYTES`]. No `Referer` is sent.
    pub fn fetch_mirror_index(
        &self,
        base_url: &str,
        cache_dir: Option<&Path>,
        cancel: &AtomicBool,
    ) -> Result<FetchedMirrorIndex, VfsError> {
        validate_http_url(base_url)?;
        let base = base_url.trim().trim_end_matches('/');
        let cache = cache_dir.map(|dir| IndexCache::new(dir, base));
        let mut cached = cache.as_ref().and_then(IndexCache::load);
        let cached_variant = cached
            .as_ref()
            .and_then(|c| c.etag.as_ref())
            .map(|(variant, _)| variant.as_str());
        let variants = if cached_variant == Some(MIRROR_INDEX_TSV) {
            [MIRROR_INDEX_TSV, MIRROR_INDEX_GZ]
        } else {
            [MIRROR_INDEX_GZ, MIRROR_INDEX_TSV]
        };

        let mut last_err = None;
        for variant in variants {
            let etag = cached
                .as_ref()
                .and_then(|c| c.etag.as_ref())
                .filter(|(v, _)| v == variant)
                .map(|(_, etag)| etag.as_str());
            let headers: Vec<(&str, &str)> = etag
                .map(|etag| ("If-None-Match", etag))
                .into_iter()
                .collect();
            let url = format!("{base}/{variant}");
            let result = self
                .get_validated(&url, &headers, cancel)
                .and_then(|response| {
                    if response.status() == ureq::http::StatusCode::NOT_MODIFIED {
                        return Ok(None);
                    }
                    let etag = response
                        .headers()
                        .get("etag")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    let mut body = Vec::new();
                    response
                        .into_body()
                        .into_reader()
                        .take(MAX_MIRROR_INDEX_BYTES + 1)
                        .read_to_end(&mut body)?;
                    if body.len() as u64 > MAX_MIRROR_INDEX_BYTES {
                        return Err(VfsError::DownloadTooLarge {
                            received: body.len() as u64,
                            limit: MAX_MIRROR_INDEX_BYTES,
                        });
                    }
                    Ok(Some((MirrorIndex::parse(&body)?, etag)))
                });
            match result {
                Ok(None) => {
                    if let Some(cached) = cached.take() {
                        return Ok(FetchedMirrorIndex {
                            index: cached.index,
                            source: MirrorIndexSource::NotModified,
                        });
                    }
                    last_err = Some(VfsError::DownloadProtocol(
                        "304 Not Modified without a cached mirror index".to_owned(),
                    ));
                    break;
                }
                Ok(Some((index, etag))) => {
                    if let Some(cache) = &cache
                        && let Err(err) = cache.store(&index, variant, etag.as_deref())
                    {
                        warn!(%err, mirror = %base, "could not cache mirror index");
                    }
                    return Ok(FetchedMirrorIndex {
                        index,
                        source: MirrorIndexSource::Downloaded,
                    });
                }
                Err(VfsError::DownloadCancelled) => return Err(VfsError::DownloadCancelled),
                Err(err) if is_missing_object(&err) => last_err = Some(err),
                Err(err) => {
                    last_err = Some(err);
                    break;
                }
            }
        }
        let err = last_err
            .unwrap_or_else(|| VfsError::DownloadProtocol(format!("no mirror index at {base}")));
        match cached {
            Some(cached) => {
                warn!(%err, mirror = %base, "mirror unreachable; using the cached index");
                Ok(FetchedMirrorIndex {
                    index: cached.index,
                    source: MirrorIndexSource::StaleCache,
                })
            }
            None => Err(err),
        }
    }

    /// Downloads `entry` from the mirror at `base_url` into `home_path/local`.
    ///
    /// Streams `<base_url>/<object_name>` into `<local>.tmp`, decoding compressed and
    /// ZIP-wrapped objects on the fly (see [`crate::codec`]: magic bytes decide, HTTP
    /// `Content-Encoding: gzip` / `zstd` is removed exactly once, and every layer is bounded in
    /// size and compression ratio). The result is only renamed to `local` after the decoded
    /// size matches the index, the SHA-256 matches `entry.sha256`, the file opens as a ZIP
    /// archive and its `Com_BlockChecksum` equals `expected_checksum` (the server's
    /// `sv_referencedPaks` value). Any mismatch deletes the `.tmp` file. Stock paks and
    /// encodings this build cannot decode are refused before any request. No `Referer` is sent
    /// (the game server address is not leaked to mirrors).
    #[allow(clippy::too_many_arguments)]
    pub fn download_mirror_pk3<F>(
        &self,
        base_url: &str,
        entry: &MirrorEntry,
        local: &str,
        expected_checksum: i32,
        home_path: &Path,
        cancel: &AtomicBool,
        mut on_progress: F,
    ) -> Result<PathBuf, VfsError>
    where
        F: FnMut(&DownloadProgress),
    {
        validate_http_url(base_url)?;
        let sanitized = sanitize_local_download_path(local)?;
        let rel_display = sanitized_to_forward_slash(&sanitized);
        if is_stock_pak(local) || is_stock_pak(&entry.canonical_name) {
            return Err(VfsError::UnsafeDownloadPath {
                path: local.to_owned(),
                reason: "stock W:ET paks are never fetched from mirrors",
            });
        }
        if !is_sha256_hex(&entry.sha256) {
            return Err(VfsError::MirrorIndex(format!(
                "invalid SHA-256 '{}'",
                entry.sha256
            )));
        }
        if !entry.encoding.is_supported() {
            return Err(VfsError::UnsupportedEncoding(format!(
                "mirror object encoding '{}'",
                entry.encoding
            )));
        }
        if entry.checksum != expected_checksum {
            return Err(VfsError::ChecksumMismatch {
                path: rel_display,
                expected: expected_checksum,
                actual: entry.checksum,
            });
        }
        let max_bytes = self.config().max_bytes;
        if entry.size > max_bytes {
            return Err(VfsError::DownloadTooLarge {
                received: entry.size,
                limit: max_bytes,
            });
        }

        // Already-compressed objects must not be compressed again in transit.
        let accept = match entry.encoding {
            MirrorEncoding::Identity => MIRROR_ACCEPT_ENCODING,
            _ => "identity",
        };
        let headers = [("Accept-Encoding", accept)];
        let response = self.get_validated(&entry.object_url(base_url), &headers, cancel)?;
        let content_encoding = response
            .headers()
            .get("content-encoding")
            .and_then(|v| v.to_str().ok());
        let http = http_content_coding(content_encoding)?;
        // `ureq` reports no length for bodies it decompresses itself. The decoded size is
        // checked exactly before install; an indexed transfer size lets a wrong compressed
        // object fail before its body is read.
        if let Some(len) = response.body().content_length() {
            if len > max_bytes {
                return Err(VfsError::DownloadTooLarge {
                    received: len,
                    limit: max_bytes,
                });
            }
            if content_encoding.is_none()
                && entry.encoding != MirrorEncoding::Identity
                && let Some(expected) = entry.transfer_size
                && len != expected
            {
                return Err(VfsError::IncompleteDownload {
                    received: len,
                    expected,
                });
            }
        }

        let target_path = home_path.join(&sanitized);
        if let Some(parent) = target_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp_path = temp_path_for(&target_path);
        let expected_sha = entry.sha256.to_ascii_lowercase();
        let reader = response.into_body().into_reader();
        let progress = |bytes_received: u64| {
            on_progress(&DownloadProgress {
                file: rel_display.clone(),
                bytes_received,
                total_bytes: Some(entry.size),
            });
        };
        let committed = decode_mirror_object(
            reader,
            http,
            &tmp_path,
            &expected_sha,
            entry.size,
            max_bytes,
            cancel,
            progress,
        )
        .and_then(|(size, sha256)| {
            if sha256 != expected_sha {
                return Err(VfsError::Sha256Mismatch {
                    path: rel_display.clone(),
                    expected: expected_sha.clone(),
                    actual: sha256,
                });
            }
            verify_and_commit(
                &tmp_path,
                &target_path,
                &rel_display,
                size,
                Some(entry.size),
                Some(expected_checksum),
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
