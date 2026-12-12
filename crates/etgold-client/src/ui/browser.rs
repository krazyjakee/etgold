//! Main Menu, Server Browser, and `.pk3` Autodownload Progress Modal,
//! matching ET:Legacy `ui/main.menu` and `ui/playonline.menu` layouts with Internet / Favourites /
//! Local / Recent sources, per-profile favourites and recents, map levelshot preview, stock filter
//! and mod icons, and Connect-to-IP / Server Info modals.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use etgold_cvar::{InfoString, strip_colors};
use etgold_net::{
    ConnectionState, EtGoldServerMode, NetClient, SemVer, ServerSource, StatusPlayer,
};

use crate::bridge::ClientGameSession;
use crate::bridge::master::BrowserPingRequest;
use crate::config::ConfigState;
use crate::i18n::{tr, tr_fmt, tr_noop};
use crate::motd::MotdState;
use crate::profile;
use crate::render::LoadMapRequest;
use crate::ui::asset_downloader::format_eta;
use crate::ui::connection::{ConnectionDialog, ConnectionUiState, connect_target};
use crate::ui::credits::CreditsUiState;
use crate::ui::state::{
    CvarStore, DownloadOverlayState, ModCompatibility, ServerBrowserActionEvent,
    ServerBrowserState, ServerEntry, ServerSortColumn, UiOverlays, UiScreen,
};
use crate::ui::theme::{
    egui_colors, et_box_frame, et_button, et_cancel_button, et_close_x_button, et_compact_titlebar,
    et_danger_button, et_filter_chip, et_ingame_frame, et_menu_divider, et_menu_frame,
    et_modal_scrim, et_primary_button, et_progress_bar, et_subwindow, et_subwindow_with_header,
    et_tab_button, et_titlebar, label_quake_colored, quake_colored_layout_job,
};
use crate::ui::vfs_assets::{UiVfsImages, egui_texture, ensure_levelshot_loaded, mod_icon_path};

mod filters;
mod filters_panel;
mod host_game;
mod lists;
mod main_menu;
mod map_explorer;
mod modals;
mod refresh;
mod rows;
mod table;
mod view;

pub use filters::{GAMETYPES, ParsedServerInfo};
pub use lists::BrowserExtras;
pub use main_menu::PregameMenuState;
pub use map_explorer::MapExplorerState;
pub use view::{fit_rect_preserving_aspect, render_server_details};

use filters::*;
use filters_panel::*;
use lists::*;
use main_menu::*;
use map_explorer::*;
use modals::*;
use refresh::*;
use rows::*;
use table::*;
use view::*;

/// Stock ET:Legacy browser filter and mod icons pre-registered for egui rendering.
const BROWSER_ICON_PATHS: &[&str] = &[
    "ui/assets/filter_map",
    "ui/assets/filter_emptyfull",
    "ui/assets/filter_pass",
    "ui/assets/filter_ff",
    "ui/assets/filter_lives",
    "ui/assets/filter_weap",
    "ui/assets/filter_antilag",
    "ui/assets/filter_balance",
    "ui/assets/filter_pb",
    "ui/assets/filter_bots",
    "ui/assets/mod_legacy",
    "ui/assets/mod_etmain",
    "ui/assets/mod_etpub",
    "ui/assets/mod_jaymod",
    "ui/assets/mod_nq",
    "ui/assets/mod_nitmod",
    "ui/assets/mod_silent",
    "ui/assets/mod_etjump",
    "ui/assets/mod_etrun",
    "ui/assets/mod_tc",
    "ui/assets/mod_tjmod",
    "ui/assets/mod_etnam",
    "ui/assets/mod_unknown",
];

/// Duration after which returning to [`UiScreen::ServerBrowser`] triggers an automatic
/// master-server refresh.
pub const SERVER_LIST_STALE_AFTER: Duration = Duration::from_secs(60);

/// Bundled optional VFS, texture, MOTD, and Map Explorer resources for
/// [`render_main_menu_and_browser_system`].
#[derive(SystemParam)]
pub struct BrowserRenderAssets<'w> {
    session: Option<Res<'w, ClientGameSession>>,
    images: Option<ResMut<'w, Assets<Image>>>,
    ui_images: Option<ResMut<'w, UiVfsImages>>,
    motd: Option<Res<'w, MotdState>>,
    map_explorer: ResMut<'w, MapExplorerState>,
    host: ResMut<'w, host_game::HostMenu>,
    load_map: MessageWriter<'w, LoadMapRequest>,
    pregame: ResMut<'w, PregameMenuState>,
}

