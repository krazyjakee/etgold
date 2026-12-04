//! In-game menu drawing: docked main menu and the sub-page windows.

use super::*;
use crate::ui::limbo::fit_image_size;

/// Docked main menu outer width in logical pixels (`ui/ingame_main.menu` parity).
pub(super) const MAIN_MENU_INNER_WIDTH: f32 = 218.0;
/// Top-left anchor offset for the docked main Esc menu.
pub(super) const MAIN_MENU_OFFSET: egui::Vec2 = egui::Vec2::new(24.0, 24.0);
/// Standard stacked button size for the docked main Esc menu.
pub(super) const MAIN_BUTTON_SIZE: egui::Vec2 = egui::Vec2::new(MAIN_MENU_INNER_WIDTH, 24.0);

/// Label for the server favourite toggle button in the docked main Esc menu.
#[must_use]
pub(super) const fn favorite_button_label(is_favorite: bool) -> &'static str {
    if is_favorite {
        "REMOVE FAVORITE"
    } else {
        "FAVORITE"
    }
}

pub(super) struct LiveServer {
    serverinfo: InfoString,
    disabled_votes: u32,
    toggles: u32,
    address: Option<std::net::SocketAddr>,
    /// `(client_num, name, team label)`, sorted by clean name.
    players: Vec<(i32, String, &'static str)>,
    status_players: Vec<StatusPlayer>,
}

#[must_use]
pub(super) const fn team_label(team: etgold_cgame::Team) -> &'static str {
    match team {
        etgold_cgame::Team::Axis => "Axis",
        etgold_cgame::Team::Allies => "Allies",
        etgold_cgame::Team::Spectator => "Spec",
        _ => "",
    }
}

