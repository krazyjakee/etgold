//! Main Menu, Server Browser, and `.pk3` Autodownload Progress Modal (Issues #18, #87, #114),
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
use etgold_net::{ConnectionState, NetClient, ServerSource, StatusPlayer};

use crate::bridge::ClientGameSession;
use crate::bridge::master::BrowserPingRequest;
use crate::config::ConfigState;
use crate::i18n::tr;
use crate::motd::MotdState;
use crate::profile;
use crate::render::{LoadMapRequest, RenderSettings, VisualPreset};
use crate::ui::connection::{ConnectionDialog, ConnectionUiState, connect_target};
use crate::ui::credits::CreditsUiState;
use crate::ui::state::{
    CvarStore, DownloadOverlayState, GraphicsPreset, GraphicsPresetChangedEvent, ModCompatibility,
    ServerBrowserActionEvent, ServerBrowserState, ServerEntry, ServerSortColumn, UiOverlays,
    UiScreen,
};
use crate::ui::theme::{
    egui_colors, et_button, et_compact_titlebar, et_ingame_frame, et_menu_frame, et_primary_button,
    et_subwindow, et_subwindow_with_header, et_titlebar, label_quake_colored,
    quake_colored_layout_job,
};
use crate::ui::vfs_assets::{UiVfsImages, egui_texture, ensure_levelshot_loaded, mod_icon_path};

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
const DEFAULT_MOTD: &str = "Welcome to ETGold — Protocol 84 / ET:Legacy";

/// Duration after which returning to [`UiScreen::ServerBrowser`] triggers an automatic
/// master-server refresh.
pub const SERVER_LIST_STALE_AFTER: Duration = Duration::from_secs(60);

/// State for the ET:Legacy-styled Offline Map Explorer / Map Picker modal (#120).
#[derive(Resource, Debug, Default)]
pub struct MapExplorerState {
    /// Whether the map picker modal is currently visible on the Main Menu.
    pub open: bool,
    /// All `maps/*.bsp` short names scanned from the mounted VFS.
    pub maps: Vec<String>,
    /// Substring filter for narrowing the map list.
    pub filter: String,
    /// Currently selected map name.
    pub selected_map: Option<String>,
    /// Pointer address of the mounted `Arc<Vfs>` last scanned (triggers rescan on remount).
    scanned_vfs: Option<usize>,
}

impl MapExplorerState {
    /// Opens the Map Explorer modal.
    pub fn open_modal(&mut self) {
        self.open = true;
    }

    /// Closes the Map Explorer modal.
    pub fn close_modal(&mut self) {
        self.open = false;
    }

    /// Populates [`Self::maps`] from a mounted VFS (reusing `vote_menu::map_names_from_paths`)
    /// whenever a new VFS mount is detected.
    pub fn scan_if_needed(&mut self, vfs: Option<&Arc<etgold_vfs::Vfs>>) {
        let Some(vfs) = vfs else {
            self.scanned_vfs = None;
            return;
        };
        let key = Arc::as_ptr(vfs) as usize;
        if self.scanned_vfs == Some(key) {
            return;
        }
        self.scanned_vfs = Some(key);
        let maps = vfs
            .list_files("maps", Some("bsp"))
            .map(|paths| crate::ui::vote_menu::map_names_from_paths(&paths))
            .unwrap_or_default();
        self.set_maps(maps);
    }

    /// Replaces the discovered map list and ensures [`Self::selected_map`] points to a valid
    /// map (preferring `"oasis"` when available, otherwise the first entry).
    pub fn set_maps(&mut self, maps: Vec<String>) {
        self.maps = maps;
        let valid = self
            .selected_map
            .as_deref()
            .is_some_and(|sel| self.maps.iter().any(|m| m == sel));
        if !valid {
            self.selected_map = self
                .maps
                .iter()
                .find(|m| m.eq_ignore_ascii_case("oasis"))
                .cloned()
                .or_else(|| self.maps.first().cloned());
        }
    }

    /// Maps matching [`Self::filter`] (case-insensitive substring match).
    #[must_use]
    pub fn filtered_maps(&self) -> Vec<&str> {
        let needle = self.filter.trim().to_ascii_lowercase();
        self.maps
            .iter()
            .map(String::as_str)
            .filter(|m| needle.is_empty() || m.contains(&needle))
            .collect()
    }

    /// Emits [`LoadMapRequest`] for [`Self::selected_map`], transitions to [`UiScreen::InGame`],
    /// and closes the modal. Returns `true` if a load request was emitted.
    pub fn load_selected(
        &mut self,
        load_map: &mut MessageWriter<LoadMapRequest>,
        next_screen: &mut NextState<UiScreen>,
    ) -> bool {
        let Some(map_name) = self.selected_map.clone().filter(|m| !m.is_empty()) else {
            return false;
        };
        load_map.write(LoadMapRequest::new(map_name));
        next_screen.set(UiScreen::InGame);
        self.open = false;
        true
    }
}

/// Bundled optional VFS, texture, MOTD, and Map Explorer resources for
/// [`render_main_menu_and_browser_system`].
#[derive(SystemParam)]
pub struct BrowserRenderAssets<'w> {
    session: Option<Res<'w, ClientGameSession>>,
    images: Option<ResMut<'w, Assets<Image>>>,
    ui_images: Option<ResMut<'w, UiVfsImages>>,
    motd: Option<Res<'w, MotdState>>,
    map_explorer: ResMut<'w, MapExplorerState>,
    render_settings: Option<ResMut<'w, RenderSettings>>,
    preset_events: MessageWriter<'w, GraphicsPresetChangedEvent>,
    load_map: MessageWriter<'w, LoadMapRequest>,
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

/// Cached filtered & sorted server rows so we don't re-filter, re-sort, and clone every
/// `ServerEntry` on every frame when neither the server list nor filters changed.
#[derive(Default)]
pub struct BrowserRowCache {
    rows: Vec<ServerEntry>,
    valid: bool,
}

#[derive(PartialEq, Eq)]
struct BrowserUiMutationKey {
    filter_compatible_only: bool,
    filter_non_empty: bool,
    filter_not_full: bool,
    filter_favorites_only: bool,
    max_ping_ms: u32,
    search_text: String,
    sort_by: ServerSortColumn,
    sort_ascending: bool,
    selected: Option<SocketAddr>,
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
            filter_non_empty: b.filter_non_empty,
            filter_not_full: b.filter_not_full,
            filter_favorites_only: b.filter_favorites_only,
            max_ping_ms: b.max_ping_ms,
            search_text: b.search_text.clone(),
            sort_by: b.sort_by,
            sort_ascending: b.sort_ascending,
            selected: b.selected,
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
                &mut next_screen,
                &mut overlays,
                &mut app_exit,
                &mut console_cmds,
            );
            if assets.map_explorer.open {
                render_map_explorer_modal(
                    ctx,
                    &mut assets.map_explorer,
                    explorer_levelshot,
                    assets.render_settings.as_deref_mut(),
                    &mut cvars,
                    &mut assets.preset_events,
                    &mut assets.load_map,
                    &mut next_screen,
                );
            }
        }
        UiScreen::ServerBrowser => {
            let motd_text = assets.motd.as_deref().and_then(|m| m.text.as_deref());
            if !row_cache.valid || browser.is_changed() || extras.is_changed() {
                row_cache.rows = visible_rows(&browser, &extras);
                row_cache.valid = true;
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
                row_cache.valid = false;
            }
            if extras_changed {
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

/// Returns the active profile label displayed under the Main Menu `WELCOME` header, if any.
///
/// Never displays the synthetic `"default"` fallback profile name: when `cl_profile` is unset
/// (such as while initial profile setup is pending) returns `None`, and if `cl_profile` is the
/// fallback `"default"` returns the active player `name` (default `"ETPlayer"`).
#[must_use]
pub fn main_menu_profile_label(cvars: &etgold_cvar::CvarRegistry) -> Option<String> {
    let active = cvars
        .get_str("cl_profile")
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    if active.eq_ignore_ascii_case(profile::FALLBACK_PROFILE) {
        return cvars
            .get_str("name")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
    }
    Some(active.to_owned())
}

#[allow(clippy::too_many_arguments)]
fn render_main_menu(
    ctx: &egui::Context,
    cvars: &CvarStore,
    mut credits: Option<&mut CreditsUiState>,
    map_explorer: &mut MapExplorerState,
    next_screen: &mut NextState<UiScreen>,
    overlays: &mut UiOverlays,
    app_exit: &mut MessageWriter<AppExit>,
    console_cmds: &mut MessageWriter<crate::input::ConsoleCommandEvent>,
) {
    let profile_label = main_menu_profile_label(&cvars.0);

    egui::Window::new("etgold_main_menu")
        .id(egui::Id::new("etgold_main_menu"))
        .anchor(egui::Align2::LEFT_TOP, egui::vec2(16.0, 16.0))
        .collapsible(false)
        .resizable(false)
        .title_bar(false)
        .frame(et_menu_frame())
        .default_width(192.0)
        .min_width(192.0)
        .max_width(192.0)
        .show(ctx, |ui| {
            et_compact_titlebar(ui, &tr("WELCOME"), |_| {});
            if let Some(label) = profile_label.as_deref() {
                ui.add_space(4.0);
                ui.vertical_centered(|ui| {
                    ui.label(quake_colored_layout_job(
                        label,
                        egui::FontId::proportional(12.5),
                        egui_colors::ACCENT_GOLD,
                    ));
                });
            }
            ui.add_space(5.0);

            let btn_size = egui::vec2(ui.available_width().max(168.0), 23.0);
            if et_primary_button(ui, &tr("PLAY"), btn_size).clicked() {
                next_screen.set(UiScreen::ServerBrowser);
            }
            ui.add_space(3.0);
            if et_button(ui, &tr("EXPLORE MAP"), btn_size).clicked() {
                map_explorer.open_modal();
            }
            ui.add_space(3.0);
            if et_button(ui, &tr("REPLAYS"), btn_size).clicked() {
                console_cmds.write(crate::input::ConsoleCommandEvent("demobrowser".to_owned()));
            }
            ui.add_space(3.0);
            if et_button(ui, &tr("OPTIONS"), btn_size).clicked() {
                overlays.show_settings = true;
            }
            ui.add_space(3.0);
            if et_button(ui, &tr("PROFILE"), btn_size).clicked() {
                console_cmds.write(crate::input::ConsoleCommandEvent("profiles".to_owned()));
            }
            ui.add_space(3.0);
            if et_button(ui, &tr("CREDITS"), btn_size).clicked()
                && let Some(credits) = credits.as_mut()
            {
                credits.show_credits = !credits.show_credits;
            }
            ui.add_space(7.0);
            if et_button(ui, &tr("EXIT"), btn_size).clicked() {
                app_exit.write(AppExit::Success);
            }
        });

    // Classic ET:Legacy bottom-left crimson version string (`^1` look), cleanly below `logo_sd`.
    egui::Area::new(egui::Id::new("etgold_version_label"))
        .anchor(egui::Align2::LEFT_BOTTOM, egui::vec2(16.0, -4.0))
        .interactable(false)
        .show(ctx, |ui| {
            ui.add(
                egui::Label::new(
                    egui::RichText::new(format!("ETGold {}", env!("CARGO_PKG_VERSION")))
                        .size(12.0)
                        .strong()
                        .color(egui_colors::ACCENT_CRIMSON),
                )
                .extend(),
            );
        });
}

/// Renders the ET:Legacy-styled Offline Map Explorer / Map Picker modal (#120).
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn render_map_explorer_modal(
    ctx: &egui::Context,
    map_explorer: &mut MapExplorerState,
    levelshot: Option<(egui::TextureId, egui::Vec2)>,
    render_settings: Option<&mut RenderSettings>,
    cvars: &mut CvarStore,
    preset_events: &mut MessageWriter<GraphicsPresetChangedEvent>,
    load_map: &mut MessageWriter<LoadMapRequest>,
    next_screen: &mut NextState<UiScreen>,
) {
    let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let mut trigger_load = map_explorer.selected_map.is_some()
        && ctx.input(|i| i.key_pressed(egui::Key::Enter))
        && !ctx.egui_wants_keyboard_input();
    let mut chosen_preset: Option<(VisualPreset, GraphicsPreset)> = None;

    let active_preset = render_settings
        .as_ref()
        .map_or(VisualPreset::Enhanced, |s| s.preset);
    let viewport_w = ctx.content_rect().width();
    let win_w = (viewport_w - 24.0).clamp(440.0, 660.0);
    let filtered: Vec<String> = map_explorer
        .filtered_maps()
        .into_iter()
        .map(str::to_owned)
        .collect();

    egui::Window::new("etgold_map_explorer_modal")
        .id(egui::Id::new("etgold_map_explorer_modal"))
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .title_bar(false)
        .frame(et_ingame_frame())
        .default_width(win_w)
        .min_width(win_w)
        .max_width(win_w)
        .show(ctx, |ui| {
            et_titlebar(ui, &tr("EXPLORE MAP"), |ui| {
                if et_button(ui, "X", egui::vec2(22.0, 18.0)).clicked() {
                    close = true;
                }
            });
            ui.add_space(6.0);

            let total_w = ui.available_width();
            let gap = 8.0;
            let left_w = ((total_w - gap) * 0.40).clamp(170.0, 250.0);
            let right_w = (total_w - gap - left_w).max(200.0);

            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;

                // Left column: VFS map list + filter
                ui.allocate_ui_with_layout(
                    egui::vec2(left_w, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_width(left_w);
                        let count_badge =
                            format!("{} / {}", filtered.len(), map_explorer.maps.len());
                        et_subwindow_with_header(
                            ui,
                            &tr("MAPS"),
                            |ui| {
                                ui.label(
                                    egui::RichText::new(&count_badge)
                                        .size(10.5)
                                        .monospace()
                                        .color(egui_colors::ET_TEXT_BUTTON),
                                );
                            },
                            |ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut map_explorer.filter)
                                        .desired_width(ui.available_width())
                                        .hint_text("filter maps..."),
                                );
                                ui.add_space(4.0);
                                egui::ScrollArea::vertical()
                                    .id_salt("map_explorer_list")
                                    .min_scrolled_height(248.0)
                                    .max_height(248.0)
                                    .auto_shrink([false, false])
                                    .show(ui, |ui| {
                                        if map_explorer.maps.is_empty() {
                                            ui.label(
                                                egui::RichText::new(tr(
                                                    "No maps found in mounted ET data.",
                                                ))
                                                .size(11.5)
                                                .color(egui_colors::TEXT_MUTED),
                                            );
                                        } else if filtered.is_empty() {
                                            ui.label(
                                                egui::RichText::new(tr(
                                                    "No maps match the filter.",
                                                ))
                                                .size(11.5)
                                                .color(egui_colors::TEXT_MUTED),
                                            );
                                        }
                                        for map in &filtered {
                                            let selected = map_explorer.selected_map.as_deref()
                                                == Some(map.as_str());
                                            let resp = ui.selectable_label(
                                                selected,
                                                egui::RichText::new(map).monospace().size(12.0),
                                            );
                                            if resp.clicked() {
                                                map_explorer.selected_map = Some(map.clone());
                                            }
                                            if resp.double_clicked() {
                                                map_explorer.selected_map = Some(map.clone());
                                                trigger_load = true;
                                            }
                                        }
                                    });
                            },
                        );
                    },
                );

                ui.add_space(gap);

                // Right column: Levelshot preview + visual preset selector
                ui.allocate_ui_with_layout(
                    egui::vec2(right_w, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_width(right_w);
                        et_subwindow(ui, &tr("MAP PREVIEW"), |ui| {
                            let preview_w = ui.available_width().max(160.0);
                            let preview_h = (preview_w * 0.56).clamp(132.0, 196.0);
                            let (rect, _) = ui.allocate_exact_size(
                                egui::vec2(preview_w, preview_h),
                                egui::Sense::hover(),
                            );
                            ui.painter().rect_filled(
                                rect,
                                egui::CornerRadius::ZERO,
                                egui_colors::BG_DARK,
                            );
                            if let Some((tex_id, nat_size)) = levelshot {
                                let dst = fit_rect_preserving_aspect(rect.shrink(1.0), nat_size);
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
                                let label = map_explorer
                                    .selected_map
                                    .as_deref()
                                    .unwrap_or("NO LEVELSHOT");
                                ui.painter().text(
                                    rect.center(),
                                    egui::Align2::CENTER_CENTER,
                                    label,
                                    egui::FontId::monospace(13.0),
                                    egui_colors::TEXT_MUTED,
                                );
                            }
                            ui.painter().rect_stroke(
                                rect,
                                egui::CornerRadius::ZERO,
                                egui::Stroke::new(1.0, egui_colors::ET_BORDER),
                                egui::StrokeKind::Inside,
                            );
                            ui.add_space(4.0);
                            if let Some(map) = map_explorer.selected_map.as_deref() {
                                ui.label(
                                    egui::RichText::new(format!("maps/{map}.bsp"))
                                        .monospace()
                                        .size(11.5)
                                        .color(egui_colors::TEXT_PARCHMENT),
                                );
                            } else {
                                ui.label(
                                    egui::RichText::new(tr("Select a map to explore offline"))
                                        .size(11.5)
                                        .color(egui_colors::TEXT_MUTED),
                                );
                            }
                        });

                        ui.add_space(6.0);

                        et_subwindow(ui, &tr("VISUAL PRESET"), |ui| {
                            let btn_gap = 4.0;
                            let btn_w = ((ui.available_width() - 2.0 * btn_gap) / 3.0).max(60.0);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = btn_gap;
                                for (vp, gp) in [
                                    (VisualPreset::Classic, GraphicsPreset::CompetitiveClassic),
                                    (VisualPreset::Enhanced, GraphicsPreset::Enhanced),
                                    (VisualPreset::Ultra, GraphicsPreset::Ultra),
                                ] {
                                    let size = egui::vec2(btn_w, 22.0);
                                    let resp = if active_preset == vp {
                                        et_primary_button(ui, vp.label(), size)
                                    } else {
                                        et_button(ui, vp.label(), size)
                                    };
                                    if resp.clicked() && active_preset != vp {
                                        chosen_preset = Some((vp, gp));
                                    }
                                }
                            });
                            ui.add_space(3.0);
                            let desc = match active_preset {
                                VisualPreset::Classic => {
                                    "Faithful W:ET SDR baked lightmaps and classic water."
                                }
                                VisualPreset::Enhanced => {
                                    "Balanced HDR, ACES tonemapping, Bloom, 4x MSAA, 2K shadows."
                                }
                                VisualPreset::Ultra => {
                                    "Maximum fidelity HDR, SSAO, Bloom, 4K CSM shadows."
                                }
                            };
                            ui.label(
                                egui::RichText::new(desc)
                                    .size(11.0)
                                    .color(egui_colors::TEXT_MUTED),
                            );
                        });
                    },
                );
            });

            ui.add_space(8.0);
            let btn_gap = 6.0;
            let btn_w = ((ui.available_width() - btn_gap) / 2.0).max(110.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = btn_gap;
                if et_button(ui, &tr("CANCEL"), egui::vec2(btn_w, 26.0)).clicked() {
                    close = true;
                }
                let can_load = map_explorer.selected_map.is_some();
                let load_clicked = ui
                    .add_enabled_ui(can_load, |ui| {
                        et_primary_button(ui, &tr("LOAD MAP"), egui::vec2(btn_w, 26.0))
                    })
                    .inner
                    .clicked();
                if load_clicked && can_load {
                    trigger_load = true;
                }
            });
        });

    if let Some((vp, gp)) = chosen_preset {
        if let Some(settings) = render_settings {
            settings.set_preset(vp);
        }
        let _ = cvars.0.set("r_visualPreset", gp.cvar_value());
        preset_events.write(GraphicsPresetChangedEvent(gp));
    }

    if trigger_load {
        map_explorer.load_selected(load_map, next_screen);
    } else if close {
        map_explorer.close_modal();
    }
}

