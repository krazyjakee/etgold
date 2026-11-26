//! Shared live `etlded` harness for issue #111: server lifecycle, a headless client session that
//! drives the production `CGameRuntime` against real stock BSP clipmaps, scripted `UserCmd`
//! trajectories, prediction / clock oracles, and a UDP impairment proxy built on
//! `etgold_net::netsim`.
//!
//! Gating (used by `crates/etgold-cgame/tests/live_etlded.rs`):
//! - default: every live test prints a loud `SKIP` banner and returns.
//! - `ETGOLD_LIVE=1`: run when `etlded.x86_64` + `etmain/pak0.pk3` are present, skip otherwise.
//! - `ETGOLD_REQUIRE_LIVE=1`: run, and fail fast if anything required is missing.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::net::{SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use etgold_bsp::BspMap;
use etgold_cgame::events::et_events_base;
use etgold_cgame::interp::adjust_position_for_mover_num;
use etgold_cgame::{
    CGameFrameInput, CGameModule, CGameOutput, CGameRuntime, ClientEngineApi, EF_TELEPORT_BIT,
    EntityEvent, GameProfile, RecordingEngineApi, SOLID_BMODEL, event_profile, normalize_snapshot,
};
use etgold_net::netsim::SimVerdict;
use etgold_net::{
    ClientEvent, ConnectionState, DEFAULT_MAX_PACKETS, MAX_PS_EVENTS, NetClient, NetClientConfig,
    PacketSimulator, PlayerState, Snapshot, UserCmd, UserCmdPacing, buttons, create_new_usercmd,
    send_packet_if_ready, short2angle,
};
use etgold_physics::{
    CONTENTS_WATER, ClipMap, ENTITYNUM_NONE, ENTITYNUM_WORLD, MASK_PLAYERSOLID, PERS_TEAM, PmFlags,
    STAND_MAXS, STAND_MINS, STAT_HEALTH, SURF_LADDER,
};
use etgold_vfs::{Vfs, VfsConfig};
use glam::Vec3;

/// `CS_MODINFO`.
const CS_MODINFO: u16 = 40;
/// `ET_PLAYER`.
const ET_PLAYER: i32 = 1;
/// etlded antiwarp (`DoClientThinks`, `LAG_MAX_DELTA 25`, `LAG_DECAY 1.02`) splits a usercmd
/// into server-chosen sub-steps once `speed * timeDelta / 1.02 >= 25`, i.e. for a full-speed
/// command spaced >= 26 ms after the previous one. The real client predicts the unsplit move.
const ANTIWARP_SPLIT_GAP_MS: i32 = 26;
/// Differential prediction threshold from #111 (Quake units).
pub const MAX_PREDICTION_ERROR: f32 = 0.01;
/// Required fraction of frames with `cg_time` inside the received snapshot window (#50).
pub const MIN_CLOCK_WITHIN_FRACTION: f64 = 0.99;
/// Client frame pacing (~125 fps, `com_maxfps 125`).
const FRAME: Duration = Duration::from_millis(8);
/// Frames after a teleport / respawn / map change that are excluded from parity checks.
const SETTLE_MS: i32 = 600;

fn env_flag(name: &str) -> bool {
    matches!(
        std::env::var(name).as_deref().map(str::trim),
        Ok("1" | "true" | "yes" | "on")
    )
}

/// `ETGOLD_REQUIRE_LIVE=1`: live tests must run; missing prerequisites fail instead of skip.
pub fn require_live() -> bool {
    env_flag("ETGOLD_REQUIRE_LIVE")
}

/// Located prerequisites for the live harness.
#[derive(Debug, Clone)]
pub struct LiveEnv {
    /// ET:Legacy install (`ETGOLD_ET_DIR`, default `~/etlegacy`).
    pub et_dir: PathBuf,
    /// `scripts/etlded/run_test_server.sh`.
    pub script: PathBuf,
}

fn skip_banner(test: &str, why: &str) {
    eprintln!(
        "\n==================== SKIP {test} ====================\n  {why}\n  \
         (ETGOLD_LIVE=1 runs the live etlded harness, ETGOLD_REQUIRE_LIVE=1 makes it mandatory)\n\
         =====================================================\n"
    );
}

/// Resolve the live environment or skip (`None`) with a loud banner. Panics when
/// `ETGOLD_REQUIRE_LIVE=1` and something is missing.
pub fn live_env(test: &str) -> Option<LiveEnv> {
    let required = require_live();
    if !required && !env_flag("ETGOLD_LIVE") {
        skip_banner(test, "live etlded harness disabled");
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
    Some(LiveEnv { et_dir, script })
}

/// Which dedicated server runs a matrix cell.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Backend {
    /// ET:Legacy `etlded.x86_64` through `scripts/etlded/run_test_server.sh`.
    #[default]
    Etlded,
    /// Vanilla W:ET 2.60b `etded.exe` (stock `etmain` `qagame_mp_x86.dll`) under wine.
    VanillaWine(VanillaEnv),
}

/// Opt-in vanilla 2.60b server: `ETGOLD_VANILLA_ETDED_DIR` (a W:ET install holding `etded.exe`
/// and `etmain/{pak0.pk3,qagame_mp_x86.dll}`) plus `ETGOLD_WINE` (default `wine` on `PATH`).
///
/// The install is never written to: every run gets a temporary root with a copy of
/// `etded.exe` and `qagame_mp_x86.dll` and symlinks to the `etmain` pk3s (Windows `etded`
/// writes `etconsole.log`, `etconfig.cfg` and `etkey` next to the executable), and wine uses its
/// own prefix under the temp dir (`ETGOLD_WINEPREFIX` overrides), never `~/.wine`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VanillaEnv {
    /// W:ET 2.60b install directory.
    pub install: PathBuf,
    /// wine loader.
    pub wine: PathBuf,
}

fn find_on_path(exe: &Path) -> Option<PathBuf> {
    if exe.components().count() > 1 {
        return exe.is_file().then(|| exe.to_path_buf());
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|dir| dir.join(exe))
            .find(|p| p.is_file())
    })
}

