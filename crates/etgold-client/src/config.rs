//! Config persistence and startup execution (#84), after ET:Legacy `src/qcommon/common.c`.
//!
//! - Command-line `+` commands ([`StartupCommands`]): `+set` variables are applied before the
//!   configs and again after them (`Com_StartupVariable`); the remaining commands (`+exec`,
//!   `+connect`, ...) run once the configs have loaded (`Com_AddStartupCommands`).
//! - Once data is mounted, `default.cfg`, `etconfig.cfg` and `autoexec.cfg` are executed through
//!   the command buffer in that order (`Com_ExecuteCfg`), resolved against
//!   `fs_homepath/<fs_game>/` first and then the VFS.
//! - `etconfig.cfg` (binds + archived cvars) is written to `fs_homepath/<fs_game>/` when it
//!   changes (checked every [`WRITE_INTERVAL_SECS`]), after the wizard confirms a data path,
//!   and on exit (`Com_WriteConfiguration`). The persisted `fs_basepath` is read back before
//!   the app starts so the setup wizard is skipped ([`persisted_base_path`]).
//! - Changing `fs_game` (a server's systeminfo) remounts the VFS unless the systeminfo path
//!   already mounted the new game with its pure manifest, and executes the new game folder's
//!   `etconfig.cfg` (`FS_ConditionalRestart` / `FS_Restart`).
//! - Player profiles (#85, [`crate::profile`]): before the configs run, the active profile is
//!   resolved and its `profile.pid` checked; `etconfig.cfg` and the console history live in
//!   `profiles/<cl_profile>/`. After a crash the configs wait for the safe-mode prompt
//!   ([`ConfigState::crash_prompt`]); safe mode runs them with `com_crashed 1`.

mod profiles;
mod startup;
mod writer;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bevy::prelude::*;
use etgold_cvar::{CvarFlags, CvarRegistry};
use etgold_vfs::{Vfs, VfsConfig, VfsError};

use crate::audio::AudioVfs;
use crate::bridge::ClientGameSession;
use crate::cmd::{CmdSystems, CommandBuffer, config_text, home_game_dir, write_file_in};
use crate::input::KeyBindTable;
use crate::net_features::SystemInfoState;
use crate::profile::{self, PidCheck};
use crate::render::MapVfsResource;
use crate::ui::{ConsoleState, CvarStore, EtDataPathConfirmedEvent, UiScreen};

use profiles::profile_command_system;
pub use startup::{StartupCommands, persisted_base_path, quote_arg};
use startup::{apply_startup_variables, valid_game_dir};
use writer::{ConfigWriteJob, ConfigWriter, execute_config_write};

/// User config file (`CONFIG_NAME`).
pub const CONFIG_NAME: &str = "etconfig.cfg";

/// Default mod directory.
pub const DEFAULT_GAME: &str = "etmain";

/// Startup scripts in `Com_Init` order; the user config is the profile's when one is active.
#[must_use]
pub fn startup_execs(profile: Option<&str>) -> Vec<String> {
    vec![
        "exec default.cfg".to_owned(),
        format!("exec {}", config_rel_path(profile)),
        "exec autoexec.cfg".to_owned(),
    ]
}

/// `etconfig.cfg` relative to `<fs_game>/`: `profiles/<name>/etconfig.cfg` with a profile.
#[must_use]
pub fn config_rel_path(profile: Option<&str>) -> String {
    profile.map_or_else(
        || CONFIG_NAME.to_owned(),
        |p| profile::profile_rel_path(p, CONFIG_NAME),
    )
}

/// Seconds between checks for changed binds / archived cvars.
pub const WRITE_INTERVAL_SECS: f64 = 1.0;

/// Cvars recording the mounted data location, re-applied after the configs run so a stale
/// value in `etconfig.cfg` never overrides the directory actually in use.
const MOUNT_CVARS: &[&str] = &["fs_basepath", "fs_homepath"];

/// Display, swapchain, post-processing and shadow cvars a bad value of which can crash or
/// soft-lock startup: crash safe mode (`com_crashed 1`) keeps them at their defaults
/// (`CVAR_UNSAFE`, like `r_mode` / `r_fullscreen` / `r_customwidth` in ET:Legacy).
pub const CRASH_UNSAFE_CVARS: &[&str] = &[
    "r_mode",
    "r_fullscreen",
    "r_customwidth",
    "r_customheight",
    "r_noborder",
    "r_scale",
    "r_swapInterval",
    "r_antialiasing",
    "r_shadowQuality",
    "r_ssao",
    "r_bloom",
];

