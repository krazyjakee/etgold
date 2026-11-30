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
use crate::ui::asset_downloader::format_eta;
use crate::ui::connection::{ConnectionDialog, ConnectionUiState, connect_target};
use crate::ui::credits::CreditsUiState;
use crate::ui::state::{
    CvarStore, DownloadOverlayState, GraphicsPreset, GraphicsPresetChangedEvent, ModCompatibility,
    ServerBrowserActionEvent, ServerBrowserState, ServerEntry, ServerSortColumn, UiOverlays,
    UiScreen,
};
use crate::ui::theme::{
    egui_colors, et_button, et_close_x_button, et_compact_titlebar, et_ingame_frame, et_menu_frame,
    et_primary_button, et_progress_bar, et_subwindow, et_subwindow_with_header, et_tab_button,
    et_titlebar, label_quake_colored, quake_colored_layout_job,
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
const DEFAULT_MOTD: &str = "Coming soon";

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
            .list_discoverable_maps()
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

/// One installed mod folder (`FS_GetModList`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModEntry {
    /// Game directory (`fs_game` value).
    pub dir: String,
    /// First line of its `description.txt` (48 bytes max), else the directory name.
    pub description: String,
}

/// Main Menu dialogs: the `ui/quit.menu` confirmation and the `ui/mods.menu` switcher.
#[derive(Resource, Debug, Default)]
pub struct PregameMenuState {
    /// Quit confirmation open.
    pub confirm_quit: bool,
    /// Mods window open.
    pub mods_open: bool,
    /// Installed mods (scanned when the window opens).
    pub mods: Vec<ModEntry>,
    /// Highlighted mod directory.
    pub selected_mod: Option<String>,
}

/// `FS_GetModList`: sub-directories of `fs_homepath` and `fs_basepath` (deduplicated, case
/// insensitive) holding at least one `.pk3`, excluding the base game and dot folders. The
/// description is read from `<dir>/description.txt` (home path first, 48 bytes).
#[must_use]
pub fn list_mods(base_path: Option<&Path>, home_path: Option<&Path>) -> Vec<ModEntry> {
    let roots: Vec<&Path> = [home_path, base_path].into_iter().flatten().collect();
    let mut names: Vec<String> = Vec::new();
    for root in &roots {
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        let mut found: Vec<String> = entries
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        found.sort();
        for name in found {
            if !names.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
                names.push(name);
            }
        }
    }
    let has_pk3 = |dir: &Path| {
        let dir_has_pk3 = |d: &Path| {
            std::fs::read_dir(d).is_ok_and(|entries| {
                entries.filter_map(Result::ok).any(|e| {
                    Path::new(&e.file_name())
                        .extension()
                        .is_some_and(|x| x.eq_ignore_ascii_case("pk3"))
                })
            })
        };
        dir_has_pk3(dir) || dir_has_pk3(&dir.join(etgold_vfs::DLCACHE_DIR))
    };
    names
        .into_iter()
        .filter(|n| {
            !n.starts_with('.') && !n.eq_ignore_ascii_case(crate::net_features::sysinfo::BASE_GAME)
        })
        .filter(|n| roots.iter().any(|r| has_pk3(&r.join(n))))
        .map(|dir| {
            let description = roots
                .iter()
                .find_map(|r| std::fs::read(r.join(&dir).join("description.txt")).ok())
                .map(|bytes| {
                    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(48)]).into_owned();
                    text.lines().next().unwrap_or_default().trim().to_owned()
                })
                .filter(|d| !d.is_empty())
                .unwrap_or_else(|| dir.clone());
            ModEntry { dir, description }
        })
        .collect()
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
            if !row_cache.valid {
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

impl PregameMenuState {
    /// Opens the Mods window, rescanning `fs_homepath` / `fs_basepath`.
    pub fn open_mods(&mut self, cvars: &etgold_cvar::CvarRegistry) {
        let path = |name: &str| {
            cvars
                .get_str(name)
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(PathBuf::from)
        };
        self.mods = list_mods(
            path("fs_basepath").as_deref(),
            path("fs_homepath").as_deref(),
        );
        self.selected_mod = None;
        self.mods_open = true;
        self.confirm_quit = false;
    }
}

/// `fs_game` value applied by the Mods window for `dir` (the base game resets to `etmain`).
#[must_use]
pub fn mod_fs_game(dir: Option<&str>) -> &str {
    dir.map(str::trim)
        .filter(|d| !d.is_empty())
        .unwrap_or(crate::net_features::sysinfo::BASE_GAME)
}

fn mod_entry_layout_job(
    entry: &ModEntry,
    font_id: egui::FontId,
    default_color: egui::Color32,
) -> egui::text::LayoutJob {
    let plain_format = |color| egui::TextFormat {
        font_id: font_id.clone(),
        color,
        ..Default::default()
    };
    let clean_desc = strip_colors(&entry.description);
    let clean_trimmed = clean_desc.trim();
    if entry.description.eq_ignore_ascii_case(&entry.dir) || clean_trimmed.is_empty() {
        let mut job = egui::text::LayoutJob::default();
        job.append(&entry.dir, 0.0, plain_format(default_color));
        return job;
    }

    let mut job = quake_colored_layout_job(&entry.description, font_id.clone(), default_color);
    if !clean_trimmed.eq_ignore_ascii_case(&entry.dir) {
        job.append(
            &format!(" ({})", entry.dir),
            0.0,
            plain_format(default_color),
        );
    }
    job
}

/// Quit confirmation (`ui/quit.menu`) and Mods (`ui/mods.menu`) windows.
fn render_pregame_dialogs(
    ctx: &egui::Context,
    pregame: &mut PregameMenuState,
    cvars: &mut CvarStore,
    app_exit: &mut MessageWriter<AppExit>,
) {
    if !pregame.confirm_quit && !pregame.mods_open {
        return;
    }
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        pregame.confirm_quit = false;
        pregame.mods_open = false;
        return;
    }
    if pregame.confirm_quit {
        let modal_w = 320.0;
        let modal_frame =
            et_ingame_frame().fill(egui::Color32::from_rgba_premultiplied(12, 15, 13, 246));
        egui::Window::new("etgold_quit_confirm")
            .id(egui::Id::new("etgold_quit_confirm"))
            .title_bar(false)
            .frame(modal_frame)
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .collapsible(false)
            .resizable(false)
            .default_width(modal_w)
            .min_width(modal_w)
            .max_width(modal_w)
            .show(ctx, |ui| {
                ui.set_width(modal_w - 14.0);
                et_titlebar(ui, &tr("EXIT"), |_| {});
                ui.add_space(8.0);
                ui.vertical_centered(|ui| {
                    ui.label(
                        egui::RichText::new(tr("Exit Wolfenstein: Enemy Territory?"))
                            .monospace()
                            .size(12.0)
                            .color(egui_colors::ET_TEXT_HOVER),
                    );
                });
                ui.add_space(10.0);
                let btn_w = ((ui.available_width() - 8.0) * 0.5).clamp(100.0, 148.0);
                ui.horizontal(|ui| {
                    if et_button(ui, &tr("YES"), egui::vec2(btn_w, 24.0)).clicked() {
                        app_exit.write(AppExit::Success);
                        pregame.confirm_quit = false;
                    }
                    if et_button(ui, &tr("NO"), egui::vec2(btn_w, 24.0)).clicked() {
                        pregame.confirm_quit = false;
                    }
                });
            });
        return;
    }

    let current = cvars
        .0
        .get_str("fs_game")
        .map(str::trim)
        .filter(|g| !g.is_empty())
        .unwrap_or(crate::net_features::sysinfo::BASE_GAME)
        .to_owned();
    let mut load: Option<String> = None;
    egui::Window::new("etgold_mods_menu")
        .id(egui::Id::new("etgold_mods_menu"))
        .title_bar(false)
        .frame(et_ingame_frame())
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .fixed_size(egui::vec2(360.0, 300.0))
        .show(ctx, |ui| {
            et_titlebar(ui, &tr("MODS"), |ui| {
                if et_button(ui, &tr("BACK"), egui::vec2(64.0, 18.0)).clicked() {
                    pregame.mods_open = false;
                }
            });
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new(format!("{} {current}", tr("Current game:")))
                    .size(11.5)
                    .color(egui_colors::TEXT_MUTED),
            );
            ui.add_space(4.0);
            et_subwindow(ui, &tr("INSTALLED MODS"), |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("etgold_mods_list")
                    .max_height(180.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        let font_id = egui::TextStyle::Button.resolve(ui.style());
                        let base = crate::net_features::sysinfo::BASE_GAME;
                        let base_selected = pregame.selected_mod.is_none();
                        let base_color = if base_selected {
                            egui_colors::ET_TEXT_HOVER
                        } else {
                            egui_colors::ET_TEXT_BUTTON
                        };
                        let base_text = format!("Wolfenstein: Enemy Territory ({base})");
                        let base_label = egui::RichText::new(base_text)
                            .font(font_id.clone())
                            .color(base_color);
                        if ui.selectable_label(base_selected, base_label).clicked() {
                            pregame.selected_mod = None;
                        }
                        for m in &pregame.mods {
                            let selected = pregame.selected_mod.as_deref() == Some(m.dir.as_str());
                            let text_color = if selected {
                                egui_colors::ET_TEXT_HOVER
                            } else {
                                egui_colors::ET_TEXT_BUTTON
                            };
                            let label = mod_entry_layout_job(m, font_id.clone(), text_color);
                            if ui.selectable_label(selected, label).clicked() {
                                pregame.selected_mod = Some(m.dir.clone());
                            }
                        }
                        if pregame.mods.is_empty() {
                            ui.label(
                                egui::RichText::new(tr("No mods with .pk3 files found."))
                                    .size(11.0)
                                    .color(egui_colors::TEXT_MUTED),
                            );
                        }
                    });
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let target = mod_fs_game(pregame.selected_mod.as_deref()).to_owned();
                let can_load = !target.eq_ignore_ascii_case(&current);
                let resp = ui.add_enabled_ui(can_load, |ui| {
                    et_primary_button(ui, &tr("LOAD"), egui::vec2(100.0, 24.0))
                });
                if resp.inner.clicked() {
                    load = Some(target);
                }
            });
        });
    if let Some(game) = load {
        // `fs_game` is `CVAR_INIT`: the config system remounts the VFS and re-executes the
        // game folder's `etconfig.cfg` (`FS_Restart`) when it changes.
        let _ = cvars.0.force_set("fs_game", &game);
        pregame.mods_open = false;
    }
}

