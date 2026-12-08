//! Official ET:Legacy mod `.pk3` mirror (`https://www.etlegacy.com`).
//!
//! When a server references an official ET:Legacy mod archive (`legacy/legacy_v<X>.<Y>[.<Z>].pk3`)
//! that is missing locally—and either the server only offers slow UDP or its FastDL copy fails
//! checksum verification—ETGold can resolve the release on `etlegacy.com`, download the official
//! `etlegacy-mod-v<ver>.zip` over HTTPS (verifying its published SHA-256 when listed), extract
//! `legacy_v<ver>.pk3`, and verify the resulting pak against the server's `sv_referencedPaks`
//! checksum before installing it under `fs_homepath`.

use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use sha2::{Digest, Sha256};
use zip::ZipArchive;

use crate::codec::check_ratio;
use crate::download::{
    DownloadProgress, HttpDownloader, create_exclusive_temp_file, hex_lower, parse_http_url,
    sanitized_to_forward_slash, temp_path_for, validate_http_url, verify_and_commit,
};
use crate::error::VfsError;
use crate::mirror::is_sha256_hex;
use crate::path::sanitize_local_download_path;
use crate::vfs::MAX_PK3_ENTRIES;

/// Official ET:Legacy website base URL hosting release listings and `etlegacy-mod-v*.zip` archives.
pub const ETLEGACY_OFFICIAL_BASE_URL: &str = "https://www.etlegacy.com";

/// Maximum size of HTML pages fetched while resolving an official ET:Legacy release (2 MiB).
const MAX_RELEASE_HTML_BYTES: u64 = 2 * 1024 * 1024;

/// Resolved official `etlegacy-mod-v<version>.zip` download metadata from `etlegacy.com`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfficialModArchive {
    /// Absolute HTTP(S) download URL for `etlegacy-mod-v<version>.zip`.
    pub download_url: String,
    /// Expected lowercase hex SHA-256 of the mod ZIP archive, if published on the release page.
    pub sha256: Option<String>,
    /// Canonical archive filename (`etlegacy-mod-v<version>.zip`).
    pub filename: String,
}

/// If `remote` names an official ET:Legacy release pak (`legacy/legacy_v<X>.<Y>[.<Z>].pk3` with
/// clean numeric version components), returns the version string (e.g. `"2.84.0"`).
///
/// Rejects development / dirty builds (`_dirty`, `-rc1`), custom paks, and other mod folders so
/// only official ET:Legacy releases are queried on `etlegacy.com`.
#[must_use]
pub fn parse_official_etlegacy_pk3(remote: &str) -> Option<String> {
    let trimmed = remote.trim().replace('\\', "/");
    let mut parts = trimmed.split('/');
    let (Some(dir), Some(file), None) = (parts.next(), parts.next(), parts.next()) else {
        return None;
    };
    if !dir.eq_ignore_ascii_case("legacy") {
        return None;
    }
    let lower = file.to_ascii_lowercase();
    let stem = lower.strip_suffix(".pk3")?;
    let ver = stem.strip_prefix("legacy_v")?;
    let segments: Vec<&str> = ver.split('.').collect();
    if !(2..=3).contains(&segments.len()) {
        return None;
    }
    if segments
        .iter()
        .all(|seg| !seg.is_empty() && seg.len() <= 4 && seg.bytes().all(|b| b.is_ascii_digit()))
    {
        Some(ver.to_owned())
    } else {
        None
    }
}

/// Resolves a relative or absolute HTML link against `base_url`, rejecting cross-origin links
/// and `https://` -> `http://` scheme downgrades.
fn resolve_base_link(base_url: &str, href: &str) -> Option<String> {
    let href = href.trim();
    if href.is_empty() {
        return None;
    }
    let resolved = if href.starts_with("http://") || href.starts_with("https://") {
        href.to_owned()
    } else if href.starts_with("//") || href.contains("://") {
        return None;
    } else {
        format!(
            "{}/{}",
            base_url.trim().trim_end_matches('/'),
            href.trim_start_matches('/')
        )
    };
    let base_parsed = parse_http_url(base_url.trim(), false).ok()?;
    let target_parsed = parse_http_url(&resolved, true).ok()?;
    if base_parsed.https && !target_parsed.https {
        return None;
    }
    if !base_parsed.host.eq_ignore_ascii_case(&target_parsed.host) {
        return None;
    }
    Some(resolved)
}

