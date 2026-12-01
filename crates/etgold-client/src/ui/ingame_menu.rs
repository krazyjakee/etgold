//! In-game Esc menu: resume, limbo, callvote hub (map / players / misc), in-game
//! server info, favourite toggle, options, referee / rcon panel, and confirmed disconnect / exit.
//!
//! Styled after ET:Legacy `etmain/ui/ingame_main.menu`, `ingame_vote*.menu`,
//! `ingame_serverinfo.menu`, `ingame_disconnect.menu` and `quit.menu`: the main menu docks at the
//! top-left with the stock ET/ET:Legacy small logo and red version stamp directly beneath, while
//! subpages open as centered sharp-bordered ET subwindows.

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use etgold_cvar::{CmdArgs, InfoString};
use etgold_net::StatusPlayer;

use crate::bridge::ClientGameSession;
use crate::cmd::{CmdContext, CommandRegistry, ForwardToServerCommand, LocalCommandEvent};
use crate::input::{ConsoleCommandEvent, InputKey, InputState, KeyBindTable, PadKey, PadKeyInput};
use crate::render::LoadMapRequest;
use crate::ui::browser::{BrowserExtras, GAMETYPES, render_server_details};
use crate::ui::settings::SettingsDraft;
use crate::ui::state::{CvarStore, ServerBrowserState, UiOverlays, UiScreen};
use crate::ui::theme::{
    egui_colors, et_button, et_ingame_frame, et_primary_button, et_subwindow, et_titlebar,
    label_quake_colored,
};
use crate::ui::vfs_assets::{
    UiVfsImages, egui_texture, ensure_levelshot_loaded, preferred_small_logo,
};
use crate::ui::vote_menu::{
    self, CS_SERVERTOGGLES, MAP_VOTES, MISC_VOTES, PLAYER_REF_ACTIONS, PLAYER_VOTES,
    REFEREE_ACTIONS, callvote_command, clean_player_name, ref_command, vote_button,
};

mod view;

use view::*;

/// Page of the in-game menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IngamePage {
    /// `ingame_main.menu`.
    #[default]
    Main,
    /// `ingame_vote.menu` hub.
    Vote,
    /// `ingame_vote_map.menu`.
    VoteMap,
    /// `ingame_vote_players.menu`.
    VotePlayers,
    /// `ingame_vote_misc.menu`.
    VoteMisc,
    /// Referee login / commands and rcon (`ingame_vote_misc_refrcon.menu`).
    Referee,
    /// `ingame_serverinfo.menu`.
    ServerInfo,
    /// Offline map switcher for Map Explorer sessions.
    SwitchMap,
    /// `ingame_disconnect.menu`.
    ConfirmDisconnect,
    /// `quit.menu`.
    ConfirmQuit,
}

/// In-game menu state.
#[derive(Resource, Debug, Default)]
pub struct IngameMenuState {
    /// Whether the menu is shown.
    pub open: bool,
    /// Current page.
    pub page: IngamePage,
    /// Selected map for `callvote map`.
    pub selected_map: Option<String>,
    /// Selected campaign for `callvote campaign`.
    pub selected_campaign: Option<String>,
    /// Map list filter text.
    pub map_filter: String,
    /// Maps found in the VFS (`maps/*.bsp`).
    pub maps: Vec<String>,
    /// Campaign short names (`scripts/*.campaign`).
    pub campaigns: Vec<String>,
    /// Whether `maps` / `campaigns` were scanned since the menu opened.
    pub lists_loaded: bool,
    /// Selected client number on the players page.
    pub selected_player: Option<i32>,
    /// Warning reason for `ref warn`.
    pub warn_reason: String,
    /// Gametype for `callvote gametype`.
    pub gametype: i32,
    /// Minutes for `callvote timelimit`.
    pub timelimit: String,
    /// Poll text for `callvote poll`.
    pub poll_text: String,
    /// Referee password for `ref <password>`.
    pub ref_password: String,
    /// Referee command entry (`ref ...`).
    pub ref_command: String,
    /// Rcon command entry (`rcon ...`).
    pub rcon_command: String,
    /// Set whenever `ingame_menu_escape_system` consumes Esc / Pad Start / Pad B on the current
    /// frame so `release_gameplay_input_system` suppresses gameplay bind polling for the rest of
    /// that frame (preventing `bind ESCAPE "togglemenu"` from immediately re-opening the menu on
    /// the same frame it closes).
    pub(crate) escape_consumed_this_frame: bool,
}