/// Prefix of the experimental Visual Lab renderer cvars, all crash-unsafe.
pub const CRASH_UNSAFE_PREFIX: &str = "r_exp";

/// Marks [`CRASH_UNSAFE_CVARS`] and every registered `r_exp*` cvar `CVAR_UNSAFE`, so
/// "USE SAFE SETTINGS" skips them while the configs run and they are archived with the
/// `unsafe` marker. Runs once all subsystems registered their cvars, before the configs.
pub fn mark_crash_unsafe_cvars(cvars: &mut CvarRegistry) {
    let mut names: Vec<String> = CRASH_UNSAFE_CVARS.iter().map(|&n| n.to_owned()).collect();
    names.extend(
        cvars
            .iter()
            .map(etgold_cvar::Cvar::name)
            .filter(|n| {
                n.get(..CRASH_UNSAFE_PREFIX.len())
                    .is_some_and(|p| p.eq_ignore_ascii_case(CRASH_UNSAFE_PREFIX))
            })
            .map(str::to_owned),
    );
    for name in names {
        // Only engine-registered cvars: a config's stray `set` must not create flags.
        if cvars
            .get(&name)
            .is_some_and(|c| !c.flags().contains(CvarFlags::USER_CREATED))
        {
            cvars.add_flags(&name, CvarFlags::UNSAFE);
        }
    }
}

/// Frames to wait for a data mount before loading configs without one (wizard skipped).
const NO_DATA_GRACE_FRAMES: u32 = 3;

/// Returns the currently enabled client-managed texture-pack `.pk3` paths for `home_path`.
pub(crate) fn enabled_managed_paks(home_path: &Path) -> Vec<PathBuf> {
    crate::ui::hd_textures::enabled_paks(home_path).map_or_else(Vec::new, Vec::from)
}

/// Builds a client VFS with any enabled managed texture pack.
pub(crate) fn build_vfs(config: VfsConfig) -> Result<Vfs, VfsError> {
    match crate::ui::hd_textures::enabled_paks(&config.home_path) {
        Some(paths) => Vfs::mount_with_home_etmain_paks(config, &paths),
        None => Vfs::mount(config),
    }
}

/// Mounts a VFS and publishes it to the session, renderer and audio. Returns success.
pub fn mount_vfs(
    commands: &mut Commands,
    session: &mut ClientGameSession,
    config: &VfsConfig,
) -> bool {
    match build_vfs(config.clone()) {
        Ok(vfs) => {
            let hd_textures = crate::ui::hd_textures::active_pack_state(&config.home_path, &vfs);
            if hd_textures.is_none()
                && crate::ui::hd_textures::has_outdated_installed_pak(&config.home_path)
            {
                warn!(
                    home = %config.home_path.display(),
                    "Installed HD texture pack does not match current release size and was not mounted; open Options -> System -> Graphics -> HD Textures and click UPDATE & ENABLE"
                );
            }
            info!(
                base = %config.base_path.display(),
                home = %config.home_path.display(),
                game = %config.fs_game,
                ?hd_textures,
                "Mounted VFS"
            );
            let resource = MapVfsResource::new(vfs);
            let shared = Arc::clone(&resource.vfs);
            session.vfs = Some(Arc::clone(&shared));
            commands.insert_resource(resource);
            commands.insert_resource(AudioVfs(shared));
            true
        }
        Err(err) => {
            warn!(base = %config.base_path.display(), "Failed to mount VFS: {err}");
            false
        }
    }
}

/// Progress of the startup config execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConfigPhase {
    /// Waiting for the data directory (wizard) before executing configs.
    #[default]
    WaitingForData,
    /// `default.cfg` / `etconfig.cfg` / `autoexec.cfg` are in the command buffer.
    Executing,
    /// Configs ran; changes are now persisted.
    Loaded,
}

/// The profile loaded by this session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveProfile {
    /// Folder name (`cl_profile`).
    pub name: String,
    /// `fs_homepath/<fs_game>/profiles/<name>`.
    pub dir: PathBuf,
}

