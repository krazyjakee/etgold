//! ETGold client UI: `bevy_ui` HUD, egui menus (browser, settings, limbo, wizard), console and
//! in-game overlays.

pub mod asset_downloader;
pub mod brand;
pub mod browser;
pub mod capture_markers;
pub mod chat;
pub mod command_map;
pub mod compass;
pub(crate) mod compass_material;
pub mod connection;
pub mod console;
pub mod controller_ui;
pub mod credits;
pub mod crosshair;
pub mod damage;
pub mod debriefing;
pub mod fireteam;
pub mod fonts;
pub mod hd_textures;
pub mod hud;
pub mod hud_editor;
pub mod hud_extras;
pub mod hud_head;
pub mod hud_layout;
pub mod hud_timers;
pub mod ingame_menu;
pub mod input_hints;
pub mod join_flow;
pub mod limbo;
pub mod limbo_preview;
pub mod menu_backdrop;
pub mod overlays;
pub mod popups;
pub mod quickmessage;
pub mod scoreboard;
pub mod server_prompts;
pub mod settings;
pub mod shoutcaster;
pub mod spectator;
pub mod state;
pub mod stats;
pub mod territory_hud;
pub mod theme;
pub mod update;
pub mod vehicle_hud;
pub mod vfs_assets;
pub mod video;
pub mod virtual_screen;
pub mod vote_menu;
pub mod wizard;

use bevy::camera::CameraUpdateSystems;
use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use bevy_egui::input::EguiWantsInput;
use bevy_egui::{
    EguiContexts, EguiInput, EguiPlugin, EguiPostUpdateSet, EguiPreUpdateSet,
    EguiPrimaryContextPass, EguiRenderOutput,
};
use etgold_physics::pmove::{PERS_TEAM, PmFlags, STAT_HEALTH, TEAM_SPECTATOR};

use crate::cmd::{CmdSystems, LocalCommandEvent};
use crate::input::InputState;

pub use browser::MapExplorerState;
pub use console::ConsoleState;
pub use join_flow::JoinFlowState;
use settings::SettingsDraft;
pub use state::{
    ActiveVote, ChatChannel, ChatEntry, ChatSubmitEvent, CvarStore, DevToolsState,
    DownloadOverlayState, EtDataPathConfirmedEvent, FireteamMember, FireteamViewModel,
    GraphicsPreset, GraphicsPresetChangedEvent, HudViewModel, KillFeedEntry, LimboActionEvent,
    LimboViewModel, MapMarker, MapMarkerKind, ModCompatibility, NetGraphHistory, NetGraphSample,
    PlayerClass, ScoreboardPlayer, ScoreboardViewModel, ServerBrowserActionEvent,
    ServerBrowserState, ServerEntry, SpawnPointPin, Team, UiOverlays, UiScreen, VoteActionEvent,
};
pub use wizard::{WizardState, validate_et_data_dir};

/// Bevy plugin wiring every ETGold UI screen, HUD, overlay, console, settings, and wizard system.
pub struct EtUiPlugin;

