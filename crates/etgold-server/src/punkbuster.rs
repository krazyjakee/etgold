//! Server-side PunkBuster (PB) engine integration, OOB routing, `G_PB_STAT_REPORT` handling,
//! and user-supplied local `pb/` library discovery (#246).
//!
//! **Licensing & Security Boundary:** Even Balance discontinued W:ET PunkBuster in 2011 and
//! PunkBuster libraries (`pbsv`, `pbcl`, `pbag`, `pbns`) are proprietary 32-bit closed-source
//! binaries. ETGold never bundles or commits PB binaries; instead, operators may place their
//! own local `pb/` installation under `fs_homepath/pb` or `fs_basepath/pb`.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use etgold_cvar::{CmdArgs, InfoString};

use etgold_net::PunkBusterPacket;

use crate::game_abi::bridge_host::{BinaryArch, inspect_file_arch};

/// Maximum retained `G_PB_STAT_REPORT` entries in memory (anti-OOM cap).
pub const MAX_PB_STAT_REPORTS: usize = 256;

/// Recorded `G_PB_STAT_REPORT(clientNum, category, values)` syscall report from `qagame`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PbStatReport {
    /// Client slot reporting the stat.
    pub client_num: i32,
    /// Stat category string (e.g. `"weapons"`, `"combat"`).
    pub category: String,
    /// Stat payload string.
    pub values: String,
}

/// Discovered user-supplied PunkBuster library file on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredPbBinary {
    /// Absolute path to the discovered library (`pbsv.so`, `pbsv.dll`, `pbcl.so`, `pbcl.dll`).
    pub path: PathBuf,
    /// Detected ELF/PE architecture (`X86_32`, `X86_64`, etc.).
    pub arch: BinaryArch,
}

/// Result of scanning `<homepath>/pb` and `<basepath>/pb` for user-supplied PunkBuster libraries.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PbLibraryDiscovery {
    /// Discovered server PB library (`pbsv.so` / `pbsv.dll`), if present.
    pub server_lib: Option<DiscoveredPbBinary>,
    /// Discovered client PB library (`pbcl.so` / `pbcl.dll`), if present.
    pub client_lib: Option<DiscoveredPbBinary>,
}

impl PbLibraryDiscovery {
    /// Scan candidate base/home paths (`<root>/pb`) for user-supplied `pbsv` / `pbcl` libraries.
    /// Never fails on missing or unreadable directories.
    #[must_use]
    pub fn scan(search_roots: &[&Path]) -> Self {
        let mut out = Self::default();
        let server_names = ["pbsv.so", "pbsv.dll", "pbsvnew.so", "pbsvnew.dll"];
        let client_names = ["pbcl.so", "pbcl.dll", "pbclnew.so", "pbclnew.dll"];

        for root in search_roots {
            let pb_dir = root.join("pb");
            if !pb_dir.is_dir() {
                continue;
            }
            if out.server_lib.is_none() {
                for name in server_names {
                    let cand = pb_dir.join(name);
                    if cand.is_file() {
                        out.server_lib = Some(DiscoveredPbBinary {
                            arch: inspect_file_arch(&cand),
                            path: cand,
                        });
                        break;
                    }
                }
            }
            if out.client_lib.is_none() {
                for name in client_names {
                    let cand = pb_dir.join(name);
                    if cand.is_file() {
                        out.client_lib = Some(DiscoveredPbBinary {
                            arch: inspect_file_arch(&cand),
                            path: cand,
                        });
                        break;
                    }
                }
            }
        }
        out
    }

    /// Returns `true` if a user-supplied server PB library was found.
    #[must_use]
    pub const fn has_server_lib(&self) -> bool {
        self.server_lib.is_some()
    }
}

/// Authorization verdict returned by [`PunkBusterServerHost::authorize_connect`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PbAuthDecision {
    /// Connection is permitted to proceed.
    Allow,
    /// Connection is rejected with a user-facing disconnect/print reason.
    Deny(String),
}