/// The vanilla wine backend, `Err(reason)` when it is not configured or incomplete.
pub fn vanilla_env() -> Result<VanillaEnv, String> {
    let Some(install) = std::env::var_os("ETGOLD_VANILLA_ETDED_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
    else {
        return Err(
            "ETGOLD_VANILLA_ETDED_DIR is not set (vanilla 2.60b etded under wine is \
                    opt-in)"
                .to_owned(),
        );
    };
    let wine_name = std::env::var_os("ETGOLD_WINE").map_or_else(|| "wine".into(), PathBuf::from);
    let mut missing = Vec::new();
    for rel in ["etded.exe", "etmain/pak0.pk3", "etmain/qagame_mp_x86.dll"] {
        if !install.join(rel).is_file() {
            missing.push(install.join(rel).display().to_string());
        }
    }
    let wine = find_on_path(&wine_name);
    if wine.is_none() {
        missing.push(format!("wine ({})", wine_name.display()));
    }
    match wine {
        Some(wine) if missing.is_empty() => Ok(VanillaEnv { install, wine }),
        _ => Err(format!(
            "vanilla etded backend incomplete: {}",
            missing.join(", ")
        )),
    }
}

/// The server backend for `mod_name`, or `None` (skip with a banner).
///
/// `legacy` runs on `etlded.x86_64`. `etmain` runs on `etlded.x86_64` when a 64-bit
/// `etmain/qagame.mp.x86_64.so` exists, else on the vanilla 2.60b `etded.exe` under wine
/// ([`vanilla_env`]); stock 2.60b `etmain` only ships i386 / Windows game modules. Without either
/// the cell skips, unless `ETGOLD_REQUIRE_ETMAIN=1`.
pub fn server_backend(env: &LiveEnv, test: &str, mod_name: &str) -> Option<Backend> {
    let loose = env
        .et_dir
        .join(mod_name)
        .join("qagame.mp.x86_64.so")
        .is_file();
    let packed = Vfs::mount(VfsConfig::new(&env.et_dir, &env.et_dir, mod_name))
        .is_ok_and(|vfs| vfs.exists("qagame.mp.x86_64.so"));
    if loose || packed {
        return Some(Backend::Etlded);
    }
    let vanilla = if mod_name == "etmain" {
        match vanilla_env() {
            Ok(v) => return Some(Backend::VanillaWine(v)),
            Err(why) => format!("; {why}"),
        }
    } else {
        String::new()
    };
    let why = format!(
        "mod '{mod_name}' has no qagame.mp.x86_64.so under {} (etlded.x86_64 cannot load it){vanilla}",
        env.et_dir.display()
    );
    assert!(
        !env_flag("ETGOLD_REQUIRE_ETMAIN"),
        "ETGOLD_REQUIRE_ETMAIN=1 but {why}"
    );
    skip_banner(test, &why);
    None
}

/// Live tests share one machine; run them one at a time so CPU contention does not perturb the
/// clock-sync and prediction oracles.
pub fn serial() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One cell of the server matrix.
#[derive(Debug, Clone)]
pub struct ServerSpec {
    /// `fs_game` (`legacy` or `etmain`).
    pub mod_name: &'static str,
    /// Initial stock map.
    pub map: &'static str,
    /// Start with `devmap` (cheats: `setviewpos` for the water / ladder trajectories).
    pub devmap: bool,
    /// `sv_pure`.
    pub sv_pure: u8,
    /// `sv_fps`.
    pub sv_fps: u32,
    /// `pmove_fixed`.
    pub pmove_fixed: bool,
    /// `g_gametype` (`None` = mod default).
    pub gametype: Option<u8>,
    /// `sv_allowDownload` (off by default so a missing pk3 fails fast instead of downloading).
    pub allow_download: bool,
    /// Server binary ([`server_backend`]).
    pub backend: Backend,
    /// Synthetic map paks generated into the server's temporary homepath (`<mod>/`), for pure
    /// servers with many paks. The client mounts the same homepath.
    pub synthetic_paks: usize,
}

impl ServerSpec {
    /// Defaults: devmap, `sv_pure 1`, `sv_fps 20`, `pmove_fixed 0`, objective gametype (2),
    /// `sv_allowDownload 0`.
    pub fn new(mod_name: &'static str, map: &'static str) -> Self {
        Self {
            mod_name,
            map,
            devmap: true,
            sv_pure: 1,
            sv_fps: 20,
            pmove_fixed: false,
            gametype: Some(2),
            allow_download: false,
            backend: Backend::Etlded,
            synthetic_paks: 0,
        }
    }

    /// `ETGOLD_EXTRA_ARGS` of `run_test_server.sh` for this cell (without the
    /// `ETGOLD_LIVE_SERVER_ARGS` diagnostics hook).
    pub fn extra_server_args(&self) -> String {
        let download = format!("+set sv_allowDownload {}", u8::from(self.allow_download));
        [
            "+set omnibot_enable 0",
            "+set g_doWarmup 0",
            "+set sv_floodprotect 0",
            "+set g_redlimbotime 2000",
            "+set g_bluelimbotime 2000",
            "+set g_inactivity 0",
            "+set g_spectatorInactivity 0",
            "+set g_teamForceBalance 0",
            "+set timelimit 0",
            download.as_str(),
        ]
        .join(" ")
    }

    /// Short label for diagnostics.
    pub fn label(&self) -> String {
        format!(
            "{}{} {} sv_pure={} sv_fps={} pmove_fixed={} g_gametype={}{}{}",
            if matches!(self.backend, Backend::VanillaWine(_)) {
                "2.60b-etded "
            } else {
                ""
            },
            self.mod_name,
            self.map,
            self.sv_pure,
            self.sv_fps,
            u8::from(self.pmove_fixed),
            self.gametype
                .map_or_else(|| "default".to_owned(), |g| g.to_string()),
            if self.allow_download {
                " sv_allowDownload=1"
            } else {
                ""
            },
            if self.synthetic_paks > 0 {
                format!(" synthetic_paks={}", self.synthetic_paks)
            } else {
                String::new()
            }
        )
    }
}

fn free_udp_port() -> u16 {
    UdpSocket::bind("127.0.0.1:0")
        .and_then(|s| s.local_addr())
        .map(|a| a.port())
        .expect("allocate an ephemeral UDP port")
}

/// A running `etlded` started through `scripts/etlded/run_test_server.sh`; killed on drop.
pub struct EtldedServer {
    child: Child,
    /// Server address on loopback.
    pub addr: SocketAddr,
    /// `rconpassword`.
    pub rcon: String,
    /// The matrix cell.
    pub spec: ServerSpec,
    homepath: PathBuf,
    /// Combined stdout / stderr of the server.
    pub log_path: PathBuf,
}

impl EtldedServer {
    /// Start the server on an ephemeral port and wait until it answers `getstatus` on the
    /// requested map.
    pub fn start(env: &LiveEnv, spec: &ServerSpec) -> Self {
        if let Backend::VanillaWine(vanilla) = &spec.backend {
            return Self::start_vanilla(vanilla, spec);
        }
        let port = free_udp_port();
        let tag = format!("etgold-live-{}-{port}", std::process::id());
        let homepath = std::env::temp_dir().join(&tag);
        std::fs::create_dir_all(&homepath).expect("create etlded homepath");
        write_synthetic_paks(&homepath.join(spec.mod_name), spec.synthetic_paks);
        let log_path = std::env::temp_dir().join(format!("{tag}.log"));
        let log = File::create(&log_path).expect("create etlded log");
        let rcon = format!("etgold{port}");
        let extra = spec.extra_server_args();
        // Diagnostics hook, e.g. `ETGOLD_LIVE_SERVER_ARGS="+set g_debugMove 2"` makes etlded
        // print `bg_pmove` per-slice traces (stepping, kickoff, land, plane nudges) to its log.
        let extra = match std::env::var("ETGOLD_LIVE_SERVER_ARGS") {
            Ok(more) if !more.trim().is_empty() => format!("{extra} {}", more.trim()),
            _ => extra,
        };
        let mut cmd = Command::new("bash");
        cmd.arg(&env.script)
            .env("ETGOLD_ET_DIR", &env.et_dir)
            .env("ETGOLD_MOD", spec.mod_name)
            .env("ETGOLD_MAP", spec.map)
            .env("ETGOLD_MAP_CMD", if spec.devmap { "devmap" } else { "map" })
            .env("ETGOLD_PORT", port.to_string())
            .env("ETGOLD_SV_PURE", spec.sv_pure.to_string())
            .env("ETGOLD_SV_FPS", spec.sv_fps.to_string())
            .env("ETGOLD_PMOVE_FIXED", u8::from(spec.pmove_fixed).to_string())
            .env("ETGOLD_RCON_PASSWORD", &rcon)
            .env("ETGOLD_HOMEPATH", &homepath)
            .env("ETGOLD_EXTRA_ARGS", extra)
            .stdin(Stdio::null())
            .stdout(log.try_clone().expect("clone log handle"))
            .stderr(log);
        if let Some(gt) = spec.gametype {
            cmd.env("ETGOLD_GAMETYPE", gt.to_string());
        } else {
            cmd.env_remove("ETGOLD_GAMETYPE");
        }
        let child = cmd.spawn().expect("spawn run_test_server.sh");
        let mut server = Self {
            child,
            addr: SocketAddr::from(([127, 0, 0, 1], port)),
            rcon,
            spec: spec.clone(),
            homepath,
            log_path,
        };
        eprintln!(
            "[live] etlded {} on {} (log {})",
            spec.label(),
            server.addr,
            server.log_path.display()
        );
        server.wait_ready(Duration::from_secs(60));
        server
    }

    /// Vanilla 2.60b `etded.exe` under wine from a temporary root (see [`VanillaEnv`]).
    fn start_vanilla(vanilla: &VanillaEnv, spec: &ServerSpec) -> Self {
        assert_eq!(
            spec.mod_name, "etmain",
            "the vanilla backend only runs stock etmain"
        );
        let port = free_udp_port();
        let tag = format!("etgold-vanilla-{}-{port}", std::process::id());
        let root = std::env::temp_dir().join(&tag);
        let etmain = root.join("etmain");
        std::fs::create_dir_all(&etmain).expect("create vanilla etded root");
        std::fs::copy(vanilla.install.join("etded.exe"), root.join("etded.exe"))
            .expect("copy etded.exe");
        // Copied, not linked: the engine may (re)write the game module next to the exe.
        std::fs::copy(
            vanilla.install.join("etmain/qagame_mp_x86.dll"),
            etmain.join("qagame_mp_x86.dll"),
        )
        .expect("copy qagame_mp_x86.dll");
        let src = vanilla.install.join("etmain");
        for entry in std::fs::read_dir(&src)
            .expect("read install etmain")
            .flatten()
        {
            let path = entry.path();
            if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("pk3"))
            {
                std::os::unix::fs::symlink(&path, etmain.join(entry.file_name()))
                    .expect("link etmain pk3");
            }
        }
        write_synthetic_paks(&etmain, spec.synthetic_paks);
        let prefix = std::env::var_os("ETGOLD_WINEPREFIX").map_or_else(
            || {
                std::env::temp_dir().join(format!(
                    "etgold-wineprefix-{}",
                    std::env::var("USER").unwrap_or_else(|_| "user".to_owned())
                ))
            },
            PathBuf::from,
        );
        std::fs::create_dir_all(&prefix).expect("create WINEPREFIX");
        let win_root = format!("Z:{}", root.display()).replace('/', "\\");
        let rcon = format!("etgold{port}");
        let mut args: Vec<String> = [
            "+set dedicated 1",
            "+set net_ip 127.0.0.1",
            &format!("+set net_port {port}"),
            &format!("+set fs_basepath {win_root}"),
            &format!("+set fs_homepath {win_root}"),
            &format!("+set sv_pure {}", spec.sv_pure),
            &format!("+set sv_fps {}", spec.sv_fps),
            "+set sv_maxclients 16",
            &format!("+set pmove_fixed {}", u8::from(spec.pmove_fixed)),
            "+set pmove_msec 8",
            "+set g_warmup 0",
            "+set sv_lanForceRate 1",
            "+set com_hunkMegs 128",
            "+set logfile 2",
            &format!("+set rconpassword {rcon}"),
            &spec.extra_server_args(),
        ]
        .join(" ")
        .split_whitespace()
        .map(str::to_owned)
        .collect();
        if let Some(gt) = spec.gametype {
            args.extend(["+set".into(), "g_gametype".into(), gt.to_string()]);
        }
        if let Ok(more) = std::env::var("ETGOLD_LIVE_SERVER_ARGS") {
            args.extend(more.split_whitespace().map(str::to_owned));
        }
        args.push(format!("+{}", if spec.devmap { "devmap" } else { "map" }));
        args.push(spec.map.to_owned());
        let wine_log = File::create(root.join("wine.log")).expect("create wine log");
        let child = Command::new(&vanilla.wine)
            .arg("etded.exe")
            .args(&args)
            .current_dir(&root)
            .env("WINEPREFIX", &prefix)
            .env("WINEDEBUG", "-all")
            // No Mono / Gecko install prompts, no desktop menu entries in the user's home.
            .env("WINEDLLOVERRIDES", "mscoree,mshtml,winemenubuilder.exe=d")
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .stdin(Stdio::null())
            .stdout(wine_log.try_clone().expect("clone wine log"))
            .stderr(wine_log)
            .spawn()
            .expect("spawn wine etded.exe");
        let mut server = Self {
            child,
            addr: SocketAddr::from(([127, 0, 0, 1], port)),
            rcon,
            spec: spec.clone(),
            log_path: etmain.join("etconsole.log"),
            homepath: root,
        };
        eprintln!(
            "[live] vanilla etded.exe (wine {}) {} on {} (log {}, WINEPREFIX {})",
            vanilla.wine.display(),
            spec.label(),
            server.addr,
            server.log_path.display(),
            prefix.display()
        );
        // A fresh WINEPREFIX is initialised on first use (`wineboot`), which takes a while.
        server.wait_ready(Duration::from_secs(180));
        server
    }

    fn wait_ready(&mut self, timeout: Duration) {
        let probe = NetClient::bind_ephemeral(NetClientConfig::default()).expect("probe socket");
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Ok(Some(status)) = self.child.try_wait() {
                panic!(
                    "etlded exited during startup ({status}):\n{}",
                    self.log_tail(60)
                );
            }
            if let Ok(Some(status)) =
                probe.query_server_status(self.addr, Duration::from_millis(300))
                && status
                    .info
                    .get("mapname")
                    .is_some_and(|m| m.eq_ignore_ascii_case(self.spec.map))
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        panic!(
            "etlded did not answer getstatus within {timeout:?}:\n{}",
            self.log_tail(60)
        );
    }

    /// The server's temporary homepath (`fs_homepath`; the vanilla root).
    pub fn homepath(&self) -> &Path {
        &self.homepath
    }

    /// `true` while the server process is running.
    pub fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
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

    /// Player names currently listed by `getstatus`.
    pub fn player_names(&self) -> Vec<String> {
        let probe = NetClient::bind_ephemeral(NetClientConfig::default()).expect("probe socket");
        probe
            .query_server_status(self.addr, Duration::from_millis(500))
            .ok()
            .flatten()
            .map(|s| s.players.into_iter().map(|p| p.name).collect())
            .unwrap_or_default()
    }
}

impl Drop for EtldedServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // Before the homepath goes: the vanilla server logs into it.
        if std::thread::panicking() {
            eprintln!(
                "[live] server log tail ({}):\n{}",
                self.log_path.display(),
                self.log_tail(40)
            );
        }
        if !env_flag("ETGOLD_KEEP_HOMEPATH") {
            let _ = std::fs::remove_dir_all(&self.homepath);
        }
    }
}

/// Name of the `i`th synthetic map pak written by [`write_synthetic_paks`].
///
/// Kept short on purpose: `etlded` 2.83 refuses to start a pure server whose `sv_pakNames`
/// gets too long ("Server is referencing too many packages"), which with real-world map pak
/// names (`zz_etgold_synth_000`-sized) already happens at about 70 extra paks; four-character
/// names allow 150.
pub fn synthetic_pak_name(i: usize) -> String {
    format!("m{i:03}")
}

/// Write `count` small generated map paks (`maps/<name>.bsp` placeholder, no retail data) into
/// `dir` (a temporary homepath mod directory; never the repository or the ET install).
fn write_synthetic_paks(dir: &Path, count: usize) {
    if count == 0 {
        return;
    }
    std::fs::create_dir_all(dir).expect("create synthetic pak dir");
    for i in 0..count {
        let name = synthetic_pak_name(i);
        let body = format!("ETGold synthetic map pak {i} for the pure-server live test\n");
        let zip = stored_zip(&format!("maps/{name}.bsp"), body.as_bytes());
        std::fs::write(dir.join(format!("{name}.pk3")), zip).expect("write synthetic pk3");
    }
}

/// CRC-32 (IEEE) for [`stored_zip`].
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

/// A one-file uncompressed zip (`.pk3`) archive.
fn stored_zip(name: &str, data: &[u8]) -> Vec<u8> {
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

/// Scripted per-frame input (angles are relative to the spawn `delta_angles`).
#[derive(Debug, Clone, Copy, Default)]
pub struct Input {
    pub forward: i8,
    pub right: i8,
    pub up: i8,
    pub buttons: u8,
    pub wbuttons: u8,
    pub pitch: f32,
    pub yaw: f32,
    /// Weapon override (`None` = keep the current weapon).
    pub weapon: Option<u8>,
}

/// Weapons of the joined class.
#[derive(Debug, Clone, Copy)]
pub struct Loadout {
    /// `team` argument (`r` / `b`).
    pub team: &'static str,
    /// `PC_*` class number.
    pub class: u8,
    /// Requested primary `weapon_t`.
    pub primary: u8,
    /// Requested secondary `weapon_t`.
    pub secondary: u8,
}

/// Allied Covert Ops with a Sten (overheats after 1.2 s) and a Colt.
pub const COVERT_STEN: Loadout = Loadout {
    team: "b",
    class: 4,
    primary: 10,
    secondary: 7,
};

/// Positioning step run before a scenario script.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setup {
    None,
    /// Turn to face the nearest wall (prone legs-against-wall).
    FaceNearestWall,
    /// `setviewpos` into a water volume found in the BSP (needs devmap).
    Water,
    /// `setviewpos` in front of a `SURF_LADDER` face found in the BSP (needs devmap).
    Ladder,
    /// `setviewpos` onto the top of a brush mover (goldrush tank, a lift or a door) found in
    /// the BSP entities and the snapshot (needs devmap).
    Mover,
}

/// A scripted `UserCmd` trajectory.
#[derive(Clone, Copy)]
pub struct Scenario {
    pub name: &'static str,
    pub setup: Setup,
    pub duration_ms: i32,
    pub script: fn(i32, &Loadout) -> Input,
}

fn pulse(t: i32, period: i32, width: i32) -> bool {
    t.rem_euclid(period) < width
}

/// Trajectories that need no positioning (used by every matrix cell).
pub fn quick_scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            name: "idle",
            setup: Setup::None,
            duration_ms: 800,
            script: |_, _| Input::default(),
        },
        Scenario {
            name: "run_sprint_turn",
            setup: Setup::None,
            duration_ms: 1800,
            script: |t, _| Input {
                forward: 127,
                buttons: buttons::BUTTON_SPRINT,
                yaw: t as f32 * 0.06,
                ..Input::default()
            },
        },
        Scenario {
            name: "strafe_jump",
            setup: Setup::None,
            duration_ms: 3000,
            script: |t, _| {
                let side: i8 = if (t / 700) % 2 == 0 { 127 } else { -127 };
                Input {
                    forward: 127,
                    right: side,
                    up: if pulse(t, 700, 120) { 127 } else { 0 },
                    yaw: (t as f32 * 0.004).sin() * 40.0,
                    ..Input::default()
                }
            },
        },
        Scenario {
            name: "crouch_walk_back",
            setup: Setup::None,
            duration_ms: 1500,
            script: |t, _| Input {
                forward: if t < 750 { 127 } else { -127 },
                right: 64,
                up: -127,
                ..Input::default()
            },
        },
        Scenario {
            name: "weapon_fire_reload_switch",
            setup: Setup::None,
            duration_ms: 6000,
            script: |t, l| match t {
                0..1000 => Input {
                    buttons: buttons::BUTTON_ATTACK,
                    pitch: 10.0,
                    ..Input::default()
                },
                1000..1150 => Input {
                    wbuttons: buttons::WBUTTON_RELOAD,
                    ..Input::default()
                },
                1150..4300 => Input::default(),
                4300..5200 => Input {
                    weapon: Some(l.secondary),
                    buttons: if pulse(t, 300, 40) {
                        buttons::BUTTON_ATTACK
                    } else {
                        0
                    },
                    ..Input::default()
                },
                _ => Input {
                    weapon: Some(l.primary),
                    ..Input::default()
                },
            },
        },
    ]
}

