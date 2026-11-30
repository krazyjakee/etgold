//! ETGold Client UI Subsystems: Native `bevy_ui` HUD, Limbo & Command Map, Scoreboard &
//! Fireteams, Server Browser & Download Modal, Drop-Down Console & Dev Tools, Settings UI &
//! `etconfig.cfg` Importer, and First-Launch Data Wizard (Issues #18, #31, #32, #33, #34).

pub mod asset_downloader;
pub mod brand;
pub mod browser;
pub mod chat;
pub mod command_map;
pub mod compass;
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
pub mod theme;
pub mod update;
pub mod vfs_assets;
pub mod video;
pub mod virtual_screen;
pub mod vote_menu;
pub mod wizard;

use bevy::camera::CameraUpdateSystems;
use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use bevy_egui::{EguiContexts, EguiPlugin, EguiPostUpdateSet, EguiPrimaryContextPass};

use crate::cmd::{CmdSystems, LocalCommandEvent};
use crate::input::InputState;

pub use browser::MapExplorerState;
pub use console::ConsoleState;
pub use join_flow::{DeployStatus, JoinFlowState, JoinStep};
pub use settings::{EtConfigImportReport, SettingsDraft, import_etconfig_cfg};
pub use state::{
    ActiveVote, ChatChannel, ChatEntry, ChatSubmitEvent, CrosshairConfig, CvarStore, DevToolsState,
    DownloadOverlayState, EtDataPathConfirmedEvent, GraphicsPreset, GraphicsPresetChangedEvent,
    HudViewModel, InspectedEntity, LimboActionEvent, LimboViewModel, MapMarker, MapMarkerKind,
    ModCompatibility, NetGraphHistory, NetGraphSample, PlayerClass, RoundAward, ScoreboardPlayer,
    ScoreboardViewModel, ServerBrowserActionEvent, ServerBrowserState, ServerEntry,
    ServerSortColumn, SpawnPointPin, Team, UiOverlays, UiScreen, VoteActionEvent,
};
pub use wizard::{
    EtDataValidation, REQUIRED_ET_PAKS, WizardState, candidate_et_data_dirs, detect_et_data_dirs,
    validate_et_data_dir,
};

/// Bevy plugin wiring every ETGold UI screen, HUD, overlay, console, settings, and wizard system.
pub struct EtUiPlugin;

impl Plugin for EtUiPlugin {
    fn build(&self, app: &mut App) {
        if !app.is_plugin_added::<EguiPlugin>() {
            app.add_plugins(EguiPlugin::default());
        }
        // Run egui passes after transform propagation and camera updates so world-projected
        // overlays (fireteam sprites, spectator nameplates, shoutcaster trails) use the current
        // frame's camera `GlobalTransform` and projection matrix.
        app.configure_sets(
            PostUpdate,
            EguiPostUpdateSet::EndPass
                .after(TransformSystems::Propagate)
                .after(CameraUpdateSystems),
        );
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
        ));

        app.init_state::<UiScreen>()
            .init_resource::<UiOverlays>()
            .init_resource::<CvarStore>()
            .init_resource::<HudViewModel>()
            .init_resource::<LimboViewModel>()
            .init_resource::<JoinFlowState>()
            .init_resource::<ScoreboardViewModel>()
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
                    brand::render_branded_fallback_backdrop_system,
                    wizard::render_first_launch_wizard_system,
                    browser::render_main_menu_and_browser_system,
                    hud::render_map_explorer_overlay_system,
                    join_flow::render_join_flow_system,
                    limbo::render_limbo_menu_system,
                    scoreboard::render_scoreboard_and_fireteam_system,
                    settings::render_settings_window_system,
                    console::render_console_and_devtools_system,
                )
                    .chain(),
            );
        if let Some(mut cvars) = app.world_mut().get_resource_mut::<CvarStore>() {
            chat::register_chat_cvars(&mut cvars);
        }
        // HUD crosshair, popups, timers and hit / damage feedback.
        app.add_plugins((
            crosshair::CrosshairPlugin,
            damage::DamagePlugin,
            hud_timers::HudTimersPlugin,
            popups::PopupsPlugin,
        ));
        // Compass / command map, fireteams, stats, debriefing, and 3D previews.
        app.add_plugins((
            command_map::CommandMapPlugin,
            fireteam::FireteamPlugin,
            stats::StatsPlugin,
            debriefing::DebriefingPlugin,
        ))
        .init_resource::<hud_head::HudHeadPreview>()
        .init_resource::<limbo_preview::LimboPreview>()
        .add_systems(EguiPrimaryContextPass, compass::render_compass_system)
        .add_systems(
            Update,
            (
                (
                    hud_head::sync_hud_head_system,
                    hud_head::sync_hud_head_portrait_node_system,
                )
                    .chain(),
                limbo_preview::sync_limbo_preview_system,
                debriefing::release_cursor_for_panels_system
                    .after(sync_gameplay_input_capture_system),
            ),
        );
        // HUD layout registry / profiles / editor, custom fonts and context overlays.
        app.add_plugins((
            hud_layout::HudLayoutPlugin,
            fonts::CustomFontPlugin,
            overlays::ContextOverlaysPlugin,
        ))
        .init_resource::<hud_editor::HudEditorState>()
        .add_systems(EguiPrimaryContextPass, hud_editor::render_hud_editor_system)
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
/// resolution so menus remain legible on 1440p and 4K displays (#319).
fn sync_egui_ui_scale_system(
    mut contexts: EguiContexts,
    windows: Query<&Window, With<PrimaryWindow>>,
    cvars: Option<Res<CvarStore>>,
) {
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let (w, h) = windows
        .single()
        .map_or((1920.0, 1080.0), |win| (win.width(), win.height()));
    let cvar = cvars.as_deref().and_then(|c| c.0.get_f32("ui_scale"));
    let target = effective_ui_scale(cvar, w, h);
    if (ctx.zoom_factor() - target).abs() > 1e-4 {
        ctx.set_zoom_factor(target);
    }
}

