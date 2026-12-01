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

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};

use bevy::prelude::*;
use etgold_cvar::{CmdArgs, ConfigCommand, CvarFlags, CvarRegistry, parse_cfg};
use etgold_shader::ShaderLibrary;
use etgold_vfs::{Vfs, VfsConfig, VfsError};

use crate::audio::AudioVfs;
use crate::bridge::ClientGameSession;
use crate::cmd::{
    CmdSystems, CommandBuffer, LocalCommandEvent, config_text, home_game_dir, write_file_in,
};
use crate::input::KeyBindTable;
use crate::net_features::SystemInfoState;
use crate::profile::{self, PidCheck};
use crate::render::MapVfsResource;
use crate::ui::{ConsoleState, CvarStore, EtDataPathConfirmedEvent, UiScreen};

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

/// Command-line `+` commands (`com_consoleLines`), e.g. `set name Foo`, `connect host:port`.
#[derive(Resource, Debug, Clone, Default, PartialEq, Eq)]
pub struct StartupCommands {
    /// One console line per `+` argument, without the `+`.
    pub lines: Vec<String>,
}

impl StartupCommands {
    /// `+set <name> <value...>` pairs in command-line order.
    #[must_use]
    pub fn variables(&self) -> Vec<(String, String)> {
        self.lines
            .iter()
            .map(|line| CmdArgs::tokenize(line))
            .filter(|args| args.argv(0).eq_ignore_ascii_case("set") && args.argc() >= 2)
            .map(|args| (args.argv(1).to_owned(), args.args_from(2)))
            .collect()
    }

    /// The last `+set` value for `name`.
    #[must_use]
    pub fn variable(&self, name: &str) -> Option<String> {
        self.variables()
            .into_iter()
            .rev()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v)
    }

    /// Non-`set` commands, run after the configs (`Com_AddStartupCommands`).
    #[must_use]
    pub fn commands(&self) -> Vec<&str> {
        self.lines
            .iter()
            .map(String::as_str)
            .filter(|line| {
                let args = CmdArgs::tokenize(line);
                !args.is_empty() && !args.argv(0).eq_ignore_ascii_case("set")
            })
            .collect()
    }

    /// `+set fs_homepath`, or `default`.
    #[must_use]
    pub fn home_path(&self, default: impl FnOnce() -> PathBuf) -> PathBuf {
        self.variable("fs_homepath")
            .filter(|h| !h.trim().is_empty())
            .map_or_else(default, |h| PathBuf::from(h.trim()))
    }

    /// `+set fs_game` when it is a valid directory name, else [`DEFAULT_GAME`].
    #[must_use]
    pub fn fs_game(&self) -> String {
        self.variable("fs_game")
            .map(|g| g.trim().to_owned())
            .filter(|g| valid_game_dir(g))
            .unwrap_or_else(|| DEFAULT_GAME.to_owned())
    }

    /// `+set fs_basegame` when it is a valid directory name, else empty (no basegame layer).
    #[must_use]
    pub fn fs_basegame(&self) -> String {
        self.variable("fs_basegame")
            .map(|g| g.trim().to_owned())
            .filter(|g| valid_game_dir(g))
            .unwrap_or_default()
    }
}

fn valid_game_dir(game: &str) -> bool {
    !game.is_empty() && !game.contains(['/', '\\']) && etgold_vfs::normalize_vfs_path(game).is_ok()
}

/// Quotes a command-line word for a console line when it would not survive tokenizing,
/// stripping embedded quotes and line breaks so a single argument cannot inject extra commands.
#[must_use]
pub fn quote_arg(arg: &str) -> String {
    if arg.is_empty() || arg.contains(|c: char| c.is_whitespace() || c == ';' || c == '"') {
        let clean: String = arg
            .chars()
            .filter(|c| !matches!(c, '"' | '\r' | '\n'))
            .collect();
        format!("\"{clean}\"")
    } else {
        arg.to_owned()
    }
}

/// Reads the `fs_basepath` saved in the profile's (`+set cl_profile` or the default profile)
/// or the pre-profile `<home>/<game>/etconfig.cfg`, falling back to `etmain`.
#[must_use]
pub fn persisted_base_path(home: &Path, game: &str, profile: Option<&str>) -> Option<PathBuf> {
    let mut games = vec![game];
    if !game.eq_ignore_ascii_case(DEFAULT_GAME) {
        games.push(DEFAULT_GAME);
    }
    games.into_iter().find_map(|g| {
        let game_dir = home.join(g);
        let name = profile::resolve_profile(&game_dir, profile);
        [config_rel_path(Some(&name)), CONFIG_NAME.to_owned()]
            .iter()
            .find_map(|rel| {
                let text = std::fs::read_to_string(game_dir.join(rel)).ok()?;
                parse_cfg(&text)
                    .into_iter()
                    .rev()
                    .find_map(|cmd| match cmd {
                        ConfigCommand::Set { name, value }
                        | ConfigCommand::SetA { name, value }
                            if name.eq_ignore_ascii_case("fs_basepath")
                                && !value.trim().is_empty() =>
                        {
                            Some(PathBuf::from(value.trim()))
                        }
                        _ => None,
                    })
            })
    })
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
            let shaders = Arc::new(ShaderLibrary::load_from_vfs(&vfs));
            let shared = Arc::new(vfs);
            session.vfs = Some(Arc::clone(&shared));
            commands.insert_resource(MapVfsResource {
                vfs: Arc::clone(&shared),
                shaders,
            });
            commands.insert_resource(AudioVfs(shared));
            true
        }
        Err(err) => {
            warn!(base = %config.base_path.display(), "Failed to mount VFS: {err}");
            false
        }
    }
}