// ---------------------------------------------------------------------------------------------
// Server browser (#87): source tabs, persisted favourites / recents, details pane, ET:Legacy
// filters (`ui_netSource`, `ui_joinGameType`, `ui_browserShow*` from `src/ui/ui_main.c`).
// ---------------------------------------------------------------------------------------------

/// Per-profile recent servers file (next to [`crate::profile::FAVOURITES_FILE`]).
pub const RECENT_FILE: &str = "recentservers.dat";
/// Number of recent servers kept.
pub const MAX_RECENT: usize = 32;
/// Default server port used when an address is typed without one.
pub const DEFAULT_SERVER_PORT: u16 = 27960;

/// Server browser source tab (`ui_netSource`: `AS_LOCAL`, `AS_GLOBAL`, `AS_FAVORITES`, recent).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BrowserSource {
    /// Master server list.
    #[default]
    Internet,
    /// LAN broadcast discovery.
    Lan,
    /// Bookmarked servers.
    Favourites,
    /// Recently joined servers.
    Recent,
}

impl BrowserSource {
    /// Tab label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Internet => "Internet",
            Self::Lan => "LAN",
            Self::Favourites => "Favourites",
            Self::Recent => "Recent",
        }
    }
}

/// ET:Legacy tri-state browser filter (`0` = any, `1` = only with, `2` = only without).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TriFilter {
    /// Do not filter.
    #[default]
    Any,
    /// Show only servers where the setting is on.
    With,
    /// Show only servers where the setting is off.
    Without,
}

impl TriFilter {
    /// Whether a server whose setting is `flag` passes.
    #[must_use]
    pub const fn passes(self, flag: bool) -> bool {
        match self {
            Self::Any => true,
            Self::With => flag,
            Self::Without => !flag,
        }
    }

    /// Next state when the filter button is clicked.
    #[must_use]
    pub const fn cycle(self) -> Self {
        match self {
            Self::Any => Self::With,
            Self::With => Self::Without,
            Self::Without => Self::Any,
        }
    }

    const fn suffix(self) -> &'static str {
        match self {
            Self::Any => ": any",
            Self::With => ": yes",
            Self::Without => ": no",
        }
    }
}

/// Stock ET:Legacy tri-state checkbox icon (`ui/assets/check*`) for a [`TriFilter`].
#[must_use]
pub const fn check_icon_path(filter: TriFilter) -> &'static str {
    match filter {
        TriFilter::Any => "ui/assets/check_no",
        TriFilter::With => "ui/assets/check",
        TriFilter::Without => "ui/assets/check_not",
    }
}

/// Text fallback indicator for a [`TriFilter`] when stock VFS checkbox icons are unavailable.
#[must_use]
pub const fn tri_filter_fallback_glyph(filter: TriFilter) -> &'static str {
    match filter {
        TriFilter::Any => "[ ]",
        TriFilter::With => "[✔]",
        TriFilter::Without => "[✖]",
    }
}

/// ET gametypes (`gametype_t`), index = `g_gametype` value.
pub const GAMETYPES: &[(&str, &str)] = &[
    ("Single Player", "SP"),
    ("Cooperative", "COOP"),
    ("Objective", "OBJ"),
    ("Stopwatch", "SW"),
    ("Campaign", "CMP"),
    ("Last Man Standing", "LMS"),
    ("Map Voting", "MV"),
];

/// Short gametype column label for a `gametype` info value.
#[must_use]
pub fn gametype_short(gametype: Option<i32>) -> &'static str {
    gametype
        .and_then(|g| usize::try_from(g).ok())
        .and_then(|g| GAMETYPES.get(g))
        .map_or("?", |(_, short)| *short)
}

/// Extra ET:Legacy browser filters applied on top of [`ServerBrowserState`]'s base filters.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BrowserFilters {
    /// `ui_joinGameType` (`None` = all).
    pub gametype: Option<i32>,
    /// `ui_browserShowHumans`: `With` hides servers with no humans (bot-filled / empty).
    pub humans: TriFilter,
    /// `ui_browserShowPasswordProtected`.
    pub password: TriFilter,
    /// `ui_browserShowFriendlyFire`.
    pub friendly_fire: TriFilter,
    /// `ui_browserShowAntilag`.
    pub antilag: TriFilter,
    /// `ui_browserShowMaxlives`.
    pub maxlives: TriFilter,
    /// `ui_browserShowWeaponsRestricted` (`weaprestrict != 100`).
    pub weapons_restricted: TriFilter,
    /// `ui_browserShowTeamBalanced`.
    pub balanced_teams: TriFilter,
    /// Comma-separated map substrings; a server must match one (empty = all).
    pub map_include: String,
    /// Comma-separated map substrings; matching servers are hidden.
    pub map_exclude: String,
    /// Comma-separated server-name substrings; a server must match one (empty = all).
    pub name_include: String,
    /// Comma-separated server-name substrings; matching servers are hidden.
    pub name_exclude: String,
}

fn info_flag(info: Option<&InfoString>, key: &str) -> bool {
    info.and_then(|i| i.get(key))
        .and_then(|v| v.trim().parse::<i32>().ok())
        .is_some_and(|v| v != 0)
}

fn split_terms(list: &str) -> impl Iterator<Item = String> + '_ {
    list.split(',')
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty())
}

fn matches_include_exclude(value: &str, include: &str, exclude: &str) -> bool {
    let value = value.to_ascii_lowercase();
    let mut includes = split_terms(include).peekable();
    if includes.peek().is_some() && !includes.any(|t| value.contains(&t)) {
        return false;
    }
    !split_terms(exclude).any(|t| value.contains(&t))
}

impl BrowserFilters {
    /// Whether `entry` (with its `getinfo` reply `info`, if any) passes every filter.
    #[must_use]
    pub fn passes(&self, entry: &ServerEntry, info: Option<&InfoString>) -> bool {
        if let Some(gt) = self.gametype {
            let server_gt = info
                .and_then(|i| i.get("gametype"))
                .and_then(|v| v.trim().parse::<i32>().ok());
            if server_gt != Some(gt) {
                return false;
            }
        }
        let weaprestrict = info
            .and_then(|i| i.get("weaprestrict"))
            .and_then(|v| v.trim().parse::<i32>().ok())
            .unwrap_or(100);
        self.humans.passes(entry.human_players > 0)
            && self.password.passes(entry.needs_password)
            && self.friendly_fire.passes(info_flag(info, "friendlyFire"))
            && self.antilag.passes(info_flag(info, "g_antilag"))
            && self.maxlives.passes(info_flag(info, "maxlives"))
            && self.weapons_restricted.passes(weaprestrict != 100)
            && self.balanced_teams.passes(info_flag(info, "balancedteams"))
            && matches_include_exclude(&entry.map_name, &self.map_include, &self.map_exclude)
            && matches_include_exclude(
                &strip_colors(&entry.hostname),
                &self.name_include,
                &self.name_exclude,
            )
    }
}