pub(super) fn live_server(session: &ClientGameSession) -> LiveServer {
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

pub(super) fn load_map_lists(menu: &mut IngameMenuState, session: &ClientGameSession) {
    menu.lists_loaded = true;
    let mut maps = session
        .vfs
        .as_deref()
        .and_then(|vfs| vfs.list_discoverable_maps().ok())
        .map(|paths| vote_menu::map_names_from_paths(&paths))
        .unwrap_or_default();
    if let Some(gamestate) = session.net.as_ref().and_then(|n| n.gamestate()) {
        maps.extend(etgold_net::parse_systeminfo_maps(&gamestate.system_info()));
    }
    maps.sort();
    maps.dedup();
    menu.maps = maps;

    let mut campaigns = Vec::new();
    if let Some(vfs) = session.vfs.as_deref() {
        for path in vfs
            .list_files("scripts", Some("campaign"))
            .unwrap_or_default()
        {
            if let Ok(text) = vfs.read_text(&path) {
                campaigns.extend(vote_menu::parse_campaign_shortnames(&text));
            }
        }
    }
    campaigns.sort();
    campaigns.dedup();
    menu.campaigns = campaigns;
}

/// Cached Switch Map preview levelshot so `UiVfsImages` / `Assets<Image>` are only mutably
/// borrowed when the selected map changes or `UiVfsImages` reloads.
#[derive(Default)]
pub struct SwitchMapLevelshotCache {
    map_name: Option<String>,
    texture: Option<(egui::TextureId, egui::Vec2)>,
}

#[derive(PartialEq, Eq)]
struct OverlaysMutationKey {
    show_limbo: bool,
    show_join_flow: bool,
    show_scoreboard: bool,
    show_console: bool,
    show_settings: bool,
    show_netgraph: bool,
    show_dev_tools: bool,
    show_chat_input: bool,
    chat_channel: crate::ui::state::ChatChannel,
}

impl OverlaysMutationKey {
    fn from_state(o: &UiOverlays) -> Self {
        Self {
            show_limbo: o.show_limbo,
            show_join_flow: o.show_join_flow,
            show_scoreboard: o.show_scoreboard,
            show_console: o.show_console,
            show_settings: o.show_settings,
            show_netgraph: o.show_netgraph,
            show_dev_tools: o.show_dev_tools,
            show_chat_input: o.show_chat_input,
            chat_channel: o.chat_channel,
        }
    }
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
    mut load_map: MessageWriter<LoadMapRequest>,
    mut forward: MessageWriter<ForwardToServerCommand>,
    mut console: MessageWriter<ConsoleCommandEvent>,
    mut levelshot_cache: Local<SwitchMapLevelshotCache>,
) {
    // Invalidate the cached egui TextureId whenever `UiVfsImages` reloads (even while the menu
    // is closed, e.g. on a VFS remount) so returning to Switch Map never binds a freed handle.
    if ui_images.as_ref().is_some_and(|u| u.is_changed()) {
        levelshot_cache.map_name = None;
        levelshot_cache.texture = None;
    }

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
    let switch_map_levelshot = if menu.page == IngamePage::SwitchMap {
        let selected_map = menu.selected_map.as_deref();
        if levelshot_cache.map_name.as_deref() != selected_map {
            levelshot_cache.map_name = selected_map.map(str::to_owned);
            levelshot_cache.texture = selected_map.and_then(|map_name| {
                let vfs = session.vfs.as_deref()?;
                let imgs = ui_images.as_deref_mut()?;
                let asset_imgs = images.as_deref_mut()?;
                let key = ensure_levelshot_loaded(vfs, map_name, asset_imgs, imgs)?;
                egui_texture(&mut contexts, imgs, &key)
            });
        }
        levelshot_cache.texture
    } else {
        None
    };

    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let connected = session.is_connected();
    let live = live_server(&session);
    let mut send: Vec<String> = Vec::new();
    let mut local: Vec<String> = Vec::new();
    let mut load_map_target: Option<String> = None;
    let mut close = false;
    let menu = &mut *menu;

    if menu.page == IngamePage::Main {
        let overlays_before = OverlaysMutationKey::from_state(&overlays);
        let fav_len_before = browser.favorites.len();
        let fav_names_len_before = extras.favourite_names.len();
        let overlays_mut = overlays.bypass_change_detection();
        let browser_mut = browser.bypass_change_detection();
        let extras_mut = extras.bypass_change_detection();
        render_main_docked(
            ctx,
            menu,
            overlays_mut,
            browser_mut,
            extras_mut,
            &live,
            connected,
            small_logo,
            &mut local,
            &mut close,
        );
        if OverlaysMutationKey::from_state(overlays_mut) != overlays_before {
            overlays.set_changed();
        }
        let fav_changed = browser_mut.favorites.len() != fav_len_before;
        if fav_changed {
            browser.set_changed();
        }
        if fav_changed || extras_mut.favourite_names.len() != fav_names_len_before {
            extras.set_changed();
        }
    } else {
        let cvar_gen_before = cvars.0.generation();
        render_subpage_window(
            ctx,
            menu,
            &session,
            &live,
            switch_map_levelshot,
            &mut cvars.bypass_change_detection().0,
            &mut send,
            &mut local,
            &mut load_map_target,
            &mut close,
        );
        if cvars.0.generation() != cvar_gen_before {
            cvars.set_changed();
        }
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
pub(super) fn render_main_docked(
    ctx: &egui::Context,
    menu: &mut IngameMenuState,
    overlays: &mut UiOverlays,
    browser: &mut ServerBrowserState,
    extras: &mut BrowserExtras,
    live: &LiveServer,
    connected: bool,
    small_logo: Option<(egui::TextureId, egui::Vec2)>,
    local: &mut Vec<String>,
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
                    ui.add_space(3.0);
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
pub(super) fn render_subpage_window(
    ctx: &egui::Context,
    menu: &mut IngameMenuState,
    session: &ClientGameSession,
    live: &LiveServer,
    switch_map_levelshot: Option<(egui::TextureId, egui::Vec2)>,
    cvars: &mut etgold_cvar::CvarRegistry,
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
                            ui.label("Filter / Map:");
                            ui.add(
                                egui::TextEdit::singleline(&mut menu.map_filter)
                                    .desired_width(180.0)
                                    .hint_text("filter or type map name"),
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
                            let map = menu
                                .selected_map
                                .clone()
                                .or_else(|| vote_menu::sanitize_vote_map_name(&menu.map_filter));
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
                                let _ = cvars.set("rconPassword", &pw);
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