/// Server-side PunkBuster integration hook (`SV_Pb*` engine interface).
pub trait PunkBusterServerHost: Send {
    /// Whether `sv_punkbuster` is currently enabled.
    fn is_enabled(&self) -> bool;
    /// Enable or disable server PunkBuster enforcement.
    fn set_enabled(&mut self, enabled: bool);
    /// Refresh local `pb/` binary discovery from `search_roots`.
    fn refresh_discovery(&mut self, search_roots: &[&Path]);
    /// Return the latest local `pb/` discovery snapshot.
    fn discovery(&self) -> &PbLibraryDiscovery;
    /// Process an incoming `0xFFFFFFFF PB_<tag><payload>` OOB datagram, returning any outbound
    /// `(destination, raw_datagram)` replies to transmit.
    fn on_pb_packet(
        &mut self,
        from: SocketAddr,
        packet: &PunkBusterPacket,
    ) -> Vec<(SocketAddr, Vec<u8>)>;
    /// Validate a connecting client's `userinfo` (`PbPassConnectString` / `PbAuthClient`).
    fn authorize_connect(&mut self, from: SocketAddr, userinfo: &InfoString) -> PbAuthDecision;
    /// Record a `G_PB_STAT_REPORT` call from `qagame`.
    fn on_stat_report(&mut self, report: PbStatReport);
    /// Return buffered `G_PB_STAT_REPORT` records (most recent last).
    fn stat_reports(&self) -> &VecDeque<PbStatReport>;
    /// Count of PB OOB packets routed through this host.
    fn received_packet_count(&self) -> u64;
    /// Execute a `pb_sv_*` server console / RCON command.
    fn handle_console_command(&mut self, args: &CmdArgs) -> String;
}

/// Built-in default [`PunkBusterServerHost`] handling `sv_punkbuster` gating, `pb_sv_*`
/// commands, `G_PB_STAT_REPORT` buffering, and user-supplied `pbsv` binary discovery.
#[derive(Debug, Default)]
pub struct DefaultPunkBusterServerHost {
    enabled: bool,
    guid_relax: i32,
    discovery: PbLibraryDiscovery,
    stat_reports: VecDeque<PbStatReport>,
    received_packets: u64,
}

impl DefaultPunkBusterServerHost {
    /// Construct a new host with `enabled` reflecting `sv_punkbuster`.
    #[must_use]
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            guid_relax: 0,
            discovery: PbLibraryDiscovery::default(),
            stat_reports: VecDeque::new(),
            received_packets: 0,
        }
    }
}

impl PunkBusterServerHost for DefaultPunkBusterServerHost {
    fn is_enabled(&self) -> bool {
        self.enabled
    }

    fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    fn refresh_discovery(&mut self, search_roots: &[&Path]) {
        self.discovery = PbLibraryDiscovery::scan(search_roots);
    }

    fn discovery(&self) -> &PbLibraryDiscovery {
        &self.discovery
    }

    fn on_pb_packet(
        &mut self,
        from: SocketAddr,
        packet: &PunkBusterPacket,
    ) -> Vec<(SocketAddr, Vec<u8>)> {
        self.received_packets = self.received_packets.saturating_add(1);
        tracing::debug!(
            %from,
            tag = ?packet.tag_char(),
            len = packet.payload.len(),
            enabled = self.enabled,
            "received PunkBuster OOB packet"
        );
        Vec::new()
    }

    fn authorize_connect(&mut self, _from: SocketAddr, userinfo: &InfoString) -> PbAuthDecision {
        if !self.enabled {
            return PbAuthDecision::Allow;
        }
        let client_pb = userinfo
            .get("cl_punkbuster")
            .and_then(|v| v.trim().parse::<i32>().ok())
            .unwrap_or(0);
        if client_pb == 0 {
            return PbAuthDecision::Deny(
                "PunkBuster must be enabled (cl_punkbuster 1) to join this server.".to_owned(),
            );
        }
        if self.guid_relax == 0 {
            let guid = userinfo.get("cl_guid").map(str::trim).unwrap_or("");
            if guid.is_empty() || guid.eq_ignore_ascii_case("unknown") {
                return PbAuthDecision::Deny(
                    "PunkBuster requires a valid cl_guid (etkey) to join this server.".to_owned(),
                );
            }
        }
        PbAuthDecision::Allow
    }

    fn on_stat_report(&mut self, report: PbStatReport) {
        if self.stat_reports.len() >= MAX_PB_STAT_REPORTS {
            self.stat_reports.pop_front();
        }
        self.stat_reports.push_back(report);
    }

    fn stat_reports(&self) -> &VecDeque<PbStatReport> {
        &self.stat_reports
    }

    fn received_packet_count(&self) -> u64 {
        self.received_packets
    }