/// Parses an `ip[:port]` typed by the player (`DEFAULT_SERVER_PORT` when omitted).
#[must_use]
pub fn parse_server_address(text: &str) -> Option<SocketAddr> {
    let text = text.trim();
    let text = text
        .strip_prefix("et://")
        .unwrap_or(text)
        .trim_end_matches('/');
    if let Ok(addr) = text.parse::<SocketAddr>() {
        return Some(addr);
    }
    let ip = text.trim_start_matches('[').trim_end_matches(']');
    ip.parse::<IpAddr>()
        .ok()
        .map(|ip| SocketAddr::new(ip, DEFAULT_SERVER_PORT))
}

/// Parses a favourites / recent servers file: one `address [hostname]` per line.
#[must_use]
pub fn parse_server_list(text: &str) -> Vec<(SocketAddr, String)> {
    let mut out: Vec<(SocketAddr, String)> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("//") || line.starts_with('#') {
            continue;
        }
        let (addr, name) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        if let Some(addr) = parse_server_address(addr)
            && !out.iter().any(|(a, _)| *a == addr)
        {
            out.push((addr, name.trim().to_owned()));
        }
    }
    out
}

/// Serializes a server list for [`parse_server_list`].
#[must_use]
pub fn format_server_list(entries: &[(SocketAddr, String)]) -> String {
    let mut out = String::from("// ETGold server list: <address> <hostname>\n");
    for (addr, name) in entries {
        let name = name.replace(['\n', '\r'], " ");
        if name.trim().is_empty() {
            out.push_str(&format!("{addr}\n"));
        } else {
            out.push_str(&format!("{addr} {}\n", name.trim()));
        }
    }
    out
}

/// Moves `addr` to the front of the recent list (deduplicated, capped at [`MAX_RECENT`]).
pub fn push_recent(recent: &mut Vec<(SocketAddr, String)>, addr: SocketAddr, name: &str) {
    let previous = recent
        .iter()
        .position(|(a, _)| *a == addr)
        .map(|i| recent.remove(i).1);
    let name = if name.trim().is_empty() {
        previous.unwrap_or_default()
    } else {
        name.to_owned()
    };
    recent.insert(0, (addr, name));
    recent.truncate(MAX_RECENT);
}

/// Browser state not held by [`ServerBrowserState`]: tabs, ET:Legacy filters, per-server info
/// and the persisted favourites / recents.
#[derive(Resource, Debug, Default)]
pub struct BrowserExtras {
    /// Active source tab.
    pub source: BrowserSource,
    /// ET:Legacy filters.
    pub filters: BrowserFilters,
    /// Whether the advanced filter panel is expanded.
    pub show_filters: bool,
    /// Latest `getinfo` reply per server.
    pub infos: HashMap<SocketAddr, InfoString>,
    /// Latest `getstatus` serverinfo per server.
    pub status_infos: HashMap<SocketAddr, InfoString>,
    /// Where each row came from (master, LAN, manual ping).
    pub row_sources: HashMap<SocketAddr, ServerSource>,
    /// Recently joined servers, newest first.
    pub recent: Vec<(SocketAddr, String)>,
    /// Last known hostname of favourites (shown before they answer).
    pub favourite_names: HashMap<SocketAddr, String>,
    /// When the last refresh finished.
    pub last_refresh: Option<Instant>,
    /// "Add favourite" address input.
    pub add_favourite_input: String,
    /// Feedback for the add-favourite field.
    pub add_favourite_status: String,
    /// Whether the "Connect to IP" modal window is open.
    pub show_connect_to_ip: bool,
    /// Whether the "Server Info" modal window is open.
    pub show_server_info: bool,
    persisted: Option<PersistedLists>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PersistedLists {
    favourites_path: PathBuf,
    recent_path: PathBuf,
    favourites: Vec<(SocketAddr, String)>,
    recent: Vec<(SocketAddr, String)>,
}

impl BrowserExtras {
    /// Toggles the "Connect to IP" modal, closing "Server Info" if opening.
    pub fn toggle_connect_to_ip(&mut self) {
        self.show_connect_to_ip = !self.show_connect_to_ip;
        if self.show_connect_to_ip {
            self.show_server_info = false;
        }
    }

    /// Toggles the "Server Info" modal, closing "Connect to IP" if opening.
    pub fn toggle_server_info(&mut self) {
        self.show_server_info = !self.show_server_info;
        if self.show_server_info {
            self.show_connect_to_ip = false;
        }
    }

    /// Closes both browser modal drawers.
    pub fn close_modals(&mut self) {
        self.show_connect_to_ip = false;
        self.show_server_info = false;
    }

    /// Display name of a favourite / recent server without a live row.
    #[must_use]
    pub fn known_name(&self, addr: SocketAddr) -> Option<&str> {
        self.favourite_names
            .get(&addr)
            .map(String::as_str)
            .or_else(|| {
                self.recent
                    .iter()
                    .find(|(a, _)| *a == addr)
                    .map(|(_, n)| n.as_str())
            })
            .filter(|n| !n.is_empty())
    }

    fn favourites_snapshot(&self, browser: &ServerBrowserState) -> Vec<(SocketAddr, String)> {
        let mut favs: Vec<(SocketAddr, String)> = browser
            .favorites
            .iter()
            .map(|&addr| {
                let name = browser
                    .servers
                    .iter()
                    .find(|s| s.address == addr)
                    .map(|s| s.hostname.clone())
                    .or_else(|| self.favourite_names.get(&addr).cloned())
                    .unwrap_or_default();
                (addr, name)
            })
            .collect();
        favs.sort_by_key(|(a, _)| a.to_string());
        favs
    }
}

/// Bevy plugin for the extended server browser (#87) and offline Map Explorer (#120).
pub struct BrowserUiPlugin;

impl Plugin for BrowserUiPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<BrowserExtras>()
            .init_resource::<MapExplorerState>()
            .add_message::<BrowserPingRequest>()
            .add_systems(Startup, register_browser_commands_system)
            .add_systems(
                OnEnter(UiScreen::ServerBrowser),
                auto_refresh_server_browser_on_enter_system,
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
                )
                    .chain(),
            );
    }
}

/// Returns `true` when entering [`UiScreen::ServerBrowser`] should automatically request a
/// fresh master server list (Internet tab and either empty or older than
/// [`SERVER_LIST_STALE_AFTER`]).
#[must_use]
pub fn should_auto_refresh_master_list(
    source: BrowserSource,
    servers_empty: bool,
    elapsed_since_refresh: Option<Duration>,
) -> bool {
    if source != BrowserSource::Internet {
        return false;
    }
    servers_empty || elapsed_since_refresh.is_some_and(|d| d >= SERVER_LIST_STALE_AFTER)
}

/// `OnEnter(UiScreen::ServerBrowser)`: automatically triggers a master server list refresh when
/// the server list is empty or stale so clicking `PLAY` never opens an empty browser (#120).
pub fn auto_refresh_server_browser_on_enter_system(
    mut browser: ResMut<ServerBrowserState>,
    extras: Res<BrowserExtras>,
    mut actions: MessageWriter<ServerBrowserActionEvent>,
) {
    if should_auto_refresh_master_list(
        extras.source,
        browser.servers.is_empty(),
        extras.last_refresh.map(|at| at.elapsed()),
    ) {
        browser.status_message = "Querying Protocol 84 master servers...".to_owned();
        actions.write(ServerBrowserActionEvent::RefreshMasterList);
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

fn read_list(path: &Path) -> Vec<(SocketAddr, String)> {
    std::fs::read_to_string(path)
        .map(|t| parse_server_list(&t))
        .unwrap_or_default()
}

fn write_list(path: &Path, entries: &[(SocketAddr, String)]) {
    if let Some(dir) = path.parent()
        && let Err(err) = std::fs::create_dir_all(dir)
    {
        warn!(path = %dir.display(), %err, "cannot create profile folder");
        return;
    }
    if let Err(err) = std::fs::write(path, format_server_list(entries)) {
        warn!(path = %path.display(), %err, "cannot write server list");
    }
}

/// `Update`: loads the active profile's favourites / recents once the configs have run, and
/// writes them back whenever they change.
pub fn persist_browser_lists_system(
    cvars: Res<CvarStore>,
    config: Option<Res<ConfigState>>,
    mut browser: ResMut<ServerBrowserState>,
    mut extras: ResMut<BrowserExtras>,
) {
    if !config.is_some_and(|c| c.is_loaded()) {
        return;
    }
    let (Some(favourites_path), Some(recent_path)) = (
        profile::active_profile_file(&cvars.0, profile::FAVOURITES_FILE),
        profile::active_profile_file(&cvars.0, RECENT_FILE),
    ) else {
        return;
    };

    let stale = extras
        .persisted
        .as_ref()
        .is_none_or(|p| p.favourites_path != favourites_path || p.recent_path != recent_path);
    if stale {
        let favourites = read_list(&favourites_path);
        let recent = read_list(&recent_path);
        browser.favorites = favourites.iter().map(|(a, _)| *a).collect();
        extras.favourite_names = favourites
            .iter()
            .filter(|(_, n)| !n.is_empty())
            .cloned()
            .collect();
        extras.recent = recent;
        let favourites = extras.favourites_snapshot(&browser);
        let recent = extras.recent.clone();
        extras.persisted = Some(PersistedLists {
            favourites_path,
            recent_path,
            favourites,
            recent,
        });
        return;
    }

    if !browser.is_changed() && !extras.is_changed() {
        return;
    }
    let favourites = extras.favourites_snapshot(&browser);
    let recent = extras.recent.clone();
    let Some(saved) = extras.persisted.clone() else {
        return;
    };
    // Only addresses (and names of favourites) matter; ignore hostname churn of live rows.
    let fav_changed = saved
        .favourites
        .iter()
        .map(|(a, _)| a)
        .ne(favourites.iter().map(|(a, _)| a));
    if fav_changed {
        write_list(&favourites_path, &favourites);
    }
    if saved.recent != recent {
        write_list(&recent_path, &recent);
    }
    if fav_changed || saved.recent != recent {
        for (addr, name) in &favourites {
            if !name.is_empty() {
                extras.favourite_names.insert(*addr, name.clone());
            }
        }
        extras.persisted = Some(PersistedLists {
            favourites_path,
            recent_path,
            favourites,
            recent,
        });
    }
}

/// `Update`: records the server the client finished joining in the recent list.
pub fn track_recent_server_system(
    session: Option<Res<ClientGameSession>>,
    browser: Res<ServerBrowserState>,
    mut extras: ResMut<BrowserExtras>,
    mut last: Local<Option<SocketAddr>>,
) {
    let active = session.as_deref().and_then(|s| {
        s.net
            .as_ref()
            .filter(|n| n.state() == ConnectionState::Active)
            .and_then(NetClient::server_addr)
            .map(|addr| (addr, s.cgame.state.match_info.hostname.clone()))
    });
    match active {
        Some((addr, hostname)) if *last != Some(addr) => {
            *last = Some(addr);
            let name = if hostname.is_empty() {
                browser
                    .servers
                    .iter()
                    .find(|s| s.address == addr)
                    .map(|s| s.hostname.clone())
                    .unwrap_or_default()
            } else {
                hostname
            };
            push_recent(&mut extras.recent, addr, &name);
        }
        Some(_) => {}
        None => *last = None,
    }
}

fn placeholder_entry(addr: SocketAddr, name: Option<&str>) -> ServerEntry {
    ServerEntry {
        address: addr,
        hostname: name.map_or_else(|| addr.to_string(), str::to_owned),
        map_name: "?".to_owned(),
        fs_game: String::new(),
        human_players: 0,
        bot_players: 0,
        max_players: 0,
        ping_ms: crate::bridge::master::UNREACHABLE_PING_MS,
        pure: false,
        needs_password: false,
        compatibility: ModCompatibility::Compatible,
    }
}

/// Rows shown for the active tab, after every filter and the active sort.
#[must_use]
pub fn visible_rows(browser: &ServerBrowserState, extras: &BrowserExtras) -> Vec<ServerEntry> {
    match extras.source {
        BrowserSource::Internet | BrowserSource::Lan => {
            let want_lan = extras.source == BrowserSource::Lan;
            browser
                .filtered_and_sorted()
                .into_iter()
                .filter(|s| {
                    let lan = extras.row_sources.get(&s.address) == Some(&ServerSource::Lan);
                    let manual = extras.row_sources.get(&s.address) == Some(&ServerSource::Manual);
                    (lan == want_lan) && !manual
                })
                .filter(|s| extras.filters.passes(s, extras.infos.get(&s.address)))
                .cloned()
                .collect()
        }
        BrowserSource::Favourites | BrowserSource::Recent => {
            let addrs: Vec<SocketAddr> = if extras.source == BrowserSource::Favourites {
                let mut favs: Vec<SocketAddr> = browser.favorites.iter().copied().collect();
                favs.sort_by_key(ToString::to_string);
                favs
            } else {
                extras.recent.iter().map(|(a, _)| *a).collect()
            };
            let needle = browser.search_text.trim().to_ascii_lowercase();
            addrs
                .into_iter()
                .map(|addr| {
                    browser
                        .servers
                        .iter()
                        .find(|s| s.address == addr)
                        .cloned()
                        .unwrap_or_else(|| placeholder_entry(addr, extras.known_name(addr)))
                })
                .filter(|s| {
                    needle.is_empty()
                        || strip_colors(&s.hostname)
                            .to_ascii_lowercase()
                            .contains(&needle)
                        || s.map_name.to_ascii_lowercase().contains(&needle)
                })
                .collect()
        }
    }
}

fn format_ago(since: Instant) -> String {
    let secs = since.elapsed().as_secs();
    if secs < 60 {
        format!("{secs}s ago")
    } else if secs < 3600 {
        format!("{}m {:02}s ago", secs / 60, secs % 60)
    } else {
        format!("{}h {:02}m ago", secs / 3600, (secs / 60) % 60)
    }
}

/// Player list + serverinfo key/values, shared by the browser details pane and the in-game
/// server info window (#88).
pub fn render_server_details(
    ui: &mut egui::Ui,
    id: &str,
    players: &[StatusPlayer],
    info: Option<&InfoString>,
) {
    ui.columns(2, |cols| {
        cols[0].label(
            egui::RichText::new(format!("PLAYERS ({})", players.len()))
                .strong()
                .color(egui_colors::ACCENT_GOLD),
        );
        if players.is_empty() {
            cols[0].label(egui::RichText::new("No players.").color(egui_colors::TEXT_MUTED));
        } else {
            let mut sorted: Vec<&StatusPlayer> = players.iter().collect();
            sorted.sort_by_key(|p| std::cmp::Reverse(p.score));
            egui::ScrollArea::vertical()
                .id_salt(format!("{id}_players"))
                .max_height(170.0)
                .show(&mut cols[0], |ui| {
                    egui::Grid::new(format!("{id}_players_grid"))
                        .num_columns(3)
                        .striped(true)
                        .show(ui, |ui| {
                            ui.label(egui::RichText::new("NAME").color(egui_colors::TEXT_MUTED));
                            ui.label(egui::RichText::new("SCORE").color(egui_colors::TEXT_MUTED));
                            ui.label(egui::RichText::new("PING").color(egui_colors::TEXT_MUTED));
                            ui.end_row();
                            for p in sorted {
                                label_quake_colored(ui, &p.name);
                                ui.label(egui::RichText::new(p.score.to_string()).monospace());
                                let ping = if p.ping == 0 {
                                    "BOT".to_owned()
                                } else {
                                    format!("{} ms", p.ping)
                                };
                                ui.label(egui::RichText::new(ping).monospace());
                                ui.end_row();
                            }
                        });
                });
        }

        cols[1].label(
            egui::RichText::new("SERVER INFO")
                .strong()
                .color(egui_colors::ACCENT_GOLD),
        );
        match info.filter(|i| !i.is_empty()) {
            None => {
                cols[1].label(
                    egui::RichText::new("Waiting for reply...").color(egui_colors::TEXT_MUTED),
                );
            }
            Some(info) => {
                let mut pairs: Vec<(&str, &str)> = info.iter().collect();
                pairs.sort_by_key(|(k, _)| k.to_ascii_lowercase());
                egui::ScrollArea::vertical()
                    .id_salt(format!("{id}_info"))
                    .max_height(170.0)
                    .show(&mut cols[1], |ui| {
                        egui::Grid::new(format!("{id}_info_grid"))
                            .num_columns(2)
                            .striped(true)
                            .show(ui, |ui| {
                                for (k, v) in pairs {
                                    ui.label(
                                        egui::RichText::new(k)
                                            .monospace()
                                            .color(egui_colors::TEXT_MUTED),
                                    );
                                    label_quake_colored(ui, v);
                                    ui.end_row();
                                }
                            });
                    });
            }
        }
    });
}

fn tri_filter_row(
    ui: &mut egui::Ui,
    textures: &BrowserTextures,
    icon_path: &'static str,
    label: &str,
    value: &mut TriFilter,
) {
    let tooltip = format!(
        "{label}{} — click to cycle: any / only with / only without",
        value.suffix()
    );
    let mut clicked = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        if let Some(tex) = textures.get(icon_path)
            && draw_icon(ui, tex, 14.0)
                .interact(egui::Sense::click())
                .on_hover_text(&tooltip)
                .clicked()
        {
            clicked = true;
        }
        let check_path = check_icon_path(*value);
        if let Some(tex) = textures.get(check_path) {
            if draw_icon(ui, tex, 14.0)
                .interact(egui::Sense::click())
                .on_hover_text(&tooltip)
                .clicked()
            {
                clicked = true;
            }
            let text_color = if *value == TriFilter::Any {
                egui_colors::ET_TEXT_BUTTON
            } else {
                egui_colors::TEXT_PARCHMENT
            };
            if ui
                .selectable_label(
                    *value != TriFilter::Any,
                    egui::RichText::new(label).size(11.5).color(text_color),
                )
                .on_hover_text(&tooltip)
                .clicked()
            {
                clicked = true;
            }
        } else if ui
            .selectable_label(
                *value != TriFilter::Any,
                egui::RichText::new(format!("{} {label}", tri_filter_fallback_glyph(*value)))
                    .size(11.5),
            )
            .on_hover_text(&tooltip)
            .clicked()
        {
            clicked = true;
        }
    });
    if clicked {
        *value = value.cycle();
    }
}

