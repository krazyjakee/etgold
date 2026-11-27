//! In-game Esc menu (#88, #115): resume, limbo, callvote hub (map / players / misc), in-game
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
use crate::render::{LoadMapRequest, RenderSettings, VisualPreset};
use crate::ui::browser::{BrowserExtras, GAMETYPES, render_server_details};
use crate::ui::settings::SettingsDraft;
use crate::ui::state::{
    CvarStore, GraphicsPreset, GraphicsPresetChangedEvent, ServerBrowserState, UiOverlays, UiScreen,
};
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

/// Docked main menu outer width in logical pixels (`ui/ingame_main.menu` parity).
const MAIN_MENU_INNER_WIDTH: f32 = 218.0;
/// Top-left anchor offset for the docked main Esc menu.
const MAIN_MENU_OFFSET: egui::Vec2 = egui::Vec2::new(24.0, 24.0);
/// Standard stacked button size for the docked main Esc menu.
const MAIN_BUTTON_SIZE: egui::Vec2 = egui::Vec2::new(MAIN_MENU_INNER_WIDTH, 24.0);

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
    /// Offline map switcher for Map Explorer sessions (#120).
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
    /// the same frame it closes, #317).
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

/// Label for the server favourite toggle button in the docked main Esc menu.
#[must_use]
const fn favorite_button_label(is_favorite: bool) -> &'static str {
    if is_favorite {
        "REMOVE FAVORITE"
    } else {
        "FAVORITE"
    }
}