/// Registered egui texture handles for the current Server Browser frame.
#[derive(Default)]
pub struct BrowserTextures {
    icons: HashMap<&'static str, egui::TextureId>,
    preview_levelshot: Option<(egui::TextureId, egui::Vec2)>,
    preview_map: Option<String>,
    explorer_levelshot: Option<(egui::TextureId, egui::Vec2)>,
    explorer_map: Option<String>,
}

impl BrowserTextures {
    fn get(&self, path: &str) -> Option<egui::TextureId> {
        self.icons.get(path).copied()
    }
}

#[derive(PartialEq, Eq)]
struct BrowserUiMutationKey {
    filter_compatible_only: bool,
    filter_hide_punkbuster: bool,
    filter_non_empty: bool,
    filter_not_full: bool,
    filter_favorites_only: bool,
    max_ping_ms: u32,
    search_text: String,
    sort_by: ServerSortColumn,
    sort_ascending: bool,
    selected: Option<SocketAddr>,
    selected_players_len: usize,
    favorites_len: usize,
    direct_connect_addr: String,
    direct_connect_password: String,
    lan_mode: bool,
    status_message: String,
}

impl BrowserUiMutationKey {
    fn from_state(b: &ServerBrowserState) -> Self {
        Self {
            filter_compatible_only: b.filter_compatible_only,
            filter_hide_punkbuster: b.filter_hide_punkbuster,
            filter_non_empty: b.filter_non_empty,
            filter_not_full: b.filter_not_full,
            filter_favorites_only: b.filter_favorites_only,
            max_ping_ms: b.max_ping_ms,
            search_text: b.search_text.clone(),
            sort_by: b.sort_by,
            sort_ascending: b.sort_ascending,
            selected: b.selected,
            selected_players_len: b.selected_players.len(),
            favorites_len: b.favorites.len(),
            direct_connect_addr: b.direct_connect_addr.clone(),
            direct_connect_password: b.direct_connect_password.clone(),
            lan_mode: b.lan_mode,
            status_message: b.status_message.clone(),
        }
    }
}

#[derive(PartialEq, Eq)]
struct ExtrasUiMutationKey {
    source: BrowserSource,
    filters: BrowserFilters,
    show_filters: bool,
    recent_len: usize,
    favourite_names_len: usize,
    add_favourite_input: String,
    add_favourite_status: String,
    show_connect_to_ip: bool,
    show_server_info: bool,
}

impl ExtrasUiMutationKey {
    fn from_state(e: &BrowserExtras) -> Self {
        Self {
            source: e.source,
            filters: e.filters.clone(),
            show_filters: e.show_filters,
            recent_len: e.recent.len(),
            favourite_names_len: e.favourite_names.len(),
            add_favourite_input: e.add_favourite_input.clone(),
            add_favourite_status: e.add_favourite_status.clone(),
            show_connect_to_ip: e.show_connect_to_ip,
            show_server_info: e.show_server_info,
        }
    }
}

/// Computes the Server Browser window size (~92% of viewport, capped at `1160×680`).
#[must_use]
pub fn browser_window_size(viewport: egui::Vec2) -> egui::Vec2 {
    let max_w = (viewport.x - 16.0).max(320.0);
    let max_h = (viewport.y - 16.0).max(280.0);
    let w = (viewport.x * 0.92).min(1160.0).min(max_w);
    let h = (viewport.y * 0.92).min(680.0).min(max_h);
    egui::vec2(w, h)
}