/// Every trajectory, including BSP-discovered water / ladder / wall positions (needs devmap).
pub fn full_scenarios() -> Vec<Scenario> {
    let mut all = quick_scenarios();
    all.extend([
        Scenario {
            name: "jump_land_lean",
            setup: Setup::None,
            duration_ms: 2400,
            script: |t, _| Input {
                up: if pulse(t, 900, 100) { 127 } else { 0 },
                wbuttons: match t {
                    0..800 => buttons::WBUTTON_LEANLEFT,
                    800..1600 => buttons::WBUTTON_LEANRIGHT,
                    _ => 0,
                },
                ..Input::default()
            },
        },
        Scenario {
            name: "overheat",
            setup: Setup::None,
            duration_ms: 4500,
            script: |t, l| Input {
                weapon: Some(l.primary),
                buttons: if t < 2500 { buttons::BUTTON_ATTACK } else { 0 },
                pitch: 5.0,
                ..Input::default()
            },
        },
        Scenario {
            name: "prone_legs_against_wall",
            setup: Setup::FaceNearestWall,
            duration_ms: 5200,
            script: |t, _| Input {
                // `+prone` is a toggle on the press edge.
                wbuttons: if (100..200).contains(&t) || (4600..4700).contains(&t) {
                    buttons::WBUTTON_PRONE
                } else {
                    0
                },
                forward: if (1200..4400).contains(&t) { 127 } else { 0 },
                right: if (2800..3600).contains(&t) { 127 } else { 0 },
                ..Input::default()
            },
        },
        Scenario {
            name: "water_swim",
            setup: Setup::Water,
            duration_ms: 3000,
            script: |t, _| Input {
                forward: 127,
                up: if t < 1500 { -127 } else { 127 },
                yaw: t as f32 * 0.05,
                ..Input::default()
            },
        },
        Scenario {
            name: "ladder_climb",
            setup: Setup::Ladder,
            duration_ms: 3000,
            script: |t, _| Input {
                forward: if t < 2000 { 127 } else { -127 },
                pitch: if t < 2000 { -30.0 } else { 30.0 },
                ..Input::default()
            },
        },
    ]);
    all
}

/// Standing on a brush mover: `CG_AdjustPositionForMover` against `G_RunMover`. On goldrush
/// this is the tank, parked on its spline (`followspline` at spawn) until an Engineer repairs
/// it, so it does not move during the scenario.
pub fn mover_scenarios() -> Vec<Scenario> {
    vec![Scenario {
        name: "ride_mover",
        setup: Setup::Mover,
        duration_ms: 8000,
        script: |t, _| Input {
            // Stand, then shuffle a little (still on top) and stand again.
            forward: if (3000..3400).contains(&t) {
                40
            } else if (4400..4800).contains(&t) {
                -40
            } else {
                0
            },
            ..Input::default()
        },
    }]
}

/// Stored prediction for one command time.
#[derive(Debug, Clone)]
struct PredSample {
    origin: Vec3,
    velocity: Vec3,
    pm_flags: i32,
    weaponstate: i32,
    weapon: i32,
    ammoclip: Vec<i16>,
    event_sequence: i32,
    ground: i32,
    /// `cg.time` at which this prediction (and its ground-mover adjustment) was evaluated.
    cg_time: i32,
    /// The replay that produced this prediction clipped against a non-ground moving obstacle or
    /// another player.
    touched_moving: bool,
    /// Largest usercmd spacing (ms) inside this prediction's replay window.
    max_cmd_gap: i32,
    /// The replay could not start at the snapshot (`PredictionStats::exceeded_cmd_backup`).
    exceeded_cmd_backup: bool,
}

impl PredSample {
    fn of(ps: &PlayerState) -> Self {
        Self {
            origin: ps.origin,
            velocity: ps.velocity,
            pm_flags: ps.pm_flags,
            weaponstate: ps.weaponstate,
            weapon: ps.weapon,
            ammoclip: ps.ammoclip.to_vec(),
            event_sequence: ps.event_sequence,
            ground: ps.ground_entity_num,
            cg_time: ps.command_time,
            touched_moving: false,
            max_cmd_gap: 0,
            exceeded_cmd_backup: false,
        }
    }
}

/// Differential prediction results.
#[derive(Debug, Default, Clone)]
pub struct ParityStats {
    /// Server snapshots compared against a stored prediction.
    pub compared: usize,
    /// Compared snapshots where the player stood on a brush mover entity.
    pub mover_compared: usize,
    /// Of those, snapshots where the mover itself was moving (non-stationary `pos` / `apos`).
    pub moving_mover_compared: usize,
    /// Snapshots with no prediction for their `command_time`.
    pub unmatched: usize,
    /// Snapshots skipped because the player clipped against a non-ground moving/rotating obstacle
    /// or another player.
    pub skipped_mover: usize,
    /// Snapshots skipped because a usercmd in the prediction's replay window was spaced
    /// `>= ANTIWARP_SPLIT_GAP_MS` after its predecessor (etlded antiwarp may split it).
    pub skipped_antiwarp: usize,
    /// Snapshots skipped because their prediction ran with more than `CMD_BACKUP` usercmds
    /// after the snapshot (the oldest were already overwritten: "exceeded PACKET_BACKUP on
    /// commands", e.g. a slow map load under wine stalls the snapshots for > 0.5 s).
    pub skipped_cmd_backup: usize,
    /// Largest origin divergence (Quake units).
    pub max_origin_error: f32,
    /// Largest `PredictionState::last_prediction_error` while comparing.
    pub max_reported_error: f32,
    /// Per-field mismatch counts.
    pub mismatches_by_field: BTreeMap<&'static str, usize>,
    /// First mismatch descriptions.
    pub mismatch_samples: Vec<String>,
    /// `(compared, max origin error)` per scenario.
    pub per_scenario: BTreeMap<String, (usize, f32)>,
}

impl ParityStats {
    fn mismatch(&mut self, field: &'static str, scenario: &str, detail: String) {
        *self.mismatches_by_field.entry(field).or_default() += 1;
        // Keep the first few samples of every scenario (the first divergence is the useful one).
        let prefix = format!("[{scenario}] ");
        let per_scenario = self
            .mismatch_samples
            .iter()
            .filter(|m| m.starts_with(&prefix))
            .count();
        if per_scenario < 6 && self.mismatch_samples.len() < 80 {
            self.mismatch_samples
                .push(format!("{prefix}{field}: {detail}"));
        }
    }

    /// Total mismatches.
    pub fn mismatch_total(&self) -> usize {
        self.mismatches_by_field.values().sum()
    }

    /// Human-readable summary.
    pub fn summary(&self) -> String {
        let mut s = format!(
            "compared={} mover_compared={} (moving {}) unmatched={} skipped_mover={} \
             skipped_antiwarp={} skipped_cmd_backup={} max_origin_error={:.5} \
             max_last_prediction_error={:.5} mismatches={:?}",
            self.compared,
            self.mover_compared,
            self.moving_mover_compared,
            self.unmatched,
            self.skipped_mover,
            self.skipped_antiwarp,
            self.skipped_cmd_backup,
            self.max_origin_error,
            self.max_reported_error,
            self.mismatches_by_field
        );
        for (name, (n, err)) in &self.per_scenario {
            s.push_str(&format!("\n    {name}: compared={n} max_err={err:.5}"));
        }
        for m in &self.mismatch_samples {
            s.push_str(&format!("\n    ! {m}"));
        }
        s
    }
}

/// Clock sync results (#50).
#[derive(Debug, Default, Clone)]
pub struct ClockStats {
    /// Frames evaluated.
    pub frames: usize,
    /// Frames with `first_snapshot.server_time <= cg_time <= newest.server_time`.
    pub within: usize,
    /// Frames flagged `extrapolating` by the clock.
    pub extrapolating: usize,
    /// Worst lead of `cg_time` over the newest snapshot (ms).
    pub worst_ahead_ms: i32,
    /// Largest lag of `cg_time` behind the newest snapshot (ms).
    pub worst_behind_ms: i32,
    /// Frames not evaluated because the server was overdue: the newest snapshot arrived more
    /// than one snapshot interval plus one client frame ago (wall clock), so the next one is
    /// late and every client extrapolates past the newest. Under host load wine-hosted `etded`
    /// delivers snapshots 10-300 ms late. A fast client clock still fails: it passes the newest
    /// snapshot before the next one is due.
    pub server_overdue: usize,
}

impl ClockStats {
    /// Fraction of evaluated frames inside the snapshot window.
    pub fn within_fraction(&self) -> f64 {
        if self.frames == 0 {
            0.0
        } else {
            self.within as f64 / self.frames as f64
        }
    }
}

/// Decoding sanity of everything the server sent (entity / playerstate events, other players,
/// obituaries, chat, voice chat, `tinfo`), in the server's own dialect.
#[derive(Debug, Default, Clone)]
pub struct DecodeStats {
    /// `EV_*` values outside the server dialect's `entity_event_t`.
    pub unknown_events: BTreeSet<i32>,
    /// Decoded event counts by reference name (`EV_FIRE_WEAPON`, ...).
    pub events: BTreeMap<&'static str, usize>,
    /// Entity numbers of `ET_PLAYER` entities other than the local client.
    pub other_players: BTreeSet<i32>,
    /// `(attacker, victim, MOD_*)` of every kill-feed entry.
    pub obituaries: Vec<(Option<i32>, i32, &'static str)>,
    /// `(client, team_only, text)` of every chat line.
    pub chat: Vec<(Option<i32>, bool, String)>,
    /// `(client, voice id)` of every voice chat.
    pub voice: Vec<(i32, String)>,
    /// Server-command heads received (`tinfo`, `chat`, `cs`, ...).
    pub commands: BTreeMap<String, usize>,
    prev_entity_events: BTreeMap<i32, (i32, i32)>,
    prev_ps_event_sequence: Option<i32>,
}

impl DecodeStats {
    fn event(&mut self, raw: i32, profile: etgold_net::ProtocolProfile) {
        match EntityEvent::from_raw_for_profile(raw, profile) {
            EntityEvent::Unknown(v) => {
                self.unknown_events.insert(v);
            }
            ev => {
                if let Some(name) = ev.reference_name() {
                    *self.events.entry(name).or_default() += 1;
                }
            }
        }
    }

    /// Scan a wire snapshot (before `normalize_snapshot`).
    fn snapshot(&mut self, snap: &Snapshot, game: GameProfile) {
        let profile = event_profile(game);
        let base = et_events_base(profile);
        let ps = &snap.player_state;
        if let Some(prev) = self.prev_ps_event_sequence {
            let first = prev.max(ps.event_sequence - MAX_PS_EVENTS as i32);
            for seq in first..ps.event_sequence {
                self.event(ps.events[(seq as usize) & (MAX_PS_EVENTS - 1)], profile);
            }
        }
        self.prev_ps_event_sequence = Some(ps.event_sequence);
        for e in &snap.entities {
            let prev = self
                .prev_entity_events
                .insert(e.number, (e.e_type, e.event));
            if e.e_type >= base {
                if prev != Some((e.e_type, e.event)) {
                    self.event(e.e_type - base, profile);
                }
                continue;
            }
            if e.e_type == ET_PLAYER && e.number != ps.client_num {
                self.other_players.insert(e.number);
            }
            if e.event != 0 && prev.is_none_or(|(_, ev)| ev != e.event) {
                self.event(e.event, profile);
            }
        }
    }

    fn output(&mut self, out: &CGameOutput) {
        for k in &out.kill_feed {
            self.obituaries.push((
                k.attacker_client_num,
                k.victim_client_num,
                k.means_of_death.reference_name().unwrap_or("MOD_<unknown>"),
            ));
        }
        for c in &out.chat {
            self.chat.push((c.client_num, c.team_only, c.text.clone()));
        }
        for v in &out.voice_chat {
            self.voice.push((v.client_num, v.voice_id.clone()));
        }
    }

    /// Chat lines that still carry the `\x19` name separator or `[lon]` / `[lof]` markers.
    pub fn unstripped_chat(&self) -> Vec<&str> {
        self.chat
            .iter()
            .map(|(_, _, t)| t.as_str())
            .filter(|t| t.contains('\x19') || t.contains("[lon]") || t.contains("[lof]"))
            .collect()
    }