fn bool_check_toggle(
    ui: &mut egui::Ui,
    textures: &BrowserTextures,
    label: &str,
    checked: &mut bool,
) {
    let check_path = if *checked {
        "ui/assets/check"
    } else {
        "ui/assets/check_no"
    };
    let mut toggled = false;
    if let Some(tex) = textures.get(check_path) {
        if draw_icon(ui, tex, 14.0)
            .interact(egui::Sense::click())
            .clicked()
        {
            toggled = true;
        }
        let color = if *checked {
            egui_colors::TEXT_PARCHMENT
        } else {
            egui_colors::ET_TEXT_BUTTON
        };
        if ui
            .selectable_label(*checked, egui::RichText::new(label).size(11.5).color(color))
            .clicked()
        {
            toggled = true;
        }
    } else if ui
        .selectable_label(
            *checked,
            egui::RichText::new(format!("{} {label}", if *checked { "[✔]" } else { "[ ]" }))
                .size(11.5),
        )
        .clicked()
    {
        toggled = true;
    }
    if toggled {
        *checked = !*checked;
    }
}

fn trigger_source_refresh(
    source: BrowserSource,
    browser: &mut ServerBrowserState,
    extras: &BrowserExtras,
    actions: &mut MessageWriter<ServerBrowserActionEvent>,
    pings: &mut MessageWriter<BrowserPingRequest>,
) {
    match source {
        BrowserSource::Internet => {
            browser.status_message = "Querying Protocol 84 master servers...".to_owned();
            actions.write(ServerBrowserActionEvent::RefreshMasterList);
        }
        BrowserSource::Lan => {
            browser.status_message = "Searching the local network...".to_owned();
            actions.write(ServerBrowserActionEvent::RefreshLan);
        }
        BrowserSource::Favourites => {
            browser.status_message = "Pinging favourites...".to_owned();
            pings.write(BrowserPingRequest {
                addresses: browser.favorites.iter().copied().collect(),
                with_status: false,
            });
        }
        BrowserSource::Recent => {
            browser.status_message = "Pinging recent servers...".to_owned();
            pings.write(BrowserPingRequest {
                addresses: extras.recent.iter().map(|(a, _)| *a).collect(),
                with_status: false,
            });
        }
    }
}

/// Fits a texture of `natural_size` inside `bounds` while preserving its exact natural aspect
/// ratio (letterbox / pillar-box `contain` fit) so 4:3, 16:9, and square `_cc` levelshots never
/// stretch or distort.
#[must_use]
pub fn fit_rect_preserving_aspect(bounds: egui::Rect, natural_size: egui::Vec2) -> egui::Rect {
    if !natural_size.x.is_finite()
        || !natural_size.y.is_finite()
        || natural_size.x <= 0.0
        || natural_size.y <= 0.0
        || bounds.width() <= 0.0
        || bounds.height() <= 0.0
    {
        return bounds;
    }
    let scale = (bounds.width() / natural_size.x).min(bounds.height() / natural_size.y);
    let size = egui::vec2(natural_size.x * scale, natural_size.y * scale);
    egui::Rect::from_center_size(bounds.center(), size)
}

fn render_preview_pane(
    ui: &mut egui::Ui,
    textures: &BrowserTextures,
    selected_entry: Option<&ServerEntry>,
) {
    et_subwindow(ui, &tr("PREVIEW"), |ui| {
        let preview_w = ui.available_width().max(120.0);
        let preview_h = (preview_w * 0.62).clamp(84.0, 124.0);
        let (rect, _) =
            ui.allocate_exact_size(egui::vec2(preview_w, preview_h), egui::Sense::hover());
        ui.painter().rect_filled(
            rect,
            egui::CornerRadius::ZERO,
            egui_colors::ET_WINDOW_INGAME_BG,
        );
        if let Some((tex_id, nat_size)) = textures.preview_levelshot {
            let dst = fit_rect_preserving_aspect(rect.shrink(1.0), nat_size);
            ui.painter().image(
                tex_id,
                dst,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        } else {
            let label = selected_entry
                .map(|s| s.map_name.as_str())
                .filter(|m| !m.is_empty() && *m != "?")
                .unwrap_or("NO PREVIEW");
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                label,
                egui::FontId::monospace(12.0),
                egui_colors::TEXT_MUTED,
            );
        }
        ui.painter().rect_stroke(
            rect,
            egui::CornerRadius::ZERO,
            egui::Stroke::new(1.0, egui_colors::ET_BORDER),
            egui::StrokeKind::Inside,
        );

        ui.add_space(4.0);
        if let Some(srv) = selected_entry {
            let fs_game = if srv.fs_game.is_empty() {
                "etmain"
            } else {
                srv.fs_game.as_str()
            };
            ui.label(
                egui::RichText::new(format!("Map: {}", srv.map_name))
                    .size(11.5)
                    .strong()
                    .color(egui_colors::TEXT_PARCHMENT),
            );
            ui.label(
                egui::RichText::new(format!(
                    "Mod: {fs_game}  •  {}/{}",
                    srv.human_players, srv.max_players
                ))
                .size(11.0)
                .color(egui_colors::ET_TEXT_BUTTON),
            );
            ui.label(
                egui::RichText::new(srv.address.to_string())
                    .size(10.5)
                    .monospace()
                    .color(egui_colors::TEXT_MUTED),
            );
        } else {
            ui.label(
                egui::RichText::new(tr("Select a server"))
                    .size(11.5)
                    .color(egui_colors::TEXT_MUTED),
            );
        }
    });
}

fn render_connect_to_ip_modal(
    ctx: &egui::Context,
    browser: &mut ServerBrowserState,
    extras: &mut BrowserExtras,
    connect_to: &mut Option<String>,
) {
    let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let modal_w = (ctx.content_rect().width() - 24.0).clamp(300.0, 360.0);
    egui::Window::new("etgold_connect_to_ip")
        .id(egui::Id::new("etgold_connect_to_ip"))
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .title_bar(false)
        .frame(et_ingame_frame())
        .default_width(modal_w)
        .min_width(modal_w)
        .max_width(modal_w)
        .show(ctx, |ui| {
            et_titlebar(ui, &tr("CONNECT TO IP"), |ui| {
                if et_button(ui, "X", egui::vec2(22.0, 18.0)).clicked() {
                    close = true;
                }
            });
            ui.add_space(8.0);
            ui.label(
                egui::RichText::new(tr("Server Address (ip:port)"))
                    .size(11.5)
                    .color(egui_colors::ET_TEXT_BUTTON),
            );
            let addr_resp = ui.add(
                egui::TextEdit::singleline(&mut browser.direct_connect_addr)
                    .desired_width(ui.available_width())
                    .hint_text("127.0.0.1:27960"),
            );
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new(tr("Password (optional)"))
                    .size(11.5)
                    .color(egui_colors::ET_TEXT_BUTTON),
            );
            let pw_resp = ui.add(
                egui::TextEdit::singleline(&mut browser.direct_connect_password)
                    .password(true)
                    .desired_width(ui.available_width())
                    .hint_text("password"),
            );
            let enter_pressed = (addr_resp.lost_focus() || pw_resp.lost_focus())
                && ui.input(|i| i.key_pressed(egui::Key::Enter));

            ui.add_space(10.0);
            let btn_w = ((ui.available_width() - 6.0) / 2.0).max(80.0);
            ui.horizontal(|ui| {
                if et_button(ui, &tr("CANCEL"), egui::vec2(btn_w, 24.0)).clicked() {
                    close = true;
                }
                let can_connect = !browser.direct_connect_addr.trim().is_empty();
                let clicked = ui
                    .add_enabled_ui(can_connect, |ui| {
                        et_primary_button(ui, &tr("CONNECT"), egui::vec2(btn_w, 24.0))
                    })
                    .inner
                    .clicked();
                if (clicked || enter_pressed) && can_connect {
                    *connect_to = Some(connect_target(
                        &browser.direct_connect_addr,
                        Some(browser.direct_connect_password.as_str()),
                    ));
                    close = true;
                }
            });
        });
    if close {
        extras.show_connect_to_ip = false;
    }
}

