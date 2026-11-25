//! Integration bridge wiring `etgold-vfs`, `etgold-net`, `etgold-cgame`, `render`, `vfx`,
//! `audio`, `input`, and `ui` into a cohesive Bevy 0.20 client runtime.

pub mod master;
pub mod net_loop;
pub mod viewmodels;
pub mod world;

use std::sync::Arc;

use bevy::prelude::*;
use etgold_cgame::CGameRuntime;
use etgold_net::{ConnectionState, NetClient};
use etgold_shader::ShaderLibrary;
use etgold_vfs::Vfs;
use tracing::{debug, info, warn};

use crate::audio::{AudioBusVolumes, AudioVfs, PlaySoundEvent};
use crate::cmd::{CmdSystems, ForwardToServerCommand, LocalCommandEvent};
use crate::input::{ConsoleCommandEvent, InputSettings};
use crate::render::{LoadMapRequest, MapVfsResource, RenderSettings, VisualPreset};
use crate::ui::console::ConsolePrintEvent;
use crate::ui::{
    ChatChannel, ChatSubmitEvent, CvarStore, EtDataPathConfirmedEvent, GraphicsPreset,
    GraphicsPresetChangedEvent, LimboActionEvent, LimboViewModel, PlayerClass,
    ServerBrowserActionEvent, ServerBrowserState, SettingsDraft, Team, UiScreen, VoteActionEvent,
    VsayEvent,
};
use crate::vfx::VfxQuality;

use self::master::MasterRefresh;
use self::net_loop::{LinkState, LiveFrame};
use self::world::LiveWorld;

/// Active client gameplay runtime hosting `etgold-cgame` state and the live network client.
#[derive(Resource, Default)]
pub struct ClientGameSession {
    /// Pure-Rust `etmain`/`legacy` cgame state machine.
    pub cgame: CGameRuntime,
    /// Shared mounted virtual filesystem (once configured).
    pub vfs: Option<Arc<Vfs>>,
    /// Last requested server address.
    pub target_server: Option<String>,
    /// Live (or idle, for OOB queries) network client.
    pub net: Option<NetClient>,
    /// Client loop phase, collision map, and pending cgame output.
    pub link: LinkState,
}

impl ClientGameSession {
    /// Whether unknown console commands are forwarded to a server (`cls.state >= CA_CONNECTED`).
    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.net
            .as_ref()
            .is_some_and(|net| net.state() >= ConnectionState::Connected)
    }
}

/// Plugin connecting all ETGold Bevy client subsystems together.
#[derive(Debug, Default, Clone, Copy)]
pub struct EtBridgePlugin;