#[allow(clippy::too_many_arguments)]
fn render_main_menu(
    ctx: &egui::Context,
    cvars: &CvarStore,
    mut credits: Option<&mut CreditsUiState>,
    map_explorer: &mut MapExplorerState,
    pregame: &mut PregameMenuState,
    next_screen: &mut NextState<UiScreen>,
    overlays: &mut UiOverlays,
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
                        egui::FontId::monospace(12.0),
                        egui_colors::ET_TEXT_HOVER,
                    ));
                });
            }
            ui.add_space(5.0);

            let btn_size = egui::vec2(ui.available_width().max(168.0), 23.0);
            if et_button(ui, &tr("PLAY"), btn_size).clicked() {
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
            if et_button(ui, &tr("MODS"), btn_size).clicked() {
                pregame.open_mods(&cvars.0);
            }
            ui.add_space(3.0);
            if et_button(ui, &tr("CREDITS"), btn_size).clicked()
                && let Some(credits) = credits.as_mut()
            {
                credits.show_credits = !credits.show_credits;
            }
            ui.add_space(7.0);
            if et_button(ui, &tr("EXIT"), btn_size).clicked() {
                pregame.confirm_quit = true;
                pregame.mods_open = false;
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
                if et_close_x_button(ui).clicked() {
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
                                    "High fidelity HDR, SSAO, FXAA, Bloom, tighter 2K CSM shadows."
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

    /// `ui_browserShow*` cvar value (`0` any, `1` only with, `2` only without).
    #[must_use]
    pub const fn from_cvar(value: i32) -> Self {
        match value {
            1 => Self::With,
            2 => Self::Without,
            _ => Self::Any,
        }
    }

    /// Inverse of [`Self::from_cvar`].
    #[must_use]
    pub const fn to_cvar(self) -> i32 {
        match self {
            Self::Any => 0,
            Self::With => 1,
            Self::Without => 2,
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
    /// `ui_browserShowPure` (`sv_pure`).
    pub pure: TriFilter,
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
            && self.pure.passes(entry.pure)
            && matches_include_exclude(&entry.map_name, &self.map_include, &self.map_exclude)
            && matches_include_exclude(
                &strip_colors(&entry.hostname),
                &self.name_include,
                &self.name_exclude,
            )
    }
}

/// `ui_browserShow*` tri-state cvars, in [`BrowserFilters::tri_filters_mut`] order.
pub const BROWSER_TRI_CVARS: [&str; 8] = [
    "ui_browserShowHumans",
    "ui_browserShowPasswordProtected",
    "ui_browserShowFriendlyFire",
    "ui_browserShowAntilag",
    "ui_browserShowMaxlives",
    "ui_browserShowWeaponsRestricted",
    "ui_browserShowTeamBalanced",
    "ui_browserShowPure",
];

/// Free-text filter cvars (`ui_browserMapFilter` is ET:Legacy's; the rest are ETGold's), in
/// [`BrowserFilters::text_filters_mut`] order.
pub const BROWSER_TEXT_CVARS: [&str; 4] = [
    "ui_browserMapFilter",
    "ui_browserMapExclude",
    "ui_browserNameFilter",
    "ui_browserNameExclude",
];

impl BrowserFilters {
    /// The tri-state filters, in [`BROWSER_TRI_CVARS`] order.
    pub fn tri_filters_mut(&mut self) -> [&mut TriFilter; 8] {
        [
            &mut self.humans,
            &mut self.password,
            &mut self.friendly_fire,
            &mut self.antilag,
            &mut self.maxlives,
            &mut self.weapons_restricted,
            &mut self.balanced_teams,
            &mut self.pure,
        ]
    }

    /// The include / exclude text filters, in [`BROWSER_TEXT_CVARS`] order.
    pub fn text_filters_mut(&mut self) -> [&mut String; 4] {
        [
            &mut self.map_include,
            &mut self.map_exclude,
            &mut self.name_include,
            &mut self.name_exclude,
        ]
    }
}

/// `ui_netSource` value of a source tab (`AS_LOCAL` 0, `AS_GLOBAL` 1, `AS_FAVORITES` 2; ETGold
/// adds 3 for Recent).
#[must_use]
pub const fn net_source_cvar(source: BrowserSource) -> i32 {
    match source {
        BrowserSource::Lan => 0,
        BrowserSource::Internet => 1,
        BrowserSource::Favourites => 2,
        BrowserSource::Recent => 3,
    }
}

/// Inverse of [`net_source_cvar`] (unknown values fall back to Internet, the ET:Legacy default).
#[must_use]
pub const fn net_source_from_cvar(value: i32) -> BrowserSource {
    match value {
        0 => BrowserSource::Lan,
        2 => BrowserSource::Favourites,
        3 => BrowserSource::Recent,
        _ => BrowserSource::Internet,
    }
}

/// Server browser settings persisted in archived `ui_*` cvars across restarts (ET:Legacy
/// `ui_netSource`, `ui_joinGametype`, `ui_browserShow*`, `ui_browserMapFilter`, plus ETGold's
/// empty/full, compatibility, ping and name filters).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BrowserPrefs {
    /// Source tab.
    pub source: BrowserSource,
    /// Extra filters (gametype, tri-states, include / exclude lists).
    pub filters: BrowserFilters,
    /// `ui_browserHideEmpty`.
    pub hide_empty: bool,
    /// `ui_browserHideFull`.
    pub hide_full: bool,
    /// `ui_browserCompatibleOnly`.
    pub compatible_only: bool,
    /// `ui_browserMaxPing` (`0` = unlimited).
    pub max_ping_ms: u32,
}

impl BrowserPrefs {
    /// Registers the archived cvars with the ETGold browser defaults.
    pub fn register_cvars(reg: &mut etgold_cvar::CvarRegistry) {
        let a = etgold_cvar::CvarFlags::ARCHIVE;
        let defaults = Self::from_state(&ServerBrowserState::default(), &BrowserExtras::default());
        let _ = reg.register_i32("ui_netSource", net_source_cvar(defaults.source), a);
        let _ = reg.register_i32("ui_joinGametype", -1, a);
        for name in BROWSER_TRI_CVARS {
            let _ = reg.register_i32(name, 0, a);
        }
        for name in BROWSER_TEXT_CVARS {
            let _ = reg.register(name, "", a);
        }
        let _ = reg.register_i32("ui_browserHideEmpty", i32::from(defaults.hide_empty), a);
        let _ = reg.register_i32("ui_browserHideFull", i32::from(defaults.hide_full), a);
        let _ = reg.register_i32(
            "ui_browserCompatibleOnly",
            i32::from(defaults.compatible_only),
            a,
        );
        let max_ping = i32::try_from(defaults.max_ping_ms).unwrap_or(i32::MAX);
        let _ = reg.register_i32("ui_browserMaxPing", max_ping, a);
    }

    /// Reads the persisted settings.
    #[must_use]
    pub fn from_cvars(reg: &etgold_cvar::CvarRegistry) -> Self {
        let int = |name: &str, default: i32| reg.get_i32(name).unwrap_or(default);
        let mut filters = BrowserFilters {
            gametype: Some(int("ui_joinGametype", -1))
                .filter(|g| usize::try_from(*g).is_ok_and(|g| g < GAMETYPES.len())),
            ..BrowserFilters::default()
        };
        for (slot, name) in filters.tri_filters_mut().into_iter().zip(BROWSER_TRI_CVARS) {
            *slot = TriFilter::from_cvar(int(name, 0));
        }
        for (slot, name) in filters
            .text_filters_mut()
            .into_iter()
            .zip(BROWSER_TEXT_CVARS)
        {
            reg.get_str(name).unwrap_or_default().clone_into(slot);
        }
        Self {
            source: net_source_from_cvar(int("ui_netSource", 1)),
            filters,
            hide_empty: int("ui_browserHideEmpty", 0) != 0,
            hide_full: int("ui_browserHideFull", 0) != 0,
            compatible_only: int("ui_browserCompatibleOnly", 1) != 0,
            max_ping_ms: int("ui_browserMaxPing", 250).max(0).unsigned_abs(),
        }
    }

    /// Captures the live browser settings.
    #[must_use]
    pub fn from_state(browser: &ServerBrowserState, extras: &BrowserExtras) -> Self {
        Self {
            source: extras.source,
            filters: extras.filters.clone(),
            hide_empty: browser.filter_non_empty,
            hide_full: browser.filter_not_full,
            compatible_only: browser.filter_compatible_only,
            max_ping_ms: browser.max_ping_ms,
        }
    }

    /// Applies the settings to the live browser state.
    pub fn apply_to(&self, browser: &mut ServerBrowserState, extras: &mut BrowserExtras) {
        extras.source = self.source;
        browser.lan_mode = self.source == BrowserSource::Lan;
        extras.filters.clone_from(&self.filters);
        browser.filter_non_empty = self.hide_empty;
        browser.filter_not_full = self.hide_full;
        browser.filter_compatible_only = self.compatible_only;
        browser.max_ping_ms = self.max_ping_ms;
    }

    /// Writes every setting that differs from `previous` into the cvars.
    pub fn write_cvars(&self, previous: &Self, reg: &mut etgold_cvar::CvarRegistry) {
        if self.source != previous.source {
            let _ = reg.set_i32("ui_netSource", net_source_cvar(self.source));
        }
        if self.filters.gametype != previous.filters.gametype {
            let _ = reg.set_i32("ui_joinGametype", self.filters.gametype.unwrap_or(-1));
        }
        let mut now = self.filters.clone();
        let mut before = previous.filters.clone();
        for ((cur, old), name) in now
            .tri_filters_mut()
            .into_iter()
            .zip(before.tri_filters_mut())
            .zip(BROWSER_TRI_CVARS)
        {
            if cur != old {
                let _ = reg.set_i32(name, cur.to_cvar());
            }
        }
        for ((cur, old), name) in now
            .text_filters_mut()
            .into_iter()
            .zip(before.text_filters_mut())
            .zip(BROWSER_TEXT_CVARS)
        {
            if cur != old {
                let _ = reg.set(name, cur);
            }
        }
        for (cur, old, name) in [
            (self.hide_empty, previous.hide_empty, "ui_browserHideEmpty"),
            (self.hide_full, previous.hide_full, "ui_browserHideFull"),
            (
                self.compatible_only,
                previous.compatible_only,
                "ui_browserCompatibleOnly",
            ),
        ] {
            if cur != old {
                let _ = reg.set_i32(name, i32::from(cur));
            }
        }
        if self.max_ping_ms != previous.max_ping_ms {
            let max_ping = i32::try_from(self.max_ping_ms).unwrap_or(i32::MAX);
            let _ = reg.set_i32("ui_browserMaxPing", max_ping);
        }
    }
}

/// `Startup`: registers the archived browser `ui_*` cvars ([`BrowserPrefs`]).
fn register_browser_cvars_system(mut cvars: ResMut<CvarStore>) {
    BrowserPrefs::register_cvars(&mut cvars.0);
}

/// Last [`BrowserPrefs`] exchanged with the cvars and the cvar generation it was read at.
#[derive(Default)]
pub struct BrowserPrefsSync {
    synced: Option<(u64, BrowserPrefs)>,
}

/// `Update`: loads the browser source / filters from the archived `ui_*` cvars once the configs
/// ran (and whenever the console / a profile changes them), and writes UI changes back.
pub fn sync_browser_prefs_system(
    mut cvars: ResMut<CvarStore>,
    config: Option<Res<ConfigState>>,
    mut browser: ResMut<ServerBrowserState>,
    mut extras: ResMut<BrowserExtras>,
    mut sync: Local<BrowserPrefsSync>,
) {
    if !config.is_some_and(|c| c.is_loaded()) {
        return;
    }
    let generation = cvars.0.generation();
    let Some((seen, synced)) = sync.synced.as_mut() else {
        let prefs = BrowserPrefs::from_cvars(&cvars.0);
        prefs.apply_to(&mut browser, &mut extras);
        sync.synced = Some((generation, prefs));
        return;
    };
    if *seen != generation {
        *seen = generation;
        let from_cvars = BrowserPrefs::from_cvars(&cvars.0);
        if from_cvars != *synced {
            from_cvars.apply_to(&mut browser, &mut extras);
            *synced = from_cvars;
            return;
        }
    }
    if browser.is_changed() || extras.is_changed() {
        let now = BrowserPrefs::from_state(&browser, &extras);
        if now != *synced {
            now.write_cvars(synced, &mut cvars.0);
            *seen = cvars.0.generation();
            *synced = now;
        }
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

/// Returns `true` when `browser.servers` holds no Internet (`Global`) rows (ignoring `Lan` and
/// `Manual` favourite/recent rows).
#[must_use]
pub fn internet_servers_empty(browser: &ServerBrowserState, extras: &BrowserExtras) -> bool {
    !browser.servers.iter().any(|s| {
        !matches!(
            extras.row_sources.get(&s.address),
            Some(ServerSource::Lan | ServerSource::Manual)
        )
    })
}

/// Returns `true` when `browser.servers` holds no LAN rows.
#[must_use]
fn lan_servers_empty(browser: &ServerBrowserState, extras: &BrowserExtras) -> bool {
    !browser
        .servers
        .iter()
        .any(|s| extras.row_sources.get(&s.address) == Some(&ServerSource::Lan))
}

/// Saved addresses for `Favourites` / `Recent` that are not currently cached in `browser.servers`.
fn uncached_saved_addresses(
    source: BrowserSource,
    browser: &ServerBrowserState,
    extras: &BrowserExtras,
) -> Vec<SocketAddr> {
    let candidates: Vec<SocketAddr> = match source {
        BrowserSource::Favourites => browser.favorites.iter().copied().collect(),
        BrowserSource::Recent => extras.recent.iter().map(|(a, _)| *a).collect(),
        BrowserSource::Internet | BrowserSource::Lan => return Vec::new(),
    };
    candidates
        .into_iter()
        .filter(|addr| !browser.servers.iter().any(|s| s.address == *addr))
        .collect()
}

/// `OnEnter(UiScreen::ServerBrowser)`: automatically triggers a master server list refresh when
/// the Internet server list is empty or stale so clicking `PLAY` never opens an empty browser
/// (#120).
pub fn auto_refresh_server_browser_on_enter_system(
    mut browser: ResMut<ServerBrowserState>,
    extras: Res<BrowserExtras>,
    mut actions: MessageWriter<ServerBrowserActionEvent>,
) {
    if should_auto_refresh_master_list(
        extras.source,
        internet_servers_empty(&browser, &extras),
        extras.last_refresh.map(|at| at.elapsed()),
    ) {
        browser.status_message = "Querying Protocol 84 master servers...".to_owned();
        actions.write(ServerBrowserActionEvent::RefreshMasterList);
    }
}

/// `OnEnter(UiScreen::ServerBrowser)`: triggers a LAN scan when entering on the Local tab with
/// no LAN rows, or pings uncached Favourites / Recent servers so they populate live info promptly.
pub fn auto_ping_saved_servers_on_enter_system(
    mut browser: ResMut<ServerBrowserState>,
    extras: Res<BrowserExtras>,
    mut actions: MessageWriter<ServerBrowserActionEvent>,
    mut pings: MessageWriter<BrowserPingRequest>,
) {
    match extras.source {
        BrowserSource::Internet => {}
        BrowserSource::Lan => {
            if lan_servers_empty(&browser, &extras) {
                browser.status_message = "Searching the local network...".to_owned();
                actions.write(ServerBrowserActionEvent::RefreshLan);
            }
        }
        BrowserSource::Favourites | BrowserSource::Recent => {
            let missing = uncached_saved_addresses(extras.source, &browser, &extras);
            if !missing.is_empty() {
                pings.write(BrowserPingRequest {
                    addresses: missing,
                    with_status: false,
                });
            }
        }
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

/// Resolves the persistence file path for browser lists (`favourites.dat` / `recentservers.dat`)
/// under the base game (`etmain`) directory so favourites and recently joined servers persist
/// across `fs_game` mod switches (e.g. joining a `legacy` server and later returning to `etmain`
/// or restarting). Falls back to `<fs_homepath>/etmain/<file>` when no `cl_profile` is active yet
/// (#318).
#[must_use]
pub fn browser_list_file(cvars: &etgold_cvar::CvarRegistry, file: &str) -> Option<PathBuf> {
    let home = cvars
        .get_str("fs_homepath")
        .map(str::trim)
        .filter(|h| !h.is_empty())?;
    let base_dir = Path::new(home).join(crate::net_features::sysinfo::BASE_GAME);
    if let Some(name) = profile::active_profile(cvars) {
        Some(profile::profile_dir(&base_dir, &name).join(file))
    } else {
        Some(base_dir.join(file))
    }
}

/// Legacy mod-scoped path (`<fs_homepath>/<fs_game>/profiles/<name>/<file>`) used for one-way
/// migration when `fs_game` differs from `etmain`.
fn legacy_mod_list_file(
    cvars: &etgold_cvar::CvarRegistry,
    file: &str,
    canonical_path: &Path,
) -> Option<PathBuf> {
    profile::active_profile_file(cvars, file)
        .or_else(|| crate::cmd::home_game_dir(cvars).map(|dir| dir.join(file)))
        .filter(|p| p != canonical_path)
}

/// `Update`: loads the active profile's favourites / recents once the configs have run, and
/// writes them back whenever they change.
pub fn persist_browser_lists_system(
    cvars: Res<CvarStore>,
    config: Option<Res<ConfigState>>,
    mut browser: ResMut<ServerBrowserState>,
    mut extras: ResMut<BrowserExtras>,
    mut pending_save: Local<bool>,
) {
    if browser.is_changed() || extras.is_changed() {
        *pending_save = true;
    }
    if !config.is_some_and(|c| c.is_loaded()) {
        return;
    }
    let (Some(favourites_path), Some(recent_path)) = (
        browser_list_file(&cvars.0, profile::FAVOURITES_FILE),
        browser_list_file(&cvars.0, RECENT_FILE),
    ) else {
        return;
    };

    let stale = extras
        .persisted
        .as_ref()
        .is_none_or(|p| p.favourites_path != favourites_path || p.recent_path != recent_path);
    if stale {
        let switched_profile = extras.persisted.as_ref().is_some_and(|prev| {
            prev.recent_path
                .parent()
                .and_then(|p| p.parent())
                .and_then(|p| p.file_name())
                == Some(std::ffi::OsStr::new(profile::PROFILES_DIR))
        });

        let disk_favourites = read_list(&favourites_path);
        let mut favourites = disk_favourites.clone();
        if let Some(mod_fav) =
            legacy_mod_list_file(&cvars.0, profile::FAVOURITES_FILE, &favourites_path)
        {
            for (addr, name) in read_list(&mod_fav) {
                if !favourites.iter().any(|(a, _)| *a == addr) {
                    favourites.push((addr, name));
                }
            }
        }

        let disk_recent = read_list(&recent_path);
        let mut merged_recent = disk_recent.clone();
        if let Some(mod_recent) = legacy_mod_list_file(&cvars.0, RECENT_FILE, &recent_path) {
            for (addr, name) in read_list(&mod_recent) {
                if !merged_recent.iter().any(|(a, _)| *a == addr) {
                    merged_recent.push((addr, name));
                }
            }
            merged_recent.truncate(MAX_RECENT);
        }

        let pre_load_recent = std::mem::take(&mut extras.recent);
        if switched_profile {
            browser.favorites = favourites.iter().map(|(a, _)| *a).collect();
            extras.favourite_names = favourites
                .iter()
                .filter(|(_, n)| !n.is_empty())
                .cloned()
                .collect();
            extras.recent = merged_recent;
        } else {
            for (addr, _) in &favourites {
                browser.favorites.insert(*addr);
            }
            for (addr, name) in &favourites {
                if !name.is_empty() {
                    extras
                        .favourite_names
                        .entry(*addr)
                        .or_insert_with(|| name.clone());
                }
            }
            // Preserve any server already recorded in memory before the disk list loaded (e.g.
            // `+connect` or joining before config load settled) by merging newest-first (#318).
            for (addr, name) in pre_load_recent.into_iter().rev() {
                push_recent(&mut merged_recent, addr, &name);
            }
            extras.recent = merged_recent;
        }

        if extras.recent != disk_recent {
            write_list(&recent_path, &extras.recent);
        }
        let favourites = extras.favourites_snapshot(&browser);
        let mut disk_fav_addrs: Vec<SocketAddr> = disk_favourites.iter().map(|(a, _)| *a).collect();
        disk_fav_addrs.sort_by_key(ToString::to_string);
        if favourites.iter().map(|(a, _)| *a).ne(disk_fav_addrs) {
            write_list(&favourites_path, &favourites);
        }
        let recent = extras.recent.clone();
        extras.persisted = Some(PersistedLists {
            favourites_path,
            recent_path,
            favourites,
            recent,
        });
        *pending_save = false;
        return;
    }

    if !*pending_save {
        return;
    }
    *pending_save = false;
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

/// `Update`: records the server the client joined in the recent list (as soon as connected,
/// primed, or active, and refreshes the hostname once `CS_SERVERINFO` arrives, #318).
pub fn track_recent_server_system(
    session: Option<Res<ClientGameSession>>,
    browser: Res<ServerBrowserState>,
    mut extras: ResMut<BrowserExtras>,
    mut last: Local<Option<(SocketAddr, String)>>,
) {
    let active = session.as_deref().and_then(|s| {
        s.net
            .as_ref()
            .filter(|n| {
                matches!(
                    n.state(),
                    ConnectionState::Connected | ConnectionState::Primed | ConnectionState::Active
                )
            })
            .and_then(NetClient::server_addr)
            .map(etgold_net::browser::canonical)
            .map(|addr| (addr, s.cgame.state.match_info.hostname.clone()))
    });
    match active {
        Some((addr, hostname)) => {
            let resolved_name = if hostname.is_empty() {
                browser
                    .servers
                    .iter()
                    .find(|s| s.address == addr)
                    .map(|s| s.hostname.clone())
                    .or_else(|| extras.known_name(addr).map(str::to_owned))
                    .unwrap_or_default()
            } else {
                hostname
            };
            let need_record = match last.as_ref() {
                None => true,
                Some((prev_addr, prev_name)) => {
                    *prev_addr != addr || (!resolved_name.is_empty() && *prev_name != resolved_name)
                }
            };
            if need_record {
                *last = Some((addr, resolved_name.clone()));
                push_recent(&mut extras.recent, addr, &resolved_name);
            }
        }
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

/// `gametype` of `addr` from its `getinfo` reply.
fn server_gametype(extras: &BrowserExtras, addr: SocketAddr) -> Option<i32> {
    extras
        .infos
        .get(&addr)
        .and_then(|i| i.get("gametype"))
        .and_then(|v| v.trim().parse::<i32>().ok())
}

/// Stable sort of browser rows by `column` (every column, every source tab); `gametype` looks up
/// a server's `g_gametype` (unknown types sort last when ascending).
pub fn sort_rows(
    rows: &mut [ServerEntry],
    column: ServerSortColumn,
    ascending: bool,
    gametype: impl Fn(SocketAddr) -> Option<i32>,
) {
    let order = |ord: std::cmp::Ordering| if ascending { ord } else { ord.reverse() };
    match column {
        ServerSortColumn::Ping => rows.sort_by(|a, b| order(a.ping_ms.cmp(&b.ping_ms))),
        ServerSortColumn::Players => rows.sort_by(|a, b| {
            order(
                a.human_players
                    .cmp(&b.human_players)
                    .then_with(|| a.total_players().cmp(&b.total_players())),
            )
        }),
        ServerSortColumn::Name => {
            rows.sort_by_cached_key(|s| strip_colors(&s.hostname).to_ascii_lowercase());
            if !ascending {
                rows.reverse();
            }
        }
        ServerSortColumn::Map => {
            rows.sort_by_cached_key(|s| s.map_name.to_ascii_lowercase());
            if !ascending {
                rows.reverse();
            }
        }
        ServerSortColumn::Mod => {
            rows.sort_by_cached_key(|s| s.fs_game.to_ascii_lowercase());
            if !ascending {
                rows.reverse();
            }
        }
        ServerSortColumn::GameType => {
            rows.sort_by_cached_key(|s| gametype(s.address).unwrap_or(i32::MAX));
            if !ascending {
                rows.reverse();
            }
        }
    }
}

/// Rows shown for the active tab, after every filter and the active sort.
#[must_use]
pub fn visible_rows(browser: &ServerBrowserState, extras: &BrowserExtras) -> Vec<ServerEntry> {
    let mut rows = unsorted_visible_rows(browser, extras);
    // Internet / LAN rows arrive sorted by `filtered_and_sorted` except for the gametype column,
    // which needs the `getinfo` replies; Favourites / Recent are sorted here.
    if extras.source == BrowserSource::Favourites
        || extras.source == BrowserSource::Recent
        || browser.sort_by == ServerSortColumn::GameType
    {
        sort_rows(&mut rows, browser.sort_by, browser.sort_ascending, |addr| {
            server_gametype(extras, addr)
        });
    }
    rows
}

fn unsorted_visible_rows(browser: &ServerBrowserState, extras: &BrowserExtras) -> Vec<ServerEntry> {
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
            let mut by_addr: HashMap<SocketAddr, &ServerEntry> =
                HashMap::with_capacity(browser.servers.len());
            for server in &browser.servers {
                by_addr.entry(server.address).or_insert(server);
            }
            let needle = browser.search_text.trim().to_ascii_lowercase();
            addrs
                .into_iter()
                .map(|addr| {
                    by_addr
                        .get(&addr)
                        .copied()
                        .cloned()
                        .unwrap_or_else(|| placeholder_entry(addr, extras.known_name(addr)))
                })
                .filter(|s| {
                    needle.is_empty()
                        || strip_colors(&s.hostname)
                            .to_ascii_lowercase()
                            .contains(&needle)
                        || s.map_name.to_ascii_lowercase().contains(&needle)
                        || s.fs_game.to_ascii_lowercase().contains(&needle)
                })
                .collect()
        }
    }
}

/// Zero-allocation ASCII case-insensitive string comparator for sorting server info keys.
fn cmp_ascii_ignore_case(a: &str, b: &str) -> std::cmp::Ordering {
    a.bytes()
        .map(|byte| byte.to_ascii_lowercase())
        .cmp(b.bytes().map(|byte| byte.to_ascii_lowercase()))
        .then_with(|| a.cmp(b))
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
                pairs.sort_unstable_by(|(a, _), (b, _)| cmp_ascii_ignore_case(a, b));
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
                egui_colors::ET_TEXT_HOVER
            };
            if ui
                .selectable_label(
                    *value != TriFilter::Any,
                    egui::RichText::new(label)
                        .monospace()
                        .size(11.0)
                        .color(text_color),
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
                    .monospace()
                    .size(11.0),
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
            egui_colors::ET_TEXT_HOVER
        } else {
            egui_colors::ET_TEXT_BUTTON
        };
        if ui
            .selectable_label(
                *checked,
                egui::RichText::new(label)
                    .monospace()
                    .size(11.0)
                    .color(color),
            )
            .clicked()
        {
            toggled = true;
        }
    } else if ui
        .selectable_label(
            *checked,
            egui::RichText::new(format!("{} {label}", if *checked { "[✔]" } else { "[ ]" }))
                .monospace()
                .size(11.0),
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
                if et_close_x_button(ui).clicked() {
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
                if et_close_x_button(ui).clicked() {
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
    let palette = crate::ui::theme::EtButtonPalette {
        stroke: egui_colors::ET_BORDER,
        text: if active {
            egui_colors::TEXT_PARCHMENT
        } else {
            egui_colors::ET_TEXT_HEADER
        },
        ..crate::ui::theme::EtButtonPalette::tab(active)
    };
    let resp = crate::ui::theme::et_styled_button(
        ui,
        &text,
        11.0,
        egui::vec2(width, 20.0),
        palette,
        (!sortable).then_some(egui::Sense::hover()),
    );
    if sortable {
        crate::ui::theme::wire_ui_button_audio(ui, &resp, crate::audio::UiAudioCue::Select);
    }
    resp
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
    let mut switched_source: Option<BrowserSource> = None;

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
                                egui::FontId::monospace(11.5),
                                egui_colors::ET_TEXT_HOVER,
                            ));
                        });
                        ui.add_space(4.0);

                        let mut reset_filters = false;
                        et_subwindow_with_header(
                            ui,
                            &tr("FILTERS"),
                            |ui| {
                                let reset_resp = crate::ui::theme::et_styled_button(
                                    ui,
                                    &tr("RESET"),
                                    10.5,
                                    egui::vec2(48.0, 15.0),
                                    crate::ui::theme::EtButtonPalette::STANDARD,
                                    None,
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
                                        if et_tab_button(ui, &tr(label), active, size).clicked()
                                            && extras.source != source
                                        {
                                            extras.source = source;
                                            switched_source = Some(source);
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
                                    tri_filter_row(
                                        &mut cols[1],
                                        textures,
                                        "ui/assets/filter_pure",
                                        &tr("Pure"),
                                        &mut extras.filters.pure,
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
                    let refresh_resp = crate::ui::theme::et_styled_button(
                        ui,
                        &tr("REFRESH"),
                        10.5,
                        egui::vec2(58.0, 15.0),
                        crate::ui::theme::EtButtonPalette::STANDARD,
                        None,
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
                        if column_header_tab(
                            ui,
                            &tr("TYPE"),
                            w_type,
                            sort_by == ServerSortColumn::GameType,
                            asc,
                            true,
                        )
                        .clicked()
                        {
                            browser.set_sort(ServerSortColumn::GameType);
                        }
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
                        if column_header_tab(
                            ui,
                            &tr("MOD"),
                            w_mod,
                            sort_by == ServerSortColumn::Mod,
                            asc,
                            true,
                        )
                        .clicked()
                        {
                            browser.set_sort(ServerSortColumn::Mod);
                        }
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
                                let row_resp = ui
                                    .interact(
                                        data_rect,
                                        ui.id().with(("srv_row", srv.address)),
                                        egui::Sense::click(),
                                    )
                                    .on_hover_ui(|ui| {
                                        let hover_tip = match &srv.compatibility {
                                            ModCompatibility::Compatible => {
                                                format!("{}  (double-click to join)", srv.address)
                                            }
                                            ModCompatibility::Unsupported { reason, .. } => {
                                                format!("{}  — {reason}", srv.address)
                                            }
                                        };
                                        ui.label(hover_tip);
                                    });

                                if selected {
                                    ui.painter().rect_filled(
                                        row_rect,
                                        egui::CornerRadius::ZERO,
                                        egui_colors::ET_COLUMN_ACTIVE_HOVER,
                                    );
                                    ui.painter().rect_stroke(
                                        row_rect,
                                        egui::CornerRadius::ZERO,
                                        egui::Stroke::new(1.0, egui_colors::ET_BORDER_HOVER),
                                        egui::StrokeKind::Inside,
                                    );
                                } else if row_resp.hovered() {
                                    ui.painter().rect_filled(
                                        row_rect,
                                        egui::CornerRadius::ZERO,
                                        egui_colors::BG_HOVER,
                                    );
                                } else {
                                    ui.painter().rect_filled(
                                        row_rect,
                                        egui::CornerRadius::ZERO,
                                        if idx % 2 == 1 {
                                            egui_colors::ET_ROW_ALT
                                        } else {
                                            egui_colors::ET_ROW_DARK
                                        },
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
                                                egui::RichText::new("PW")
                                                    .size(10.5)
                                                    .strong()
                                                    .monospace()
                                                    .color(egui_colors::ACCENT_GOLD),
                                            )
                                            .on_hover_text("Password protected");
                                        }
                                    }
                                    if srv.pure {
                                        cell.label(
                                            egui::RichText::new("P")
                                                .size(10.5)
                                                .strong()
                                                .monospace()
                                                .color(egui_colors::ACCENT_COMPATIBLE),
                                        )
                                        .on_hover_text("Pure server (sv_pure 1)");
                                    }
                                    cell.label(quake_colored_layout_job(
                                        &srv.hostname,
                                        egui::FontId::monospace(11.5),
                                        egui_colors::ET_TEXT_HOVER,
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
                    } else if extras.source != BrowserSource::Favourites {
                        extras.source = BrowserSource::Favourites;
                        switched_source = Some(BrowserSource::Favourites);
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
    } else if let Some(source) = switched_source {
        match source {
            BrowserSource::Internet => {
                if should_auto_refresh_master_list(
                    BrowserSource::Internet,
                    internet_servers_empty(browser, extras),
                    extras.last_refresh.map(|at| at.elapsed()),
                ) {
                    trigger_source_refresh(
                        BrowserSource::Internet,
                        browser,
                        extras,
                        actions,
                        pings,
                    );
                }
            }
            BrowserSource::Lan => {
                if lan_servers_empty(browser, extras) {
                    trigger_source_refresh(BrowserSource::Lan, browser, extras, actions, pings);
                }
            }
            BrowserSource::Favourites | BrowserSource::Recent => {
                let missing = uncached_saved_addresses(source, browser, extras);
                if !missing.is_empty() {
                    pings.write(BrowserPingRequest {
                        addresses: missing,
                        with_status: false,
                    });
                }
            }
        }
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
            et_progress_bar(ui, frac, 18.0, bar_text);

            ui.add_space(6.0);
            let speed_str = format!("{}/s", format_bytes(download.speed_bytes_per_sec as u64));
            let eta_str = match download.eta_secs() {
                Some(secs) => format_eta(secs.ceil().max(0.0) as u64),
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

    #[test]
    fn favourites_and_recent_tabs_honour_every_sort_column() {
        let mut browser = ServerBrowserState::default();
        let mut extras = BrowserExtras::default();
        let a = entry("192.0.2.1:27960", "Bravo", 5, 0);
        let mut b = entry("192.0.2.2:27960", "alpha", 1, 0);
        b.fs_game = "etmain".to_owned();
        b.ping_ms = 90;
        browser.servers = vec![a.clone(), b.clone()];
        browser.favorites = [a.address, b.address].into_iter().collect();
        extras.source = BrowserSource::Favourites;
        extras
            .infos
            .insert(a.address, InfoString::parse("\\gametype\\3"));
        extras
            .infos
            .insert(b.address, InfoString::parse("\\gametype\\2"));

        let names = |browser: &ServerBrowserState, extras: &BrowserExtras| {
            visible_rows(browser, extras)
                .into_iter()
                .map(|r| r.hostname)
                .collect::<Vec<_>>()
        };
        browser.sort_by = ServerSortColumn::Name;
        browser.sort_ascending = true;
        assert_eq!(names(&browser, &extras), ["alpha", "Bravo"]);
        browser.sort_ascending = false;
        assert_eq!(names(&browser, &extras), ["Bravo", "alpha"]);
        browser.sort_by = ServerSortColumn::Ping;
        browser.sort_ascending = true;
        assert_eq!(names(&browser, &extras), ["Bravo", "alpha"]);
        browser.sort_by = ServerSortColumn::Mod;
        assert_eq!(names(&browser, &extras), ["alpha", "Bravo"]);
        browser.sort_by = ServerSortColumn::GameType;
        assert_eq!(names(&browser, &extras), ["alpha", "Bravo"]);

        // Recent keeps its own list but sorts the same way.
        extras.source = BrowserSource::Recent;
        extras.recent = vec![(b.address, String::new()), (a.address, String::new())];
        browser.sort_by = ServerSortColumn::Players;
        browser.sort_ascending = false;
        assert_eq!(names(&browser, &extras), ["Bravo", "alpha"]);

        // Internet tab: the gametype column sorts with the `getinfo` replies too.
        extras.source = BrowserSource::Internet;
        browser.sort_by = ServerSortColumn::GameType;
        browser.sort_ascending = false;
        browser.max_ping_ms = 0;
        assert_eq!(names(&browser, &extras), ["Bravo", "alpha"]);
        browser.set_sort(ServerSortColumn::Mod);
        assert_eq!(browser.sort_by, ServerSortColumn::Mod);
        assert_eq!(names(&browser, &extras), ["alpha", "Bravo"]);
    }

    #[test]
    fn pure_tri_filter_uses_sv_pure() {
        let mut pure = entry("192.0.2.1:27960", "pure", 1, 0);
        pure.pure = true;
        let unpure = entry("192.0.2.2:27960", "unpure", 1, 0);
        let mut filters = BrowserFilters::default();
        assert!(filters.passes(&pure, None) && filters.passes(&unpure, None));
        filters.pure = TriFilter::With;
        assert!(filters.passes(&pure, None) && !filters.passes(&unpure, None));
        filters.pure = TriFilter::Without;
        assert!(!filters.passes(&pure, None) && filters.passes(&unpure, None));
    }

    #[test]
    fn browser_prefs_round_trip_through_archived_ui_cvars() {
        let mut reg = etgold_cvar::CvarRegistry::new();
        BrowserPrefs::register_cvars(&mut reg);
        for name in BROWSER_TRI_CVARS
            .iter()
            .chain(BROWSER_TEXT_CVARS.iter())
            .chain(["ui_netSource", "ui_joinGametype", "ui_browserMaxPing"].iter())
        {
            let flags = reg.get(name).expect("registered").flags();
            assert!(flags.contains(etgold_cvar::CvarFlags::ARCHIVE), "{name}");
        }
        let defaults =
            BrowserPrefs::from_state(&ServerBrowserState::default(), &BrowserExtras::default());
        assert_eq!(BrowserPrefs::from_cvars(&reg), defaults);

        let mut browser = ServerBrowserState::default();
        let mut extras = BrowserExtras {
            source: BrowserSource::Recent,
            ..BrowserExtras::default()
        };
        extras.filters.gametype = Some(3);
        extras.filters.pure = TriFilter::With;
        extras.filters.password = TriFilter::Without;
        extras.filters.map_include = "oasis, goldrush".to_owned();
        browser.filter_non_empty = true;
        browser.filter_compatible_only = false;
        browser.max_ping_ms = 120;
        let prefs = BrowserPrefs::from_state(&browser, &extras);
        prefs.write_cvars(&defaults, &mut reg);
        assert_eq!(reg.get_i32("ui_netSource"), Some(3));
        assert_eq!(reg.get_i32("ui_joinGametype"), Some(3));
        assert_eq!(reg.get_i32("ui_browserShowPure"), Some(1));
        assert_eq!(reg.get_i32("ui_browserShowPasswordProtected"), Some(2));
        assert_eq!(reg.get_str("ui_browserMapFilter"), Some("oasis, goldrush"));

        // "Restart": a fresh browser picks everything back up from the cvars.
        let loaded = BrowserPrefs::from_cvars(&reg);
        assert_eq!(loaded, prefs);
        let mut browser2 = ServerBrowserState::default();
        let mut extras2 = BrowserExtras::default();
        loaded.apply_to(&mut browser2, &mut extras2);
        assert_eq!(BrowserPrefs::from_state(&browser2, &extras2), prefs);
        assert!(!browser2.lan_mode);

        // Out-of-range values fall back to the defaults.
        reg.set_i32("ui_joinGametype", 42).unwrap();
        reg.set_i32("ui_netSource", 9).unwrap();
        let odd = BrowserPrefs::from_cvars(&reg);
        assert_eq!(odd.filters.gametype, None);
        assert_eq!(odd.source, BrowserSource::Internet);
        assert_eq!(
            net_source_from_cvar(net_source_cvar(BrowserSource::Lan)),
            BrowserSource::Lan
        );
    }

    #[test]
    fn browser_prefs_system_loads_after_config_and_persists_edits() {
        let mut app = App::new();
        let mut config = ConfigState::default();
        config.phase = crate::config::ConfigPhase::Loaded;
        app.insert_resource(config)
            .init_resource::<CvarStore>()
            .init_resource::<ServerBrowserState>()
            .init_resource::<BrowserExtras>()
            .add_systems(Startup, register_browser_cvars_system)
            .add_systems(Update, sync_browser_prefs_system);
        app.update();
        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set_i32("ui_browserShowHumans", 1)
            .unwrap();
        app.update();
        assert_eq!(
            app.world().resource::<BrowserExtras>().filters.humans,
            TriFilter::With,
            "console / config edits reach the browser"
        );
        app.world_mut().resource_mut::<BrowserExtras>().source = BrowserSource::Lan;
        app.update();
        assert_eq!(
            app.world()
                .resource::<CvarStore>()
                .0
                .get_i32("ui_netSource"),
            Some(0),
            "UI edits are written back"
        );
        app.update();
        assert_eq!(
            app.world().resource::<BrowserExtras>().source,
            BrowserSource::Lan
        );
    }

    #[test]
    fn mods_menu_lists_pk3_game_dirs_with_descriptions() {
        let root = std::env::temp_dir().join(format!("etgold_mods_{}", std::process::id()));
        let base = root.join("base");
        let home = root.join("home");
        for (dir, pk3) in [
            (base.join("etmain"), true),
            (base.join("legacy"), true),
            (base.join("empty_mod"), false),
            (home.join("jaymod"), true),
            (home.join(".hidden"), true),
            (home.join("legacy"), false),
        ] {
            std::fs::create_dir_all(&dir).unwrap();
            if pk3 {
                std::fs::write(dir.join("z.PK3"), b"").unwrap();
            }
        }
        std::fs::write(
            home.join("jaymod").join("description.txt"),
            "Jaymod 2.2.0\nsecond line",
        )
        .unwrap();
        let mods = list_mods(Some(&base), Some(&home));
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(
            mods,
            vec![
                ModEntry {
                    dir: "jaymod".to_owned(),
                    description: "Jaymod 2.2.0".to_owned(),
                },
                // Found in the home path without paks; the base path copy validates it.
                ModEntry {
                    dir: "legacy".to_owned(),
                    description: "legacy".to_owned(),
                },
            ]
        );
        assert_eq!(mod_fs_game(None), "etmain");
        assert_eq!(mod_fs_game(Some("legacy")), "legacy");
    }

    #[test]
    fn mod_entry_layout_job_parses_quake_color_codes_and_resets_dir_suffix() {
        let default_col = egui_colors::ET_TEXT_BUTTON;
        let font = egui::FontId::proportional(13.0);
        let legacy = ModEntry {
            dir: "legacy".to_owned(),
            description: "^1ET^7: LEGACY^1 -^7 legacy mod".to_owned(),
        };
        let job = mod_entry_layout_job(&legacy, font.clone(), default_col);
        assert_eq!(job.text, "ET: LEGACY - legacy mod (legacy)");
        assert!(!job.text.contains('^'));
        assert_eq!(job.sections.len(), 5);
        assert_ne!(job.sections[0].format.color, default_col);
        assert_eq!(job.sections[1].format.color, default_col);
        assert_ne!(job.sections[2].format.color, default_col);
        assert_eq!(job.sections[3].format.color, default_col);
        assert_eq!(job.sections[4].format.color, default_col);

        // Trailing non-white color in description must not bleed into the `(dir)` suffix.
        let trailing = ModEntry {
            dir: "custom".to_owned(),
            description: "^2Cool Mod".to_owned(),
        };
        let job = mod_entry_layout_job(&trailing, font.clone(), default_col);
        assert_eq!(job.text, "Cool Mod (custom)");
        assert_eq!(job.sections.len(), 2);
        assert_ne!(job.sections[0].format.color, default_col);
        assert_eq!(job.sections[1].format.color, default_col);

        // Directory-only entry without a separate description omits redundant `(dir)`.
        let plain = ModEntry {
            dir: "etmain_custom_disabled".to_owned(),
            description: "etmain_custom_disabled".to_owned(),
        };
        let job = mod_entry_layout_job(&plain, font, default_col);
        assert_eq!(job.text, "etmain_custom_disabled");
        assert_eq!(job.sections.len(), 1);
        assert_eq!(job.sections[0].format.color, default_col);
    }

    #[test]
    fn main_menu_exit_and_mods_open_dialogs_instead_of_quitting() {
        let mut state = PregameMenuState {
            confirm_quit: true,
            ..PregameMenuState::default()
        };
        let mut reg = etgold_cvar::CvarRegistry::new();
        reg.register(
            "fs_basepath",
            "/nonexistent/etgold",
            etgold_cvar::CvarFlags::empty(),
        )
        .unwrap();
        state.open_mods(&reg);
        assert!(state.mods_open && !state.confirm_quit);
        assert!(state.mods.is_empty());
    }

    #[test]
    fn row_cache_invalidates_off_screen_and_on_state_changes() {
        let mut cache = BrowserRowCache {
            rows: vec![entry("192.0.2.1:27960", "Alpha", 2, 0)],
            valid: true,
        };
        cache.sync_validity(UiScreen::ServerBrowser, false, false);
        assert!(cache.valid);

        // Leaving ServerBrowser (e.g. entering a match or main menu) must invalidate so
        // mutations made while off-screen are never hidden behind stale rows on return.
        cache.sync_validity(UiScreen::InGame, false, false);
        assert!(!cache.valid);

        cache.valid = true;
        cache.sync_validity(UiScreen::MainMenu, false, false);
        assert!(!cache.valid);

        cache.valid = true;
        cache.sync_validity(UiScreen::ServerBrowser, true, false);
        assert!(!cache.valid);

        cache.valid = true;
        cache.sync_validity(UiScreen::ServerBrowser, false, true);
        assert!(!cache.valid);
    }

    #[test]
    fn recent_servers_persist_in_etmain_across_fs_game_and_config_reloads() {
        let home = std::env::temp_dir().join(format!("etgold-recent-mod-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);

        let mut cvars = CvarStore::default();
        crate::config::register_profile_cvars(&mut cvars.0);
        cvars
            .0
            .force_set("fs_homepath", &home.display().to_string())
            .unwrap();
        cvars.0.force_set("cl_profile", "Tester").unwrap();
        cvars.0.force_set("fs_game", "etmain").unwrap();

        let expected = home
            .join("etmain")
            .join("profiles")
            .join("Tester")
            .join(RECENT_FILE);
        assert_eq!(
            browser_list_file(&cvars.0, RECENT_FILE),
            Some(expected.clone())
        );

        // Switching to a mod (`legacy`) keeps browser lists in `etmain` so servers played on a
        // mod remain visible after returning to `etmain` or restarting.
        cvars.0.force_set("fs_game", "legacy").unwrap();
        assert_eq!(
            browser_list_file(&cvars.0, RECENT_FILE),
            Some(expected.clone())
        );

        let mut config = ConfigState::default();
        config.phase = crate::config::ConfigPhase::Loaded;
        let mut app = App::new();
        app.insert_resource(config)
            .insert_resource(cvars)
            .init_resource::<ServerBrowserState>()
            .init_resource::<BrowserExtras>()
            .add_systems(Update, persist_browser_lists_system);
        app.update();

        // Simulate `fs_game` restarting configs while a newly joined server is recorded in memory:
        // Bevy consumes `extras.is_changed()` while `ConfigPhase != Loaded`, yet the pending save
        // must still flush once configs finish loading.
        app.world_mut().resource_mut::<ConfigState>().phase =
            crate::config::ConfigPhase::WaitingForData;
        let srv: SocketAddr = "192.0.2.42:27960".parse().unwrap();
        push_recent(
            &mut app.world_mut().resource_mut::<BrowserExtras>().recent,
            srv,
            "^2Legacy Server",
        );
        app.update();
        app.world_mut().resource_mut::<ConfigState>().phase = crate::config::ConfigPhase::Executing;
        app.update();
        app.world_mut().resource_mut::<ConfigState>().phase = crate::config::ConfigPhase::Loaded;
        app.update();

        assert_eq!(
            read_list(&expected),
            vec![(srv, "^2Legacy Server".to_owned())]
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn internet_auto_refresh_ignores_manual_and_lan_rows() {
        let mut browser = ServerBrowserState::default();
        let mut extras = BrowserExtras::default();
        let manual = entry("192.0.2.5:27960", "Recent", 2, 0);
        let lan = entry("10.0.0.5:27960", "LAN", 1, 0);
        browser.servers = vec![manual.clone(), lan.clone()];
        extras
            .row_sources
            .insert(manual.address, ServerSource::Manual);
        extras.row_sources.insert(lan.address, ServerSource::Lan);

        assert!(internet_servers_empty(&browser, &extras));
        assert!(!lan_servers_empty(&browser, &extras));
        assert!(should_auto_refresh_master_list(
            BrowserSource::Internet,
            internet_servers_empty(&browser, &extras),
            Some(Duration::from_secs(5)),
        ));

        let global = entry("192.0.2.6:27960", "Master", 10, 0);
        browser.servers.push(global.clone());
        extras
            .row_sources
            .insert(global.address, ServerSource::Global);
        assert!(!internet_servers_empty(&browser, &extras));
    }
}
