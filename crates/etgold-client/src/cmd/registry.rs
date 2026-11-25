//! Console command registry (`Cmd_AddCommand` with descriptions and completion hooks).

use std::collections::BTreeMap;

use bevy::prelude::Resource;
use etgold_cvar::CmdArgs;

use super::complete::CompletionContext;
use super::exec::CmdContext;

/// Command handler invoked with the tokenized command line.
pub type CommandHandler = fn(&mut CmdContext<'_>, &CmdArgs);

/// Standard handler for subsystem-owned commands that emit a [`super::LocalCommandEvent`].
pub fn dispatch_local_command(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    ctx.dispatched.push(args.clone());
}

/// Argument completion hook (`completionFunc_t`): given the argument index being completed
/// (`1` = first argument) and its partial text, returns candidates.
pub type CompletionHook = fn(&CompletionContext<'_>, usize, &str) -> Vec<String>;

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

    /// Registers `name` as a subsystem-owned command dispatched via [`super::LocalCommandEvent`].
    pub fn add_local(&mut self, name: &str, description: &str) -> bool {
        self.add(name, description, dispatch_local_command)
    }

    /// Registers the cinematic playback console commands (`cinematic`, `stopcinematic`).
    pub fn register_cinematic_commands(&mut self) {
        self.add_local(
            "cinematic",
            "Plays a RoQ cinematic video: cinematic <file.roq>",
        );
        self.add_local("stopcinematic", "Stops the currently playing cinematic.");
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

    /// Attaches (or replaces) the completion hook of an existing command
    /// (`Cmd_SetCommandCompletionFunc`). Returns `false` when `name` is not registered.
    pub fn set_completion(&mut self, name: &str, completion: Option<CompletionHook>) -> bool {
        match self.commands.get_mut(&name.to_ascii_lowercase()) {
            Some(def) => {
                def.completion = completion;
                true
            }
            None => false,
        }
    }

    /// Runs `command`'s completion hook for argument `arg` with partial text `partial`.
    #[must_use]
    pub fn complete_argument(
        &self,
        ctx: &CompletionContext<'_>,
        command: &str,
        arg: usize,
        partial: &str,
    ) -> Vec<String> {
        self.get(command)
            .and_then(|def| def.completion)
            .map(|hook| hook(ctx, arg, partial))
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registers_cinematic_commands() {
        let mut reg = CommandRegistry::new();
        reg.register_cinematic_commands();
        assert!(reg.contains("cinematic"));
        assert!(reg.contains("CINEMATIC"));
        assert!(reg.contains("stopcinematic"));
    }
}