fn render_server_info_modal(
    ctx: &egui::Context,
    browser: &ServerBrowserState,
    extras: &mut BrowserExtras,
    refresh_one: &mut Option<SocketAddr>,
    toggle_fav: &mut Option<SocketAddr>,
) {
    let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let modal_w = (ctx.content_rect().width() - 24.0).clamp(360.0, 600.0);
    egui::Window::new("etgold_server_info_modal")
        .id(egui::Id::new("etgold_server_info_modal"))
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .title_bar(false)
        .frame(et_ingame_frame())
        .default_width(modal_w)
        .min_width(modal_w)
        .max_width(modal_w)
        .show(ctx, |ui| {
            et_titlebar(ui, &tr("SERVER INFO"), |ui| {
                if et_button(ui, "X", egui::vec2(22.0, 18.0)).clicked() {
                    close = true;
                }
            });
            ui.add_space(6.0);
            if let Some(sel) = browser.selected {
                let entry = browser
                    .servers
                    .iter()
                    .find(|s| s.address == sel)
                    .cloned()
                    .unwrap_or_else(|| placeholder_entry(sel, extras.known_name(sel)));
                ui.horizontal(|ui| {
                    label_quake_colored(ui, &entry.hostname);
                    ui.label(
                        egui::RichText::new(format!(
                            "{}  •  {}  •  {}",
                            entry.address, entry.map_name, entry.fs_game
                        ))
                        .monospace()
                        .size(11.5)
                        .color(egui_colors::TEXT_MUTED),
                    );
                });
                ui.add_space(4.0);
                let info = extras
                    .status_infos
                    .get(&sel)
                    .or_else(|| extras.infos.get(&sel));
                render_server_details(ui, "browser_details", &browser.selected_players, info);
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if et_button(ui, &tr("REFRESH"), egui::vec2(96.0, 24.0)).clicked() {
                        *refresh_one = Some(sel);
                    }
                    let is_fav = browser.is_favorite(sel);
                    let fav_label = if is_fav {
                        tr("UNFAVOURITE")
                    } else {
                        tr("FAVOURITE")
                    };
                    if et_button(ui, &fav_label, egui::vec2(110.0, 24.0)).clicked() {
                        *toggle_fav = Some(sel);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if et_button(ui, &tr("CLOSE"), egui::vec2(96.0, 24.0)).clicked() {
                            close = true;
                        }
                    });
                });
            } else {
                ui.label(
                    egui::RichText::new(tr(
                        "Select a server from the list to inspect its details.",
                    ))
                    .color(egui_colors::TEXT_MUTED),
                );
                ui.add_space(8.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if et_button(ui, &tr("CLOSE"), egui::vec2(96.0, 24.0)).clicked() {
                        close = true;
                    }
                });
            }
        });
    if close {
        extras.show_server_info = false;
    }
}

