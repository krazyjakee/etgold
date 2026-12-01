//! Netgraph / lagometer window, shader overlay HUD and the dev tools window.

use bevy::prelude::*;
use bevy_egui::egui;
use etgold_cvar::CvarRegistry;

use crate::render::CrosshairShaderInfo;
use crate::ui::state::{DevToolsState, NetGraphHistory};
use crate::ui::theme::{
    egui_colors, et_button, et_close_x_button, et_ingame_frame, et_subwindow, et_titlebar,
};

pub(super) fn render_netgraph_window(
    ctx: &egui::Context,
    history: &NetGraphHistory,
    open: &mut bool,
) {
    let mut close = false;
    egui::Window::new("LAGOMETER / NETGRAPH")
        .id(egui::Id::new("etgold_netgraph"))
        .title_bar(false)
        .frame(et_ingame_frame())
        .collapsible(false)
        .resizable(true)
        .default_size([360.0, 220.0])
        .show(ctx, |ui| {
            et_titlebar(ui, "LAGOMETER / NETGRAPH", |ui| {
                if et_close_x_button(ui).clicked() {
                    close = true;
                }
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!("Avg Ping: {:.1} ms", history.avg_latency_ms()))
                        .monospace()
                        .color(egui_colors::ACCENT_GOLD),
                );
                ui.separator();
                ui.label(
                    egui::RichText::new(format!("Loss: {:.1}%", history.avg_packet_loss_pct()))
                        .monospace()
                        .color(if history.avg_packet_loss_pct() > 1.0 {
                            egui_colors::ACCENT_CRIMSON
                        } else {
                            egui_colors::ACCENT_COMPATIBLE
                        }),
                );
                ui.separator();
                ui.label(
                    egui::RichText::new(format!("Max Err: {:.2}u", history.max_prediction_error()))
                        .monospace()
                        .color(egui_colors::ACCENT_ALLIES),
                );
            });
            ui.add_space(4.0);

            let graph_size = egui::vec2(ui.available_width().max(260.0), 120.0);
            let (rect, _) = ui.allocate_exact_size(graph_size, egui::Sense::hover());
            let painter = ui.painter_at(rect);

            painter.rect_filled(rect, egui::CornerRadius::ZERO, egui_colors::BG_DARK);
            painter.rect_stroke(
                rect,
                egui::CornerRadius::ZERO,
                egui::Stroke::new(1.0, egui_colors::ET_BORDER),
                egui::StrokeKind::Inside,
            );

            // Reference horizontal lines (50ms / 100ms / 150ms)
            let max_ms = history.max_latency_ms().max(150.0);
            let ref_stroke = egui::Stroke::new(1.0, egui::Color32::from_rgb(0x24, 0x2b, 0x22));
            for ms in [50.0_f32, 100.0, 150.0] {
                let y = rect.bottom() - (ms / max_ms).clamp(0.0, 1.0) * rect.height();
                painter.line_segment(
                    [egui::pos2(rect.left(), y), egui::pos2(rect.right(), y)],
                    ref_stroke,
                );
            }

            let cap = history.capacity().max(1) as f32;
            let mut latency_pts = Vec::with_capacity(history.len());
            let mut pred_pts = Vec::with_capacity(history.len());

            for (idx, sample) in history.iter().enumerate() {
                let x = rect.left() + (idx as f32 / cap) * rect.width();

                // Packet loss crimson vertical bars
                if sample.packet_loss_pct > 0.0 {
                    let loss_h = (sample.packet_loss_pct / 100.0).clamp(0.0, 1.0) * rect.height();
                    painter.line_segment(
                        [
                            egui::pos2(x, rect.bottom()),
                            egui::pos2(x, rect.bottom() - loss_h),
                        ],
                        egui::Stroke::new(2.0, egui_colors::ACCENT_CRIMSON),
                    );
                }

                let lat_y = rect.bottom()
                    - (sample.snapshot_latency_ms / max_ms).clamp(0.0, 1.0) * rect.height();
                latency_pts.push(egui::pos2(x, lat_y));

                let pred_y = rect.bottom()
                    - (sample.prediction_error_units / 16.0).clamp(0.0, 1.0) * rect.height();
                pred_pts.push(egui::pos2(x, pred_y));
            }

            if latency_pts.len() >= 2 {
                painter.add(egui::Shape::line(
                    latency_pts,
                    egui::Stroke::new(1.8, egui_colors::ACCENT_GOLD),
                ));
            }
            if pred_pts.len() >= 2 {
                painter.add(egui::Shape::line(
                    pred_pts,
                    egui::Stroke::new(1.4, egui_colors::ACCENT_ALLIES),
                ));
            }

            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("■ Latency")
                        .size(11.0)
                        .color(egui_colors::ACCENT_GOLD),
                );
                ui.label(
                    egui::RichText::new("■ Packet Loss")
                        .size(11.0)
                        .color(egui_colors::ACCENT_CRIMSON),
                );
                ui.label(
                    egui::RichText::new("■ Prediction Err")
                        .size(11.0)
                        .color(egui_colors::ACCENT_ALLIES),
                );
            });
        });
    if close {
        *open = false;
    }
}