impl Plugin for EtUiPlugin {
    fn build(&self, app: &mut App) {
        if !app.is_plugin_added::<EguiPlugin>() {
            app.add_plugins(EguiPlugin::default());
        }
        // Gate the entire `bevy_egui` pass behind `any_egui_overlay_visible` so pure gameplay
        // (with native `bevy_ui` HUD, compass, and compact fireteam overlay) executes zero egui
        // systems, layout, tessellation, or GPU uploads (#126).
        app.configure_sets(
            PreUpdate,
            (EguiPreUpdateSet::ProcessInput, EguiPreUpdateSet::BeginPass)
                .run_if(any_egui_overlay_visible),
        );
        // Run egui passes after transform propagation and camera updates so world-projected
        // overlays (spectator nameplates, shoutcaster trails, capture markers) use the current
        // frame's camera `GlobalTransform` and projection matrix.
        app.configure_sets(
            PostUpdate,
            (
                EguiPostUpdateSet::EndPass
                    .after(TransformSystems::Propagate)
                    .after(CameraUpdateSystems),
                EguiPostUpdateSet::ProcessOutput,
            )
                .run_if(any_egui_overlay_visible),
        );
        app.add_systems(
            PostUpdate,
            clear_egui_when_hidden_system.run_if(not(any_egui_overlay_visible)),
        );
        // The systems of the egui pass all borrow the primary egui context (`EguiContexts`), so
        // they can never overlap: the multi-threaded executor only adds a task hand-off for each
        // of the ~60 of them, every frame, in game too.
        app.edit_schedule(EguiPrimaryContextPass, |schedule| {
            schedule.set_executor(bevy::ecs::schedule::SingleThreadedExecutor::new());
        });
        app.add_plugins(connection::ConnectionUiPlugin);
        app.add_plugins(menu_backdrop::MenuBackdropPlugin);
        app.add_plugins(credits::CreditsUiPlugin);
        app.add_plugins(quickmessage::QuickMessagePlugin);
        app.add_plugins((
            spectator::SpectatorHudPlugin,
            server_prompts::ServerPromptsPlugin,
        ));
        app.add_plugins((
            shoutcaster::ShoutcasterPlugin,
            crate::render::multiview::MultiviewPlugin,
        ));
        app.add_plugins((
            browser::BrowserUiPlugin,
            ingame_menu::IngameMenuPlugin,
            video::VideoSettingsPlugin,
            vehicle_hud::VehicleHudPlugin,
        ));

        app.init_state::<UiScreen>()
            .init_resource::<UiOverlays>()
            .init_resource::<CvarStore>()
            .init_resource::<HudViewModel>()
            .init_resource::<LimboViewModel>()
            .init_resource::<JoinFlowState>()
            .init_resource::<ScoreboardViewModel>()
            .init_resource::<FireteamViewModel>()
            .init_resource::<ServerBrowserState>()
            .init_resource::<DownloadOverlayState>()
            .init_resource::<NetGraphHistory>()
            .init_resource::<DevToolsState>()
            .init_resource::<ConsoleState>()
            .init_resource::<SettingsDraft>()
            .init_resource::<WizardState>()
            .init_resource::<hd_textures::HdTextures>()
            .init_resource::<vfs_assets::UiVfsImages>()
            .init_resource::<fonts::EtVfsFonts>()
            .init_resource::<hud::HudViewport>()
            .add_message::<LimboActionEvent>()
            .add_message::<ServerBrowserActionEvent>()
            .add_message::<VoteActionEvent>()
            .add_message::<ChatSubmitEvent>()
            .add_message::<GraphicsPresetChangedEvent>()
            .add_message::<EtDataPathConfirmedEvent>()
            .add_systems(
                Startup,
                (
                    fonts::install_bevy_default_font_system,
                    hud::spawn_hud_system,
                    menu_backdrop::spawn_menu_backdrop_system,
                    wizard::init_wizard_scan_system,
                ),
            )
            .add_systems(
                Update,
                (
                    brand::set_primary_window_icon_system,
                    dispatch_ui_console_commands_system.after(CmdSystems::Execute),
                    coordinate_frontend_modals_system.after(dispatch_ui_console_commands_system),
                    // Must not be `.after(dispatch_ui_console_commands_system)`: capture sync
                    // feeds `InputSets::Gate` -> `Poll` -> `CmdSystems::Execute` -> dispatch, so
                    // that would form a schedule cycle. Dispatch's overlay edits (e.g.
                    // `openlimbomenu` hiding the join flow) are observed on the next frame.
                    join_flow::sync_join_flow_lifecycle_system
                        .before(sync_gameplay_input_capture_system),
                    sync_gameplay_input_capture_system,
                    ingame_menu::release_gameplay_input_system
                        .after(sync_gameplay_input_capture_system)
                        .after(ingame_menu::ingame_menu_escape_system),
                    hud::update_hud_visibility_system,
                    hud::handle_hud_interactive_input_system,
                    settings::capture_keybind_remap_system,
                    hd_textures::update_hd_textures_system,
                ),
            )
            .add_systems(
                Update,
                (
                    vfs_assets::load_ui_vfs_assets_system,
                    hud::update_hud_metrics_system,
                    hud::update_hud_decor_system,
                    hud::update_hud_crosshair_system,
                    hud::update_hud_feeds_system,
                    hud::layout_hud_system,
                    hud::update_hud_bitmap_text_system,
                    vfs_assets::apply_vfs_image_slots_system,
                    menu_backdrop::update_menu_backdrop_system,
                )
                    .chain()
                    .after(hud::handle_hud_interactive_input_system),
            )
            .add_systems(
                EguiPrimaryContextPass,
                (
                    apply_et_theme_once_system,
                    sync_egui_ui_scale_system,
                    brand::render_branded_fallback_backdrop_system.run_if(not_in_game),
                    wizard::render_first_launch_wizard_system.run_if(is_first_launch_wizard),
                    browser::render_main_menu_and_browser_system,
                    hud::render_map_explorer_overlay_system.run_if(is_offline_map_explorer_screen),
                    join_flow::render_join_flow_system,
                    limbo::render_limbo_menu_system,
                    scoreboard::render_scoreboard_and_fireteam_system,
                    settings::render_settings_window_system,
                    console::render_console_and_devtools_system,
                )
                    .chain()
                    .run_if(any_egui_overlay_visible),
            );
        // HUD crosshair, popups, chat, timers and hit / damage feedback.
        app.add_plugins((
            chat::ChatPlugin,
            crosshair::CrosshairPlugin,
            damage::DamagePlugin,
            hud_timers::HudTimersPlugin,
            popups::PopupsPlugin,
        ));
        // Compass / command map, territory status HUD, fireteams, stats & debriefing.
        app.add_plugins((
            command_map::CommandMapPlugin,
            compass::CompassPlugin,
            territory_hud::TerritoryHudPlugin,
            capture_markers::CaptureMarkersPlugin,
            fireteam::FireteamPlugin,
            stats::StatsPlugin,
            debriefing::DebriefingPlugin,
            hud_head::HudHeadPlugin,
            limbo_preview::LimboPreviewPlugin,
        ))
        .add_systems(
            Update,
            debriefing::release_cursor_for_panels_system.after(sync_gameplay_input_capture_system),
        );
        // HUD layout registry / profiles / editor, custom fonts and context overlays.
        app.add_plugins((
            hud_layout::HudLayoutPlugin,
            hud_editor::HudEditorPlugin,
            fonts::CustomFontPlugin,
            overlays::ContextOverlaysPlugin,
        ))
        .add_systems(
            Update,
            hud_editor::release_cursor_while_editing_system
                .after(sync_gameplay_input_capture_system),
        );
    }
}

