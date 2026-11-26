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
pub mod hazards;
pub mod hud;
pub mod hud_editor;
pub mod hud_extras;
pub mod hud_layout;
pub mod hud_timers;
pub mod ingame_menu;
pub mod irc;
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

use bevy::prelude::*;
use bevy_egui::{EguiContexts, EguiPlugin, EguiPrimaryContextPass};

use crate::cmd::{CmdSystems, LocalCommandEvent};
use crate::input::{InputSettings, InputState};

pub use browser::MapExplorerState;
pub use console::ConsoleState;
pub use settings::{EtConfigImportReport, SettingsDraft, import_etconfig_cfg};
pub use state::{
    ActiveVote, ChatChannel, ChatEntry, ChatSubmitEvent, CrosshairConfig, CvarStore, DevToolsState,
    DownloadOverlayState, EtDataPathConfirmedEvent, FireteamMember, FireteamViewModel,
    GraphicsPreset, GraphicsPresetChangedEvent, HudViewModel, InspectedEntity, KillFeedEntry,
    LimboActionEvent, LimboViewModel, MapMarker, MapMarkerKind, ModCompatibility, NetGraphHistory,
    NetGraphSample, PlayerClass, RoundAward, ScoreboardPlayer, ScoreboardViewModel,
    ServerBrowserActionEvent, ServerBrowserState, ServerEntry, ServerSortColumn, SpawnPointPin,
    Team, UiOverlays, UiScreen, VoteActionEvent,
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
        app.add_plugins(connection::ConnectionUiPlugin);
        app.add_plugins(menu_backdrop::MenuBackdropPlugin);
        app.add_plugins((credits::CreditsUiPlugin, irc::IrcUiPlugin));
        app.add_plugins(quickmessage::QuickMessagePlugin);
        app.add_plugins((
            spectator::SpectatorHudPlugin,
            server_prompts::ServerPromptsPlugin,
        ));
        app.add_plugins((
            shoutcaster::ShoutcasterPlugin,
            crate::render::multiview::MultiviewPlugin,
        ));
        app.add_plugins(hazards::EnvAwarenessPlugin);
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
            .init_resource::<ScoreboardViewModel>()
            .init_resource::<FireteamViewModel>()
            .init_resource::<ServerBrowserState>()
            .init_resource::<DownloadOverlayState>()
            .init_resource::<NetGraphHistory>()
            .init_resource::<DevToolsState>()
            .init_resource::<ConsoleState>()
            .init_resource::<SettingsDraft>()
            .init_resource::<WizardState>()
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
                    sync_gameplay_input_capture_system,
                    ingame_menu::release_gameplay_input_system
                        .after(sync_gameplay_input_capture_system)
                        .after(ingame_menu::ingame_menu_escape_system),
                    hud::update_hud_visibility_system,
                    hud::handle_hud_interactive_input_system,
                    settings::capture_keybind_remap_system,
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
                    brand::render_branded_fallback_backdrop_system,
                    wizard::render_first_launch_wizard_system,
                    browser::render_main_menu_and_browser_system,
                    hud::render_map_explorer_overlay_system,
                    limbo::render_limbo_menu_system,
                    scoreboard::render_scoreboard_and_fireteam_system,
                    settings::render_settings_window_system,
                    console::render_console_and_devtools_system,
                )
                    .chain(),
            );
        // HUD crosshair, popups, chat, timers and hit / damage feedback (#90-#93, #75).
        app.add_plugins((
            chat::ChatPlugin,
            crosshair::CrosshairPlugin,
            damage::DamagePlugin,
            hud_timers::HudTimersPlugin,
            popups::PopupsPlugin,
        ));
        // Compass / command map, fireteams, stats & debriefing (#94, #96, #97).
        app.add_plugins((
            command_map::CommandMapPlugin,
            compass::CompassPlugin,
            fireteam::FireteamPlugin,
            stats::StatsPlugin,
            debriefing::DebriefingPlugin,
            limbo_preview::LimboPreviewPlugin,
        ))
        .add_systems(
            Update,
            debriefing::release_cursor_for_panels_system.after(sync_gameplay_input_capture_system),
        );
        // HUD layout registry / profiles / editor, custom fonts and context overlays (#103, #95).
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
    irc: bool,
}

