//! Integration bridge wiring `etgold-vfs`, `etgold-net`, `etgold-cgame`, `render`, `vfx`,
//! `audio`, `input`, and `ui` into a cohesive Bevy 0.20 client runtime.

pub mod auto_actions;
pub mod cgame_cmds;
pub mod download;
pub mod lifecycle;
pub mod master;
pub mod net_loop;
pub mod offline;
pub mod render_sync;
pub mod viewmodels;
pub mod world;

use std::sync::Arc;

use bevy::prelude::*;
use etgold_cgame::{CGameRuntime, CS_SERVERINFO, WeaponId};
use etgold_cvar::{CvarFlags, CvarRegistry};
use etgold_net::{ConnectionState, NetClient};
use etgold_shader::ShaderLibrary;
use etgold_vfs::{Vfs, VfsConfig};
use tracing::{debug, info, warn};

use crate::audio::{
    AudioVfs, ClearLoopingSoundsEvent, MusicCommand, ScriptSpeakers, is_menu_music_screen,
};
use crate::cmd::{CmdSystems, ForwardToServerCommand, LocalCommandEvent};
use crate::input::{ConsoleCommandEvent, InputSettings};
use crate::net_features::SystemInfoState;
use crate::render::{
    LoadMapRequest, LoadedMapAssets, MapVfsResource, RenderSettings, VisualPreset,
};
use crate::ui::console::ConsolePrintEvent;
use crate::ui::state::ServerGame;
use crate::ui::{
    ChatChannel, ChatSubmitEvent, CvarStore, DownloadOverlayState, EtDataPathConfirmedEvent,
    GraphicsPreset, GraphicsPresetChangedEvent, LimboActionEvent, LimboViewModel, PlayerClass,
    ServerBrowserActionEvent, ServerBrowserState, Team, UiScreen, VoteActionEvent,
};
use crate::vfx::VfxQuality;

use self::master::MasterRefresh;
use self::net_loop::{LinkPhase, LinkState, LiveFrame};
use self::offline::OfflinePlayer;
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
    /// Missing `.pk3` autodownload batch.
    pub download: download::DownloadDriver,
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
            .init_resource::<auto_actions::AutoActionState>()
            .init_resource::<world::ZoomOverlayState>()
            .init_resource::<OfflinePlayer>()
            // Live-entity models share templates through the render cache (#206); also present in
            // headless apps that run the bridge without the full render plugin.
            .init_resource::<crate::render::ModelMaterialCache>()
            .add_systems(
                Startup,
                (
                    // Claims `noclip` before the cgame's forward-only server command.
                    offline::register_offline_commands_system
                        .before(cgame_cmds::register_cgame_commands_system),
                    cgame_cmds::register_cgame_commands_system,
                    register_cgame_cvars_system,
                ),
            )
            .add_systems(PreUpdate, net_loop::net_receive_system)
            .add_systems(
                Update,
                (
                    handle_vfs_path_confirmed_system,
                    sync_graphics_preset_system.before(crate::render::sync_graphics_cvars_system),
                    sync_cvars_to_input_system,
                    sync_visual_preset_cvar_system.before(sync_graphics_preset_system),
                    handle_browser_and_match_actions_system.before(CmdSystems::Execute),
                    sync_limbo_server_game_system,
                    // Same frame as the renderer's map load and `MapCollision` refresh, so a
                    // map resident from an earlier load is never taken for the requested one.
                    net_loop::finish_loading_system
                        .after(crate::render::handle_load_map_requests_system)
                        .after(crate::render::fog::refresh_map_fog_system),
                    master::poll_master_refresh_system,
                    download_frame_system,
                    render_sync::sync_server_render_state_system,
                    lifecycle::sync_connection_ui_system,
                    auto_actions::intermission_autoscreenshot_system,
                    lifecycle::handle_connection_ui_actions_system.before(CmdSystems::Execute),
                ),
            )
            .add_systems(
                Update,
                (
                    handle_bridge_local_commands_system,
                    cgame_cmds::handle_cgame_commands_system,
                    crate::ui::scoreboard::request_scores_system,
                    forward_commands_to_server_system,
                )
                    .chain()
                    .after(CmdSystems::Execute),
            )
            .add_systems(
                PostUpdate,
                (
                    net_loop::net_frame_system,
                    net_loop::route_cgame_output_system,
                    viewmodels::sync_view_models_system,
                    world::sync_live_entities_system,
                    world::spin_offline_brushes_system,
                    world::sync_live_camera_system,
                )
                    .chain()
                    .before(crate::render::animate_characters_system)
                    .before(TransformSystems::Propagate),
            )
            .add_systems(
                PostUpdate,
                offline::offline_pmove_system
                    .after(world::sync_live_camera_system)
                    .before(TransformSystems::Propagate),
            );
    }
}