/// Extracts the release page URL for `version` (e.g. `"2.84.0"`) from the HTML of
/// `{base_url}/download/release/list`.
#[must_use]
pub fn parse_release_list_url(html: &str, version: &str, base_url: &str) -> Option<String> {
    let target = format!(">{version}<");
    let mut search_from = 0;
    while let Some(rel_pos) = html[search_from..].find(&target) {
        let abs_pos = search_from + rel_pos;
        let mut window_start = abs_pos.saturating_sub(256);
        while window_start > 0 && !html.is_char_boundary(window_start) {
            window_start -= 1;
        }
        let prefix = &html[window_start..abs_pos];
        if let Some(href_pos) = prefix.rfind("href=\"") {
            let after = &prefix[href_pos + 6..];
            if let Some(end) = after.find('"') {
                let href = &after[..end];
                if href.contains("/download/release/")
                    && let Some(resolved) = resolve_base_link(base_url, href)
                {
                    return Some(resolved);
                }
            }
        }
        search_from = abs_pos + target.len();
    }
    None
}

/// Extracts an HTML attribute value (`attr="..."`) from `snippet`.
fn extract_html_attr<'a>(snippet: &'a str, attr: &str) -> Option<&'a str> {
    let needle = format!("{attr}=\"");
    let start = snippet.find(&needle)? + needle.len();
    let end = snippet[start..].find('"')?;
    Some(&snippet[start..start + end])
}

/// Extracts the `etlegacy-mod-v<version>.zip` download URL and optional published SHA-256 digest
/// from an official ET:Legacy release page.
#[must_use]
pub fn parse_release_mod_archive(
    html: &str,
    version: &str,
    base_url: &str,
) -> Option<OfficialModArchive> {
    let filename = format!("etlegacy-mod-v{version}.zip");
    let title_needle = format!("title=\"{filename}\"");
    let mut download_url = None;
    let mut search_from = 0;

    while let Some(rel_pos) = html[search_from..].find(&title_needle) {
        let abs_pos = search_from + rel_pos;
        let tag_start = html[..abs_pos].rfind('<').unwrap_or(abs_pos);
        let tag_end = html[abs_pos..]
            .find('>')
            .map_or(html.len(), |off| abs_pos + off + 1);
        let tag = &html[tag_start..tag_end];
        if let Some(raw) =
            extract_html_attr(tag, "data-href").or_else(|| extract_html_attr(tag, "href"))
            && raw.contains("/download/file/")
            && let Some(resolved) = resolve_base_link(base_url, raw)
        {
            download_url = Some(resolved);
            break;
        }
        search_from = abs_pos + title_needle.len();
    }

    let download_url = download_url?;
    let sha256 = parse_archive_sha256(html, &filename);
    Some(OfficialModArchive {
        download_url,
        sha256,
        filename,
    })
}

/// Finds the published SHA-256 digest associated with `archive_filename` in `<dl>` checksum blocks.
fn parse_archive_sha256(html: &str, archive_filename: &str) -> Option<String> {
    let mut search_from = 0;
    while let Some(rel_pos) = html[search_from..].find(archive_filename) {
        let abs_pos = search_from + rel_pos;
        let mut tail_end = abs_pos.saturating_add(1024).min(html.len());
        while tail_end < html.len() && !html.is_char_boundary(tail_end) {
            tail_end += 1;
        }
        let window = &html[abs_pos..tail_end];
        // Stop at the end of this `<dl>` block so we never pick another archive's hash.
        let dl_block = window.find("</dl>").map_or(window, |end| &window[..end]);
        if let Some(sha_pos) = dl_block.find("SHA-256") {
            let after_dt = &dl_block[sha_pos..];
            if let Some(dd_open) = after_dt.find("<dd") {
                let after_dd = &after_dt[dd_open..];
                if let Some(gt) = after_dd.find('>') {
                    let value_part = &after_dd[gt + 1..];
                    if let Some(dd_close) = value_part.find("</dd>") {
                        let candidate = value_part[..dd_close].trim();
                        if is_sha256_hex(candidate) {
                            return Some(candidate.to_ascii_lowercase());
                        }
                    }
                }
            }
        }
        search_from = abs_pos + archive_filename.len();
    }
    None
}