pub(super) fn render_shader_overlay_hud(ctx: &egui::Context, info: &CrosshairShaderInfo) {
    let viewport = ctx.viewport_rect();
    egui::Area::new(egui::Id::new("etgold_shader_overlay_hud"))
        .fixed_pos(egui::pos2((viewport.width() * 0.5 - 210.0).max(8.0), 36.0))
        .order(egui::Order::Foreground)
        .interactable(false)
        .show(ctx, |ui| {
            et_ingame_frame().show(ui, |ui| {
                ui.set_min_width(400.0);
                let name = info.shader_name.as_deref().unwrap_or("(no BSP face hit)");
                ui.label(
                    egui::RichText::new(format!("SHADER: {name}"))
                        .monospace()
                        .strong()
                        .size(12.5)
                        .color(egui_colors::ACCENT_GOLD),
                );
                let lm_str = info
                    .lightmap_num
                    .map_or_else(|| "none".to_owned(), |n| n.to_string());
                ui.label(
                    egui::RichText::new(format!(
                        "Dist: {:.1}u  |  Face: {}  |  LM: {}  |  Cluster: {}  |  Surf: 0x{:x}  Cont: 0x{:x}",
                        info.distance,
                        info.face_type.unwrap_or("-"),
                        lm_str,
                        info.cluster,
                        info.surface_flags,
                        info.contents,
                    ))
                    .monospace()
                    .size(11.0)
                    .color(egui_colors::TEXT_MUTED),
                );
            });
        });
}

/// Allocation-free ASCII case-insensitive substring check.
fn contains_ascii_ignore_case(haystack: &str, needle: &str) -> bool {
    let n = needle.as_bytes();
    if n.is_empty() {
        return true;
    }
    haystack
        .as_bytes()
        .windows(n.len())
        .any(|w| w.eq_ignore_ascii_case(n))
}

/// Allocation-free check whether the decimal representation of `n` contains `needle`.
fn i32_contains_digits(n: i32, needle: &str) -> bool {
    let mut buf = [0u8; 12];
    let mut cursor = std::io::Cursor::new(&mut buf[..]);
    let _ = std::io::Write::write_fmt(&mut cursor, format_args!("{n}"));
    let len = cursor.position() as usize;
    let Ok(s) = std::str::from_utf8(&buf[..len]) else {
        return false;
    };
    contains_ascii_ignore_case(s, needle)
}