/// Mounts `config` and shares the VFS with the session, renderer and audio.
fn install_vfs(
    commands: &mut Commands,
    session: &mut ClientGameSession,
    config: VfsConfig,
) -> Result<(), String> {
    let vfs = crate::config::build_vfs(config.clone()).map_err(|e| e.to_string())?;
    let hd_textures = crate::ui::hd_textures::active_pack_state(&config.home_path, &vfs);
    info!(
        base = %config.base_path.display(),
        game = %config.fs_game,
        ?hd_textures,
        "Mounted ETGold VFS"
    );
    let shaders = Arc::new(ShaderLibrary::load_from_vfs(&vfs));
    let shared = Arc::new(vfs);
    session.vfs = Some(Arc::clone(&shared));
    commands.insert_resource(MapVfsResource {
        vfs: Arc::clone(&shared),
        shaders,
    });
    commands.insert_resource(AudioVfs(shared));
    Ok(())
}

fn handle_vfs_path_confirmed_system(
    mut commands: Commands,
    mut reader: MessageReader<EtDataPathConfirmedEvent>,
    mut session: ResMut<ClientGameSession>,
    mut sysinfo: Option<ResMut<SystemInfoState>>,
) {
    for ev in reader.read() {
        if let Err(err) = install_vfs(&mut commands, &mut session, ev.0.clone()) {
            warn!("Failed to mount ETGold VFS: {err}");
        }
        // The fresh mount is unpure: make the next gamestate / systeminfo pass reapply it.
        if let Some(sysinfo) = sysinfo.as_deref_mut() {
            sysinfo.invalidate_vfs_mount();
        }
    }
}

/// `Update`: HTTP download progress, the download modal, and `Com_DownloadsComplete`
/// (remount the VFS so the new paks are visible, then `donedl` or `reconnect`).
fn download_frame_system(
    time: Res<Time<Real>>,
    mut commands: Commands,
    mut session: ResMut<ClientGameSession>,
    mut overlay: ResMut<DownloadOverlayState>,
    mut cmd_writer: MessageWriter<ConsoleCommandEvent>,
    mut sysinfo: Option<ResMut<SystemInfoState>>,
) {
    let session = &mut *session;
    if !session.download.is_active() {
        if overlay.active {
            overlay.active = false;
        }
        return;
    }

    let step = session.download.poll_http();
    if let Some(net) = session.net.as_mut() {
        for cmd in step.commands {
            let _ = net.queue_reliable_command(cmd);
        }
    }
    if let Some(err) = step.error {
        session.download.reset();
        if let Some(net) = session.net.as_mut() {
            let _ = net.disconnect();
        }
        session.link.drop_reason = Some(err);
        return;
    }

    if let Some((progress, rate)) = session.download.progress(time.elapsed_secs_f64()) {
        overlay.update_from_progress(&progress, rate);
        overlay.transport_label = format!(
            "{} {}/{}",
            session.download.transport_label(),
            session.download.file_number(),
            session.download.total_files
        );
        overlay.cancel_requested = false;
    }

    if session.download.complete {
        session.download.complete = false;
        overlay.active = false;
        if let Some(config) = session.vfs.as_ref().map(|v| v.config().clone())
            && let Err(err) = install_vfs(&mut commands, session, config)
        {
            warn!("Failed to remount the VFS after downloading: {err}");
        }
        // `install_vfs` mounts an unpure VFS; forget the manifest it was set up for so the
        // current / resent gamestate reapplies `sv_pure 1` and the checksum feed before `cp`.
        if let Some(sysinfo) = sysinfo.as_deref_mut() {
            sysinfo.invalidate_vfs_mount();
        }
        if std::mem::take(&mut session.download.reconnect_after) {
            // Same server: keep the download history so a bad mirror cannot loop forever.
            session.download.prepare_reconnect();
            cmd_writer.write(ConsoleCommandEvent("reconnect".to_owned()));
        } else if let Some(net) = session.net.as_mut() {
            info!("downloads complete; requesting the gamestate");
            let _ = net.queue_reliable_command("donedl");
        }
    }
}

fn sync_graphics_preset_system(
    mut reader: MessageReader<GraphicsPresetChangedEvent>,
    mut render_settings: ResMut<RenderSettings>,
    mut vfx_quality: ResMut<VfxQuality>,
    mut cvars: ResMut<CvarStore>,
) {
    for ev in reader.read() {
        let (vp, vq) = match ev.0 {
            GraphicsPreset::EtGold => (VisualPreset::EtGold, VfxQuality::Ultra),
            GraphicsPreset::Classic => (VisualPreset::Classic, VfxQuality::Classic),
            GraphicsPreset::Custom => continue,
        };
        render_settings.set_preset(vp);
        *vfx_quality = vq;
        crate::render::write_preset_graphics_cvars(&mut cvars.0, vp);
        crate::vfx::gore::apply_gore_preset(&mut cvars.0, ev.0 == GraphicsPreset::Classic);
    }
}