/// Minimum manual `ui_scale` multiplier for `bevy_egui` menus.
pub const UI_SCALE_MIN: f32 = 0.75;
/// Maximum `ui_scale` multiplier for `bevy_egui` menus.
pub const UI_SCALE_MAX: f32 = 2.0;

/// Computes the automatic resolution-aware `bevy_egui` zoom factor from logical window
/// dimensions (already divided by OS DPI via `Window::scale_factor`), scaling smoothly above
/// 1080p for 1440p, ultrawide, and 4K displays without overflowing narrower aspect ratios.
#[must_use]
pub fn auto_ui_scale(logical_width: f32, logical_height: f32) -> f32 {
    if !logical_width.is_finite()
        || !logical_height.is_finite()
        || logical_width <= 0.0
        || logical_height <= 0.0
    {
        return 1.0;
    }
    let h_ratio = logical_height / 1080.0;
    let w_ratio = logical_width / 1440.0;
    let raw = h_ratio.min(w_ratio).clamp(1.0, UI_SCALE_MAX);
    // Snap to 0.05 increments so 1px borders and glyphs stay crisp.
    (raw * 20.0).round() / 20.0
}

/// Resolves the active `bevy_egui` zoom factor: manual `ui_scale` when positive (`0.75..=2.0`),
/// or [`auto_ui_scale`] when `0` / unset (`Auto`).
#[must_use]
pub fn effective_ui_scale(
    ui_scale_cvar: Option<f32>,
    logical_width: f32,
    logical_height: f32,
) -> f32 {
    if let Some(manual) = ui_scale_cvar.filter(|v| v.is_finite() && *v > 0.0) {
        manual.clamp(UI_SCALE_MIN, UI_SCALE_MAX)
    } else {
        auto_ui_scale(logical_width, logical_height)
    }
}

fn not_in_game(screen: Res<State<UiScreen>>) -> bool {
    *screen.get() != UiScreen::InGame
}

fn is_first_launch_wizard(screen: Res<State<UiScreen>>) -> bool {
    *screen.get() == UiScreen::FirstLaunchWizard
}

fn is_offline_map_explorer_screen(
    screen: Res<State<UiScreen>>,
    session: Option<Res<crate::bridge::ClientGameSession>>,
    frame: Option<Res<crate::bridge::net_loop::LiveFrame>>,
) -> bool {
    *screen.get() == UiScreen::InGame
        && hud::is_offline_map_explorer(session.as_deref(), frame.as_deref())
}

/// Core UI/gameplay resources inspected by [`any_egui_overlay_visible`].
#[derive(SystemParam)]
struct CoreEguiGateParams<'w> {
    screen: Option<Res<'w, State<UiScreen>>>,
    overlays: Option<Res<'w, UiOverlays>>,
    hud: Option<Res<'w, HudViewModel>>,
    session: Option<Res<'w, crate::bridge::ClientGameSession>>,
    frame: Option<Res<'w, crate::bridge::net_loop::LiveFrame>>,
    cvars: Option<Res<'w, CvarStore>>,
    automap: Option<Res<'w, command_map::AutomapState>>,
    fireteam_ui: Option<Res<'w, fireteam::FireteamUiState>>,
    hud_layout: Option<Res<'w, hud_layout::HudLayout>>,
    ingame_menu: Option<Res<'w, ingame_menu::IngameMenuState>>,
    debriefing: Option<Res<'w, debriefing::DebriefingState>>,
    stats: Option<Res<'w, stats::StatsState>>,
}

/// Secondary modal/overlay resources inspected by [`any_egui_overlay_visible`].
#[derive(SystemParam)]
struct AuxEguiGateParams<'w> {
    quickmessage: Option<Res<'w, quickmessage::QuickMessageMenu>>,
    prompts: Option<Res<'w, server_prompts::ServerPromptState>>,
    connection: Option<Res<'w, connection::ConnectionUiState>>,
    video: Option<Res<'w, video::VideoState>>,
    credits: Option<Res<'w, credits::CreditsUiState>>,
    vehicle_hud: Option<Res<'w, vehicle_hud::VehicleHudResource>>,
    multiview: Option<Res<'w, crate::render::multiview::MultiviewViews>>,
    profiles: Option<Res<'w, crate::profile::ProfileManagerState>>,
    demos: Option<Res<'w, crate::demo_play::DemoUiState>>,
    demo_playback: Option<Res<'w, crate::demo_play::DemoPlayback>>,
    cinematic: Option<Res<'w, crate::roq::CinematicPlayerState>>,
    map_explorer: Option<Res<'w, MapExplorerState>>,
}

