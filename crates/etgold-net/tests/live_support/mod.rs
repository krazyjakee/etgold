//! Minimal live `etlded` helpers for the `etgold-net` integration tests (issue #186).
//!
//! Gating matches `crates/etgold-cgame/tests/live_support` (see `docs/testing-live-harness.md`):
//! - default: every live test prints a `SKIP` banner and passes.
//! - `ETGOLD_LIVE=1`: run when `etlded.x86_64` and `etmain/pak0.pk3` exist, skip otherwise.
//! - `ETGOLD_REQUIRE_LIVE=1`: run; missing prerequisites fail instead of skipping.
//! - `ETGOLD_ET_DIR` / `ETGOLD_ETLDED` / `ETGOLD_MOD` pick the install, binary and mod.
//!
//! Servers start through `scripts/etlded/run_test_server.sh` on an ephemeral loopback port
//! with a temporary `fs_homepath` that is removed on drop (`ETGOLD_KEEP_HOMEPATH=1` keeps it).
//! Retail assets are only read from the user's install, never copied into the repository.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::net::{SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use etgold_net::{NetClient, NetClientConfig, ServerStatus};

pub fn env_flag(name: &str) -> bool {
    matches!(
        std::env::var(name).as_deref().map(str::trim),
        Ok("1" | "true" | "yes" | "on")
    )
}

pub fn require_live() -> bool {
    env_flag("ETGOLD_REQUIRE_LIVE")
}

pub fn skip_banner(test: &str, why: &str) {
    eprintln!(
        "\n==================== SKIP {test} ====================\n  {why}\n  \
         (ETGOLD_LIVE=1 runs the live etlded tests, ETGOLD_REQUIRE_LIVE=1 makes them mandatory)\n\
         =====================================================\n"
    );
}

/// Located ET:Legacy install and server launch script.
#[derive(Debug, Clone)]
pub struct LiveEnv {
    pub et_dir: PathBuf,
    pub script: PathBuf,
    /// `fs_game` of the server (`ETGOLD_MOD`, default `legacy`).
    pub mod_name: String,
}

/// `Some` when the live tests should run, `None` (after a `SKIP` banner) otherwise.
pub fn live_env(test: &str) -> Option<LiveEnv> {
    let required = require_live();
    if !required && !env_flag("ETGOLD_LIVE") {
        skip_banner(test, "live etlded tests disabled");
        return None;
    }
    let et_dir = std::env::var("ETGOLD_ET_DIR").map_or_else(
        |_| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("etlegacy"),
        PathBuf::from,
    );
    let etlded =
        std::env::var("ETGOLD_ETLDED").map_or_else(|_| et_dir.join("etlded.x86_64"), PathBuf::from);
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/etlded/run_test_server.sh");
    let mut missing = Vec::new();
    if !etlded.is_file() {
        missing.push(format!("etlded binary {}", etlded.display()));
    }
    if !et_dir.join("etmain/pak0.pk3").is_file() {
        missing.push(format!("{}/etmain/pak0.pk3", et_dir.display()));
    }
    if !script.is_file() {
        missing.push(format!("server script {}", script.display()));
    }
    if !missing.is_empty() {
        let why = format!("missing: {}", missing.join(", "));
        assert!(!required, "ETGOLD_REQUIRE_LIVE=1 but {why}");
        skip_banner(test, &why);
        return None;
    }
    let mod_name = std::env::var("ETGOLD_MOD")
        .ok()
        .filter(|m| !m.trim().is_empty())
        .unwrap_or_else(|| "legacy".to_owned());
    Some(LiveEnv {
        et_dir,
        script,
        mod_name,
    })
}

/// One live server at a time per test binary.
pub fn serial() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Per-test server settings.
#[derive(Debug, Clone, Default)]
pub struct ServerOptions<'a> {
    /// `sv_pure`.
    pub sv_pure: u8,
    /// Extra `+set name value` arguments (no spaces inside values).
    pub extra_args: &'a [&'a str],
    /// Files written into the temporary homepath before the server starts (relative path,
    /// contents), e.g. a generated `legacy/*.pk3` to serve for autodownload.
    pub files: &'a [(&'a str, &'a [u8])],
}

fn free_udp_port() -> u16 {
    UdpSocket::bind("127.0.0.1:0")
        .and_then(|s| s.local_addr())
        .map(|a| a.port())
        .expect("allocate an ephemeral UDP port")
}

/// A running `etlded` on `oasis`; killed (and its homepath removed) on drop.
pub struct EtldedServer {
    child: Child,
    /// Server address on loopback.
    pub addr: SocketAddr,
    homepath: PathBuf,
    /// Combined stdout / stderr of the server.
    pub log_path: PathBuf,
}