/// `Startup`: registers the cgame's view / weapon cvars ([`etgold_cgame::CGAME_CVARS`]).
fn register_cgame_cvars_system(cvars: Option<ResMut<CvarStore>>) {
    if let Some(mut cvars) = cvars {
        register_cgame_cvars(&mut cvars.0);
    }
}

/// Registers every [`etgold_cgame::CGAME_CVARS`] entry that is not defined yet with its
/// ET:Legacy default; `cg_uinfo` is always (re)registered so it carries `USERINFO | ROM`.
pub fn register_cgame_cvars(reg: &mut CvarRegistry) {
    for def in etgold_cgame::CGAME_CVARS {
        let mut flags = CvarFlags::empty();
        if def.archive {
            flags |= CvarFlags::ARCHIVE;
        }
        if def.userinfo {
            flags |= CvarFlags::USERINFO | CvarFlags::ROM;
        }
        if def.cheat {
            flags |= CvarFlags::CHEAT;
        }
        if def.userinfo || reg.get(def.name).is_none() {
            let _ = reg.register(def.name, def.default, flags);
        }
    }
    // Ensure `cl_wwwDownload` always carries `USERINFO` so setting it to `0` overrides
    // `NetClientConfig`'s `"1"` fallback in connect/userinfo packets.
    let _ = reg.register(
        "cl_wwwDownload",
        "1",
        CvarFlags::ARCHIVE | CvarFlags::USERINFO | CvarFlags::PROTECTED,
    );
}

/// Keeps input settings synced with `CvarStore`. Audio bus volumes are synced solely from
/// `CvarStore` via `crate::audio::settings::sync_volume_cvars`.
///
/// `cl_wwwDownload` (a `USERINFO` cvar, see [`register_cgame_cvars`]) reaches the live
/// connection through the userinfo diff in [`net_loop::net_receive_system`]; writing it into
/// the net config here first would hide the change from that diff, so the server would never
/// get the `userinfo` update.
fn sync_cvars_to_input_system(cvars: Res<CvarStore>, mut input_settings: ResMut<InputSettings>) {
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
    let preset = match cvar.value().trim().to_ascii_lowercase().as_str() {
        "etgold" | "et_gold" | "et-gold" | "et gold" | "ultra" | "enhanced" => {
            GraphicsPreset::EtGold
        }
        "classic" | "competitive" => GraphicsPreset::Classic,
        "custom" => return,
        _ => return,
    };
    preset_writer.write(GraphicsPresetChangedEvent(preset));
}

