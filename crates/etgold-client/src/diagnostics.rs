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
//! - Render workload (#213): [`RenderWorkloadStats`] counts, every frame, the mesh entities each
//!   active 3D camera and each shadow-casting light view will draw after CPU culling (frustum,
//!   PVS / [`Visibility`], render layers, `NotShadowCaster`) — the draw calls RenderDoc shows
//!   before multi-draw-indirect merging — and, from the render world, the draw commands queued
//!   in the 3D / shadow phases (one per multi-draw batch set, batchable bin or unbatchable
//!   item). `--benchmark-frames` logs them with the frame-time summary.

use bevy::prelude::*;
use etgold_cvar::{CmdArgs, CvarFlags, CvarRegistry};
use etgold_update::{Install, Phase, Releases, Updater};
use tracing::{info, warn};

use crate::cmd::{CmdContext, CmdSystems, CommandRegistry, LocalCommandEvent};
use crate::config::ConfigState;
use crate::ui::{ConsoleState, CvarStore, UiScreen};

pub use etgold_update::DEFAULT_REPOSITORY_URL;

// ---------------------------------------------------------------------------------------------
// Render workload counters (#213)
// ---------------------------------------------------------------------------------------------

/// One frame's render workload (see the module docs).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RenderWorkload {
    /// Active 3D cameras (main view, sky portal, rendering multiview PIPs).
    pub cameras: u32,
    /// Mesh entities drawn by the main view(s).
    pub main_view_meshes: u32,
    /// Mesh entities drawn by the secondary views (sky portal camera + multiview PIPs).
    pub secondary_view_meshes: u32,
    /// Shadow-caster mesh entities summed over every light view (each CSM cascade, point-light
    /// cube face and spot light).
    pub shadow_meshes: u32,
    /// Render world: draw commands queued in the 3D + shadow phases of the previous frame.
    pub phase_draw_commands: u32,
}

impl RenderWorkload {
    /// Mesh draws of every camera and light view (main + secondary + shadow).
    #[must_use]
    pub fn total_mesh_draws(&self) -> u32 {
        self.main_view_meshes + self.secondary_view_meshes + self.shadow_meshes
    }

    fn max(self, other: Self) -> Self {
        Self {
            cameras: self.cameras.max(other.cameras),
            main_view_meshes: self.main_view_meshes.max(other.main_view_meshes),
            secondary_view_meshes: self.secondary_view_meshes.max(other.secondary_view_meshes),
            shadow_meshes: self.shadow_meshes.max(other.shadow_meshes),
            phase_draw_commands: self.phase_draw_commands.max(other.phase_draw_commands),
        }
    }
}

/// Latest and peak [`RenderWorkload`] (peaks reset by [`RenderWorkloadStats::reset_peak`]).
#[derive(Resource, Debug, Clone, Default)]
pub struct RenderWorkloadStats {
    /// This frame's workload.
    pub last: RenderWorkload,
    /// Per-field maximum since the last reset.
    pub peak: RenderWorkload,
    /// Render-world draw-command count, written by the render app.
    phase_draws: std::sync::Arc<std::sync::atomic::AtomicU32>,
}

impl RenderWorkloadStats {
    /// Clears the peak (e.g. once a benchmark's warm-up ends).
    pub fn reset_peak(&mut self) {
        self.peak = self.last;
    }
}

