//! Integration bridge wiring `etgold-vfs`, `etgold-net`, `etgold-cgame`, `render`, `vfx`,
//! `audio`, `input`, and `ui` into a cohesive Bevy 0.20 client runtime.

use std::sync::Arc;

use bevy::prelude::*;
use etgold_cgame::CGameRuntime;
use etgold_shader::ShaderLibrary;
use etgold_vfs::Vfs;
use tracing::{info, warn};

use crate::audio::{AudioBusVolumes, AudioVfs, PlaySoundEvent};
use crate::input::{ConsoleCommandEvent, InputSettings};
use crate::render::{LoadMapRequest, MapVfsResource, RenderSettings, VisualPreset};
use crate::ui::{
    CvarStore, EtDataPathConfirmedEvent, GraphicsPreset, GraphicsPresetChangedEvent,
    LimboActionEvent, ServerBrowserActionEvent, SettingsDraft, UiScreen, VoteActionEvent,
    VsayEvent,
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

/// Plugin connecting all ETGold Bevy client subsystems together.
#[derive(Debug, Default, Clone, Copy)]
pub struct EtBridgePlugin;

impl Plugin for EtBridgePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ClientGameSession>().add_systems(
            Update,
            (
                handle_vfs_path_confirmed_system,
                sync_graphics_preset_system,
                sync_settings_to_audio_and_input_system,
                handle_bridge_console_commands_system,
                handle_browser_and_match_actions_system,
            ),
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

fn handle_bridge_console_commands_system(
    mut reader: MessageReader<ConsoleCommandEvent>,
    mut load_map_writer: MessageWriter<LoadMapRequest>,
    mut preset_writer: MessageWriter<GraphicsPresetChangedEvent>,
    mut next_screen: ResMut<NextState<UiScreen>>,
    mut session: ResMut<ClientGameSession>,
) {
    for ConsoleCommandEvent(raw) in reader.read() {
        let trimmed = raw.trim().trim_start_matches('/');
        let mut parts = trimmed.split_whitespace();
        let Some(cmd) = parts.next() else {
            continue;
        };

        if cmd.eq_ignore_ascii_case("map") || cmd.eq_ignore_ascii_case("devmap") {
            if let Some(map_name) = parts.next() {
                info!(map = map_name, "Loading map via console command");
                load_map_writer.write(LoadMapRequest {
                    map_name: map_name.to_owned(),
                });
                next_screen.set(UiScreen::InGame);
            }
        } else if cmd.eq_ignore_ascii_case("r_visualPreset") {
            if let Some(val) = parts.next() {
                let preset = match val.to_ascii_lowercase().as_str() {
                    "ultra" => Some(GraphicsPreset::Ultra),
                    "enhanced" => Some(GraphicsPreset::Enhanced),
                    "classic" | "competitive" => Some(GraphicsPreset::CompetitiveClassic),
                    _ => None,
                };
                if let Some(p) = preset {
                    preset_writer.write(GraphicsPresetChangedEvent(p));
                }
            }
        } else if cmd.eq_ignore_ascii_case("connect") {
            if let Some(addr) = parts.next() {
                info!(server = addr, "Requested server connection");
                session.target_server = Some(addr.to_owned());
                next_screen.set(UiScreen::InGame);
            }
        } else if cmd.eq_ignore_ascii_case("disconnect") {
            session.target_server = None;
            next_screen.set(UiScreen::MainMenu);
        }
    }
}

fn handle_browser_and_match_actions_system(
    mut browser_reader: MessageReader<ServerBrowserActionEvent>,
    mut limbo_reader: MessageReader<LimboActionEvent>,
    mut vsay_reader: MessageReader<VsayEvent>,
    mut vote_reader: MessageReader<VoteActionEvent>,
    mut sound_writer: MessageWriter<PlaySoundEvent>,
    mut session: ResMut<ClientGameSession>,
    mut next_screen: ResMut<NextState<UiScreen>>,
) {
    for ev in browser_reader.read() {
        match ev {
            ServerBrowserActionEvent::ConnectTo(addr) => {
                info!(server = %addr, "Server browser connect requested");
                session.target_server = Some(addr.clone());
                next_screen.set(UiScreen::InGame);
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
        info!(action = ?ev, "Limbo action dispatched");
    }

    for ev in vsay_reader.read() {
        sound_writer.write(PlaySoundEvent::Vsay {
            voice_id: ev.code.clone(),
            sender_pos: None,
            team_only: true,
        });
    }

    for ev in vote_reader.read() {
        info!(vote = ?ev, "Vote action dispatched");
    }
}
