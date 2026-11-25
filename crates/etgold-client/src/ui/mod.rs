//! ETGold Client UI Subsystems: Native `bevy_ui` HUD, Limbo & Command Map, Scoreboard &
//! Fireteams, Server Browser & Download Modal, Drop-Down Console & Dev Tools, Settings UI &
//! `etconfig.cfg` Importer, and First-Launch Data Wizard (Issues #18, #31, #32, #33, #34).

pub mod browser;
pub mod console;
pub mod hud;
pub mod limbo;
pub mod scoreboard;
pub mod settings;
pub mod state;
pub mod theme;
pub mod wizard;

use bevy::prelude::*;
use bevy_egui::{EguiContexts, EguiPlugin, EguiPrimaryContextPass};

use crate::input::{ConsoleCommandEvent, InputSettings, InputState};

pub use console::ConsoleState;
pub use settings::{EtConfigImportReport, SettingsDraft, import_etconfig_cfg};
pub use state::{
    ActiveVote, ChatChannel, ChatEntry, ChatSubmitEvent, CrosshairConfig, CvarStore,
    DevToolsState, DownloadOverlayState, EtDataPathConfirmedEvent, FireteamMember,
    FireteamViewModel, GraphicsPreset, GraphicsPresetChangedEvent, HudViewModel, InspectedEntity,
    KillFeedEntry, LimboActionEvent, LimboViewModel, MapMarker, MapMarkerKind, ModCompatibility,
    NetGraphHistory, NetGraphSample, PlayerClass, RoundAward, ScoreboardPlayer,
    ScoreboardViewModel, ServerBrowserActionEvent, ServerBrowserState, ServerEntry,
    ServerSortColumn, SpawnPointPin, Team, UiOverlays, UiScreen, VoteActionEvent, VsayEvent,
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
            .add_message::<LimboActionEvent>()
            .add_message::<ServerBrowserActionEvent>()
            .add_message::<VsayEvent>()
            .add_message::<VoteActionEvent>()
            .add_message::<ChatSubmitEvent>()
            .add_message::<GraphicsPresetChangedEvent>()
            .add_message::<EtDataPathConfirmedEvent>()
            .add_systems(
                Startup,
                (hud::spawn_hud_system, wizard::init_wizard_scan_system),
            )
            .add_systems(
                Update,
                (
                    dispatch_ui_console_commands_system,
                    sync_gameplay_input_capture_system,
                    hud::update_hud_visibility_system,
                    hud::update_hud_metrics_system,
                    hud::update_hud_crosshair_system,
                    hud::update_hud_feeds_system,
                    hud::handle_hud_interactive_input_system,
                    settings::capture_keybind_remap_system,
                ),
            )
            .add_systems(
                EguiPrimaryContextPass,
                (
                    apply_et_theme_once_system,
                    wizard::render_first_launch_wizard_system,
                    browser::render_main_menu_and_browser_system,
                    limbo::render_limbo_menu_system,
                    scoreboard::render_scoreboard_and_fireteam_system,
                    settings::render_settings_window_system,
                    console::render_console_and_devtools_system,
                )
                    .chain(),
            );
    }
}

fn apply_et_theme_once_system(mut contexts: EguiContexts, mut initialized: Local<bool>) {
    if *initialized {
        return;
    }
    if let Ok(ctx) = contexts.ctx_mut() {
        theme::apply_et_egui_theme(ctx);
        *initialized = true;
    }
}