/// Startup execution and config persistence state.
#[derive(Resource, Debug, Default)]
pub struct ConfigState {
    /// Current phase.
    pub phase: ConfigPhase,
    profile: Option<ActiveProfile>,
    profile_ready: bool,
    suppress_startup_vars_once: bool,
    game_restart: bool,
    crash_prompt: Option<String>,
    safe_mode: bool,
    frames_waiting: u32,
    mounted: Option<VfsConfig>,
    mount_values: Vec<(String, String)>,
    startup_commands_queued: bool,
    seen_first_launch_wizard: bool,
    had_existing_config: bool,
    last_written: Option<String>,
    next_write_check: f64,
    write_now: bool,
    dirty: bool,
    /// Disables all `etconfig.cfg` writes during scripted capture/benchmark runs (`--screenshot`,
    /// `--scene`, `--benchmark`) so temporary capture cvars (`cg_draw2D 0`, `cg_drawGun 0`,
    /// `s_volume 0`) can never overwrite the user's persisted profile config.
    read_only: bool,
    writer: ConfigWriter,
}

impl ConfigState {
    /// Whether the configs have been executed (writes are enabled only after that).
    #[must_use]
    pub fn is_loaded(&self) -> bool {
        self.phase == ConfigPhase::Loaded
    }

    /// Whether an existing `etconfig.cfg` was already on disk when startup configs finished.
    #[must_use]
    pub const fn had_existing_config(&self) -> bool {
        self.had_existing_config
    }

    /// Schedules an immediate `etconfig.cfg` write on the next persistence pass.
    pub fn request_write(&mut self) {
        self.write_now = true;
    }

    /// Suppresses all `etconfig.cfg` disk writes when `read_only` is `true` (used for scripted
    /// `--screenshot`, `--scene`, and `--benchmark` runs).
    pub fn set_read_only(&mut self, read_only: bool) {
        self.read_only = read_only;
    }

    /// Whether `etconfig.cfg` persistence is disabled for this run.
    #[must_use]
    pub const fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Records the VFS currently mounted (used to detect `fs_game` changes).
    pub fn record_mount(&mut self, config: VfsConfig) {
        self.mounted = Some(config);
    }

    /// `FS_Restart` after an `fs_game` change: re-resolves the profile in the new game folder
    /// and executes only its `etconfig.cfg`. As in ET:Legacy, `default.cfg` / `autoexec.cfg`
    /// do not run again (the current binds stay when the mod folder has no config) and the
    /// `+set` variables are not re-applied (`+set fs_game` must not undo a server's game).
    fn restart_configs(&mut self) {
        self.phase = ConfigPhase::WaitingForData;
        self.frames_waiting = 0;
        self.last_written = None;
        self.profile_ready = false;
        self.game_restart = true;
        self.suppress_startup_vars_once = true;
    }

    /// The profile loaded by this session, once resolved.
    #[must_use]
    pub fn profile(&self) -> Option<&ActiveProfile> {
        self.profile.as_ref()
    }

    /// The active profile's console history file (`etl-history`).
    #[must_use]
    pub fn history_path(&self) -> Option<PathBuf> {
        self.profile
            .as_ref()
            .map(|p| p.dir.join(profile::HISTORY_FILE))
    }

    /// Profile whose `profile.pid` shows the last session crashed, while waiting for the player
    /// to choose safe mode or not (the configs run after the answer).
    #[must_use]
    pub fn crash_prompt(&self) -> Option<&str> {
        self.crash_prompt.as_deref()
    }

    /// Answers [`Self::crash_prompt`]: `safe` runs the configs with `com_crashed 1`.
    pub fn answer_crash_prompt(&mut self, safe: bool) {
        if self.crash_prompt.take().is_some() {
            self.safe_mode = safe;
            if safe {
                warn!("profile.pid found - unsafe settings will revert to defaults");
            }
        }
    }

    fn config_rel_path(&self) -> String {
        config_rel_path(self.profile.as_ref().map(|p| p.name.as_str()))
    }