impl IngameMenuState {
    pub fn close(&mut self) {
        self.open = false;
        self.page = IngamePage::Main;
        self.lists_loaded = false;
    }
}

/// Bevy plugin for the in-game menu.
pub struct IngameMenuPlugin;

impl Plugin for IngameMenuPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<IngameMenuState>()
            .add_systems(Startup, register_ingame_menu_commands_system)
            .add_systems(
                Update,
                (
                    ingame_menu_escape_system
                        .before(crate::ui::hud::handle_hud_interactive_input_system)
                        .before(crate::ui::settings::capture_keybind_remap_system)
                        .before(crate::input::InputSets::Gate),
                    ingame_menu_commands_system.after(crate::cmd::CmdSystems::Execute),
                ),
            )
            .add_systems(bevy_egui::EguiPrimaryContextPass, render_ingame_menu_system);
    }
}

fn cmd_dispatch_ui(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    ctx.dispatched.push(args.clone());
}

/// Registers `togglemenu` (Esc menu) and `callvotemenu` (vote hub).
pub fn register_ingame_menu_commands_system(registry: Option<ResMut<CommandRegistry>>) {
    let Some(mut registry) = registry else {
        return;
    };
    for (name, help) in [
        ("togglemenu", "Opens or closes the in-game menu."),
        ("callvotemenu", "Opens the in-game callvote menu."),
    ] {
        if !registry.contains(name) {
            registry.add(name, help, cmd_dispatch_ui);
        }
    }
}

fn ingame_menu_commands_system(
    mut reader: MessageReader<LocalCommandEvent>,
    screen: Res<State<UiScreen>>,
    mut menu: ResMut<IngameMenuState>,
) {
    for ev in reader.read() {
        if *screen.get() != UiScreen::InGame {
            continue;
        }
        match ev.name().as_str() {
            "togglemenu" => {
                if menu.open {
                    menu.close();
                } else {
                    menu.open = true;
                    menu.page = IngamePage::Main;
                }
            }
            "callvotemenu" => {
                menu.open = true;
                menu.page = IngamePage::Vote;
            }
            _ => {}
        }
    }
}

/// Returns the parent page navigated to when pressing Esc or clicking `BACK` on a subpage.
#[must_use]
const fn parent_page(page: IngamePage) -> IngamePage {
    match page {
        IngamePage::VoteMap | IngamePage::VotePlayers | IngamePage::VoteMisc => IngamePage::Vote,
        _ => IngamePage::Main,
    }
}

/// Whether `poll_input_system` fires `PAD0_START`'s bind this frame (gameplay owns the input and
/// Start is bound, `togglemenu` by every controller preset), so the Esc handling leaves it alone
/// instead of toggling the menu a second time.
fn start_fires_its_bind(binds: Option<&KeyBindTable>, input: Option<&InputState>) -> bool {
    input.is_some_and(|i| i.capture_gameplay_input)
        && binds.is_some_and(|b| b.get(InputKey::Pad(PadKey::Start)).is_some())
}