impl HttpDownloader {
    /// Fetches a bounded UTF-8 page from `url` via [`Self::get_validated`].
    fn fetch_html(&self, url: &str, cancel: &AtomicBool) -> Result<String, VfsError> {
        let response = self.get_validated(url, &[], cancel)?;
        let mut out = Vec::new();
        response
            .into_body()
            .into_reader()
            .take(MAX_RELEASE_HTML_BYTES + 1)
            .read_to_end(&mut out)?;
        if out.len() as u64 > MAX_RELEASE_HTML_BYTES {
            return Err(VfsError::DownloadTooLarge {
                received: out.len() as u64,
                limit: MAX_RELEASE_HTML_BYTES,
            });
        }
        String::from_utf8(out)
            .map_err(|_| VfsError::DownloadProtocol(format!("non-UTF-8 response from {url}")))
    }

    /// Downloads an official ET:Legacy `legacy_v<version>.pk3` by resolving the release on
    /// `base_url` (typically [`ETLEGACY_OFFICIAL_BASE_URL`]), streaming
    /// `etlegacy-mod-v<version>.zip` with SHA-256 verification, extracting the matching `.pk3`,
    /// and verifying it against `expected_checksum` before committing to `home_path/local_rel`.
    #[allow(clippy::too_many_arguments)]
    pub fn download_official_etlegacy_pk3<F>(
        &self,
        base_url: &str,
        version: &str,
        local_rel: &str,
        expected_checksum: i32,
        home_path: &Path,
        cancel: &AtomicBool,
        mut on_progress: F,
    ) -> Result<PathBuf, VfsError>
    where
        F: FnMut(&DownloadProgress),
    {
        validate_http_url(base_url)?;
        let sanitized = sanitize_local_download_path(local_rel)?;
        let rel_display = sanitized_to_forward_slash(&sanitized);
        if cancel.load(Ordering::Relaxed) {
            return Err(VfsError::DownloadCancelled);
        }

        let trimmed_base = base_url.trim().trim_end_matches('/');
        let list_url = format!("{trimmed_base}/download/release/list");
        let list_html = self.fetch_html(&list_url, cancel)?;
        let release_url =
            parse_release_list_url(&list_html, version, trimmed_base).unwrap_or_else(|| {
                let digits: String = version.chars().filter(char::is_ascii_digit).collect();
                format!("{trimmed_base}/download/release/{digits}")
            });

        let release_html = self.fetch_html(&release_url, cancel)?;
        let archive =
            parse_release_mod_archive(&release_html, version, trimmed_base).ok_or_else(|| {
                VfsError::DownloadProtocol(format!(
                    "official ET:Legacy release {version} does not list etlegacy-mod-v{version}.zip"
                ))
            })?;

        let target_path = home_path.join(&sanitized);
        if let Some(parent) = target_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let zip_tmp_path = temp_path_for(&target_path.with_extension("mod.zip"));
        let pk3_tmp_path = temp_path_for(&target_path);

        let result = (|| -> Result<PathBuf, VfsError> {
            let max_bytes = self.config().max_bytes;
            let response = self.get_validated(&archive.download_url, &[], cancel)?;
            let total_bytes = response.body().content_length();
            if let Some(len) = total_bytes
                && len > max_bytes
            {
                return Err(VfsError::DownloadTooLarge {
                    received: len,
                    limit: max_bytes,
                });
            }

            let expected_sha256 = archive.sha256.as_deref().ok_or_else(|| {
                VfsError::DownloadProtocol(format!(
                    "{} release page did not publish a SHA-256 digest",
                    archive.filename
                ))
            })?;

            // Stream the official mod archive to a temporary zip while hashing SHA-256.
            let mut reader = response.into_body().into_reader();
            let mut writer = BufWriter::new(create_exclusive_temp_file(&zip_tmp_path)?);
            let mut hasher = Sha256::new();
            let mut buf = [0u8; 32 * 1024];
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
                if bytes_received > max_bytes {
                    return Err(VfsError::DownloadTooLarge {
                        received: bytes_received,
                        limit: max_bytes,
                    });
                }
                hasher.update(&buf[..n]);
                writer.write_all(&buf[..n])?;
                on_progress(&DownloadProgress {
                    file: rel_display.clone(),
                    bytes_received,
                    total_bytes,
                });
            }
            writer.flush()?;
            drop(writer);

            let actual = hex_lower(&hasher.finalize());
            if !expected_sha256.eq_ignore_ascii_case(&actual) {
                return Err(VfsError::Sha256Mismatch {
                    path: archive.filename.clone(),
                    expected: expected_sha256.to_ascii_lowercase(),
                    actual,
                });
            }

            // Extract `legacy_v<version>.pk3` from the official mod archive.
            let want_basename = format!("legacy_v{version}.pk3");
            let zip_file = File::open(&zip_tmp_path)?;
            let mut zip =
                ZipArchive::new(BufReader::new(zip_file)).map_err(|source| VfsError::Zip {
                    path: zip_tmp_path.clone(),
                    source,
                })?;
            if zip.len() > MAX_PK3_ENTRIES {
                return Err(VfsError::CorruptArchive {
                    path: zip_tmp_path.clone(),
                    reason: format!(
                        "archive has {} entries (limit {MAX_PK3_ENTRIES})",
                        zip.len()
                    ),
                });
            }
            let entry_idx = (0..zip.len())
                .find(|&i| {
                    zip.by_index_data(i).ok().is_some_and(|e| {
                        !e.is_dir()
                            && !e.is_symlink()
                            && !e.encrypted()
                            && e.enclosed_name().is_some()
                            && e.name().ok().is_some_and(|name| {
                                name.rsplit(['/', '\\'])
                                    .next()
                                    .is_some_and(|base| base.eq_ignore_ascii_case(&want_basename))
                            })
                    })
                })
                .ok_or_else(|| {
                    VfsError::DownloadProtocol(format!(
                        "{} does not contain {want_basename}",
                        archive.filename
                    ))
                })?;

            let mut entry = zip.by_index(entry_idx).map_err(|source| VfsError::Zip {
                path: zip_tmp_path.clone(),
                source,
            })?;
            let declared = entry.size();
            let packed = entry.compressed_size();
            if declared > max_bytes {
                return Err(VfsError::DownloadTooLarge {
                    received: declared,
                    limit: max_bytes,
                });
            }
            check_ratio(declared, packed)?;

            let mut out_writer = BufWriter::new(create_exclusive_temp_file(&pk3_tmp_path)?);
            let mut extracted = 0u64;
            loop {
                if cancel.load(Ordering::Relaxed) {
                    return Err(VfsError::DownloadCancelled);
                }
                let n = entry.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                extracted = extracted.saturating_add(n as u64);
                if extracted > max_bytes {
                    return Err(VfsError::DownloadTooLarge {
                        received: extracted,
                        limit: max_bytes,
                    });
                }
                check_ratio(extracted, packed)?;
                out_writer.write_all(&buf[..n])?;
            }
            if extracted != declared {
                return Err(VfsError::IncompleteDownload {
                    received: extracted,
                    expected: declared,
                });
            }
            out_writer.flush()?;
            drop(out_writer);
            drop(entry);
            drop(zip);

            verify_and_commit(
                &pk3_tmp_path,
                &target_path,
                &rel_display,
                extracted,
                None,
                Some(expected_checksum),
                true,
            )?;
            Ok(target_path.clone())
        })();

