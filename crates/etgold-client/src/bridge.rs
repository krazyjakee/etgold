//! Integration bridge wiring `etgold-vfs`, `etgold-net`, `etgold-cgame`, `render`, `vfx`,
//! `audio`, `input`, and `ui` into a cohesive Bevy 0.20 client runtime.

pub mod auto_actions;
pub mod cgame_cmds;
pub mod download;
pub(crate) mod hosting;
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
use crate::input::ConsoleCommandEvent;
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

    /// End-of-round intermission (see [`cgame_in_intermission`]).
    #[must_use]
    pub fn in_intermission(&self) -> bool {
        cgame_in_intermission(&self.cgame)
    }
}

/// End-of-round intermission: `GS_INTERMISSION` or a `PM_INTERMISSION` snapshot.
#[must_use]
pub fn cgame_in_intermission(cgame: &CGameRuntime) -> bool {
    cgame.state.match_info.game_state == etgold_cgame::GameStateKind::Intermission
        || cgame
            .interpolator
            .snap()
            .is_some_and(|s| s.player_state.pm_type == etgold_cgame::bg_public::PM_INTERMISSION)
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
            // Live-entity models share templates through the render cache; also present in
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
            .add_systems(Update, sync_mod_guid_userinfo_system)
            .add_systems(
                Update,
                (
                    handle_vfs_path_confirmed_system,
                    sync_graphics_preset_system.before(crate::render::sync_graphics_cvars_system),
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
                    handle_scene_shot_command_system,
                    cgame_cmds::handle_cgame_commands_system,
                    crate::ui::scoreboard::request_scores_system,
                    forward_commands_to_server_system,
                )
                    .chain()
                    .after(CmdSystems::Execute),
            )
            .add_systems(
                PostUpdate,
                net_loop::net_frame_system.in_set(net_loop::LiveFrameSet::Produce),
            )
            .add_systems(
                PostUpdate,
                (
                    net_loop::route_cgame_output_system,
                    viewmodels::sync_view_models_system,
                    world::sync_live_entities_system,
                    world::spin_offline_brushes_system,
                    world::sync_live_camera_system,
                )
                    .chain()
                    .after(net_loop::LiveFrameSet::Produce)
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
    if !session.download.is_active() {
        if overlay.active {
            overlay.active = false;
        }
        return;
    }
    let session = &mut *session;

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
        if let Some(sysinfo) = sysinfo.as_deref_mut() {
            // Defer the VFS re-index to the single `sysinfo` remount path (async in
            // `systeminfo_system` or once on the resent gamestate in `mount_for_gamestate`) so
            // downloads never trigger a redundant double VFS rebuild.
            sysinfo.invalidate_vfs_mount();
        } else if let Some(config) = session.vfs.as_ref().map(|v| v.config().clone())
            && let Err(err) = install_vfs(&mut commands, session, config)
        {
            warn!("Failed to remount the VFS after downloading: {err}");
        }
        if std::mem::take(&mut session.download.reconnect_after) {
            // Same server: keep the download history so a bad mirror cannot loop forever.
            session.download.prepare_reconnect();
            cmd_writer.write(ConsoleCommandEvent("reconnect".to_owned()));
        } else if let Some(net) = session.net.as_mut() {
            info!("downloads complete; requesting the gamestate");
            let _ = net.queue_reliable_command("donedl");
            session.link.donedl_sent_secs = Some(time.elapsed_secs_f64());
            session.link.donedl_resends = 0;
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
    // PunkBuster client cvars (#246): opt-in (`0` by default) and propagated in userinfo when set.
    let _ = reg.register(
        "cl_punkbuster",
        "0",
        CvarFlags::ARCHIVE | CvarFlags::USERINFO,
    );
    let _ = reg.register("pb_cl_enable", "0", CvarFlags::ARCHIVE);
    let _ = reg.register("pb_system", "1", CvarFlags::ARCHIVE);
    let _ = reg.register("pb_sleep", "500", CvarFlags::ARCHIVE);
    let _ = reg.register("pb_security", "0", CvarFlags::ARCHIVE);
    let _ = reg.register("pb_lan", "0", CvarFlags::ARCHIVE);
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
                input.buttons.key_up("-zoom", None);
                input.last_user_cmd.wbuttons &= !etgold_net::buttons::WBUTTON_ZOOM;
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
                    // Release latched binocular `+zoom` immediately so this frame's `UserCmd`
                    // never sends `WBUTTON_ZOOM` alongside the newly selected weapon and a
                    // transient interruption cannot drop the unzoom.
                    if out.console_commands.iter().any(|c| c == "-zoom") {
                        input.buttons.key_up("-zoom", None);
                        input.last_user_cmd.wbuttons &= !etgold_net::buttons::WBUTTON_ZOOM;
                    }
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

/// Formats a ready-to-paste `[[shot]]` TOML snippet for the given Bevy camera transform and
/// projection, converting back into ET Z-up coordinates with `look` 256 units ahead.
#[must_use]
pub(crate) fn format_camera_scene_shot(
    name: &str,
    transform: &Transform,
    projection: &Projection,
) -> String {
    let pos_et = crate::render::bevy_to_et_pos(transform.translation);
    let fwd_et = crate::render::bevy_to_et_normal(transform.rotation * Vec3::NEG_Z);
    let look_et = pos_et + fwd_et * etgold_cgame::SCENE_SHOT_LOOK_DISTANCE;
    let fov_deg = match projection {
        Projection::Perspective(p) if p.fov.is_finite() && p.fov > 0.0 => {
            Some(etgold_cgame::vertical_fov_rad_to_et_fov_deg(p.fov))
        }
        _ => None,
    };
    etgold_cgame::format_scene_shot_toml(name, pos_et, look_et, fov_deg)
}

/// Handles `scene_shot [name]`: formats the current 3D camera pose as a `[[shot]]` TOML block
/// (ET Z-up `pos`, `look` 256 units ahead, horizontal `fov`), logs it, prints it to the in-game
/// console, and copies it to the clipboard when available.
fn handle_scene_shot_command_system(
    mut reader: MessageReader<LocalCommandEvent>,
    cameras: Query<
        (&Transform, &Projection),
        (With<Camera3d>, With<crate::render::FreeCamController>),
    >,
    mut console: MessageWriter<ConsolePrintEvent>,
    mut clipboard: Option<ResMut<bevy_egui::EguiClipboard>>,
    mut shot_counter: Local<u32>,
) {
    for ev in reader.read() {
        if ev.name() != "scene_shot" {
            continue;
        }
        let raw_name = ev.0.argv(1);
        let shot_name = if raw_name.is_empty() {
            *shot_counter = shot_counter.saturating_add(1);
            format!("shot_{}", *shot_counter)
        } else if etgold_cgame::is_valid_scene_ident(raw_name) {
            raw_name.to_owned()
        } else {
            console.write(ConsolePrintEvent(format!(
                "^1scene_shot: invalid shot name \"{raw_name}\" (use ASCII letters, digits, '_', '-', or non-leading '.')"
            )));
            continue;
        };
        let Ok((transform, projection)) = cameras.single() else {
            console.write(ConsolePrintEvent(
                "^1scene_shot: no active 3D camera".to_owned(),
            ));
            continue;
        };
        let block = format_camera_scene_shot(&shot_name, transform, projection);
        info!(shot = %shot_name, "\n{block}");
        let copied = if let Some(cb) = clipboard.as_deref_mut() {
            cb.set_text(&block);
            true
        } else {
            false
        };
        let mut msg = block.trim_end().to_owned();
        if copied {
            msg.push_str("\n^2(copied to clipboard)");
        }
        console.write(ConsolePrintEvent(msg));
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

/// The game module the server runs, which picks its class weapon tables: `gamename` from
/// `CS_SERVERINFO` (set by the game module), else the `fs_game` the server's systeminfo set.
#[must_use]
pub fn server_game(session: &ClientGameSession, cvars: Option<&CvarRegistry>) -> ServerGame {
    let configstrings = session
        .net
        .as_ref()
        .and_then(NetClient::gamestate)
        .map(|gs| &gs.configstrings);
    // An ETGold Native server (`etgold_profile native`) runs ETGold's own game module, which
    // uses the internal (ET:Legacy) class tables and weapon numbering.
    let native = configstrings
        .and_then(|cs| cs.get(&etgold_cgame::CS_SYSTEMINFO))
        .is_some_and(|info| {
            etgold_cvar::info_value_for_key(info, etgold_net::ETGOLD_PROFILE_KEY)
                .trim()
                .eq_ignore_ascii_case("native")
        });
    if native {
        return ServerGame::Legacy;
    }
    let serverinfo = configstrings.and_then(|cs| cs.get(&CS_SERVERINFO));
    let gamename = serverinfo.map(|info| etgold_cvar::info_value_for_key(info, "gamename"));
    ServerGame::detect(gamename, cvars.and_then(|c| c.get_str("fs_game")))
}

/// Keeps exactly one community-mod GUID (`sil_guid`, `n_guid` or `etpro_guid`) in userinfo: the
/// one the connected server's mod reads (`ModCapabilities::custom_guid_cvar`), and none while
/// disconnected or on any other mod, so no server learns another mod's identity GUID.
fn sync_mod_guid_userinfo_system(
    mut session: ResMut<ClientGameSession>,
    mut cvars: ResMut<CvarStore>,
    mut last_active: Local<Option<Option<&'static str>>>,
) {
    let active = session
        .net
        .as_ref()
        .filter(|n| n.gamestate().is_some())
        .and_then(|_| session.cgame.game_profile().capabilities().custom_guid_cvar);
    if *last_active == Some(active) {
        return;
    }
    let home = cvars
        .0
        .get_str("fs_homepath")
        .filter(|h| !h.is_empty())
        .map(std::path::PathBuf::from);
    let Some(home) = home else {
        return;
    };
    *last_active = Some(active);
    if let Err(err) = etgold_net::sync_mod_guid_cvars(&mut cvars.0, &home, active) {
        warn!(%err, guid_cvar = ?active, "failed to set up mod GUID");
    }
    if let Some(net) = session.net.as_mut() {
        // `userinfo_from_cvars` keeps keys missing from the registry, so withdraw stale mod
        // GUIDs from the base first; the server then gets a userinfo without them.
        let mut base = net.config().userinfo.clone();
        for name in etgold_net::MOD_GUID_CVARS {
            if Some(name) != active {
                let _ = base.remove(name);
            }
        }
        let info = etgold_net::userinfo_from_cvars(&cvars.0, &base);
        if let Err(err) = net.update_userinfo(info) {
            warn!(%err, "failed to queue mod GUID userinfo update");
        }
    }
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
    let weapon1_internal = limbo_primary_weapon_internal(&limbo.selected_weapon, game, cg_team)
        .or_else(|| {
            cgame_cmds::class_primary_weapons(game, cg_team, cg_class)
                .first()
                .map(|w| w.as_i32())
        })
        .unwrap_or(0);
    let weapon1_for_secondary = WeaponId::from_i32(weapon1_internal).unwrap_or(WeaponId::None);
    let weapon2 = limbo_secondary(limbo, cg_team, cg_class, weapon1_for_secondary, skills);
    // Internal numbering is ET:Legacy + extended mod slots; convert back to server wire IDs.
    vec![format!(
        "team {team} {class} {} {}",
        game.weapon_to_wire(weapon1_internal),
        game.weapon_to_wire(weapon2.as_i32())
    )]
}

/// Resolves a Limbo primary weapon label to its internal weapon slot (`0..64`), including
/// community mod weapons (`M97 Shotgun`, `BAR`, `StG 44`, `Venom`).
pub(crate) fn limbo_primary_weapon_internal(
    name: &str,
    game: ServerGame,
    team: etgold_cgame::Team,
) -> Option<i32> {
    if game == ServerGame::NoQuarter {
        match name {
            "M97 Shotgun" => return Some(etgold_physics::WP_MOD_SHOTGUN),
            "BAR" => return Some(etgold_physics::WP_NQ_BAR),
            "StG 44" => return Some(etgold_physics::WP_NQ_STG44),
            "Venom" => return Some(etgold_physics::WP_NQ_VENOM),
            // No Quarter gives Allied Covert Ops the BAR instead of the FG42.
            "FG42" if team == etgold_cgame::Team::Allies => {
                return Some(etgold_physics::WP_NQ_BAR);
            }
            _ => {}
        }
    }
    weapon_number(name).map(|w| cgame_cmds::game_primary_weapon(game, team, w).as_i32())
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
mod tests;

#[cfg(test)]
mod download_system_tests {
    use super::*;

    #[derive(Resource, Default)]
    struct ChangeProbe {
        session_changed: bool,
        overlay_changed: bool,
        sysinfo_changed: bool,
    }

    fn record_changes(
        session: Res<ClientGameSession>,
        overlay: Res<DownloadOverlayState>,
        sysinfo: Option<Res<SystemInfoState>>,
        mut probe: ResMut<ChangeProbe>,
    ) {
        probe.session_changed = session.is_changed();
        probe.overlay_changed = overlay.is_changed();
        probe.sysinfo_changed = sysinfo.is_some_and(|s| s.is_changed());
    }

    #[test]
    fn idle_download_frame_does_not_mark_session_changed() {
        let mut app = App::new();
        app.init_resource::<Time<Real>>()
            .init_resource::<ClientGameSession>()
            .init_resource::<DownloadOverlayState>()
            .init_resource::<SystemInfoState>()
            .init_resource::<ChangeProbe>()
            .add_message::<ConsoleCommandEvent>()
            .add_systems(Update, (download_frame_system, record_changes).chain());

        // First tick clears initial resource insertion ticks.
        app.update();
        // Second idle tick must not deref_mut `session` or `overlay`.
        app.update();
        let probe = app.world().resource::<ChangeProbe>();
        assert!(!probe.session_changed);
        assert!(!probe.overlay_changed);
        assert!(!probe.sysinfo_changed);
    }

    #[test]
    fn download_complete_defers_vfs_remount_to_sysinfo_without_sync_rebuild() {
        let pid = std::process::id();
        let root = std::env::temp_dir().join(format!("etgold-bridge-dl-remount-{pid}"));
        let _ = std::fs::remove_dir_all(&root);
        let base = root.join("base");
        let home = root.join("home");
        std::fs::create_dir_all(base.join("etmain")).unwrap();
        std::fs::create_dir_all(home.join("etmain")).unwrap();

        let config = VfsConfig::new(&base, &home, "etmain");
        let vfs = Arc::new(Vfs::mount(config).expect("mount"));

        let mut app = App::new();
        app.init_resource::<Time<Real>>()
            .init_resource::<ClientGameSession>()
            .init_resource::<DownloadOverlayState>()
            .init_resource::<SystemInfoState>()
            .init_resource::<ChangeProbe>()
            .add_message::<ConsoleCommandEvent>()
            .add_systems(Update, (download_frame_system, record_changes).chain());

        app.world_mut().resource_mut::<ClientGameSession>().vfs = Some(Arc::clone(&vfs));
        app.update();

        {
            let mut session = app.world_mut().resource_mut::<ClientGameSession>();
            session.download.complete = true;
            session.download.reconnect_after = true;
        }
        {
            let mut overlay = app.world_mut().resource_mut::<DownloadOverlayState>();
            overlay.active = true;
        }
        app.update();

        let session = app.world().resource::<ClientGameSession>();
        assert!(!session.download.complete);
        assert!(
            Arc::ptr_eq(&vfs, session.vfs.as_ref().expect("vfs still mounted")),
            "download completion must not synchronously rebuild the VFS before sysinfo"
        );
        assert!(
            !app.world().contains_resource::<MapVfsResource>(),
            "sysinfo owns the single remount after downloads"
        );
        assert!(!app.world().resource::<DownloadOverlayState>().active);
        assert!(app.world().resource::<ChangeProbe>().sysinfo_changed);

        let cmds: Vec<String> = app
            .world_mut()
            .resource_mut::<Messages<ConsoleCommandEvent>>()
            .drain()
            .map(|ev| ev.0)
            .collect();
        assert_eq!(cmds, vec!["reconnect".to_owned()]);

        let _ = std::fs::remove_dir_all(&root);
    }
}
