//! Diagnostics commands and the opt-in update check (#101), after ET:Legacy
//! `src/qcommon/common.c` (`Com_VersionInfo_f`, `com_updateavailable`), `qcommon/update.c` and
//! `src/client/cl_main.c` (`CL_OpenHomePath_f`).
//!
//! - `versionInfo` prints the client version, the protocol it masks as, the build profile and
//!   the GPU adapter.
//! - `open_homepath` opens `fs_homepath` in the system file manager.
//! - Update check: **off by default**. With `com_updatecheck 1` (or the `update` command) the
//!   release feed at `com_updatefeed` is fetched once on a background thread. The feed is a
//!   small text file of `key value` lines published next to the signed release artifacts
//!   (`docs/release-signing.md`):
//!
//!   ```text
//!   version 0.2.0
//!   url https://example.org/etgold/releases/v0.2.0
//!   ```
//!
//!   A newer `version` sets `com_updateavailable` and shows a main-menu banner. Nothing is
//!   downloaded: the banner only offers to open the release page, where the signed packages and
//!   `SHA256SUMS.txt` / `checksums.asc` can be verified.

use std::cmp::Ordering;
use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use bevy::prelude::*;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};
use etgold_cvar::{CmdArgs, CvarFlags, CvarRegistry};
use tracing::{info, warn};

use crate::cmd::{CmdContext, CmdSystems, CommandRegistry, LocalCommandEvent};
use crate::config::ConfigState;
use crate::i18n::{tr, tr_fmt};
use crate::ui::theme::egui_colors;
use crate::ui::{ConsoleState, CvarStore, UiScreen};

/// This build's version (`Cargo.toml`).
pub const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Default release update feed URL published alongside signed tagged releases (#136).
/// Never contacted unless the user explicitly enables `com_updatecheck 1` or runs `update`.
pub const DEFAULT_UPDATE_FEED_URL: &str =
    "http://gitea.example.invalid:3030/krazyjakee/etgold/releases/download/latest/etgold-update.txt";
/// Largest accepted feed body.
pub const MAX_FEED_BYTES: u64 = 64 * 1024;
/// Feed request timeout.
pub const FEED_TIMEOUT: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------------------------------------
// versionInfo / open_homepath
// ---------------------------------------------------------------------------------------------

/// `Com_VersionInfo_f` output.
#[must_use]
pub fn version_info_lines(gpu: Option<&str>) -> Vec<String> {
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    vec![
        format!("Client: {}", crate::crash::version_string()),
        format!(
            "Masked as: ET 2.60b linux-i386 (protocol {})",
            etgold_net::protocol::PROTOCOL_VERSION
        ),
        format!("Built: {profile} profile"),
        format!("GPU: {}", gpu.unwrap_or("unknown")),
    ]
}

/// The program and arguments that open `target` (a folder or URL) with the desktop's handler.
#[must_use]
pub fn opener_command(target: &str) -> (&'static str, Vec<String>) {
    if cfg!(target_os = "windows") {
        ("explorer", vec![target.to_owned()])
    } else if cfg!(target_os = "macos") {
        ("open", vec![target.to_owned()])
    } else {
        ("xdg-open", vec![target.to_owned()])
    }
}

/// Opens a folder or URL with the system handler (file manager / browser).
pub fn open_external(target: &str) -> std::io::Result<()> {
    let (program, args) = opener_command(target);
    std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
}

fn cmd_version_info(ctx: &mut CmdContext<'_>, _args: &CmdArgs) {
    let gpu = crate::crash::context().gpu;
    for line in version_info_lines(gpu.as_deref()) {
        ctx.print(line);
    }
}

fn cmd_open_homepath(ctx: &mut CmdContext<'_>, _args: &CmdArgs) {
    let Some(home) = ctx
        .cvars
        .get_str("fs_homepath")
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .map(str::to_owned)
    else {
        ctx.print("^1open_homepath: fs_homepath is not set");
        return;
    };
    if let Err(err) = std::fs::create_dir_all(&home).and_then(|()| open_external(&home)) {
        ctx.print(format!("^1open_homepath: couldn't open {home}: {err}"));
    } else {
        ctx.print(format!("Opening {home}"));
    }
}

fn cmd_dispatch_local(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    ctx.dispatched.push(args.clone());
}

/// Adds `versionInfo`, `open_homepath` and `update`.
pub fn register_diagnostics_commands(reg: &mut CommandRegistry) {
    reg.add(
        "versionInfo",
        "Prints the client version, build and GPU information.",
        cmd_version_info,
    );
    reg.add(
        "open_homepath",
        "Opens the home path in the system file manager.",
        cmd_open_homepath,
    );
    reg.add(
        "update",
        "Checks the release feed (com_updatefeed) for a newer version.",
        cmd_dispatch_local,
    );
}

/// Registers `com_updatecheck`, `com_updatefeed` and `com_updateavailable`.
pub fn register_update_cvars(reg: &mut CvarRegistry) {
    let _ = reg.register("com_updatecheck", "0", CvarFlags::ARCHIVE);
    let _ = reg.register(
        "com_updatefeed",
        DEFAULT_UPDATE_FEED_URL,
        CvarFlags::ARCHIVE,
    );
    let _ = reg.register("com_updateavailable", "", CvarFlags::ROM);
}

// ---------------------------------------------------------------------------------------------
// Versions and the feed
// ---------------------------------------------------------------------------------------------

/// A `major.minor.patch[-pre]` version (a leading `v` and `+build` metadata are ignored).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    /// Numeric components, missing ones are `0`.
    pub numbers: [u64; 3],
    /// Pre-release tag (`rc1`), sorts before the release.
    pub pre: Option<String>,
}