/// Handles map loading, connection, and network query commands resolved by the command buffer.
#[allow(clippy::too_many_arguments)]
fn handle_bridge_local_commands_system(
    mut commands: Commands,
    time: Res<Time<Real>>,
    cvars: Res<CvarStore>,
    screen: Res<State<UiScreen>>,
    mut reader: MessageReader<LocalCommandEvent>,
    mut load_map_writer: MessageWriter<LoadMapRequest>,
    mut next_screen: ResMut<NextState<UiScreen>>,
    (mut session, mut map_vfs, mut audio_vfs): (
        ResMut<ClientGameSession>,
        Option<ResMut<MapVfsResource>>,
        Option<ResMut<AudioVfs>>,
    ),
    mut speakers: Option<ResMut<ScriptSpeakers>>,
    mut clear_sounds: MessageWriter<ClearLoopingSoundsEvent>,
    mut music: MessageWriter<MusicCommand>,
    mut console: MessageWriter<ConsolePrintEvent>,
    mut offline: ResMut<OfflinePlayer>,
    loaded: Option<Res<LoadedMapAssets>>,
    mut input: ResMut<crate::input::InputState>,
) {
    let now = time.elapsed_secs_f64();
    for ev in reader.read() {
        let args = &ev.0;
        let arg = args.argv(1);
        let name = ev.name();
        let result = match name.as_str() {
            "map" | "devmap" if !arg.is_empty() => {
                info!(map = arg, "Loading map via console command");
                net_loop::disconnect(&mut session);
                // Leaving a server directly into a local map must drop server scoping first so
                // `start_map_load` applies local map-pak scoping cleanly.
                if session
                    .vfs
                    .as_deref()
                    .is_some_and(etgold_vfs::Vfs::is_server_scoped)
                {
                    crate::net_features::sysinfo::reset_vfs_to_unscoped(
                        &mut commands,
                        &mut session.vfs,
                        map_vfs.as_deref_mut(),
                        audio_vfs.as_deref_mut(),
                    );
                }
                // Local `pmove` exploration once the map loads; `devmap` enables cheats.
                offline.start(
                    arg,
                    name == "devmap",
                    loaded.as_deref().and_then(|l| l.bsp.clone()),
                );
                if let Some(speakers) = speakers.as_deref_mut() {
                    speakers.clear(&mut commands);
                }
                clear_sounds.write(ClearLoopingSoundsEvent);
                music.write(MusicCommand::Stop { fade_out_ms: 0 });
                load_map_writer.write(LoadMapRequest {
                    map_name: arg.to_owned(),
                });
                next_screen.set(UiScreen::InGame);
                Ok(())
            }
            "connect" => net_loop::connect(&mut session, &cvars.0, args, now).map(|addr| {
                offline.stop();
                info!(server = %addr, "Connecting");
                console.write(ConsolePrintEvent(format!("Connecting to {addr}...")));
                next_screen.set(UiScreen::Connecting);
            }),
            "reconnect" => net_loop::reconnect(&mut session, &cvars.0, now).map(|addr| {
                offline.stop();
                console.write(ConsolePrintEvent(format!("Reconnecting to {addr}...")));
                next_screen.set(UiScreen::Connecting);
            }),
            "disconnect" => {
                let stop_session_music = session.is_connected()
                    || session.link.phase != LinkPhase::Idle
                    || !is_menu_music_screen(*screen.get());
                net_loop::disconnect(&mut session);
                offline.stop();
                crate::net_features::sysinfo::reset_vfs_to_unscoped(
                    &mut commands,
                    &mut session.vfs,
                    map_vfs.as_deref_mut(),
                    audio_vfs.as_deref_mut(),
                );
                if let Some(speakers) = speakers.as_deref_mut() {
                    speakers.clear(&mut commands);
                }
                clear_sounds.write(ClearLoopingSoundsEvent);
                if stop_session_music {
                    music.write(MusicCommand::Stop { fade_out_ms: 0 });
                }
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
            // Offline only: connected sessions forward `noclip` to the server.
            "noclip" => offline
                .toggle_noclip()
                .map(|on| {
                    let state = if on { "ON" } else { "OFF" };
                    console.write(ConsolePrintEvent(format!("noclip {state}")));
                })
                .map_err(str::to_owned),
            "configstrings" => {
                net_loop::print_console(&mut console, &net_loop::configstrings_text(&session));
                Ok(())
            }
            // `CG_ConsoleCommand` weapon / zoom subset; queued output (reload, `-zoom`, sounds)
            // is delivered with the next cgame frame.
            // `CL_CenterView_f`: `cl.viewangles[PITCH] = -SHORT2ANGLE(ps.delta_angles[PITCH])`.
            "centerview" => {
                let delta_pitch = if let Some(ps) = offline.player_state() {
                    ps.delta_angles.x
                } else {
                    session.cgame.interpolator.snap().map_or(0.0, |snap| {
                        etgold_net::short2angle(snap.player_state.delta_angles[0] as i16)
                    })
                };
                input.center_view(delta_pitch);
                Ok(())
            }
            "weaponbank" | "weapon" | "weapnext" | "weapprev" | "weapnextinbank"
            | "weapprevinbank" | "weaplastused" | "weapalt" | "zoomin" | "zoomout"
            // ET:Legacy `+weapzoom` family: cgame-owned like `zoomin` (`cg.weapzoomActive`).
            | "+weapzoom" | "-weapzoom" | "toggleweapzoom" => {
                if let Some(out) = session.cgame.weapon_command(args) {
                    session.link.pending_output.extend(out);
                }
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
    mut vote_reader: MessageReader<VoteActionEvent>,
    mut chat_reader: MessageReader<ChatSubmitEvent>,
    mut cmd_writer: MessageWriter<ConsoleCommandEvent>,
    mut next_screen: ResMut<NextState<UiScreen>>,
    mut session: ResMut<ClientGameSession>,
    limbo: Res<LimboViewModel>,
    mut refresh: ResMut<MasterRefresh>,
    mut browser: ResMut<ServerBrowserState>,
    cvars: Res<CvarStore>,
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
                master::clear_rows_for(&mut browser, &refresh, false);
                browser.status_message = match refresh.start(&cvars) {
                    Ok(()) => "Querying master servers...".to_owned(),
                    Err(err) => format!("Master server query failed: {err}"),
                };
            }
            ServerBrowserActionEvent::RefreshLan => {
                master::clear_rows_for(&mut browser, &refresh, true);
                browser.status_message = match refresh.start_lan(&cvars) {
                    Ok(()) => "Searching the local network...".to_owned(),
                    Err(err) => format!("LAN query failed: {err}"),
                };
            }
            ServerBrowserActionEvent::RequestStatus(addr) => {
                refresh.request_status(&cvars, *addr);
            }
            ServerBrowserActionEvent::CancelDownload => {
                // ET:Legacy's download cancel disconnects (`stopdl` + `disconnect`).
                let downloading = session.download.is_active();
                if downloading && let Some(net) = session.net.as_mut() {
                    let _ = net.queue_reliable_command("stopdl");
                }
                net_loop::disconnect(&mut session);
                browser.status_message = "Download cancelled.".to_owned();
                next_screen.set(UiScreen::ServerBrowser);
            }
        }
    }

    // Limbo selections stay local until Commit (`CG_LimboPanel_SendSetupMsg`), which sends the
    // `team <t> <class> <weapon>` and `setspawnpt` commands.
    for ev in limbo_reader.read() {
        match ev {
            LimboActionEvent::ConfirmAndClose => {
                let game = server_game(&session, Some(&cvars.0));
                let local = session.cgame.state.local_player();
                let skills: &[u8] = local.map_or(&[], |p| p.skill_levels.as_slice());
                let current = local.map(|p| viewmodels::ui_team(p.team));
                for command in limbo_commit_commands(&limbo, game, skills, current) {
                    queue(command);
                }
            }
            other => debug!(action = ?other, "limbo selection"),
        }
    }

    for ev in chat_reader.read() {
        let cmd = match ev.channel {
            ChatChannel::Global => "say",
            ChatChannel::Team => "say_team",
            ChatChannel::Fireteam => "say_buddy",
        };
        queue(format!("{cmd} {}", quote_arg(&ev.text)));
    }

    for ev in vote_reader.read() {
        let cmd = match ev {
            VoteActionEvent::Yes => "vote yes",
            VoteActionEvent::No => "vote no",
        };
        queue(cmd.to_owned());
    }
}

/// `Info_ValueForKey` without allocating (keys are case-insensitive).
fn info_value<'a>(info: &'a str, key: &str) -> Option<&'a str> {
    let mut parts = info.strip_prefix('\\').unwrap_or(info).split('\\');
    while let (Some(k), Some(v)) = (parts.next(), parts.next()) {
        if k.eq_ignore_ascii_case(key) {
            return Some(v);
        }
    }
    None
}