/// Scales `natural` to fit inside `max_size` while preserving aspect ratio.
#[must_use]
fn fit_image_size(natural: egui::Vec2, max_size: egui::Vec2) -> egui::Vec2 {
    if natural.x <= 0.0 || natural.y <= 0.0 {
        return max_size;
    }
    let scale = (max_size.x / natural.x).min(max_size.y / natural.y);
    egui::vec2((natural.x * scale).max(1.0), (natural.y * scale).max(1.0))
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
    mut irc: Option<ResMut<crate::irc::IrcClient>>,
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
            .is_some_and(|c| c.show_credits || c.show_changelog)
        || irc.as_deref().is_some_and(|i| i.show_pane);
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
    if let Some(i) = irc.as_deref_mut()
        && i.show_pane
    {
        i.show_pane = false;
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

struct LiveServer {
    serverinfo: InfoString,
    disabled_votes: u32,
    toggles: u32,
    address: Option<std::net::SocketAddr>,
    /// `(client_num, name, team label)`, sorted by clean name.
    players: Vec<(i32, String, &'static str)>,
    status_players: Vec<StatusPlayer>,
}

#[must_use]
const fn team_label(team: etgold_cgame::Team) -> &'static str {
    match team {
        etgold_cgame::Team::Axis => "Axis",
        etgold_cgame::Team::Allies => "Allies",
        etgold_cgame::Team::Spectator => "Spec",
        _ => "",
    }
}

fn live_server(session: &ClientGameSession) -> LiveServer {
    let gamestate = session.net.as_ref().and_then(|n| n.gamestate());
    let serverinfo = gamestate.map(|g| g.server_info()).unwrap_or_default();
    let toggles = gamestate
        .and_then(|g| g.configstrings.get(&CS_SERVERTOGGLES))
        .map_or(0, |cs| vote_menu::server_toggles(cs));
    let state = &session.cgame.state;
    let mut players: Vec<(i32, String, &'static str)> = state
        .players
        .values()
        .map(|p| (p.client_num, p.name.clone(), team_label(p.team)))
        .collect();
    players.sort_by_key(|(_, name, _)| clean_player_name(name).to_ascii_lowercase());
    let status_players = state
        .players
        .values()
        .map(|p| StatusPlayer {
            score: p.score,
            ping: p.ping,
            name: p.name.clone(),
        })
        .collect();
    LiveServer {
        disabled_votes: vote_menu::vote_flags(&serverinfo),
        serverinfo,
        toggles,
        address: session
            .net
            .as_ref()
            .and_then(etgold_net::NetClient::server_addr),
        players,
        status_players,
    }
}

fn load_map_lists(menu: &mut IngameMenuState, session: &ClientGameSession) {
    menu.lists_loaded = true;
    let Some(vfs) = session.vfs.as_deref() else {
        return;
    };
    menu.maps = vfs
        .list_files("maps", Some("bsp"))
        .map(|paths| vote_menu::map_names_from_paths(&paths))
        .unwrap_or_default();
    let mut campaigns = Vec::new();
    for path in vfs
        .list_files("scripts", Some("campaign"))
        .unwrap_or_default()
    {
        if let Ok(text) = vfs.read_string(&path) {
            campaigns.extend(vote_menu::parse_campaign_shortnames(&text));
        }
    }
    campaigns.sort();
    campaigns.dedup();
    menu.campaigns = campaigns;
}

/// Renders the in-game menu.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn render_ingame_menu_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    mut menu: ResMut<IngameMenuState>,
    mut overlays: ResMut<UiOverlays>,
    mut browser: ResMut<ServerBrowserState>,
    mut extras: ResMut<BrowserExtras>,
    session: Option<Res<ClientGameSession>>,
    mut ui_images: Option<ResMut<UiVfsImages>>,
    mut images: Option<ResMut<Assets<Image>>>,
    mut cvars: ResMut<CvarStore>,
    mut render_settings: Option<ResMut<RenderSettings>>,
    mut preset_events: MessageWriter<GraphicsPresetChangedEvent>,
    mut load_map: MessageWriter<LoadMapRequest>,
    mut forward: MessageWriter<ForwardToServerCommand>,
    mut console: MessageWriter<ConsoleCommandEvent>,
) {
    if !menu.open || *screen.get() != UiScreen::InGame || overlays.show_settings {
        return;
    }
    let Some(session) = session else {
        return;
    };

    if menu.page == IngamePage::SwitchMap && !menu.lists_loaded {
        load_map_lists(&mut menu, &session);
        if menu.selected_map.is_none() {
            menu.selected_map = menu
                .maps
                .iter()
                .find(|m| m.eq_ignore_ascii_case("oasis"))
                .cloned()
                .or_else(|| menu.maps.first().cloned());
        }
    }

    // Register stock small logo (`ui/assets/et_logo`) or offline
    // map levelshot before borrowing the egui context.
    let small_logo = (menu.page == IngamePage::Main)
        .then(|| {
            ui_images.as_deref().and_then(|imgs| {
                let path = preferred_small_logo(imgs);
                egui_texture(&mut contexts, imgs, path)
            })
        })
        .flatten();
    let switch_map_levelshot = (menu.page == IngamePage::SwitchMap)
        .then(|| {
            let map_name = menu.selected_map.as_deref()?;
            let vfs = session.vfs.as_deref()?;
            let imgs = ui_images.as_deref_mut()?;
            let asset_imgs = images.as_deref_mut()?;
            let key = ensure_levelshot_loaded(vfs, map_name, asset_imgs, imgs)?;
            egui_texture(&mut contexts, imgs, &key)
        })
        .flatten();

    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let connected = session.is_connected();
    let active_preset = render_settings
        .as_deref()
        .map_or(VisualPreset::Enhanced, |s| s.preset);
    let live = live_server(&session);
    let mut send: Vec<String> = Vec::new();
    let mut local: Vec<String> = Vec::new();
    let mut load_map_target: Option<String> = None;
    let mut chosen_preset: Option<(VisualPreset, GraphicsPreset)> = None;
    let mut close = false;
    let menu = &mut *menu;

    if menu.page == IngamePage::Main {
        render_main_docked(
            ctx,
            menu,
            &mut overlays,
            &mut browser,
            &mut extras,
            &live,
            connected,
            active_preset,
            small_logo,
            &mut local,
            &mut chosen_preset,
            &mut close,
        );
    } else {
        render_subpage_window(
            ctx,
            menu,
            &session,
            &live,
            switch_map_levelshot,
            &mut cvars,
            &mut send,
            &mut local,
            &mut load_map_target,
            &mut close,
        );
    }

    if let Some((vp, gp)) = chosen_preset {
        if let Some(settings) = render_settings.as_deref_mut() {
            settings.set_preset(vp);
        }
        let _ = cvars.0.set("r_visualPreset", gp.cvar_value());
        preset_events.write(GraphicsPresetChangedEvent(gp));
    }
    if let Some(map_name) = load_map_target {
        load_map.write(LoadMapRequest::new(map_name));
    }
    for text in send {
        forward.write(ForwardToServerCommand(text));
    }
    for text in local {
        console.write(ConsoleCommandEvent(text));
    }
    if close {
        menu.close();
    }
}

/// Top-left docked `ui/ingame_main.menu` box with stock small logo + red version label below.
#[allow(clippy::too_many_arguments)]
fn render_main_docked(
    ctx: &egui::Context,
    menu: &mut IngameMenuState,
    overlays: &mut UiOverlays,
    browser: &mut ServerBrowserState,
    extras: &mut BrowserExtras,
    live: &LiveServer,
    connected: bool,
    active_preset: VisualPreset,
    small_logo: Option<(egui::TextureId, egui::Vec2)>,
    local: &mut Vec<String>,
    chosen_preset: &mut Option<(VisualPreset, GraphicsPreset)>,
    close: &mut bool,
) {
    egui::Area::new(egui::Id::new("ingame_menu_main"))
        .anchor(egui::Align2::LEFT_TOP, MAIN_MENU_OFFSET)
        .interactable(true)
        .show(ctx, |ui| {
            et_ingame_frame().show(ui, |ui| {
                ui.set_width(MAIN_MENU_INNER_WIDTH);
                et_titlebar(ui, if connected { "MENU" } else { "MAP EXPLORER" }, |_| {});
                ui.add_space(6.0);

                if et_button(ui, "RESUME", MAIN_BUTTON_SIZE).clicked() {
                    *close = true;
                }
                if connected {
                    ui.add_space(3.0);
                    if et_button(ui, "LIMBO MENU", MAIN_BUTTON_SIZE).clicked() {
                        overlays.show_limbo = true;
                        *close = true;
                    }
                    ui.add_space(3.0);
                    if et_button(ui, "VOTE", MAIN_BUTTON_SIZE).clicked() {
                        menu.page = IngamePage::Vote;
                    }
                    ui.add_space(3.0);
                    if et_button(ui, "SERVER INFO", MAIN_BUTTON_SIZE).clicked() {
                        menu.page = IngamePage::ServerInfo;
                    }
                    ui.add_space(3.0);
                    if et_button(ui, "OPTIONS", MAIN_BUTTON_SIZE).clicked() {
                        overlays.show_settings = true;
                    }
                    if let Some(addr) = live.address {
                        ui.add_space(3.0);
                        let fav = browser.is_favorite(addr);
                        if et_button(ui, favorite_button_label(fav), MAIN_BUTTON_SIZE).clicked() {
                            if browser.toggle_favorite(addr) {
                                let name = live.serverinfo.get("sv_hostname").unwrap_or_default();
                                extras.favourite_names.insert(addr, name.to_owned());
                            } else {
                                extras.favourite_names.remove(&addr);
                            }
                        }
                    }
                    ui.add_space(3.0);
                    if et_button(ui, "REFEREE / RCON", MAIN_BUTTON_SIZE).clicked() {
                        menu.page = IngamePage::Referee;
                    }
                    ui.add_space(3.0);
                    if et_button(ui, "BACK TO MAIN MENU", MAIN_BUTTON_SIZE).clicked() {
                        menu.page = IngamePage::ConfirmDisconnect;
                    }
                } else {
                    ui.add_space(3.0);
                    if et_button(ui, "SWITCH MAP", MAIN_BUTTON_SIZE).clicked() {
                        menu.page = IngamePage::SwitchMap;
                    }
                    ui.add_space(3.0);
                    if et_button(ui, "OPTIONS", MAIN_BUTTON_SIZE).clicked() {
                        overlays.show_settings = true;
                    }
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new("VISUAL PRESET")
                            .size(10.5)
                            .strong()
                            .color(egui_colors::TEXT_MUTED),
                    );
                    ui.add_space(2.0);
                    let p_gap = 3.0;
                    let p_w = ((MAIN_MENU_INNER_WIDTH - 2.0 * p_gap) / 3.0).floor();
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = p_gap;
                        for (vp, gp) in [
                            (VisualPreset::Classic, GraphicsPreset::CompetitiveClassic),
                            (VisualPreset::Enhanced, GraphicsPreset::Enhanced),
                            (VisualPreset::Ultra, GraphicsPreset::Ultra),
                        ] {
                            let size = egui::vec2(p_w, 20.0);
                            let resp = if active_preset == vp {
                                et_primary_button(ui, vp.label(), size)
                            } else {
                                et_button(ui, vp.label(), size)
                            };
                            if resp.clicked() && active_preset != vp {
                                *chosen_preset = Some((vp, gp));
                            }
                        }
                    });
                    ui.add_space(6.0);
                    if et_button(ui, "BACK TO MAIN MENU", MAIN_BUTTON_SIZE).clicked() {
                        local.push("disconnect".to_owned());
                        *close = true;
                    }
                }
                ui.add_space(3.0);
                if et_button(ui, "EXIT", MAIN_BUTTON_SIZE).clicked() {
                    menu.page = IngamePage::ConfirmQuit;
                }
            });

            // Stock ET/ET:Legacy small logo + red version stamp directly below the docked box
            // (`ui/ingame_main.menu` lines 97-115).
            ui.add_space(10.0);
            ui.vertical(|ui| {
                ui.set_width(MAIN_MENU_INNER_WIDTH + 12.0);
                if let Some((tex_id, natural)) = small_logo {
                    let size = fit_image_size(natural, egui::vec2(220.0, 64.0));
                    ui.add(egui::Image::new(egui::load::SizedTexture::new(
                        tex_id, size,
                    )));
                    ui.add_space(4.0);
                }
                ui.label(
                    egui::RichText::new(format!("ETGold {}", env!("CARGO_PKG_VERSION")))
                        .strong()
                        .size(13.0)
                        .color(egui_colors::ACCENT_CRIMSON),
                );
            });
        });
}