/// Combined [`SystemParam`] for [`any_egui_overlay_visible`].
#[derive(SystemParam)]
pub struct EguiOverlayGateParams<'w> {
    core: CoreEguiGateParams<'w>,
    aux: AuxEguiGateParams<'w>,
}

/// Returns `true` iff any `bevy_egui` screen, modal, menu, console, scoreboard, expanded automap,
/// or rare gameplay egui overlay is currently visible.
///
/// Returns `false` during pure gameplay (including with the native `bevy_ui` HUD, compass minimap,
/// compact fireteam box, and overhead fireteam sprites all active) so `EguiPrimaryContextPass`
/// executes zero systems (#126).
#[must_use]
pub fn any_egui_overlay_visible(params: EguiOverlayGateParams<'_>) -> bool {
    let core = &params.core;
    let aux = &params.aux;

    // Non-gameplay screens (MainMenu, FirstLaunchWizard, ServerBrowser, Connecting, Downloading).
    if core
        .screen
        .as_deref()
        .is_some_and(|s| *s.get() != UiScreen::InGame)
    {
        return true;
    }

    // Standard egui overlay flags (note: chat input is native `bevy_ui`).
    if core.overlays.as_deref().is_some_and(|o| {
        o.show_limbo
            || o.show_join_flow
            || o.show_scoreboard
            || o.show_console
            || o.show_settings
            || o.show_netgraph
            || o.show_dev_tools
    }) {
        return true;
    }

    // Offline Map Explorer overlay (suppressed during synthetic HUD previews).
    let preview_playing = core.hud.as_deref().is_some_and(|h| h.feedback.playing);
    if !preview_playing
        && hud::is_offline_map_explorer(core.session.as_deref(), core.frame.as_deref())
    {
        return true;
    }

    // On-demand in-game egui windows & modals.
    if core.automap.as_deref().is_some_and(|a| a.expanded)
        || core
            .fireteam_ui
            .as_deref()
            .is_some_and(|f| f.show_menu || f.prompt.is_some() || f.status.is_some())
        || core.hud_layout.as_deref().is_some_and(|l| l.editing)
        || core.ingame_menu.as_deref().is_some_and(|m| m.open)
        || core.debriefing.as_deref().is_some_and(|d| d.show)
        || core
            .stats
            .as_deref()
            .is_some_and(|s| s.show_stats || s.show_topshots || s.show_objectives)
        || aux
            .quickmessage
            .as_deref()
            .is_some_and(|q| q.open.is_some())
        || aux.prompts.as_deref().is_some_and(|p| p.active.is_some())
        || aux
            .connection
            .as_deref()
            .is_some_and(|c| c.dialog.is_some() || c.stage.is_some())
        || aux.video.as_deref().is_some_and(|v| v.pending.is_some())
        || aux
            .credits
            .as_deref()
            .is_some_and(|c| c.show_credits || c.show_changelog)
        || aux
            .vehicle_hud
            .as_deref()
            .is_some_and(|v| v.state.is_some() || v.nearby.is_some())
        || aux
            .multiview
            .as_deref()
            .is_some_and(|m| m.state.is_active() || m.state.total_clients() > 0)
        || aux.profiles.as_deref().is_some_and(|p| p.open)
        || aux.demos.as_deref().is_some_and(|d| d.show_browser)
        || aux
            .demo_playback
            .as_deref()
            .is_some_and(crate::demo_play::DemoPlayback::active)
        || aux
            .cinematic
            .as_deref()
            .is_some_and(crate::roq::CinematicPlayerState::is_playing)
        || aux.map_explorer.as_deref().is_some_and(|m| m.open)
    {
        return true;
    }

    // Live match state that still draws specialized egui overlays (Territory mode HUD / capture
    // markers, shoutcaster overlay, cheat grenade trails, or spectator / wounded / limbo banner).
    if core.frame.as_deref().is_some_and(|f| f.active)
        && let Some(session) = core.session.as_deref()
    {
        let state = &session.cgame.state;
        if state.territory.is_active() || state.active_capture_zone.is_some() {
            return true;
        }
        if state.cast.is_shoutcaster(state.local_client_num) {
            return true;
        }
        if core.cvars.as_deref().is_some_and(|c| {
            c.0.cheats_enabled() && c.0.get_i32("cg_shoutcastGrenadeTrail").unwrap_or(0) != 0
        }) {
            return true;
        }
        if !session.in_intermission()
            && let Some(snap) = session.cgame.interpolator.snap()
        {
            let ps = &snap.player_state;
            let health = ps.stats.get(STAT_HEALTH).copied().map_or(0, i32::from);
            let ps_team = ps.persistant.get(PERS_TEAM).copied().map_or(0, i32::from);
            let pm_flags = PmFlags::from_bits_truncate(ps.pm_flags as u32);
            let local_team = state
                .players
                .get(&state.local_client_num)
                .map_or(etgold_cgame::Team::Spectator, |p| p.team);
            let spectator_or_wounded = health <= 0
                || ps_team == TEAM_SPECTATOR
                || pm_flags.contains(PmFlags::LIMBO)
                || pm_flags.contains(PmFlags::FOLLOW)
                || (session.is_connected() && local_team == etgold_cgame::Team::Spectator);
            if spectator_or_wounded {
                return true;
            }
        }
    }

    false
}

