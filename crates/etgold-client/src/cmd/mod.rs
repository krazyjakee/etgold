//! Unified command buffer and registry (`Cbuf` / `Cmd` from ET:Legacy `src/qcommon/cmd.c`).
//!
//! Every command source (console, keybinds, `.cfg` files, menus, launch arguments) writes
//! [`ConsoleCommandEvent`] text, which is appended to the [`CommandBuffer`] and executed once
//! per frame in [`CmdSystems::Execute`]. Each command resolves in ET order:
//!
//! 1. a [`CommandRegistry`] command (built-ins, `+`/`-` buttons, local UI/bridge commands),
//! 2. a cvar get/set,
//! 3. a reliable command forwarded to the server ([`ForwardToServerCommand`]) when connected.
//!
//! Commands owned by other client subsystems are emitted as [`LocalCommandEvent`]s.

pub mod buffer;
pub mod complete;
pub mod cvars;
pub mod exec;
pub mod files;
pub mod profiles;
pub mod registry;

use bevy::prelude::*;
use etgold_cvar::CmdArgs;

use crate::bridge::ClientGameSession;
use crate::input::{ConsoleCommandEvent, InputState, KeyBindTable};
use crate::ui::{ConsoleState, CvarStore};

pub use buffer::{CommandBuffer, MAX_CMD_BUFFER};
pub use complete::{CompletionContext, LineCompletion, complete_line};
pub use exec::{
    CmdContext, LOCAL_COMMANDS, MAX_COMMANDS_PER_FRAME, default_extension, execute_frame,
    execute_string, home_base_dir, home_game_dir, read_script, register_builtins,
};
pub use files::{CONFIG_HEADER, config_text, write_file_in, write_home_file};
pub use registry::{CommandDef, CommandHandler, CommandRegistry, CompletionHook};

/// A resolved command handled by a client subsystem (UI overlays, map loading, connect...).
#[derive(Message, Debug, Clone, PartialEq, Eq)]
pub struct LocalCommandEvent(pub CmdArgs);

impl LocalCommandEvent {
    /// Lowercased command name (`argv(0)`).
    #[must_use]
    pub fn name(&self) -> String {
        self.0.argv(0).to_ascii_lowercase()
    }
}

/// A reliable client command (`clc_clientCommand`) for the server, e.g. `"team s"`.
///
/// Emitted for unknown commands while connected (`CL_ForwardCommandToServer`), for `cmd ...`,
/// and for `vote`. The network layer should queue it with `NetClient::queue_reliable_command`.
#[derive(Message, Debug, Clone, PartialEq, Eq)]
pub struct ForwardToServerCommand(pub String);

/// System sets for command execution ordering.
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub enum CmdSystems {
    /// Drains [`ConsoleCommandEvent`]s into the buffer and runs this frame's commands.
    Execute,
}

/// Bevy plugin owning the [`CommandBuffer`] and [`CommandRegistry`].
pub struct EtCmdPlugin;

impl Plugin for EtCmdPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<CommandBuffer>()
            .insert_resource(CommandRegistry::with_builtins())
            .add_message::<ConsoleCommandEvent>()
            .add_message::<LocalCommandEvent>()
            .add_message::<ForwardToServerCommand>()
            .add_systems(
                Update,
                execute_command_buffer_system.in_set(CmdSystems::Execute),
            );
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_command_buffer_system(
    mut incoming: MessageReader<ConsoleCommandEvent>,
    mut buffer: ResMut<CommandBuffer>,
    registry: Res<CommandRegistry>,
    mut cvars: ResMut<CvarStore>,
    mut binds: ResMut<KeyBindTable>,
    mut input: ResMut<InputState>,
    mut console: ResMut<ConsoleState>,
    session: Res<ClientGameSession>,
    mut local_writer: MessageWriter<LocalCommandEvent>,
    mut forward_writer: MessageWriter<ForwardToServerCommand>,
) {
    for ConsoleCommandEvent(text) in incoming.read() {
        buffer.add_line(text);
    }
    if buffer.is_empty() {
        return;
    }

    let cvar_gen = cvars.0.generation();
    let binds_gen = binds.generation();
    let console_gen = console.generation();
    let console_len = console.scrollback.len();

    let mut ctx = CmdContext {
        buffer: &mut buffer,
        registry: &registry,
        cvars: &mut cvars.bypass_change_detection().0,
        binds: binds.bypass_change_detection(),
        buttons: &mut input.buttons,
        console: console.bypass_change_detection(),
        vfs: session.vfs.as_deref(),
        connected: session.is_connected(),
        dispatched: Vec::new(),
        forwarded: Vec::new(),
    };
    execute_frame(&mut ctx);
    let dispatched = ctx.dispatched;
    let forwarded = ctx.forwarded;

    if cvars.0.generation() != cvar_gen {
        cvars.set_changed();
    }
    if binds.generation() != binds_gen {
        binds.set_changed();
    }
    if console.generation() != console_gen || console.scrollback.len() != console_len {
        console.set_changed();
    }

    for args in dispatched {
        local_writer.write(LocalCommandEvent(args));
    }
    for text in forwarded {
        forward_writer.write(ForwardToServerCommand(text));
    }
}
