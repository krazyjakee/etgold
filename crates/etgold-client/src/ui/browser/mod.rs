//! Main Menu, Server Browser, and `.pk3` Autodownload Progress Modal, matching ET:Legacy
//! `ui/main.menu` and `ui/playonline.menu` layouts with Internet / Favourites / Local / Recent
//! sources, per-profile favourites and recents, map levelshot preview, stock filter and mod
//! icons, and Connect-to-IP / Server Info modals.

mod download_modal;
mod filters;
mod lists;
mod main_menu;
mod map_explorer;
#[cfg(test)]
mod tests;
mod view;

use std::collections::HashMap;
use std::time::Duration;

use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};

use crate::bridge::ClientGameSession;
use crate::bridge::master::BrowserPingRequest;
use crate::motd::MotdState;
use crate::render::LoadMapRequest;
use crate::ui::connection::ConnectionUiState;
use crate::ui::credits::CreditsUiState;
use crate::ui::state::{
    CvarStore, DownloadOverlayState, ServerBrowserActionEvent, ServerBrowserState, ServerEntry,
    UiOverlays, UiScreen,
};
use crate::ui::vfs_assets::{UiVfsImages, egui_texture, ensure_levelshot_loaded};

pub use filters::{
    BROWSER_TEXT_CVARS, BROWSER_TRI_CVARS, BrowserFilters, BrowserPrefs, BrowserPrefsSync,
    BrowserSource, GAMETYPES, TriFilter, check_icon_path, gametype_short, net_source_cvar,
    net_source_from_cvar, sync_browser_prefs_system, tri_filter_fallback_glyph,
};
pub use lists::{
    BrowserExtras, DEFAULT_SERVER_PORT, MAX_RECENT, RECENT_FILE,
    auto_ping_saved_servers_on_enter_system, auto_refresh_server_browser_on_enter_system,
    browser_list_file, format_server_list, internet_servers_empty, parse_server_address,
    parse_server_list, persist_browser_lists_system, push_recent, should_auto_refresh_master_list,
    sort_rows, track_recent_server_system, visible_rows,
};
pub use main_menu::{ModEntry, PregameMenuState, list_mods, main_menu_profile_label, mod_fs_game};
pub use map_explorer::MapExplorerState;
pub use view::{fit_rect_preserving_aspect, render_server_details};

use download_modal::render_download_modal;
use filters::register_browser_cvars_system;
use main_menu::{render_main_menu, render_pregame_dialogs};
use map_explorer::render_map_explorer_modal;
use view::render_server_browser;

#[cfg(test)]
use lists::{lan_servers_empty, placeholder_entry, read_list, write_list};
#[cfg(test)]
use main_menu::mod_entry_layout_job;

/// Stock ET:Legacy browser filter, checkbox, and mod icons pre-registered for egui rendering.
const BROWSER_ICON_PATHS: &[&str] = &[
    "ui/assets/check",
    "ui/assets/check_no",
    "ui/assets/check_not",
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

/// Fallback MOTD line displayed before a master MOTD reply arrives.
const DEFAULT_MOTD: &str = "Coming soon";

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
    load_map: MessageWriter<'w, LoadMapRequest>,
    pregame: ResMut<'w, PregameMenuState>,
}

/// Registered egui texture handles for the current Server Browser frame.
#[derive(Default)]
pub struct BrowserTextures {
    icons: HashMap<&'static str, egui::TextureId>,
    pub(super) preview_levelshot: Option<(egui::TextureId, egui::Vec2)>,
    preview_map: Option<String>,
    explorer_levelshot: Option<(egui::TextureId, egui::Vec2)>,
    explorer_map: Option<String>,
}

impl BrowserTextures {
    pub(super) fn get(&self, path: &str) -> Option<egui::TextureId> {
        self.icons.get(path).copied()
    }
}

/// Cached filtered & sorted server rows so we don't re-filter, re-sort, and clone every
/// `ServerEntry` on every frame when neither the server list nor filters changed.
#[derive(Default)]
pub struct BrowserRowCache {
    rows: Vec<ServerEntry>,
    valid: bool,
}

impl BrowserRowCache {
    /// Invalidates the cached rows whenever the browser is off-screen or its source data changed.
    ///
    /// Must run on every frame (including while `InGame` / `Connecting` / `MainMenu`) before any
    /// early return so Bevy's per-system change-detection tick never swallows updates to
    /// [`ServerBrowserState`] or [`BrowserExtras`] that happened off the Server Browser screen.
    pub fn sync_validity(
        &mut self,
        current_screen: UiScreen,
        browser_changed: bool,
        extras_changed: bool,
    ) {
        if current_screen != UiScreen::ServerBrowser || browser_changed || extras_changed {
            self.valid = false;
        }
    }
}