/// Clears residual egui input/wants-input/paint state whenever [`any_egui_overlay_visible`] is
/// `false`, ensuring keys pressed during gameplay never replay when a menu opens later and no
/// stale paint jobs remain queued.
fn clear_egui_when_hidden_system(
    mut inputs: Query<&mut EguiInput>,
    mut outputs: Query<&mut EguiRenderOutput>,
    wants_input: Option<ResMut<EguiWantsInput>>,
) {
    if let Some(mut wants) = wants_input
        && wants.wants_any_input()
    {
        *wants = EguiWantsInput::default();
    }
    for mut input in &mut inputs {
        if !input.events.is_empty() {
            input.events.clear();
        }
    }
    for mut output in &mut outputs {
        if !output.paint_jobs.is_empty() {
            output.paint_jobs.clear();
        }
    }
}

fn apply_et_theme_once_system(mut contexts: EguiContexts, mut initialized: Local<bool>) {
    if *initialized {
        return;
    }
    if let Ok(ctx) = contexts.ctx_mut() {
        theme::apply_et_egui_theme(ctx);
        fonts::install_egui_fonts(ctx);
        *initialized = true;
    }
}

/// Keeps `egui::Context::zoom_factor` synced with `ui_scale` and the primary window's logical
/// resolution so menus remain legible on 1440p and 4K displays.
fn sync_egui_ui_scale_system(
    mut contexts: EguiContexts,
    windows: Query<&Window, With<PrimaryWindow>>,
    cvars: Option<Res<CvarStore>>,
    mut cache: Local<Option<(Option<u64>, u32, u32)>>,
) {
    let (w, h) = windows
        .single()
        .map_or((1920.0, 1080.0), |win| (win.width(), win.height()));
    let cvar_gen = cvars.as_deref().map(|c| c.0.generation());
    let key = (cvar_gen, w.to_bits(), h.to_bits());
    if *cache == Some(key) {
        return;
    }
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    *cache = Some(key);
    let cvar = cvars.as_deref().and_then(|c| c.0.get_f32("ui_scale"));
    let target = effective_ui_scale(cvar, w, h);
    if (ctx.zoom_factor() - target).abs() > 1e-4 {
        ctx.set_zoom_factor(target);
    }
}

/// Translates UI-owned [`LocalCommandEvent`]s into overlay state transitions and view actions.
#[allow(clippy::too_many_arguments)]
fn dispatch_ui_console_commands_system(
    mut cmd_reader: MessageReader<LocalCommandEvent>,
    screen: Res<State<UiScreen>>,
    mut next_screen: ResMut<NextState<UiScreen>>,
    mut overlays: ResMut<UiOverlays>,
    debriefing: Option<Res<debriefing::DebriefingState>>,
    mut console: ResMut<ConsoleState>,
    mut hud: ResMut<HudViewModel>,
    mut app_exit: MessageWriter<AppExit>,
) {
    let in_intermission = debriefing.as_deref().is_some_and(|d| d.intermission);
    for ev in cmd_reader.read() {
        let in_game = *screen.get() == UiScreen::InGame;
        match ev.name().as_str() {
            "toggleconsole" => {
                overlays.show_console = !overlays.show_console;
                if overlays.show_console {
                    console.focus_input_next_frame = true;
                }
            }
            "openlimbomenu" => {
                if in_game && !in_intermission {
                    overlays.show_limbo = !overlays.show_limbo;
                    if overlays.show_limbo {
                        overlays.show_join_flow = false;
                    }
                }
            }
            "+scores" => {
                if in_game && !in_intermission {
                    overlays.show_scoreboard = true;
                }
            }
            "-scores" => {
                overlays.show_scoreboard = false;
            }
            "messagemode" => {
                if in_game {
                    overlays.chat_channel = ChatChannel::Global;
                    overlays.show_chat_input = true;
                    hud.chat_draft.clear();
                }
            }
            "messagemode2" => {
                if in_game {
                    overlays.chat_channel = ChatChannel::Team;
                    overlays.show_chat_input = true;
                    hud.chat_draft.clear();
                }
            }
            "messagemode3" => {
                if in_game {
                    overlays.chat_channel = ChatChannel::Fireteam;
                    overlays.show_chat_input = true;
                    hud.chat_draft.clear();
                }
            }
            "vote" => {
                // Local callvote tally; the command itself is forwarded to the server.
                let choice = ev.0.argv(1).to_ascii_lowercase();
                let yes = matches!(choice.as_str(), "yes" | "y" | "1");
                let no = matches!(choice.as_str(), "no" | "n" | "0");
                if let Some(vote) = &mut hud.active_vote
                    && vote.local_voted.is_none()
                    && (yes || no)
                {
                    vote.local_voted = Some(yes);
                    if yes {
                        vote.yes_votes += 1;
                    } else {
                        vote.no_votes += 1;
                    }
                }
            }
            "netgraph" | "toggle_netgraph" => {
                overlays.show_netgraph = !overlays.show_netgraph;
            }
            "devtools" | "toggle_devtools" => {
                overlays.show_dev_tools = !overlays.show_dev_tools;
            }
            "open_settings" => {
                overlays.show_settings = !overlays.show_settings;
            }
            "playonline" => {
                next_screen.set(UiScreen::ServerBrowser);
            }
            "disconnect" => {
                overlays.show_limbo = false;
                overlays.show_join_flow = false;
                overlays.show_scoreboard = false;
                overlays.show_chat_input = false;
                next_screen.set(UiScreen::MainMenu);
            }
            "quit" => {
                app_exit.write(AppExit::Success);
            }
            _ => {}
        }
    }
}

