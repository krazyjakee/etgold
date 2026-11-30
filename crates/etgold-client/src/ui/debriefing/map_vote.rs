//! Intermission Map Vote panel (`GT_WOLF_MAPVOTE`).

use bevy_egui::egui;

use crate::ui::theme::{egui_colors, et_primary_button, quake_colored_layout_job};

use super::parsers::mapvote_command;
use super::widgets::{
    db_panel_window, format_map_bias, map_popularity_fraction, paint_map_vote_checkbox,
    popularity_color,
};
use super::{DebriefingState, MapVoteState, NEW_MAP_PLAYED_THRESHOLD};

/// (`Map Name | Votes | Popularity` list + `SEND VOTE`) and Right 38% (Map Info + History graph +
/// Levelshot + `.arena` description).
pub(super) fn render_map_vote_panel(
    ui: &mut egui::Ui,
    db: &mut DebriefingState,
    voted: bool,
    preview_levelshot: Option<(egui::TextureId, egui::Vec2)>,
    width: f32,
    height: f32,
    sends: &mut Vec<String>,
) {
    let mv_title = if db.map_vote.maps.is_empty() {
        "MAP VOTE".to_owned()
    } else {
        format!(
            "MAP VOTE  —  {}/{} VOTED{}",
            db.map_vote.voters.0,
            db.map_vote.voters.1,
            if db.map_vote.multi {
                "  (PICK UP TO 3)"
            } else {
                ""
            }
        )
    };
    db_panel_window(ui, &mv_title, egui::vec2(width, height), |ui, body_h| {
        if db.map_vote.maps.is_empty() {
            ui.add_space(12.0);
            ui.label(
                egui::RichText::new("Loading map vote list from server...")
                    .size(12.0)
                    .color(egui_colors::TEXT_MUTED),
            );
            return;
        }
        let avail_w = ui.available_width().max(540.0);
        const GAP: f32 = 8.0;
        let left_w = ((avail_w - GAP) * 0.62).floor();
        let right_w = (avail_w - GAP - left_w).max(200.0);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            render_map_vote_list_pane(ui, &mut db.map_vote, voted, left_w, body_h, sends);
            render_map_vote_info_pane(ui, &db.map_vote, preview_levelshot, right_w, body_h);
        });
    });
}

