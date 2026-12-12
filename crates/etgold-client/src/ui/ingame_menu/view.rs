//! In-game menu drawing: docked main menu and the sub-page windows.

mod main;
mod maps;
mod server_info;
mod settings;
mod votes;

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};

pub(super) use main::admin_button_label;
#[cfg(test)]
pub(super) use main::favorite_button_label;
use main::{render_confirm_page, render_main_docked};
pub use maps::SwitchMapLevelshotCache;
#[cfg(test)]
pub(super) use maps::resolve_menu_maps;
use maps::{load_map_lists, render_switch_map_page};
#[cfg(test)]
pub(super) use server_info::is_native_server;
use server_info::{LiveServer, live_server, render_server_info_page};
use settings::{render_referee_page, render_vote_misc_page};
use votes::{render_vote_category_page, render_vote_map_page, render_vote_players_page};

use super::{IngameMenuState, IngamePage, parent_page};
use crate::bridge::ClientGameSession;
use crate::cmd::ForwardToServerCommand;
use crate::i18n::{tr, tr_noop};
use crate::input::ConsoleCommandEvent;
use crate::render::LoadMapRequest;
use crate::ui::browser::BrowserExtras;
use crate::ui::state::{CvarStore, ServerBrowserState, UiOverlays, UiScreen};
use crate::ui::theme::{et_button, et_ingame_frame, et_modal_scrim, et_titlebar};
use crate::ui::vfs_assets::{
    UiVfsImages, egui_texture, ensure_levelshot_loaded, preferred_small_logo,
};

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
    (hud, fireteam, prompts): (
        Option<Res<crate::ui::HudViewModel>>,
        Option<Res<crate::ui::fireteam::FireteamUiState>>,
        Option<Res<crate::ui::server_prompts::ServerPromptState>>,
    ),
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
        load_map_lists(&mut menu, &session, false);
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
        let overlays_before = *overlays;
        let fav_len_before = browser.favorites.len();
        let fav_names_len_before = extras.favourite_names.len();
        let overlays_mut = overlays.bypass_change_detection();
        let browser_mut = browser.bypass_change_detection();
        let extras_mut = extras.bypass_change_detection();
        let can_vote = hud
            .as_ref()
            .and_then(|h| h.active_vote.as_ref())
            .is_some_and(|vote| vote.local_voted.is_none())
            || fireteam.is_some_and(|ft| ft.prompt.is_some())
            || prompts.is_some_and(|p| {
                matches!(
                    p.active,
                    Some(crate::ui::server_prompts::ActivePrompt::Complaint { .. })
                )
            });
        render_main_docked(
            ctx,
            menu,
            overlays_mut,
            browser_mut,
            extras_mut,
            &live,
            connected,
            can_vote,
            small_logo,
            &mut local,
            &mut close,
        );
        if *overlays_mut != overlays_before {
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

/// Centered sharp-bordered ET window for all in-game subpages.
#[allow(clippy::too_many_arguments)]
fn render_subpage_window(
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
    let title_key = match menu.page {
        IngamePage::Main => tr_noop("MENU"),
        IngamePage::Vote => tr_noop("CALL VOTE"),
        IngamePage::VoteMap => tr_noop("CALL VOTE — MAP"),
        IngamePage::VotePlayers => tr_noop("CALL VOTE — PLAYERS"),
        IngamePage::VoteMisc => tr_noop("CALL VOTE — MISC"),
        IngamePage::Referee => admin_button_label(live.is_native),
        IngamePage::ServerInfo => tr_noop("SERVER INFO"),
        IngamePage::SwitchMap => tr_noop("SWITCH MAP"),
        IngamePage::ConfirmDisconnect => tr_noop("MAIN MENU"),
        IngamePage::ConfirmQuit => tr_noop("EXIT"),
    };
    let title = tr(title_key);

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

    et_modal_scrim(ctx, "ingame_menu_subpage_scrim");
    egui::Window::new(&title)
        .id(egui::Id::new(("ingame_menu_subpage", title_key)))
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
            et_titlebar(ui, &title, |ui| {
                if show_back && et_button(ui, &tr("BACK"), egui::vec2(64.0, 18.0)).clicked() {
                    go_back = true;
                }
            });
            ui.add_space(6.0);

            match menu.page {
                IngamePage::Main => {}
                IngamePage::Vote => render_vote_category_page(ui, menu),
                IngamePage::VoteMap => {
                    render_vote_map_page(ctx, ui, menu, session, live, send, close);
                }
                IngamePage::VotePlayers => {
                    render_vote_players_page(ui, menu, live, send, close);
                }
                IngamePage::VoteMisc => render_vote_misc_page(ui, menu, live, send, close),
                IngamePage::Referee => render_referee_page(ui, menu, live, cvars, send, local),
                IngamePage::ServerInfo => render_server_info_page(ctx, ui, live),
                IngamePage::SwitchMap => render_switch_map_page(
                    ctx,
                    ui,
                    menu,
                    session,
                    switch_map_levelshot,
                    load_map_target,
                    close,
                ),
                IngamePage::ConfirmDisconnect => render_confirm_page(
                    ui,
                    menu,
                    &tr("Return to the main menu?"),
                    &tr("DISCONNECT"),
                    false,
                    "disconnect",
                    local,
                    close,
                ),
                IngamePage::ConfirmQuit => render_confirm_page(
                    ui,
                    menu,
                    &tr("Exit Wolfenstein: Enemy Territory?"),
                    &tr("EXIT"),
                    true,
                    "quit",
                    local,
                    close,
                ),
            }
        });

    if go_back {
        menu.page = parent_page(menu.page);
    }
}