fn column_header_tab(
    ui: &mut egui::Ui,
    label: &str,
    width: f32,
    active: bool,
    ascending: bool,
    sortable: bool,
) -> egui::Response {
    let text = if active {
        format!("{label}{}", if ascending { " ▲" } else { " ▼" })
    } else {
        label.to_owned()
    };
    let fill = if active {
        egui_colors::ET_COLUMN_ACTIVE
    } else {
        egui_colors::ET_TAB_BG
    };
    let text_color = if active {
        egui_colors::TEXT_PARCHMENT
    } else {
        egui_colors::ET_TEXT_HEADER
    };
    let btn = egui::Button::new(
        egui::RichText::new(text)
            .size(11.0)
            .strong()
            .color(text_color),
    )
    .fill(fill)
    .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
    .corner_radius(egui::CornerRadius::ZERO)
    .min_size(egui::vec2(width, 20.0));
    if sortable {
        let resp = ui.add(btn);
        crate::ui::theme::wire_ui_button_audio(ui, &resp, crate::audio::UiAudioCue::Select);
        resp
    } else {
        ui.add(btn.sense(egui::Sense::hover()))
    }
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn render_server_browser(
    ctx: &egui::Context,
    textures: &BrowserTextures,
    rows: &[ServerEntry],
    motd_text: Option<&str>,
    next_screen: &mut NextState<UiScreen>,
    browser: &mut ServerBrowserState,
    extras: &mut BrowserExtras,
    actions: &mut MessageWriter<ServerBrowserActionEvent>,
    pings: &mut MessageWriter<BrowserPingRequest>,
    connection: &mut ConnectionUiState,
) {
    let mut toggle_fav: Option<SocketAddr> = None;
    let mut connect_to: Option<String> = None;
    let mut select: Option<SocketAddr> = None;
    let mut refresh_one: Option<SocketAddr> = None;
    let mut remove_recent: Option<SocketAddr> = None;
    let mut join_entry: Option<ServerEntry> = None;
    let mut do_refresh_list = false;

    if ctx.input(|i| i.key_pressed(egui::Key::Escape))
        && !extras.show_connect_to_ip
        && !extras.show_server_info
        && connection.dialog.is_none()
    {
        next_screen.set(UiScreen::MainMenu);
    }

    let win_size = browser_window_size(ctx.content_rect().size());
    let selected_entry = browser.selected.map(|sel| {
        browser
            .servers
            .iter()
            .find(|s| s.address == sel)
            .cloned()
            .unwrap_or_else(|| placeholder_entry(sel, extras.known_name(sel)))
    });

    egui::Window::new("etgold_server_browser")
        .id(egui::Id::new("etgold_server_browser"))
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .title_bar(false)
        .frame(et_menu_frame())
        .fixed_size(win_size)
        .show(ctx, |ui| {
            et_titlebar(ui, &tr("PLAY"), |ui| {
                if let Some(at) = extras.last_refresh {
                    ui.label(
                        egui::RichText::new(format!("Updated {}", format_ago(at)))
                            .size(11.0)
                            .color(egui_colors::TEXT_MUTED),
                    );
                }
            });
            ui.add_space(5.0);

            // Top split: ~75% left (MOTD + FILTERS) / ~25% right (PREVIEW)
            let total_w = ui.available_width();
            let gap = 6.0;
            let left_w = ((total_w - gap) * 0.75).floor().max(260.0);
            let right_w = (total_w - gap - left_w).max(160.0);

            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;

                // Left column: MOTD + FILTERS
                ui.allocate_ui_with_layout(
                    egui::vec2(left_w, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_width(left_w);
                        et_subwindow(ui, &tr("MESSAGE OF THE DAY"), |ui| {
                            let text = motd_text
                                .map(str::trim)
                                .filter(|t| !t.is_empty())
                                .unwrap_or(DEFAULT_MOTD);
                            ui.label(quake_colored_layout_job(
                                text,
                                egui::FontId::proportional(12.0),
                                egui_colors::TEXT_PARCHMENT,
                            ));
                        });
                        ui.add_space(4.0);

                        let mut reset_filters = false;
                        et_subwindow_with_header(
                            ui,
                            &tr("FILTERS"),
                            |ui| {
                                let reset_resp = ui.add(
                                    egui::Button::new(
                                        egui::RichText::new(tr("RESET"))
                                            .size(10.5)
                                            .strong()
                                            .color(egui_colors::ET_TEXT_BUTTON),
                                    )
                                    .fill(egui_colors::ET_BUTTON_BG)
                                    .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
                                    .corner_radius(egui::CornerRadius::ZERO)
                                    .min_size(egui::vec2(48.0, 15.0)),
                                );
                                crate::ui::theme::wire_ui_button_audio(
                                    ui,
                                    &reset_resp,
                                    crate::audio::UiAudioCue::Cancel,
                                );
                                if reset_resp.clicked() {
                                    reset_filters = true;
                                }
                            },
                            |ui| {
                                // 4 equal source buttons: INTERNET, FAVORITES, LOCAL, RECENT
                                let sources = [
                                    (BrowserSource::Internet, "INTERNET"),
                                    (BrowserSource::Favourites, "FAVORITES"),
                                    (BrowserSource::Lan, "LOCAL"),
                                    (BrowserSource::Recent, "RECENT"),
                                ];
                                let src_gap = 4.0;
                                let src_w = ((ui.available_width() - 3.0 * src_gap) / 4.0).max(56.0);
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = src_gap;
                                    for (source, label) in sources {
                                        let active = extras.source == source;
                                        let size = egui::vec2(src_w, 22.0);
                                        let resp = if active {
                                            et_primary_button(ui, &tr(label), size)
                                        } else {
                                            et_button(ui, &tr(label), size)
                                        };
                                        if resp.clicked() {
                                            extras.source = source;
                                        }
                                    }
                                });
                                let want_lan = extras.source == BrowserSource::Lan;
                                if browser.lan_mode != want_lan {
                                    browser.lan_mode = want_lan;
                                }
                                if browser.filter_favorites_only {
                                    browser.filter_favorites_only = false;
                                }

                                ui.add_space(4.0);

                                // Compact 3-column ET:Legacy filter grid
                                ui.columns(3, |cols| {
                                    // Col 1: Game Type, Compatible-only, Max Ping, Search
                                    cols[0].horizontal(|ui| {
                                        ui.label(
                                            egui::RichText::new(tr("Type:"))
                                                .size(11.5)
                                                .color(egui_colors::ET_TEXT_BUTTON),
                                        );
                                        let current = extras
                                            .filters
                                            .gametype
                                            .and_then(|g| usize::try_from(g).ok())
                                            .and_then(|g| GAMETYPES.get(g))
                                            .map_or("All", |(name, _)| *name);
                                        egui::ComboBox::from_id_salt("browser_gametype_filter")
                                            .width((ui.available_width() - 4.0).max(90.0))
                                            .selected_text(current)
                                            .show_ui(ui, |ui| {
                                                ui.selectable_value(
                                                    &mut extras.filters.gametype,
                                                    None,
                                                    "All",
                                                );
                                                for (i, (name, _)) in GAMETYPES.iter().enumerate() {
                                                    ui.selectable_value(
                                                        &mut extras.filters.gametype,
                                                        i32::try_from(i).ok(),
                                                        *name,
                                                    );
                                                }
                                            });
                                    });
                                    cols[0].checkbox(
                                        &mut browser.filter_compatible_only,
                                        egui::RichText::new(tr("Compatible only")).size(11.5),
                                    );
                                    cols[0].horizontal(|ui| {
                                        ui.label(
                                            egui::RichText::new(tr("Ping:"))
                                                .size(11.5)
                                                .color(egui_colors::ET_TEXT_BUTTON),
                                        );
                                        ui.add(
                                            egui::Slider::new(&mut browser.max_ping_ms, 0..=500)
                                                .suffix(" ms"),
                                        );
                                    });
                                    cols[0].horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        if let Some(tex) = textures.get("ui/assets/filter_map") {
                                            draw_icon(ui, tex, 14.0);
                                        } else {
                                            ui.label(
                                                egui::RichText::new(tr("Search:"))
                                                    .size(11.5)
                                                    .color(egui_colors::ET_TEXT_BUTTON),
                                            );
                                        }
                                        ui.add(
                                            egui::TextEdit::singleline(&mut browser.search_text)
                                                .desired_width((ui.available_width() - 4.0).max(80.0))
                                                .hint_text("name / map / mod"),
                                        );
                                    });

                                    // Col 2: Empty/Full, Password, Friendly Fire, Max Lives
                                    cols[1].horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        if let Some(tex) =
                                            textures.get("ui/assets/filter_emptyfull")
                                        {
                                            draw_icon(ui, tex, 14.0);
                                        }
                                        bool_check_toggle(
                                            ui,
                                            textures,
                                            &tr("Non-empty"),
                                            &mut browser.filter_non_empty,
                                        );
                                        bool_check_toggle(
                                            ui,
                                            textures,
                                            &tr("Not full"),
                                            &mut browser.filter_not_full,
                                        );
                                    });
                                    tri_filter_row(
                                        &mut cols[1],
                                        textures,
                                        "ui/assets/filter_pass",
                                        &tr("Password"),
                                        &mut extras.filters.password,
                                    );
                                    tri_filter_row(
                                        &mut cols[1],
                                        textures,
                                        "ui/assets/filter_ff",
                                        &tr("Friendly Fire"),
                                        &mut extras.filters.friendly_fire,
                                    );
                                    tri_filter_row(
                                        &mut cols[1],
                                        textures,
                                        "ui/assets/filter_lives",
                                        &tr("Max Lives"),
                                        &mut extras.filters.maxlives,
                                    );

                                    // Col 3: Weapon Limits, Antilag, Team Balance, Humans + More...
                                    tri_filter_row(
                                        &mut cols[2],
                                        textures,
                                        "ui/assets/filter_weap",
                                        &tr("Weapon Limits"),
                                        &mut extras.filters.weapons_restricted,
                                    );
                                    tri_filter_row(
                                        &mut cols[2],
                                        textures,
                                        "ui/assets/filter_antilag",
                                        &tr("Antilag"),
                                        &mut extras.filters.antilag,
                                    );
                                    tri_filter_row(
                                        &mut cols[2],
                                        textures,
                                        "ui/assets/filter_balance",
                                        &tr("Team Balance"),
                                        &mut extras.filters.balanced_teams,
                                    );
                                    cols[2].horizontal(|ui| {
                                        tri_filter_row(
                                            ui,
                                            textures,
                                            "ui/assets/filter_bots",
                                            &tr("Humans"),
                                            &mut extras.filters.humans,
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                let more_label = if extras.show_filters {
                                                    tr("Less")
                                                } else {
                                                    tr("More...")
                                                };
                                                if ui
                                                    .selectable_label(
                                                        extras.show_filters,
                                                        egui::RichText::new(more_label).size(11.0),
                                                    )
                                                    .clicked()
                                                {
                                                    extras.show_filters = !extras.show_filters;
                                                }
                                            },
                                        );
                                    });
                                });

                                // Expanded "More..." include/exclude lists and add-favourite bar
                                if extras.show_filters {
                                    ui.add_space(4.0);
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing.x = 6.0;
                                        for (label, text) in [
                                            ("Map+", &mut extras.filters.map_include),
                                            ("Map-", &mut extras.filters.map_exclude),
                                            ("Name+", &mut extras.filters.name_include),
                                            ("Name-", &mut extras.filters.name_exclude),
                                        ] {
                                            ui.label(
                                                egui::RichText::new(format!("{label}:"))
                                                    .size(11.0)
                                                    .color(egui_colors::TEXT_MUTED),
                                            );
                                            ui.add(
                                                egui::TextEdit::singleline(text)
                                                    .desired_width(96.0)
                                                    .hint_text("a, b, c"),
                                            );
                                        }
                                    });
                                }

                                if extras.show_filters
                                    || extras.source == BrowserSource::Favourites
                                {
                                    ui.add_space(3.0);
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 6.0;
                                        ui.label(
                                            egui::RichText::new(tr("Add favourite:"))
                                                .size(11.0)
                                                .color(egui_colors::TEXT_MUTED),
                                        );
                                        ui.add(
                                            egui::TextEdit::singleline(
                                                &mut extras.add_favourite_input,
                                            )
                                            .desired_width(150.0)
                                            .hint_text("ip[:port]"),
                                        );
                                        if et_button(ui, &tr("ADD"), egui::vec2(48.0, 20.0))
                                            .clicked()
                                        {
                                            match parse_server_address(&extras.add_favourite_input)
                                            {
                                                Some(addr) => {
                                                    browser.favorites.insert(addr);
                                                    pings.write(BrowserPingRequest {
                                                        addresses: vec![addr],
                                                        with_status: false,
                                                    });
                                                    extras.add_favourite_input.clear();
                                                    extras.add_favourite_status =
                                                        format!("Added {addr}.");
                                                }
                                                None => {
                                                    extras.add_favourite_status =
                                                        "Enter IP[:port], e.g. 192.0.2.1:27960"
                                                            .to_owned();
                                                }
                                            }
                                        }
                                        if !extras.add_favourite_status.is_empty() {
                                            ui.label(
                                                egui::RichText::new(&extras.add_favourite_status)
                                                    .size(11.0)
                                                    .color(egui_colors::TEXT_MUTED),
                                            );
                                        }
                                    });
                                }
                            },
                        );

                        if reset_filters {
                            extras.filters = BrowserFilters::default();
                            browser.filter_non_empty = false;
                            browser.filter_not_full = false;
                            browser.filter_compatible_only = true;
                            browser.max_ping_ms = 250;
                            browser.search_text.clear();
                        }
                    },
                );

                ui.add_space(gap);

                // Right column: PREVIEW
                ui.allocate_ui_with_layout(
                    egui::vec2(right_w, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_width(right_w);
                        render_preview_pane(ui, textures, selected_entry.as_ref());
                    },
                );
            });

            ui.add_space(5.0);

            // Middle: SERVER BROWSER subwindow (leaves room for status + 2-row action bar)
            let bottom_reserved = 82.0;
            let browser_list_h = (ui.available_height() - bottom_reserved - 56.0).max(110.0);
            let total_servers = browser.servers.len();
            et_subwindow_with_header(
                ui,
                &tr("SERVER BROWSER"),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let refresh_resp = ui.add(
                        egui::Button::new(
                            egui::RichText::new(tr("REFRESH"))
                                .size(10.5)
                                .strong()
                                .color(egui_colors::ET_TEXT_BUTTON),
                        )
                        .fill(egui_colors::ET_BUTTON_BG)
                        .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
                        .corner_radius(egui::CornerRadius::ZERO)
                        .min_size(egui::vec2(58.0, 15.0)),
                    );
                    crate::ui::theme::wire_ui_button_audio(
                        ui,
                        &refresh_resp,
                        crate::audio::UiAudioCue::Select,
                    );
                    if refresh_resp.clicked() {
                        do_refresh_list = true;
                    }
                    ui.label(
                        egui::RichText::new(format!("{} / {}", rows.len(), total_servers))
                            .size(11.0)
                            .monospace()
                            .color(egui_colors::ET_TEXT_BUTTON),
                    );
                },
                |ui| {
                    let table_w = (ui.available_width() - 12.0).max(460.0);
                    let w_fav = 38.0;
                    let w_mod = 84.0;
                    let w_ping = 58.0;
                    let w_type = 46.0;
                    let w_players = 84.0;
                    let w_map = 128.0;
                    let w_name =
                        (table_w - w_fav - w_mod - w_ping - w_type - w_players - w_map).max(120.0);

                    // Clickable column header tabs
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        let sort_by = browser.sort_by;
                        let asc = browser.sort_ascending;
                        if column_header_tab(
                            ui,
                            &tr("SERVER NAME"),
                            w_name,
                            sort_by == ServerSortColumn::Name,
                            asc,
                            true,
                        )
                        .clicked()
                        {
                            browser.set_sort(ServerSortColumn::Name);
                        }
                        if column_header_tab(
                            ui,
                            &tr("MAP"),
                            w_map,
                            sort_by == ServerSortColumn::Map,
                            asc,
                            true,
                        )
                        .clicked()
                        {
                            browser.set_sort(ServerSortColumn::Map);
                        }
                        if column_header_tab(
                            ui,
                            &tr("PLAYERS"),
                            w_players,
                            sort_by == ServerSortColumn::Players,
                            asc,
                            true,
                        )
                        .clicked()
                        {
                            browser.set_sort(ServerSortColumn::Players);
                        }
                        column_header_tab(ui, &tr("TYPE"), w_type, false, false, false);
                        if column_header_tab(
                            ui,
                            &tr("PING"),
                            w_ping,
                            sort_by == ServerSortColumn::Ping,
                            asc,
                            true,
                        )
                        .clicked()
                        {
                            browser.set_sort(ServerSortColumn::Ping);
                        }
                        column_header_tab(ui, &tr("MOD"), w_mod, false, false, false);
                        column_header_tab(ui, &tr("FAV"), w_fav, false, false, false);
                    });

                    ui.add_space(2.0);

                    let scroll = egui::ScrollArea::vertical()
                        .id_salt("server_browser_rows")
                        .min_scrolled_height(browser_list_h)
                        .max_height(browser_list_h)
                        .auto_shrink([false, false]);
                    if rows.is_empty() {
                        scroll.show(ui, |ui| {
                            ui.add_space(16.0);
                            let hint = match extras.source {
                                BrowserSource::Favourites => {
                                    "No favourites yet. Star a server or add one by IP."
                                }
                                BrowserSource::Recent => "No recently joined servers.",
                                _ => {
                                    "No servers match the active filters. Try resetting filters or clicking Refresh."
                                }
                            };
                            ui.label(egui::RichText::new(hint).color(egui_colors::TEXT_MUTED));
                        });
                    } else {
                        let row_h = 21.0;
                        scroll.show_rows(ui, row_h, rows.len(), |ui, row_range| {
                            for idx in row_range {
                                let srv = &rows[idx];
                                let (row_rect, _) = ui.allocate_exact_size(
                                    egui::vec2(table_w, row_h),
                                    egui::Sense::hover(),
                                );
                                let selected = browser.selected == Some(srv.address);
                                let data_rect = egui::Rect::from_min_max(
                                    row_rect.min,
                                    egui::pos2(row_rect.max.x - w_fav, row_rect.max.y),
                                );
                                let hover_tip = match &srv.compatibility {
                                    ModCompatibility::Compatible => {
                                        format!("{}  (double-click to join)", srv.address)
                                    }
                                    ModCompatibility::Unsupported { reason, .. } => {
                                        format!("{}  — {reason}", srv.address)
                                    }
                                };
                                let row_resp = ui
                                    .interact(
                                        data_rect,
                                        ui.id().with(("srv_row", srv.address)),
                                        egui::Sense::click(),
                                    )
                                    .on_hover_text(hover_tip);

                                if selected {
                                    ui.painter().rect_filled(
                                        row_rect,
                                        egui::CornerRadius::ZERO,
                                        egui_colors::ET_COLUMN_ACTIVE,
                                    );
                                    ui.painter().rect_stroke(
                                        row_rect,
                                        egui::CornerRadius::ZERO,
                                        egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD),
                                        egui::StrokeKind::Inside,
                                    );
                                } else if row_resp.hovered() {
                                    ui.painter().rect_filled(
                                        row_rect,
                                        egui::CornerRadius::ZERO,
                                        egui_colors::BG_HOVER,
                                    );
                                } else if idx % 2 == 1 {
                                    ui.painter().rect_filled(
                                        row_rect,
                                        egui::CornerRadius::ZERO,
                                        egui_colors::ET_ROW_ALT,
                                    );
                                }

                                if row_resp.clicked() {
                                    select = Some(srv.address);
                                }
                                if row_resp.double_clicked() && srv.compatibility.is_compatible() {
                                    join_entry = Some(srv.clone());
                                }

                                // Paint column cells cleanly inside their exact column rectangles.
                                let scroll_clip = ui.clip_rect();
                                let mut x = row_rect.left();
                                let cell_rect = |left: f32, width: f32| {
                                    egui::Rect::from_min_max(
                                        egui::pos2(left + 4.0, row_rect.top()),
                                        egui::pos2(left + width - 3.0, row_rect.bottom()),
                                    )
                                };

                                // SERVER NAME (+ password icon)
                                {
                                    let rect = cell_rect(x, w_name);
                                    let mut cell = ui.new_child(
                                        egui::UiBuilder::new()
                                            .max_rect(rect)
                                            .layout(egui::Layout::left_to_right(
                                                egui::Align::Center,
                                            )),
                                    );
                                    cell.set_clip_rect(rect.intersect(scroll_clip));
                                    cell.spacing_mut().item_spacing.x = 4.0;
                                    if srv.needs_password {
                                        if let Some(tex) = textures.get("ui/assets/filter_pass") {
                                            draw_icon(&mut cell, tex, 13.0);
                                        } else {
                                            cell.label(
                                                egui::RichText::new("🔒")
                                                    .size(11.5)
                                                    .color(egui_colors::ACCENT_GOLD),
                                            );
                                        }
                                    }
                                    cell.label(quake_colored_layout_job(
                                        &srv.hostname,
                                        egui::FontId::proportional(12.5),
                                        egui_colors::TEXT_PARCHMENT,
                                    ));
                                }
                                x += w_name;

                                // MAP
                                {
                                    let rect = cell_rect(x, w_map);
                                    let mut cell = ui.new_child(
                                        egui::UiBuilder::new()
                                            .max_rect(rect)
                                            .layout(egui::Layout::left_to_right(
                                                egui::Align::Center,
                                            )),
                                    );
                                    cell.set_clip_rect(rect.intersect(scroll_clip));
                                    cell.label(
                                        egui::RichText::new(&srv.map_name).size(11.5).monospace(),
                                    );
                                }
                                x += w_map;

                                // PLAYERS
                                {
                                    let rect = cell_rect(x, w_players);
                                    let mut cell = ui.new_child(
                                        egui::UiBuilder::new()
                                            .max_rect(rect)
                                            .layout(egui::Layout::left_to_right(
                                                egui::Align::Center,
                                            )),
                                    );
                                    cell.set_clip_rect(rect.intersect(scroll_clip));
                                    let players_text = if srv.bot_players > 0 {
                                        format!(
                                            "{}(+{}b)/{}",
                                            srv.human_players, srv.bot_players, srv.max_players
                                        )
                                    } else {
                                        format!("{}/{}", srv.human_players, srv.max_players)
                                    };
                                    cell.label(
                                        egui::RichText::new(players_text).size(11.5).monospace(),
                                    );
                                }
                                x += w_players;

                                // TYPE
                                {
                                    let rect = cell_rect(x, w_type);
                                    let mut cell = ui.new_child(
                                        egui::UiBuilder::new()
                                            .max_rect(rect)
                                            .layout(egui::Layout::left_to_right(
                                                egui::Align::Center,
                                            )),
                                    );
                                    cell.set_clip_rect(rect.intersect(scroll_clip));
                                    let gametype = extras
                                        .infos
                                        .get(&srv.address)
                                        .and_then(|i| i.get("gametype"))
                                        .and_then(|v| v.trim().parse::<i32>().ok());
                                    cell.label(
                                        egui::RichText::new(gametype_short(gametype))
                                            .size(11.5)
                                            .monospace()
                                            .color(egui_colors::ET_TEXT_BUTTON),
                                    );
                                }
                                x += w_type;

                                // PING
                                {
                                    let rect = cell_rect(x, w_ping);
                                    let mut cell = ui.new_child(
                                        egui::UiBuilder::new()
                                            .max_rect(rect)
                                            .layout(egui::Layout::left_to_right(
                                                egui::Align::Center,
                                            )),
                                    );
                                    cell.set_clip_rect(rect.intersect(scroll_clip));
                                    let ping_color = if srv.ping_ms < 60 {
                                        egui_colors::ACCENT_COMPATIBLE
                                    } else if srv.ping_ms < 130 {
                                        egui_colors::ACCENT_GOLD
                                    } else {
                                        egui_colors::ACCENT_CRIMSON
                                    };
                                    let ping_text = if srv.ping_ms
                                        >= crate::bridge::master::UNREACHABLE_PING_MS
                                    {
                                        "---".to_owned()
                                    } else {
                                        format!("{} ms", srv.ping_ms)
                                    };
                                    cell.label(
                                        egui::RichText::new(ping_text)
                                            .size(11.5)
                                            .monospace()
                                            .color(ping_color),
                                    );
                                }
                                x += w_ping;

                                // MOD (stock icon if loaded, else text badge fallback)
                                {
                                    let rect = cell_rect(x, w_mod);
                                    let mut cell = ui.new_child(
                                        egui::UiBuilder::new()
                                            .max_rect(rect)
                                            .layout(egui::Layout::left_to_right(
                                                egui::Align::Center,
                                            )),
                                    );
                                    cell.set_clip_rect(rect.intersect(scroll_clip));
                                    cell.spacing_mut().item_spacing.x = 4.0;
                                    let icon_tex = textures.get(mod_icon_path(&srv.fs_game));
                                    match &srv.compatibility {
                                        ModCompatibility::Compatible => {
                                            let fs_game = if srv.fs_game.is_empty() {
                                                "etmain"
                                            } else {
                                                srv.fs_game.as_str()
                                            };
                                            if let Some(tex) = icon_tex {
                                                draw_icon(&mut cell, tex, 14.0).on_hover_text(
                                                    "Supported etmain / ET:Legacy Protocol 84 server.",
                                                );
                                                cell.label(
                                                    egui::RichText::new(fs_game)
                                                        .size(11.0)
                                                        .color(egui_colors::ACCENT_COMPATIBLE),
                                                );
                                            } else {
                                                cell.label(
                                                    egui::RichText::new(format!("● {fs_game}"))
                                                        .size(11.0)
                                                        .strong()
                                                        .color(egui_colors::ACCENT_COMPATIBLE),
                                                )
                                                .on_hover_text(
                                                    "Supported etmain / ET:Legacy Protocol 84 server.",
                                                );
                                            }
                                        }
                                        ModCompatibility::Unsupported { mod_name, reason } => {
                                            if let Some(tex) = icon_tex {
                                                draw_icon(&mut cell, tex, 14.0)
                                                    .on_hover_text(reason);
                                                cell.label(
                                                    egui::RichText::new(mod_name)
                                                        .size(11.0)
                                                        .color(egui_colors::ACCENT_CRIMSON),
                                                )
                                                .on_hover_text(reason);
                                            } else {
                                                cell.label(
                                                    egui::RichText::new(format!("✖ {mod_name}"))
                                                        .size(11.0)
                                                        .strong()
                                                        .color(egui_colors::ACCENT_CRIMSON),
                                                )
                                                .on_hover_text(reason);
                                            }
                                        }
                                    }
                                }
                                x += w_mod;

                                // FAV (+ remove button on Recent tab)
                                {
                                    let mut cell = ui.new_child(
                                        egui::UiBuilder::new()
                                            .max_rect(cell_rect(x, w_fav))
                                            .layout(egui::Layout::left_to_right(
                                                egui::Align::Center,
                                            )),
                                    );
                                    cell.spacing_mut().item_spacing.x = 2.0;
                                    let is_fav = browser.is_favorite(srv.address);
                                    if cell
                                        .add(
                                            egui::Button::new(
                                                egui::RichText::new(if is_fav {
                                                    "★"
                                                } else {
                                                    "☆"
                                                })
                                                .size(12.0)
                                                .color(if is_fav {
                                                    egui_colors::ACCENT_GOLD
                                                } else {
                                                    egui_colors::TEXT_MUTED
                                                }),
                                            )
                                            .frame(false),
                                        )
                                        .on_hover_text(if is_fav {
                                            "Remove favourite"
                                        } else {
                                            "Add favourite"
                                        })
                                        .clicked()
                                    {
                                        toggle_fav = Some(srv.address);
                                    }
                                    if extras.source == BrowserSource::Recent
                                        && cell
                                            .add(
                                                egui::Button::new(
                                                    egui::RichText::new("✖")
                                                        .size(10.5)
                                                        .color(egui_colors::ACCENT_CRIMSON),
                                                )
                                                .frame(false),
                                            )
                                            .on_hover_text("Remove from recent")
                                            .clicked()
                                    {
                                        remove_recent = Some(srv.address);
                                    }
                                }
                            }
                        });
                    }
                },
            );

            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(&browser.status_message)
                    .size(11.0)
                    .color(egui_colors::TEXT_MUTED),
            );
            ui.add_space(4.0);

            // Bottom 2-row classic action bar (`ui/playonline.menu`)
            let row_gap = 6.0;
            let w4 = ((ui.available_width() - 3.0 * row_gap) / 4.0).max(80.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = row_gap;
                if et_button(ui, &tr("REFRESH LIST"), egui::vec2(w4, 24.0)).clicked() {
                    do_refresh_list = true;
                }
                if et_button(ui, &tr("CONNECT TO IP"), egui::vec2(w4, 24.0)).clicked() {
                    extras.toggle_connect_to_ip();
                }
                if et_button(ui, &tr("SERVER INFO"), egui::vec2(w4, 24.0)).clicked() {
                    extras.toggle_server_info();
                    if extras.show_server_info
                        && let Some(sel) = browser.selected
                        && browser.selected_players.is_empty()
                    {
                        actions.write(ServerBrowserActionEvent::RequestStatus(sel));
                    }
                }
                let fav_btn_label = match browser.selected {
                    Some(sel) if browser.is_favorite(sel) => tr("UNFAVOURITE"),
                    _ => tr("FAVOURITE"),
                };
                if et_button(ui, &fav_btn_label, egui::vec2(w4, 24.0)).clicked() {
                    if let Some(sel) = browser.selected {
                        toggle_fav = Some(sel);
                    } else {
                        extras.source = BrowserSource::Favourites;
                    }
                }
            });

            ui.add_space(4.0);
            let w2 = ((ui.available_width() - row_gap) / 2.0).max(120.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = row_gap;
                if et_button(ui, &tr("BACK"), egui::vec2(w2, 26.0)).clicked() {
                    extras.close_modals();
                    next_screen.set(UiScreen::MainMenu);
                }
                let can_join = selected_entry
                    .as_ref()
                    .is_some_and(|s| s.compatibility.is_compatible());
                let join_resp = ui
                    .add_enabled_ui(can_join, |ui| {
                        et_primary_button(ui, &tr("JOIN SERVER"), egui::vec2(w2, 26.0))
                    })
                    .inner;
                if let Some(ServerEntry {
                    compatibility: ModCompatibility::Unsupported { reason, .. },
                    ..
                }) = &selected_entry
                {
                    let _ = join_resp.on_disabled_hover_text(reason);
                } else if join_resp.clicked()
                    && let Some(entry) = selected_entry.clone()
                {
                    join_entry = Some(entry);
                }
            });
        });

    if extras.show_connect_to_ip {
        render_connect_to_ip_modal(ctx, browser, extras, &mut connect_to);
    }
    if extras.show_server_info {
        render_server_info_modal(ctx, browser, extras, &mut refresh_one, &mut toggle_fav);
    }

    if do_refresh_list {
        trigger_source_refresh(extras.source, browser, extras, actions, pings);
    }
    if let Some(addr) = toggle_fav
        && !browser.toggle_favorite(addr)
    {
        extras.favourite_names.remove(&addr);
    }
    if let Some(addr) = remove_recent {
        extras.recent.retain(|(a, _)| *a != addr);
    }
    if let Some(addr) = select
        && browser.selected != Some(addr)
    {
        browser.selected = Some(addr);
        browser.selected_players.clear();
        actions.write(ServerBrowserActionEvent::RequestStatus(addr));
    }
    if let Some(addr) = refresh_one {
        browser.selected_players.clear();
        pings.write(BrowserPingRequest {
            addresses: vec![addr],
            with_status: true,
        });
    }
    if let Some(srv) = join_entry {
        browser.selected = Some(srv.address);
        if srv.needs_password {
            // `g_needpass`: ask before connecting.
            connection.dialog = Some(ConnectionDialog::Password {
                server: srv.address.to_string(),
                message: String::new(),
                input: String::new(),
            });
        } else {
            connect_to = Some(srv.address.to_string());
        }
    }
    if let Some(addr_str) = connect_to {
        browser.status_message = format!("Connecting to {addr_str}...");
        actions.write(ServerBrowserActionEvent::ConnectTo(addr_str));
    }
}