    /// Human-readable summary.
    pub fn summary(&self) -> String {
        format!(
            "unknown_events={:?} events={:?} other_players={:?} obituaries={:?} chat={:?} \
             voice={:?} commands={:?}",
            self.unknown_events,
            self.events,
            self.other_players,
            self.obituaries,
            self.chat,
            self.voice,
            self.commands
        )
    }
}

/// Session options.
#[derive(Debug, Clone)]
pub struct SessionOptions {
    pub name: String,
    pub snaps: u32,
    pub packet_dup: usize,
    /// Record poll errors instead of panicking (netsim).
    pub tolerate_protocol_errors: bool,
    /// Compare predictions against snapshots.
    pub compare: bool,
    /// Player name (default `ETGoldLive<pid>`).
    pub player_name: Option<String>,
    /// Client `fs_homepath` for the VFS (default: the ET install); the server's homepath when
    /// it holds generated paks ([`ServerSpec::synthetic_paks`]).
    pub home_path: Option<PathBuf>,
    /// A file to read after mounting the pure VFS, so its pak is referenced in `cp`.
    pub reference_file: Option<String>,
}

impl SessionOptions {
    pub fn new(name: &str, snaps: u32) -> Self {
        Self {
            name: name.to_owned(),
            snaps,
            packet_dup: 1,
            tolerate_protocol_errors: false,
            compare: true,
            player_name: None,
            home_path: None,
            reference_file: None,
        }
    }
}

/// Headless client: `NetClient` + production `CGameRuntime` + real BSP clipmap.
pub struct LiveSession {
    pub client: NetClient,
    pub runtime: CGameRuntime,
    pub engine: RecordingEngineApi,
    pub opts: SessionOptions,
    et_dir: PathBuf,
    /// Current map's BSP (for trajectory discovery).
    pub bsp: Option<BspMap>,
    /// Current map name.
    pub map: String,
    start: Instant,
    last_realtime: i32,
    /// `cls.state >= CA_PRIMED` with the gamestate's map loaded and `cp` queued (the client's
    /// `LinkPhase::Active`): usercmds flow and the cgame runs.
    cgame_running: bool,
    /// Production `CL_CreateNewCommands` pacing (`etgold_net::create_new_usercmd`).
    cmd_pacing: UserCmdPacing,
    /// `cl.serverTime` of the current frame.
    pub cg_time: i32,
    /// Newest valid snapshot.
    pub latest: Option<Snapshot>,
    first_snap_time: Option<i32>,
    /// Wall-clock arrival of the newest valid snapshot (clock oracle: server overdue).
    last_snapshot_at: Option<Instant>,
    predictions: BTreeMap<i32, PredSample>,
    pub parity: ParityStats,
    pub clock: ClockStats,
    /// Event / chat / obituary / `tinfo` decoding sanity.
    pub decode: DecodeStats,
    /// `sv_paks` entries of the latest gamestate (pure server pak list).
    pub server_pure_paks: usize,
    /// The latest `cp` command queued for `sv_pure`.
    pub last_cp: String,
    clock_warmup_until: Option<Instant>,
    settle_until: i32,
    scenario: String,
    pub input: Input,
    /// Weapon used when the input does not override it.
    pub weapon: u8,
    pub loadout: Loadout,
    pub gamestates: usize,
    pub map_restarts: usize,
    pub snapshots: usize,
    pub invalid_snapshots: usize,
    pub disconnects: Vec<Option<String>>,
    pub expect_disconnect: bool,
    pub protocol_errors: Vec<String>,
    pub cgame_errors: Vec<String>,
    pub prints: Vec<String>,
    last_teleport_bit: Option<i32>,
    last_compared_time: Option<i32>,
    /// The latest prediction pass touched a moving entity (see `touched_moving_entity`).
    frame_touched_moving: bool,
    /// Previous frame's exclusion state (moving contact or antiwarp-sized command gap), for
    /// `last_prediction_error`, which compares that frame's prediction with this frame's.
    prev_frame_excluded: bool,
    /// `cg_time` until which scenario scripts send neutral movement / buttons after a
    /// `map_restart` (e.g. vanilla's automatic warmup-end restart, which can land mid-script).
    /// Vanilla 2.60b `ClientSpawn` runs `ClientThink` with the pre-restart usercmd, whose
    /// `serverTime` is older than the new `commandTime` (`msec < 1`: `g_active.c` returns before
    /// setting `ps.gravity` / `ps.speed`), so the spawn snapshot carries gravity 0 / speed 0 and
    /// every client, vanilla's `cg_predict.c` included, predicts the first post-restart commands
    /// frozen. A jump the server runs meanwhile sets its `pmext.jumpTime`, which is never
    /// networked: the jump delay then stays out of step for the rest of the session.
    neutral_until: i32,
    /// Server times of the usercmds sent (oldest first, bounded).
    cmd_times: std::collections::VecDeque<i32>,
    /// A server-side level transition (`map_restart` / `map` / `devmap` via rcon) is pending:
    /// the clock oracle is suspended until the transition reaches the client.
    clock_suspended: bool,
    /// Deadline of the next client frame (fixed `FRAME` pacing independent of frame cost).
    next_frame: Option<Instant>,
}

impl LiveSession {
    /// Bind a client and start the handshake with `server`.
    pub fn connect(env: &LiveEnv, server: SocketAddr, opts: SessionOptions) -> Self {
        let mut cfg = NetClientConfig {
            auto_send_cp: false,
            packet_dup: opts.packet_dup,
            ..NetClientConfig::default()
        };
        let name = opts
            .player_name
            .clone()
            .unwrap_or_else(|| format!("ETGoldLive{}", std::process::id() % 1000));
        let _ = cfg.userinfo.set("name", &name);
        let _ = cfg.userinfo.set("snaps", &opts.snaps.to_string());
        let _ = cfg.userinfo.set("rate", "90000");
        let mut client = NetClient::bind_ephemeral(cfg).expect("bind client socket");
        client.connect(server).expect("start handshake");
        Self {
            client,
            runtime: CGameRuntime::default(),
            engine: RecordingEngineApi::new(ClipMap::empty()),
            opts,
            et_dir: env.et_dir.clone(),
            bsp: None,
            map: String::new(),
            start: Instant::now(),
            last_realtime: 0,
            cgame_running: false,
            cmd_pacing: UserCmdPacing::default(),
            cg_time: 0,
            latest: None,
            first_snap_time: None,
            last_snapshot_at: None,
            predictions: BTreeMap::new(),
            parity: ParityStats::default(),
            clock: ClockStats::default(),
            decode: DecodeStats::default(),
            server_pure_paks: 0,
            last_cp: String::new(),
            clock_warmup_until: None,
            settle_until: i32::MAX,
            scenario: "connect".to_owned(),
            input: Input::default(),
            weapon: 0,
            loadout: COVERT_STEN,
            gamestates: 0,
            map_restarts: 0,
            snapshots: 0,
            invalid_snapshots: 0,
            disconnects: Vec::new(),
            expect_disconnect: false,
            protocol_errors: Vec::new(),
            cgame_errors: Vec::new(),
            prints: Vec::new(),
            last_teleport_bit: None,
            last_compared_time: None,
            frame_touched_moving: false,
            prev_frame_excluded: false,
            neutral_until: i32::MIN,
            cmd_times: std::collections::VecDeque::new(),
            clock_suspended: false,
            next_frame: None,
        }
    }

    /// Exclude the next `ms` of cg time from the parity oracle.
    pub fn settle(&mut self, ms: i32) {
        self.settle_until = self.cg_time.saturating_add(ms);
    }

    /// One client frame: poll, `CL_SetCGameTime`, `CL_CreateCmd`, send, `CG_DrawActiveFrame`.
    pub fn frame(&mut self) {
        // Pace frames on a fixed `FRAME` schedule (`com_maxfps 125`) instead of sleeping `FRAME`
        // after the frame's own work: a slow (debug build) prediction pass otherwise stretches
        // every usercmd interval to ~20 ms, which starves the clock oracle and makes etlded's
        // antiwarp (`DoClientThinks`, `LAG_MAX_DELTA 25`) split commands at server-chosen times
        // that no client prediction exists for ("unmatched").
        let now = Instant::now();
        if let Some(next) = self.next_frame
            && next > now
        {
            std::thread::sleep(next - now);
        }
        let now = Instant::now();
        let base = self
            .next_frame
            .filter(|n| now.saturating_duration_since(*n) < FRAME)
            .unwrap_or(now);
        self.next_frame = Some(base + FRAME);
        let realtime = i32::try_from(self.start.elapsed().as_millis()).unwrap_or(i32::MAX);
        let frame_msec = (realtime - self.last_realtime).max(1);
        self.last_realtime = realtime;
        self.poll_network();

        // `net_frame_system` order: `CL_SetCGameTime`, `CL_CreateNewCommands`,
        // `CL_ReadyToSendPacket` + `CL_WritePacket`, then one cgame frame. The usercmd and packet
        // pacing are the production `etgold_net::pacing` helpers; nothing here hand-feeds
        // usercmds (a primed client must get into the world on the client's own path, #225).
        if self.client.state() < ConnectionState::Primed {
            // `LinkPhase::Handshake` (reconnect / disconnect).
            self.cgame_running = false;
        }
        let clock = match self.client.set_cgame_time(realtime, frame_msec, 1.0) {
            Ok(c) => c,
            Err(err) => {
                self.protocol_errors.push(format!("clock: {err}"));
                None
            }
        };
        let cg_time = clock.as_ref().map(|c| c.server_time);
        let (mut input, weapon) = (self.input, self.weapon);
        // Checked after `poll_network`: the frame that receives `map_restart` is neutral too.
        if self.cg_time < self.neutral_until {
            input = Input {
                pitch: input.pitch,
                yaw: input.yaw,
                weapon: input.weapon,
                ..Input::default()
            };
        }
        let game = self.runtime.game_profile();
        let new_cmd = create_new_usercmd(
            &mut self.client,
            &mut self.cmd_pacing,
            self.cgame_running,
            cg_time,
            |server_time| build_cmd(input, weapon, game, server_time),
        );
        if let Some(cmd) = new_cmd.predicted() {
            if self.cmd_times.back().is_none_or(|&t| cmd.server_time > t) {
                self.cmd_times.push_back(cmd.server_time);
                if self.cmd_times.len() > 512 {
                    self.cmd_times.pop_front();
                }
            }
            self.runtime.push_usercmd(cmd);
        }
        if let Err(err) =
            send_packet_if_ready(&mut self.client, self.cgame_running, DEFAULT_MAX_PACKETS)
        {
            self.protocol_errors.push(format!("send: {err}"));
        }
        let (true, Some(clock)) = (self.cgame_running, clock) else {
            return;
        };
        self.cg_time = clock.server_time;
        if self.client.state() == ConnectionState::Active {
            self.record_clock(clock.extrapolating);
        }
        self.engine.time_ms = self.cg_time;
        let input = CGameFrameInput {
            cg_time_ms: self.cg_time,
            dt_sec: frame_msec as f32 / 1000.0,
            ..CGameFrameInput::default()
        };
        etgold_physics::pm_debug::record_touches(true);
        match self.runtime.frame(&mut self.engine, input) {
            Ok(out) => self.observe_output(&out),
            Err(err) => self.cgame_errors.push(format!("frame: {err}")),
        }
        let ground = self
            .runtime
            .prediction
            .predicted_player_state()
            .ground_entity_num;
        self.frame_touched_moving = self.touched_moving_entity(ground);
        // `CGameModule::frame` also submits its (returned) output to the engine.
        self.engine.submitted_outputs.clear();
        self.engine.sent_commands.clear();
        self.record_prediction();
    }

    fn poll_network(&mut self) {
        let events = match self.client.poll() {
            Ok(events) => events,
            Err(err) => {
                let msg = format!("poll: {err}");
                assert!(
                    self.opts.tolerate_protocol_errors,
                    "[{}] protocol error: {msg}",
                    self.opts.name
                );
                self.protocol_errors.push(msg);
                return;
            }
        };
        for ev in events {
            match ev {
                ClientEvent::Gamestate(gs) => self.on_gamestate(&gs),
                ClientEvent::ServerCommand { command, .. } => {
                    if command.starts_with("map_restart") {
                        self.map_restarts += 1;
                        self.settle(2 * SETTLE_MS);
                        self.neutral_until = self.settle_until;
                        // Same 2 s clock warm-up as after a fresh gamestate (see `rcon`).
                        self.clock_suspended = false;
                        self.clock_warmup_until = Some(Instant::now() + Duration::from_secs(2));
                    }
                    let head = command.split_whitespace().next().unwrap_or_default();
                    *self.decode.commands.entry(head.to_owned()).or_default() += 1;
                    match self.runtime.on_server_command(&command) {
                        Ok(out) => self.observe_output(&out),
                        Err(err) => self
                            .cgame_errors
                            .push(format!("server command {command:?}: {err}")),
                    }
                    if let Some(rest) = command.strip_prefix(&format!("cs {CS_MODINFO} ")) {
                        let info = rest.trim().trim_matches('"');
                        self.runtime.prediction.apply_modinfo(info);
                    }
                }
                ClientEvent::Snapshot(snap) => self.on_snapshot(snap),
                ClientEvent::Print { message, .. } => self.prints.push(message),
                ClientEvent::Disconnected(reason) => {
                    self.disconnects.push(reason.clone());
                    assert!(
                        self.expect_disconnect,
                        "[{}] unexpected disconnect / kick: {reason:?}; prints: {:?}",
                        self.opts.name,
                        self.prints.iter().rev().take(5).collect::<Vec<_>>()
                    );
                }
                _ => {}
            }
        }
    }