/// `Update` (before the HUD's Esc handling): Esc (or controller Start/B in menus) closes the
/// topmost overlay, steps back a menu page, or toggles the in-game menu.
#[allow(clippy::too_many_arguments)]
pub fn ingame_menu_escape_system(
    keys: Res<ButtonInput<KeyCode>>,
    pad_keys: Option<Res<PadKeyInput>>,
    start_bind: (Option<Res<KeyBindTable>>, Option<Res<InputState>>),
    screen: Res<State<UiScreen>>,
    mut overlays: ResMut<UiOverlays>,
    mut menu: ResMut<IngameMenuState>,
    draft: Option<Res<SettingsDraft>>,
    quick_message: Option<Res<crate::ui::quickmessage::QuickMessageMenu>>,
    mut hud_layout: Option<ResMut<crate::ui::hud_layout::HudLayout>>,
    mut fireteam: Option<ResMut<crate::ui::fireteam::FireteamUiState>>,
    mut debriefing: Option<ResMut<crate::ui::debriefing::DebriefingState>>,
    mut demos: Option<ResMut<crate::demo_play::DemoUiState>>,
    mut profiles: Option<ResMut<crate::profile::ProfileManagerState>>,
    mut credits: Option<ResMut<crate::ui::credits::CreditsUiState>>,
) {
    menu.escape_consumed_this_frame = false;
    if *screen.get() != UiScreen::InGame {
        if menu.open {
            menu.close();
        }
        return;
    }
    let any_overlay_open = menu.open
        || overlays.show_settings
        || overlays.show_limbo
        || overlays.show_dev_tools
        || hud_layout.as_deref().is_some_and(|l| l.editing)
        || fireteam.as_deref().is_some_and(|f| f.show_menu)
        || debriefing.as_deref().is_some_and(|d| d.show)
        || demos.as_deref().is_some_and(|d| d.show_browser)
        || profiles.as_deref().is_some_and(|p| p.open)
        || credits
            .as_deref()
            .is_some_and(|c| c.show_credits || c.show_changelog);
    // Shift+Esc toggles the console instead (`CL_KeyDownEvent`), never the Esc menu.
    let esc_pressed = keys.just_pressed(KeyCode::Escape)
        && !keys.any_pressed([KeyCode::ShiftLeft, KeyCode::ShiftRight]);
    let pad_start = pad_keys
        .as_deref()
        .is_some_and(|p| p.0.just_pressed(PadKey::Start))
        && (any_overlay_open
            || !start_fires_its_bind(start_bind.0.as_deref(), start_bind.1.as_deref()));
    let pad_back = pad_keys
        .as_deref()
        .is_some_and(|p| p.0.just_pressed(PadKey::B))
        && any_overlay_open;
    if !esc_pressed && !pad_start && !pad_back {
        return;
    }
    // Owned by the keybind remapper, chat prompt, quick-message menu and console.
    if draft.is_some_and(|d| d.is_listening_for_remap())
        || overlays.show_chat_input
        || quick_message.is_some_and(|qm| qm.open.is_some())
        || overlays.show_console
    {
        return;
    }
    menu.escape_consumed_this_frame = true;
    if overlays.show_settings {
        overlays.show_settings = false;
        return;
    }
    if let Some(layout) = hud_layout.as_deref_mut()
        && layout.editing
    {
        layout.editing = false;
        return;
    }
    if let Some(ft) = fireteam.as_deref_mut()
        && ft.show_menu
    {
        ft.show_menu = false;
        return;
    }
    if let Some(db) = debriefing.as_deref_mut()
        && db.show
    {
        db.show = false;
        return;
    }
    if let Some(d) = demos.as_deref_mut()
        && d.show_browser
    {
        d.show_browser = false;
        return;
    }
    if let Some(p) = profiles.as_deref_mut()
        && p.open
    {
        p.open = false;
        return;
    }
    if let Some(c) = credits.as_deref_mut()
        && (c.show_credits || c.show_changelog)
    {
        c.show_credits = false;
        c.show_changelog = false;
        return;
    }
    if overlays.show_dev_tools {
        overlays.show_dev_tools = false;
        return;
    }
    if overlays.show_limbo {
        overlays.show_limbo = false;
        return;
    }
    if !menu.open {
        menu.open = true;
        menu.page = IngamePage::Main;
    } else if menu.page == IngamePage::Main {
        menu.close();
    } else {
        menu.page = parent_page(menu.page);
    }
}

/// `Update` (after `sync_gameplay_input_capture_system`): frees the cursor and keys while the
/// menu is open or on the frame Esc/Start closed an overlay/menu so gameplay binds do not fire.
pub fn release_gameplay_input_system(menu: Res<IngameMenuState>, mut input: ResMut<InputState>) {
    if (menu.open || menu.escape_consumed_this_frame) && input.capture_gameplay_input {
        input.capture_gameplay_input = false;
    }
}

#[cfg(test)]
mod tests;