/// Centered front-end modals on `UiScreen::MainMenu`, in tie-break priority order.
const SETTINGS: usize = 0;
const MAP_EXPLORER: usize = 1;
const PROFILES: usize = 2;
const DEMOS: usize = 3;
const CREDITS: usize = 4;
const CHANGELOG: usize = 5;

fn open_modals(
    overlays: &UiOverlays,
    map_explorer: Option<&MapExplorerState>,
    profiles: Option<&crate::profile::ProfileManagerState>,
    demos: Option<&crate::demo_play::DemoUiState>,
    credits: Option<&credits::CreditsUiState>,
) -> [bool; 6] {
    [
        overlays.show_settings,
        map_explorer.is_some_and(|m| m.open),
        profiles.is_some_and(|p| p.open),
        demos.is_some_and(|d| d.show_browser),
        credits.is_some_and(|c| c.show_credits),
        credits.is_some_and(|c| c.show_changelog),
    ]
}

/// Coordinates centered front-end modals on `UiScreen::MainMenu`:
/// 1. Enforces mutual exclusion so Options, Explore Map, Profiles, Replays, Credits, and Changelog
///    never stack on top of each other.
/// 2. Closes any open Main Menu modal when genuinely leaving `UiScreen::MainMenu` for another
///    screen (e.g., `ServerBrowser` or `InGame`), without misfiring on same-state transitions.
fn coordinate_frontend_modals_system(
    screen: Res<State<UiScreen>>,
    mut overlays: ResMut<UiOverlays>,
    mut map_explorer: Option<ResMut<MapExplorerState>>,
    mut profiles: Option<ResMut<crate::profile::ProfileManagerState>>,
    mut demos: Option<ResMut<crate::demo_play::DemoUiState>>,
    mut credits: Option<ResMut<credits::CreditsUiState>>,
    mut prev: Local<(Option<UiScreen>, [bool; 6])>,
) {
    let current_screen = *screen.get();
    let mut close = [false; 6];
    if current_screen != UiScreen::MainMenu {
        if prev.0 == Some(UiScreen::MainMenu) {
            close = [true; 6];
        }
    } else {
        let open = open_modals(
            &overlays,
            map_explorer.as_deref(),
            profiles.as_deref(),
            demos.as_deref(),
            credits.as_deref(),
        );
        if open.iter().filter(|&&o| o).count() > 1 {
            // Keep whichever modal was newly opened this frame, else the highest-priority one.
            let keep = (0..6)
                .find(|&i| open[i] && !prev.1[i])
                .or_else(|| (0..6).find(|&i| open[i]))
                .unwrap_or(CHANGELOG);
            close = std::array::from_fn(|i| i != keep);
        }
    }

    if close[SETTINGS] {
        overlays.show_settings = false;
    }
    if close[MAP_EXPLORER]
        && let Some(m) = map_explorer.as_deref_mut()
    {
        m.close_modal();
    }
    if close[PROFILES]
        && let Some(p) = profiles.as_deref_mut()
    {
        p.open = false;
    }
    if close[DEMOS]
        && let Some(d) = demos.as_deref_mut()
    {
        d.show_browser = false;
    }
    if let Some(c) = credits.as_deref_mut() {
        if close[CREDITS] {
            c.show_credits = false;
        }
        if close[CHANGELOG] {
            c.show_changelog = false;
        }
    }

    let open_now = if current_screen == UiScreen::MainMenu {
        open_modals(
            &overlays,
            map_explorer.as_deref(),
            profiles.as_deref(),
            demos.as_deref(),
            credits.as_deref(),
        )
    } else {
        [false; 6]
    };
    *prev = (Some(current_screen), open_now);
}

