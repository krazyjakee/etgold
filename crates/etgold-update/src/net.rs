//! HTTP(S) through `ureq` (rustls + webpki roots), adapted from `w2-update`'s `net.rs`.
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Returns `true` only for plain `http://` URLs targeting a loopback host (`127.0.0.1`, `[::1]`,
/// or `localhost`), used by local mock servers in tests. All other requests enforce HTTPS-only.
#[must_use]
pub fn is_loopback_http(url: &str) -> bool {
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

fn agent(user_agent: &str, redirects: u32, https_only: bool) -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .user_agent(user_agent)
        .https_only(https_only)
        .http_status_as_error(false)
        .max_redirects(redirects)
        // Release files are hashed byte for byte: never let a transfer encoding rewrite them.
        .accept_encoding("identity")
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        // A stalled transfer fails instead of hanging the dialog forever.
        .timeout_per_read(Some(Duration::from_secs(60)))
        .build();
    ureq::Agent::new_with_config(config)
}

fn failed(url: &str, error: impl std::fmt::Display) -> String {
    let host = url.split('/').nth(2).unwrap_or(url);
    format!("Could not reach {host}: {error}")
}

/// Where `url` redirects to, or `None` when it answers `200` / `404` without a redirect.
pub(crate) fn redirect(url: &str, user_agent: &str) -> Result<Option<String>, String> {
    let https_only = !is_loopback_http(url);
    let response = agent(user_agent, 0, https_only)
        .get(url)
        .call()
        .map_err(|error| failed(url, error))?;
    let status = response.status().as_u16();
    if !(300..400).contains(&status) {
        // A private repository (or one with no release yet) answers 404 to everyone.
        return match status {
            200 | 404 => Ok(None),
            _ => Err(failed(url, format!("HTTP {status}"))),
        };
    }
    response
        .headers()
        .get("location")
        .and_then(|value| value.to_str().ok())
        .map(|value| Some(value.to_owned()))
        .ok_or_else(|| failed(url, "a redirect without a location"))
}

/// The body of `url`, following redirects, refusing more than `limit` bytes. `progress` hears
/// the bytes so far and the announced total; `cancel` stops the transfer.
pub(crate) fn get(
    url: &str,
    user_agent: &str,
    limit: u64,
    progress: &mut dyn FnMut(u64, Option<u64>),
    cancel: &AtomicBool,
) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    get_to_writer(url, user_agent, limit, &mut bytes, progress, cancel)?;
    Ok(bytes)
}

/// Streams the body of `url` into `writer` while computing its lowercase hex SHA-256,
/// following redirects and refusing more than `limit` bytes. `progress` hears the bytes so far
/// and the announced total; `cancel` stops the transfer.
pub(crate) fn get_to_writer<W: Write>(
    url: &str,
    user_agent: &str,
    limit: u64,
    writer: &mut W,
    progress: &mut dyn FnMut(u64, Option<u64>),
    cancel: &AtomicBool,
) -> Result<(u64, String), String> {
    if cancel.load(Ordering::Relaxed) {
        return Err(crate::CANCELLED.to_owned());
    }
    let too_large = || {
        let name = url.rsplit('/').next().unwrap_or(url);
        format!("{name} is larger than the {limit}-byte limit; nothing was installed.")
    };
    let https_only = !is_loopback_http(url);
    let mut response = agent(user_agent, 10, https_only)
        .get(url)
        .call()
        .map_err(|error| failed(url, error))?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(failed(url, format!("HTTP {status}")));
    }
    let total = response.body().content_length();
    if total.is_some_and(|total| total > limit) {
        return Err(too_large());
    }
    let mut reader = response
        .body_mut()
        .with_config()
        .limit(limit.saturating_add(1))
        .reader();
    let mut hasher = Sha256::new();
    let mut chunk = vec![0u8; 64 * 1024];
    let mut received = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(crate::CANCELLED.to_owned());
        }
        let read = reader
            .read(&mut chunk)
            .map_err(|error| failed(url, error))?;
        if read == 0 {
            break;
        }
        received = received.saturating_add(read as u64);
        if received > limit {
            return Err(too_large());
        }
        let slice = &chunk[..read];
        writer
            .write_all(slice)
            .map_err(|error| format!("Could not write downloaded update: {error}"))?;
        hasher.update(slice);
        progress(received, total);
    }
    writer
        .flush()
        .map_err(|error| format!("Could not flush downloaded update: {error}"))?;
    if total.is_some_and(|total| total != received) {
        return Err(failed(url, "the download ended early"));
    }
    let digest = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok((received, digest))
}