    fn on_gamestate(&mut self, gs: &etgold_net::Gamestate) {
        self.gamestates += 1;
        let sys = gs.system_info();
        let fs_game = sys
            .get("fs_game")
            .filter(|s| !s.is_empty())
            .unwrap_or("etmain")
            .to_owned();
        let home = self
            .opts
            .home_path
            .clone()
            .unwrap_or_else(|| self.et_dir.clone());
        let mut vfs = Vfs::mount(VfsConfig::new(&self.et_dir, &home, &fs_game))
            .unwrap_or_else(|e| panic!("mount VFS for fs_game {fs_game}: {e}"));
        gs.apply_to_vfs(&mut vfs);
        if let Some(file) = &self.opts.reference_file {
            vfs.read_bytes(file)
                .unwrap_or_else(|e| panic!("read {file} through the pure VFS: {e}"));
        }
        let map = gs
            .server_info()
            .get("mapname")
            .unwrap_or_default()
            .to_owned();
        // Reading the BSP also marks its pak referenced for the `sv_pure` `cp` reply.
        let bsp = BspMap::load_from_vfs(&vfs, &map)
            .unwrap_or_else(|e| panic!("load stock BSP maps/{map}.bsp: {e}"));
        if self.bsp.is_none() || !self.map.eq_ignore_ascii_case(&map) {
            // #261: vanilla 2.60b servers (no `cm_optimizePatchPlanes 0` in the systeminfo)
            // build their patch bevels with the vanilla optimization.
            let vanilla_patches = etgold_physics::vanilla_patch_planes_for_server(
                gs.configstrings.get(&1).map_or("", String::as_str),
            );
            self.engine.clipmap = ClipMap::from_bsp_for_server(&bsp, vanilla_patches);
            self.bsp = Some(bsp);
        }
        self.server_pure_paks = sys
            .get("sv_paks")
            .unwrap_or_default()
            .split_whitespace()
            .count();
        self.last_cp = vfs.build_cp_command(gs.server_id());
        self.client
            .send_cp_from_vfs(&vfs)
            .expect("queue sv_pure cp command");
        self.map = map;

        self.engine
            .set_cvar("pmove_fixed", sys.get("pmove_fixed").unwrap_or("0"));
        self.engine
            .set_cvar("pmove_msec", sys.get("pmove_msec").unwrap_or("8"));
        self.engine.configstrings = gs.configstrings.clone();
        self.runtime.init(&mut self.engine).expect("cgame init");
        self.runtime.on_gamestate(gs).expect("cgame gamestate");
        // `finish_loading_system`: `BG_BuildSplinePaths` for spline / linear-path movers.
        if let Some(bsp) = &self.bsp {
            self.runtime.load_map_splines(
                bsp.entities
                    .iter()
                    .map(|e| e.properties.iter().map(|(k, v)| (k.as_str(), v.as_str()))),
            );
        }
        // `CG_ParseModInfo`: `g_fixedphysics` / `g_fixedphysicsfps` / `g_pronedelay` change
        // `Pmove` (ET:Legacy defaults to fixed physics: no `SnapVector` of the velocity).
        let modinfo = gs
            .configstrings
            .get(&CS_MODINFO)
            .cloned()
            .unwrap_or_default();
        self.runtime.prediction.apply_modinfo(&modinfo);
        self.predictions.clear();
        self.latest = None;
        self.first_snap_time = None;
        self.last_snapshot_at = None;
        self.last_teleport_bit = None;
        self.last_compared_time = None;
        self.clock_suspended = false;
        self.settle_until = i32::MAX;
        self.neutral_until = i32::MIN;
        self.clock_warmup_until = None;
        // `finish_loading_system`: the map is loaded and `cp` queued -> `LinkPhase::Active`.
        self.cmd_pacing = UserCmdPacing::default();
        self.cgame_running = true;
    }

    fn on_snapshot(&mut self, wire: Snapshot) {
        self.snapshots += 1;
        if !wire.valid {
            self.invalid_snapshots += 1;
            return;
        }
        self.decode.snapshot(&wire, self.runtime.game_profile());
        // The oracles compare in the internal (ET:Legacy) numbering, as the cgame does after
        // `CGameModule::on_snapshot` converted a vanilla `etmain` snapshot.
        let mut snap = wire.clone();
        normalize_snapshot(&mut snap, self.runtime.game_profile());
        let tb = snap.player_state.e_flags & EF_TELEPORT_BIT;
        if self.last_teleport_bit.is_some_and(|b| b != tb) {
            self.settle(SETTLE_MS);
        }
        self.last_teleport_bit = Some(tb);
        self.check_parity(&snap);
        self.first_snap_time.get_or_insert(snap.server_time);
        self.last_snapshot_at = Some(Instant::now());
        if let Err(err) = self.runtime.on_snapshot(wire) {
            self.cgame_errors.push(format!("snapshot: {err}"));
        }
        self.latest = Some(snap);
    }

    fn observe_output(&mut self, out: &CGameOutput) {
        self.decode.output(out);
    }

    fn comparing(&self) -> bool {
        self.opts.compare
            && self.cg_time >= self.settle_until
            && self
                .latest
                .as_ref()
                .is_some_and(|s| is_spawned(&s.player_state))
    }

    fn check_parity(&mut self, snap: &Snapshot) {
        let ps = &snap.player_state;
        self.predictions
            .retain(|&t, _| t >= ps.command_time.saturating_sub(2000));
        if !self.comparing() || !is_spawned(ps) {
            return;
        }
        // Several snapshots can carry the same `commandTime` (no new usercmd processed between
        // them); compare each server command time once.
        if self.last_compared_time == Some(ps.command_time) {
            return;
        }
        self.last_compared_time = Some(ps.command_time);
        let Some(pred) = self.predictions.get(&ps.command_time).cloned() else {
            self.parity.unmatched += 1;
            return;
        };
        let on_mover = |g: i32| g != ENTITYNUM_NONE && g != ENTITYNUM_WORLD;
        if pred.max_cmd_gap >= ANTIWARP_SPLIT_GAP_MS {
            self.parity.skipped_antiwarp += 1;
            return;
        }
        if pred.touched_moving {
            self.parity.skipped_mover += 1;
            return;
        }
        if pred.exceeded_cmd_backup {
            self.parity.skipped_cmd_backup += 1;
            return;
        }
        // When standing on a brush mover (tank, door, lift), `predict_interpolated` carried
        // `pred.origin` to `pred.cg_time` while `etlded`'s `G_RunMover` carried `ps.origin` to
        // `snap.server_time`; align the two mover timestamps before measuring origin error.
        let pred_origin = if on_mover(pred.ground) && pred.ground == ps.ground_entity_num {
            adjust_position_for_mover_num(
                pred.origin,
                pred.ground,
                &snap.entities,
                pred.cg_time,
                snap.server_time,
                pred.origin,
                &self.runtime.prediction.splines,
            )
            .0
        } else {
            pred.origin
        };
        if on_mover(pred.ground) || on_mover(ps.ground_entity_num) {
            self.parity.mover_compared += 1;
            let moving = snap
                .entities
                .iter()
                .find(|e| e.number == ps.ground_entity_num)
                .is_some_and(|e| e.pos.tr_type_raw != 0 || e.apos.tr_type_raw != 0);
            if moving {
                self.parity.moving_mover_compared += 1;
            }
        }
        // Key by phase too (map, gamestate count, map_restart count) so divergence after a
        // map_restart / map change / reconnect is told apart from the first run.
        let scenario = format!(
            "{}@{}/gs{}/mr{}",
            self.scenario, self.map, self.gamestates, self.map_restarts
        );
        let err = pred_origin.distance(ps.origin);
        self.parity.compared += 1;
        self.parity.max_origin_error = self.parity.max_origin_error.max(err);
        let entry = self
            .parity
            .per_scenario
            .entry(scenario.clone())
            .or_default();
        entry.0 += 1;
        entry.1 = entry.1.max(err);
        let t = ps.command_time;
        if err >= MAX_PREDICTION_ERROR {
            self.log_nearby_entities(&scenario, ps);
            self.parity.mismatch(
                "origin",
                &scenario,
                format!(
                    "t={t} predicted={:?} server={:?} err={err:.5} vel predicted={:?} \
                     server={:?} pm_flags predicted={:#x} server={:#x} ground predicted={} \
                     server={} max_cmd_gap={}ms",
                    pred_origin,
                    ps.origin,
                    pred.velocity,
                    ps.velocity,
                    pred.pm_flags,
                    ps.pm_flags,
                    pred.ground,
                    ps.ground_entity_num,
                    pred.max_cmd_gap
                ),
            );
        }
        if pred.pm_flags != ps.pm_flags {
            self.parity.mismatch(
                "pm_flags",
                &scenario,
                format!(
                    "t={t} predicted={:#x} server={:#x} diff={:?}",
                    pred.pm_flags,
                    ps.pm_flags,
                    PmFlags::from_bits_truncate((pred.pm_flags ^ ps.pm_flags) as u32)
                ),
            );
        }
        if pred.weapon != ps.weapon {
            self.parity.mismatch(
                "weapon",
                &scenario,
                format!("t={t} predicted={} server={}", pred.weapon, ps.weapon),
            );
        }
        if pred.weaponstate != ps.weaponstate {
            self.parity.mismatch(
                "weaponstate",
                &scenario,
                format!(
                    "t={t} predicted={} server={}",
                    pred.weaponstate, ps.weaponstate
                ),
            );
        }
        if pred.ammoclip[..] != ps.ammoclip[..] {
            let w = usize::try_from(ps.weapon)
                .unwrap_or(0)
                .min(ps.ammoclip.len() - 1);
            self.parity.mismatch(
                "ammoclip",
                &scenario,
                format!(
                    "t={t} weapon={} predicted={} server={}",
                    ps.weapon, pred.ammoclip[w], ps.ammoclip[w]
                ),
            );
        }
        // `eventSequence` is networked in 8 bits (`PSF(eventSequence, 8)`); the predicted one
        // counts on from the truncated value, as in ET.
        if (pred.event_sequence - ps.event_sequence) & 0xff != 0 {
            self.parity.mismatch(
                "event_sequence",
                &scenario,
                format!(
                    "t={t} predicted={} server={} events={:?}",
                    pred.event_sequence, ps.event_sequence, ps.events
                ),
            );
        }
    }

    /// Largest spacing between consecutive usercmds whose server time lies in `(base, t]`.
    fn max_cmd_gap(&self, base: i32, t: i32) -> i32 {
        let mut gap = 0;
        let mut prev: Option<i32> = None;
        for &c in &self.cmd_times {
            if let Some(p) = prev
                && c > base
                && c <= t
            {
                gap = gap.max(c - p);
            }
            prev = Some(c);
        }
        gap
    }

    /// Did the prediction pass just run clip against a non-ground entity whose pose is not fixed
    /// (another player, or a side-collided moving/rotating obstacle such as battery's rotating
    /// `func_rotating` radar dish)? Standing on a brush mover (`n == ground_entity_num` with
    /// `e_type != ET_PLAYER`) is *not* excluded: it is predicted via `CG_AdjustPositionForMover`
    /// and compared in `check_parity`.
    fn touched_moving_entity(&self, ground_entity_num: i32) -> bool {
        let touched = etgold_physics::pm_debug::take_touches();
        etgold_physics::pm_debug::record_touches(false);
        let Some(snap) = self.latest.as_ref() else {
            return false;
        };
        touched
            .iter()
            .filter(|&&n| n != ENTITYNUM_NONE && n != ENTITYNUM_WORLD)
            .any(|&n| {
                snap.entities
                    .iter()
                    .find(|e| e.number == n)
                    .is_none_or(|e| {
                        e.e_type == ET_PLAYER
                            || (n != ground_entity_num
                                && (e.pos.tr_type_raw != 0 || e.apos.tr_type_raw != 0))
                    })
            })
    }

    /// First origin mismatch of a scenario: list the snapshot entities near the player (the
    /// client clips against their networked `solid` box at `lerpOrigin`, the server against
    /// the real `r.mins`/`r.maxs` at `r.currentOrigin`).
    fn log_nearby_entities(&mut self, scenario: &str, ps: &PlayerState) {
        let prefix = format!("[{scenario}] ");
        if self
            .parity
            .mismatch_samples
            .iter()
            .any(|m| m.starts_with(&prefix))
        {
            return;
        }
        let Some(snap) = self.latest.as_ref() else {
            return;
        };
        let near: Vec<String> = snap
            .entities
            .iter()
            .filter(|e| e.pos.tr_base.distance(ps.origin) < 256.0 || e.solid != 0)
            .filter(|e| e.pos.tr_base.distance(ps.origin) < 512.0)
            .map(|e| {
                format!(
                    "#{} eType={} solid={:#x} eFlags={:#x} model={} trBase={:?} trType={} \
                     origin={:?} origin2={:?} angles2={:?}",
                    e.number,
                    e.e_type,
                    e.solid,
                    e.e_flags,
                    e.modelindex,
                    e.pos.tr_base,
                    e.pos.tr_type_raw,
                    e.origin,
                    e.origin2,
                    e.angles2
                )
            })
            .collect();
        eprintln!(
            "[{}] {prefix}entities near {:?} at t={}: {near:#?}",
            self.opts.name, ps.origin, ps.command_time
        );
    }