/// Synchronizes [`InputState::capture_gameplay_input`] from UI focus.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sync_gameplay_input_capture_system(
    screen: Res<State<UiScreen>>,
    overlays: Res<UiOverlays>,
    profiles: Option<Res<crate::profile::ProfileManagerState>>,
    demos: Option<Res<crate::demo_play::DemoUiState>>,
    credits: Option<Res<credits::CreditsUiState>>,
    connection: Option<Res<connection::ConnectionUiState>>,
    video: Option<Res<video::VideoState>>,
    prompts: Option<Res<server_prompts::ServerPromptState>>,
    mut input_state: ResMut<InputState>,
) {
    let extra_modal_open = profiles.as_deref().is_some_and(|p| p.open)
        || demos.as_deref().is_some_and(|d| d.show_browser)
        || credits
            .as_deref()
            .is_some_and(|c| c.show_credits || c.show_changelog)
        || connection.as_deref().is_some_and(|c| c.dialog.is_some())
        || video.as_deref().is_some_and(|v| v.pending.is_some())
        // The tap-out question is a modal popup with a free cursor (`ingame_tapout.menu`).
        || prompts.as_deref().is_some_and(server_prompts::ServerPromptState::is_modal);
    let gameplay_active = *screen.get() == UiScreen::InGame
        && !overlays.captures_cursor_or_keys()
        && !extra_modal_open;
    if input_state.capture_gameplay_input != gameplay_active {
        input_state.capture_gameplay_input = gameplay_active;
    }
    if input_state.talking != overlays.show_chat_input {
        input_state.talking = overlays.show_chat_input;
    }
}

#[cfg(test)]
mod ui_scale_tests {
    use super::*;

    #[test]
    fn auto_ui_scale_targets_1080p_baseline_and_scales_1440p_and_4k() {
        assert!((auto_ui_scale(1280.0, 720.0) - 1.0).abs() < 1e-4);
        assert!((auto_ui_scale(1920.0, 1080.0) - 1.0).abs() < 1e-4);
        assert!((auto_ui_scale(2560.0, 1440.0) - 1.35).abs() < 1e-4);
        assert!((auto_ui_scale(3440.0, 1440.0) - 1.35).abs() < 1e-4);
        assert!((auto_ui_scale(3840.0, 2160.0) - 2.0).abs() < 1e-4);
    }

    #[test]
    fn effective_ui_scale_honors_auto_and_clamps_manual_override() {
        assert!((effective_ui_scale(None, 2560.0, 1440.0) - 1.35).abs() < 1e-4);
        assert!((effective_ui_scale(Some(0.0), 2560.0, 1440.0) - 1.35).abs() < 1e-4);
        assert!((effective_ui_scale(Some(1.25), 1920.0, 1080.0) - 1.25).abs() < 1e-4);
        assert!((effective_ui_scale(Some(0.2), 1920.0, 1080.0) - UI_SCALE_MIN).abs() < 1e-4);
        assert!((effective_ui_scale(Some(5.0), 1920.0, 1080.0) - UI_SCALE_MAX).abs() < 1e-4);
    }
}

#[cfg(test)]
mod egui_gate_tests {
    use bevy::ecs::system::RunSystemOnce;

    use super::*;

    #[derive(Resource, Default)]
    struct EguiPassCounter(u32);

    fn count_egui_pass_system(mut counter: ResMut<EguiPassCounter>) {
        counter.0 += 1;
    }

    fn pure_gameplay_app() -> App {
        let mut app = App::new();
        app.add_plugins(bevy::state::app::StatesPlugin)
            .init_state::<UiScreen>()
            .init_resource::<UiOverlays>()
            .init_resource::<CvarStore>()
            .init_resource::<HudViewModel>()
            .init_resource::<crate::bridge::ClientGameSession>()
            .init_resource::<crate::bridge::net_loop::LiveFrame>()
            .init_resource::<command_map::AutomapState>()
            .init_resource::<fireteam::FireteamUiState>()
            .init_resource::<fireteam::FireteamTable>()
            .init_resource::<FireteamViewModel>()
            .init_resource::<hud_layout::HudLayout>()
            .init_resource::<ingame_menu::IngameMenuState>()
            .init_resource::<debriefing::DebriefingState>()
            .init_resource::<stats::StatsState>()
            .init_resource::<quickmessage::QuickMessageMenu>()
            .init_resource::<server_prompts::ServerPromptState>()
            .init_resource::<credits::CreditsUiState>()
            .init_resource::<EguiPassCounter>()
            .add_systems(
                Update,
                count_egui_pass_system.run_if(any_egui_overlay_visible),
            );

        // Transition into active live gameplay with compass + compact fireteam active.
        app.world_mut()
            .resource_mut::<NextState<UiScreen>>()
            .set(UiScreen::InGame);
        {
            let mut frame = app
                .world_mut()
                .resource_mut::<crate::bridge::net_loop::LiveFrame>();
            frame.active = true;
            frame.synthetic = false;
        }
        {
            let mut ft_vm = app.world_mut().resource_mut::<FireteamViewModel>();
            ft_vm.fireteam_name = "Able".to_owned();
            ft_vm.members.push(FireteamMember {
                name: "Alice".to_owned(),
                class: PlayerClass::Medic,
                health: 100,
                max_health: 100,
                location: "Old City".to_owned(),
                is_leader: true,
            });
        }
        // Apply state transition (`UiScreen::InGame`).
        app.update();
        app.world_mut().resource_mut::<EguiPassCounter>().0 = 0;
        app
    }