fn render_download_modal(
    ctx: &egui::Context,
    next_screen: &mut NextState<UiScreen>,
    download: &mut DownloadOverlayState,
    actions: &mut MessageWriter<ServerBrowserActionEvent>,
) {
    let mut cancel = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let modal_w = (ctx.content_rect().width() - 24.0).clamp(320.0, 480.0);
    egui::Window::new("etgold_download_modal")
        .id(egui::Id::new("etgold_download_modal"))
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .title_bar(false)
        .frame(et_ingame_frame())
        .default_width(modal_w)
        .min_width(modal_w)
        .max_width(modal_w)
        .show(ctx, |ui| {
            et_titlebar(ui, &tr("DOWNLOADING SERVER ASSETS"), |_| {});
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!("[{}]", download.transport_label))
                        .monospace()
                        .strong()
                        .color(egui_colors::ACCENT_GOLD),
                );
                ui.label(
                    egui::RichText::new(&download.file_name)
                        .strong()
                        .color(egui_colors::TEXT_PARCHMENT),
                );
            });
            ui.add_space(8.0);

            let frac = download.progress_fraction().unwrap_or(0.0);
            let bar_text = match download.total_bytes {
                Some(total) => format!(
                    "{:.1}%  ({} / {})",
                    frac * 100.0,
                    format_bytes(download.bytes_received),
                    format_bytes(total)
                ),
                None => format!("{} downloaded", format_bytes(download.bytes_received)),
            };
            ui.add(
                egui::ProgressBar::new(frac)
                    .text(bar_text)
                    .fill(egui_colors::ACCENT_GOLD),
            );

            ui.add_space(6.0);
            let speed_str = format!("{}/s", format_bytes(download.speed_bytes_per_sec as u64));
            let eta_str = match download.eta_secs() {
                Some(secs) => format_eta(secs),
                None => "Estimating...".to_owned(),
            };
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!("Speed: {speed_str}"))
                        .monospace()
                        .color(egui_colors::TEXT_MUTED),
                );
                ui.separator();
                ui.label(
                    egui::RichText::new(format!("ETA: {eta_str}"))
                        .monospace()
                        .color(egui_colors::TEXT_MUTED),
                );
            });

            if let Some(err) = &download.error_message {
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(err)
                        .strong()
                        .color(egui_colors::ACCENT_CRIMSON),
                );
            }

            ui.add_space(10.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if et_button(ui, &tr("CANCEL DOWNLOAD"), egui::vec2(148.0, 24.0)).clicked() {
                    cancel = true;
                }
            });
        });
    if cancel {
        download.cancel_requested = true;
        download.active = false;
        actions.write(ServerBrowserActionEvent::CancelDownload);
        next_screen.set(UiScreen::ServerBrowser);
    }
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= MIB {
        format!("{:.2} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

fn format_eta(secs: f64) -> String {
    let total = secs.ceil().max(0.0) as u64;
    let mins = total / 60;
    let rem = total % 60;
    if mins > 0 {
        format!("{mins}m {rem:02}s")
    } else {
        format!("{rem}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(addr: &str, name: &str, humans: u32, bots: u32) -> ServerEntry {
        let mut e = placeholder_entry(addr.parse().unwrap(), Some(name));
        e.map_name = "oasis".to_owned();
        e.fs_game = "legacy".to_owned();
        e.human_players = humans;
        e.bot_players = bots;
        e.max_players = 20;
        e.ping_ms = 40;
        e
    }

    #[test]
    fn favourites_and_recents_round_trip_through_the_list_file() {
        let a: SocketAddr = "192.0.2.1:27960".parse().unwrap();
        let b: SocketAddr = "[2001:db8::1]:27961".parse().unwrap();
        let list = vec![(a, "^1Gold ^7Server".to_owned()), (b, String::new())];
        let text = format_server_list(&list);
        assert_eq!(parse_server_list(&text), list);

        // Written to disk and read back (restart).
        let dir = std::env::temp_dir().join(format!("etgold-browser-{}", std::process::id()));
        let path = dir.join("profiles/test").join(RECENT_FILE);
        write_list(&path, &list);
        assert_eq!(read_list(&path), list);
        let _ = std::fs::remove_dir_all(&dir);

        // Garbage and duplicates are skipped; a bare IP gets the default port.
        let parsed =
            parse_server_list("// comment\nnot-an-address\n192.0.2.1\n192.0.2.1:27960 dup\n");
        assert_eq!(parsed, vec![(a, String::new())]);
    }

    #[test]
    fn recent_list_moves_to_front_dedupes_and_caps() {
        let mut recent = Vec::new();
        for port in 0..40u16 {
            push_recent(
                &mut recent,
                SocketAddr::from(([192, 0, 2, 1], 27000 + port)),
                "x",
            );
        }
        assert_eq!(recent.len(), MAX_RECENT);
        let first: SocketAddr = "192.0.2.1:27039".parse().unwrap();
        assert_eq!(recent[0].0, first);
        let old: SocketAddr = "192.0.2.1:27020".parse().unwrap();
        push_recent(&mut recent, old, "");
        assert_eq!(
            recent[0],
            (old, "x".to_owned()),
            "empty name keeps the known one"
        );
        assert_eq!(recent.iter().filter(|(a, _)| *a == old).count(), 1);
    }

    #[test]
    fn humans_filter_hides_bot_filled_servers() {
        let filters = BrowserFilters {
            humans: TriFilter::With,
            ..BrowserFilters::default()
        };
        assert!(!filters.passes(&entry("192.0.2.1:27960", "Bots", 0, 12), None));
        assert!(filters.passes(&entry("192.0.2.2:27960", "Mixed", 3, 9), None));
        let without = BrowserFilters {
            humans: TriFilter::Without,
            ..BrowserFilters::default()
        };
        assert!(without.passes(&entry("192.0.2.1:27960", "Bots", 0, 12), None));
    }

    #[test]
    fn etlegacy_info_filters_and_name_map_lists() {
        let srv = entry("192.0.2.1:27960", "^1Fun ^7Server", 4, 0);
        let info = InfoString::parse(
            r"\gametype\4\friendlyFire\1\g_antilag\1\maxlives\0\weaprestrict\60\balancedteams\0",
        );
        let pass = |f: BrowserFilters| f.passes(&srv, Some(&info));
        assert!(pass(BrowserFilters {
            gametype: Some(4),
            ..Default::default()
        }));
        assert!(!pass(BrowserFilters {
            gametype: Some(3),
            ..Default::default()
        }));
        assert!(pass(BrowserFilters {
            friendly_fire: TriFilter::With,
            ..Default::default()
        }));
        assert!(!pass(BrowserFilters {
            antilag: TriFilter::Without,
            ..Default::default()
        }));
        assert!(!pass(BrowserFilters {
            maxlives: TriFilter::With,
            ..Default::default()
        }));
        assert!(pass(BrowserFilters {
            weapons_restricted: TriFilter::With,
            ..Default::default()
        }));
        assert!(!pass(BrowserFilters {
            balanced_teams: TriFilter::With,
            ..Default::default()
        }));
        assert!(!pass(BrowserFilters {
            password: TriFilter::With,
            ..Default::default()
        }));
        assert!(pass(BrowserFilters {
            name_include: "fun, other".into(),
            ..Default::default()
        }));
        assert!(!pass(BrowserFilters {
            name_exclude: "FUN".into(),
            ..Default::default()
        }));
        assert!(!pass(BrowserFilters {
            map_include: "goldrush".into(),
            ..Default::default()
        }));
        assert!(!pass(BrowserFilters {
            map_exclude: "oas".into(),
            ..Default::default()
        }));
        assert_eq!(gametype_short(Some(3)), "SW");
        assert_eq!(gametype_short(None), "?");
    }

    #[test]
    fn tabs_split_sources_and_list_offline_favourites() {
        let mut browser = ServerBrowserState {
            filter_compatible_only: false,
            ..ServerBrowserState::default()
        };
        let net = entry("192.0.2.1:27960", "Net", 1, 0);
        let lan = entry("10.0.0.2:27960", "Lan", 1, 0);
        browser.servers = vec![net.clone(), lan.clone()];
        let offline: SocketAddr = "192.0.2.9:27960".parse().unwrap();
        browser.favorites.insert(offline);
        let mut extras = BrowserExtras::default();
        extras.row_sources.insert(lan.address, ServerSource::Lan);
        extras.favourite_names.insert(offline, "Old Fav".to_owned());

        let names = |extras: &BrowserExtras| -> Vec<String> {
            visible_rows(&browser, extras)
                .into_iter()
                .map(|e| e.hostname)
                .collect()
        };
        assert_eq!(names(&extras), vec!["Net"]);
        extras.source = BrowserSource::Lan;
        assert_eq!(names(&extras), vec!["Lan"]);
        extras.source = BrowserSource::Favourites;
        assert_eq!(names(&extras), vec!["Old Fav"]);
        extras.source = BrowserSource::Recent;
        push_recent(&mut extras.recent, net.address, "Net");
        assert_eq!(names(&extras), vec!["Net"]);
    }

    #[test]
    fn check_icon_paths_and_fallback_glyphs_match_tristate() {
        assert_eq!(check_icon_path(TriFilter::Any), "ui/assets/check_no");
        assert_eq!(check_icon_path(TriFilter::With), "ui/assets/check");
        assert_eq!(check_icon_path(TriFilter::Without), "ui/assets/check_not");
        assert_eq!(tri_filter_fallback_glyph(TriFilter::Any), "[ ]");
        assert_eq!(tri_filter_fallback_glyph(TriFilter::With), "[✔]");
        assert_eq!(tri_filter_fallback_glyph(TriFilter::Without), "[✖]");
    }

    #[test]
    fn browser_window_size_scales_and_clamps_safely() {
        let large = browser_window_size(egui::vec2(1920.0, 1080.0));
        assert_eq!(large, egui::vec2(1160.0, 680.0));

        let mid = browser_window_size(egui::vec2(1000.0, 600.0));
        assert!((mid.x - 920.0).abs() < 0.01);
        assert!((mid.y - 552.0).abs() < 0.01);

        let small = browser_window_size(egui::vec2(640.0, 480.0));
        assert!(small.x <= 640.0 - 16.0);
        assert!(small.y <= 480.0 - 16.0);
    }

    #[test]
    fn browser_modal_toggles_are_mutually_exclusive() {
        let mut extras = BrowserExtras::default();
        assert!(!extras.show_connect_to_ip);
        assert!(!extras.show_server_info);

        extras.toggle_connect_to_ip();
        assert!(extras.show_connect_to_ip);
        assert!(!extras.show_server_info);

        extras.toggle_server_info();
        assert!(!extras.show_connect_to_ip);
        assert!(extras.show_server_info);

        extras.toggle_server_info();
        assert!(!extras.show_server_info);

        extras.toggle_connect_to_ip();
        extras.close_modals();
        assert!(!extras.show_connect_to_ip);
        assert!(!extras.show_server_info);
    }

    #[test]
    fn main_menu_profile_label_never_shows_default_fallback() {
        let mut store = CvarStore::default();
        crate::config::register_profile_cvars(&mut store.0);
        // Unset `cl_profile` returns `None` rather than "default".
        assert_eq!(main_menu_profile_label(&store.0), None);

        // Synthetic "default" fallback shows player `name` ("ETPlayer") instead of "default".
        store.0.force_set("cl_profile", "default").unwrap();
        assert_eq!(
            main_menu_profile_label(&store.0).as_deref(),
            Some("ETPlayer")
        );

        // Named user profile displays cleanly.
        store.0.force_set("cl_profile", "Sniper").unwrap();
        assert_eq!(main_menu_profile_label(&store.0).as_deref(), Some("Sniper"));
    }

    #[test]
    fn entering_server_browser_triggers_master_refresh_when_empty_or_stale() {
        #[derive(Resource, Default)]
        struct CapturedActions(Vec<ServerBrowserActionEvent>);

        fn collect(
            mut reader: MessageReader<ServerBrowserActionEvent>,
            mut out: ResMut<CapturedActions>,
        ) {
            for ev in reader.read() {
                out.0.push(ev.clone());
            }
        }

        let mut app = App::new();
        app.add_plugins(bevy::state::app::StatesPlugin)
            .init_state::<UiScreen>()
            .init_resource::<ServerBrowserState>()
            .init_resource::<BrowserExtras>()
            .init_resource::<CapturedActions>()
            .add_message::<ServerBrowserActionEvent>()
            .add_systems(
                OnEnter(UiScreen::ServerBrowser),
                auto_refresh_server_browser_on_enter_system,
            )
            .add_systems(Update, collect);

        // Initial entry with empty server list triggers RefreshMasterList.
        app.world_mut()
            .resource_mut::<NextState<UiScreen>>()
            .set(UiScreen::ServerBrowser);
        app.update();
        app.update();
        assert_eq!(
            app.world().resource::<CapturedActions>().0,
            vec![ServerBrowserActionEvent::RefreshMasterList]
        );

        // Populate a fresh list and re-enter: must not spam refresh.
        app.world_mut().resource_mut::<CapturedActions>().0.clear();
        app.world_mut()
            .resource_mut::<ServerBrowserState>()
            .servers
            .push(entry("192.0.2.1:27960", "Fresh", 4, 0));
        app.world_mut().resource_mut::<BrowserExtras>().last_refresh = Some(Instant::now());
        app.world_mut()
            .resource_mut::<NextState<UiScreen>>()
            .set(UiScreen::MainMenu);
        app.update();
        app.world_mut()
            .resource_mut::<NextState<UiScreen>>()
            .set(UiScreen::ServerBrowser);
        app.update();
        app.update();
        assert!(app.world().resource::<CapturedActions>().0.is_empty());

        // Staleness predicate holds deterministically regardless of host boot uptime.
        assert!(!should_auto_refresh_master_list(
            BrowserSource::Internet,
            false,
            Some(Duration::from_secs(10)),
        ));
        assert!(should_auto_refresh_master_list(
            BrowserSource::Internet,
            false,
            Some(SERVER_LIST_STALE_AFTER),
        ));
        assert!(!should_auto_refresh_master_list(
            BrowserSource::Favourites,
            true,
            None,
        ));

        // Mark list stale and re-enter when host uptime allows subtracting the window.
        if let Some(stale_at) =
            Instant::now().checked_sub(SERVER_LIST_STALE_AFTER + Duration::from_secs(1))
        {
            app.world_mut().resource_mut::<BrowserExtras>().last_refresh = Some(stale_at);
            app.world_mut()
                .resource_mut::<NextState<UiScreen>>()
                .set(UiScreen::MainMenu);
            app.update();
            app.world_mut()
                .resource_mut::<NextState<UiScreen>>()
                .set(UiScreen::ServerBrowser);
            app.update();
            app.update();
            assert_eq!(
                app.world().resource::<CapturedActions>().0,
                vec![ServerBrowserActionEvent::RefreshMasterList]
            );
        }
    }

    #[test]
    fn map_explorer_picker_selects_and_emits_load_map_request() {
        #[derive(Resource, Default)]
        struct TriggerLoad(bool);

        #[derive(Resource, Default)]
        struct CapturedLoads(Vec<String>);

        fn drive_picker(
            mut trigger: ResMut<TriggerLoad>,
            mut explorer: ResMut<MapExplorerState>,
            mut load_map: MessageWriter<LoadMapRequest>,
            mut next_screen: ResMut<NextState<UiScreen>>,
        ) {
            if std::mem::take(&mut trigger.0) {
                assert!(explorer.load_selected(&mut load_map, &mut next_screen));
            }
        }

        fn collect(mut reader: MessageReader<LoadMapRequest>, mut out: ResMut<CapturedLoads>) {
            for ev in reader.read() {
                out.0.push(ev.map_name.clone());
            }
        }

        let mut app = App::new();
        app.add_plugins(bevy::state::app::StatesPlugin)
            .init_state::<UiScreen>()
            .init_resource::<MapExplorerState>()
            .init_resource::<TriggerLoad>()
            .init_resource::<CapturedLoads>()
            .add_message::<LoadMapRequest>()
            .add_systems(Update, (drive_picker, collect).chain());

        {
            let mut explorer = app.world_mut().resource_mut::<MapExplorerState>();
            explorer.open_modal();
            explorer.set_maps(vec![
                "battery".to_owned(),
                "goldrush".to_owned(),
                "oasis".to_owned(),
            ]);
            assert_eq!(explorer.selected_map.as_deref(), Some("oasis"));
            explorer.filter = "gold".to_owned();
            assert_eq!(explorer.filtered_maps(), vec!["goldrush"]);
            explorer.filter.clear();
        }

        app.world_mut().resource_mut::<TriggerLoad>().0 = true;
        app.update();
        app.update();

        assert_eq!(
            app.world().resource::<CapturedLoads>().0,
            vec!["oasis".to_owned()]
        );
        assert_eq!(
            *app.world().resource::<State<UiScreen>>().get(),
            UiScreen::InGame
        );
        assert!(!app.world().resource::<MapExplorerState>().open);
    }

    #[test]
    fn levelshot_preview_preserves_4_3_16_9_and_square_cc_aspect_ratios() {
        let bounds = egui::Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(200.0, 124.0));

        // 4:3 levelshot (512x384) fits height and pillar-boxes cleanly.
        let r43 = fit_rect_preserving_aspect(bounds, egui::vec2(512.0, 384.0));
        assert!((r43.width() / r43.height() - 4.0 / 3.0).abs() < 1e-3);
        assert!(r43.width() <= bounds.width() + 1e-3 && r43.height() <= bounds.height() + 1e-3);
        assert!((r43.center() - bounds.center()).length() < 1e-3);

        // 16:9 levelshot (1280x720) fits width and letter-boxes cleanly.
        let r169 = fit_rect_preserving_aspect(bounds, egui::vec2(1280.0, 720.0));
        assert!((r169.width() / r169.height() - 16.0 / 9.0).abs() < 1e-3);
        assert!(r169.width() <= bounds.width() + 1e-3 && r169.height() <= bounds.height() + 1e-3);
        assert!((r169.center() - bounds.center()).length() < 1e-3);

        // Square 1:1 `_cc` command-map fallback stays exact square instead of stretching.
        let r_cc = fit_rect_preserving_aspect(bounds, egui::vec2(512.0, 512.0));
        assert!((r_cc.width() - r_cc.height()).abs() < 1e-3);
        assert!((r_cc.height() - 124.0).abs() < 1e-3);
        assert!((r_cc.center() - bounds.center()).length() < 1e-3);
    }
}