    /// Resolves `cl_profile`, checks and writes its `profile.pid` (`Com_Init`).
    fn activate_profile(&mut self, cvars: &mut CvarRegistry) {
        self.profile_ready = true;
        let previous = self.profile.take();
        let Some(game_dir) = home_game_dir(cvars) else {
            return;
        };
        let requested = cvars
            .get_str("cl_profile")
            .filter(|p| !p.trim().is_empty())
            .map(str::to_owned);
        let name = profile::resolve_profile(&game_dir, requested.as_deref());
        let dir = match profile::ensure_profile(&game_dir, &name) {
            Ok(dir) => dir,
            Err(err) => {
                warn!(profile = %name, "Couldn't create profile: {err}");
                return;
            }
        };
        // `Com_TrackProfile`: the old profile's pid file goes when the profile path changes.
        if let Some(old) = previous
            && old.dir != dir
        {
            profile::remove_pid(&old.dir);
        }
        let _ = cvars.force_set("cl_profile", &name);
        if profile::read_default_profile(&game_dir).is_none()
            && let Err(err) = profile::write_default_profile(&game_dir, &name)
        {
            warn!("Couldn't write {}: {err}", profile::DEFAULT_PROFILE_DAT);
        }
        if let Some(default) = profile::read_default_profile(&game_dir) {
            let _ = cvars.force_set("cl_defaultProfile", &default);
        }
        let pid = std::process::id();
        if !cvars.get_bool("com_ignorecrash").unwrap_or(false)
            && profile::check_pid(&dir, pid) == PidCheck::Crashed
        {
            warn!(profile = %name, "profile.pid found: the last session did not exit cleanly");
            self.crash_prompt = Some(name.clone());
        }
        write_pid_or_warn(&dir);
        self.profile = Some(ActiveProfile { name, dir });
    }

    /// Removes the `profile.pid` on a clean exit (`Sys_RemovePIDFile`).
    pub fn remove_pid(&self) {
        if let Some(active) = &self.profile {
            profile::remove_pid(&active.dir);
        }
    }

    /// Hands the session over to a replacement process (the in-app updater restart): writes
    /// the config now and removes `profile.pid`, so the new instance neither reads a stale
    /// config nor mistakes this clean exit for a crash. Call before spawning it.
    pub fn prepare_handoff(&mut self, cvars: &CvarRegistry, binds: &KeyBindTable) {
        self.save_now(cvars, binds);
        self.remove_pid();
    }

    /// Advances startup by one frame. Returns `true` on the frame the configs finished.
    pub fn step(
        &mut self,
        data_ready: bool,
        buffer: &mut CommandBuffer,
        cvars: &mut CvarRegistry,
        startup: &StartupCommands,
    ) -> bool {
        match self.phase {
            ConfigPhase::WaitingForData => {
                if data_ready && !self.profile_ready {
                    self.activate_profile(cvars);
                }
                if data_ready && self.crash_prompt.is_none() {
                    mark_crash_unsafe_cvars(cvars);
                    self.mount_values = mount_values(cvars);
                    if self.safe_mode {
                        buffer.add_line("set com_crashed 1");
                    }
                    let name = self.profile.as_ref().map(|p| p.name.clone());
                    let execs = if std::mem::take(&mut self.game_restart) {
                        vec![format!("exec {}", config_rel_path(name.as_deref()))]
                    } else {
                        startup_execs(name.as_deref())
                    };
                    for line in execs {
                        buffer.add_line(&line);
                    }
                    if self.safe_mode {
                        // Reset the crashed state once the configs ran.
                        buffer.add_line("set com_crashed 0");
                        self.safe_mode = false;
                    }
                    self.phase = ConfigPhase::Executing;
                }
                false
            }
            ConfigPhase::Executing => {
                if !buffer.is_empty() {
                    return false;
                }
                for (name, value) in &self.mount_values {
                    let _ = cvars.force_set(name, value);
                }
                // `in_nograb` is a debug-only flag: an old config carrying `seta in_nograb "1"`
                // (from when it was archived) must never silently disable mouse capture. Explicit
                // `+set in_nograb 1` on the command line still applies immediately below.
                if cvars.get_bool("in_nograb") == Some(true) {
                    let _ = cvars.set("in_nograb", "0");
                }
                // Configs saved before the modern crosshair defaults keep an untouched stock
                // crosshair; upgrade it once (customised crosshairs are left alone).
                crate::ui::crosshair::migrate_crosshair_defaults(cvars);
                if self.suppress_startup_vars_once {
                    self.suppress_startup_vars_once = false;
                } else {
                    // Override anything from the config files with command line args.
                    apply_startup_variables(cvars, startup);
                }
                if !self.startup_commands_queued {
                    for cmd in startup.commands() {
                        buffer.add_line(cmd);
                    }
                    self.startup_commands_queued = true;
                }
                self.phase = ConfigPhase::Loaded;
                true
            }
            ConfigPhase::Loaded => false,
        }
    }