impl EtldedServer {
    /// Start the server and wait until it answers `getstatus` on `oasis`.
    pub fn start(env: &LiveEnv, opts: &ServerOptions<'_>) -> Self {
        let port = free_udp_port();
        let tag = format!("etgold-net-live-{}-{port}", std::process::id());
        let homepath = std::env::temp_dir().join(&tag);
        std::fs::create_dir_all(&homepath).expect("create etlded homepath");
        for (rel, data) in opts.files {
            let path = homepath.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("create homepath subdirectory");
            }
            std::fs::write(&path, data).expect("write homepath file");
        }
        let log_path = std::env::temp_dir().join(format!("{tag}.log"));
        let log = File::create(&log_path).expect("create etlded log");
        let mut extra = vec![
            "+set omnibot_enable 0",
            "+set g_doWarmup 0",
            "+set sv_floodprotect 0",
            "+set g_inactivity 0",
            "+set timelimit 0",
        ];
        extra.extend_from_slice(opts.extra_args);
        let child = Command::new("bash")
            .arg(&env.script)
            .env("ETGOLD_ET_DIR", &env.et_dir)
            .env("ETGOLD_MOD", &env.mod_name)
            .env("ETGOLD_MAP", "oasis")
            .env("ETGOLD_MAP_CMD", "map")
            .env("ETGOLD_PORT", port.to_string())
            .env("ETGOLD_SV_PURE", opts.sv_pure.to_string())
            .env("ETGOLD_HOMEPATH", &homepath)
            .env("ETGOLD_EXTRA_ARGS", extra.join(" "))
            .env_remove("ETGOLD_GAMETYPE")
            .env_remove("ETGOLD_RCON_PASSWORD")
            .stdin(Stdio::null())
            .stdout(log.try_clone().expect("clone log handle"))
            .stderr(log)
            .spawn()
            .expect("spawn run_test_server.sh");
        let mut server = Self {
            child,
            addr: SocketAddr::from(([127, 0, 0, 1], port)),
            homepath,
            log_path,
        };
        eprintln!(
            "[live] etlded {} on {} (log {})",
            env.mod_name,
            server.addr,
            server.log_path.display()
        );
        server.wait_ready(Duration::from_secs(60));
        server
    }

    fn wait_ready(&mut self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Ok(Some(status)) = self.child.try_wait() {
                panic!(
                    "etlded exited during startup ({status}):\n{}",
                    self.log_tail(60)
                );
            }
            let map = query_status(self.addr, 1)
                .and_then(|s| s.info.get("mapname").map(str::to_ascii_lowercase));
            if map.as_deref() == Some("oasis") {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        panic!(
            "etlded did not answer getstatus within {timeout:?}:\n{}",
            self.log_tail(60)
        );
    }

    /// Temporary `fs_homepath` of this server.
    pub fn homepath(&self) -> &Path {
        &self.homepath
    }

    /// Last `lines` lines of the server log.
    pub fn log_tail(&self, lines: usize) -> String {
        let mut bytes = Vec::new();
        if let Ok(mut f) = File::open(&self.log_path) {
            let len = f.metadata().map_or(0, |m| m.len());
            let _ = f.seek(SeekFrom::Start(len.saturating_sub(64 * 1024)));
            let _ = f.read_to_end(&mut bytes);
        }
        let text = String::from_utf8_lossy(&bytes);
        let all: Vec<&str> = text.lines().collect();
        all[all.len().saturating_sub(lines)..].join("\n")
    }
}

impl Drop for EtldedServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if !env_flag("ETGOLD_KEEP_HOMEPATH") {
            let _ = std::fs::remove_dir_all(&self.homepath);
        }
        if std::thread::panicking() {
            eprintln!(
                "[live] etlded log tail ({}):\n{}",
                self.log_path.display(),
                self.log_tail(40)
            );
        }
    }
}

/// `getstatus` with up to `attempts` one-second tries.
pub fn query_status(addr: SocketAddr, attempts: usize) -> Option<ServerStatus> {
    let probe = NetClient::bind_ephemeral(NetClientConfig::default()).expect("probe socket");
    for _ in 0..attempts {
        if let Ok(Some(status)) = probe.query_server_status(addr, Duration::from_secs(1)) {
            return Some(status);
        }
    }
    None
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// A single-entry stored (uncompressed) zip archive, i.e. a minimal valid `.pk3`.
pub fn stored_zip(name: &str, data: &[u8]) -> Vec<u8> {
    let crc = crc32(data);
    let size = u32::try_from(data.len()).expect("small test file");
    let name_len = u16::try_from(name.len()).expect("short name");
    let mut zip = Vec::new();
    // Local file header.
    zip.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
    zip.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]); // version, flags, stored, time, date
    zip.extend_from_slice(&crc.to_le_bytes());
    zip.extend_from_slice(&size.to_le_bytes());
    zip.extend_from_slice(&size.to_le_bytes());
    zip.extend_from_slice(&name_len.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(name.as_bytes());
    zip.extend_from_slice(data);
    // Central directory.
    let central = u32::try_from(zip.len()).expect("small archive");
    zip.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
    zip.extend_from_slice(&[20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    zip.extend_from_slice(&crc.to_le_bytes());
    zip.extend_from_slice(&size.to_le_bytes());
    zip.extend_from_slice(&size.to_le_bytes());
    zip.extend_from_slice(&name_len.to_le_bytes());
    zip.extend_from_slice(&[0; 12]); // extra, comment, disk, internal and external attributes
    zip.extend_from_slice(&0u32.to_le_bytes()); // local header offset
    zip.extend_from_slice(name.as_bytes());
    let central_len = u32::try_from(zip.len()).expect("small archive") - central;
    // End of central directory.
    zip.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    zip.extend_from_slice(&[0, 0, 0, 0, 1, 0, 1, 0]);
    zip.extend_from_slice(&central_len.to_le_bytes());
    zip.extend_from_slice(&central.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip
}