/// The game module the server runs, which picks its class weapon tables: `gamename` from
/// `CS_SERVERINFO` (set by the game module), else the `fs_game` the server's systeminfo set.
#[must_use]
pub fn server_game(session: &ClientGameSession, cvars: Option<&CvarRegistry>) -> ServerGame {
    let serverinfo = session
        .net
        .as_ref()
        .and_then(NetClient::gamestate)
        .and_then(|gs| gs.configstrings.get(&CS_SERVERINFO));
    let gamename = serverinfo.and_then(|info| info_value(info, "gamename"));
    ServerGame::detect(gamename, cvars.and_then(|c| c.get_str("fs_game")))
}

/// Keeps the limbo weapon lists on the connected server's game tables.
fn sync_limbo_server_game_system(
    session: Res<ClientGameSession>,
    cvars: Res<CvarStore>,
    mut limbo: ResMut<LimboViewModel>,
    mut last_key: Local<Option<(Option<i32>, u64)>>,
) {
    let server_id = session
        .net
        .as_ref()
        .filter(|n| n.gamestate().is_some())
        .map(NetClient::server_id);
    let key = (server_id, cvars.0.generation());
    if *last_key == Some(key) {
        return;
    }
    *last_key = Some(key);
    let game = server_game(&session, Some(&cvars.0));
    if limbo.server_game != game {
        limbo.set_server_game(game);
    }
}

/// Limbo "OK" (`CG_LimboPanel_SendSetupMsg`): `team <r|b> <class> <weapon1> <weapon2>` with
/// the weapon numbers from `game`'s class tables (`Cmd_Team_f` latches them as given), or
/// `team s 0 0 0` when going spectator from a team. The spawn point is not resent: the command
/// map sends `setspawnpt` when a spawn is clicked (`CG_CommandMap_...`).
///
/// `skills` are the local player's skill levels (for the default secondary) and `current` the
/// team the server has the player on.
pub(crate) fn limbo_commit_commands(
    limbo: &LimboViewModel,
    game: ServerGame,
    skills: &[u8],
    current: Option<Team>,
) -> Vec<String> {
    let team = team_letter(limbo.selected_team);
    let cg_team = match limbo.selected_team {
        Team::Axis => etgold_cgame::Team::Axis,
        Team::Allies => etgold_cgame::Team::Allies,
        Team::Spectator => {
            return if current == Some(Team::Spectator) {
                Vec::new()
            } else {
                vec![format!("team {team} 0 0 0")]
            };
        }
    };
    let class = class_number(limbo.selected_class);
    let cg_class = etgold_cgame::PlayerClass::from_i32(i32::from(class)).unwrap_or_default();
    let weapon1 = weapon_number(&limbo.selected_weapon)
        .map(|w| cgame_cmds::game_primary_weapon(game, cg_team, w))
        .or_else(|| {
            cgame_cmds::class_primary_weapons(game, cg_team, cg_class)
                .first()
                .copied()
        })
        .unwrap_or(WeaponId::None);
    let weapon2 = limbo_secondary(limbo, cg_team, cg_class, weapon1, skills);
    // Internal numbering is ET:Legacy's; etmain servers expect vanilla `weapon_t` (#227).
    vec![format!(
        "team {team} {class} {} {}",
        game.weapon_to_wire(weapon1.as_i32()),
        game.weapon_to_wire(weapon2.as_i32())
    )]
}