impl Version {
    /// Parses `0.2`, `v1.2.3`, `1.2.3-rc.1+abc`.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        let raw = raw.strip_prefix(['v', 'V']).unwrap_or(raw);
        let raw = raw.split('+').next().unwrap_or(raw);
        let (core, pre) = match raw.split_once('-') {
            Some((core, pre)) if !pre.is_empty() => (core, Some(pre.to_owned())),
            _ => (raw, None),
        };
        let mut numbers = [0u64; 3];
        let parts: Vec<&str> = core.split('.').collect();
        if parts.is_empty() || parts.len() > 3 {
            return None;
        }
        for (slot, part) in numbers.iter_mut().zip(&parts) {
            *slot = part.parse().ok()?;
        }
        Some(Self { numbers, pre })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.numbers
            .cmp(&other.numbers)
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => a.cmp(b),
            })
    }
}

/// Whether `candidate` is a strictly newer version than `current`.
#[must_use]
pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (Version::parse(candidate), Version::parse(current)) {
        (Some(c), Some(cur)) => c > cur,
        _ => false,
    }
}

/// A parsed release feed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReleaseFeed {
    /// Latest release version.
    pub version: String,
    /// Release page (where the signed downloads live).
    pub url: Option<String>,
}

/// Parses `key value` / `key=value` / `key: value` lines (`#` comments).
#[must_use]
pub fn parse_feed(text: &str) -> Option<ReleaseFeed> {
    let mut feed = ReleaseFeed::default();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line
            .split_once(['=', ':', ' ', '\t'])
            .map(|(k, v)| (k.trim(), v.trim_start_matches(['=', ':', ' ', '\t']).trim()))
        else {
            continue;
        };
        match key.to_ascii_lowercase().as_str() {
            "version" => feed.version = value.to_owned(),
            "url" if value.starts_with("https://") || value.starts_with("http://") => {
                feed.url = Some(value.to_owned());
            }
            _ => {}
        }
    }
    Version::parse(&feed.version).map(|_| feed)
}

/// Fetches the feed body (background thread only).
fn fetch_feed(url: &str) -> Result<String, String> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("com_updatefeed must be an http(s) URL".to_owned());
    }
    let user_agent = format!("ETGold/{CLIENT_VERSION}");
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(FEED_TIMEOUT))
        .user_agent(user_agent.as_str())
        .build();
    let agent = ureq::Agent::new_with_config(config);
    let mut response = agent.get(url).call().map_err(|e| e.to_string())?;
    response
        .body_mut()
        .with_config()
        .limit(MAX_FEED_BYTES)
        .read_to_string()
        .map_err(|e| e.to_string())
}

/// Outcome of one check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateResult {
    /// A newer release exists.
    Available(ReleaseFeed),
    /// The feed's version is not newer.
    UpToDate(String),
    /// The fetch or parse failed.
    Failed(String),
}

/// Classifies a fetched feed against `current`.
#[must_use]
pub fn evaluate_feed(body: Result<String, String>, current: &str) -> UpdateResult {
    match body {
        Err(err) => UpdateResult::Failed(err),
        Ok(text) => match parse_feed(&text) {
            None => UpdateResult::Failed("the release feed has no valid version".to_owned()),
            Some(feed) if is_newer(&feed.version, current) => UpdateResult::Available(feed),
            Some(feed) => UpdateResult::UpToDate(feed.version),
        },
    }
}