/// Centered sharp-bordered ET window for all in-game subpages.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn render_subpage_window(
    ctx: &egui::Context,
    menu: &mut IngameMenuState,
    session: &ClientGameSession,
    live: &LiveServer,
    switch_map_levelshot: Option<(egui::TextureId, egui::Vec2)>,
    cvars: &mut CvarStore,
    send: &mut Vec<String>,
    local: &mut Vec<String>,
    load_map_target: &mut Option<String>,
    close: &mut bool,
) {
    let title = match menu.page {
        IngamePage::Main => "MENU",
        IngamePage::Vote => "CALL VOTE",
        IngamePage::VoteMap => "CALL VOTE — MAP",
        IngamePage::VotePlayers => "CALL VOTE — PLAYERS",
        IngamePage::VoteMisc => "CALL VOTE — MISC",
        IngamePage::Referee => "REFEREE / RCON",
        IngamePage::ServerInfo => "SERVER INFO",
        IngamePage::SwitchMap => "SWITCH MAP",
        IngamePage::ConfirmDisconnect => "MAIN MENU",
        IngamePage::ConfirmQuit => "EXIT",
    };

    let show_back = !matches!(
        menu.page,
        IngamePage::ConfirmDisconnect | IngamePage::ConfirmQuit
    );
    let viewport_w = ctx.content_rect().width();
    let win_w = match menu.page {
        IngamePage::ConfirmDisconnect | IngamePage::ConfirmQuit => 320.0,
        IngamePage::Vote => 300.0,
        IngamePage::VoteMisc | IngamePage::ServerInfo => (viewport_w - 48.0).clamp(380.0, 500.0),
        IngamePage::VoteMap
        | IngamePage::VotePlayers
        | IngamePage::Referee
        | IngamePage::SwitchMap => (viewport_w - 48.0).clamp(440.0, 580.0),
        IngamePage::Main => 300.0,
    };
    let modal_frame =
        et_ingame_frame().fill(egui::Color32::from_rgba_premultiplied(12, 15, 13, 246));
    let mut go_back = false;

    egui::Window::new(title)
        .id(egui::Id::new(("ingame_menu_subpage", title)))
        .title_bar(false)
        .frame(modal_frame)
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .default_width(win_w)
        .min_width(win_w)
        .max_width(win_w)
        .show(ctx, |ui| {
            ui.set_width((win_w - 14.0).max(240.0));
            et_titlebar(ui, title, |ui| {
                if show_back && et_button(ui, "BACK", egui::vec2(64.0, 18.0)).clicked() {
                    go_back = true;
                }
            });
            ui.add_space(6.0);

            match menu.page {
                IngamePage::Main => {}
                IngamePage::Vote => {
                    et_subwindow(ui, "VOTE CATEGORY", |ui| {
                        let btn = egui::vec2(240.0, 26.0);
                        ui.vertical_centered(|ui| {
                            if et_button(ui, "MAP", btn).clicked() {
                                menu.page = IngamePage::VoteMap;
                            }
                            ui.add_space(4.0);
                            if et_button(ui, "PLAYERS", btn).clicked() {
                                menu.page = IngamePage::VotePlayers;
                            }
                            ui.add_space(4.0);
                            if et_button(ui, "MISC", btn).clicked() {
                                menu.page = IngamePage::VoteMisc;
                            }
                        });
                    });
                }
                IngamePage::VoteMap => {
                    if !menu.lists_loaded {
                        load_map_lists(menu, session);
                    }
                    let disabled = live.disabled_votes;
                    let map_ok = vote_menu::vote_allowed(disabled, vote_menu::CV_SVF_MAP);

                    et_subwindow(ui, "MAPS & CAMPAIGNS", |ui| {
                        let max_w = (ctx.content_rect().width() - 48.0).clamp(360.0, 520.0);
                        ui.set_min_width(max_w);
                        ui.horizontal(|ui| {
                            ui.label("Filter:");
                            ui.add(
                                egui::TextEdit::singleline(&mut menu.map_filter)
                                    .desired_width(180.0),
                            );
                        });
                        ui.add_space(4.0);
                        ui.columns(2, |cols| {
                            vote_menu::heading(&mut cols[0], "MAPS");
                            let needle = menu.map_filter.trim().to_ascii_lowercase();
                            egui::ScrollArea::vertical()
                                .id_salt("vote_maps")
                                .max_height(220.0)
                                .show(&mut cols[0], |ui| {
                                    let matching: Vec<&String> = menu
                                        .maps
                                        .iter()
                                        .filter(|m| needle.is_empty() || m.contains(&needle))
                                        .collect();
                                    if menu.maps.is_empty() {
                                        ui.label(
                                            egui::RichText::new("No maps found in the game data.")
                                                .color(egui_colors::TEXT_MUTED),
                                        );
                                    } else if matching.is_empty() {
                                        ui.label(
                                            egui::RichText::new("No maps match the filter.")
                                                .color(egui_colors::TEXT_MUTED),
                                        );
                                    }
                                    for map in matching {
                                        let sel =
                                            menu.selected_map.as_deref() == Some(map.as_str());
                                        if ui.selectable_label(sel, map).clicked() {
                                            menu.selected_map = Some(map.clone());
                                        }
                                    }
                                });
                            vote_menu::heading(&mut cols[1], "CAMPAIGNS");
                            egui::ScrollArea::vertical()
                                .id_salt("vote_campaigns")
                                .max_height(220.0)
                                .show(&mut cols[1], |ui| {
                                    for c in &menu.campaigns {
                                        let sel =
                                            menu.selected_campaign.as_deref() == Some(c.as_str());
                                        if ui.selectable_label(sel, c).clicked() {
                                            menu.selected_campaign = Some(c.clone());
                                        }
                                    }
                                });
                        });
                    });

                    ui.add_space(6.0);
                    et_subwindow(ui, "MAP VOTES & GAMETYPE", |ui| {
                        ui.horizontal_wrapped(|ui| {
                            let map = menu.selected_map.clone();
                            if vote_button(ui, "Vote Map", map_ok && map.is_some())
                                && let Some(map) = map
                            {
                                send.push(callvote_command("map", Some(map.as_str())));
                                *close = true;
                            }
                            let campaign = menu.selected_campaign.clone();
                            if vote_button(ui, "Vote Campaign", map_ok && campaign.is_some())
                                && let Some(c) = campaign
                            {
                                send.push(callvote_command("campaign", Some(c.as_str())));
                                *close = true;
                            }
                            for o in MAP_VOTES.iter().filter(|o| o.visible(live.toggles)) {
                                if vote_button(ui, o.label, o.allowed(disabled)) {
                                    send.push(callvote_command(o.args, None));
                                    *close = true;
                                }
                            }
                        });
                        ui.add_space(4.0);
                        if menu.gametype < 2 {
                            menu.gametype = 2;
                        }
                        ui.horizontal(|ui| {
                            ui.label("Gametype:");
                            let current = usize::try_from(menu.gametype)
                                .ok()
                                .and_then(|g| GAMETYPES.get(g))
                                .map_or("?", |(n, _)| *n);
                            egui::ComboBox::from_id_salt("vote_gametype")
                                .selected_text(current)
                                .show_ui(ui, |ui| {
                                    for (i, (name, _)) in GAMETYPES.iter().enumerate().skip(2) {
                                        ui.selectable_value(
                                            &mut menu.gametype,
                                            i32::try_from(i).unwrap_or(0),
                                            *name,
                                        );
                                    }
                                });
                            if vote_button(
                                ui,
                                "Vote Gametype",
                                vote_menu::vote_allowed(disabled, vote_menu::CV_SVF_GAMETYPE),
                            ) {
                                send.push(callvote_command(
                                    "gametype",
                                    Some(menu.gametype.to_string().as_str()),
                                ));
                                *close = true;
                            }
                        });
                    });
                }
                IngamePage::VotePlayers => {
                    let disabled = live.disabled_votes;
                    et_subwindow(ui, "PLAYERS", |ui| {
                        ui.set_min_width(520.0);
                        egui::ScrollArea::vertical()
                            .id_salt("vote_players")
                            .max_height(210.0)
                            .show(ui, |ui| {
                                if live.players.is_empty() {
                                    ui.label(
                                        egui::RichText::new("No players.")
                                            .color(egui_colors::TEXT_MUTED),
                                    );
                                }
                                for (num, name, team) in &live.players {
                                    ui.horizontal(|ui| {
                                        let sel = menu.selected_player == Some(*num);
                                        if ui.selectable_label(sel, format!("{num:>2}")).clicked() {
                                            menu.selected_player = Some(*num);
                                        }
                                        if label_quake_colored(ui, name)
                                            .interact(egui::Sense::click())
                                            .clicked()
                                        {
                                            menu.selected_player = Some(*num);
                                        }
                                        ui.label(
                                            egui::RichText::new(*team)
                                                .color(egui_colors::TEXT_MUTED),
                                        );
                                    });
                                }
                            });
                    });

                    let target = menu.selected_player.and_then(|n| {
                        live.players
                            .iter()
                            .find(|(num, _, _)| *num == n)
                            .map(|(_, name, _)| clean_player_name(name))
                    });

                    ui.add_space(6.0);
                    et_subwindow(ui, "VOTE", |ui| {
                        ui.horizontal_wrapped(|ui| {
                            for (label, vote, flag) in PLAYER_VOTES {
                                let ok =
                                    target.is_some() && vote_menu::vote_allowed(disabled, *flag);
                                if vote_button(ui, label, ok)
                                    && let Some(t) = &target
                                {
                                    send.push(callvote_command(vote, Some(t.as_str())));
                                    *close = true;
                                }
                            }
                        });
                    });

                    ui.add_space(6.0);
                    et_subwindow(ui, "REFEREE", |ui| {
                        ui.horizontal_wrapped(|ui| {
                            for (label, cmd) in PLAYER_REF_ACTIONS {
                                if vote_button(ui, label, target.is_some())
                                    && let Some(t) = &target
                                {
                                    send.push(ref_command(cmd, &[t.as_str()]));
                                }
                            }
                        });
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.label("Warn reason:");
                            ui.add(
                                egui::TextEdit::singleline(&mut menu.warn_reason)
                                    .desired_width(200.0),
                            );
                            if vote_button(ui, "Warn", target.is_some())
                                && let Some(t) = &target
                            {
                                send.push(ref_command(
                                    "warn",
                                    &[t.as_str(), menu.warn_reason.trim()],
                                ));
                                menu.warn_reason.clear();
                            }
                        });
                    });
                }
                IngamePage::VoteMisc => {
                    let disabled = live.disabled_votes;
                    et_subwindow(ui, "MATCH & SERVER SETTINGS", |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.set_max_width(560.0);
                            for o in MISC_VOTES.iter().filter(|o| o.visible(live.toggles)) {
                                if vote_button(ui, o.label, o.allowed(disabled)) {
                                    send.push(format!("callvote {}", o.args));
                                    *close = true;
                                }
                            }
                        });
                    });

                    ui.add_space(6.0);
                    et_subwindow(ui, "TIMELIMIT & POLL", |ui| {
                        ui.horizontal(|ui| {
                            ui.label("Timelimit (min):");
                            ui.add(
                                egui::TextEdit::singleline(&mut menu.timelimit).desired_width(60.0),
                            );
                            let value = menu
                                .timelimit
                                .trim()
                                .parse::<f32>()
                                .ok()
                                .filter(|v| *v >= 0.0);
                            if vote_button(
                                ui,
                                "Vote Timelimit",
                                value.is_some()
                                    && vote_menu::vote_allowed(
                                        disabled,
                                        vote_menu::CV_SVF_TIMELIMIT,
                                    ),
                            ) && let Some(v) = value
                            {
                                send.push(callvote_command(
                                    "timelimit",
                                    Some(v.to_string().as_str()),
                                ));
                                *close = true;
                            }
                        });
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.label("Poll:");
                            ui.add(
                                egui::TextEdit::singleline(&mut menu.poll_text)
                                    .desired_width(240.0),
                            );
                            if vote_button(
                                ui,
                                "Start Poll",
                                !menu.poll_text.trim().is_empty()
                                    && vote_menu::vote_allowed(disabled, vote_menu::CV_SVF_POLL),
                            ) {
                                send.push(callvote_command("poll", Some(menu.poll_text.trim())));
                                menu.poll_text.clear();
                                *close = true;
                            }
                        });
                    });
                }
                IngamePage::Referee => {
                    et_subwindow(ui, "REFEREE", |ui| {
                        ui.horizontal(|ui| {
                            ui.label("Password:");
                            ui.add(
                                egui::TextEdit::singleline(&mut menu.ref_password)
                                    .password(true)
                                    .desired_width(140.0),
                            );
                            if et_button(ui, "LOGIN", egui::vec2(72.0, 22.0)).clicked()
                                && !menu.ref_password.is_empty()
                            {
                                send.push(ref_command(&menu.ref_password, &[]));
                                menu.ref_password.clear();
                            }
                            if et_button(ui, "LOGOUT", egui::vec2(72.0, 22.0)).clicked() {
                                send.push("ref logout".to_owned());
                            }
                        });
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.set_max_width(560.0);
                            for o in REFEREE_ACTIONS.iter().filter(|o| o.visible(live.toggles)) {
                                if vote_button(ui, o.label, true) {
                                    send.push(format!("ref {}", o.args));
                                }
                            }
                        });
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.label("ref");
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut menu.ref_command)
                                    .desired_width(260.0),
                            );
                            let enter =
                                resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                            if (et_button(ui, "SEND", egui::vec2(68.0, 22.0)).clicked() || enter)
                                && !menu.ref_command.trim().is_empty()
                            {
                                send.push(format!("ref {}", menu.ref_command.trim()));
                                menu.ref_command.clear();
                            }
                        });
                    });

                    ui.add_space(6.0);
                    et_subwindow(ui, "RCON", |ui| {
                        ui.horizontal(|ui| {
                            ui.label("rconPassword:");
                            let mut pw = cvars
                                .0
                                .get_str("rconPassword")
                                .unwrap_or_default()
                                .to_owned();
                            if ui
                                .add(
                                    egui::TextEdit::singleline(&mut pw)
                                        .password(true)
                                        .desired_width(140.0),
                                )
                                .changed()
                            {
                                let _ = cvars.0.set("rconPassword", &pw);
                            }
                        });
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.label("rcon");
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut menu.rcon_command)
                                    .desired_width(260.0),
                            );
                            let enter =
                                resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                            if (et_button(ui, "SEND", egui::vec2(68.0, 22.0)).clicked() || enter)
                                && !menu.rcon_command.trim().is_empty()
                            {
                                local.push(format!("rcon {}", menu.rcon_command.trim()));
                                menu.rcon_command.clear();
                            }
                        });
                        ui.label(
                            egui::RichText::new("Replies appear in the console (~).")
                                .size(11.5)
                                .color(egui_colors::TEXT_MUTED),
                        );
                    });
                }
                IngamePage::ServerInfo => {
                    ui.set_min_width((ctx.content_rect().width() - 48.0).clamp(380.0, 620.0));
                    et_subwindow(ui, "SERVER", |ui| {
                        if let Some(name) = live.serverinfo.get("sv_hostname") {
                            label_quake_colored(ui, name);
                        }
                        if let Some(addr) = live.address {
                            ui.label(
                                egui::RichText::new(addr.to_string())
                                    .monospace()
                                    .color(egui_colors::TEXT_MUTED),
                            );
                        }
                    });
                    ui.add_space(6.0);
                    et_subwindow(ui, "PLAYERS & CVARS", |ui| {
                        render_server_details(
                            ui,
                            "ingame_serverinfo",
                            &live.status_players,
                            Some(&live.serverinfo),
                        );
                    });
                }
                IngamePage::SwitchMap => {
                    if !menu.lists_loaded {
                        load_map_lists(menu, session);
                    }
                    ui.set_min_width((ctx.content_rect().width() - 48.0).clamp(380.0, 560.0));
                    let needle = menu.map_filter.trim().to_ascii_lowercase();
                    ui.columns(2, |cols| {
                        et_subwindow(&mut cols[0], "MAPS", |ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut menu.map_filter)
                                    .desired_width(ui.available_width())
                                    .hint_text("filter maps..."),
                            );
                            ui.add_space(4.0);
                            egui::ScrollArea::vertical()
                                .id_salt("offline_switch_maps")
                                .min_scrolled_height(210.0)
                                .max_height(210.0)
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    let matching: Vec<&String> = menu
                                        .maps
                                        .iter()
                                        .filter(|m| needle.is_empty() || m.contains(&needle))
                                        .collect();
                                    if menu.maps.is_empty() {
                                        ui.label(
                                            egui::RichText::new("No maps found in the game data.")
                                                .color(egui_colors::TEXT_MUTED),
                                        );
                                    } else if matching.is_empty() {
                                        ui.label(
                                            egui::RichText::new("No maps match the filter.")
                                                .color(egui_colors::TEXT_MUTED),
                                        );
                                    }
                                    for map in matching {
                                        let sel =
                                            menu.selected_map.as_deref() == Some(map.as_str());
                                        let resp = ui.selectable_label(
                                            sel,
                                            egui::RichText::new(map).monospace().size(12.0),
                                        );
                                        if resp.clicked() {
                                            menu.selected_map = Some(map.clone());
                                        }
                                        if resp.double_clicked() {
                                            menu.selected_map = Some(map.clone());
                                            *load_map_target = Some(map.clone());
                                            *close = true;
                                        }
                                    }
                                });
                        });

                        et_subwindow(&mut cols[1], "MAP PREVIEW", |ui| {
                            let preview_w = ui.available_width().max(180.0);
                            let preview_h = (preview_w * 0.60).clamp(130.0, 180.0);
                            let (rect, _) = ui.allocate_exact_size(
                                egui::vec2(preview_w, preview_h),
                                egui::Sense::hover(),
                            );
                            ui.painter().rect_filled(
                                rect,
                                egui::CornerRadius::ZERO,
                                egui_colors::BG_DARK,
                            );
                            if let Some((tex_id, nat_size)) = switch_map_levelshot {
                                let inner = rect.shrink(1.0);
                                let fitted = fit_image_size(nat_size, inner.size());
                                let dst = egui::Rect::from_center_size(inner.center(), fitted);
                                ui.painter().image(
                                    tex_id,
                                    dst,
                                    egui::Rect::from_min_max(
                                        egui::pos2(0.0, 0.0),
                                        egui::pos2(1.0, 1.0),
                                    ),
                                    egui::Color32::WHITE,
                                );
                            } else {
                                let label = menu.selected_map.as_deref().unwrap_or("NO LEVELSHOT");
                                ui.painter().text(
                                    rect.center(),
                                    egui::Align2::CENTER_CENTER,
                                    label,
                                    egui::FontId::monospace(12.5),
                                    egui_colors::TEXT_MUTED,
                                );
                            }
                            ui.painter().rect_stroke(
                                rect,
                                egui::CornerRadius::ZERO,
                                egui::Stroke::new(1.0, egui_colors::ET_BORDER),
                                egui::StrokeKind::Inside,
                            );
                            ui.add_space(6.0);
                            if let Some(map) = menu.selected_map.as_deref() {
                                ui.label(
                                    egui::RichText::new(format!("maps/{map}.bsp"))
                                        .monospace()
                                        .size(11.5)
                                        .color(egui_colors::TEXT_PARCHMENT),
                                );
                            }
                            ui.add_space(6.0);
                            let can_load = menu.selected_map.is_some();
                            let clicked = ui
                                .add_enabled_ui(can_load, |ui| {
                                    et_primary_button(
                                        ui,
                                        "LOAD MAP",
                                        egui::vec2(ui.available_width().max(120.0), 26.0),
                                    )
                                })
                                .inner
                                .clicked();
                            if clicked && let Some(map) = menu.selected_map.clone() {
                                *load_map_target = Some(map);
                                *close = true;
                            }
                        });
                    });
                }
                IngamePage::ConfirmDisconnect => {
                    ui.add_space(4.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            egui::RichText::new("Return to the main menu?")
                                .color(egui_colors::TEXT_PARCHMENT),
                        );
                    });
                    ui.add_space(12.0);
                    let btn_w = ((ui.available_width() - 8.0) * 0.5).clamp(100.0, 148.0);
                    ui.horizontal(|ui| {
                        if et_primary_button(ui, "YES", egui::vec2(btn_w, 24.0)).clicked() {
                            local.push("disconnect".to_owned());
                            *close = true;
                        }
                        if et_button(ui, "NO", egui::vec2(btn_w, 24.0)).clicked() {
                            menu.page = IngamePage::Main;
                        }
                    });
                }
                IngamePage::ConfirmQuit => {
                    ui.add_space(4.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            egui::RichText::new("Exit Wolfenstein: Enemy Territory?")
                                .color(egui_colors::TEXT_PARCHMENT),
                        );
                    });
                    ui.add_space(12.0);
                    let btn_w = ((ui.available_width() - 8.0) * 0.5).clamp(100.0, 148.0);
                    ui.horizontal(|ui| {
                        if et_primary_button(ui, "YES", egui::vec2(btn_w, 24.0)).clicked() {
                            local.push("quit".to_owned());
                            *close = true;
                        }
                        if et_button(ui, "NO", egui::vec2(btn_w, 24.0)).clicked() {
                            menu.page = IngamePage::Main;
                        }
                    });
                }
            }
        });

    if go_back {
        menu.page = parent_page(menu.page);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn esc_app() -> App {
        let mut app = App::new();
        app.add_plugins(bevy::state::app::StatesPlugin)
            .init_state::<UiScreen>()
            .init_resource::<UiOverlays>()
            .init_resource::<IngameMenuState>()
            .init_resource::<ButtonInput<KeyCode>>()
            .add_systems(Update, ingame_menu_escape_system);
        app.world_mut()
            .resource_mut::<NextState<UiScreen>>()
            .set(UiScreen::InGame);
        app.update();
        app
    }

    fn press_esc(app: &mut App) {
        let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
        keys.release(KeyCode::Escape);
        keys.clear();
        keys.press(KeyCode::Escape);
        app.update();
    }

    #[test]
    fn escape_opens_and_closes_the_menu() {
        let mut app = esc_app();
        press_esc(&mut app);
        assert!(app.world().resource::<IngameMenuState>().open);
        press_esc(&mut app);
        assert!(!app.world().resource::<IngameMenuState>().open);

        // Sub-pages step back to the main page first.
        press_esc(&mut app);
        app.world_mut().resource_mut::<IngameMenuState>().page = IngamePage::VoteMap;
        press_esc(&mut app);
        assert_eq!(
            app.world().resource::<IngameMenuState>().page,
            IngamePage::Vote
        );

        // Esc with the quick-message menu open belongs to quickmessage.rs.
        app.world_mut().resource_mut::<IngameMenuState>().close();
        app.world_mut()
            .insert_resource(crate::ui::quickmessage::QuickMessageMenu {
                open: Some("wm_quickmessage".to_owned()),
                ..Default::default()
            });
        press_esc(&mut app);
        assert!(!app.world().resource::<IngameMenuState>().open);
    }

    #[test]
    fn escape_closing_menu_suppresses_same_frame_gameplay_capture() {
        let mut app = esc_app();
        app.init_resource::<InputState>().add_systems(
            Update,
            (
                |mut input: ResMut<InputState>| {
                    // Simulates `sync_gameplay_input_capture_system` enabling capture when no
                    // overlay other than the Esc menu is open.
                    input.capture_gameplay_input = true;
                },
                release_gameplay_input_system.after(ingame_menu_escape_system),
            )
                .chain(),
        );

        // Open menu with Esc -> capture must be suppressed.
        press_esc(&mut app);
        assert!(app.world().resource::<IngameMenuState>().open);
        assert!(!app.world().resource::<InputState>().capture_gameplay_input);

        // Close menu with Esc -> menu closes AND capture stays suppressed for that single frame
        // so `bind ESCAPE "togglemenu"` in `poll_input_system` cannot immediately re-open it.
        press_esc(&mut app);
        assert!(!app.world().resource::<IngameMenuState>().open);
        assert!(
            app.world()
                .resource::<IngameMenuState>()
                .escape_consumed_this_frame
        );
        assert!(!app.world().resource::<InputState>().capture_gameplay_input);

        // Next frame without Esc -> gameplay capture resumes cleanly.
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .release(KeyCode::Escape);
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .clear();
        app.update();
        assert!(!app.world().resource::<IngameMenuState>().open);
        assert!(
            !app.world()
                .resource::<IngameMenuState>()
                .escape_consumed_this_frame
        );
        assert!(app.world().resource::<InputState>().capture_gameplay_input);
    }

    #[test]
    fn shift_escape_does_not_open_the_menu() {
        let mut app = esc_app();
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::ShiftLeft);
        press_esc(&mut app);
        assert!(
            !app.world().resource::<IngameMenuState>().open,
            "Shift+Esc belongs to the console toggle"
        );
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .release(KeyCode::ShiftLeft);
        press_esc(&mut app);
        assert!(app.world().resource::<IngameMenuState>().open);
    }

    #[test]
    fn pad_start_toggles_the_menu_once() {
        let mut app = esc_app();
        app.init_resource::<PadKeyInput>()
            .insert_resource(KeyBindTable::default_et())
            .init_resource::<InputState>();
        let press_start = |app: &mut App, captured: bool| {
            app.world_mut()
                .resource_mut::<InputState>()
                .capture_gameplay_input = captured;
            let mut pad = app.world_mut().resource_mut::<PadKeyInput>();
            pad.0.release(PadKey::Start);
            pad.0.clear();
            pad.0.press(PadKey::Start);
            app.update();
            app.world().resource::<IngameMenuState>().open
        };
        // In gameplay the preset's `togglemenu` bind (fired by `poll_input_system`) opens the
        // menu; the Esc handling must not toggle it a second time on the same press.
        let start = InputKey::Pad(PadKey::Start);
        assert_eq!(KeyBindTable::default_et().get(start), Some("togglemenu"));
        assert!(!press_start(&mut app, true));
        // Inside the open menu binds do not fire, so Start closes it here.
        app.world_mut().resource_mut::<IngameMenuState>().open = true;
        assert!(!press_start(&mut app, false));
        // An unbound Start still opens the menu.
        app.world_mut().resource_mut::<KeyBindTable>().unbind(start);
        assert!(press_start(&mut app, true));
    }

    #[test]
    fn parent_page_and_favorite_label_helpers() {
        assert_eq!(parent_page(IngamePage::VoteMap), IngamePage::Vote);
        assert_eq!(parent_page(IngamePage::VotePlayers), IngamePage::Vote);
        assert_eq!(parent_page(IngamePage::VoteMisc), IngamePage::Vote);
        assert_eq!(parent_page(IngamePage::Vote), IngamePage::Main);
        assert_eq!(parent_page(IngamePage::ServerInfo), IngamePage::Main);
        assert_eq!(parent_page(IngamePage::SwitchMap), IngamePage::Main);
        assert_eq!(parent_page(IngamePage::ConfirmQuit), IngamePage::Main);

        assert_eq!(favorite_button_label(false), "FAVORITE");
        assert_eq!(favorite_button_label(true), "REMOVE FAVORITE");
    }
}
