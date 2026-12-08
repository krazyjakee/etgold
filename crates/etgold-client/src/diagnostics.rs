//! Diagnostics commands and the in-app updater (#101, #171), after ET:Legacy
//! `src/qcommon/common.c` (`Com_VersionInfo_f`, `com_updateavailable`), `qcommon/update.c` and
//! `src/client/cl_main.c` (`CL_OpenHomePath_f`).
//!
//! - `versionInfo` prints the client version, the protocol it masks as, the build profile and
//!   the GPU adapter.
//! - `open_homepath` opens `fs_homepath` in the system file manager.
//! - Updates (`etgold-update`): **off by default**. With `com_updatecheck 1` (once, after the
//!   configs ran) or the `update` command, the GitHub Releases repository named by
//!   `com_updatefeed` (default [`DEFAULT_REPOSITORY_URL`]) is asked for its newest release on a
//!   background thread via the rate-limit-free `releases/latest` redirect. A newer release sets
//!   `com_updateavailable` and shows the main-menu update button (`ui/update.rs`), whose dialog
//!   downloads it, verifies it against the release's `SHA256SUMS.txt` and installs it (in place,
//!   or through the Windows installer), or links to the release page for manual installs.
//! - Session safety: nothing is downloaded, applied or prompted while connecting to or playing on
//!   a server; a running download is cancelled when a match starts. `fs_homepath` (configs,
//!   profiles, `.pk3` assets) is never touched by an update.
//! - Render workload counters live in [`render_workload`].

use bevy::prelude::*;
use etgold_cvar::{CmdArgs, CvarFlags, CvarRegistry};
use etgold_update::{Install, Phase, Releases, Updater};
use tracing::{info, warn};

use crate::cmd::{CmdContext, CmdSystems, CommandRegistry, LocalCommandEvent};
use crate::config::ConfigState;
use crate::ui::{ConsoleState, CvarStore, UiScreen};

pub use etgold_update::DEFAULT_REPOSITORY_URL;

mod render_workload;

use render_workload::RenderWorkloadPlugin;
pub use render_workload::{RenderWorkload, RenderWorkloadStats};

/// This build's version (`Cargo.toml`).
pub const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Set (to anything but `0`) to disable the automatic check and startup cleanup, e.g. in
/// automated headless runs and CI.
pub const NO_UPDATE_ENV: &str = "ETGOLD_NO_UPDATE";

/// `Com_VersionInfo_f` base output lines.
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

fn format_active_preset_label(raw: Option<&str>) -> String {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return "ET Gold".to_owned();
    };
    match raw.to_ascii_lowercase().as_str() {
        "etgold" | "et_gold" | "et-gold" | "et gold" | "ultra" | "enhanced" => "ET Gold".to_owned(),
        "classic" | "competitive" => "Classic".to_owned(),
        "custom" => "Custom".to_owned(),
        _ => raw.to_owned(),
    }
}

/// Extended `Com_VersionInfo_f` output including detected GPU backend, hardware tier, and active
/// graphics preset (`#17`).
#[must_use]
pub fn version_info_lines_with_hardware(
    gpu: Option<&str>,
    hardware: Option<&crate::hardware_profile::HardwareVersionSummary>,
    active_preset: Option<&str>,
) -> Vec<String> {
    let effective_gpu = gpu.or_else(|| hardware.map(|h| h.adapter.as_str()));
    let mut lines = version_info_lines(effective_gpu);
    if let Some(hw) = hardware {
        let backend_part = if hw.backend.is_empty() {
            String::new()
        } else {
            format!(" [{}]", hw.backend)
        };
        lines.push(format!(
            "Hardware Tier: {}{} — {}",
            hw.tier.label(),
            backend_part,
            hw.recommendation_summary
        ));
    } else {
        lines.push("Hardware Tier: unknown".to_owned());
    }
    lines.push(format!(
        "Graphics Preset: {}",
        format_active_preset_label(active_preset)
    ));
    lines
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
    let hardware = crate::hardware_profile::latest_version_summary();
    let lines = version_info_lines_with_hardware(
        gpu.as_deref(),
        hardware.as_ref(),
        ctx.cvars.get_str("r_visualPreset"),
    );
    for line in lines {
        ctx.print(line);
    }
}