// ---------------------------------------------------------------------------------------------
// Bevy
// ---------------------------------------------------------------------------------------------

/// Update-check state.
#[derive(Resource, Default)]
pub struct UpdateCheckState {
    /// The automatic check ran (or was skipped) this session.
    pub auto_done: bool,
    pending: Option<Mutex<Receiver<UpdateResult>>>,
    /// Newer release found by the last check.
    pub available: Option<ReleaseFeed>,
    /// The banner was dismissed.
    pub dismissed: bool,
}

impl UpdateCheckState {
    /// Whether a check is running.
    #[must_use]
    pub fn is_checking(&self) -> bool {
        self.pending.is_some()
    }

    fn start(&mut self, url: String) {
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("etgold-update-check".to_owned())
            .spawn(move || {
                let _ = tx.send(evaluate_feed(fetch_feed(&url), CLIENT_VERSION));
            });
        match spawned {
            Ok(_) => self.pending = Some(Mutex::new(rx)),
            Err(err) => warn!("update check: couldn't start: {err}"),
        }
    }
}

/// `versionInfo`, `open_homepath`, `update` and the update banner.
pub struct EtDiagnosticsPlugin;

impl Plugin for EtDiagnosticsPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<UpdateCheckState>()
            .add_systems(Startup, register_diagnostics_system)
            .add_systems(
                Update,
                (
                    update_command_system.after(CmdSystems::Execute),
                    auto_update_check_system,
                    poll_update_check_system,
                ),
            )
            .add_systems(EguiPrimaryContextPass, render_update_banner_system);
    }
}

fn register_diagnostics_system(
    registry: Option<ResMut<CommandRegistry>>,
    mut cvars: ResMut<CvarStore>,
) {
    if let Some(mut registry) = registry {
        register_diagnostics_commands(&mut registry);
    }
    register_update_cvars(&mut cvars.0);
}

fn feed_url(cvars: &CvarRegistry) -> Option<String> {
    cvars
        .get_str("com_updatefeed")
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(str::to_owned)
}

fn update_command_system(
    mut local: MessageReader<LocalCommandEvent>,
    cvars: Res<CvarStore>,
    mut state: ResMut<UpdateCheckState>,
    mut console: ResMut<ConsoleState>,
) {
    for ev in local.read() {
        if ev.name() != "update" {
            continue;
        }
        if state.is_checking() {
            console.push_line("update: a check is already running");
        } else if let Some(url) = feed_url(&cvars.0) {
            console.push_line(format!("update: checking {url}"));
            state.dismissed = false;
            state.start(url);
        } else {
            console.push_line("^3update: set com_updatefeed to the release feed URL first");
        }
    }
}

/// Runs the automatic check once after the configs ran, only with `com_updatecheck 1`.
fn auto_update_check_system(
    config: Res<ConfigState>,
    cvars: Res<CvarStore>,
    mut state: ResMut<UpdateCheckState>,
) {
    if state.auto_done || !config.is_loaded() {
        return;
    }
    state.auto_done = true;
    if !cvars.0.get_bool("com_updatecheck").unwrap_or(false) || state.is_checking() {
        return;
    }
    match feed_url(&cvars.0) {
        Some(url) => state.start(url),
        None => warn!("com_updatecheck is set but com_updatefeed is empty"),
    }
}

fn poll_update_check_system(
    mut state: ResMut<UpdateCheckState>,
    mut cvars: ResMut<CvarStore>,
    mut console: ResMut<ConsoleState>,
) {
    let result = match state
        .pending
        .as_ref()
        .map(|rx| rx.lock().map(|rx| rx.try_recv()))
    {
        Some(Ok(Ok(result))) => result,
        Some(Ok(Err(TryRecvError::Empty))) => return,
        Some(_) => UpdateResult::Failed("the update check thread stopped".to_owned()),
        None => return,
    };
    state.pending = None;
    match result {
        UpdateResult::Available(feed) => {
            info!(version = %feed.version, "update available");
            console.push_line(format!(
                "^2A new version is available: ETGold {} (you are running {CLIENT_VERSION})",
                feed.version
            ));
            let _ = cvars.0.force_set("com_updateavailable", &feed.version);
            state.available = Some(feed);
        }
        UpdateResult::UpToDate(version) => {
            console.push_line(format!(
                "update: ETGold {CLIENT_VERSION} is up to date ({version})"
            ));
            let _ = cvars.0.force_set("com_updateavailable", "");
            state.available = None;
        }
        UpdateResult::Failed(err) => console.push_line(format!("^3update: check failed: {err}")),
    }
}

