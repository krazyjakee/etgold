//! Explore Map modal: offline map picker with levelshot preview.

use super::*;

/// State for the ET:Legacy-styled Offline Map Explorer / Map Picker modal.
#[derive(Resource, Debug, Default)]
pub struct MapExplorerState {
    /// Whether the map picker modal is currently visible on the Main Menu.
    pub open: bool,
    /// Whether this picker is configuring a match instead of exploring offline.
    pub(super) hosting: bool,
    /// All BSP and EGW short names scanned from the mounted VFS.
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
        self.hosting = false;
        self.open = true;
    }

    pub(super) fn open_host(&mut self) {
        self.hosting = true;
        self.filter.clear();
        self.open = true;
    }

    /// Closes the Map Explorer modal.
    pub fn close_modal(&mut self) {
        self.open = false;
        self.hosting = false;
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
        if self.hosting {
            return false;
        }
        let Some(map_name) = self.selected_map.clone().filter(|m| !m.is_empty()) else {
            return false;
        };
        load_map.write(LoadMapRequest::new(map_name));
        next_screen.set(UiScreen::InGame);
        self.open = false;
        true
    }
}

/// Renders the ET:Legacy-styled Offline Map Explorer / Map Picker modal.
#[allow(clippy::too_many_lines)]
pub(super) fn render_map_explorer_modal(
    ctx: &egui::Context,
    map_explorer: &mut MapExplorerState,
    levelshot: Option<(egui::TextureId, egui::Vec2)>,
    load_map: &mut MessageWriter<LoadMapRequest>,
    next_screen: &mut NextState<UiScreen>,
    host: &mut host_game::HostMenu,
    vfs: Option<&Arc<etgold_vfs::Vfs>>,
) {
    et_modal_scrim(ctx, "etgold_map_explorer_scrim");
    let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let hosting = map_explorer.hosting;
    let mut trigger_load = !hosting
        && map_explorer.selected_map.is_some()
        && ctx.input(|i| i.key_pressed(egui::Key::Enter))
        && !ctx.egui_wants_keyboard_input();

    let viewport_w = ctx.content_rect().width();
    let win_w = (viewport_w - 24.0).clamp(440.0, if hosting { 720.0 } else { 660.0 });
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
            let title = if hosting {
                tr("HOST GAME")
            } else {
                tr("EXPLORE MAP")
            };
            et_titlebar(ui, &title, |ui| {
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
                if hosting && host.busy() {
                    ui.disable();
                }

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
                                    .min_scrolled_height(if hosting { 148.0 } else { 248.0 })
                                    .max_height(if hosting { 148.0 } else { 248.0 })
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
                                                egui::RichText::new(crate::ui::map_label(map))
                                                    .monospace()
                                                    .size(12.0),
                                            );
                                            if resp.clicked() {
                                                map_explorer.selected_map = Some(map.clone());
                                            }
                                            if !hosting && resp.double_clicked() {
                                                map_explorer.selected_map = Some(map.clone());
                                                trigger_load = true;
                                            }
                                        }
                                    });
                            },
                        );
                        if hosting {
                            ui.add_space(6.0);
                            let (rect, _) = ui.allocate_exact_size(
                                egui::vec2(left_w, 110.0),
                                egui::Sense::hover(),
                            );
                            ui.painter().rect_filled(
                                rect,
                                egui::CornerRadius::ZERO,
                                egui_colors::BG_DARK,
                            );
                            if let Some((tex, size)) = levelshot {
                                ui.painter().image(
                                    tex,
                                    fit_rect_preserving_aspect(rect, size),
                                    egui::Rect::from_min_max(
                                        egui::Pos2::ZERO,
                                        egui::pos2(1.0, 1.0),
                                    ),
                                    egui::Color32::WHITE,
                                );
                            }
                            if let Some(map) = &map_explorer.selected_map {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(crate::ui::map_label(map)).monospace(),
                                    )
                                    .truncate(),
                                );
                            }
                        }
                    },
                );

                ui.add_space(gap);

                // Right column: Levelshot preview
                ui.allocate_ui_with_layout(
                    egui::vec2(right_w, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_width(right_w);
                        let map = map_explorer.selected_map.as_deref();
                        let egw = map.is_some_and(|name| {
                            vfs.is_some_and(|fs| {
                                fs.exists_discoverable(&format!("maps/{name}.egw"))
                            })
                        });
                        if hosting {
                            host.render(ui, map, vfs.filter(|_| egw));
                            return;
                        }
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
                                    .map(crate::ui::map_label)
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
                                    egui::RichText::new(format!(
                                        "maps/{map}.{}",
                                        if egw { "egw" } else { "bsp" }
                                    ))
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
                if et_cancel_button(ui, &tr("CANCEL"), egui::vec2(btn_w, 26.0)).clicked() {
                    close = true;
                }
                let can_load = map_explorer.selected_map.as_ref().is_some_and(|map| {
                    !hosting
                        || (!host.busy()
                            && !host.probing()
                            && vfs.is_some()
                            && filtered.contains(map))
                });
                let action = if hosting {
                    tr("START GAME")
                } else {
                    tr("LOAD MAP")
                };
                let load_clicked = ui
                    .add_enabled_ui(can_load, |ui| {
                        et_primary_button(ui, &action, egui::vec2(btn_w, 26.0))
                    })
                    .inner
                    .clicked();
                if load_clicked && can_load {
                    trigger_load = true;
                }
            });
        });

    if close {
        map_explorer.close_modal();
    } else if trigger_load {
        if hosting {
            host.start(map_explorer.selected_map.as_deref(), vfs.map(Arc::as_ref));
        } else {
            map_explorer.load_selected(load_map, next_screen);
        }
    }
}

pub(super) fn close_map_explorer_on_exit_main_menu_system(
    mut map_explorer: ResMut<MapExplorerState>,
) {
    map_explorer.close_modal();
}