/// Coordinates centered front-end modals on `UiScreen::MainMenu`:
/// 1. Enforces mutual exclusion so Options, Explore Map, Profiles, Replays, Credits, Changelog,
///    and IRC Chat never stack on top of each other.
/// 2. Closes any open Main Menu modal when genuinely leaving `UiScreen::MainMenu` for another
///    screen (e.g., `ServerBrowser` or `InGame`), without misfiring on same-state transitions.
#[allow(clippy::too_many_arguments)]
fn coordinate_frontend_modals_system(
    screen: Res<State<UiScreen>>,
    mut overlays: ResMut<UiOverlays>,
    mut map_explorer: Option<ResMut<MapExplorerState>>,
    mut profiles: Option<ResMut<crate::profile::ProfileManagerState>>,
    mut demos: Option<ResMut<crate::demo_play::DemoUiState>>,
    mut credits: Option<ResMut<credits::CreditsUiState>>,
    mut irc: Option<ResMut<crate::irc::IrcClient>>,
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
            if let Some(i) = irc.as_deref_mut() {
                i.show_pane = false;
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
        irc: irc.as_deref().is_some_and(|i| i.show_pane),
    };

    let open_count = usize::from(cur.settings)
        + usize::from(cur.map_explorer)
        + usize::from(cur.profiles)
        + usize::from(cur.demos)
        + usize::from(cur.credits)
        + usize::from(cur.changelog)
        + usize::from(cur.irc);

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
        } else if cur.irc && !prev.irc {
            6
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
        } else if cur.changelog {
            5
        } else {
            6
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
        if keep != 6
            && let Some(i) = irc.as_deref_mut()
        {
            i.show_pane = false;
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
        irc: irc.as_deref().is_some_and(|i| i.show_pane),
    };
}

/// Synchronizes [`InputState::capture_gameplay_input`] and [`InputSettings`] from UI focus and cvars.
#[allow(clippy::too_many_arguments)]
fn sync_gameplay_input_capture_system(
    screen: Res<State<UiScreen>>,
    overlays: Res<UiOverlays>,
    cvars: Res<CvarStore>,
    profiles: Option<Res<crate::profile::ProfileManagerState>>,
    demos: Option<Res<crate::demo_play::DemoUiState>>,
    credits: Option<Res<credits::CreditsUiState>>,
    irc: Option<Res<crate::irc::IrcClient>>,
    connection: Option<Res<connection::ConnectionUiState>>,
    video: Option<Res<video::VideoState>>,
    prompts: Option<Res<server_prompts::ServerPromptState>>,
    mut input_state: ResMut<InputState>,
    mut input_settings: ResMut<InputSettings>,
) {
    let extra_modal_open = profiles
        .as_deref()
        .is_some_and(|p| p.open || p.initial_create.is_some())
        || demos.as_deref().is_some_and(|d| d.show_browser)
        || credits
            .as_deref()
            .is_some_and(|c| c.show_credits || c.show_changelog)
        || irc.as_deref().is_some_and(|i| i.show_pane)
        || connection.as_deref().is_some_and(|c| c.dialog.is_some())
        || video.as_deref().is_some_and(|v| v.pending.is_some())
        // The tap-out question is a modal popup with a free cursor (`ingame_tapout.menu`).
        || prompts.as_deref().is_some_and(server_prompts::ServerPromptState::is_modal);
    let gameplay_active = *screen.get() == UiScreen::InGame
        && !overlays.captures_cursor_or_keys()
        && !extra_modal_open;
    input_state.capture_gameplay_input = gameplay_active;
    input_state.talking = overlays.show_chat_input;

    if cvars.is_changed() {
        input_settings.sync_from_cvars(&cvars.0);
    }
}
