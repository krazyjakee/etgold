//! [`etgold_quicdl`] policy for `etgold-ded`: connected players may fetch the paks the server
//! offers for download (`sv_quicDownload`, `sv_allowDownload`), within `sv_dlRate`.
//!
//! The frame loop publishes its state here; QuicDL worker threads only read it.

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{PoisonError, RwLock};

use etgold_quicdl::QuicDlPolicy;

use crate::pure::{MAX_DOWNLOAD_FILE_BYTES, PureManifest};

/// A connected player's QuicDL credentials: client number, address and connection challenge.
pub(crate) type QuicDlPlayer = (u16, IpAddr, i32);

/// Shared between the frame loop (writer) and QuicDL workers (readers).
#[derive(Debug, Default)]
pub(crate) struct ServerQuicDlPolicy {
    enabled: AtomicBool,
    rate_kbps: AtomicU32,
    players: RwLock<HashMap<u16, (IpAddr, i32)>>,
    manifest: RwLock<PureManifest>,
}

impl ServerQuicDlPolicy {
    /// `sv_quicDownload && sv_allowDownload`, and `sv_dlRate`.
    pub(crate) fn set_limits(&self, enabled: bool, rate_kbps: u32) {
        self.enabled.store(enabled, Ordering::Relaxed);
        self.rate_kbps.store(rate_kbps, Ordering::Relaxed);
    }

    /// Replaces the connected players.
    pub(crate) fn set_players(&self, players: &[QuicDlPlayer]) {
        let mut map = self.players.write().unwrap_or_else(PoisonError::into_inner);
        map.clear();
        map.extend(
            players
                .iter()
                .map(|&(num, ip, challenge)| (num, (ip.to_canonical(), challenge))),
        );
    }

    /// Replaces the downloadable paks (after a map load).
    pub(crate) fn set_manifest(&self, manifest: PureManifest) {
        *self
            .manifest
            .write()
            .unwrap_or_else(PoisonError::into_inner) = manifest;
    }
}

impl QuicDlPolicy for ServerQuicDlPolicy {
    fn authorize(&self, client_num: u16, challenge: i32, peer: IpAddr) -> bool {
        self.enabled.load(Ordering::Relaxed)
            && self
                .players
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&client_num)
                .is_some_and(|&(ip, ch)| ch == challenge && ip == peer.to_canonical())
    }

    fn resolve(&self, name: &str) -> Option<PathBuf> {
        if !self.enabled.load(Ordering::Relaxed) {
            return None;
        }
        let manifest = self.manifest.read().unwrap_or_else(PoisonError::into_inner);
        let pak = manifest.resolve_downloadable_pak(name)?;
        std::fs::metadata(&pak.path)
            .is_ok_and(|meta| meta.len() <= MAX_DOWNLOAD_FILE_BYTES)
            .then(|| pak.path.clone())
    }

    fn rate_kbps(&self) -> u32 {
        self.rate_kbps.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    #[test]
    fn only_connected_players_with_their_challenge_and_address_are_authorized() {
        let policy = ServerQuicDlPolicy::default();
        let home = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 7));
        policy.set_players(&[(4, home, 99)]);
        // Disabled (`sv_quicDownload 0` or `sv_allowDownload 0`).
        assert!(!policy.authorize(4, 99, home));

        policy.set_limits(true, 0);
        assert!(policy.authorize(4, 99, home));
        // IPv4-mapped IPv6 from a dual-stack socket is the same peer.
        assert!(policy.authorize(
            4,
            99,
            IpAddr::V6(Ipv4Addr::new(203, 0, 113, 7).to_ipv6_mapped())
        ));
        assert!(!policy.authorize(4, 98, home));
        assert!(!policy.authorize(5, 99, home));
        assert!(!policy.authorize(4, 99, IpAddr::V4(Ipv4Addr::new(203, 0, 113, 8))));

        policy.set_players(&[]);
        assert!(!policy.authorize(4, 99, home));
        assert_eq!(policy.resolve("etmain/anything.pk3"), None);
    }
}