fn draw_icon(ui: &mut egui::Ui, tex: egui::TextureId, size: f32) -> egui::Response {
    ui.add(egui::Image::new(egui::load::SizedTexture::new(
        tex,
        egui::vec2(size, size),
    )))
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
    row_cache.sync_validity(current_screen, browser.is_changed(), extras.is_changed());

    // Register egui textures (and lazily load selected map levelshot) before borrowing `ctx_mut()`.
    let mut explorer_levelshot: Option<(egui::TextureId, egui::Vec2)> = None;
    if current_screen == UiScreen::MainMenu && assets.map_explorer.open {
        let vfs = assets.session.as_deref().and_then(|s| s.vfs.as_ref());
        assets.map_explorer.scan_if_needed(vfs);
        let selected_map = assets.map_explorer.selected_map.as_deref();
        let ui_images_changed = assets.ui_images.as_ref().is_some_and(|u| u.is_changed());
        if textures.explorer_map.as_deref() != selected_map || ui_images_changed {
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
        let ui_images_changed = ui_images_res.is_changed();
        if (textures.icons.is_empty() || ui_images_changed) && !ui_images_res.is_empty() {
            textures.icons.clear();
            let ui_images_ref = ui_images_res.as_ref();
            for &path in BROWSER_ICON_PATHS {
                if let Some((tex, _)) = egui_texture(&mut contexts, ui_images_ref, path) {
                    textures.icons.insert(path, tex);
                }
            }
        }

        let selected_map = browser
            .selected
            .and_then(|sel| browser.servers.iter().find(|s| s.address == sel))
            .map(|srv| srv.map_name.as_str())
            .filter(|name| !name.is_empty() && *name != "?");
        if textures.preview_map.as_deref() != selected_map || ui_images_changed {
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
            render_main_menu(
                ctx,
                &cvars,
                credits.as_deref_mut(),
                &mut assets.map_explorer,
                &mut assets.pregame,
                &mut next_screen,
                &mut overlays,
                &mut console_cmds,
            );
            render_pregame_dialogs(ctx, &mut assets.pregame, &mut cvars, &mut app_exit);
            if assets.map_explorer.open {
                render_map_explorer_modal(
                    ctx,
                    &mut assets.map_explorer,
                    explorer_levelshot,
                    &mut assets.load_map,
                    &mut next_screen,
                );
            }
        }
        UiScreen::ServerBrowser => {
            let motd_text = assets.motd.as_deref().and_then(|m| m.text.as_deref());
            if !row_cache.valid {
                row_cache.rows = visible_rows(&browser, &extras);
                row_cache.valid = true;
            }
            let browser_mut = browser.bypass_change_detection();
            let extras_mut = extras.bypass_change_detection();
            let dirty = render_server_browser(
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
            if dirty.browser {
                browser.set_changed();
                row_cache.valid = false;
            }
            if dirty.extras {
                extras.set_changed();
                row_cache.valid = false;
            }
        }
        UiScreen::Downloading => {
            render_download_modal(ctx, &mut next_screen, &mut download, &mut browser_actions);
        }
        UiScreen::Connecting => {}
        UiScreen::FirstLaunchWizard | UiScreen::InGame => {
            if download.active {
                render_download_modal(ctx, &mut next_screen, &mut download, &mut browser_actions);
            }
        }
    }
}

/// Bevy plugin for the extended server browser (#87) and offline Map Explorer (#120).
pub struct BrowserUiPlugin;

impl Plugin for BrowserUiPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<BrowserExtras>()
            .init_resource::<MapExplorerState>()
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

fn close_map_explorer_on_exit_main_menu_system(mut map_explorer: ResMut<MapExplorerState>) {
    map_explorer.close_modal();
}

fn cmd_dispatch_browser(ctx: &mut crate::cmd::CmdContext<'_>, args: &etgold_cvar::CmdArgs) {
    ctx.dispatched.push(args.clone());
}

fn register_browser_commands_system(registry: Option<ResMut<crate::cmd::CommandRegistry>>) {
    if let Some(mut registry) = registry
        && !registry.contains("playonline")
    {
        registry.add(
            "playonline",
            "Opens the Play Online server browser.",
            cmd_dispatch_browser,
        );
    }
}