fn cmd_open_homepath(ctx: &mut CmdContext<'_>, _args: &CmdArgs) {
    let Some(home) = ctx
        .vfs
        .map(|v| v.config().home_path.display().to_string())
        .filter(|h| !h.trim().is_empty())
        .or_else(|| {
            ctx.cvars
                .get_str("fs_homepath")
                .map(str::trim)
                .filter(|h| !h.is_empty())
                .map(str::to_owned)
        })
    else {
        ctx.print("^1open_homepath: fs_homepath is not set");
        return;
    };
    if cfg!(target_os = "macos")
        && std::path::Path::new(&home)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("app"))
    {
        ctx.print("^1open_homepath: refusing to open macOS application bundle");
        return;
    }
    if let Err(err) = std::fs::create_dir_all(&home).and_then(|()| open_external(&home)) {
        ctx.print(format!("^1open_homepath: couldn't open {home}: {err}"));
    } else {
        ctx.print(format!("Opening {home}"));
    }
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
    reg.add_local(
        "update",
        "Checks the release repository (com_updatefeed) for a newer ETGold version.",
    );
}

/// Registers `com_updatecheck`, `com_updatefeed` and `com_updateavailable`.
pub fn register_update_cvars(reg: &mut CvarRegistry) {
    let _ = reg.register(
        "com_updatecheck",
        "0",
        CvarFlags::ARCHIVE | CvarFlags::PROTECTED,
    );
    // `INIT | PROTECTED` (never archived) so configs, console scripts, and settings imports
    // cannot hijack the self-updater repository URL; only CLI `+set com_updatefeed` may override.
    let _ = reg.register(
        "com_updatefeed",
        DEFAULT_REPOSITORY_URL,
        CvarFlags::INIT | CvarFlags::PROTECTED,
    );
    let _ = reg.register("com_updateavailable", "", CvarFlags::ROM);
}

/// The release repository `com_updatefeed` names: a repository URL
/// (`https://github.com/owner/repo`, a Gitea rehearsal host or a local test server). Empty
/// values and the retired `etgold-update.txt` feed URLs (#136) mean the canonical repository;
/// `.../releases/...` URLs are trimmed to their repository.
pub fn releases_from_feed(value: &str) -> Result<Releases, String> {
    let value = value.trim().trim_end_matches('/');
    if value.is_empty() || value.ends_with(".txt") {
        return Ok(Releases::github(CLIENT_VERSION));
    }
    let base = value
        .split_once("/releases/")
        .map_or(value, |(base, _)| base);
    let base = base.strip_suffix("/releases").unwrap_or(base);
    Releases::from_url(base, CLIENT_VERSION).map_err(|err| format!("com_updatefeed: {err}"))
}

/// Set (to anything but `0`) to let `com_updatefeed` name a release repository other than
/// [`DEFAULT_REPOSITORY_URL`] (forks, Gitea rehearsals, local test servers). Without it a
/// custom feed is ignored, so config text alone can never redirect self-updates.
pub const CUSTOM_UPDATE_FEED_ENV: &str = "ETGOLD_ALLOW_CUSTOM_UPDATE_FEED";

/// Whether [`CUSTOM_UPDATE_FEED_ENV`] opts in to a non-canonical `com_updatefeed` (always in unit
/// tests, which rehearse updates against local servers).
#[must_use]
pub fn custom_update_feed_allowed() -> bool {
    cfg!(test)
        || std::env::var_os(CUSTOM_UPDATE_FEED_ENV).is_some_and(|v| !v.is_empty() && v != "0")
}

/// Whether the automatic check and startup cleanup may run: never in unit tests, and never when
/// [`NO_UPDATE_ENV`] is set (headless automation, CI).
#[must_use]
pub fn automatic_updates_allowed() -> bool {
    !cfg!(test) && std::env::var_os(NO_UPDATE_ENV).is_none_or(|v| v.is_empty() || v == "0")
}