/// Renders the Main Menu, Server Browser, and Download Progress modal according to [`UiScreen`].
#[allow(clippy::too_many_arguments)]
pub fn render_main_menu_and_browser_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    mut next_screen: ResMut<NextState<UiScreen>>,
    mut overlays: ResMut<UiOverlays>,
    mut browser: ResMut<ServerBrowserState>,
    mut download: ResMut<DownloadOverlayState>,
    mut browser_actions: MessageWriter<ServerBrowserActionEvent>,
    mut app_exit: MessageWriter<AppExit>,
    mut connection: ResMut<ConnectionUiState>,
    mut extras: ResMut<BrowserExtras>,
    mut pings: MessageWriter<BrowserPingRequest>,
    mut console_cmds: MessageWriter<crate::input::ConsoleCommandEvent>,
    mut cvars: ResMut<CvarStore>,
    mut credits: Option<ResMut<CreditsUiState>>,
    mut assets: BrowserRenderAssets,
    mut local_caches: Local<(BrowserTextures, BrowserRowCache)>,
) {
    let (ref mut textures, ref mut row_cache) = *local_caches;
    let current_screen = *screen.get();
    row_cache.sync_validity(
        current_screen,
        browser.is_changed(),
        extras.is_changed(),
        browser.refreshing,
    );

    // Invalidate cached egui TextureIds whenever `UiVfsImages` reloads (even off-screen, e.g. on
    // a VFS remount while in-game) so returning to the browser never binds freed handles.
    let ui_images_changed = assets.ui_images.as_ref().is_some_and(|u| u.is_changed());
    if ui_images_changed {
        textures.icons.clear();
        textures.preview_map = None;
        textures.preview_levelshot = None;
        textures.explorer_map = None;
        textures.explorer_levelshot = None;
    }

    // Register egui textures (and lazily load selected map levelshot) before borrowing `ctx_mut()`.
    let mut explorer_levelshot: Option<(egui::TextureId, egui::Vec2)> = None;
    if current_screen == UiScreen::MainMenu && assets.map_explorer.open {
        let vfs = assets.session.as_deref().and_then(|s| s.vfs.as_ref());
        assets.map_explorer.scan_if_needed(vfs);
        let selected_map = assets.map_explorer.selected_map.as_deref();
        if textures.explorer_map.as_deref() != selected_map {
            textures.explorer_map = selected_map.map(str::to_owned);
            textures.explorer_levelshot = selected_map.and_then(|map_name| {
                let vfs = vfs?;
                let images = assets.images.as_deref_mut()?;
                let ui_images = assets.ui_images.as_deref_mut()?;
                let key = ensure_levelshot_loaded(vfs, map_name, images, ui_images)?;
                egui_texture(&mut contexts, ui_images, &key)
            });
        }
        explorer_levelshot = textures.explorer_levelshot;
    } else if current_screen == UiScreen::ServerBrowser
        && let Some(ui_images_res) = assets.ui_images.as_mut()
    {
        if textures.icons.is_empty() && !ui_images_res.is_empty() {
            let ui_images_ref = ui_images_res.as_ref();
            for &path in BROWSER_ICON_PATHS {
                if let Some((tex, _)) = egui_texture(&mut contexts, ui_images_ref, path) {
                    textures.icons.insert(path, tex);
                }
            }
        }

        let selected_map = browser
            .selected
            .and_then(|sel| browser.get_server(sel))
            .map(|srv| srv.map_name.as_str())
            .filter(|name| !name.is_empty() && *name != "?");
        if textures.preview_map.as_deref() != selected_map {
            textures.preview_map = selected_map.map(str::to_owned);
            textures.preview_levelshot = selected_map.and_then(|map_name| {
                let vfs = assets.session.as_deref()?.vfs.as_deref()?;
                let images = assets.images.as_deref_mut()?;
                let ui_images = ui_images_res.as_mut();
                let key = ensure_levelshot_loaded(vfs, map_name, images, ui_images)?;
                egui_texture(&mut contexts, ui_images, &key)
            });
        }
    }

    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };

    match current_screen {
        UiScreen::MainMenu => {
            let overlays_before = *overlays;
            let credits_before = credits
                .as_deref()
                .map(|c| (c.show_credits, c.show_changelog));
            let map_explorer_open_before = assets.map_explorer.open;
            let pregame_before = (assets.pregame.confirm_quit, assets.pregame.mods_open);
            let overlays_mut = overlays.bypass_change_detection();
            let credits_mut = credits.as_mut().map(|c| c.bypass_change_detection());
            let map_explorer_mut = assets.map_explorer.bypass_change_detection();
            let pregame_mut = assets.pregame.bypass_change_detection();
            render_main_menu(
                ctx,
                &cvars,
                &extras,
                credits_mut,
                map_explorer_mut,
                pregame_mut,
                &mut next_screen,
                overlays_mut,
                &mut browser_actions,
                &mut console_cmds,
            );
            if *overlays_mut != overlays_before {
                overlays.set_changed();
            }
            if let (Some(credits_res), Some(before)) = (credits.as_mut(), credits_before)
                && (credits_res.show_credits, credits_res.show_changelog) != before
            {
                credits_res.set_changed();
            }
            if assets.map_explorer.open != map_explorer_open_before {
                assets.map_explorer.set_changed();
            }
            if (assets.pregame.confirm_quit, assets.pregame.mods_open) != pregame_before {
                assets.pregame.set_changed();
            }
            if assets.pregame.confirm_quit || assets.pregame.mods_open {
                let cvar_gen_before = cvars.0.generation();
                render_pregame_dialogs(
                    ctx,
                    &mut assets.pregame,
                    &mut cvars.bypass_change_detection().0,
                    &mut app_exit,
                );
                if cvars.0.generation() != cvar_gen_before {
                    cvars.set_changed();
                }
            }
            if assets.map_explorer.open {
                let vfs = assets.session.as_deref().and_then(|s| s.vfs.as_ref());
                render_map_explorer_modal(
                    ctx,
                    &mut assets.map_explorer,
                    explorer_levelshot,
                    &mut assets.load_map,
                    &mut next_screen,
                    &mut assets.host,
                    vfs,
                );
            }
        }
        UiScreen::ServerBrowser => {
            let motd_text = assets.motd.as_deref().and_then(|m| m.text.as_deref());
            let now = Instant::now();
            if row_cache.should_rebuild(
                now,
                browser.refreshing,
                browser.structural_generation,
                browser.servers.len(),
            ) {
                row_cache.rebuild(&browser, &extras, now);
            }
            let browser_before = BrowserUiMutationKey::from_state(&browser);
            let extras_before = ExtrasUiMutationKey::from_state(&extras);
            let browser_mut = browser.bypass_change_detection();
            let extras_mut = extras.bypass_change_detection();
            render_server_browser(
                ctx,
                textures,
                &row_cache.rows,
                motd_text,
                &mut next_screen,
                browser_mut,
                extras_mut,
                &mut browser_actions,
                &mut pings,
                &mut connection,
            );
            let browser_changed = BrowserUiMutationKey::from_state(browser_mut) != browser_before;
            let extras_changed = ExtrasUiMutationKey::from_state(extras_mut) != extras_before;
            if browser_changed {
                browser.set_changed();
                row_cache.mark_immediate_rebuild();
            }
            if extras_changed {
                extras.set_changed();
                row_cache.mark_immediate_rebuild();
            }
        }
        UiScreen::Downloading => {
            let download_before = (download.active, download.cancel_requested);
            render_download_modal(
                ctx,
                &mut next_screen,
                download.bypass_change_detection(),
                &mut browser_actions,
            );
            if (download.active, download.cancel_requested) != download_before {
                download.set_changed();
            }
        }
        UiScreen::Connecting => {}
        UiScreen::FirstLaunchWizard | UiScreen::InGame => {
            if download.active {
                let download_before = (download.active, download.cancel_requested);
                render_download_modal(
                    ctx,
                    &mut next_screen,
                    download.bypass_change_detection(),
                    &mut browser_actions,
                );
                if (download.active, download.cancel_requested) != download_before {
                    download.set_changed();
                }
            }
        }
    }
}