/// Counts [`RenderWorkloadStats`] (main world) after visibility and light-visibility checks.
#[allow(clippy::type_complexity)]
pub fn count_render_workload_system(
    mut stats: ResMut<RenderWorkloadStats>,
    cameras: Query<
        (
            Entity,
            &Camera,
            &bevy::camera::visibility::VisibleEntities,
            Has<crate::render::SkyPortalCamera>,
            Has<crate::render::multiview::MultiviewCamera>,
        ),
        With<Camera3d>,
    >,
    dir_lights: Query<(
        &DirectionalLight,
        &bevy::camera::visibility::CascadesVisibleEntities,
    )>,
    point_lights: Query<(
        &PointLight,
        &bevy::camera::visibility::CubemapVisibleEntities,
    )>,
    spot_lights: Query<(&SpotLight, &bevy::camera::visibility::VisibleMeshEntities)>,
    mut active: Local<Vec<Entity>>,
) {
    let mesh = std::any::TypeId::of::<Mesh3d>();
    let mut w = RenderWorkload::default();
    active.clear();
    for (entity, camera, visible, portal, multiview) in &cameras {
        if !camera.is_active {
            continue;
        }
        active.push(entity);
        w.cameras += 1;
        let n = visible.len(mesh) as u32;
        if portal || multiview {
            w.secondary_view_meshes += n;
        } else {
            w.main_view_meshes += n;
        }
    }
    let count = |v: &bevy::camera::visibility::VisibleMeshEntities| v.entities.len() as u32;
    for (light, cascades) in &dir_lights {
        if light.shadow_maps_enabled {
            // Cascades of inactive cameras are never rendered.
            w.shadow_meshes += cascades
                .entities
                .iter()
                .filter(|(view, _)| active.contains(view))
                .flat_map(|(_, cascades)| cascades)
                .map(count)
                .sum::<u32>();
        }
    }
    for (light, faces) in &point_lights {
        if light.shadow_maps_enabled {
            w.shadow_meshes += faces.iter().map(count).sum::<u32>();
        }
    }
    for (light, visible) in &spot_lights {
        if light.shadow_maps_enabled {
            w.shadow_meshes += count(visible);
        }
    }
    w.phase_draw_commands = stats.phase_draws.load(std::sync::atomic::Ordering::Relaxed);
    stats.peak = stats.peak.max(w);
    stats.last = w;
}

/// Draw commands of a binned phase: one per multi-draw batch set, batchable bin, unbatchable
/// entity and non-mesh item.
fn binned_draw_commands<BPI: bevy::render::render_phase::BinnedPhaseItem>(
    phases: Option<Res<bevy::render::render_phase::ViewBinnedRenderPhases<BPI>>>,
) -> u32 {
    phases.map_or(0, |phases| {
        phases
            .values()
            .map(|p| {
                p.multidrawable_meshes.len()
                    + p.batchable_meshes.len()
                    + p.unbatchable_meshes
                        .values()
                        .map(|u| u.entities.len())
                        .sum::<usize>()
                    + p.non_mesh_items
                        .values()
                        .map(|n| n.entities.len())
                        .sum::<usize>()
            })
            .sum::<usize>() as u32
    })
}

/// Render world: publishes the queued 3D + shadow phase draw commands.
#[allow(clippy::too_many_arguments)]
fn count_phase_draws_system(
    shared: Res<RenderPhaseDrawCounter>,
    opaque: Option<
        Res<
            bevy::render::render_phase::ViewBinnedRenderPhases<
                bevy::core_pipeline::core_3d::Opaque3d,
            >,
        >,
    >,
    alpha_mask: Option<
        Res<
            bevy::render::render_phase::ViewBinnedRenderPhases<
                bevy::core_pipeline::core_3d::AlphaMask3d,
            >,
        >,
    >,
    opaque_prepass: Option<
        Res<
            bevy::render::render_phase::ViewBinnedRenderPhases<
                bevy::core_pipeline::prepass::Opaque3dPrepass,
            >,
        >,
    >,
    alpha_mask_prepass: Option<
        Res<
            bevy::render::render_phase::ViewBinnedRenderPhases<
                bevy::core_pipeline::prepass::AlphaMask3dPrepass,
            >,
        >,
    >,
    shadow: Option<Res<bevy::render::render_phase::ViewBinnedRenderPhases<bevy::pbr::Shadow>>>,
    transparent: Option<
        Res<
            bevy::render::render_phase::ViewSortedRenderPhases<
                bevy::core_pipeline::core_3d::Transparent3d,
            >,
        >,
    >,
    transmissive: Option<
        Res<bevy::render::render_phase::ViewSortedRenderPhases<bevy::pbr::Transmissive3d>>,
    >,
) {
    let sorted = transparent.map_or(0, |p| {
        p.values().map(|p| p.iter_entities().count()).sum::<usize>()
    }) + transmissive.map_or(0, |p| {
        p.values().map(|p| p.iter_entities().count()).sum::<usize>()
    });
    let total = binned_draw_commands(opaque)
        + binned_draw_commands(alpha_mask)
        + binned_draw_commands(opaque_prepass)
        + binned_draw_commands(alpha_mask_prepass)
        + binned_draw_commands(shadow)
        + sorted as u32;
    shared.0.store(total, std::sync::atomic::Ordering::Relaxed);
}