/// Screens on which a server session is active: no update is downloaded or applied there.
#[must_use]
pub fn session_active(screen: UiScreen) -> bool {
    matches!(
        screen,
        UiScreen::Connecting | UiScreen::Downloading | UiScreen::InGame
    )
}

/// The update session: the `etgold-update` worker plus the menu's dialog flags.
#[derive(Resource)]
pub struct UpdateState {
    updater: Updater,
    /// The `com_updatefeed` value the updater was configured from.
    feed: Option<String>,
    /// The automatic check ran (or was skipped) this session.
    pub auto_done: bool,
    /// The last phase reported to the console / `com_updateavailable`.
    last: Phase,
    /// The update dialog is open (main menu only).
    pub dialog_open: bool,
    /// The main-menu update button was dismissed.
    pub dismissed: bool,
}

impl Default for UpdateState {
    fn default() -> Self {
        Self::with_updater(Updater::new(
            Releases::github(CLIENT_VERSION),
            CLIENT_VERSION,
        ))
    }
}

impl UpdateState {
    /// A session around `updater` (tests point it at a local server).
    #[must_use]
    pub fn with_updater(updater: Updater) -> Self {
        Self {
            updater,
            feed: None,
            auto_done: false,
            last: Phase::Idle,
            dialog_open: false,
            dismissed: false,
        }
    }

    /// A copy of the current phase.
    #[must_use]
    pub fn phase(&self) -> Phase {
        self.updater.phase()
    }

    /// The release page for manual installs.
    #[must_use]
    pub fn release_page(&self) -> String {
        self.updater.release_page()
    }

    /// The release repository being checked.
    #[must_use]
    pub fn repository_url(&self) -> String {
        self.updater.releases().repository_url()
    }

    /// Point the updater at `com_updatefeed` when it changed.
    fn sync_feed(&mut self, cvars: &CvarRegistry) -> Result<(), String> {
        let value = cvars
            .get_str("com_updatefeed")
            .unwrap_or_default()
            .trim()
            .to_owned();
        if self.feed.as_deref() == Some(value.as_str()) {
            return Ok(());
        }
        let mut releases = releases_from_feed(&value)?;
        if releases.repository_url() != DEFAULT_REPOSITORY_URL && !custom_update_feed_allowed() {
            // The feed's own SHA256SUMS is the only integrity check on Windows/Linux, so a
            // repository planted in the config (by a hostile cfg or settings import) would be
            // one "Update" click from running its binary.
            tracing::warn!(
                feed = %value,
                "ignoring custom com_updatefeed; set {CUSTOM_UPDATE_FEED_ENV}=1 to allow it"
            );
            releases = Releases::github(CLIENT_VERSION);
        }
        let platform = self.updater.releases().platform();
        self.updater.set_releases(releases.with_platform(platform));
        self.feed = Some(value);
        Ok(())
    }

    /// Look for a newer release in the background. `Ok(false)` while a check or download runs
    /// or an applied update waits for its restart.
    pub fn request_check(&mut self, cvars: &CvarRegistry) -> Result<bool, String> {
        if self.phase().is_busy() {
            return Ok(false);
        }
        self.sync_feed(cvars)?;
        self.dismissed = false;
        Ok(self.updater.check())
    }

    /// Download, verify and apply the offered release. Only from the main menu.
    pub fn start_download(&mut self, screen: UiScreen) -> bool {
        screen == UiScreen::MainMenu && self.updater.download()
    }

    /// Stop a running download.
    pub fn cancel_download(&self) -> bool {
        self.updater.cancel()
    }

    /// Start the updated copy or the verified installer; on `Ok` the caller quits at once.
    /// Only from the main menu.
    pub fn finish(&self, screen: UiScreen) -> Result<(), String> {
        if screen != UiScreen::MainMenu {
            return Err("Updates are applied from the main menu only.".to_owned());
        }
        self.updater.finish()
    }
}

