//! Console command registry (`Cmd_AddCommand` with descriptions and completion hooks).

use std::collections::BTreeMap;

use bevy::prelude::Resource;
use etgold_cvar::{CmdArgs, CvarRegistry};

use super::exec::CmdContext;

/// Command handler invoked with the tokenized command line.
pub type CommandHandler = fn(&mut CmdContext<'_>, &CmdArgs);

/// Argument completion hook: returns candidates for the partially typed argument.
pub type CompletionHook = fn(&CvarRegistry, &str) -> Vec<String>;

/// A registered console command.
#[derive(Debug, Clone)]
pub struct CommandDef {
    /// Name as registered (for display).
    pub name: String,
    /// One-line help text.
    pub description: String,
    /// Handler run by the command buffer.
    pub handler: CommandHandler,
    /// Optional argument completion hook.
    pub completion: Option<CompletionHook>,
}

/// Case-insensitive table of console commands.
#[derive(Resource, Debug, Clone, Default)]
pub struct CommandRegistry {
    commands: BTreeMap<String, CommandDef>,
}

impl CommandRegistry {
    /// Creates an empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `name`; returns `false` if a command with that name already exists.
    pub fn add(&mut self, name: &str, description: &str, handler: CommandHandler) -> bool {
        self.add_with_completion(name, description, handler, None)
    }

    /// Registers `name` with an argument completion hook.
    pub fn add_with_completion(
        &mut self,
        name: &str,
        description: &str,
        handler: CommandHandler,
        completion: Option<CompletionHook>,
    ) -> bool {
        let key = name.to_ascii_lowercase();
        if self.commands.contains_key(&key) {
            tracing::warn!(command = name, "Cmd_AddCommand: already defined");
            return false;
        }
        let def = CommandDef {
            name: name.to_owned(),
            description: description.to_owned(),
            handler,
            completion,
        };
        self.commands.insert(key, def);
        true
    }

    /// Removes `name`, returning its definition.
    pub fn remove(&mut self, name: &str) -> Option<CommandDef> {
        self.commands.remove(&name.to_ascii_lowercase())
    }

    /// Looks up `name` (ASCII case-insensitive).
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&CommandDef> {
        self.commands.get(&name.to_ascii_lowercase())
    }

    /// Returns `true` if `name` is registered.
    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    /// All commands sorted by lowercase name.
    pub fn iter(&self) -> impl Iterator<Item = &CommandDef> {
        self.commands.values()
    }

    /// Command names starting with `prefix` (case-insensitive), sorted.
    #[must_use]
    pub fn complete_prefix(&self, prefix: &str) -> Vec<&str> {
        let lower = prefix.to_ascii_lowercase();
        self.commands
            .iter()
            .filter(|(key, _)| key.starts_with(&lower))
            .map(|(_, def)| def.name.as_str())
            .collect()
    }

    /// Runs `command`'s completion hook for the partially typed argument `partial`.
    #[must_use]
    pub fn complete_argument(
        &self,
        command: &str,
        partial: &str,
        cvars: &CvarRegistry,
    ) -> Vec<String> {
        self.get(command)
            .and_then(|def| def.completion)
            .map(|hook| hook(cvars, partial))
            .unwrap_or_default()
    }
}
