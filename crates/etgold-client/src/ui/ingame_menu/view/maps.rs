use bevy_egui::egui;

use super::super::IngameMenuState;
use crate::bridge::ClientGameSession;
use crate::i18n::tr;
use crate::ui::limbo::fit_image_size;
use crate::ui::theme::{egui_colors, et_primary_button, et_subwindow};
use crate::ui::vote_menu;

pub(in super::super) fn resolve_menu_maps(
    local_maps: Vec<String>,
    server_maps: Option<Vec<String>>,
    prefer_server_only: bool,
) -> Vec<String> {
    let mut maps = match server_maps {
        Some(server) if prefer_server_only && !server.is_empty() => server,
        Some(server) => {
            let mut merged = local_maps;
            merged.extend(server);
            merged
        }
        None => local_maps,
    };
    maps.sort();
    maps.dedup();
    maps
}

pub(super) fn load_map_lists(
    menu: &mut IngameMenuState,
    session: &ClientGameSession,
    prefer_server_only: bool,
) {
    menu.lists_loaded = true;
    let server_maps = session
        .net
        .as_ref()
        .and_then(|n| n.gamestate())
        .map(|gs| etgold_net::parse_systeminfo_maps(&gs.system_info()));
    let local_maps = if prefer_server_only && server_maps.as_ref().is_some_and(|m| !m.is_empty()) {
        Vec::new()
    } else {
        session
            .vfs
            .as_deref()
            .and_then(|vfs| vfs.list_discoverable_maps().ok())
            .map(|paths| vote_menu::map_names_from_paths(&paths))
            .unwrap_or_default()
    };
    menu.maps = resolve_menu_maps(local_maps, server_maps, prefer_server_only);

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
    pub(super) map_name: Option<String>,
    pub(super) texture: Option<(egui::TextureId, egui::Vec2)>,
}

/// Renders the offline `SwitchMap` map list and levelshot preview page.
pub(super) fn render_switch_map_page(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    menu: &mut IngameMenuState,
    session: &ClientGameSession,
    switch_map_levelshot: Option<(egui::TextureId, egui::Vec2)>,
    load_map_target: &mut Option<String>,
    close: &mut bool,
) {
    if !menu.lists_loaded {
        load_map_lists(menu, session, false);
    }
    ui.set_min_width((ctx.content_rect().width() - 48.0).clamp(380.0, 560.0));
    let needle = menu.map_filter.trim().to_ascii_lowercase();
    ui.columns(2, |cols| {
        et_subwindow(&mut cols[0], &tr("MAPS"), |ui| {
            ui.add(
                egui::TextEdit::singleline(&mut menu.map_filter)
                    .desired_width(ui.available_width())
                    .hint_text(tr("filter maps...")),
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
                            egui::RichText::new(tr("No maps found in the game data."))
                                .color(egui_colors::TEXT_MUTED),
                        );
                    } else if matching.is_empty() {
                        ui.label(
                            egui::RichText::new(tr("No maps match the filter."))
                                .color(egui_colors::TEXT_MUTED),
                        );
                    }
                    for map in matching {
                        let sel = menu.selected_map.as_deref() == Some(map.as_str());
                        let resp = ui.selectable_label(
                            sel,
                            egui::RichText::new(crate::ui::map_label(map))
                                .monospace()
                                .size(12.0),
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

        et_subwindow(&mut cols[1], &tr("MAP PREVIEW"), |ui| {
            let preview_w = ui.available_width().max(180.0);
            let preview_h = (preview_w * 0.60).clamp(130.0, 180.0);
            let (rect, _) =
                ui.allocate_exact_size(egui::vec2(preview_w, preview_h), egui::Sense::hover());
            ui.painter()
                .rect_filled(rect, egui::CornerRadius::ZERO, egui_colors::BG_DARK);
            if let Some((tex_id, nat_size)) = switch_map_levelshot {
                let inner = rect.shrink(1.0);
                let fitted = fit_image_size(nat_size, inner.size());
                let dst = egui::Rect::from_center_size(inner.center(), fitted);
                ui.painter().image(
                    tex_id,
                    dst,
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    egui::Color32::WHITE,
                );
            } else {
                let fallback = tr("NO LEVELSHOT");
                let label = menu
                    .selected_map
                    .as_deref()
                    .map(crate::ui::map_label)
                    .unwrap_or(fallback.as_str());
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
                        &tr("LOAD MAP"),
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