    /// Marks the on-disk config as the last written text, so only real changes are written.
    fn sync_with_disk(&mut self, cvars: &CvarRegistry) {
        let rel = self.config_rel_path();
        self.last_written =
            home_game_dir(cvars).and_then(|dir| std::fs::read_to_string(dir.join(rel)).ok());
        // A profile `etconfig.cfg` freshly written by the first-launch onboarding wizard only
        // carries name/sensitivity/binds and must not mask first-run hardware auto-configuration
        // (`has_user_graphics_overrides` still protects any explicit graphics cvars).
        if self.last_written.is_some() && !self.seen_first_launch_wizard {
            self.had_existing_config = true;
        }
    }

    /// Waits for any queued background config writes to finish.
    pub fn flush_pending_writes(&mut self) {
        self.writer.flush();
    }

    /// The pending write when binds or archived cvars differ from the last write. The text is
    /// remembered even if the write then fails, so a broken homepath is not retried every second.
    fn next_write(&mut self, cvars: &CvarRegistry, binds: &KeyBindTable) -> Option<ConfigWriteJob> {
        let text = config_text(cvars, binds, false);
        if self.last_written.as_deref() == Some(text.as_str()) {
            return None;
        }
        let job = home_game_dir(cvars).map(|dir| ConfigWriteJob {
            dir,
            rel: self.config_rel_path(),
            text: text.clone(),
        });
        self.last_written = Some(text);
        job
    }

    /// Writes `etconfig.cfg` synchronously when binds or archived cvars differ from the last
    /// write. Returns `true` when the file was written.
    pub fn write_if_changed(&mut self, cvars: &CvarRegistry, binds: &KeyBindTable) -> bool {
        if self.read_only {
            return false;
        }
        // Drain any earlier background write so it cannot overwrite this synchronous write.
        self.writer.flush();
        self.next_write(cvars, binds)
            .is_some_and(|job| execute_config_write(&job))
    }

    /// Queues an asynchronous `etconfig.cfg` write on the background writer thread when binds
    /// or archived cvars differ from the last write, falling back to a synchronous write if
    /// the thread cannot be started. Returns `true` when a write was queued or performed.
    pub fn write_if_changed_async(&mut self, cvars: &CvarRegistry, binds: &KeyBindTable) -> bool {
        if self.read_only {
            return false;
        }
        let Some(job) = self.next_write(cvars, binds) else {
            return false;
        };
        match self.writer.enqueue(job) {
            Ok(()) => true,
            Err(job) => execute_config_write(&job),
        }
    }

    /// Writes the config now once loaded, else just drains queued writes.
    fn save_now(&mut self, cvars: &CvarRegistry, binds: &KeyBindTable) {
        if self.is_loaded() {
            self.write_if_changed(cvars, binds);
        } else {
            self.writer.flush();
        }
    }
}

fn write_pid_or_warn(dir: &Path) {
    if let Err(err) = profile::write_pid(dir, std::process::id()) {
        warn!("couldn't write {}: {err}", profile::PID_FILE);
    }
}

/// `MOUNT_CVARS` with their current non-empty values.
fn mount_values(cvars: &CvarRegistry) -> Vec<(String, String)> {
    MOUNT_CVARS
        .iter()
        .filter_map(|&n| {
            let value = cvars.get_str(n).filter(|v| !v.is_empty())?;
            Some((n.to_owned(), value.to_owned()))
        })
        .collect()
}

/// Bevy plugin for startup config execution, `+` commands and config persistence.
pub struct EtConfigPlugin;