/// Translates UI-owned [`LocalCommandEvent`]s into overlay state transitions and view actions.
fn dispatch_ui_console_commands_system(
    mut cmd_reader: MessageReader<LocalCommandEvent>,
    screen: Res<State<UiScreen>>,
    mut next_screen: ResMut<NextState<UiScreen>>,
    mut overlays: ResMut<UiOverlays>,
    mut console: ResMut<ConsoleState>,
    mut hud: ResMut<HudViewModel>,
    mut app_exit: MessageWriter<AppExit>,
) {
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
                if in_game {
                    overlays.show_limbo = !overlays.show_limbo;
                    if overlays.show_limbo {
                        overlays.show_join_flow = false;
                    }
                }
            }
            "+scores" => {
                if in_game {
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

/// Snapshot of which centered front-end modals were open on the previous frame.
#[derive(Default, Clone, Copy)]
struct FrontendModalSnapshot {
    prev_screen: Option<UiScreen>,
    settings: bool,
    map_explorer: bool,
    profiles: bool,
    demos: bool,
    credits: bool,
    changelog: bool,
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
    mut prev: Local<FrontendModalSnapshot>,
) {
    let current_screen = *screen.get();
    if current_screen != UiScreen::MainMenu {
        if prev.prev_screen == Some(UiScreen::MainMenu) {
            overlays.show_settings = false;
            if let Some(m) = map_explorer.as_deref_mut() {
                m.close_modal();
            }
            if let Some(p) = profiles.as_deref_mut() {
                p.open = false;
            }
            if let Some(d) = demos.as_deref_mut() {
                d.show_browser = false;
            }
            if let Some(c) = credits.as_deref_mut() {
                c.show_credits = false;
                c.show_changelog = false;
            }
        }
        *prev = FrontendModalSnapshot {
            prev_screen: Some(current_screen),
            ..FrontendModalSnapshot::default()
        };
        return;
    }

    let cur = FrontendModalSnapshot {
        prev_screen: Some(current_screen),
        settings: overlays.show_settings,
        map_explorer: map_explorer.as_deref().is_some_and(|m| m.open),
        profiles: profiles.as_deref().is_some_and(|p| p.open),
        demos: demos.as_deref().is_some_and(|d| d.show_browser),
        credits: credits.as_deref().is_some_and(|c| c.show_credits),
        changelog: credits.as_deref().is_some_and(|c| c.show_changelog),
    };

    let open_count = usize::from(cur.settings)
        + usize::from(cur.map_explorer)
        + usize::from(cur.profiles)
        + usize::from(cur.demos)
        + usize::from(cur.credits)
        + usize::from(cur.changelog);

    if open_count > 1 {
        // Keep whichever modal was newly opened this frame (preferring the newest trigger).
        let keep = if cur.settings && !prev.settings {
            0
        } else if cur.map_explorer && !prev.map_explorer {
            1
        } else if cur.profiles && !prev.profiles {
            2
        } else if cur.demos && !prev.demos {
            3
        } else if cur.credits && !prev.credits {
            4
        } else if cur.changelog && !prev.changelog {
            5
        } else if cur.settings {
            0
        } else if cur.map_explorer {
            1
        } else if cur.profiles {
            2
        } else if cur.demos {
            3
        } else if cur.credits {
            4
        } else {
            5
        };

        if keep != 0 {
            overlays.show_settings = false;
        }
        if keep != 1
            && let Some(m) = map_explorer.as_deref_mut()
        {
            m.close_modal();
        }
        if keep != 2
            && let Some(p) = profiles.as_deref_mut()
        {
            p.open = false;
        }
        if keep != 3
            && let Some(d) = demos.as_deref_mut()
        {
            d.show_browser = false;
        }
        if let Some(c) = credits.as_deref_mut() {
            if keep != 4 {
                c.show_credits = false;
            }
            if keep != 5 {
                c.show_changelog = false;
            }
        }
    }

    *prev = FrontendModalSnapshot {
        prev_screen: Some(current_screen),
        settings: overlays.show_settings,
        map_explorer: map_explorer.as_deref().is_some_and(|m| m.open),
        profiles: profiles.as_deref().is_some_and(|p| p.open),
        demos: demos.as_deref().is_some_and(|d| d.show_browser),
        credits: credits.as_deref().is_some_and(|c| c.show_credits),
        changelog: credits.as_deref().is_some_and(|c| c.show_changelog),
    };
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
    let extra_modal_open = profiles
        .as_deref()
        .is_some_and(|p| p.open || p.initial_create.is_some())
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
