//! Integration bridge wiring `etgold-vfs`, `etgold-net`, `etgold-cgame`, `render`, `vfx`,
//! `audio`, `input`, and `ui` into a cohesive Bevy 0.20 client runtime.

use std::sync::Arc;

use bevy::prelude::*;
use etgold_cgame::CGameRuntime;
use etgold_shader::ShaderLibrary;
use etgold_vfs::Vfs;
use tracing::{debug, info, warn};

use crate::audio::{AudioBusVolumes, AudioVfs, PlaySoundEvent};
use crate::cmd::{CmdSystems, ForwardToServerCommand, LocalCommandEvent};
use crate::input::{ConsoleCommandEvent, InputSettings};
use crate::render::{LoadMapRequest, MapVfsResource, RenderSettings, VisualPreset};
use crate::ui::{
    ChatChannel, ChatSubmitEvent, CvarStore, EtDataPathConfirmedEvent, GraphicsPreset,
    GraphicsPresetChangedEvent, LimboActionEvent, PlayerClass, ServerBrowserActionEvent,
    SettingsDraft, Team, UiScreen, VoteActionEvent, VsayEvent,
};
use crate::vfx::VfxQuality;

/// Active client gameplay runtime hosting `etgold-cgame` state.
#[derive(Resource, Default)]
pub struct ClientGameSession {
    /// Pure-Rust `etmain`/`legacy` cgame state machine.
    pub cgame: CGameRuntime,
    /// Shared mounted virtual filesystem (once configured).
    pub vfs: Option<Arc<Vfs>>,
    /// Last requested server address.
    pub target_server: Option<String>,
}

impl ClientGameSession {
    /// Whether unknown console commands should be forwarded to a server.
    ///
    /// Until the live `NetClient` loop lands (#41) this is "a `connect` target is set".
    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.target_server.is_some()
    }
}

/// Plugin connecting all ETGold Bevy client subsystems together.
#[derive(Debug, Default, Clone, Copy)]
pub struct EtBridgePlugin;

impl Plugin for EtBridgePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ClientGameSession>()
            .add_systems(
                Update,
                (
                    handle_vfs_path_confirmed_system,
                    sync_graphics_preset_system,
                    sync_settings_to_audio_and_input_system,
                    sync_visual_preset_cvar_system,
                    handle_browser_and_match_actions_system.before(CmdSystems::Execute),
                ),
            )
            .add_systems(
                Update,
                (
                    handle_bridge_local_commands_system,
                    forward_commands_to_server_system,
                )
                    .after(CmdSystems::Execute),
            );
    }
}

fn handle_vfs_path_confirmed_system(
    mut commands: Commands,
    mut reader: MessageReader<EtDataPathConfirmedEvent>,
    mut session: ResMut<ClientGameSession>,
) {
    for ev in reader.read() {
        match Vfs::mount(ev.0.clone()) {
            Ok(vfs) => {
                info!(
                    base = %ev.0.base_path.display(),
                    game = %ev.0.fs_game,
                    "Mounted ETGold VFS from confirmed data directory"
                );
                let shaders = Arc::new(ShaderLibrary::load_from_vfs(&vfs));
                let shared = Arc::new(vfs);
                session.vfs = Some(Arc::clone(&shared));
                commands.insert_resource(MapVfsResource {
                    vfs: Arc::clone(&shared),
                    shaders,
                });
                commands.insert_resource(AudioVfs(shared));
            }
            Err(err) => {
                warn!("Failed to mount ETGold VFS: {err}");
            }
        }
    }
}

fn sync_graphics_preset_system(
    mut reader: MessageReader<GraphicsPresetChangedEvent>,
    mut render_settings: ResMut<RenderSettings>,
    mut vfx_quality: ResMut<VfxQuality>,
) {
    for ev in reader.read() {
        let (vp, vq) = match ev.0 {
            GraphicsPreset::Ultra => (VisualPreset::Ultra, VfxQuality::Ultra),
            GraphicsPreset::Enhanced => (VisualPreset::Enhanced, VfxQuality::Enhanced),
            GraphicsPreset::CompetitiveClassic => (VisualPreset::Classic, VfxQuality::Classic),
        };
        render_settings.set_preset(vp);
        *vfx_quality = vq;
    }
}

fn sync_settings_to_audio_and_input_system(
    cvars: Res<CvarStore>,
    settings_draft: Res<SettingsDraft>,
    mut audio_volumes: ResMut<AudioBusVolumes>,
    mut input_settings: ResMut<InputSettings>,
) {
    if settings_draft.is_changed() {
        audio_volumes.master = settings_draft.master_volume;
        audio_volumes.effects = settings_draft.sfx_volume;
        audio_volumes.music = settings_draft.music_volume;
        audio_volumes.voice = settings_draft.voice_volume;
        audio_volumes.ui = settings_draft.ui_volume;
    }
    if cvars.is_changed() {
        input_settings.sync_from_cvars(&cvars.0);
    }
}

/// Applies `r_visualPreset` cvar changes (console, cfg, settings) to the renderer and VFX.
fn sync_visual_preset_cvar_system(
    cvars: Res<CvarStore>,
    mut last_modification: Local<Option<u64>>,
    mut preset_writer: MessageWriter<GraphicsPresetChangedEvent>,
) {
    if !cvars.is_changed() {
        return;
    }
    let Some(cvar) = cvars.0.get("r_visualPreset") else {
        return;
    };
    let count = cvar.modification_count();
    if last_modification
        .replace(count)
        .is_none_or(|previous| previous == count)
    {
        return;
    }
    let preset = match cvar.value().to_ascii_lowercase().as_str() {
        "ultra" => GraphicsPreset::Ultra,
        "enhanced" => GraphicsPreset::Enhanced,
        "classic" | "competitive" => GraphicsPreset::CompetitiveClassic,
        _ => return,
    };
    preset_writer.write(GraphicsPresetChangedEvent(preset));
}