/// Console lines announcing that the update session reached `phase`.
#[must_use]
pub fn phase_console_lines(phase: &Phase, repository: &str, page: &str) -> Vec<String> {
    match phase {
        Phase::Idle | Phase::Checking => Vec::new(),
        Phase::UpToDate(Some(latest)) => vec![format!(
            "update: ETGold {CLIENT_VERSION} is up to date (latest release {latest})"
        )],
        Phase::UpToDate(None) => vec![format!(
            "update: no published ETGold release was found at {repository}"
        )],
        Phase::Unavailable(err) => vec![format!("^3update: check failed: {err}")],
        Phase::Available { version, install } => vec![
            format!(
                "^2A new version is available: ETGold {version} (you are running \
                 {CLIENT_VERSION})"
            ),
            match install {
                Install::Manual(reason) => format!("update: {reason} Release page: {page}"),
                Install::InPlace(_) | Install::Installer { .. } => {
                    "update: open the update dialog from the main menu to install it".to_owned()
                }
            },
        ],
        Phase::Downloading { version, .. } => {
            vec![format!(
                "update: downloading and verifying ETGold {version}..."
            )]
        }
        Phase::ReadyToRestart { version, .. } => vec![format!(
            "^2update: ETGold {version} is installed; restart ETGold to finish"
        )],
        Phase::InstallerReady { version, .. } => vec![format!(
            "^2update: the verified ETGold {version} installer is ready"
        )],
        Phase::Failed {
            version, message, ..
        } => vec![format!(
            "^1update: ETGold {version} could not be installed: {message}"
        )],
    }
}

/// Starts a check and reports it on the console (console `update`, Options, startup).
pub fn start_update_check(
    state: &mut UpdateState,
    cvars: &CvarRegistry,
    console: &mut ConsoleState,
) -> bool {
    match state.request_check(cvars) {
        Ok(true) => {
            console.push_line(format!(
                "update: checking {} for a newer release",
                state.repository_url()
            ));
            true
        }
        Ok(false) => {
            console.push_line("update: an update check or install is already in progress");
            false
        }
        Err(err) => {
            console.push_line(format!("^3update: {err}"));
            false
        }
    }
}

/// `versionInfo`, `open_homepath`, `update`, the update session and its menus.
pub struct EtDiagnosticsPlugin;

impl Plugin for EtDiagnosticsPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins((
            EtUpdatePlugin,
            crate::ui::update::EtUpdateUiPlugin,
            RenderWorkloadPlugin,
        ))
        .add_systems(Startup, register_diagnostics_system);
    }
}

/// The UI-free update session: cvars, the `update` command, startup cleanup, the automatic
/// check, session safety and console / `com_updateavailable` reporting.
pub struct EtUpdatePlugin;

impl Plugin for EtUpdatePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<UpdateState>()
            .add_systems(
                Startup,
                (register_update_cvars_system, clean_previous_update_system),
            )
            .add_systems(
                Update,
                (
                    update_command_system.after(CmdSystems::Execute),
                    auto_update_check_system,
                    update_session_guard_system,
                    poll_update_system,
                    scripted_update_dialog_system.run_if(resource_exists::<ScriptedUpdateDialog>),
                )
                    .chain(),
            );
    }
}

fn register_diagnostics_system(registry: Option<ResMut<CommandRegistry>>) {
    if let Some(mut registry) = registry {
        register_diagnostics_commands(&mut registry);
    }
}

fn register_update_cvars_system(mut cvars: ResMut<CvarStore>) {
    register_update_cvars(&mut cvars.0);
}

/// Removes the `.old` binary, staged files, bundles and installers an earlier update left.
fn clean_previous_update_system() {
    if !automatic_updates_allowed() {
        return;
    }
    let Ok(exe) = etgold_update::current_exe() else {
        return;
    };
    if etgold_update::developer_build(&exe) {
        return;
    }
    let removed = etgold_update::clean_previous(&exe);
    if removed > 0 {
        info!(removed, "removed files left by a previous update");
    }
}