/// Render-app handle of [`RenderWorkloadStats`]' draw-command counter.
#[derive(Resource, Clone)]
struct RenderPhaseDrawCounter(std::sync::Arc<std::sync::atomic::AtomicU32>);

/// Registers [`RenderWorkloadStats`] and its main- / render-world counters.
pub struct RenderWorkloadPlugin;

impl Plugin for RenderWorkloadPlugin {
    fn build(&self, app: &mut App) {
        let stats = RenderWorkloadStats::default();
        let shared = RenderPhaseDrawCounter(std::sync::Arc::clone(&stats.phase_draws));
        app.insert_resource(stats).add_systems(
            PostUpdate,
            count_render_workload_system
                .after(bevy::camera::visibility::VisibilitySystems::CheckVisibility)
                .after(bevy::light::SimulationLightSystems::CheckLightVisibility),
        );
        if let Some(render_app) = app.get_sub_app_mut(bevy::render::RenderApp) {
            render_app.insert_resource(shared).add_systems(
                bevy::render::Render,
                count_phase_draws_system.in_set(bevy::render::RenderSystems::Cleanup),
            );
        }
    }
}

/// This build's version (`Cargo.toml`).
pub const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Set (to anything but `0`) to disable the automatic check and startup cleanup, e.g. in
/// automated headless runs and CI.
pub const NO_UPDATE_ENV: &str = "ETGOLD_NO_UPDATE";

// ---------------------------------------------------------------------------------------------
// versionInfo / open_homepath
// ---------------------------------------------------------------------------------------------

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
        "Checks the release repository (com_updatefeed) for a newer ETGold version.",
        cmd_dispatch_local,
    );
}