/// Handles map loading and connection commands resolved by the command buffer.
fn handle_bridge_local_commands_system(
    mut reader: MessageReader<LocalCommandEvent>,
    mut load_map_writer: MessageWriter<LoadMapRequest>,
    mut next_screen: ResMut<NextState<UiScreen>>,
    mut session: ResMut<ClientGameSession>,
) {
    for ev in reader.read() {
        let arg = ev.0.argv(1);
        match ev.name().as_str() {
            "map" | "devmap" if !arg.is_empty() => {
                info!(map = arg, "Loading map via console command");
                load_map_writer.write(LoadMapRequest {
                    map_name: arg.to_owned(),
                });
                next_screen.set(UiScreen::InGame);
            }
            "connect" if !arg.is_empty() => {
                info!(server = arg, "Requested server connection");
                session.target_server = Some(arg.to_owned());
                next_screen.set(UiScreen::InGame);
            }
            "disconnect" => {
                session.target_server = None;
                next_screen.set(UiScreen::MainMenu);
            }
            _ => {}
        }
    }
}

/// Hands reliable client commands to the network layer.
///
/// Hook for #41: queue each command on the live `NetClient`
/// (`NetClient::queue_reliable_command`) once the session owns one.
fn forward_commands_to_server_system(
    mut reader: MessageReader<ForwardToServerCommand>,
    session: Res<ClientGameSession>,
) {
    for ForwardToServerCommand(command) in reader.read() {
        debug!(
            server = ?session.target_server,
            command = %command,
            "Reliable client command queued (no live net client yet)"
        );
    }
}

/// Routes menu actions into the command buffer as the equivalent console commands.
#[allow(clippy::too_many_arguments)]
fn handle_browser_and_match_actions_system(
    mut browser_reader: MessageReader<ServerBrowserActionEvent>,
    mut limbo_reader: MessageReader<LimboActionEvent>,
    mut vsay_reader: MessageReader<VsayEvent>,
    mut vote_reader: MessageReader<VoteActionEvent>,
    mut chat_reader: MessageReader<ChatSubmitEvent>,
    mut sound_writer: MessageWriter<PlaySoundEvent>,
    mut cmd_writer: MessageWriter<ConsoleCommandEvent>,
    mut next_screen: ResMut<NextState<UiScreen>>,
) {
    let mut queue = |text: String| {
        cmd_writer.write(ConsoleCommandEvent(text));
    };

    for ev in browser_reader.read() {
        match ev {
            ServerBrowserActionEvent::ConnectTo(addr) => {
                info!(server = %addr, "Server browser connect requested");
                queue(format!("connect {}", quote_arg(addr)));
            }
            ServerBrowserActionEvent::RefreshMasterList => {
                info!("Master server refresh requested");
            }
            ServerBrowserActionEvent::CancelDownload => {
                next_screen.set(UiScreen::ServerBrowser);
            }
        }
    }

    for ev in limbo_reader.read() {
        match ev {
            LimboActionEvent::JoinTeam(team) => queue(format!("team {}", team_letter(*team))),
            LimboActionEvent::SelectClass(class) => {
                queue(format!("class {}", class_letter(*class)));
            }
            LimboActionEvent::SelectSpawn(id) => queue(format!("setspawnpt {id}")),
            other => info!(action = ?other, "Limbo action dispatched"),
        }
    }

    for ev in vsay_reader.read() {
        sound_writer.write(PlaySoundEvent::Vsay {
            voice_id: ev.code.clone(),
            sender_pos: None,
            team_only: true,
        });
        queue(format!("vsay_team {}", quote_arg(&ev.code)));
    }

    for ev in chat_reader.read() {
        let cmd = match ev.channel {
            ChatChannel::Global => "say",
            ChatChannel::Team => "say_team",
            ChatChannel::Fireteam => "say_buddy",
        };
        queue(format!("{cmd} {}", quote_arg(&ev.text)));
    }

    // Vote keys/buttons already run `vote yes|no` through the buffer via the F1/F2 binds.
    for ev in vote_reader.read() {
        info!(vote = ?ev, "Vote action dispatched");
    }
}

/// Wraps `arg` in quotes for the command tokenizer (which has no escaping, so embedded
/// quotes and line breaks are dropped).
fn quote_arg(arg: &str) -> String {
    let clean: String = arg
        .chars()
        .filter(|c| !matches!(c, '"' | '\n' | '\r'))
        .collect();
    format!("\"{clean}\"")
}

/// `team` command letter (`b` = allies, `r` = axis, `s` = spectator).
fn team_letter(team: Team) -> &'static str {
    match team {
        Team::Axis => "r",
        Team::Allies => "b",
        Team::Spectator => "s",
    }
}

/// `class` command letter.
fn class_letter(class: PlayerClass) -> &'static str {
    match class {
        PlayerClass::Soldier => "s",
        PlayerClass::Medic => "m",
        PlayerClass::Engineer => "e",
        PlayerClass::FieldOps => "f",
        PlayerClass::CovertOps => "c",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use etgold_cvar::CmdArgs;

    #[test]
    fn menu_commands_tokenize_back_to_their_arguments() {
        let say = CmdArgs::tokenize(&format!("say {}", quote_arg("hi; \"there\"\n")));
        assert_eq!(say.tokens(), ["say", "hi; there"]);
        assert_eq!(team_letter(Team::Allies), "b");
        assert_eq!(class_letter(PlayerClass::CovertOps), "c");
    }
}