/// The limbo secondary weapon: the hand-picked one while the skills still allow it and it is
/// not the primary, else `BG_GetBestSecondaryWeapon` (`CG_LimboPanel_SetDefaultWeapon`).
#[must_use]
pub(crate) fn limbo_secondary(
    limbo: &LimboViewModel,
    team: etgold_cgame::Team,
    class: etgold_cgame::PlayerClass,
    weapon1: WeaponId,
    skills: &[u8],
) -> WeaponId {
    let secondaries = cgame_cmds::secondary_weapons_for(team, class);
    let picked = limbo.secondary_manually_set.then(|| {
        secondaries.iter().find(|e| {
            e.0 == limbo.selected_secondary
                && e.0 != weapon1
                && cgame_cmds::secondary_unlocked(e, skills)
        })
    });
    match picked.flatten() {
        Some(entry) => entry.0,
        None => cgame_cmds::best_secondary(&secondaries, weapon1, skills),
    }
}

/// `weapon_t` for a limbo primary weapon label (`bg_public.h`).
pub(crate) fn weapon_number(name: &str) -> Option<WeaponId> {
    Some(match name {
        "MP40" => WeaponId::Mp40,
        "Panzerfaust" => WeaponId::Panzerfaust,
        "Flamethrower" => WeaponId::Flamethrower,
        "Thompson" => WeaponId::Thompson,
        "Sten" => WeaponId::Sten,
        "K43 Rifle Grenade" => WeaponId::Kar98,
        "M1 Garand Rifle Grenade" => WeaponId::Carbine,
        "Mobile MG42" => WeaponId::MobileMg42,
        "K43 Scoped" => WeaponId::K43,
        "M1 Garand Scoped" => WeaponId::Garand,
        "FG42" => WeaponId::Fg42,
        "Mortar" => WeaponId::Mortar,
        "Mobile Browning" => WeaponId::MobileBrowning,
        "Granatwerfer" => WeaponId::Mortar2,
        "Bazooka" => WeaponId::Bazooka,
        "MP 34" => WeaponId::Mp34,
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
pub(crate) fn quote_arg(arg: &str) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;
    use etgold_cvar::CmdArgs;

    #[test]
    fn cgame_cvars_register_without_clobbering_and_uinfo_is_userinfo() {
        let mut reg = CvarRegistry::new();
        let _ = reg.register("cg_fov", "100", CvarFlags::ARCHIVE);
        register_cgame_cvars(&mut reg);
        assert_eq!(reg.get_str("cg_fov"), Some("100"));
        assert_eq!(reg.get_str("cg_zoomDefaultSniper"), Some("20"));
        assert!(
            reg.get("cg_thirdPerson")
                .unwrap()
                .flags()
                .contains(CvarFlags::CHEAT)
        );
        let uinfo = reg.get("cg_uinfo").unwrap();
        assert!(uinfo.flags().contains(CvarFlags::USERINFO));
        assert!(reg.force_set("cg_uinfo", "0 0 125").is_ok());
        assert_eq!(reg.get_str("cg_uinfo"), Some("0 0 125"));
    }

    #[test]
    fn menu_commands_tokenize_back_to_their_arguments() {
        let say = CmdArgs::tokenize(&format!("say {}", quote_arg("hi; \"there\"\n")));
        assert_eq!(say.tokens(), ["say", "hi; there"]);
        assert_eq!(team_letter(Team::Allies), "b");
    }

    #[test]
    fn limbo_deploy_builds_team_class_and_both_weapons() {
        let limbo = LimboViewModel {
            selected_team: Team::Axis,
            selected_class: PlayerClass::Engineer,
            selected_weapon: "K43 Rifle Grenade".to_owned(),
            selected_spawn_id: 2,
            ..LimboViewModel::default()
        };
        // `team r 2 <K43 rifle (23)> <Luger (2)>`; `setspawnpt` went out on the map click.
        assert_eq!(
            limbo_commit_commands(&limbo, ServerGame::Etmain, &[], Some(Team::Allies)),
            vec!["team r 2 23 2".to_owned()]
        );
        let spectator = LimboViewModel {
            selected_team: Team::Spectator,
            ..LimboViewModel::default()
        };
        assert_eq!(
            limbo_commit_commands(&spectator, ServerGame::Legacy, &[], Some(Team::Axis)),
            vec!["team s 0 0 0".to_owned()]
        );
        // Already spectating: nothing to send.
        assert!(
            limbo_commit_commands(&spectator, ServerGame::Legacy, &[], Some(Team::Spectator))
                .is_empty()
        );
    }

    #[test]
    fn limbo_secondary_offers_akimbo_and_soldier_smg_at_level_four() {
        use etgold_cgame::{SK_NUM_SKILLS, SkillCategory};
        let mut skills = [0u8; SK_NUM_SKILLS];
        let mut limbo = LimboViewModel {
            selected_team: Team::Allies,
            selected_class: PlayerClass::Medic,
            selected_weapon: "Thompson".to_owned(),
            ..LimboViewModel::default()
        };
        let sent = |limbo: &LimboViewModel, skills: &[u8]| {
            limbo_commit_commands(limbo, ServerGame::Legacy, skills, Some(Team::Allies)).remove(0)
        };
        // No skills: the Colt (7).
        assert_eq!(sent(&limbo, &skills), "team b 1 8 7");
        // Light Weapons 4: the best default becomes the akimbo Colts (ET:Legacy 35).
        skills[SkillCategory::LightWeapons as usize] = 4;
        assert_eq!(sent(&limbo, &skills), "team b 1 8 35");
        // A hand-picked single Colt is kept.
        limbo.selected_secondary = WeaponId::Colt;
        limbo.secondary_manually_set = true;
        assert_eq!(sent(&limbo, &skills), "team b 1 8 7");
        // Soldier with Heavy Weapons 4 and a heavy primary: the Thompson as secondary.
        skills[SkillCategory::HeavyWeapons as usize] = 4;
        let soldier = LimboViewModel {
            selected_team: Team::Allies,
            selected_class: PlayerClass::Soldier,
            selected_weapon: "Bazooka".to_owned(),
            selected_secondary: WeaponId::Thompson,
            secondary_manually_set: true,
            ..LimboViewModel::default()
        };
        assert_eq!(sent(&soldier, &skills), "team b 0 53 8");
        // ... but never the primary itself.
        let smg = LimboViewModel {
            selected_weapon: "Thompson".to_owned(),
            ..soldier
        };
        assert_ne!(sent(&smg, &skills), "team b 0 8 8");
    }

    #[test]
    fn limbo_deploy_sends_the_legacy_mods_weapon_numbers() {
        let deploy = |team, class, weapon: &str, game| {
            let limbo = LimboViewModel {
                selected_team: team,
                selected_class: class,
                selected_weapon: weapon.to_owned(),
                ..LimboViewModel::default()
            };
            let cmd = limbo_commit_commands(&limbo, game, &[], None).remove(0);
            // Drop the secondary: this test is about the primary numbering.
            cmd.rsplit_once(' ')
                .map_or(cmd.clone(), |(head, _)| head.to_owned())
        };
        let (ax, al) = (Team::Axis, Team::Allies);
        let (sol, cov) = (PlayerClass::Soldier, PlayerClass::CovertOps);
        let (leg, et) = (ServerGame::Legacy, ServerGame::Etmain);
        for (team, class, weapon, game, sent) in [
            // `bg_classes.c`: WP_MOBILE_BROWNING, WP_BAZOOKA, WP_MORTAR2, WP_MP34.
            (al, sol, "Mobile Browning", leg, "team b 0 49"),
            (al, sol, "Bazooka", leg, "team b 0 53"),
            (ax, sol, "Granatwerfer", leg, "team r 0 51"),
            (ax, cov, "MP 34", leg, "team r 4 54"),
            // Unchanged slots, and selections made before the server's game was known.
            (al, cov, "Sten", leg, "team b 4 10"),
            (ax, sol, "Panzerfaust", leg, "team r 0 5"),
            (al, sol, "Panzerfaust", leg, "team b 0 53"),
            (ax, sol, "Mortar", leg, "team r 0 51"),
            // Vanilla servers get vanilla `weapon_t` numbers: 2.60b still has WP_TRIPMINE (29)
            // and WP_LOCKPICK (36), so WP_MORTAR is 35 there (34 in ET:Legacy, #227).
            (al, sol, "Panzerfaust", et, "team b 0 5"),
            (ax, sol, "Mortar", et, "team r 0 35"),
            (al, sol, "Bazooka", et, "team b 0 5"),
        ] {
            assert_eq!(deploy(team, class, weapon, game), sent, "{weapon}");
        }
    }

    #[test]
    fn server_game_reads_gamename_from_serverinfo() {
        let info = "\\mapname\\oasis\\GameName\\legacy\\g_gametype\\4";
        assert_eq!(info_value(info, "gamename"), Some("legacy"));
        assert_eq!(info_value(info, "g_gametype"), Some("4"));
        assert_eq!(info_value(info, "fs_game"), None);
        let mut cvars = CvarRegistry::new();
        let _ = cvars.register("fs_game", "legacy", CvarFlags::INIT);
        let session = ClientGameSession::default();
        assert_eq!(server_game(&session, Some(&cvars)), ServerGame::Legacy);
        assert_eq!(server_game(&session, None), ServerGame::Etmain);
    }

    #[test]
    fn vote_action_event_dispatches_console_vote_commands() {
        #[derive(Resource, Default)]
        struct CapturedCommands(Vec<String>);

        fn collect(
            mut reader: MessageReader<ConsoleCommandEvent>,
            mut out: ResMut<CapturedCommands>,
        ) {
            for ev in reader.read() {
                out.0.push(ev.0.clone());
            }
        }

        let mut app = App::new();
        app.add_plugins(bevy::state::app::StatesPlugin)
            .init_state::<UiScreen>()
            .init_resource::<ClientGameSession>()
            .init_resource::<LimboViewModel>()
            .init_resource::<MasterRefresh>()
            .init_resource::<ServerBrowserState>()
            .init_resource::<CvarStore>()
            .init_resource::<CapturedCommands>()
            .add_message::<ServerBrowserActionEvent>()
            .add_message::<LimboActionEvent>()
            .add_message::<VoteActionEvent>()
            .add_message::<ChatSubmitEvent>()
            .add_message::<ConsoleCommandEvent>()
            .add_systems(
                Update,
                (handle_browser_and_match_actions_system, collect).chain(),
            );

        app.world_mut().write_message(VoteActionEvent::Yes);
        app.world_mut().write_message(VoteActionEvent::No);
        app.update();

        assert_eq!(
            app.world().resource::<CapturedCommands>().0,
            vec!["vote yes".to_owned(), "vote no".to_owned()]
        );
    }

    #[test]
    fn cl_www_download_is_userinfo_and_overrides_default_in_net_config() {
        let mut reg = CvarRegistry::new();
        register_cgame_cvars(&mut reg);
        assert!(
            reg.get("cl_wwwDownload")
                .unwrap()
                .flags()
                .contains(CvarFlags::USERINFO)
        );
        reg.set("cl_wwwDownload", "0").unwrap();
        let cfg = etgold_net::NetClientConfig::from_cvars(&reg);
        assert_eq!(cfg.userinfo.get("cl_wwwDownload"), Some("0"));
        assert!(!cfg.www_download_enabled());
    }

    #[test]
    fn graphics_preset_change_updates_render_vfx_and_six_granular_cvars() {
        let mut app = App::new();
        app.init_resource::<CvarStore>()
            .init_resource::<RenderSettings>()
            .init_resource::<VfxQuality>()
            .add_message::<GraphicsPresetChangedEvent>()
            .add_systems(Update, sync_graphics_preset_system);

        app.world_mut()
            .write_message(GraphicsPresetChangedEvent(GraphicsPreset::EtGold));
        app.update();

        assert_eq!(
            app.world().resource::<RenderSettings>().preset,
            VisualPreset::EtGold
        );
        assert_eq!(*app.world().resource::<VfxQuality>(), VfxQuality::Ultra);
        let reg = &app.world().resource::<CvarStore>().0;
        assert_eq!(reg.get_i32("r_shadowQuality"), Some(3));
        assert_eq!(reg.get_bool("r_ssao"), Some(false));
        assert_eq!(reg.get_f32("r_bloomIntensity"), Some(0.0));
        assert_eq!(reg.get_str("r_antialiasing"), Some("fxaa"));
        assert_eq!(reg.get_i32("r_waterQuality"), Some(2));
        assert_eq!(reg.get_i32("r_particleQuality"), Some(3));

        app.world_mut()
            .write_message(GraphicsPresetChangedEvent(GraphicsPreset::Classic));
        app.update();
        assert_eq!(
            app.world().resource::<RenderSettings>().preset,
            VisualPreset::Classic
        );
        assert_eq!(*app.world().resource::<VfxQuality>(), VfxQuality::Classic);
        let reg = &app.world().resource::<CvarStore>().0;
        assert_eq!(reg.get_i32("r_shadowQuality"), Some(0));
        assert_eq!(reg.get_bool("r_ssao"), Some(false));
        assert_eq!(reg.get_f32("r_bloomIntensity"), Some(0.0));
        assert_eq!(reg.get_str("r_antialiasing"), Some("off"));
        assert_eq!(reg.get_i32("r_waterQuality"), Some(0));
        assert_eq!(reg.get_i32("r_particleQuality"), Some(0));

        // `Custom` never overwrites granular cvars or forces a preset reset.
        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set_i32("r_shadowQuality", 2)
            .unwrap();
        app.world_mut()
            .write_message(GraphicsPresetChangedEvent(GraphicsPreset::Custom));
        app.update();
        let reg = &app.world().resource::<CvarStore>().0;
        assert_eq!(reg.get_i32("r_shadowQuality"), Some(2));
    }
}
