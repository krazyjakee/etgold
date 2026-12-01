//! Live-test gating and `etlded` / vanilla server lifecycle (incl. synthetic pure paks).

use super::*;

pub(super) fn env_flag(name: &str) -> bool {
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