    fn gate_visible(app: &mut App) -> bool {
        app.world_mut()
            .run_system_once(any_egui_overlay_visible)
            .expect("run any_egui_overlay_visible")
    }

    #[test]
    fn pure_gameplay_with_compass_and_fireteam_executes_zero_egui_passes() {
        let mut app = pure_gameplay_app();
        // Compass visible (`AutomapState::default().visible == true`), fireteam active, and
        // native `bevy_ui` chat input active -> still zero egui work.
        assert!(app.world().resource::<command_map::AutomapState>().visible);
        app.world_mut().resource_mut::<UiOverlays>().show_chat_input = true;
        assert!(!gate_visible(&mut app));

        for _ in 0..5 {
            app.update();
        }
        assert_eq!(app.world().resource::<EguiPassCounter>().0, 0);
    }

    #[test]
    fn egui_gate_activates_for_menus_modals_expanded_map_and_fireteam_menu() {
        let mut app = pure_gameplay_app();
        assert!(!gate_visible(&mut app));

        // Limbo menu.
        app.world_mut().resource_mut::<UiOverlays>().show_limbo = true;
        assert!(gate_visible(&mut app));
        app.update();
        assert_eq!(app.world().resource::<EguiPassCounter>().0, 1);
        app.world_mut().resource_mut::<UiOverlays>().show_limbo = false;
        assert!(!gate_visible(&mut app));

        // Expanded automap (`+mapexpand`).
        app.world_mut()
            .resource_mut::<command_map::AutomapState>()
            .expanded = true;
        assert!(gate_visible(&mut app));
        app.world_mut()
            .resource_mut::<command_map::AutomapState>()
            .expanded = false;
        assert!(!gate_visible(&mut app));

        // Fireteam interactive menu & transient status banner.
        app.world_mut()
            .resource_mut::<fireteam::FireteamUiState>()
            .show_menu = true;
        assert!(gate_visible(&mut app));
        app.world_mut()
            .resource_mut::<fireteam::FireteamUiState>()
            .show_menu = false;
        app.world_mut()
            .resource_mut::<fireteam::FireteamUiState>()
            .status = Some(("Response Sent".to_owned(), 10.0));
        assert!(gate_visible(&mut app));
        app.world_mut()
            .resource_mut::<fireteam::FireteamUiState>()
            .status = None;
        assert!(!gate_visible(&mut app));

        // Scoreboard, console, settings, HUD editor, ingame menu, debriefing, stats, quickmessage.
        app.world_mut().resource_mut::<UiOverlays>().show_scoreboard = true;
        assert!(gate_visible(&mut app));
        app.world_mut().resource_mut::<UiOverlays>().show_scoreboard = false;

        app.world_mut().resource_mut::<UiOverlays>().show_console = true;
        assert!(gate_visible(&mut app));
        app.world_mut().resource_mut::<UiOverlays>().show_console = false;

        app.world_mut()
            .resource_mut::<hud_layout::HudLayout>()
            .editing = true;
        assert!(gate_visible(&mut app));
        app.world_mut()
            .resource_mut::<hud_layout::HudLayout>()
            .editing = false;

        app.world_mut()
            .resource_mut::<ingame_menu::IngameMenuState>()
            .open = true;
        assert!(gate_visible(&mut app));
        app.world_mut()
            .resource_mut::<ingame_menu::IngameMenuState>()
            .open = false;

        app.world_mut()
            .resource_mut::<debriefing::DebriefingState>()
            .show = true;
        assert!(gate_visible(&mut app));
        app.world_mut()
            .resource_mut::<debriefing::DebriefingState>()
            .show = false;

        app.world_mut()
            .resource_mut::<stats::StatsState>()
            .show_stats = true;
        assert!(gate_visible(&mut app));
        app.world_mut()
            .resource_mut::<stats::StatsState>()
            .show_stats = false;

        app.world_mut()
            .resource_mut::<quickmessage::QuickMessageMenu>()
            .open = Some("wm_quickmessage".to_owned());
        assert!(gate_visible(&mut app));
        app.world_mut()
            .resource_mut::<quickmessage::QuickMessageMenu>()
            .open = None;

        // Territory match active enables Territory egui overlays.
        app.world_mut()
            .resource_mut::<crate::bridge::ClientGameSession>()
            .cgame
            .state
            .territory
            .apply_configstring(
                etgold_cgame::territory::CS_TERRITORY_META,
                "v=1;m=0;rc=1;lc=0;at=0;lt=0;as=0;ls=0;af=-1;w=0;wh=0:0",
                1000,
            );
        assert!(gate_visible(&mut app));
    }

    #[test]
    fn non_gameplay_screens_always_enable_egui_pass() {
        let mut app = pure_gameplay_app();
        app.world_mut()
            .resource_mut::<NextState<UiScreen>>()
            .set(UiScreen::MainMenu);
        app.update();
        assert!(gate_visible(&mut app));
    }
}