/// Registers `com_updatecheck`, `com_updatefeed` and `com_updateavailable`.
pub fn register_update_cvars(reg: &mut CvarRegistry) {
    let _ = reg.register(
        "com_updatecheck",
        "0",
        CvarFlags::ARCHIVE | CvarFlags::PROTECTED,
    );
    let _ = reg.register(
        "com_updatefeed",
        DEFAULT_REPOSITORY_URL,
        CvarFlags::ARCHIVE | CvarFlags::PROTECTED,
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

// ---------------------------------------------------------------------------------------------
// Bevy
// ---------------------------------------------------------------------------------------------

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
        let releases = releases_from_feed(&value)?;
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
mod tests {
    use super::*;

    #[test]
    fn render_workload_counts_culled_meshes_per_view_kind_and_shadow_cascades() {
        use bevy::camera::visibility::{
            CascadesVisibleEntities, VisibleEntities, VisibleMeshEntities,
        };
        use std::any::TypeId;
        let mut app = App::new();
        app.add_plugins(RenderWorkloadPlugin);
        let mesh = TypeId::of::<Mesh3d>();
        let visible = |n: u32| {
            let mut v = VisibleEntities::default();
            for i in 0..n {
                v.push(Entity::from_raw_u32(i + 1).expect("entity"), mesh);
            }
            v
        };
        let main = app
            .world_mut()
            .spawn((Camera3d::default(), visible(7)))
            .id();
        app.world_mut().spawn((
            Camera3d::default(),
            crate::render::SkyPortalCamera,
            visible(3),
        ));
        // Idle (round-robin) PIP: not drawn this frame.
        app.world_mut().spawn((
            Camera3d::default(),
            Camera {
                is_active: false,
                ..default()
            },
            crate::render::multiview::MultiviewCamera { pid: 1 },
            visible(50),
        ));
        let cascade = |n: u32| VisibleMeshEntities {
            entities: (0..n)
                .map(|i| Entity::from_raw_u32(i + 1).expect("entity"))
                .collect(),
        };
        let mut cascades = CascadesVisibleEntities::default();
        cascades.entities.insert(main, vec![cascade(4), cascade(5)]);
        // Cascades kept for a camera that does not render this frame are not drawn.
        cascades
            .entities
            .insert(Entity::from_raw_u32(999).expect("entity"), vec![cascade(8)]);
        app.world_mut().spawn((
            DirectionalLight {
                shadow_maps_enabled: true,
                ..default()
            },
            cascades.clone(),
        ));
        // Unshadowed lights draw no shadow casters.
        app.world_mut()
            .spawn((DirectionalLight::default(), cascades));
        app.update();
        let stats = app.world().resource::<RenderWorkloadStats>();
        assert_eq!(
            stats.last,
            RenderWorkload {
                cameras: 2,
                main_view_meshes: 7,
                secondary_view_meshes: 3,
                shadow_meshes: 9,
                phase_draw_commands: 0,
            }
        );
        assert_eq!(stats.last.total_mesh_draws(), 19);
        assert_eq!(stats.peak, stats.last);
    }
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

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

        let hw = crate::hardware_profile::HardwareVersionSummary {
            adapter: "AMD Radeon RX 6700 XT (Vulkan)".to_owned(),
            backend: "Vulkan".to_owned(),
            tier: crate::hardware_profile::HardwareTier::High,
            recommendation_summary: "ET Gold (full quality)".to_owned(),
        };
        let extended = version_info_lines_with_hardware(None, Some(&hw), Some("custom"));
        assert_eq!(extended.len(), 6);
        assert_eq!(extended[3], "GPU: AMD Radeon RX 6700 XT (Vulkan)");
        assert_eq!(
            extended[4],
            "Hardware Tier: High [Vulkan] — ET Gold (full quality)"
        );
        assert_eq!(extended[5], "Graphics Preset: Custom");
    }

    #[test]
    fn update_cvars_default_to_off_and_the_canonical_repository() {
        let mut reg = CvarRegistry::new();
        register_update_cvars(&mut reg);
        assert_eq!(reg.get_bool("com_updatecheck"), Some(false));
        assert_eq!(reg.get_str("com_updatefeed"), Some(DEFAULT_REPOSITORY_URL));
        assert_eq!(
            DEFAULT_REPOSITORY_URL,
            "https://github.com/krazyjakee/etgold"
        );
        assert!(
            reg.get("com_updateavailable")
                .unwrap()
                .flags()
                .contains(CvarFlags::ROM)
        );
        assert!(!automatic_updates_allowed(), "never in unit tests");
    }

    #[test]
    fn feed_values_name_a_release_repository() {
        let github = Releases::github(CLIENT_VERSION);
        assert_eq!(releases_from_feed("").unwrap(), github);
        assert_eq!(releases_from_feed(DEFAULT_REPOSITORY_URL).unwrap(), github);
        // Retired `etgold-update.txt` feeds (archived in old etconfig.cfg files) migrate.
        let retired = "http://10.0.0.2:3030/o/r/releases/download/latest/etgold-update.txt";
        assert_eq!(releases_from_feed(retired).unwrap(), github);
        assert_eq!(
            releases_from_feed("http://10.0.0.2:3030/o/r/releases/latest")
                .unwrap()
                .repository_url(),
            "http://10.0.0.2:3030/o/r"
        );
        assert_eq!(
            releases_from_feed("https://github.com/o/r/releases")
                .unwrap()
                .repository_url(),
            "https://github.com/o/r"
        );
        assert!(releases_from_feed("file:///etc/passwd").is_err());
        assert!(releases_from_feed("https://github.com/o").is_err());
    }

    #[test]
    fn console_lines_cover_every_phase() {
        let v = etgold_update::Version::parse("9.9.9").unwrap();
        let manual = Phase::Available {
            version: v,
            install: Install::Manual("Dev build.".to_owned()),
        };
        let lines = phase_console_lines(&manual, "repo", "page");
        assert!(lines[0].contains("ETGold 9.9.9"));
        assert!(lines[1].contains("Dev build.") && lines[1].contains("page"));
        assert!(phase_console_lines(&Phase::Checking, "repo", "page").is_empty());
        assert!(phase_console_lines(&Phase::UpToDate(None), "repo", "page")[0].contains("repo"));
        assert!(
            phase_console_lines(&Phase::Unavailable("offline".to_owned()), "r", "p")[0]
                .contains("offline")
        );
        assert!(session_active(UiScreen::InGame));
        assert!(session_active(UiScreen::Connecting));
        assert!(!session_active(UiScreen::MainMenu));
        assert!(!session_active(UiScreen::ServerBrowser));
    }

    /// Answers `releases/latest` with a redirect to `tag`, everything else with 404.
    fn serve_latest(tag: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else {
                    continue;
                };
                let Ok(clone) = stream.try_clone() else {
                    continue;
                };
                let mut reader = BufReader::new(clone);
                let mut request = String::new();
                let _ = reader.read_line(&mut request);
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok_and(|read| read > 2) {
                    line.clear();
                }
                let response = if request.contains("/o/r/releases/latest ") {
                    format!(
                        "HTTP/1.1 302 Found\r\nLocation: https://github.com/o/r/releases/tag/\
                         {tag}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                } else {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_owned()
                };
                let _ = stream.write_all(response.as_bytes());
            }
        });
        origin
    }

    fn update_app(feed: &str) -> App {
        let mut app = App::new();
        app.add_plugins(bevy::state::app::StatesPlugin)
            .init_state::<UiScreen>()
            .init_resource::<CvarStore>()
            .init_resource::<ConsoleState>()
            .init_resource::<ConfigState>()
            .add_message::<LocalCommandEvent>()
            .add_plugins(EtUpdatePlugin);
        app.update();
        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set("com_updatefeed", feed)
            .unwrap();
        app
    }

    fn run_until(app: &mut App, done: impl Fn(&App) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done(app) {
            assert!(Instant::now() < deadline, "timed out");
            std::thread::sleep(Duration::from_millis(10));
            app.update();
        }
    }

    fn console_has(app: &App, needle: &str) -> bool {
        app.world()
            .resource::<ConsoleState>()
            .scrollback
            .iter()
            .any(|line| line.contains(needle))
    }

    #[test]
    fn headless_update_command_finds_a_release_on_a_local_server() {
        let origin = serve_latest("v9.9.9");
        let mut app = update_app(&format!("{origin}/o/r"));
        // Startup registered the cvars; the automatic check never runs in tests.
        app.world_mut().resource_mut::<ConfigState>().phase = crate::config::ConfigPhase::Loaded;
        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set("com_updatecheck", "1")
            .unwrap();
        app.update();
        assert!(app.world().resource::<UpdateState>().auto_done);
        assert_eq!(app.world().resource::<UpdateState>().phase(), Phase::Idle);

        app.world_mut()
            .write_message(LocalCommandEvent(CmdArgs::tokenize("update")));
        app.update();
        assert!(console_has(&app, &format!("checking {origin}/o/r")));
        run_until(&mut app, |app| {
            app.world()
                .resource::<CvarStore>()
                .0
                .get_str("com_updateavailable")
                == Some("9.9.9")
        });
        assert!(console_has(
            &app,
            "A new version is available: ETGold 9.9.9"
        ));
        let phase = app.world().resource::<UpdateState>().phase();
        // The test binary lives in Cargo's target folder: a developer build updates by hand.
        assert!(
            matches!(
                &phase,
                Phase::Available {
                    install: Install::Manual(_),
                    ..
                }
            ),
            "{phase:?}"
        );
        assert_eq!(
            app.world().resource::<UpdateState>().release_page(),
            format!("{origin}/o/r/releases/tag/v9.9.9")
        );

        // Nothing downloads, applies or stays open once a match starts.
        app.world_mut().resource_mut::<UpdateState>().dialog_open = true;
        app.world_mut()
            .resource_mut::<NextState<UiScreen>>()
            .set(UiScreen::InGame);
        app.update();
        app.update();
        let state = app.world().resource::<UpdateState>();
        assert!(!state.dialog_open);
        assert!(state.finish(UiScreen::InGame).is_err());
        let mut state = app.world_mut().resource_mut::<UpdateState>();
        assert!(!state.start_download(UiScreen::InGame));
    }

    #[test]
    fn scripted_update_dialog_waits_for_the_main_menu_and_never_installs_a_dev_build() {
        assert_eq!(
            ScriptedUpdateDialog::from_arg(" Download "),
            Some(ScriptedUpdateDialog::Download)
        );
        assert_eq!(
            ScriptedUpdateDialog::from_arg("open"),
            Some(ScriptedUpdateDialog::Open)
        );
        assert_eq!(ScriptedUpdateDialog::from_arg("restart"), None);

        let origin = serve_latest("v9.9.9");
        let mut app = update_app(&format!("{origin}/o/r"));
        app.insert_resource(ScriptedUpdateDialog::Download);
        app.world_mut()
            .resource_mut::<NextState<UiScreen>>()
            .set(UiScreen::InGame);
        app.update();
        app.world_mut()
            .write_message(LocalCommandEvent(CmdArgs::tokenize("update")));
        run_until(&mut app, |app| {
            app.world()
                .resource::<UpdateState>()
                .phase()
                .version()
                .is_some()
        });
        // A match is running: the update is announced on the console only.
        for _ in 0..3 {
            app.update();
        }
        assert!(!app.world().resource::<UpdateState>().dialog_open);

        app.world_mut()
            .resource_mut::<NextState<UiScreen>>()
            .set(UiScreen::MainMenu);
        app.update();
        app.update();
        let state = app.world().resource::<UpdateState>();
        assert!(state.dialog_open);
        // The test binary is a Cargo developer build: offered for a manual install only, so
        // the scripted download never starts and nothing is replaced.
        assert!(
            matches!(
                state.phase(),
                Phase::Available {
                    install: Install::Manual(_),
                    ..
                }
            ),
            "{:?}",
            state.phase()
        );
    }

    #[test]
    fn headless_update_command_reports_up_to_date_and_unreachable_repositories() {
        let origin = serve_latest("v0.0.1");
        let mut app = update_app(&format!("{origin}/o/r"));
        app.world_mut()
            .write_message(LocalCommandEvent(CmdArgs::tokenize("update")));
        run_until(&mut app, |app| console_has(app, "is up to date"));
        assert_eq!(
            app.world()
                .resource::<CvarStore>()
                .0
                .get_str("com_updateavailable"),
            Some("")
        );

        // An unreachable repository is a reported failure, never a crash.
        let closed = {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}", listener.local_addr().unwrap())
        };
        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set("com_updatefeed", &format!("{closed}/o/r"))
            .unwrap();
        app.world_mut()
            .write_message(LocalCommandEvent(CmdArgs::tokenize("update")));
        run_until(&mut app, |app| console_has(app, "check failed"));

        // A malformed feed never reaches the network.
        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set("com_updatefeed", "not a url")
            .unwrap();
        app.world_mut()
            .write_message(LocalCommandEvent(CmdArgs::tokenize("update")));
        app.update();
        assert!(console_has(&app, "com_updatefeed:"));
    }
}