impl Plugin for EtBridgePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ClientGameSession>()
            .init_resource::<LiveFrame>()
            .init_resource::<LiveWorld>()
            .init_resource::<MasterRefresh>()
            .add_systems(PreUpdate, net_loop::net_receive_system)
            .add_systems(
                Update,
                (
                    handle_vfs_path_confirmed_system,
                    sync_graphics_preset_system,
                    sync_settings_to_audio_and_input_system,
                    sync_visual_preset_cvar_system,
                    handle_browser_and_match_actions_system.before(CmdSystems::Execute),
                    net_loop::finish_loading_system,
                    master::poll_master_refresh_system,
                ),
            )
            .add_systems(
                Update,
                (
                    handle_bridge_local_commands_system,
                    forward_commands_to_server_system,
                )
                    .after(CmdSystems::Execute),
            )
            .add_systems(
                PostUpdate,
                (
                    net_loop::net_frame_system,
                    net_loop::route_cgame_output_system,
                    viewmodels::sync_view_models_system,
                    world::sync_live_entities_system,
                    world::sync_live_camera_system,
                )
                    .chain()
                    .before(TransformSystems::Propagate),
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

/// Handles map loading, connection, and network query commands resolved by the command buffer.
fn handle_bridge_local_commands_system(
    time: Res<Time<Real>>,
    cvars: Res<CvarStore>,
    mut reader: MessageReader<LocalCommandEvent>,
    mut load_map_writer: MessageWriter<LoadMapRequest>,
    mut next_screen: ResMut<NextState<UiScreen>>,
    mut session: ResMut<ClientGameSession>,
    mut console: MessageWriter<ConsolePrintEvent>,
) {
    let now = time.elapsed_secs_f64();
    for ev in reader.read() {
        let args = &ev.0;
        let arg = args.argv(1);
        let result = match ev.name().as_str() {
            "map" | "devmap" if !arg.is_empty() => {
                info!(map = arg, "Loading map via console command");
                net_loop::disconnect(&mut session);
                load_map_writer.write(LoadMapRequest {
                    map_name: arg.to_owned(),
                });
                next_screen.set(UiScreen::InGame);
                Ok(())
            }
            "connect" => net_loop::connect(&mut session, &cvars.0, args, now).map(|addr| {
                info!(server = %addr, "Connecting");
                console.write(ConsolePrintEvent(format!("Connecting to {addr}...")));
                next_screen.set(UiScreen::InGame);
            }),
            "reconnect" => net_loop::reconnect(&mut session, &cvars.0, now).map(|addr| {
                console.write(ConsolePrintEvent(format!("Reconnecting to {addr}...")));
                next_screen.set(UiScreen::InGame);
            }),
            "disconnect" => {
                net_loop::disconnect(&mut session);
                next_screen.set(UiScreen::MainMenu);
                Ok(())
            }
            "rcon" => net_loop::rcon(&mut session, &cvars.0, args),
            "serverstatus" => net_loop::server_status(&mut session, &cvars.0, args),
            "ping" => net_loop::ping(&mut session, &cvars.0, args),
            "clientinfo" => {
                net_loop::print_console(&mut console, &net_loop::clientinfo_text(&session));
                Ok(())
            }
            "configstrings" => {
                net_loop::print_console(&mut console, &net_loop::configstrings_text(&session));
                Ok(())
            }
            _ => Ok(()),
        };
        if let Err(err) = result {
            net_loop::print_console(&mut console, &err);
        }
    }
}

/// Queues reliable client commands (`CL_AddReliableCommand`) on the live `NetClient`.
fn forward_commands_to_server_system(
    mut reader: MessageReader<ForwardToServerCommand>,
    mut session: ResMut<ClientGameSession>,
    mut console: MessageWriter<ConsolePrintEvent>,
) {
    for ForwardToServerCommand(command) in reader.read() {
        match session.net.as_mut() {
            Some(net) if net.state() >= ConnectionState::Connected => {
                if let Err(err) = net.queue_reliable_command(command.clone()) {
                    console.write(ConsolePrintEvent(format!(
                        "Failed to send \"{command}\": {err}"
                    )));
                }
            }
            _ => debug!(command = %command, "Not connected; dropping server command"),
        }
    }
}

/// Routes menu actions into the command buffer as the equivalent console commands, which the
/// buffer forwards to the server when connected.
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
    session: Res<ClientGameSession>,
    limbo: Res<LimboViewModel>,
    mut refresh: ResMut<MasterRefresh>,
    mut browser: ResMut<ServerBrowserState>,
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
                browser.servers.clear();
                browser.status_message = "Querying master servers...".to_owned();
                refresh.start();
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
            LimboActionEvent::SelectWeapon(name) => {
                if let Some(weapon) = weapon_number(name) {
                    queue(format!(
                        "class {} {weapon}",
                        class_letter(limbo.selected_class)
                    ));
                }
            }
            LimboActionEvent::SelectSpawn(id) => queue(format!("setspawnpt {id}")),
            LimboActionEvent::ConfirmAndClose => {
                for command in limbo_commit_commands(&limbo) {
                    queue(command);
                }
            }
        }
    }

    for ev in vsay_reader.read() {
        // When connected the server echoes `vtchat`, which plays the voice once.
        if !session.is_connected() {
            sound_writer.write(PlaySoundEvent::Vsay {
                voice_id: ev.code.clone(),
                sender_pos: None,
                team_only: true,
            });
        }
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
        debug!(vote = ?ev, "Vote action dispatched");
    }
}

/// Limbo "Deploy": `team <t> <class> <weapon>` (`Cmd_Team_f`) plus `setspawnpt <id>`.
fn limbo_commit_commands(limbo: &LimboViewModel) -> Vec<String> {
    let team = team_letter(limbo.selected_team);
    if limbo.selected_team == Team::Spectator {
        return vec![format!("team {team}")];
    }
    let class = class_number(limbo.selected_class);
    let mut team_cmd = format!("team {team} {class}");
    if let Some(weapon) = weapon_number(&limbo.selected_weapon) {
        team_cmd.push_str(&format!(" {weapon}"));
    }
    vec![team_cmd, format!("setspawnpt {}", limbo.selected_spawn_id)]
}

/// `weapon_t` number for a limbo primary weapon label (`bg_public.h`).
fn weapon_number(name: &str) -> Option<i32> {
    Some(match name {
        "MP40" => 3,
        "Panzerfaust" => 5,
        "Flamethrower" => 6,
        "Thompson" => 8,
        "Sten" => 10,
        "K43 Rifle Grenade" => 23,       // WP_KAR98
        "M1 Garand Rifle Grenade" => 24, // WP_CARBINE
        "Mobile MG42" => 30,
        "K43 Scoped" => 31,       // WP_K43
        "M1 Garand Scoped" => 25, // WP_GARAND
        "FG42" => 32,
        "Mortar" => 34,
        _ => return None,
    })
}

/// `playerType` number (`PC_SOLDIER = 0` ... `PC_COVERTOPS = 4`).
const fn class_number(class: PlayerClass) -> u8 {
    match class {
        PlayerClass::Soldier => 0,
        PlayerClass::Medic => 1,
        PlayerClass::Engineer => 2,
        PlayerClass::FieldOps => 3,
        PlayerClass::CovertOps => 4,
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

    #[test]
    fn limbo_deploy_builds_team_class_weapon_and_spawn_commands() {
        let limbo = LimboViewModel {
            selected_team: Team::Axis,
            selected_class: PlayerClass::Engineer,
            selected_weapon: "K43 Rifle Grenade".to_owned(),
            selected_spawn_id: 2,
            ..LimboViewModel::default()
        };
        assert_eq!(
            limbo_commit_commands(&limbo),
            vec!["team r 2 23".to_owned(), "setspawnpt 2".to_owned()]
        );
        let spectator = LimboViewModel {
            selected_team: Team::Spectator,
            ..LimboViewModel::default()
        };
        assert_eq!(limbo_commit_commands(&spectator), vec!["team s".to_owned()]);
    }
}