/// Left pane of `MAP VOTE` (`mapVoteBorder3` + `mapVoteNamesList` + `mapVoteSend`).
fn render_map_vote_list_pane(
    ui: &mut egui::Ui,
    mv: &mut MapVoteState,
    voted: bool,
    width: f32,
    height: f32,
    sends: &mut Vec<String>,
) {
    let total_votes: i32 = mv.votes.iter().copied().sum();
    // Rank top 3 voted maps for ET:Legacy's green highlight gradient (`dbSortedVotedMapsByTotal`).
    let mut ranked: Vec<(usize, i32)> = mv
        .votes
        .iter()
        .enumerate()
        .filter(|&(_, &v)| v > 0)
        .map(|(i, &v)| (i, v))
        .collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));

    // Most recently played map in the list (`cgs.dbMapLastPlayed`).
    let last_played_idx = mv
        .maps
        .iter()
        .enumerate()
        .filter(|(_, m)| m.last_played > 0)
        .min_by_key(|(_, m)| m.last_played)
        .map(|(i, _)| i);

    let pane_frame = egui::Frame::new()
        .fill(egui::Color32::from_rgba_premultiplied(0, 0, 0, 56))
        .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::same(5));

    ui.allocate_ui_with_layout(
        egui::vec2(width, height),
        egui::Layout::top_down(egui::Align::Min),
        |ui| {
            ui.set_min_size(egui::vec2(width, height));
            ui.set_max_size(egui::vec2(width, height));
            pane_frame.show(ui, |ui| {
                let inner_w = (width - 12.0).max(260.0);
                let inner_h = (height - 12.0).max(160.0);
                ui.set_min_size(egui::vec2(inner_w, inner_h));
                ui.set_max_size(egui::vec2(inner_w, inner_h));

                const PAD_X: f32 = 6.0;
                const SP: f32 = 8.0;
                const CHK_W: f32 = 18.0;
                const VOTES_W: f32 = 72.0;
                const TAG_W: f32 = 36.0;
                const POP_W: f32 = 84.0;
                const HDR_H: f32 = 20.0;
                const FOOTER_H: f32 = 18.0;
                const SEND_H: f32 = 26.0;
                let row_w = (inner_w - 8.0).max(240.0);
                let name_w =
                    (row_w - PAD_X * 2.0 - CHK_W - VOTES_W - TAG_W - POP_W - SP * 4.0).max(90.0);
                let x_chk = PAD_X;
                let x_name = x_chk + CHK_W + SP;
                let x_votes = x_name + name_w + SP;
                let x_tag = x_votes + VOTES_W + SP;
                let x_pop = x_tag + TAG_W + SP;

                // Column headers painted at the exact same X coordinates as the map rows below.
                let (hdr_rect, _) =
                    ui.allocate_exact_size(egui::vec2(row_w, HDR_H), egui::Sense::hover());
                let hdr_painter = ui.painter();
                hdr_painter.rect_filled(hdr_rect, egui::CornerRadius::ZERO, egui_colors::ET_TAB_BG);
                hdr_painter.line_segment(
                    [hdr_rect.left_bottom(), hdr_rect.right_bottom()],
                    egui::Stroke::new(1.0, egui_colors::ET_BORDER),
                );
                let hdr_cy = hdr_rect.center().y;
                let hdr_left = hdr_rect.left();
                for (x, label) in [
                    (x_name, "MAP NAME"),
                    (x_votes, "VOTES"),
                    (x_pop, "POPULARITY"),
                ] {
                    hdr_painter.text(
                        egui::pos2(hdr_left + x, hdr_cy),
                        egui::Align2::LEFT_CENTER,
                        label,
                        egui::FontId::proportional(10.5),
                        egui_colors::TEXT_MUTED,
                    );
                }
                ui.add_space(3.0);

                let list_h = (inner_h - HDR_H - FOOTER_H - SEND_H - 14.0).max(90.0);
                let mut clicked_row: Option<(usize, i32)> = None;
                const ROW_H: f32 = 26.0;
                const CHK_BOX: f32 = 14.0;
                egui::ScrollArea::vertical()
                    .id_salt("db_map_vote_scroll")
                    .max_height(list_h)
                    .min_scrolled_height(list_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.set_width(row_w);
                        for (i, m) in mv.maps.iter().enumerate() {
                            let votes = mv.votes.get(i).copied().unwrap_or(0);
                            let pick_rank = mv.picks.iter().position(|&p| p == m.id);
                            let selected = mv.selected_map == Some(i);
                            let name = mv
                                .display_names
                                .get(&m.bsp)
                                .map_or(m.bsp.as_str(), String::as_str);
                            let top_rank = ranked.iter().take(3).position(|&(idx, _)| idx == i);
                            let vote_color = match top_rank {
                                Some(0) => egui::Color32::from_rgb(80, 235, 95),
                                Some(1) => egui::Color32::from_rgb(130, 200, 110),
                                Some(2) => egui::Color32::from_rgb(180, 195, 115),
                                _ => egui_colors::TEXT_PARCHMENT,
                            };
                            // Fixed-size row rect painted directly so hover/selection never shifts
                            // layout by a single pixel.
                            let (row_rect, row_resp) = ui.allocate_exact_size(
                                egui::vec2(row_w, ROW_H),
                                egui::Sense::click(),
                            );
                            let hovered = row_resp.hovered();
                            let row_bg = if selected {
                                egui::Color32::from_rgba_unmultiplied(92, 112, 92, 110)
                            } else if hovered {
                                egui_colors::BG_HOVER
                            } else if pick_rank.is_some() {
                                egui::Color32::from_rgba_unmultiplied(154, 128, 56, 52)
                            } else if i & 1 == 1 {
                                egui::Color32::from_rgba_unmultiplied(255, 255, 255, 11)
                            } else {
                                egui::Color32::TRANSPARENT
                            };
                            let name_color = if selected || hovered || pick_rank.is_some() {
                                egui_colors::ET_TEXT_HOVER
                            } else {
                                egui_colors::TEXT_PARCHMENT
                            };
                            let name_galley = ui.ctx().fonts_mut(|f| {
                                f.layout_job(quake_colored_layout_job(
                                    name,
                                    egui::FontId::proportional(12.0),
                                    name_color,
                                ))
                            });
                            let painter = ui.painter();
                            if row_bg != egui::Color32::TRANSPARENT {
                                painter.rect_filled(row_rect, egui::CornerRadius::ZERO, row_bg);
                            }
                            if pick_rank.is_some() {
                                let accent_rect = egui::Rect::from_min_size(
                                    row_rect.min,
                                    egui::vec2(2.0, row_rect.height()),
                                );
                                painter.rect_filled(
                                    accent_rect,
                                    egui::CornerRadius::ZERO,
                                    egui_colors::ACCENT_GOLD,
                                );
                            }
                            if selected || hovered {
                                let stroke_col = if selected {
                                    egui_colors::ET_BORDER_HOVER
                                } else {
                                    egui_colors::ET_BORDER
                                };
                                painter.rect_stroke(
                                    row_rect,
                                    egui::CornerRadius::ZERO,
                                    egui::Stroke::new(1.0, stroke_col),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            let cy = row_rect.center().y;
                            let left = row_rect.left();
                            let chk_rect = egui::Rect::from_center_size(
                                egui::pos2(left + x_chk + CHK_BOX * 0.5, cy),
                                egui::vec2(CHK_BOX, CHK_BOX),
                            );
                            paint_map_vote_checkbox(painter, chk_rect, mv.multi, pick_rank);

                            // Clip map name to its column so long names never bleed into VOTES.
                            let name_clip = egui::Rect::from_min_max(
                                egui::pos2(left + x_name, row_rect.top()),
                                egui::pos2(left + x_name + name_w, row_rect.bottom()),
                            );
                            let name_pos =
                                egui::pos2(left + x_name, cy - name_galley.size().y * 0.5);
                            painter.with_clip_rect(name_clip).galley(
                                name_pos,
                                name_galley,
                                name_color,
                            );

                            let pct = if total_votes > 0 {
                                (votes * 100) / total_votes
                            } else {
                                0
                            };
                            painter.text(
                                egui::pos2(left + x_votes, cy),
                                egui::Align2::LEFT_CENTER,
                                format!("{pct:>3}% ({votes})"),
                                egui::FontId::monospace(11.0),
                                vote_color,
                            );

                            if last_played_idx == Some(i) {
                                painter.text(
                                    egui::pos2(left + x_tag, cy),
                                    egui::Align2::LEFT_CENTER,
                                    "LAST",
                                    egui::FontId::proportional(10.0),
                                    egui_colors::ACCENT_GOLD,
                                );
                            } else if m.times_played <= NEW_MAP_PLAYED_THRESHOLD {
                                painter.text(
                                    egui::pos2(left + x_tag, cy),
                                    egui::Align2::LEFT_CENTER,
                                    "NEW",
                                    egui::FontId::proportional(10.0),
                                    egui::Color32::from_rgb(90, 215, 235),
                                );
                            }

                            let bar_rect = egui::Rect::from_min_size(
                                egui::pos2(left + x_pop, cy - 5.0),
                                egui::vec2(POP_W, 10.0),
                            );
                            painter.rect_filled(
                                bar_rect,
                                egui::CornerRadius::ZERO,
                                egui_colors::BG_DARK,
                            );
                            let frac = map_popularity_fraction(mv, i);
                            if frac > 0.0 {
                                let fill_w = (bar_rect.width() * frac).max(2.0);
                                let fill_rect = egui::Rect::from_min_size(
                                    bar_rect.min,
                                    egui::vec2(fill_w, bar_rect.height()),
                                );
                                painter.rect_filled(
                                    fill_rect,
                                    egui::CornerRadius::ZERO,
                                    popularity_color(frac),
                                );
                            }
                            painter.rect_stroke(
                                bar_rect,
                                egui::CornerRadius::ZERO,
                                egui::Stroke::new(1.0, egui_colors::ET_BORDER),
                                egui::StrokeKind::Inside,
                            );

                            if row_resp.clicked() {
                                clicked_row = Some((i, m.id));
                            }
                        }
                    });

                if let Some((idx, id)) = clicked_row {
                    mv.selected_map = Some(idx);
                    if !voted {
                        if mv.multi {
                            if let Some(pos) = mv.picks.iter().position(|&p| p == id) {
                                mv.picks.remove(pos);
                            } else if mv.picks.len() < 3 {
                                mv.picks.push(id);
                            }
                        } else {
                            mv.picks = vec![id];
                        }
                    }
                }

                // Compact status strip anchoring the bottom `SEND VOTE` button to the map list.
                ui.add_space(4.0);
                ui.allocate_ui_with_layout(
                    egui::vec2(inner_w, FOOTER_H),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.set_min_size(egui::vec2(inner_w, FOOTER_H));
                        ui.set_max_size(egui::vec2(inner_w, FOOTER_H));
                        let map_count = mv.maps.len();
                        let count_str = if map_count == 1 {
                            "1 map".to_owned()
                        } else {
                            format!("{map_count} maps")
                        };
                        ui.label(
                            egui::RichText::new(count_str)
                                .size(10.5)
                                .color(egui_colors::TEXT_MUTED),
                        );
                        ui.label(
                            egui::RichText::new("•")
                                .size(10.5)
                                .color(egui_colors::TEXT_MUTED),
                        );
                        if voted {
                            ui.label(
                                egui::RichText::new("Vote submitted — waiting for next map")
                                    .size(10.5)
                                    .color(egui_colors::ACCENT_COMPATIBLE),
                            );
                        } else if mv.picks.is_empty() {
                            let hint = if mv.multi {
                                "Click up to 3 maps to pick your votes"
                            } else {
                                "Click a map to select your vote"
                            };
                            ui.label(
                                egui::RichText::new(hint)
                                    .size(10.5)
                                    .color(egui_colors::TEXT_MUTED),
                            );
                        } else {
                            let picked_names: Vec<&str> = mv
                                .picks
                                .iter()
                                .filter_map(|&pid| mv.maps.iter().find(|m| m.id == pid))
                                .map(|m| {
                                    mv.display_names
                                        .get(&m.bsp)
                                        .map_or(m.bsp.as_str(), String::as_str)
                                })
                                .collect();
                            let prefix = if mv.picks.len() > 1 {
                                "Picks: "
                            } else {
                                "Selected: "
                            };
                            ui.label(
                                egui::RichText::new(prefix)
                                    .size(10.5)
                                    .color(egui_colors::TEXT_MUTED),
                            );
                            let joined = picked_names.join(", ");
                            ui.add(
                                egui::Label::new(quake_colored_layout_job(
                                    &joined,
                                    egui::FontId::proportional(10.5),
                                    egui_colors::ACCENT_GOLD,
                                ))
                                .wrap_mode(egui::TextWrapMode::Truncate),
                            );
                        }
                    },
                );

                // Bottom full-width `SEND VOTE` button (`mapVoteSend`).
                ui.add_space(3.0);
                let send_label = if voted {
                    "VOTE CAST".to_owned()
                } else if mv.multi {
                    if mv.picks.is_empty() {
                        "SEND VOTE (PICK UP TO 3)".to_owned()
                    } else {
                        format!("SEND VOTE ({}/3)", mv.picks.len())
                    }
                } else if mv.picks.is_empty() {
                    "SELECT A MAP TO VOTE".to_owned()
                } else {
                    "SEND VOTE".to_owned()
                };
                let can_send = !voted && !mv.picks.is_empty();
                if ui
                    .add_enabled_ui(can_send, |ui| {
                        et_primary_button(ui, &send_label, egui::vec2(inner_w, SEND_H))
                    })
                    .inner
                    .clicked()
                    && let Some(cmd) = mapvote_command(mv.multi, &mv.picks)
                {
                    mv.sent = Some(cmd.clone());
                    sends.push(cmd);
                }
            });
        },
    );
}

