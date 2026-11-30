//! Offline Map Explorer / Map Picker modal on the Main Menu.

use std::sync::Arc;

use bevy::prelude::*;
use bevy_egui::egui;

use crate::i18n::tr;
use crate::render::LoadMapRequest;
use crate::ui::state::UiScreen;
use crate::ui::theme::{
    egui_colors, et_button, et_close_x_button, et_ingame_frame, et_primary_button, et_subwindow,
    et_subwindow_with_header, et_titlebar,
};

use super::view::fit_rect_preserving_aspect;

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

#[allow(clippy::too_many_lines)]
pub(super) fn render_map_explorer_modal(
    ctx: &egui::Context,
    map_explorer: &mut MapExplorerState,
    levelshot: Option<(egui::TextureId, egui::Vec2)>,
    load_map: &mut MessageWriter<LoadMapRequest>,
    next_screen: &mut NextState<UiScreen>,
) {
    let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let mut trigger_load = map_explorer.selected_map.is_some()
        && ctx.input(|i| i.key_pressed(egui::Key::Enter))
        && !ctx.egui_wants_keyboard_input();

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

                // Right column: Levelshot preview
                ui.allocate_ui_with_layout(
                    egui::vec2(right_w, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_width(right_w);
                        et_subwindow(ui, &tr("MAP PREVIEW"), |ui| {
                            let preview_w = ui.available_width().max(160.0);
                            let preview_h = (preview_w * 0.62).clamp(160.0, 240.0);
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

    if trigger_load {
        map_explorer.load_selected(load_map, next_screen);
    } else if close {
        map_explorer.close_modal();
    }
}
