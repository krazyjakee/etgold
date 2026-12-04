//! ETGold QuicDL: `.pk3` downloads from an `etgold-ded` server to an ETGold client over QUIC
//! ([`quinn`]), sharing the game server's UDP port.
//!
//! ET's in-band download (`download` / `nextdl`) acknowledges every 1 KiB block with a reliable
//! command and keeps at most 48 blocks in flight, which caps it at a few hundred KB/s. When both
//! ends are ETGold, QuicDL uses a QUIC connection instead: congestion control fills the link,
//! TLS 1.3 encrypts it, and a dropped connection resumes from the last byte received.
//!
//! - **Port sharing:** every QuicDL datagram starts with [`QUICDL_MAGIC`] (`FF FF FF FE`). ET
//!   out-of-band packets start with `FF FF FF FF` and netchan packets with their little-endian
//!   sequence number, which would need 2.1 billion packets on one connection to match the magic,
//!   so the first four bytes tell them apart. The server reads its socket in its frame
//!   loop as usual until the first QuicDL datagram arrives; from then on a router task reads the
//!   socket, feeds QUIC immediately and queues game datagrams for the frame loop, in order.
//! - **Discovery:** the server publishes [`SYSTEMINFO_KEY`] (`"<version> <SHA-256 of its TLS
//!   certificate>"`) in `CS_SYSTEMINFO`; the client pins that certificate.
//! - **Authorization:** each request carries the client number and connection challenge of the
//!   game connection. The server answers only when they belong to a connected player at the same
//!   IP, and only serves paks it offers for download.
//! - **Integrity:** files are committed through [`etgold_vfs::Pk3DownloadSink`], so size, ZIP
//!   structure and the `sv_referencedPaks` checksum are verified exactly as for UDP / HTTP.

mod client;
mod server;
mod socket;
mod tls;
mod wire;

use std::io;

use etgold_vfs::VfsError;

pub use client::{QuicDlOffer, QuicDlSession, download_pk3};
pub use server::{QuicDlPolicy, QuicDlServer};
pub use socket::PooledDatagram;
pub use wire::{MAX_NAME_LEN, Request, ResponseStatus};

/// Prefix of every QuicDL datagram on the shared game port.
pub const QUICDL_MAGIC: [u8; 4] = [0xFF, 0xFF, 0xFF, 0xFE];
/// Protocol version advertised in [`SYSTEMINFO_KEY`] and sent in every request.
pub const QUICDL_VERSION: u8 = 1;
/// `CS_SYSTEMINFO` key: `"<version> <hex SHA-256 of the server certificate>"`.
pub const SYSTEMINFO_KEY: &str = "etgold_quicdl";
/// TLS application protocol name.
pub const ALPN: &[u8] = b"etgold-quicdl/1";

/// Whether `datagram` belongs to QuicDL rather than the game protocol.
#[must_use]
pub fn is_quicdl_datagram(datagram: &[u8]) -> bool {
    datagram.starts_with(&QUICDL_MAGIC)
}

/// [`SYSTEMINFO_KEY`] value for a server certificate fingerprint.
#[must_use]
pub fn format_offer(fingerprint: &[u8; 32]) -> String {
    format!("{QUICDL_VERSION} {}", etgold_vfs::hex_lower(fingerprint))
}

/// Parses a [`SYSTEMINFO_KEY`] value; `None` for unknown versions or malformed fingerprints.
#[must_use]
pub fn parse_offer(value: &str) -> Option<[u8; 32]> {
    let mut parts = value.split_whitespace();
    let version = parts.next()?.parse::<u8>().ok()?;
    let hex = parts.next()?;
    if version != QUICDL_VERSION || parts.next().is_some() || hex.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    let (pairs, _) = hex.as_bytes().as_chunks::<2>();
    for (byte, pair) in out.iter_mut().zip(pairs) {
        let pair = std::str::from_utf8(pair).ok()?;
        *byte = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(out)
}

/// QuicDL failure.
#[derive(Debug, thiserror::Error)]
pub enum QuicDlError {
    /// Socket, runtime or file I/O failed.
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    /// The QUIC connection could not be set up or was lost.
    #[error("connection failed: {0}")]
    Connection(String),
    /// The peer sent something that does not follow the protocol.
    #[error("protocol error: {0}")]
    Protocol(String),
    /// The server refused the request.
    #[error("server refused the download ({status:?}): {message}")]
    Refused {
        /// Response status.
        status: ResponseStatus,
        /// Server message.
        message: String,
    },
    /// Verification or storage of the downloaded pak failed.
    #[error(transparent)]
    Vfs(#[from] VfsError),
    /// Stopped by the caller.
    #[error("download cancelled")]
    Cancelled,
}

impl QuicDlError {
    /// Whether the file arrived but did not match the server's pak checksum.
    #[must_use]
    pub fn is_checksum_mismatch(&self) -> bool {
        matches!(self, Self::Vfs(VfsError::ChecksumMismatch { .. }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offer_round_trips_and_rejects_garbage() {
        let fingerprint: [u8; 32] = std::array::from_fn(|i| (i * 7) as u8);
        let offer = format_offer(&fingerprint);
        assert!(offer.starts_with("1 "));
        assert_eq!(parse_offer(&offer), Some(fingerprint));
        assert_eq!(parse_offer(""), None);
        assert_eq!(parse_offer("2 00"), None);
        assert_eq!(parse_offer(&offer.replace("1 ", "9 ")), None);
        assert_eq!(parse_offer(&format!("{offer} extra")), None);
        assert_eq!(parse_offer(&offer.replacen('0', "g", 1)), None);
    }

    #[test]
    fn magic_never_matches_et_packets() {
        assert!(is_quicdl_datagram(&[0xFF, 0xFF, 0xFF, 0xFE, 1, 2]));
        // Out-of-band packets.
        assert!(!is_quicdl_datagram(b"\xff\xff\xff\xffgetchallenge"));
        // Netchan packets start with their little-endian sequence number (bit 31 marks a
        // fragment). Matching the magic would take sequence 0x7EFFFFFF plus the fragment bit,
        // i.e. 2.1 billion packets on one connection.
        assert!(!is_quicdl_datagram(&1i32.to_le_bytes()));
        assert!(!is_quicdl_datagram(
            &(1_000_000i32 | i32::MIN).to_le_bytes()
        ));
        assert!(!is_quicdl_datagram(&[0xFF, 0xFF, 0xFF]));
    }
}