/// Forces every `+set` variable (`Com_StartupVariable(NULL)`).
pub fn apply_startup_variables(cvars: &mut CvarRegistry, startup: &StartupCommands) {
    for (name, value) in startup.variables() {
        if let Err(err) = cvars.force_set(&name, &value) {
            warn!(cvar = %name, "+set failed: {err}");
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

/// Atomic `etconfig.cfg` write request for the background writer thread.
struct ConfigWriteJob {
    dir: PathBuf,
    rel: String,
    text: String,
}

enum ConfigWriterMsg {
    Write(ConfigWriteJob),
    Flush(mpsc::SyncSender<()>),
}

fn execute_config_write(job: &ConfigWriteJob) -> bool {
    match write_file_in(&job.dir, &job.rel, &job.text) {
        Ok(path) => {
            debug!(path = %path.display(), "Wrote config");
            true
        }
        Err(err) => {
            warn!("Couldn't write {}: {err}", job.rel);
            false
        }
    }
}

fn run_config_writer(rx: mpsc::Receiver<ConfigWriterMsg>) {
    while let Ok(msg) = rx.recv() {
        match msg {
            ConfigWriterMsg::Write(mut job) => {
                // Coalesce back-to-back writes already queued for the same file, stopping at
                // a flush barrier or a write to a different path.
                let mut pending_flush: Option<mpsc::SyncSender<()>> = None;
                let mut next_job: Option<ConfigWriteJob> = None;
                while let Ok(queued) = rx.try_recv() {
                    match queued {
                        ConfigWriterMsg::Write(newer)
                            if newer.dir == job.dir && newer.rel == job.rel =>
                        {
                            job = newer;
                        }
                        ConfigWriterMsg::Write(other) => {
                            next_job = Some(other);
                            break;
                        }
                        ConfigWriterMsg::Flush(ack) => {
                            pending_flush = Some(ack);
                            break;
                        }
                    }
                }
                execute_config_write(&job);
                if let Some(other) = next_job {
                    execute_config_write(&other);
                }
                if let Some(ack) = pending_flush {
                    let _ = ack.send(());
                }
            }
            ConfigWriterMsg::Flush(ack) => {
                let _ = ack.send(());
            }
        }
    }
}

/// Lightweight background writer thread (`etgold-config`) mirroring `etgold-logfile` in
/// [`crate::logging`]: spawned lazily on the first async write and joined cleanly on [`Drop`].
#[derive(Debug, Default)]
struct ConfigWriter {
    tx: Option<Mutex<mpsc::Sender<ConfigWriterMsg>>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl ConfigWriter {
    fn enqueue(&mut self, job: ConfigWriteJob) -> Result<(), ConfigWriteJob> {
        if self.tx.is_none() {
            let (tx, rx) = mpsc::channel::<ConfigWriterMsg>();
            match std::thread::Builder::new()
                .name("etgold-config".to_owned())
                .spawn(move || run_config_writer(rx))
            {
                Ok(handle) => {
                    self.tx = Some(Mutex::new(tx));
                    self.handle = Some(handle);
                }
                Err(err) => {
                    warn!("Couldn't spawn etgold-config writer thread: {err}");
                    return Err(job);
                }
            }
        }
        let send_result = {
            let Some(tx) = &self.tx else {
                return Err(job);
            };
            let Ok(guard) = tx.lock() else {
                return Err(job);
            };
            guard.send(ConfigWriterMsg::Write(job))
        };
        match send_result {
            Ok(()) => Ok(()),
            Err(mpsc::SendError(ConfigWriterMsg::Write(job))) => {
                self.tx = None;
                self.handle = None;
                Err(job)
            }
            Err(mpsc::SendError(ConfigWriterMsg::Flush(_))) => unreachable!(),
        }
    }

    fn flush(&mut self) {
        let Some(tx) = &self.tx else {
            return;
        };
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if tx
            .lock()
            .is_ok_and(|tx| tx.send(ConfigWriterMsg::Flush(ack_tx)).is_ok())
        {
            let _ = ack_rx.recv();
        }
    }
}

impl Drop for ConfigWriter {
    fn drop(&mut self) {
        // Dropping the sender lets the writer thread finish queued writes and exit cleanly.
        self.tx = None;
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Startup execution and config persistence state.
#[derive(Resource, Debug, Default)]
pub struct ConfigState {
    /// Current phase.
    pub phase: ConfigPhase,
    profile: Option<ActiveProfile>,
    profile_ready: bool,
    awaiting_initial_profile: bool,
    suppress_startup_vars_once: bool,
    game_restart: bool,
    crash_prompt: Option<String>,
    safe_mode: bool,
    frames_waiting: u32,
    mounted: Option<VfsConfig>,
    mount_values: Vec<(String, String)>,
    startup_commands_queued: bool,
    had_existing_config: bool,
    last_written: Option<String>,
    next_write_check: f64,
    write_now: bool,
    dirty: bool,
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

    /// Whether startup config/profile activation is paused waiting for the initial profile prompt.
    #[must_use]
    pub fn is_awaiting_initial_profile(&self) -> bool {
        self.awaiting_initial_profile
    }

    /// Pauses or resumes initial startup profile activation (used by `profile_create_initial`).
    pub fn set_awaiting_initial_profile(&mut self, awaiting: bool) {
        self.awaiting_initial_profile = awaiting;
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
        if let Err(err) = profile::write_pid(&dir, pid) {
            warn!("couldn't write {}: {err}", profile::PID_FILE);
        }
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
        if self.is_loaded() {
            self.write_if_changed(cvars, binds);
        } else {
            self.writer.flush();
        }
        self.remove_pid();
    }

    /// Live-switches to an existing profile without restarting the client: saves the current
    /// profile's config, hands off `profile.pid`, resets mutable cvars/binds to defaults, sets
    /// `cl_profile`, and queues `default.cfg` / `profiles/<target>/etconfig.cfg` / `autoexec.cfg`.
    pub fn switch_profile(
        &mut self,
        target: &str,
        cvars: &mut CvarRegistry,
        binds: &mut KeyBindTable,
        buffer: &mut CommandBuffer,
    ) -> Result<String, profile::ProfileError> {
        self.switch_profile_inner(target, cvars, binds, buffer, true)
    }

    fn switch_profile_inner(
        &mut self,
        target: &str,
        cvars: &mut CvarRegistry,
        binds: &mut KeyBindTable,
        buffer: &mut CommandBuffer,
        save_current: bool,
    ) -> Result<String, profile::ProfileError> {
        let game_dir = home_game_dir(cvars)
            .ok_or_else(|| profile::ProfileError::NotFound(target.to_owned()))?;
        let canonical = profile::find_profile(&game_dir, target)
            .ok_or_else(|| profile::ProfileError::NotFound(target.to_owned()))?;

        if save_current && self.is_loaded() && self.profile.is_some() {
            self.write_if_changed(cvars, binds);
        }

        let mount_values: Vec<(String, String)> = MOUNT_CVARS
            .iter()
            .filter_map(|&n| {
                let value = cvars.get_str(n).filter(|v| !v.is_empty())?;
                Some((n.to_owned(), value.to_owned()))
            })
            .collect();
        let default_profile = profile::read_default_profile(&game_dir);

        let new_dir = profile::ensure_profile(&game_dir, &canonical)?;
        if let Some(old) = self.profile.take()
            && old.dir != new_dir
        {
            profile::remove_pid(&old.dir);
        }
        if let Err(err) = profile::write_pid(&new_dir, std::process::id()) {
            warn!("couldn't write {}: {err}", profile::PID_FILE);
        }

        cvars.reset_all();
        *binds = KeyBindTable::default_et();
        for (name, value) in &mount_values {
            let _ = cvars.force_set(name, value);
        }
        let _ = cvars.force_set("cl_profile", &canonical);
        if let Some(default) = default_profile {
            let _ = cvars.force_set("cl_defaultProfile", &default);
        }

        self.mount_values = mount_values;
        self.profile = Some(ActiveProfile {
            name: canonical.clone(),
            dir: new_dir,
        });
        self.profile_ready = true;
        self.awaiting_initial_profile = false;
        self.crash_prompt = None;
        self.safe_mode = false;
        self.last_written = None;
        self.suppress_startup_vars_once = true;
        for line in startup_execs(Some(&canonical)) {
            buffer.add_line(&line);
        }
        self.phase = ConfigPhase::Executing;
        info!(profile = %canonical, "Switched active player profile");
        Ok(canonical)
    }

    /// Renames any profile — inactive or currently active — updating `cl_profile`,
    /// `cl_defaultProfile`, `defaultprofile.dat`, and `profile.pid` live without restart.
    pub fn rename_profile(
        &mut self,
        from: &str,
        to: &str,
        cvars: &mut CvarRegistry,
        binds: &KeyBindTable,
    ) -> Result<String, profile::ProfileError> {
        let game_dir =
            home_game_dir(cvars).ok_or_else(|| profile::ProfileError::NotFound(from.to_owned()))?;
        let canonical_from = profile::find_profile(&game_dir, from)
            .ok_or_else(|| profile::ProfileError::NotFound(from.to_owned()))?;
        let is_active = self
            .profile
            .as_ref()
            .is_some_and(|p| p.name.eq_ignore_ascii_case(&canonical_from))
            || profile::active_profile(cvars)
                .is_some_and(|a| a.eq_ignore_ascii_case(&canonical_from));

        if !is_active {
            let renamed = profile::rename_profile(&game_dir, &canonical_from, to, None)?;
            if let Some(default) = profile::read_default_profile(&game_dir) {
                let _ = cvars.force_set("cl_defaultProfile", &default);
            }
            return Ok(renamed);
        }

        let to_name = profile::sanitize_profile_name(to)
            .ok_or_else(|| profile::ProfileError::InvalidName(to.to_owned()))?;
        if !to_name.eq_ignore_ascii_case(&canonical_from)
            && let Some(existing) = profile::find_profile(&game_dir, &to_name)
        {
            return Err(profile::ProfileError::Exists(existing));
        }
        if canonical_from == to_name {
            return Ok(to_name);
        }

        if self.is_loaded() {
            self.write_if_changed(cvars, binds);
        } else {
            self.writer.flush();
        }

        let old_dir = profile::profile_dir(&game_dir, &canonical_from);
        let new_dir = profile::profile_dir(&game_dir, &to_name);
        profile::remove_pid(&old_dir);
        if let Err(err) = std::fs::rename(&old_dir, &new_dir) {
            let _ = profile::write_pid(&old_dir, std::process::id());
            return Err(err.into());
        }
        if let Err(err) = profile::write_pid(&new_dir, std::process::id()) {
            warn!("couldn't write {}: {err}", profile::PID_FILE);
        }
        if profile::read_default_profile(&game_dir)
            .is_some_and(|d| d.eq_ignore_ascii_case(&canonical_from))
        {
            profile::write_default_profile(&game_dir, &to_name)?;
            let _ = cvars.force_set("cl_defaultProfile", &to_name);
        }
        let _ = cvars.force_set("cl_profile", &to_name);
        self.profile = Some(ActiveProfile {
            name: to_name.clone(),
            dir: new_dir,
        });
        self.last_written = None;
        info!(from = %canonical_from, to = %to_name, "Renamed active player profile");
        Ok(to_name)
    }

    /// Deletes a profile. When deleting the active profile and at least one other profile exists,
    /// switches live to another profile first and returns `(deleted, Some(switched_to))`.
    /// Returns [`profile::ProfileError::Active`] if it is the sole remaining profile.
    pub fn delete_profile(
        &mut self,
        name: &str,
        cvars: &mut CvarRegistry,
        binds: &mut KeyBindTable,
        buffer: &mut CommandBuffer,
    ) -> Result<(String, Option<String>), profile::ProfileError> {
        let game_dir =
            home_game_dir(cvars).ok_or_else(|| profile::ProfileError::NotFound(name.to_owned()))?;
        let canonical = profile::find_profile(&game_dir, name)
            .ok_or_else(|| profile::ProfileError::NotFound(name.to_owned()))?;
        let is_active = self
            .profile
            .as_ref()
            .is_some_and(|p| p.name.eq_ignore_ascii_case(&canonical))
            || profile::active_profile(cvars).is_some_and(|a| a.eq_ignore_ascii_case(&canonical));

        if !is_active {
            let deleted = profile::delete_profile(&game_dir, &canonical, None)?;
            let next_default = profile::read_default_profile(&game_dir).unwrap_or_default();
            let _ = cvars.force_set("cl_defaultProfile", &next_default);
            return Ok((deleted, None));
        }

        let fallback = profile::read_default_profile(&game_dir)
            .filter(|d| !d.eq_ignore_ascii_case(&canonical))
            .and_then(|d| profile::find_profile(&game_dir, &d))
            .or_else(|| {
                profile::list_profiles(&game_dir)
                    .into_iter()
                    .find(|p| !p.eq_ignore_ascii_case(&canonical))
            });
        let Some(next_profile) = fallback else {
            return Err(profile::ProfileError::Active {
                action: "delete",
                name: canonical,
            });
        };

        let switched = self.switch_profile_inner(&next_profile, cvars, binds, buffer, false)?;
        let deleted = profile::delete_profile(&game_dir, &canonical, Some(&switched))?;
        if profile::read_default_profile(&game_dir).is_none()
            && profile::write_default_profile(&game_dir, &switched).is_ok()
        {
            let _ = cvars.force_set("cl_defaultProfile", &switched);
        }
        Ok((deleted, Some(switched)))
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
                    self.mount_values = MOUNT_CVARS
                        .iter()
                        .filter_map(|&n| {
                            let value = cvars.get_str(n).filter(|v| !v.is_empty())?;
                            Some((n.to_owned(), value.to_owned()))
                        })
                        .collect();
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
        if self.last_written.is_some() {
            self.had_existing_config = true;
        }
    }

    /// Waits for any queued background config writes to finish.
    pub fn flush_pending_writes(&mut self) {
        self.writer.flush();
    }

    /// Writes `etconfig.cfg` synchronously when binds or archived cvars differ from the last
    /// write. Returns `true` when the file was written.
    pub fn write_if_changed(&mut self, cvars: &CvarRegistry, binds: &KeyBindTable) -> bool {
        // Drain any earlier background write so it cannot overwrite this synchronous write.
        self.writer.flush();
        let text = config_text(cvars, binds, false);
        if self.last_written.as_deref() == Some(text.as_str()) {
            return false;
        }
        let rel = self.config_rel_path();
        let written = match home_game_dir(cvars) {
            Some(dir) => execute_config_write(&ConfigWriteJob {
                dir,
                rel,
                text: text.clone(),
            }),
            None => false,
        };
        // Remember the text even on failure so a broken homepath is not retried every second.
        self.last_written = Some(text);
        written
    }

    /// Queues an asynchronous `etconfig.cfg` write on the background writer thread when binds
    /// or archived cvars differ from the last write, falling back to a synchronous write if
    /// the thread cannot be started. Returns `true` when a write was queued or performed.
    pub fn write_if_changed_async(&mut self, cvars: &CvarRegistry, binds: &KeyBindTable) -> bool {
        let text = config_text(cvars, binds, false);
        if self.last_written.as_deref() == Some(text.as_str()) {
            return false;
        }
        let rel = self.config_rel_path();
        let scheduled = match home_game_dir(cvars) {
            Some(dir) => {
                let job = ConfigWriteJob {
                    dir,
                    rel,
                    text: text.clone(),
                };
                match self.writer.enqueue(job) {
                    Ok(()) => true,
                    Err(job) => execute_config_write(&job),
                }
            }
            None => false,
        };
        // Remember the text even on failure so a broken homepath is not retried every second.
        self.last_written = Some(text);
        scheduled
    }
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

/// First `Com_StartupVariable(NULL)`: before any config, and after the wizard's path cvars.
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

/// The `fs_basegame` VFS layer name (empty = none).
fn current_base_game(cvars: &CvarRegistry) -> String {
    cvars
        .get_str("fs_basegame")
        .map(str::trim)
        .filter(|g| valid_game_dir(g))
        .unwrap_or_default()
        .to_owned()
}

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

fn current_game(cvars: &CvarRegistry) -> String {
    cvars
        .get_str("fs_game")
        .map(str::trim)
        .filter(|g| valid_game_dir(g))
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
        if state.is_loaded() {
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
            if state.awaiting_initial_profile || *screen.get() == UiScreen::FirstLaunchWizard {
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
    if !state.is_loaded() {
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

/// Console profile commands that act on the live session ([`run_profile_command`]).
pub const PROFILE_SESSION_COMMANDS: &[&str] = &["profile_load", "profile_rename", "profile_delete"];

/// `profile_load`, `profile_rename` and `profile_delete` from the console, through the same
/// [`ConfigState`] paths as the Profile Manager (live switch, active-profile rename / delete,
/// `cl_defaultProfile` and `profile.pid` upkeep). `None` for other commands.
pub fn run_profile_command(
    state: &mut ConfigState,
    args: &CmdArgs,
    cvars: &mut CvarRegistry,
    binds: &mut KeyBindTable,
    buffer: &mut CommandBuffer,
) -> Option<String> {
    let result = match args.argv(0).to_ascii_lowercase().as_str() {
        "profile_load" => state
            .switch_profile(args.argv(1), cvars, binds, buffer)
            .map(|n| format!("Loaded profile \"{n}\".")),
        "profile_rename" => state
            .rename_profile(args.argv(1), args.argv(2), cvars, binds)
            .map(|n| format!("Renamed \"{}\" to \"{n}\".", args.argv(1))),
        "profile_delete" => state
            .delete_profile(args.argv(1), cvars, binds, buffer)
            .map(|(deleted, switched)| match switched {
                Some(next) => format!("Deleted profile \"{deleted}\"; switched to \"{next}\"."),
                None => format!("Deleted profile \"{deleted}\"."),
            }),
        _ => return None,
    };
    Some(result.unwrap_or_else(|err| format!("^1{err}")))
}

fn profile_command_system(
    mut local: MessageReader<LocalCommandEvent>,
    mut state: ResMut<ConfigState>,
    mut cvars: ResMut<CvarStore>,
    mut binds: ResMut<KeyBindTable>,
    mut buffer: ResMut<CommandBuffer>,
    mut console: ResMut<ConsoleState>,
) {
    for ev in local.read() {
        // Only touch the resources for profile commands, keeping change detection quiet.
        if !PROFILE_SESSION_COMMANDS.contains(&ev.name().as_str()) {
            continue;
        }
        if let Some(line) =
            run_profile_command(&mut state, &ev.0, &mut cvars.0, &mut binds, &mut buffer)
        {
            console.push_line(line);
        }
    }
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
    if state.is_loaded() {
        state.write_if_changed(&cvars.0, &binds);
    } else {
        state.flush_pending_writes();
    }
    state.remove_pid();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::{CmdContext, CommandRegistry, execute_frame};
    use crate::input::KButtons;
    use crate::ui::ConsoleState;
    use etgold_cvar::CvarFlags;

    fn temp_home(label: &str) -> PathBuf {
        let name = format!("etgold-config-{label}-{}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(DEFAULT_GAME)).unwrap();
        dir
    }

    fn client_cvars(home: &Path, basepath: &str) -> CvarRegistry {
        let mut cv = CvarRegistry::new();
        cv.register("name", "ETPlayer", CvarFlags::ARCHIVE | CvarFlags::USERINFO)
            .unwrap();
        cv.register_f32("sensitivity", 2.5, CvarFlags::ARCHIVE)
            .unwrap();
        cv.register_i32("cg_fov", 90, CvarFlags::ARCHIVE).unwrap();
        cv.register("fs_basepath", "", CvarFlags::ARCHIVE).unwrap();
        cv.register("fs_homepath", "", CvarFlags::ARCHIVE).unwrap();
        cv.register("fs_game", DEFAULT_GAME, CvarFlags::INIT)
            .unwrap();
        cv.set("fs_homepath", home.to_str().unwrap()).unwrap();
        cv.set("fs_basepath", basepath).unwrap();
        cv
    }

    /// A client "launch": steps the startup machine and runs the command buffer each frame.
    struct Client {
        state: ConfigState,
        buffer: CommandBuffer,
        registry: CommandRegistry,
        cvars: CvarRegistry,
        binds: KeyBindTable,
        buttons: KButtons,
        console: ConsoleState,
        dispatched: Vec<CmdArgs>,
    }

    impl Client {
        /// `basepath` is the directory the launcher mounted (`""` when none).
        fn launch(home: &Path, startup: &StartupCommands, basepath: &str) -> Self {
            let mut client = Self::start(home, startup, basepath);
            client.frames(startup, 10);
            assert!(client.state.is_loaded());
            client
        }

        fn start(home: &Path, startup: &StartupCommands, basepath: &str) -> Self {
            let mut client = Self {
                state: ConfigState::default(),
                buffer: CommandBuffer::new(),
                registry: CommandRegistry::with_builtins(),
                cvars: client_cvars(home, basepath),
                binds: KeyBindTable::default_et(),
                buttons: KButtons::default(),
                console: ConsoleState::default(),
                dispatched: Vec::new(),
            };
            client.console.scrollback.clear();
            register_profile_cvars(&mut client.cvars);
            apply_startup_variables(&mut client.cvars, startup);
            client
        }

        fn frames(&mut self, startup: &StartupCommands, count: usize) {
            for _ in 0..count {
                self.state
                    .step(true, &mut self.buffer, &mut self.cvars, startup);
                let mut ctx = CmdContext {
                    buffer: &mut self.buffer,
                    registry: &self.registry,
                    cvars: &mut self.cvars,
                    binds: &mut self.binds,
                    buttons: &mut self.buttons,
                    console: &mut self.console,
                    vfs: None,
                    connected: false,
                    dispatched: Vec::new(),
                    forwarded: Vec::new(),
                };
                execute_frame(&mut ctx);
                self.dispatched.extend(ctx.dispatched);
            }
        }

        /// Clean shutdown: persist and drop the pid file.
        fn quit(mut self) {
            self.state.write_if_changed(&self.cvars, &self.binds);
            self.state.remove_pid();
        }
    }

    #[test]
    fn startup_exec_order_and_command_line_overrides() {
        let home = temp_home("order");
        let game = home.join(DEFAULT_GAME);
        std::fs::write(game.join("default.cfg"), "seta cg_fov 80\necho default\n").unwrap();
        std::fs::write(
            game.join(CONFIG_NAME),
            "seta cg_fov 100\nseta name FromConfig\nseta fs_basepath /old\necho etconfig\n",
        )
        .unwrap();
        std::fs::write(game.join("autoexec.cfg"), "echo autoexec\n").unwrap();

        let startup = StartupCommands {
            lines: vec!["set name Foo".into(), "connect 127.0.0.1:27960".into()],
        };
        let client = Client::launch(&home, &startup, "/mounted");
        let printed: Vec<String> = client.console.scrollback.iter().cloned().collect();
        assert_eq!(
            printed,
            vec![
                "execing default.cfg",
                "default",
                "execing profiles/default/etconfig.cfg",
                "etconfig",
                "execing autoexec.cfg",
                "autoexec",
            ]
        );
        assert_eq!(client.cvars.get_i32("cg_fov"), Some(100));
        assert_eq!(
            client.cvars.get_str("name"),
            Some("Foo"),
            "+set beats the config"
        );
        // The mounted data path wins over the stale one in etconfig.cfg.
        assert_eq!(client.cvars.get_str("fs_basepath"), Some("/mounted"));
        // `+connect` runs once, after the configs.
        let local: Vec<(&str, &str)> = client
            .dispatched
            .iter()
            .map(|a| (a.argv(0), a.argv(1)))
            .collect();
        assert_eq!(local, vec![("connect", "127.0.0.1:27960")]);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn server_game_switch_execs_only_the_new_game_config() {
        let home = temp_home("gameswitch");
        let startup = StartupCommands {
            lines: vec!["set fs_game etmain".into()],
        };
        let mut client = Client::launch(&home, &startup, "");
        client.binds.bind_name("k", "+attack");
        let legacy = home.join("legacy");
        let profile_dir = legacy.join("profiles").join("default");
        std::fs::create_dir_all(&profile_dir).unwrap();
        std::fs::write(legacy.join("default.cfg"), "unbindall\necho default\n").unwrap();
        std::fs::write(legacy.join("autoexec.cfg"), "echo autoexec\n").unwrap();
        std::fs::write(
            profile_dir.join(CONFIG_NAME),
            "seta cg_fov 110\necho legacy\n",
        )
        .unwrap();

        // A server's systeminfo switched the game folder (`FS_ConditionalRestart`).
        client.cvars.force_set("fs_game", "legacy").unwrap();
        client.state.restart_configs();
        client.console.scrollback.clear();
        client.frames(&startup, 10);
        assert!(client.state.is_loaded());

        let printed: Vec<String> = client.console.scrollback.iter().cloned().collect();
        assert_eq!(
            printed,
            vec!["execing profiles/default/etconfig.cfg", "legacy"],
            "only the game folder's etconfig.cfg runs (FS_Restart)"
        );
        assert_eq!(client.cvars.get_i32("cg_fov"), Some(110));
        assert_eq!(client.binds.get_by_name("k"), Some("+attack"));
        assert_eq!(
            client.cvars.get_str("fs_game"),
            Some("legacy"),
            "+set fs_game does not undo the server's game"
        );
        // The next (non-game) restart runs the full startup sequence again.
        assert!(!client.state.game_restart);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn sensitivity_binds_and_basepath_survive_restart() {
        let home = temp_home("persist");
        let startup = StartupCommands::default();

        let mut first = Client::launch(&home, &startup, "");
        first.state.sync_with_disk(&first.cvars);
        first.cvars.set("sensitivity", "4.5").unwrap();
        first.cvars.set("fs_basepath", "/games/et").unwrap();
        first.binds.bind_name("k", "+attack");
        first.binds.unbind_name("w");
        assert!(first.state.write_if_changed(&first.cvars, &first.binds));
        assert!(
            !first.state.write_if_changed(&first.cvars, &first.binds),
            "unchanged"
        );

        let second = Client::launch(&home, &startup, "");
        assert_eq!(second.cvars.get_f32("sensitivity"), Some(4.5));
        assert_eq!(second.binds.get_by_name("k"), Some("+attack"));
        assert_eq!(second.binds.get_by_name("w"), None);
        assert_eq!(second.binds, first.binds);

        assert_eq!(
            persisted_base_path(&home, DEFAULT_GAME, None),
            Some(PathBuf::from("/games/et"))
        );
        assert_eq!(
            persisted_base_path(&home, "legacy", None),
            Some(PathBuf::from("/games/et")),
            "falls back to etmain"
        );
        assert_eq!(
            persisted_base_path(&home.join("nope"), DEFAULT_GAME, None),
            None
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn startup_commands_split_sets_from_commands() {
        let startup = StartupCommands {
            lines: vec![
                "set name \"Foo Bar\"".into(),
                "exec my.cfg".into(),
                "set fs_game legacy".into(),
                "set fs_homepath /tmp/h".into(),
                "connect host:27960".into(),
            ],
        };
        assert_eq!(
            startup.variables(),
            vec![
                ("name".to_owned(), "Foo Bar".to_owned()),
                ("fs_game".to_owned(), "legacy".to_owned()),
                ("fs_homepath".to_owned(), "/tmp/h".to_owned()),
            ]
        );
        assert_eq!(
            startup.commands(),
            vec!["exec my.cfg", "connect host:27960"]
        );
        assert_eq!(startup.fs_game(), "legacy");
        assert_eq!(
            startup.home_path(|| PathBuf::from("/d")),
            PathBuf::from("/tmp/h")
        );

        let bad = StartupCommands {
            lines: vec!["set fs_game ../x".into()],
        };
        assert_eq!(bad.fs_game(), DEFAULT_GAME);
        assert_eq!(bad.home_path(|| PathBuf::from("/d")), PathBuf::from("/d"));
        assert_eq!(quote_arg("a b"), "\"a b\"");
    }

    #[test]
    fn fs_basegame_is_an_init_cvar_set_from_the_command_line() {
        let startup = StartupCommands {
            lines: vec!["set fs_basegame basemod".into()],
        };
        assert_eq!(startup.fs_basegame(), "basemod");
        let bad = StartupCommands {
            lines: vec!["set fs_basegame ../x".into()],
        };
        assert_eq!(bad.fs_basegame(), "");

        let mut reg = CvarRegistry::new();
        register_profile_cvars(&mut reg);
        assert_eq!(current_base_game(&reg), "");
        apply_startup_variables(&mut reg, &startup);
        assert_eq!(current_base_game(&reg), "basemod");
        assert!(reg.set("fs_basegame", "other").is_err(), "CVAR_INIT");
        let config = VfsConfig::new("/b", "/h", "legacy").with_base_game(current_base_game(&reg));
        assert_eq!(config.fs_basegame.as_deref(), Some("basemod"));
        assert_eq!(quote_arg("host:27960"), "host:27960");
    }

    #[test]
    fn two_profiles_keep_separate_names_binds_and_history() {
        let home = temp_home("profiles");
        let game = home.join(DEFAULT_GAME);
        let alice = StartupCommands {
            lines: vec!["set cl_profile alice".into()],
        };
        let bob = StartupCommands {
            lines: vec!["set cl_profile bob".into()],
        };

        let mut first = Client::launch(&home, &alice, "");
        assert_eq!(first.cvars.get_str("cl_profile"), Some("alice"));
        first.cvars.set("name", "^1Alice").unwrap();
        first.binds.bind_name("k", "say alice");
        first.quit();

        let mut second = Client::launch(&home, &bob, "");
        assert_eq!(
            second.cvars.get_str("name"),
            Some("ETPlayer"),
            "fresh profile"
        );
        second.cvars.set("name", "Bob").unwrap();
        second.binds.bind_name("k", "say bob");
        let history = second.state.history_path().unwrap();
        assert_eq!(history, game.join("profiles/bob/etl-history"));
        second.quit();

        // The first profile became the default; it loads without `+set cl_profile`.
        let again = Client::launch(&home, &StartupCommands::default(), "");
        assert_eq!(again.state.profile().unwrap().name, "alice");
        assert_eq!(again.cvars.get_str("cl_defaultProfile"), Some("alice"));
        assert_eq!(again.cvars.get_str("name"), Some("^1Alice"));
        assert_eq!(again.binds.get_by_name("k"), Some("say alice"));
        again.quit();
        let again = Client::launch(&home, &bob, "");
        assert_eq!(again.cvars.get_str("name"), Some("Bob"));
        assert_eq!(again.binds.get_by_name("k"), Some("say bob"));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn crashed_session_offers_safe_mode() {
        let home = temp_home("crash");
        let profile_dir = home.join(DEFAULT_GAME).join("profiles").join("p");
        std::fs::create_dir_all(&profile_dir).unwrap();
        std::fs::write(
            profile_dir.join(CONFIG_NAME),
            "seta r_mode \"4\" unsafe\nseta cg_fov 100\n",
        )
        .unwrap();
        // A killed process left its pid behind.
        let stale = std::process::id().wrapping_add(1);
        std::fs::write(profile_dir.join(profile::PID_FILE), stale.to_string()).unwrap();

        let startup = StartupCommands {
            lines: vec!["set cl_profile p".into()],
        };
        let mut client = Client::start(&home, &startup, "");
        client
            .cvars
            .register("r_mode", "-1", CvarFlags::ARCHIVE | CvarFlags::UNSAFE)
            .unwrap();
        client.frames(&startup, 5);
        assert_eq!(
            client.state.crash_prompt(),
            Some("p"),
            "configs wait for the answer"
        );
        assert!(!client.state.is_loaded());
        let pid = std::fs::read_to_string(profile_dir.join(profile::PID_FILE)).unwrap();
        assert_eq!(
            pid,
            std::process::id().to_string(),
            "our pid replaces the stale one"
        );

        client.state.answer_crash_prompt(true);
        client.frames(&startup, 5);
        assert!(client.state.is_loaded());
        assert_eq!(
            client.cvars.get_i32("r_mode"),
            Some(-1),
            "unsafe cvar kept its default"
        );
        assert_eq!(client.cvars.get_i32("cg_fov"), Some(100));
        assert_eq!(client.cvars.get_bool("com_crashed"), Some(false));
        assert!(
            client
                .console
                .scrollback
                .iter()
                .any(|l| l.contains("r_mode is unsafe"))
        );

        // A clean exit removes the pid file: no prompt next time.
        client.quit();
        assert!(!profile_dir.join(profile::PID_FILE).exists());
        let next = Client::launch(&home, &startup, "");
        assert_eq!(next.state.crash_prompt(), None);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn live_profile_switch_saves_old_and_loads_new_without_restart() {
        let home = temp_home("live_switch");
        let game = home.join(DEFAULT_GAME);
        profile::create_profile_with_settings(&game, "Alice", "^1Alice", 4.0, false).unwrap();
        profile::create_profile_with_settings(&game, "Bob", "^4Bob", 1.8, true).unwrap();

        let startup = StartupCommands {
            lines: vec![
                "set cl_profile Alice".into(),
                "set name StartupOverride".into(),
            ],
        };
        let mut client = Client::launch(&home, &startup, "/mounted");
        assert_eq!(client.cvars.get_str("cl_profile"), Some("Alice"));
        assert_eq!(client.cvars.get_str("name"), Some("StartupOverride"));
        client.cvars.set("name", "^1AliceLive").unwrap();
        client.binds.bind_name("k", "say alice_live");

        let switched = client
            .state
            .switch_profile(
                "bob",
                &mut client.cvars,
                &mut client.binds,
                &mut client.buffer,
            )
            .unwrap();
        assert_eq!(switched, "Bob");
        client.frames(&startup, 8);
        assert!(client.state.is_loaded());
        assert_eq!(client.cvars.get_str("cl_profile"), Some("Bob"));
        assert_eq!(client.cvars.get_str("name"), Some("^4Bob"));
        assert_eq!(client.cvars.get_f32("sensitivity"), Some(1.8));
        assert!(client.cvars.get_f32("m_pitch").unwrap() < 0.0);
        assert_eq!(client.cvars.get_str("fs_basepath"), Some("/mounted"));
        assert_eq!(client.binds.get_by_name("k"), None);
        assert!(
            !profile::profile_dir(&game, "Alice")
                .join(profile::PID_FILE)
                .exists()
        );
        assert!(
            profile::profile_dir(&game, "Bob")
                .join(profile::PID_FILE)
                .exists()
        );

        // Switching back to Alice restores the live edits saved before leaving Alice.
        client
            .state
            .switch_profile(
                "Alice",
                &mut client.cvars,
                &mut client.binds,
                &mut client.buffer,
            )
            .unwrap();
        client.frames(&startup, 8);
        assert_eq!(client.cvars.get_str("name"), Some("^1AliceLive"));
        assert_eq!(client.binds.get_by_name("k"), Some("say alice_live"));
        client.quit();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn live_rename_and_delete_active_profile() {
        let home = temp_home("live_rename_delete");
        let game = home.join(DEFAULT_GAME);
        let startup = StartupCommands::default();
        let mut client = Client::launch(&home, &startup, "");
        assert_eq!(client.cvars.get_str("cl_profile"), Some("default"));

        // Rename active "default" profile live without restart.
        let renamed = client
            .state
            .rename_profile("default", "Commander", &mut client.cvars, &client.binds)
            .unwrap();
        assert_eq!(renamed, "Commander");
        assert_eq!(client.cvars.get_str("cl_profile"), Some("Commander"));
        assert_eq!(client.cvars.get_str("cl_defaultProfile"), Some("Commander"));
        assert_eq!(profile::list_profiles(&game), vec!["Commander"]);
        assert!(
            profile::profile_dir(&game, "Commander")
                .join(profile::PID_FILE)
                .exists()
        );

        // Cannot delete the sole remaining active profile.
        assert!(matches!(
            client.state.delete_profile(
                "Commander",
                &mut client.cvars,
                &mut client.binds,
                &mut client.buffer,
            ),
            Err(profile::ProfileError::Active { .. })
        ));

        // Once another profile exists, deleting the active profile switches live and removes it.
        profile::create_profile_with_settings(&game, "Scout", "^2Scout", 3.0, false).unwrap();
        let (deleted, switched) = client
            .state
            .delete_profile(
                "Commander",
                &mut client.cvars,
                &mut client.binds,
                &mut client.buffer,
            )
            .unwrap();
        assert_eq!(deleted, "Commander");
        assert_eq!(switched.as_deref(), Some("Scout"));
        client.frames(&startup, 8);
        assert_eq!(client.cvars.get_str("cl_profile"), Some("Scout"));
        assert_eq!(client.cvars.get_str("cl_defaultProfile"), Some("Scout"));
        assert_eq!(client.cvars.get_str("name"), Some("^2Scout"));
        assert_eq!(profile::list_profiles(&game), vec!["Scout"]);

        client.quit();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn safe_mode_keeps_display_and_visual_lab_cvars_at_defaults() {
        let home = temp_home("crash_display");
        let profile_dir = home.join(DEFAULT_GAME).join("profiles").join("p");
        std::fs::create_dir_all(&profile_dir).unwrap();
        std::fs::write(
            profile_dir.join(CONFIG_NAME),
            "seta r_fullscreen \"1\"\nseta r_customwidth \"7680\"\nseta r_scale \"3\"\n\
             seta r_expIbl \"1\"\nseta r_ssao \"1\"\nseta cg_fov 100\n",
        )
        .unwrap();
        let stale = std::process::id().wrapping_add(1);
        std::fs::write(profile_dir.join(profile::PID_FILE), stale.to_string()).unwrap();

        let startup = StartupCommands {
            lines: vec!["set cl_profile p".into()],
        };
        let mut client = Client::start(&home, &startup, "");
        for (name, default) in [
            ("r_fullscreen", "0"),
            ("r_customwidth", "1280"),
            ("r_scale", "1"),
            ("r_expIbl", "0"),
            ("r_ssao", "0"),
        ] {
            client
                .cvars
                .register(name, default, CvarFlags::ARCHIVE)
                .unwrap();
        }
        client.frames(&startup, 3);
        client.state.answer_crash_prompt(true);
        client.frames(&startup, 5);
        assert!(client.state.is_loaded());
        for (name, default) in [
            ("r_fullscreen", "0"),
            ("r_customwidth", "1280"),
            ("r_scale", "1"),
            ("r_expIbl", "0"),
            ("r_ssao", "0"),
        ] {
            assert_eq!(
                client.cvars.get_str(name),
                Some(default),
                "{name} kept safe"
            );
            assert!(
                client
                    .cvars
                    .get(name)
                    .unwrap()
                    .flags()
                    .contains(CvarFlags::UNSAFE)
            );
        }
        assert_eq!(client.cvars.get_i32("cg_fov"), Some(100));
        // They are archived with the `unsafe` marker once changed again.
        client.cvars.set("r_fullscreen", "1").unwrap();
        assert!(
            client
                .cvars
                .archive_cfg()
                .contains("seta r_fullscreen \"1\" unsafe")
        );
        client.quit();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn console_profile_commands_use_the_live_session_paths() {
        let home = temp_home("console_profiles");
        let game = home.join(DEFAULT_GAME);
        let startup = StartupCommands::default();
        let mut client = Client::launch(&home, &startup, "");
        assert_eq!(client.cvars.get_str("cl_profile"), Some("default"));

        let run = |client: &mut Client, line: &str| -> Vec<String> {
            client.buffer.add_line(line);
            client.dispatched.clear();
            client.frames(&startup, 1);
            let dispatched = std::mem::take(&mut client.dispatched);
            let mut out = Vec::new();
            for args in &dispatched {
                if let Some(text) = run_profile_command(
                    &mut client.state,
                    args,
                    &mut client.cvars,
                    &mut client.binds,
                    &mut client.buffer,
                ) {
                    out.push(text);
                }
            }
            client.frames(&startup, 6);
            out
        };

        run(&mut client, "profile_create Bob");
        assert_eq!(
            run(&mut client, "profile_load bob"),
            vec!["Loaded profile \"Bob\"."]
        );
        assert_eq!(client.cvars.get_str("cl_profile"), Some("Bob"));
        assert!(
            profile::profile_dir(&game, "Bob")
                .join(profile::PID_FILE)
                .exists()
        );

        // Renaming the active profile works live and moves its pid file.
        assert_eq!(
            run(&mut client, "profile_rename Bob Robert"),
            vec!["Renamed \"Bob\" to \"Robert\"."]
        );
        assert_eq!(client.cvars.get_str("cl_profile"), Some("Robert"));
        assert!(
            profile::profile_dir(&game, "Robert")
                .join(profile::PID_FILE)
                .exists()
        );

        // Renaming the default profile keeps `cl_defaultProfile` in sync.
        run(&mut client, "profile_rename default Main");
        assert_eq!(client.cvars.get_str("cl_defaultProfile"), Some("Main"));

        // Deleting the active profile switches to the default one.
        assert_eq!(
            run(&mut client, "profile_delete Robert"),
            vec!["Deleted profile \"Robert\"; switched to \"Main\"."]
        );
        assert_eq!(client.cvars.get_str("cl_profile"), Some("Main"));
        assert!(profile::find_profile(&game, "Robert").is_none());

        // Unknown profiles are rejected before reaching the session.
        assert!(run(&mut client, "profile_load nobody").is_empty());
        assert!(
            client
                .console
                .scrollback
                .iter()
                .any(|l| l.contains("nobody"))
        );
        client.quit();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn handoff_writes_config_and_releases_pid_before_restart() {
        let home = temp_home("handoff");
        let startup = StartupCommands::default();
        let mut client = Client::launch(&home, &startup, "");
        let dir = client.state.profile().unwrap().dir.clone();
        assert!(dir.join(profile::PID_FILE).exists());
        client.cvars.set("cg_fov", "123").unwrap();
        client.state.prepare_handoff(&client.cvars, &client.binds);
        assert!(!dir.join(profile::PID_FILE).exists());
        let written = std::fs::read_to_string(dir.join(CONFIG_NAME)).unwrap();
        assert!(written.contains("seta cg_fov \"123\""));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn quote_arg_strips_newlines_and_quotes() {
        assert_eq!(quote_arg("plain"), "plain");
        assert_eq!(quote_arg("a b"), "\"a b\"");
        assert_eq!(quote_arg("foo\nquit"), "\"fooquit\"");
        assert_eq!(quote_arg("foo\r\nquit"), "\"fooquit\"");
        assert_eq!(quote_arg("a \"b\"\r\n; quit"), "\"a b; quit\"");
        let parsed = CmdArgs::tokenize(&format!("set name {}", quote_arg("ET\r\nquit")));
        assert_eq!(parsed.tokens(), ["set", "name", "ETquit"]);
    }

    #[test]
    fn server_forced_sv_cvars_are_not_persisted_on_save_or_exit() {
        let home = temp_home("svcvar_persist");
        let startup = StartupCommands::default();
        let mut client = Client::launch(&home, &startup, "");
        let dir = client.state.profile().unwrap().dir.clone();

        client.cvars.set("cg_fov", "110").unwrap();
        let mut sysinfo = SystemInfoState::default();
        sysinfo
            .sv_cvars
            .update(r"\N\1\V0\0 cg_fov 90", &client.cvars);
        sysinfo.sv_cvars.apply(&mut client.cvars);
        assert_eq!(client.cvars.get_str("cg_fov"), Some("90"));

        // Periodic persistence must keep the user's original value, not the server-forced one.
        let snapshot = cvars_without_server_overrides(&client.cvars, Some(&sysinfo))
            .expect("active sv_cvar backups produce a restored snapshot");
        assert_eq!(snapshot.get_str("cg_fov"), Some("110"));
        assert!(client.state.write_if_changed(&snapshot, &client.binds));
        let written = std::fs::read_to_string(dir.join(CONFIG_NAME)).unwrap();
        assert!(written.contains("seta cg_fov \"110\""), "{written}");
        assert!(!written.contains("seta cg_fov \"90\""), "{written}");

        // Exit system restores live cvars before persisting `etconfig.cfg`.
        let mut app = App::new();
        app.add_message::<AppExit>()
            .insert_resource(client.state)
            .insert_resource(CvarStore(client.cvars))
            .insert_resource(client.binds)
            .insert_resource(sysinfo)
            .add_systems(Last, write_config_on_exit_system);
        app.world_mut().write_message(AppExit::Success);
        app.update();

        assert_eq!(
            app.world().resource::<CvarStore>().0.get_str("cg_fov"),
            Some("110")
        );
        let written_on_exit = std::fs::read_to_string(dir.join(CONFIG_NAME)).unwrap();
        assert!(
            written_on_exit.contains("seta cg_fov \"110\""),
            "{written_on_exit}"
        );
        assert!(
            !written_on_exit.contains("seta cg_fov \"90\""),
            "{written_on_exit}"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn persist_config_ignores_non_archived_cvars_and_writes_async() {
        let home = temp_home("async_persist");
        let startup = StartupCommands::default();
        let mut client = Client::launch(&home, &startup, "");
        client
            .cvars
            .register("cl_demooffset", "0", CvarFlags::ROM)
            .unwrap();
        let dir = client.state.profile().unwrap().dir.clone();

        let mut app = App::new();
        app.init_resource::<Time>()
            .insert_resource(client.state)
            .insert_resource(CvarStore(client.cvars))
            .insert_resource(client.binds)
            .add_systems(Update, persist_config_system);

        // Initial loaded pass writes via the background thread and clears `dirty`.
        app.update();
        assert!(!app.world().resource::<ConfigState>().dirty);
        app.world_mut()
            .resource_mut::<ConfigState>()
            .flush_pending_writes();
        assert!(dir.join(CONFIG_NAME).exists());

        // Non-archived cvar updates must not mark `ConfigState` dirty.
        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .force_set("cl_demooffset", "65536")
            .unwrap();
        app.update();
        assert!(!app.world().resource::<ConfigState>().dirty);

        // Archived cvar updates mark `dirty` and persist asynchronously on the next check.
        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set("cg_fov", "115")
            .unwrap();
        app.update();
        assert!(app.world().resource::<ConfigState>().dirty);

        app.world_mut()
            .resource_mut::<ConfigState>()
            .next_write_check = 0.0;
        app.update();
        assert!(!app.world().resource::<ConfigState>().dirty);
        app.world_mut()
            .resource_mut::<ConfigState>()
            .flush_pending_writes();
        let written = std::fs::read_to_string(dir.join(CONFIG_NAME)).unwrap();
        assert!(written.contains("seta cg_fov \"115\""), "{written}");
        let _ = std::fs::remove_dir_all(&home);
    }
}