    fn handle_console_command(&mut self, args: &CmdArgs) -> String {
        let cmd = args.argv(0).to_ascii_lowercase();
        match cmd.as_str() {
            "pb_sv_enable" => {
                self.enabled = true;
                let lib_note = match &self.discovery.server_lib {
                    Some(lib) => format!(
                        "user-supplied {} ({})",
                        lib.path.display(),
                        lib.arch.as_str()
                    ),
                    None => "no local pb/pbsv library detected (protocol-gating mode)".to_owned(),
                };
                format!("PunkBuster Server enabled ({lib_note}).\n")
            }
            "pb_sv_disable" => {
                self.enabled = false;
                "PunkBuster Server disabled.\n".to_owned()
            }
            "pb_sv_guidrelax" => {
                if args.argc() >= 2
                    && let Ok(v) = args.argv(1).parse::<i32>()
                {
                    self.guid_relax = v.clamp(0, 7);
                }
                format!("pb_sv_guidrelax = {}\n", self.guid_relax)
            }
            "pb_sv_status" | "pb_sv_ver" => {
                let lib = match &self.discovery.server_lib {
                    Some(lib) => format!("{} [{}]", lib.path.display(), lib.arch.as_str()),
                    None => "none (install local pb/pbsv library for full PB bridge)".to_owned(),
                };
                format!(
                    "PunkBuster Server: {} | lib: {lib} | oob_packets: {} | stat_reports: {}\n",
                    if self.enabled { "ENABLED" } else { "DISABLED" },
                    self.received_packets,
                    self.stat_reports.len()
                )
            }
            _ => format!(
                "PunkBuster command '{cmd}' noted (sv_punkbuster = {}).\n",
                i32::from(self.enabled)
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pb_server_host_enforces_cl_punkbuster_and_buffers_stat_reports() {
        let addr = SocketAddr::from(([127, 0, 0, 1], 27961));
        let mut host = DefaultPunkBusterServerHost::new(false);

        let mut info = InfoString::new();
        info.set("cl_punkbuster", "0").unwrap();
        assert_eq!(host.authorize_connect(addr, &info), PbAuthDecision::Allow);

        // Enable via pb_sv_enable command.
        let out = host.handle_console_command(&CmdArgs::tokenize("pb_sv_enable"));
        assert!(out.contains("enabled"));
        assert!(host.is_enabled());
        assert!(matches!(
            host.authorize_connect(addr, &info),
            PbAuthDecision::Deny(msg) if msg.contains("cl_punkbuster 1")
        ));

        // Client enables PB without GUID -> denied until cl_guid is present or guidrelax set.
        info.set("cl_punkbuster", "1").unwrap();
        assert!(matches!(
            host.authorize_connect(addr, &info),
            PbAuthDecision::Deny(msg) if msg.contains("cl_guid")
        ));
        info.set("cl_guid", "101C78A2CF5FAAFA3B38855362F6F579")
            .unwrap();
        assert_eq!(host.authorize_connect(addr, &info), PbAuthDecision::Allow);

        // Stat report ring buffer stays capped at MAX_PB_STAT_REPORTS.
        for i in 0..(MAX_PB_STAT_REPORTS + 10) {
            host.on_stat_report(PbStatReport {
                client_num: i as i32,
                category: "combat".to_owned(),
                values: "hits=1".to_owned(),
            });
        }
        assert_eq!(host.stat_reports().len(), MAX_PB_STAT_REPORTS);
        assert_eq!(host.stat_reports().front().unwrap().client_num, 10);
    }

    #[test]
    fn pb_library_discovery_detects_elf32_pbsv_in_isolated_temp_dir() {
        let dir = std::env::temp_dir().join(format!(
            "etgold_pb_scan_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let pb_dir = dir.join("pb");
        std::fs::create_dir_all(&pb_dir).unwrap();
        let mut elf32 = vec![0u8; 20];
        elf32[0..4].copy_from_slice(b"\x7fELF");
        elf32[4] = 1;
        elf32[5] = 1;
        elf32[18..20].copy_from_slice(&3u16.to_le_bytes());
        std::fs::write(pb_dir.join("pbsv.so"), &elf32).unwrap();

        let disc = PbLibraryDiscovery::scan(&[dir.as_path()]);
        assert!(disc.has_server_lib());
        let lib = disc.server_lib.unwrap();
        assert_eq!(lib.arch, BinaryArch::X86_32);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
