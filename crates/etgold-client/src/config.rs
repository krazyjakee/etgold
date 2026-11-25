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
//! - Changing `fs_game` remounts the VFS and re-executes the configs (`FS_ConditionalRestart`).
//! - Player profiles (#85, [`crate::profile`]): before the configs run, the active profile is
//!   resolved and its `profile.pid` checked; `etconfig.cfg` and the console history live in
//!   `profiles/<cl_profile>/`. After a crash the configs wait for the safe-mode prompt
//!   ([`ConfigState::crash_prompt`]); safe mode runs them with `com_crashed 1`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bevy::prelude::*;
use etgold_cvar::{CmdArgs, ConfigCommand, CvarFlags, CvarRegistry, parse_cfg};
use etgold_shader::ShaderLibrary;
use etgold_vfs::{Vfs, VfsConfig};

use crate::audio::AudioVfs;
use crate::bridge::ClientGameSession;
use crate::cmd::{CmdSystems, CommandBuffer, config_text, home_game_dir, write_file_in};
use crate::input::KeyBindTable;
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
}

fn valid_game_dir(game: &str) -> bool {
    !game.is_empty() && !game.contains(['/', '\\']) && etgold_vfs::normalize_vfs_path(game).is_ok()
}

/// Quotes a command-line word for a console line when it would not survive tokenizing.
#[must_use]
pub fn quote_arg(arg: &str) -> String {
    if arg.is_empty() || arg.contains(|c: char| c.is_whitespace() || c == ';' || c == '"') {
        format!("\"{}\"", arg.replace('"', ""))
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

/// Mounts a VFS and publishes it to the session, renderer and audio. Returns success.
pub fn mount_vfs(
    commands: &mut Commands,
    session: &mut ClientGameSession,
    config: &VfsConfig,
) -> bool {
    match Vfs::mount(config.clone()) {
        Ok(vfs) => {
            info!(
                base = %config.base_path.display(),
                home = %config.home_path.display(),
                game = %config.fs_game,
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

/// Startup execution and config persistence state.
#[derive(Resource, Debug, Default)]
pub struct ConfigState {
    /// Current phase.
    pub phase: ConfigPhase,
    profile: Option<ActiveProfile>,
    profile_ready: bool,
    crash_prompt: Option<String>,
    safe_mode: bool,
    frames_waiting: u32,
    mounted: Option<VfsConfig>,
    mount_values: Vec<(String, String)>,
    startup_commands_queued: bool,
    last_written: Option<String>,
    next_write_check: f64,
    write_now: bool,
}

impl ConfigState {
    /// Whether the configs have been executed (writes are enabled only after that).
    #[must_use]
    pub fn is_loaded(&self) -> bool {
        self.phase == ConfigPhase::Loaded
    }

    /// Records the VFS currently mounted (used to detect `fs_game` changes).
    pub fn record_mount(&mut self, config: VfsConfig) {
        self.mounted = Some(config);
    }

    /// Re-runs the startup configs (after an `fs_game` change).
    fn restart_configs(&mut self) {
        self.phase = ConfigPhase::WaitingForData;
        self.frames_waiting = 0;
        self.last_written = None;
        self.profile_ready = false;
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
                    for line in startup_execs(name.as_deref()) {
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
                // Override anything from the config files with command line args.
                apply_startup_variables(cvars, startup);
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
    }

    /// Writes `etconfig.cfg` when binds or archived cvars differ from the last write.
    /// Returns `true` when the file was written.
    pub fn write_if_changed(&mut self, cvars: &CvarRegistry, binds: &KeyBindTable) -> bool {
        let text = config_text(cvars, binds, false);
        if self.last_written.as_deref() == Some(text.as_str()) {
            return false;
        }
        let rel = self.config_rel_path();
        let written = match home_game_dir(cvars) {
            Some(dir) => match write_file_in(&dir, &rel, &text) {
                Ok(path) => {
                    debug!(path = %path.display(), "Wrote config");
                    true
                }
                Err(err) => {
                    warn!("Couldn't write {rel}: {err}");
                    false
                }
            },
            None => false,
        };
        // Remember the text even on failure so a broken homepath is not retried every second.
        self.last_written = Some(text);
        written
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
}

fn apply_startup_variables_system(startup: Res<StartupCommands>, mut cvars: ResMut<CvarStore>) {
    let reg = &mut cvars.0;
    register_profile_cvars(reg);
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
) {
    for ev in confirmed.read() {
        // The bridge mounts it; persist the chosen path as soon as configs are loaded.
        state.record_mount(ev.0.clone());
        state.write_now = true;
    }

    // `fs_game` changed (command line or server systeminfo): remount and re-exec configs.
    let game = current_game(&cvars.0);
    if let Some(mounted) = state.mounted.clone()
        && !mounted.fs_game.eq_ignore_ascii_case(&game)
    {
        if state.is_loaded() {
            let old_dir = mounted.home_path.join(&mounted.fs_game);
            let text = config_text(&cvars.0, &binds, false);
            let rel = state.config_rel_path();
            if let Err(err) = write_file_in(&old_dir, &rel, &text) {
                warn!("Couldn't write {rel}: {err}");
            }
        }
        info!(from = %mounted.fs_game, to = %game, "fs_game changed; restarting filesystem");
        let config = VfsConfig::new(mounted.base_path, mounted.home_path, game);
        mount_vfs(&mut commands, &mut session, &config);
        state.record_mount(config);
        state.restart_configs();
    }

    let data_ready = match state.phase {
        ConfigPhase::WaitingForData => {
            state.frames_waiting = state.frames_waiting.saturating_add(1);
            session.vfs.is_some()
                || (*screen.get() != UiScreen::FirstLaunchWizard
                    && state.frames_waiting > NO_DATA_GRACE_FRAMES)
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

fn persist_config_system(
    time: Res<Time>,
    mut state: ResMut<ConfigState>,
    cvars: Res<CvarStore>,
    binds: Res<KeyBindTable>,
) {
    if !state.is_loaded() {
        return;
    }
    let now = time.elapsed_secs_f64();
    if !state.write_now && now < state.next_write_check {
        return;
    }
    state.write_now = false;
    state.next_write_check = now + WRITE_INTERVAL_SECS;
    state.write_if_changed(&cvars.0, &binds);
}

fn write_config_on_exit_system(
    mut exits: MessageReader<AppExit>,
    mut state: ResMut<ConfigState>,
    cvars: Res<CvarStore>,
    binds: Res<KeyBindTable>,
) {
    if exits.is_empty() {
        return;
    }
    exits.clear();
    if state.is_loaded() {
        state.write_if_changed(&cvars.0, &binds);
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
}