/// Bevy plugin for the extended server browser and offline Map Explorer.
pub struct BrowserUiPlugin;

impl Plugin for BrowserUiPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<BrowserExtras>()
            .init_resource::<MapExplorerState>()
            .init_resource::<host_game::HostMenu>()
            .add_systems(
                Update,
                host_game::update_host_system
                    .before(crate::bridge::lifecycle::sync_connection_ui_system),
            )
            .add_systems(
                Last,
                host_game::shutdown_host_system
                    .after(crate::bridge::net_loop::disconnect_on_exit_system),
            )
            .init_resource::<PregameMenuState>()
            .add_message::<BrowserPingRequest>()
            .add_systems(
                Startup,
                (
                    register_browser_commands_system,
                    register_browser_cvars_system,
                ),
            )
            .add_systems(
                OnEnter(UiScreen::ServerBrowser),
                (
                    auto_refresh_server_browser_on_enter_system,
                    auto_ping_saved_servers_on_enter_system,
                ),
            )
            .add_systems(
                OnExit(UiScreen::MainMenu),
                close_map_explorer_on_exit_main_menu_system,
            )
            .add_systems(
                Update,
                (
                    crate::bridge::master::handle_browser_ping_requests_system,
                    track_recent_server_system,
                    persist_browser_lists_system,
                    sync_browser_prefs_system,
                )
                    .chain(),
            );
    }
}

#[cfg(test)]
mod tests;