/// Main-menu notice for a newer release.
fn render_update_banner_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    mut state: ResMut<UpdateCheckState>,
) {
    if *screen.get() != UiScreen::MainMenu || state.dismissed {
        return;
    }
    let Some(feed) = state.available.clone() else {
        return;
    };
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let mut dismiss = false;
    egui::Area::new(egui::Id::new("etgold_update_banner"))
        .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 12.0))
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            egui::Frame::window(ui.style()).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(tr("UPDATE AVAILABLE"))
                            .strong()
                            .color(egui_colors::ACCENT_GOLD),
                    );
                    ui.label(tr_fmt(
                        "ETGold %s is available (you are running %s).",
                        &[feed.version.as_str(), CLIENT_VERSION],
                    ));
                    if let Some(url) = &feed.url
                        && ui.button(tr("Open release page")).clicked()
                        && let Err(err) = open_external(url)
                    {
                        warn!("couldn't open {url}: {err}");
                    }
                    if ui.button(tr("Dismiss")).clicked() {
                        dismiss = true;
                    }
                });
            });
        });
    if dismiss {
        state.dismissed = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_info_text() {
        let lines = version_info_lines(Some("GeForce (Vulkan)"));
        assert_eq!(lines.len(), 4);
        assert!(lines[0].starts_with(&format!("Client: ETGold {CLIENT_VERSION} ")));
        assert_eq!(lines[1], "Masked as: ET 2.60b linux-i386 (protocol 84)");
        assert!(lines[2].starts_with("Built: "));
        assert_eq!(lines[3], "GPU: GeForce (Vulkan)");
        assert_eq!(version_info_lines(None)[3], "GPU: unknown");
        let (_, args) = opener_command("/home/p/.etgold");
        assert_eq!(args, vec!["/home/p/.etgold"]);
    }

    #[test]
    fn version_comparison() {
        assert!(is_newer("0.2.0", "0.1.0"));
        assert!(is_newer("v1.0", "0.9.9"));
        assert!(is_newer("0.1.10", "0.1.9"), "numeric, not lexical");
        assert!(
            is_newer("1.0.0", "1.0.0-rc2"),
            "release beats its pre-release"
        );
        assert!(is_newer("1.0.0-rc2", "1.0.0-rc1"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.1.0+build5", "0.1.0"));
        assert!(!is_newer("0.0.9", "0.1.0"));
        assert!(!is_newer("garbage", "0.1.0"));
        assert!(!is_newer("1.2.3.4", "0.1.0"));
        assert_eq!(Version::parse("2").map(|v| v.numbers), Some([2, 0, 0]));
    }

    #[test]
    fn feed_parsing_and_evaluation() {
        let text = "# ETGold releases\nversion 0.2.0\nurl = https://example.org/r/0.2.0\n\
                    sha256: abc\n";
        let feed = parse_feed(text).unwrap();
        assert_eq!(feed.version, "0.2.0");
        assert_eq!(feed.url.as_deref(), Some("https://example.org/r/0.2.0"));
        assert_eq!(
            parse_feed("url: javascript:alert(1)\nversion: 1.0")
                .unwrap()
                .url,
            None
        );
        assert!(
            parse_feed("url https://x\n").is_none(),
            "a version is required"
        );

        assert_eq!(
            evaluate_feed(Ok(text.to_owned()), "0.1.0"),
            UpdateResult::Available(feed)
        );
        assert_eq!(
            evaluate_feed(Ok("version 0.1.0".to_owned()), "0.1.0"),
            UpdateResult::UpToDate("0.1.0".to_owned())
        );
        assert!(matches!(
            evaluate_feed(Err("timeout".to_owned()), "0.1.0"),
            UpdateResult::Failed(e) if e == "timeout"
        ));
        assert!(matches!(
            evaluate_feed(Ok("<html>".to_owned()), "0.1.0"),
            UpdateResult::Failed(_)
        ));
        // Non-http URLs never reach the network.
        assert!(fetch_feed("file:///etc/passwd").is_err());
    }
}