/// Right pane of `MAP VOTE` (`mapVoteBorder1` info + history graph, `mapVoteBorder2` levelshot +
/// `.arena` description).
fn render_map_vote_info_pane(
    ui: &mut egui::Ui,
    mv: &MapVoteState,
    preview_levelshot: Option<(egui::TextureId, egui::Vec2)>,
    width: f32,
    height: f32,
) {
    let sel_idx = mv.selected_map.filter(|&i| i < mv.maps.len()).unwrap_or(0);
    let Some(entry) = mv.maps.get(sel_idx) else {
        return;
    };
    let display_name = mv
        .display_names
        .get(&entry.bsp)
        .map_or(entry.bsp.as_str(), String::as_str);
    let total_votes: i32 = mv.votes.iter().copied().sum();
    let votes = mv.votes.get(sel_idx).copied().unwrap_or(0);
    let pct = if total_votes > 0 {
        (votes * 100) / total_votes
    } else {
        0
    };
    let last_played_idx = mv
        .maps
        .iter()
        .enumerate()
        .filter(|(_, m)| m.last_played > 0)
        .min_by_key(|(_, m)| m.last_played)
        .map(|(i, _)| i);

    const BOX_GAP: f32 = 6.0;
    let box_frame = || {
        egui::Frame::new()
            .fill(egui::Color32::from_rgba_premultiplied(0, 0, 0, 56))
            .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
            .corner_radius(egui::CornerRadius::ZERO)
            .inner_margin(egui::Margin::same(6))
    };

    ui.allocate_ui_with_layout(
        egui::vec2(width, height),
        egui::Layout::top_down(egui::Align::Min),
        |ui| {
            ui.set_min_size(egui::vec2(width, height));
            ui.set_max_size(egui::vec2(width, height));
            let iw = (width - 14.0).max(150.0);

            // Top info box (`mapVoteBorder1`): sized tightly to content so there is no dead void.
            box_frame().show(ui, |ui| {
                ui.set_width(iw);
                ui.horizontal(|ui| {
                    ui.add(
                        egui::Label::new(quake_colored_layout_job(
                            display_name,
                            egui::FontId::proportional(13.0),
                            egui_colors::ET_TEXT_HOVER,
                        ))
                        .wrap_mode(egui::TextWrapMode::Truncate),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if last_played_idx == Some(sel_idx) {
                            ui.label(
                                egui::RichText::new("LAST PLAYED")
                                    .size(9.5)
                                    .strong()
                                    .color(egui_colors::ACCENT_GOLD),
                            );
                        } else if entry.times_played <= NEW_MAP_PLAYED_THRESHOLD {
                            ui.label(
                                egui::RichText::new("NEW")
                                    .size(9.5)
                                    .strong()
                                    .color(egui::Color32::from_rgb(90, 215, 235)),
                            );
                        }
                    });
                });
                ui.separator();
                let last_str = if entry.last_played <= 0 {
                    "Never".to_owned()
                } else if entry.last_played == 1 {
                    "1 map ago".to_owned()
                } else {
                    format!("{} maps ago", entry.last_played)
                };
                egui::Grid::new("db_mv_info_grid")
                    .num_columns(2)
                    .spacing([10.0, 2.0])
                    .show(ui, |ui| {
                        let kv = |ui: &mut egui::Ui, k: &str, v: String, c: egui::Color32| {
                            ui.label(
                                egui::RichText::new(k)
                                    .size(10.5)
                                    .color(egui_colors::TEXT_MUTED),
                            );
                            ui.label(egui::RichText::new(v).size(10.5).monospace().color(c));
                            ui.end_row();
                        };
                        kv(
                            ui,
                            "Votes:",
                            format!("{votes} ({pct}%)"),
                            if votes > 0 {
                                egui_colors::ACCENT_COMPATIBLE
                            } else {
                                egui_colors::TEXT_PARCHMENT
                            },
                        );
                        kv(ui, "Last Played:", last_str, egui_colors::TEXT_PARCHMENT);
                        kv(
                            ui,
                            "Times Played:",
                            entry.times_played.to_string(),
                            egui_colors::TEXT_PARCHMENT,
                        );
                        if let Some(Some(bias)) = mv.biases.get(sel_idx) {
                            let (bias_txt, bias_col) = format_map_bias(*bias);
                            kv(ui, "Map Bias:", bias_txt, bias_col);
                        }
                    });
                if !mv.history.is_empty() {
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new("RECENT HISTORY")
                            .size(9.5)
                            .strong()
                            .color(egui_colors::TEXT_MUTED),
                    );
                    ui.add_space(2.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(2.0, 2.0);
                        let sel_i32 = sel_idx as i32;
                        for (ago, &h) in mv.history.iter().rev().take(48).enumerate() {
                            let (sq, resp) =
                                ui.allocate_exact_size(egui::vec2(5.0, 8.0), egui::Sense::hover());
                            let color = if h == sel_i32 {
                                egui_colors::ACCENT_COMPATIBLE
                            } else {
                                egui_colors::TEXT_MUTED.gamma_multiply(0.45)
                            };
                            ui.painter()
                                .rect_filled(sq, egui::CornerRadius::ZERO, color);
                            if let Ok(idx) = usize::try_from(h)
                                && let Some(hist_map) = mv.maps.get(idx)
                            {
                                let n = ago + 1;
                                let suffix = if n == 1 { "map ago" } else { "maps ago" };
                                resp.on_hover_text(format!("{} ({n} {suffix})", hist_map.bsp));
                            }
                        }
                    });
                }
            });

            ui.add_space(BOX_GAP);

            // Bottom preview box (`mapVoteBorder2`: levelshot + `.arena` description) fills the
            // remaining height cleanly.
            let preview_h = ui.available_height().max(120.0);
            ui.allocate_ui_with_layout(
                egui::vec2(width, preview_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_min_size(egui::vec2(width, preview_h));
                    ui.set_max_size(egui::vec2(width, preview_h));
                    box_frame().show(ui, |ui| {
                        let ih = (preview_h - 14.0).max(90.0);
                        ui.set_min_size(egui::vec2(iw, ih));
                        ui.set_max_size(egui::vec2(iw, ih));

                        let shot_h = (iw * 0.56).clamp(112.0, (ih * 0.62).max(112.0));
                        if let Some((tex_id, natural)) = preview_levelshot {
                            let (rect, _) = ui
                                .allocate_exact_size(egui::vec2(iw, shot_h), egui::Sense::hover());
                            let painter = ui.painter();
                            painter.rect_filled(
                                rect,
                                egui::CornerRadius::ZERO,
                                egui_colors::BG_DARK,
                            );
                            let inner = rect.shrink(2.0);
                            let img_size = if natural.x > 0.0 && natural.y > 0.0 {
                                let scale =
                                    (inner.width() / natural.x).min(inner.height() / natural.y);
                                egui::vec2(
                                    (natural.x * scale).max(1.0),
                                    (natural.y * scale).max(1.0),
                                )
                            } else {
                                inner.size()
                            };
                            let img_rect = egui::Rect::from_center_size(inner.center(), img_size);
                            painter.image(
                                tex_id,
                                img_rect,
                                egui::Rect::from_min_max(
                                    egui::pos2(0.0, 0.0),
                                    egui::pos2(1.0, 1.0),
                                ),
                                egui::Color32::WHITE,
                            );
                            painter.rect_stroke(
                                rect,
                                egui::CornerRadius::ZERO,
                                egui::Stroke::new(1.0, egui_colors::ET_BORDER),
                                egui::StrokeKind::Inside,
                            );
                        } else {
                            let (rect, _) = ui
                                .allocate_exact_size(egui::vec2(iw, shot_h), egui::Sense::hover());
                            let title_galley = ui.ctx().fonts_mut(|f| {
                                f.layout_job(quake_colored_layout_job(
                                    display_name,
                                    egui::FontId::proportional(14.0),
                                    egui_colors::ET_TEXT_HOVER,
                                ))
                            });
                            let painter = ui.painter();
                            painter.rect_filled(
                                rect,
                                egui::CornerRadius::ZERO,
                                egui_colors::BG_DARK,
                            );
                            painter.rect_stroke(
                                rect,
                                egui::CornerRadius::ZERO,
                                egui::Stroke::new(1.0, egui_colors::ET_BORDER),
                                egui::StrokeKind::Inside,
                            );
                            // Subtle tactical corner brackets inside the preview frame.
                            let arm = 9.0;
                            let inset = 5.0;
                            let bracket = egui::Stroke::new(1.0, egui_colors::ET_BORDER_HOVER);
                            let r = rect.shrink(inset);
                            for (corner, dx, dy) in [
                                (r.left_top(), arm, arm),
                                (r.right_top(), -arm, arm),
                                (r.left_bottom(), arm, -arm),
                                (r.right_bottom(), -arm, -arm),
                            ] {
                                painter.line_segment(
                                    [corner, egui::pos2(corner.x + dx, corner.y)],
                                    bracket,
                                );
                                painter.line_segment(
                                    [corner, egui::pos2(corner.x, corner.y + dy)],
                                    bracket,
                                );
                            }
                            let center = rect.center();
                            let title_pos = egui::pos2(
                                center.x - title_galley.size().x * 0.5,
                                center.y - title_galley.size().y - 2.0,
                            );
                            painter.with_clip_rect(rect.shrink(10.0)).galley(
                                title_pos,
                                title_galley,
                                egui_colors::ET_TEXT_HOVER,
                            );
                            painter.text(
                                egui::pos2(center.x, center.y + 8.0),
                                egui::Align2::CENTER_CENTER,
                                format!("maps/{}.bsp", entry.bsp),
                                egui::FontId::monospace(10.0),
                                egui_colors::TEXT_MUTED,
                            );
                            painter.text(
                                egui::pos2(center.x, center.y + 24.0),
                                egui::Align2::CENTER_CENTER,
                                "No levelshot available",
                                egui::FontId::proportional(9.5),
                                egui_colors::TEXT_MUTED.gamma_multiply(0.7),
                            );
                        }
                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new("BRIEFING")
                                .size(9.5)
                                .strong()
                                .color(egui_colors::TEXT_MUTED),
                        );
                        ui.add_space(2.0);
                        let desc_h = ui.available_height().max(28.0);
                        let desc_w = (iw - 8.0).max(120.0);
                        egui::ScrollArea::vertical()
                            .id_salt("db_mv_desc_scroll")
                            .max_height(desc_h)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.set_width(desc_w);
                                if let Some(desc) = mv.descriptions.get(&entry.bsp) {
                                    let mut job = quake_colored_layout_job(
                                        desc,
                                        egui::FontId::proportional(11.0),
                                        egui_colors::TEXT_PARCHMENT,
                                    );
                                    job.wrap.max_width = desc_w;
                                    ui.add(
                                        egui::Label::new(job).wrap_mode(egui::TextWrapMode::Wrap),
                                    );
                                } else {
                                    ui.label(
                                        egui::RichText::new("No map briefing available.")
                                            .size(10.5)
                                            .italics()
                                            .color(egui_colors::TEXT_MUTED),
                                    );
                                }
                            });
                    });
                },
            );
        },
    );
}