    fn record_prediction(&mut self) {
        self.record_pm_debug();
        let touched_moving = self.frame_touched_moving;
        let base = self
            .latest
            .as_ref()
            .map_or(i32::MIN, |s| s.player_state.command_time);
        let ps = self.runtime.prediction.predicted_player_state();
        let cg_time = self.cg_time;
        let max_cmd_gap = self.max_cmd_gap(base, ps.command_time);
        let exceeded_cmd_backup = self.runtime.prediction.stats.exceeded_cmd_backup;
        self.predictions
            .entry(ps.command_time)
            .or_insert_with(|| PredSample {
                cg_time,
                touched_moving,
                max_cmd_gap,
                exceeded_cmd_backup,
                ..PredSample::of(ps)
            });
        // `last_prediction_error` is the gap between last frame's prediction and this frame's
        // replay of the same command time (ET's "Prediction miss"); it inherits the same
        // ET-client blind spots as the parity oracle, so exclude it under the same conditions.
        // Past `CMD_BACKUP` usercmds the replay starts one command later every frame, so every
        // frame reports a miss (vanilla `cg_predict.c` and ET:Legacy only print "exceeded
        // PACKET_BACKUP on commands" and predict on).
        let excluded =
            touched_moving || max_cmd_gap >= ANTIWARP_SPLIT_GAP_MS || exceeded_cmd_backup;
        if self.comparing() && !excluded && !self.prev_frame_excluded {
            let e = self.runtime.prediction.last_prediction_error;
            self.parity.max_reported_error = self.parity.max_reported_error.max(e);
        }
        self.prev_frame_excluded = excluded;
    }

    /// `ETGOLD_LIVE_PM_DEBUG=<file>`: enable `g_debugMove 2`-style client tracing and append
    /// the slices of each newly predicted usercmd (`<scenario> <line>`), for a line-by-line diff
    /// against an etlded run with `ETGOLD_LIVE_SERVER_ARGS="+set g_debugMove 2"`.
    fn record_pm_debug(&mut self) {
        let Ok(path) = std::env::var("ETGOLD_LIVE_PM_DEBUG") else {
            return;
        };
        if etgold_physics::pm_debug::level() == 0 {
            etgold_physics::pm_debug::set_level(2);
            return;
        }
        let lines = etgold_physics::pm_debug::take();
        let t = self
            .runtime
            .prediction
            .predicted_player_state()
            .command_time;
        if lines.is_empty() || self.predictions.contains_key(&t) {
            return;
        }
        use std::io::Write as _;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            for line in lines {
                let _ = writeln!(f, "{} {line}", self.scenario);
            }
        }
    }

    fn record_clock(&mut self, extrapolating: bool) {
        if self.clock_suspended {
            return;
        }
        let warm = *self
            .clock_warmup_until
            .get_or_insert_with(|| Instant::now() + Duration::from_secs(2));
        if Instant::now() < warm {
            return;
        }
        let (Some(first), Some(newest)) = (
            self.first_snap_time,
            self.latest.as_ref().map(|s| s.server_time),
        ) else {
            return;
        };
        let interval = Duration::from_millis(u64::from(1000 / self.opts.snaps.max(1)));
        if self
            .last_snapshot_at
            .is_some_and(|t| t.elapsed() > interval + FRAME)
        {
            self.clock.server_overdue += 1;
            return;
        }
        let cg = self.cg_time;
        self.clock.frames += 1;
        if cg >= first && cg <= newest {
            self.clock.within += 1;
        }
        if extrapolating {
            self.clock.extrapolating += 1;
        }
        self.clock.worst_ahead_ms = self.clock.worst_ahead_ms.max(cg - newest);
        self.clock.worst_behind_ms = self.clock.worst_behind_ms.max(newest - cg);
    }

    /// Run frames until `done` or `timeout` (panics with `what` on timeout).
    pub fn run_until(
        &mut self,
        what: &str,
        timeout: Duration,
        mut done: impl FnMut(&Self) -> bool,
    ) {
        let deadline = Instant::now() + timeout;
        while !done(self) {
            assert!(
                Instant::now() < deadline,
                "[{}] timed out after {timeout:?} waiting for {what} (state={:?}, map={}, \
                 gamestates={}, snapshots={}, invalid_snapshots={}, prints={:?}, \
                 protocol_errors={} first={:?} last={:?}, cgame_errors={:?})",
                self.opts.name,
                self.client.state(),
                self.map,
                self.gamestates,
                self.snapshots,
                self.invalid_snapshots,
                self.prints.iter().rev().take(8).collect::<Vec<_>>(),
                self.protocol_errors.len(),
                self.protocol_errors.iter().take(5).collect::<Vec<_>>(),
                self.protocol_errors
                    .iter()
                    .rev()
                    .take(5)
                    .collect::<Vec<_>>(),
                self.cgame_errors.iter().take(5).collect::<Vec<_>>()
            );
            self.frame();
        }
    }

    /// Run frames for `ms` of wall time with the current input.
    pub fn run_for(&mut self, ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            self.frame();
        }
    }

    /// Wait for `CA_ACTIVE` with at least one snapshot.
    pub fn wait_active(&mut self, timeout: Duration) {
        self.run_until("CA_ACTIVE", timeout, |s| {
            s.client.state() == ConnectionState::Active && s.latest.is_some()
        });
    }

    /// Queue a reliable client command.
    pub fn command(&mut self, cmd: &str) {
        self.client
            .queue_reliable_command(cmd)
            .unwrap_or_else(|e| panic!("queue {cmd:?}: {e}"));
    }

    /// `rcon <cmd>` to the connected server (`rcon_address` = the real server when disconnected).
    pub fn rcon(&mut self, server: &EtldedServer, cmd: &str) {
        // `map_restart` / `map` run synchronously on the server (game VM restart, three 100 ms
        // frames, or a full level load) and send no snapshots meanwhile. A real ET client keeps
        // advancing `cl.serverTime = cls.realtime + cl.serverTimeDelta` (`CL_SetCGameTime`) and
        // only re-syncs through `CL_AdjustTimeDelta` (halve / reset) once snapshots resume, so it
        // is equally outside [snap, next snap] there. Exclude the transition plus the usual
        // 2 s warm-up (restarted on the `map_restart` command / the new gamestate).
        let word = cmd.split_whitespace().next().unwrap_or_default();
        if matches!(word, "map_restart" | "map" | "devmap") {
            self.clock_suspended = true;
        }
        self.client
            .send_rcon(&server.rcon, cmd, &server.addr.to_string())
            .unwrap_or_else(|e| panic!("rcon {cmd:?}: {e}"));
    }

    /// Join `loadout`'s team / class and wait for a live spawn.
    pub fn join_and_spawn(&mut self, loadout: Loadout, timeout: Duration) {
        self.loadout = loadout;
        self.input = Input::default();
        self.scenario = "spawn".to_owned();
        let game = self.runtime.game_profile();
        let team_cmd = format!(
            "team {} {} {} {}",
            loadout.team,
            loadout.class,
            game.weapon_to_wire(i32::from(loadout.primary)),
            game.weapon_to_wire(i32::from(loadout.secondary))
        );
        let want_team = if loadout.team == "r" { 1 } else { 2 };
        let mut last_sent: Option<Instant> = None;
        let deadline = Instant::now() + timeout;
        loop {
            let ps = self.latest.as_ref().map(|s| s.player_state.clone());
            if let Some(ps) = &ps
                && is_spawned(ps)
                && i32::from(ps.persistant[PERS_TEAM]) == want_team
            {
                break;
            }
            if self.client.state() == ConnectionState::Active
                && last_sent.is_none_or(|t| t.elapsed() > Duration::from_secs(3))
            {
                self.command(&team_cmd);
                last_sent = Some(Instant::now());
            }
            assert!(
                Instant::now() < deadline,
                "[{}] no spawn within {timeout:?} after {team_cmd:?}; last ps: pm_type={:?} \
                 health={:?} pm_flags={:?} team={:?}; prints={:?}",
                self.opts.name,
                ps.as_ref().map(|p| p.pm_type),
                ps.as_ref().map(|p| p.stats[STAT_HEALTH]),
                ps.as_ref().map(|p| p.pm_flags),
                ps.as_ref().map(|p| p.persistant[PERS_TEAM]),
                self.prints.iter().rev().take(8).collect::<Vec<_>>()
            );
            self.frame();
        }
        let ps = &self.latest.as_ref().expect("spawned snapshot").player_state;
        self.weapon = u8::try_from(ps.weapon).unwrap_or(0);
        eprintln!(
            "[{}] spawned on {} at {:?} weapon={} (requested {})",
            self.opts.name, self.map, ps.origin, ps.weapon, loadout.primary
        );
        self.settle(SETTLE_MS);
        self.run_for(700);
    }

    /// Run one scripted trajectory (with its positioning step).
    pub fn run_scenario(&mut self, sc: &Scenario) {
        self.scenario = sc.name.to_owned();
        self.input = Input::default();
        let ready = match sc.setup {
            Setup::None => true,
            Setup::FaceNearestWall => self.face_nearest_wall(),
            Setup::Water => {
                self.teleport_to(find_water_spot(self.bsp.as_ref(), &self.engine.clipmap))
            }
            Setup::Ladder => {
                self.teleport_to(find_ladder_spot(self.bsp.as_ref(), &self.engine.clipmap))
            }
            Setup::Mover => self.board_mover(),
        };
        if !ready {
            eprintln!(
                "[{}] scenario {} skipped on {}: no suitable spot",
                self.opts.name, sc.name, self.map
            );
            return;
        }
        let base_yaw = self.input.yaw;
        let loadout = self.loadout;
        let start = Instant::now();
        loop {
            let t = i32::try_from(start.elapsed().as_millis()).unwrap_or(i32::MAX);
            if t >= sc.duration_ms {
                break;
            }
            let mut input = (sc.script)(t, &loadout);
            input.yaw += base_yaw;
            self.input = input;
            self.frame();
        }
        if let Some(w) = self.input.weapon {
            self.weapon = w;
        }
        self.input = Input {
            yaw: base_yaw,
            ..Input::default()
        };
        self.run_for(300);
    }

    /// Run a scenario list.
    pub fn run_scenarios(&mut self, list: &[Scenario]) {
        for sc in list {
            self.run_scenario(sc);
        }
    }

    /// Convert a world yaw into a `usercmd` yaw using the spawn `delta_angles`.
    fn cmd_yaw_for(&self, world_yaw: f32) -> f32 {
        let delta = self
            .latest
            .as_ref()
            .map_or(0.0, |s| short2angle(s.player_state.delta_angles[1] as i16));
        world_yaw - delta
    }

    fn face_nearest_wall(&mut self) -> bool {
        let Some(origin) = self.latest.as_ref().map(|s| s.player_state.origin) else {
            return false;
        };
        let mut best: Option<(f32, f32)> = None;
        for i in 0..16 {
            let yaw = i as f32 * 22.5;
            let dir = Vec3::new(yaw.to_radians().cos(), yaw.to_radians().sin(), 0.0);
            let tr = self.engine.clipmap.box_trace(
                origin,
                origin + dir * 512.0,
                STAND_MINS,
                STAND_MAXS,
                0,
                MASK_PLAYERSOLID,
            );
            if tr.fraction < 1.0 && best.is_none_or(|(f, _)| tr.fraction < f) {
                best = Some((tr.fraction, yaw));
            }
        }
        let yaw = best.map_or(0.0, |(_, y)| y);
        self.input.yaw = self.cmd_yaw_for(yaw);
        self.run_for(200);
        true
    }

    /// [`Setup::Mover`]: bring a mover into the PVS, then `setviewpos` onto its current top.
    fn board_mover(&mut self) -> bool {
        let Some((model, near)) = find_mover(self.bsp.as_ref(), &self.engine.clipmap) else {
            return false;
        };
        let top = |s: &Self| {
            let (bsp, snap) = (s.bsp.as_ref()?, s.latest.as_ref()?);
            mover_top(
                bsp,
                snap,
                model,
                &s.engine.clipmap,
                &s.runtime.prediction.splines,
            )
        };
        if top(self).is_none() {
            // Not in the PVS yet: get close to its spawn pose (landing anywhere is fine).
            self.command(&format!(
                "setviewpos {:.1} {:.1} {:.1} 0",
                near.x, near.y, near.z
            ));
            self.settle(1500);
            self.input = Input::default();
            self.run_for(1000);
        }
        let Some(pos) = top(self) else {
            eprintln!(
                "[{}] mover *{model} never entered the snapshot near {near:?}",
                self.opts.name
            );
            return false;
        };
        eprintln!(
            "[{}] boarding mover *{model} on {} at {pos:?}",
            self.opts.name, self.map
        );
        if !self.teleport_to(Some((pos, 0.0))) {
            return false;
        }
        let ground = self
            .latest
            .as_ref()
            .map_or(ENTITYNUM_NONE, |s| s.player_state.ground_entity_num);
        eprintln!(
            "[{}] standing on entity {ground} after boarding mover *{model}",
            self.opts.name
        );
        true
    }

    fn teleport_to(&mut self, spot: Option<(Vec3, f32)>) -> bool {
        let Some((pos, yaw)) = spot else {
            return false;
        };
        if !self.prints.is_empty() {
            self.prints.clear();
        }
        self.command(&format!(
            "setviewpos {:.1} {:.1} {:.1} {:.1}",
            pos.x, pos.y, pos.z, yaw
        ));
        self.settle(1500);
        self.input = Input::default();
        self.run_for(1000);
        if self
            .prints
            .iter()
            .any(|p| p.contains("setviewpos") || p.contains("Cheats"))
        {
            eprintln!("[{}] setviewpos refused: {:?}", self.opts.name, self.prints);
            return false;
        }
        let arrived = self
            .latest
            .as_ref()
            .is_some_and(|s| s.player_state.origin.distance(pos) < 96.0);
        if !arrived {
            eprintln!(
                "[{}] setviewpos to {pos:?} did not move the player",
                self.opts.name
            );
        }
        arrived
    }

    /// Fail with full diagnostics unless prediction parity held.
    pub fn assert_parity(&self, min_compared: usize) {
        let p = &self.parity;
        eprintln!("[{}] prediction parity: {}", self.opts.name, p.summary());
        assert!(
            p.compared >= min_compared,
            "[{}] only {} snapshots compared against predictions (need >= {min_compared}); {}",
            self.opts.name,
            p.compared,
            p.summary()
        );
        assert!(
            p.max_origin_error < MAX_PREDICTION_ERROR && p.mismatch_total() == 0,
            "[{}] differential prediction diverged from etlded: {}",
            self.opts.name,
            p.summary()
        );
        assert!(
            p.max_reported_error < MAX_PREDICTION_ERROR,
            "[{}] predictor.last_prediction_error reached {:.5} (>= {MAX_PREDICTION_ERROR})",
            self.opts.name,
            p.max_reported_error
        );
    }

    /// Fail unless the cgame / protocol layers stayed clean.
    pub fn assert_clean(&self) {
        assert!(
            self.protocol_errors.is_empty(),
            "[{}] protocol errors: {:?}",
            self.opts.name,
            self.protocol_errors
        );
        assert!(
            self.cgame_errors.is_empty(),
            "[{}] cgame errors: {:?}",
            self.opts.name,
            &self.cgame_errors[..self.cgame_errors.len().min(10)]
        );
    }

    /// Fail unless every event decoded in the server's dialect and chat lines lost their
    /// `\x19` / `[lon]` / `[lof]` markers.
    pub fn assert_decoding(&self) {
        let d = &self.decode;
        eprintln!("[{}] decoding: {}", self.opts.name, d.summary());
        assert!(
            d.unknown_events.is_empty(),
            "[{}] EV_* values outside the {:?} dialect: {:?}",
            self.opts.name,
            self.runtime.game_profile(),
            d.unknown_events
        );
        assert!(
            d.unstripped_chat().is_empty(),
            "[{}] chat markers not stripped: {:?}",
            self.opts.name,
            d.unstripped_chat()
        );
        assert!(
            !d.events.is_empty(),
            "[{}] no entity / playerstate events decoded",
            self.opts.name
        );
    }

    /// The local client slot (`ps.clientNum`).
    pub fn client_num(&self) -> Option<i32> {
        self.latest.as_ref().map(|s| s.player_state.client_num)
    }

    /// Fail unless the cgame layer stayed clean (protocol errors checked separately).
    pub fn assert_clean_cgame(&self) {
        assert!(
            self.cgame_errors.is_empty(),
            "[{}] cgame errors: {:?}",
            self.opts.name,
            &self.cgame_errors[..self.cgame_errors.len().min(10)]
        );
    }

    /// Fail unless `cg_time` stayed within the received snapshot window on >= 99% of frames.
    pub fn assert_clock(&self, min_frames: usize) {
        let c = &self.clock;
        eprintln!(
            "[{}] clock: frames={} within={} ({:.3}%) extrapolating={} worst_ahead={}ms \
             worst_behind={}ms server_overdue={}",
            self.opts.name,
            c.frames,
            c.within,
            c.within_fraction() * 100.0,
            c.extrapolating,
            c.worst_ahead_ms,
            c.worst_behind_ms,
            c.server_overdue
        );
        assert!(
            c.frames >= min_frames,
            "[{}] only {} clock frames",
            self.opts.name,
            c.frames
        );
        assert!(
            c.within_fraction() >= MIN_CLOCK_WITHIN_FRACTION,
            "[{}] cg_time inside [snap, next_snap] on only {:.3}% of frames (need >= 99%): {c:?}",
            self.opts.name,
            c.within_fraction() * 100.0
        );
    }
}