impl Plugin for EtConfigPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ConfigState>()
            .init_resource::<StartupCommands>()
            .add_systems(
                Startup,
                apply_startup_variables_system.after(crate::ui::wizard::init_wizard_scan_system),
            )
            .add_systems(
                Update,
                (
                    config_startup_system.before(CmdSystems::Execute),
                    profile_command_system.after(CmdSystems::Execute),
                    persist_config_system.after(CmdSystems::Execute),
                ),
            )
            .add_systems(Last, write_config_on_exit_system);
    }
}

/// Registers the profile and crash-detection cvars (`Com_Init`).
pub fn register_profile_cvars(reg: &mut CvarRegistry) {
    let _ = reg.register("cl_profile", "", CvarFlags::TEMP);
    let _ = reg.register("cl_defaultProfile", "", CvarFlags::TEMP);
    let _ = reg.register("com_crashed", "0", CvarFlags::TEMP);
    let _ = reg.register("com_ignorecrash", "0", CvarFlags::empty());
    let pid = std::process::id().to_string();
    let _ = reg.register("com_pid", &pid, CvarFlags::ROM);
    // ET:Legacy `FS_Startup`: an extra game folder between `etmain` and `fs_game`.
    let _ = reg.register("fs_basegame", "", CvarFlags::INIT | CvarFlags::PROTECTED);
}

/// First `Com_StartupVariable(NULL)`: before any config, and after the wizard's path cvars.
fn apply_startup_variables_system(startup: Res<StartupCommands>, mut cvars: ResMut<CvarStore>) {
    let reg = &mut cvars.0;
    register_profile_cvars(reg);
    crate::hardware_profile::register_hardware_profile_cvars(reg);
    let home_unset = reg
        .get_str("fs_homepath")
        .is_none_or(|h| h.trim().is_empty());
    if home_unset || startup.variable("fs_homepath").is_some() {
        let home = startup.home_path(crate::ui::wizard::default_etgold_home_path);
        let _ = reg.force_set("fs_homepath", &home.display().to_string());
    }
    apply_startup_variables(reg, &startup);
}

/// The `fs_basegame` VFS layer name (empty = none).
fn current_base_game(cvars: &CvarRegistry) -> String {
    valid_game_dir(cvars.get_str("fs_basegame"))
        .unwrap_or_default()
        .to_owned()
}

fn current_game(cvars: &CvarRegistry) -> String {
    valid_game_dir(cvars.get_str("fs_game"))
        .unwrap_or(DEFAULT_GAME)
        .to_owned()
}

#[allow(clippy::too_many_arguments)]
fn config_startup_system(
    mut commands: Commands,
    mut state: ResMut<ConfigState>,
    mut confirmed: MessageReader<EtDataPathConfirmedEvent>,
    startup: Res<StartupCommands>,
    screen: Res<State<UiScreen>>,
    mut session: ResMut<ClientGameSession>,
    mut buffer: ResMut<CommandBuffer>,
    mut cvars: ResMut<CvarStore>,
    binds: Res<KeyBindTable>,
    mut console: ResMut<ConsoleState>,
    mut sysinfo: Option<ResMut<SystemInfoState>>,
) {
    if state.phase == ConfigPhase::Loaded
        && !cvars.is_changed()
        && !state.is_changed()
        && confirmed.is_empty()
    {
        return;
    }

    for ev in confirmed.read() {
        // The bridge mounts it; persist the chosen path as soon as configs are loaded.
        state.record_mount(ev.0.clone());
        state.write_now = true;
    }

    // `fs_game` changed (server systeminfo): remount and re-exec the game folder's config.
    let game = current_game(&cvars.0);
    if state
        .mounted
        .as_ref()
        .is_some_and(|m| !m.fs_game.eq_ignore_ascii_case(&game))
        && let Some(mounted) = state.mounted.clone()
    {
        if state.is_loaded() && !state.read_only {
            state.flush_pending_writes();
            let old_dir = mounted.home_path.join(&mounted.fs_game);
            let restored = cvars_without_server_overrides(&cvars.0, sysinfo.as_deref());
            let text = config_text(restored.as_ref().unwrap_or(&cvars.0), &binds, false);
            let rel = state.config_rel_path();
            if let Err(err) = write_file_in(&old_dir, &rel, &text) {
                warn!("Couldn't write {rel}: {err}");
            }
        }
        info!(from = %mounted.fs_game, to = %game, "fs_game changed; restarting filesystem");
        // The gamestate / systeminfo path normally mounted the server's game already, together
        // with its pure manifest: an unpure remount here would make `cp` fail the pure check.
        let already_mounted = session
            .vfs
            .as_deref()
            .map(|vfs| vfs.config().clone())
            .filter(|current| current.fs_game.eq_ignore_ascii_case(&game));
        let config = if let Some(current) = already_mounted {
            current
        } else {
            let config = VfsConfig::new(mounted.base_path, mounted.home_path, game)
                .with_base_game(current_base_game(&cvars.0));
            mount_vfs(&mut commands, &mut session, &config);
            // The fresh mount is unpure: make the next systeminfo pass reapply `sv_pure`.
            if let Some(sysinfo) = sysinfo.as_deref_mut() {
                sysinfo.invalidate_vfs_mount();
            }
            config
        };
        state.record_mount(config);
        state.restart_configs();
    }

    let data_ready = match state.phase {
        ConfigPhase::WaitingForData => {
            if *screen.get() == UiScreen::FirstLaunchWizard {
                state.seen_first_launch_wizard = true;
                false
            } else {
                state.frames_waiting = state.frames_waiting.saturating_add(1);
                session.vfs.is_some() || state.frames_waiting > NO_DATA_GRACE_FRAMES
            }
        }
        ConfigPhase::Executing => buffer.is_empty(),
        ConfigPhase::Loaded => false,
    };
    // Only touch the cvars when a step can happen, to keep `CvarStore` change detection quiet.
    if data_ready && state.step(true, &mut buffer, &mut cvars.0, &startup) {
        state.sync_with_disk(&cvars.0);
        state.write_now = true;
    }

    // Per-profile console history (`etl-history`).
    let history = state.history_path();
    if console.history_path != history {
        console.set_history_file(history);
    }
}