/// Translates [`ConsoleCommandEvent`] messages into UI overlay state transitions and view actions.
#[allow(clippy::too_many_arguments)]
fn dispatch_ui_console_commands_system(
    mut cmd_reader: MessageReader<ConsoleCommandEvent>,
    screen: Res<State<UiScreen>>,
    mut next_screen: ResMut<NextState<UiScreen>>,
    mut overlays: ResMut<UiOverlays>,
    mut console: ResMut<ConsoleState>,
    mut hud: ResMut<HudViewModel>,
    mut vote_writer: MessageWriter<VoteActionEvent>,
    mut browser_writer: MessageWriter<ServerBrowserActionEvent>,
    mut app_exit: MessageWriter<AppExit>,
) {
    for ConsoleCommandEvent(raw) in cmd_reader.read() {
        let trimmed = raw.trim();
        let lower = trimmed.to_ascii_lowercase();

        match lower.as_str() {
            "toggleconsole" => {
                overlays.show_console = !overlays.show_console;
                if overlays.show_console {
                    console.focus_input_next_frame = true;
                }
            }
            "openlimbomenu" => {
                if *screen.get() == UiScreen::InGame {
                    overlays.show_limbo = !overlays.show_limbo;
                }
            }
            "+scores" => {
                if *screen.get() == UiScreen::InGame {
                    overlays.show_scoreboard = true;
                }
            }
            "-scores" => {
                overlays.show_scoreboard = false;
            }
            "mp_quickmessage" => {
                if *screen.get() == UiScreen::InGame {
                    overlays.show_vsay = !overlays.show_vsay;
                    hud.vsay_category = None;
                }
            }
            "messagemode" => {
                if *screen.get() == UiScreen::InGame {
                    overlays.chat_channel = ChatChannel::Global;
                    overlays.show_chat_input = true;
                    hud.chat_draft.clear();
                }
            }
            "messagemode2" => {
                if *screen.get() == UiScreen::InGame {
                    overlays.chat_channel = ChatChannel::Team;
                    overlays.show_chat_input = true;
                    hud.chat_draft.clear();
                }
            }
            "messagemode3" => {
                if *screen.get() == UiScreen::InGame {
                    overlays.chat_channel = ChatChannel::Fireteam;
                    overlays.show_chat_input = true;
                    hud.chat_draft.clear();
                }
            }
            "vote yes" => {
                if let Some(vote) = &mut hud.active_vote
                    && vote.local_voted.is_none()
                {
                    vote.local_voted = Some(true);
                    vote.yes_votes += 1;
                }
                vote_writer.write(VoteActionEvent::Yes);
            }
            "vote no" => {
                if let Some(vote) = &mut hud.active_vote
                    && vote.local_voted.is_none()
                {
                    vote.local_voted = Some(false);
                    vote.no_votes += 1;
                }
                vote_writer.write(VoteActionEvent::No);
            }
            "toggle_netgraph" => {
                overlays.show_netgraph = !overlays.show_netgraph;
            }
            "toggle_devtools" => {
                overlays.show_dev_tools = !overlays.show_dev_tools;
            }
            "open_settings" => {
                overlays.show_settings = !overlays.show_settings;
            }
            "disconnect" => {
                overlays.show_limbo = false;
                overlays.show_scoreboard = false;
                overlays.show_vsay = false;
                overlays.show_chat_input = false;
                next_screen.set(UiScreen::MainMenu);
            }
            "quit" => {
                app_exit.write(AppExit::Success);
            }
            _ => {
                if let Some(addr) = trimmed
                    .strip_prefix("connect ")
                    .or_else(|| trimmed.strip_prefix("CONNECT "))
                {
                    let target = addr.trim();
                    if !target.is_empty() {
                        browser_writer.write(ServerBrowserActionEvent::ConnectTo(
                            target.to_owned(),
                        ));
                    }
                }
            }
        }
    }
}

/// Synchronizes [`InputState::capture_gameplay_input`] and [`InputSettings`] from UI focus and cvars.
fn sync_gameplay_input_capture_system(
    screen: Res<State<UiScreen>>,
    overlays: Res<UiOverlays>,
    cvars: Res<CvarStore>,
    mut input_state: ResMut<InputState>,
    mut input_settings: ResMut<InputSettings>,
) {
    let gameplay_active =
        *screen.get() == UiScreen::InGame && !overlays.captures_cursor_or_keys();
    input_state.capture_gameplay_input = gameplay_active;
    input_state.talking = overlays.show_chat_input;

    if cvars.is_changed() {
        input_settings.sync_from_cvars(&cvars.0);
    }
}