/// The scripted usercmd for `server_time` (`CL_CreateCmd` with `trap_SetUserCmdValue`: the
/// internal weapon number goes out in the server's own `weapon_t` numbering).
fn build_cmd(i: Input, weapon: u8, game: GameProfile, server_time: i32) -> UserCmd {
    let weapon = game.weapon_to_wire(i32::from(i.weapon.unwrap_or(weapon)));
    let mut cmd = UserCmd {
        server_time,
        buttons: i.buttons,
        wbuttons: i.wbuttons,
        weapon: u8::try_from(weapon).unwrap_or(0),
        forward_move: i.forward,
        right_move: i.right,
        up_move: i.up,
        ..UserCmd::default()
    };
    cmd.set_view_angles(i.pitch, i.yaw, 0.0);
    cmd
}

/// Alive, on a team, normal movement (not limbo / following / spectating).
pub fn is_spawned(ps: &PlayerState) -> bool {
    let flags = PmFlags::from_bits_truncate(ps.pm_flags as u32);
    ps.pm_type == 0
        && ps.stats[STAT_HEALTH] > 0
        && !flags.intersects(PmFlags::LIMBO | PmFlags::FOLLOW)
        && matches!(ps.persistant[PERS_TEAM], 1 | 2)
}

/// Axis-aligned bounds of a brush from its axial sides.
fn brush_bounds(bsp: &BspMap, brush: &etgold_bsp::BspBrush) -> Option<(Vec3, Vec3)> {
    let mut mins = Vec3::splat(f32::MIN);
    let mut maxs = Vec3::splat(f32::MAX);
    for side in 0..brush.num_sides {
        let s = bsp
            .brush_sides
            .get(usize::try_from(brush.first_side + side).ok()?)?;
        let p = bsp.planes.get(usize::try_from(s.plane_num).ok()?)?;
        for axis in 0..3 {
            if (p.normal[axis] - 1.0).abs() < 1e-4 {
                maxs[axis] = maxs[axis].min(p.dist);
            } else if (p.normal[axis] + 1.0).abs() < 1e-4 {
                mins[axis] = mins[axis].max(-p.dist);
            }
        }
    }
    (mins.cmplt(maxs).all() && mins.x > f32::MIN && maxs.x < f32::MAX).then_some((mins, maxs))
}

fn world_brushes(bsp: &BspMap) -> impl Iterator<Item = &etgold_bsp::BspBrush> {
    let (first, count) = bsp.models.first().map_or((0, 0), |m| {
        (m.first_brush.max(0) as usize, m.num_brushes.max(0) as usize)
    });
    bsp.brushes.iter().skip(first).take(count)
}

fn free_at(clipmap: &ClipMap, pos: Vec3) -> bool {
    let tr = clipmap.box_trace(pos, pos, STAND_MINS, STAND_MAXS, 0, MASK_PLAYERSOLID);
    !tr.start_solid && !tr.all_solid
}

/// A free player position inside a water brush of the world model: `(origin, yaw)`.
pub fn find_water_spot(bsp: Option<&BspMap>, clipmap: &ClipMap) -> Option<(Vec3, f32)> {
    let bsp = bsp?;
    let mut candidates: Vec<(f32, Vec3)> = world_brushes(bsp)
        .filter(|b| {
            usize::try_from(b.shader_num)
                .ok()
                .and_then(|i| bsp.shaders.get(i))
                .is_some_and(|s| (s.content_flags as u32) & CONTENTS_WATER != 0)
        })
        .filter_map(|b| brush_bounds(bsp, b))
        .filter(|(mn, mx)| {
            let size = *mx - *mn;
            size.x >= 64.0 && size.y >= 64.0 && size.z >= 48.0
        })
        .map(|(mn, mx)| {
            let size = mx - mn;
            let center = (mn + mx) * 0.5;
            // Feet ~70 units under the surface (fully submerged) or at mid-depth if shallow.
            let z = (mx.z - 70.0).max(mn.z + 26.0);
            (size.x * size.y, Vec3::new(center.x, center.y, z))
        })
        .collect();
    candidates.sort_by(|a, b| b.0.total_cmp(&a.0));
    candidates
        .into_iter()
        .map(|(_, p)| p)
        .find(|p| free_at(clipmap, *p))
        .map(|p| (p, 0.0))
}

/// A free position facing a vertical `SURF_LADDER` brush side: `(origin, yaw)`.
pub fn find_ladder_spot(bsp: Option<&BspMap>, clipmap: &ClipMap) -> Option<(Vec3, f32)> {
    let bsp = bsp?;
    for brush in world_brushes(bsp) {
        let Some((mn, mx)) = brush_bounds(bsp, brush) else {
            continue;
        };
        if mx.z - mn.z < 96.0 {
            continue;
        }
        for side in 0..brush.num_sides {
            let Some(s) = usize::try_from(brush.first_side + side)
                .ok()
                .and_then(|i| bsp.brush_sides.get(i))
            else {
                continue;
            };
            let ladder = usize::try_from(s.shader_num)
                .ok()
                .and_then(|i| bsp.shaders.get(i))
                .is_some_and(|sh| (sh.surface_flags as u32) & SURF_LADDER != 0);
            let Some(plane) = usize::try_from(s.plane_num)
                .ok()
                .and_then(|i| bsp.planes.get(i))
            else {
                continue;
            };
            if !ladder || plane.normal.z.abs() > 0.1 {
                continue;
            }
            let n = Vec3::new(plane.normal.x, plane.normal.y, 0.0).normalize_or_zero();
            let center = (mn + mx) * 0.5;
            let half = (mx - mn) * 0.5;
            let reach = n.x.abs() * half.x + n.y.abs() * half.y;
            let pos = Vec3::new(center.x, center.y, mn.z + 26.0) + n * (reach + 20.0);
            if free_at(clipmap, pos) {
                let yaw = (-n.y).atan2(-n.x).to_degrees();
                return Some((pos, yaw));
            }
        }
    }
    None
}

/// Run `a` and `b` frame by frame for `ms` of wall time (both keep their own `FRAME` pacing).
pub fn run_pair_for(a: &mut LiveSession, b: &mut LiveSession, ms: u64) {
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        a.frame();
        b.frame();
    }
}

/// Run `a` and `b` until `done` (panics with `what` after `timeout`).
pub fn run_pair_until(
    a: &mut LiveSession,
    b: &mut LiveSession,
    what: &str,
    timeout: Duration,
    mut done: impl FnMut(&LiveSession, &LiveSession) -> bool,
) {
    let deadline = Instant::now() + timeout;
    while !done(a, b) {
        assert!(
            Instant::now() < deadline,
            "[{} + {}] timed out after {timeout:?} waiting for {what} (states {:?} / {:?}, \
             prints {:?} / {:?}); decoding {} / {}",
            a.opts.name,
            b.opts.name,
            a.client.state(),
            b.client.state(),
            a.prints.iter().rev().take(5).collect::<Vec<_>>(),
            b.prints.iter().rev().take(5).collect::<Vec<_>>(),
            a.decode.summary(),
            b.decode.summary()
        );
        a.frame();
        b.frame();
    }
}

/// Both sessions join their loadout's team / class and spawn, frame by frame together.
pub fn join_pair(
    a: &mut LiveSession,
    la: Loadout,
    b: &mut LiveSession,
    lb: Loadout,
    timeout: Duration,
) {
    let mut last_sent: [Option<Instant>; 2] = [None, None];
    for (s, l) in [(&mut *a, la), (&mut *b, lb)] {
        s.loadout = l;
        s.input = Input::default();
        s.scenario = "spawn".to_owned();
    }
    let team_cmd = |s: &LiveSession, l: Loadout| {
        let game = s.runtime.game_profile();
        format!(
            "team {} {} {} {}",
            l.team,
            l.class,
            game.weapon_to_wire(i32::from(l.primary)),
            game.weapon_to_wire(i32::from(l.secondary))
        )
    };
    let spawned = |s: &LiveSession, l: Loadout| {
        let want = if l.team == "r" { 1 } else { 2 };
        s.latest.as_ref().is_some_and(|snap| {
            is_spawned(&snap.player_state)
                && i32::from(snap.player_state.persistant[PERS_TEAM]) == want
        })
    };
    let deadline = Instant::now() + timeout;
    while !(spawned(a, la) && spawned(b, lb)) {
        assert!(
            Instant::now() < deadline,
            "[{} + {}] no spawn within {timeout:?}; prints {:?} / {:?}",
            a.opts.name,
            b.opts.name,
            a.prints.iter().rev().take(5).collect::<Vec<_>>(),
            b.prints.iter().rev().take(5).collect::<Vec<_>>()
        );
        for (i, (s, l)) in [(&mut *a, la), (&mut *b, lb)].into_iter().enumerate() {
            if !spawned(s, l)
                && s.client.state() == ConnectionState::Active
                && last_sent[i].is_none_or(|t| t.elapsed() > Duration::from_secs(3))
            {
                let cmd = team_cmd(s, l);
                s.command(&cmd);
                last_sent[i] = Some(Instant::now());
            }
        }
        a.frame();
        b.frame();
    }
    for s in [&mut *a, &mut *b] {
        let ps = &s.latest.as_ref().expect("spawned snapshot").player_state;
        s.weapon = u8::try_from(ps.weapon).unwrap_or(0);
        s.settle(SETTLE_MS);
    }
    run_pair_for(a, b, 700);
}