pub(super) fn render_dev_tools_window(
    ctx: &egui::Context,
    devtools: &mut DevToolsState,
    cvars: &mut CvarRegistry,
    crosshair_shader: Option<&CrosshairShaderInfo>,
    open: &mut bool,
    matched_indices: &mut Vec<usize>,
) {
    let mut close = false;
    egui::Window::new("DEV TOOLS — BSP / SHADER & ENTITY INSPECTOR")
        .id(egui::Id::new("etgold_dev_tools"))
        .title_bar(false)
        .frame(et_ingame_frame())
        .collapsible(false)
        .resizable(true)
        .default_size([480.0, 460.0])
        .show(ctx, |ui| {
            et_titlebar(ui, "DEV TOOLS — BSP / SHADER & ENTITY INSPECTOR", |ui| {
                if et_close_x_button(ui).clicked() {
                    close = true;
                }
            });
            ui.add_space(6.0);
            et_subwindow(ui, "BSP & SHADER DEBUG SWITCHES", |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .checkbox(&mut devtools.wireframe, "r_wireframe")
                        .changed()
                    {
                        let _ = cvars.force_set(
                            "r_wireframe",
                            if devtools.wireframe { "1" } else { "0" },
                        );
                    }
                    if ui.checkbox(&mut devtools.show_tris, "r_showtris").changed() {
                        let _ = cvars.force_set(
                            "r_showtris",
                            if devtools.show_tris { "1" } else { "0" },
                        );
                    }
                    if ui
                        .checkbox(&mut devtools.show_bboxes, "r_showbboxes")
                        .changed()
                    {
                        let _ = cvars.force_set(
                            "r_showbboxes",
                            if devtools.show_bboxes { "1" } else { "0" },
                        );
                    }
                    if ui.checkbox(&mut devtools.lock_pvs, "r_lockpvs").changed() {
                        let _ =
                            cvars.force_set("r_lockpvs", if devtools.lock_pvs { "1" } else { "0" });
                    }
                    if ui
                        .checkbox(&mut devtools.lightmaps_only, "r_lightmap")
                        .changed()
                    {
                        let _ = cvars.force_set(
                            "r_lightmap",
                            if devtools.lightmaps_only { "1" } else { "0" },
                        );
                    }
                    ui.checkbox(&mut devtools.show_shader_names, "Shader Overlay");
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if et_button(ui, "RESET ALL", egui::vec2(86.0, 20.0)).clicked() {
                        devtools.wireframe = false;
                        devtools.show_tris = false;
                        devtools.show_bboxes = false;
                        devtools.lock_pvs = false;
                        devtools.lightmaps_only = false;
                        devtools.show_shader_names = false;
                        for name in [
                            "r_wireframe",
                            "r_showtris",
                            "r_showbboxes",
                            "r_lockpvs",
                            "r_lightmap",
                        ] {
                            let _ = cvars.force_set(name, "0");
                        }
                    }
                    if devtools.show_shader_names
                        && let Some(info) = crosshair_shader
                    {
                        let hit = info.shader_name.as_deref().unwrap_or("(none)");
                        ui.label(
                            egui::RichText::new(format!("Aim: {hit} ({:.0}u)", info.distance))
                                .monospace()
                                .size(11.5)
                                .color(egui_colors::ACCENT_GOLD),
                        );
                    }
                });
            });

            ui.add_space(6.0);
            et_subwindow(
                ui,
                &format!("ENTITY INSPECTOR ({})", devtools.inspected_entities.len()),
                |ui| {
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut devtools.entity_filter)
                                .desired_width(180.0)
                                .hint_text("filter id / type / model"),
                        );
                        if et_button(ui, "CLEAR", egui::vec2(58.0, 20.0)).clicked() {
                            devtools.entity_filter.clear();
                            devtools.selected_entity_num = None;
                        }
                    });
                    ui.add_space(4.0);

                    let filter = devtools.entity_filter.trim();
                    matched_indices.clear();
                    for (idx, ent) in devtools.inspected_entities.iter().enumerate() {
                        if filter.is_empty()
                            || i32_contains_digits(ent.entity_num, filter)
                            || contains_ascii_ignore_case(&ent.entity_type, filter)
                            || contains_ascii_ignore_case(&ent.model_info, filter)
                        {
                            matched_indices.push(idx);
                        }
                    }
                    let scroll = egui::ScrollArea::vertical().max_height(180.0);
                    if devtools.inspected_entities.is_empty() {
                        scroll.show(ui, |ui| {
                            ui.label(
                                egui::RichText::new(
                                    "No live snapshot entities (join a match or replay a .dm_84 demo).",
                                )
                                .size(11.5)
                                .color(egui_colors::TEXT_MUTED),
                            );
                        });
                    } else {
                        let row_height = ui
                            .text_style_height(&egui::TextStyle::Button)
                            .max(ui.spacing().interact_size.y);
                        scroll.show_rows(
                            ui,
                            row_height,
                            matched_indices.len(),
                            |ui, row_range| {
                                for &idx in &matched_indices[row_range] {
                                    let ent = &devtools.inspected_entities[idx];
                                    let selected =
                                        devtools.selected_entity_num == Some(ent.entity_num);
                                    let label = format!(
                                        "#{:04}  {}  ({:.0}, {:.0}, {:.0})",
                                        ent.entity_num,
                                        ent.entity_type,
                                        ent.origin[0],
                                        ent.origin[1],
                                        ent.origin[2]
                                    );
                                    if ui.selectable_label(selected, label).clicked() {
                                        devtools.selected_entity_num = Some(ent.entity_num);
                                    }
                                }
                            },
                        );
                    }

                    if let Some(sel) = devtools.selected_entity_num
                        && let Some(ent) = devtools
                            .inspected_entities
                            .iter()
                            .find(|e| e.entity_num == sel)
                    {
                        ui.separator();
                        ui.label(
                            egui::RichText::new(format!(
                                "Entity #{} — {}",
                                ent.entity_num, ent.entity_type
                            ))
                            .strong()
                            .color(egui_colors::ACCENT_GOLD),
                        );
                        ui.label(
                            egui::RichText::new(format!(
                                "Origin: [{:.1}, {:.1}, {:.1}]   Angles: [{:.1}, {:.1}, {:.1}]",
                                ent.origin[0],
                                ent.origin[1],
                                ent.origin[2],
                                ent.angles[0],
                                ent.angles[1],
                                ent.angles[2]
                            ))
                            .monospace()
                            .size(12.0),
                        );
                        ui.label(
                            egui::RichText::new(format!(
                                "Model/Shader: {}  |  {}",
                                ent.model_info, ent.detail
                            ))
                            .size(12.0)
                            .color(egui_colors::TEXT_MUTED),
                        );
                    }
                },
            );
        });
    if close {
        *open = false;
    }
}