        let _ = fs::remove_file(&zip_tmp_path);
        if result.is_err() {
            let _ = fs::remove_file(&pk3_tmp_path);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_only_clean_official_etlegacy_paks() {
        assert_eq!(
            parse_official_etlegacy_pk3("legacy/legacy_v2.84.0.pk3").as_deref(),
            Some("2.84.0")
        );
        assert_eq!(
            parse_official_etlegacy_pk3("LEGACY/Legacy_v2.86.2.PK3").as_deref(),
            Some("2.86.2")
        );
        assert_eq!(
            parse_official_etlegacy_pk3("legacy/legacy_v2.77.pk3").as_deref(),
            Some("2.77")
        );
        // Dirty/dev builds, wrong folders, and custom paks are rejected.
        assert_eq!(
            parse_official_etlegacy_pk3("legacy/legacy_v2.83.2_dirty.pk3"),
            None
        );
        assert_eq!(
            parse_official_etlegacy_pk3("etmain/legacy_v2.84.0.pk3"),
            None
        );
        assert_eq!(
            parse_official_etlegacy_pk3("legacy/UJE_rotterdam_sniper.pk3"),
            None
        );
        assert_eq!(
            parse_official_etlegacy_pk3("legacy/legacy_v2.83.pk3.bak"),
            None
        );
    }

    #[test]
    fn parses_release_list_and_mod_archive_with_sha256() {
        let list_html = r#"
            <a href="https://www.etlegacy.com/download/release/2850">
                <span class="dl-release-version luck">2.85.0</span>
            </a>
            <a href="https://www.etlegacy.com/download/release/2840">
                <span class="dl-release-version luck">2.84.0</span>
            </a>
        "#;
        assert_eq!(
            parse_release_list_url(list_html, "2.84.0", ETLEGACY_OFFICIAL_BASE_URL).as_deref(),
            Some("https://www.etlegacy.com/download/release/2840")
        );
        assert_eq!(
            parse_release_list_url(list_html, "2.99.0", ETLEGACY_OFFICIAL_BASE_URL),
            None
        );

        let release_html = r##"
            <a href="#" rel="nofollow" data-href="https://www.etlegacy.com/download/file/727"
               class="btn btn-legacy" title="etlegacy-mod-v2.84.0.zip">Download</a>
            <details class="dl-checksums">
                <dl>
                    <dt>Archive</dt>
                    <dd>etlegacy-mod-v2.84.0.zip</dd>
                    <dt>SHA-256</dt>
                    <dd class="font-monospace">5bbfc12a68774bfca7932b416ed604d15ec850b7ce4ff007f6ca2bfab5bd61e5</dd>
                </dl>
            </details>
        "##;
        let archive = parse_release_mod_archive(release_html, "2.84.0", ETLEGACY_OFFICIAL_BASE_URL)
            .expect("parsed mod archive");
        assert_eq!(
            archive.download_url,
            "https://www.etlegacy.com/download/file/727"
        );
        assert_eq!(
            archive.sha256.as_deref(),
            Some("5bbfc12a68774bfca7932b416ed604d15ec850b7ce4ff007f6ca2bfab5bd61e5")
        );
    }

    #[test]
    fn multibyte_utf8_straddling_slice_windows_does_not_panic() {
        let sha = "5bbfc12a68774bfca7932b416ed604d15ec850b7ce4ff007f6ca2bfab5bd61e5";
        // Try all 4 byte alignments so 3-byte UTF-8 characters (`€`) are guaranteed to straddle
        // both the `abs_pos - 256` and `abs_pos + 1024` byte offsets.
        for pad in 0..4 {
            let lead = "a".repeat(pad);
            let list_html = format!(
                "{}{lead}<a href=\"/download/release/2840\"><span>{}</span>2.84.0</a>",
                "€".repeat(40),
                " ".repeat(180),
            );
            assert_eq!(
                parse_release_list_url(&list_html, "2.84.0", ETLEGACY_OFFICIAL_BASE_URL).as_deref(),
                Some("https://www.etlegacy.com/download/release/2840")
            );

            let release_html = format!(
                "<a data-href=\"/download/file/727\" title=\"etlegacy-mod-v2.84.0.zip\">d</a>\
                 <dl><dt>Archive</dt><dd>etlegacy-mod-v2.84.0.zip</dd>\
                 <dt>SHA-256</dt><dd>{sha}</dd></dl>{lead}{}",
                "€".repeat(450),
            );
            let archive =
                parse_release_mod_archive(&release_html, "2.84.0", ETLEGACY_OFFICIAL_BASE_URL)
                    .expect("parsed mod archive with multibyte UTF-8 tail");
            assert_eq!(
                archive.download_url,
                "https://www.etlegacy.com/download/file/727"
            );
            assert_eq!(archive.sha256.as_deref(), Some(sha));
        }
    }
}
