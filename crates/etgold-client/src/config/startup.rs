//! Command-line `+` commands and the pre-launch reads of the persisted config.

use std::path::{Path, PathBuf};

use bevy::prelude::*;
use etgold_cvar::{CmdArgs, ConfigCommand, CvarRegistry, parse_cfg};

use super::{CONFIG_NAME, DEFAULT_GAME, config_rel_path};
use crate::profile;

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
        valid_game_dir(self.variable("fs_game").as_deref())
            .unwrap_or(DEFAULT_GAME)
            .to_owned()
    }

    /// `+set fs_basegame` when it is a valid directory name, else empty (no basegame layer).
    #[must_use]
    pub fn fs_basegame(&self) -> String {
        valid_game_dir(self.variable("fs_basegame").as_deref())
            .unwrap_or_default()
            .to_owned()
    }
}

/// `game` trimmed, when it is a valid single game directory name.
pub(super) fn valid_game_dir(game: Option<&str>) -> Option<&str> {
    game.map(str::trim).filter(|g| {
        !g.is_empty() && !g.contains(['/', '\\']) && etgold_vfs::normalize_vfs_path(g).is_ok()
    })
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

/// Forces every `+set` variable (`Com_StartupVariable(NULL)`).
pub fn apply_startup_variables(cvars: &mut CvarRegistry, startup: &StartupCommands) {
    for (name, value) in startup.variables() {
        if let Err(err) = cvars.force_set(&name, &value) {
            warn!(cvar = %name, "+set failed: {err}");
        }
    }
}