/// A brush mover to ride: the goldrush tank when present, else the largest standable
/// `script_mover` / `func_door` / `func_plat` / lift brush model. `(inline model, a free spot
/// above its spawn pose)`; the spawn pose only brings the mover into the PVS, scripts usually
/// move it at map start (the tank sits on its spline).
pub fn find_mover(bsp: Option<&BspMap>, clipmap: &ClipMap) -> Option<(i32, Vec3)> {
    let bsp = bsp?;
    let mut candidates: Vec<(i32, f32, i32, Vec3)> = Vec::new();
    for e in &bsp.entities {
        let class = e.classname().unwrap_or_default();
        if !matches!(
            class,
            "script_mover" | "func_door" | "func_plat" | "func_elevator" | "func_train"
        ) {
            continue;
        }
        let Some(model) = e
            .get("model")
            .and_then(|m| m.strip_prefix('*'))
            .and_then(|n| n.parse::<i32>().ok())
        else {
            continue;
        };
        let Some(bmodel) = usize::try_from(model).ok().and_then(|m| bsp.models.get(m)) else {
            continue;
        };
        // Inline model bounds are relative to the origin brush (`0 0 0` without one).
        let origin = e.origin().unwrap_or(Vec3::ZERO);
        let (mins, maxs) = (bmodel.mins + origin, bmodel.maxs + origin);
        let size = maxs - mins;
        if size.x < 48.0 || size.y < 48.0 {
            continue;
        }
        let name = e.get("scriptname").unwrap_or_default();
        let priority = i32::from(name.eq_ignore_ascii_case("tank"));
        let center = (mins + maxs) * 0.5;
        let spot = (0..8)
            .map(|k| Vec3::new(center.x, center.y, maxs.z + 40.0 + 64.0 * k as f32))
            .find(|p| free_at(clipmap, *p));
        if env_flag("ETGOLD_LIVE_MOVER_DEBUG") {
            eprintln!(
                "[live] mover candidate {class} scriptname={name:?} *{model} {mins:?}..{maxs:?} \
                 spot={spot:?}"
            );
        }
        if let Some(spot) = spot {
            candidates.push((priority, size.x * size.y, model, spot));
        }
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.total_cmp(&a.1)));
    candidates.first().map(|&(_, _, model, spot)| (model, spot))
}

/// A free `setviewpos` target just above inline model `model` at its current snapshot pose.
fn mover_top(
    bsp: &BspMap,
    snap: &Snapshot,
    model: i32,
    clipmap: &ClipMap,
    splines: &etgold_cgame::SplinePaths,
) -> Option<Vec3> {
    let ent = snap
        .entities
        .iter()
        .find(|s| s.modelindex == model && s.solid == SOLID_BMODEL)?;
    let bmodel = bsp.models.get(usize::try_from(model).ok()?)?;
    let origin = etgold_cgame::interp::entity_origin_at(ent, snap.server_time, splines);
    let (mins, maxs) = (bmodel.mins + origin, bmodel.maxs + origin);
    let center = (mins + maxs) * 0.5;
    (0..4)
        .map(|k| Vec3::new(center.x, center.y, maxs.z + 30.0 + 16.0 * k as f32))
        .find(|p| free_at(clipmap, *p))
}

/// Impairment counters of a [`NetsimProxy`].
#[derive(Debug, Default, Clone, Copy)]
pub struct ProxyStats {
    pub forwarded: u64,
    pub dropped: u64,
    pub reordered: u64,
    /// Server -> client fragments delivered before an earlier fragment of the same message.
    pub fragments_reordered: u64,
}

/// How a [`NetsimProxy`] delivers the server -> client fragments of one netchan message.
///
/// Q3 / ET netchan drops any packet whose sequence is not newer than the last one accepted and
/// cannot reassemble fragments that arrive out of order, so a fragmented message (the
/// gamestate) is only deliverable if nothing overtakes its fragments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FragmentOrder {
    /// Fragments share one jitter draw, queue FIFO behind everything already scheduled and
    /// nothing overtakes them; independent single-datagram messages (snapshots) still reorder.
    Preserve,
    /// The fragments of the first `n` fragmented messages are delivered in reverse order (the
    /// client must drop them without delivering a corrupt message and recover through the
    /// server's dropped-gamestate retransmission); later ones are preserved.
    ReverseFirst(usize),
    /// Every fragment gets its own jitter draw and no ordering barrier: fragments reorder
    /// freely, which can leave a large message undeliverable.
    Jitter,
}

/// [`NetsimProxy`] impairments.
#[derive(Debug, Clone, Copy)]
pub struct NetsimConfig {
    /// Loss percentage in each direction.
    pub loss_percent: u32,
    /// Base one-way latency.
    pub base: Duration,
    /// Maximum extra random latency (reorders packets).
    pub jitter: Duration,
    /// Loss / jitter RNG seed.
    pub seed: u64,
    /// Server -> client fragment handling.
    pub fragment_order: FragmentOrder,
}

/// Bidirectional UDP proxy between the client and `etlded` applying `netsim::PacketSimulator`
/// loss plus latency with random jitter (which reorders packets).
pub struct NetsimProxy {
    /// Address the client connects to.
    pub addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<ProxyStats>>,
}

type Queue = BinaryHeap<Reverse<(Instant, u64, Vec<u8>)>>;

/// `(sequence header, fragment_start, fragment_length)` of a server -> client netchan
/// fragment (`FRAGMENT_BIT` set, not connectionless); `None` for anything else.
fn fragment_header(datagram: &[u8]) -> Option<(i32, u16, u16)> {
    let b = datagram.get(..8)?;
    let header = i32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    if header == -1 || header >= 0 {
        return None;
    }
    Some((
        header,
        u16::from_le_bytes([b[4], b[5]]),
        u16::from_le_bytes([b[6], b[7]]),
    ))
}

/// Downstream ordering constraints of [`FragmentOrder::Preserve`].
#[derive(Default)]
struct DownOrder {
    /// Latest scheduled downstream delivery.
    last_due: Option<Instant>,
    /// Latest scheduled netchan fragment: nothing may overtake it.
    frag_barrier: Option<Instant>,
}

impl DownOrder {
    /// Delivery time of a datagram drawn for `due`: never before the last fragment, and a
    /// fragment never before anything already scheduled.
    fn due(&mut self, mut due: Instant, fragment: bool) -> Instant {
        if let Some(barrier) = self.frag_barrier {
            due = due.max(barrier);
        }
        if fragment {
            if let Some(last) = self.last_due {
                due = due.max(last);
            }
            self.frag_barrier = Some(due);
        }
        self.last_due = Some(self.last_due.map_or(due, |l| l.max(due)));
        due
    }
}

impl NetsimProxy {
    /// Start proxying to `server`, keeping netchan fragments in order
    /// ([`FragmentOrder::Preserve`]).
    pub fn start(
        server: SocketAddr,
        loss_percent: u32,
        base: Duration,
        jitter: Duration,
        seed: u64,
    ) -> Self {
        Self::start_with(
            server,
            NetsimConfig {
                loss_percent,
                base,
                jitter,
                seed,
                fragment_order: FragmentOrder::Preserve,
            },
        )
    }

    /// Start proxying to `server` with `cfg`.
    pub fn start_with(server: SocketAddr, cfg: NetsimConfig) -> Self {
        let NetsimConfig {
            loss_percent,
            base,
            jitter,
            seed,
            fragment_order,
        } = cfg;
        let front = UdpSocket::bind("127.0.0.1:0").expect("bind proxy front");
        let back = UdpSocket::bind("127.0.0.1:0").expect("bind proxy back");
        front.set_nonblocking(true).expect("nonblocking");
        back.set_nonblocking(true).expect("nonblocking");
        let addr = front.local_addr().expect("proxy addr");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            let mut stats = ProxyStats::default();
            let mut up = PacketSimulator::with_seed(loss_percent, Duration::ZERO, seed);
            let mut down =
                PacketSimulator::with_seed(loss_percent, Duration::ZERO, seed ^ 0x9e37_79b9);
            let mut rng = seed | 1;
            let mut jitter_ms = move || {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                let j = u64::try_from(jitter.as_millis()).unwrap_or(0);
                if j == 0 { 0 } else { rng % (j + 1) }
            };
            let mut to_server: Queue = BinaryHeap::new();
            let mut to_client: Queue = BinaryHeap::new();
            let (mut seq, mut last_up, mut last_down) = (0u64, 0u64, 0u64);
            let mut order = DownOrder::default();
            // `FragmentOrder::ReverseFirst`: messages still to reverse and the held fragments of
            // the one being reversed.
            let mut reverse_left = match fragment_order {
                FragmentOrder::ReverseFirst(n) => n,
                FragmentOrder::Preserve | FragmentOrder::Jitter => 0,
            };
            let mut held: Vec<Vec<u8>> = Vec::new();
            // Last delivered fragment `(sequence header, fragment_start)`.
            let mut last_fragment: Option<(i32, u16)> = None;
            let mut client: Option<SocketAddr> = None;
            let mut buf = vec![0u8; 65_536];
            while !stop_flag.load(Ordering::Relaxed) {
                let now = Instant::now();
                // One jitter draw per direction per poll: datagrams that arrive back to back
                // (the fragments of one large netchan message such as the gamestate) keep
                // their order. Q3 netchan cannot reassemble reordered fragments, so per-datagram
                // jitter made the gamestate undeliverable (stuck in CA_CONNECTED while ~1000
                // single-datagram snapshots got through); separate messages still reorder.
                let up_jitter = Duration::from_millis(jitter_ms());
                let down_jitter = Duration::from_millis(jitter_ms());
                while let Ok((n, from)) = front.recv_from(&mut buf) {
                    client = Some(from);
                    if up.submit(&buf[..n], server, now) == SimVerdict::Drop {
                        stats.dropped += 1;
                    } else {
                        seq += 1;
                        let due = now + base + up_jitter;
                        to_server.push(Reverse((due, seq, buf[..n].to_vec())));
                    }
                }
                while let Ok((n, _)) = back.recv_from(&mut buf) {
                    let Some(c) = client else { continue };
                    if down.submit(&buf[..n], c, now) == SimVerdict::Drop {
                        stats.dropped += 1;
                        continue;
                    }
                    let fragment = fragment_header(&buf[..n]);
                    if fragment_order == FragmentOrder::Jitter {
                        // No barrier: every datagram (fragment or not) jitters on its own.
                        seq += 1;
                        let due = now + base + Duration::from_millis(jitter_ms());
                        to_client.push(Reverse((due, seq, buf[..n].to_vec())));
                        continue;
                    }
                    if reverse_left > 0
                        && let Some((header, _, len)) = fragment
                    {
                        // A fragment of a newer message while an older one is still held (its
                        // last fragment was lost): that message is gone, start over.
                        if held
                            .first()
                            .and_then(|h| fragment_header(h))
                            .is_some_and(|(h, ..)| h != header)
                        {
                            held.clear();
                        }
                        held.push(buf[..n].to_vec());
                        if usize::from(len) < etgold_net::FRAGMENT_SIZE {
                            // Last fragment: deliver the whole message back to front.
                            reverse_left -= 1;
                            let due = order.due(now + base + down_jitter, true);
                            for data in held.drain(..).rev() {
                                seq += 1;
                                to_client.push(Reverse((due, seq, data)));
                            }
                        }
                        continue;
                    }
                    seq += 1;
                    let due = order.due(now + base + down_jitter, fragment.is_some());
                    to_client.push(Reverse((due, seq, buf[..n].to_vec())));
                }
                while to_server
                    .peek()
                    .is_some_and(|Reverse((due, _, _))| *due <= now)
                {
                    let Reverse((_, s, data)) = to_server.pop().expect("peeked");
                    if s < last_up {
                        stats.reordered += 1;
                    }
                    last_up = last_up.max(s);
                    let _ = back.send_to(&data, server);
                    stats.forwarded += 1;
                }
                if let Some(c) = client {
                    while to_client
                        .peek()
                        .is_some_and(|Reverse((due, _, _))| *due <= now)
                    {
                        let Reverse((_, s, data)) = to_client.pop().expect("peeked");
                        if s < last_down {
                            stats.reordered += 1;
                        }
                        last_down = last_down.max(s);
                        if let Some((header, start, _)) = fragment_header(&data) {
                            if last_fragment.is_some_and(|(h, st)| h == header && start < st) {
                                stats.fragments_reordered += 1;
                            }
                            last_fragment = Some((header, start));
                        }
                        let _ = front.send_to(&data, c);
                        stats.forwarded += 1;
                    }
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            stats
        });
        Self {
            addr,
            stop,
            handle: Some(handle),
        }
    }

    /// Stop the proxy and return its counters.
    pub fn finish(mut self) -> ProxyStats {
        self.stop.store(true, Ordering::Relaxed);
        self.handle
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_default()
    }
}

impl Drop for NetsimProxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}