/// Returns a copy of `cvars` with any server-forced `sv_cvar` values reverted to the user's
/// backed-up values, or `None` when no `sv_cvar` backups are active.
fn cvars_without_server_overrides(
    cvars: &CvarRegistry,
    sysinfo: Option<&SystemInfoState>,
) -> Option<CvarRegistry> {
    let backups = sysinfo?.sv_cvars.backups();
    if backups.is_empty() {
        return None;
    }
    let mut snapshot = cvars.clone();
    for (name, original) in backups {
        match original {
            Some(value) => {
                let _ = snapshot.set_safe(name, value);
            }
            None => {
                let _ = snapshot.remove(name);
            }
        }
    }
    Some(snapshot)
}

fn persist_config_system(
    time: Res<Time>,
    mut state: ResMut<ConfigState>,
    cvars: Res<CvarStore>,
    binds: Res<KeyBindTable>,
    sysinfo: Option<Res<SystemInfoState>>,
    mut last_archive_gen: Local<Option<u64>>,
) {
    if !state.is_loaded() || state.read_only {
        return;
    }
    let archive_gen = cvars.0.archive_generation();
    let archive_changed = *last_archive_gen != Some(archive_gen);
    if archive_changed {
        *last_archive_gen = Some(archive_gen);
    }
    if archive_changed || binds.is_changed() {
        state.dirty = true;
    }
    let now = time.elapsed_secs_f64();
    if !state.write_now && (!state.dirty || now < state.next_write_check) {
        return;
    }
    state.write_now = false;
    state.dirty = false;
    state.next_write_check = now + WRITE_INTERVAL_SECS;
    let restored = cvars_without_server_overrides(&cvars.0, sysinfo.as_deref());
    state.write_if_changed_async(restored.as_ref().unwrap_or(&cvars.0), &binds);
}

fn write_config_on_exit_system(
    mut exits: MessageReader<AppExit>,
    mut state: ResMut<ConfigState>,
    mut cvars: ResMut<CvarStore>,
    binds: Res<KeyBindTable>,
    mut sysinfo: Option<ResMut<SystemInfoState>>,
) {
    if exits.is_empty() {
        return;
    }
    exits.clear();
    if let Some(sysinfo) = sysinfo.as_deref_mut()
        && !sysinfo.sv_cvars.backups().is_empty()
    {
        sysinfo.sv_cvars.restore(&mut cvars.0);
    }
    state.save_now(&cvars.0, &binds);
    state.remove_pid();
}

#[cfg(test)]
mod tests;