fn update_command_system(
    mut local: MessageReader<LocalCommandEvent>,
    cvars: Res<CvarStore>,
    mut state: ResMut<UpdateState>,
    mut console: ResMut<ConsoleState>,
) {
    for ev in local.read() {
        if ev.name() == "update" {
            start_update_check(&mut state, &cvars.0, &mut console);
        }
    }
}

/// Runs the automatic check once after the configs ran, only with `com_updatecheck 1`.
fn auto_update_check_system(
    config: Option<Res<ConfigState>>,
    cvars: Res<CvarStore>,
    mut state: ResMut<UpdateState>,
    mut console: ResMut<ConsoleState>,
) {
    if state.auto_done || !config.is_some_and(|config| config.is_loaded()) {
        return;
    }
    state.auto_done = true;
    if !automatic_updates_allowed() || !cvars.0.get_bool("com_updatecheck").unwrap_or(false) {
        return;
    }
    start_update_check(&mut state, &cvars.0, &mut console);
}

/// Never download or keep a dialog up while a server session is active.
fn update_session_guard_system(screen: Res<State<UiScreen>>, mut state: ResMut<UpdateState>) {
    let screen = *screen.get();
    if screen != UiScreen::MainMenu && state.dialog_open {
        state.dialog_open = false;
    }
    if session_active(screen) && state.cancel_download() {
        warn!("update download cancelled: a server session started");
    }
}

/// `--update-dialog <open|download>`: opens the update dialog on the main menu once a check has
/// finished and, with `download`, starts the offered in-place / installer download, so
/// clean-homepath screenshot runs can capture the dialog's states (#171). Each step happens once,
/// so the player can still close the dialog or cancel the download.
#[derive(Resource, Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScriptedUpdateDialog {
    Open,
    Download,
}

impl ScriptedUpdateDialog {
    /// Parses a `--update-dialog` value.
    #[must_use]
    pub fn from_arg(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "open" | "dialog" => Some(Self::Open),
            "download" | "install" => Some(Self::Download),
            _ => None,
        }
    }
}

/// Steps of a [`ScriptedUpdateDialog`] run that already happened.
#[derive(Default)]
struct ScriptedUpdateSteps {
    opened: bool,
    downloaded: bool,
}

fn scripted_update_dialog_system(
    mode: Res<ScriptedUpdateDialog>,
    screen: Res<State<UiScreen>>,
    mut state: ResMut<UpdateState>,
    mut steps: Local<ScriptedUpdateSteps>,
) {
    let screen = *screen.get();
    if screen != UiScreen::MainMenu {
        return;
    }
    let phase = state.phase();
    if matches!(phase, Phase::Idle | Phase::Checking) {
        return;
    }
    if !steps.opened {
        steps.opened = true;
        state.dialog_open = true;
        state.dismissed = false;
    }
    if *mode == ScriptedUpdateDialog::Download
        && !steps.downloaded
        && matches!(
            phase,
            Phase::Available {
                install: Install::InPlace(_) | Install::Installer { .. },
                ..
            }
        )
    {
        steps.downloaded = state.start_download(screen);
    }
}

/// Reports phase changes on the console and in `com_updateavailable`.
fn poll_update_system(
    mut state: ResMut<UpdateState>,
    mut cvars: ResMut<CvarStore>,
    mut console: ResMut<ConsoleState>,
) {
    let phase = state.phase();
    if std::mem::discriminant(&phase) == std::mem::discriminant(&state.last) {
        return;
    }
    let lines = phase_console_lines(&phase, &state.repository_url(), &state.release_page());
    for line in lines {
        console.push_line(line);
    }
    if let Some(version) = phase.version() {
        if matches!(phase, Phase::Available { .. }) {
            info!(%version, "update available");
        }
        let _ = cvars
            .0
            .force_set("com_updateavailable", &version.to_string());
    } else if matches!(phase, Phase::UpToDate(_)) {
        let _ = cvars.0.force_set("com_updateavailable", "");
    }
    state.last = phase;
}

#[cfg(test)]
mod tests;
