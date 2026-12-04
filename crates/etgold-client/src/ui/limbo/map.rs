//! Limbo command map: live (`CG_DrawMap` with spawn selection) and offline grid fallback.

use bevy::prelude::*;
use bevy_egui::egui;
use etgold_cgame::{Team as CgTeam, TerritoryRegionView};

use crate::audio::{UiAudioCue, queue_egui_ui_audio};
use crate::ui::command_map::{
    LimboMapClick, LimboMapFeedback, LimboRecentClick, MapPaintScratch, SPAWN_BANNER_SECS,
    SPAWN_RIPPLE_SECS, limbo_command_map_interactive, objective_breathe_alpha,
    paint_click_ripple_at, paint_spawn_reticle, paint_spawn_status_banner,
};
use crate::ui::state::{LimboActionEvent, LimboViewModel, MapMarkerKind};
use crate::ui::theme::egui_colors;

use super::panels::spawn_chip_button;
use super::selection::{grid_col_label, grid_row_label, map_norm_to_screen, team_egui_color};
use super::{GRID_COL_LABELS, GRID_ROW_LABELS, LiveMap, SpawnFeedback};

/// Spawn ID offset reserved for engineer-constructed forward spawns (`65..=128`, fits in `u8`).
pub(super) const TERRITORY_FORWARD_SPAWN_ID_BASE: u32 = 65;
/// Spawn ID offset reserved for squad rally points (`129..=192`, fits in `u8`).
pub(super) const TERRITORY_RALLY_SPAWN_ID_BASE: u32 = 129;

/// Formats the server `setspawnpt` command for a territory spawn ID (`0` = auto, `1..=64` =
/// region id/index, `65..=128` = `forward`, `129..=192` = `rally`) (#167).
#[must_use]
pub(super) fn format_territory_setspawnpt_command(
    regions: &[TerritoryRegionView],
    spawn_id: u32,
) -> String {
    if spawn_id == 0 {
        return "setspawnpt 0".to_owned();
    }
    if spawn_id >= TERRITORY_RALLY_SPAWN_ID_BASE {
        return "setspawnpt rally".to_owned();
    }
    if spawn_id >= TERRITORY_FORWARD_SPAWN_ID_BASE {
        return "setspawnpt forward".to_owned();
    }
    let idx = (spawn_id - 1) as usize;
    if let Some(region) = regions.iter().find(|r| r.index == idx)
        && !region.id.trim().is_empty()
    {
        return format!("setspawnpt {}", region.id.trim());
    }
    format!("setspawnpt {spawn_id}")
}

/// Category of a territory-mode spawn chip shown in the Limbo spawn selector (#53).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TerritorySpawnKind {
    /// Permanent team HQ spawn (always supplied).
    Hq,
    /// Friendly captured territory region spawn.
    Region,
    /// Engineer-constructed forward spawn inside a friendly region.
    ForwardSpawn,
    /// Active fireteam squad rally point inside a friendly region.
    RallyPoint,
}

/// One territory-mode spawn entry surfaced in the Limbo spawn selector chip bar (#53).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TerritorySpawnChip {
    /// `setspawnpt` identifier (`1..=192`, fits in `u8`).
    pub spawn_id: u32,
    /// Source territory region index.
    pub region_index: usize,
    /// Spawn category (HQ, Region, Forward Spawn, Rally Point).
    pub kind: TerritorySpawnKind,
    /// Display label for the chip button.
    pub label: String,
    /// `true` when supplied and selectable; `false` when cut off from HQ supply.
    pub available: bool,
    /// Short supply/status badge (`"HQ"`, `"SUPPLIED"`, `"CUT OFF"`, `"FWD"`, `"RALLY"`).
    pub supply_status: &'static str,
}

/// Build the Limbo spawn selector entries for active territory modes (#53), surfacing friendly
/// HQ/region spawns, constructed forward spawns, and squad rally points while marking cut-off
/// regions as unavailable.
#[must_use]
pub(super) fn collect_territory_spawn_chips(
    regions: &[TerritoryRegionView],
    team: CgTeam,
) -> Vec<TerritorySpawnChip> {
    let spectator = matches!(team, CgTeam::Spectator | CgTeam::Free);
    let mut chips = Vec::new();
    for region in regions {
        // Regions disabled by the small-population layout never offer spawns.
        if region.inactive {
            continue;
        }
        let owned_active = matches!(region.owner, CgTeam::Axis | CgTeam::Allies);
        let matches_team = if spectator {
            owned_active
        } else {
            region.owner == team || region.is_hq_team == Some(team)
        };
        if !matches_team {
            continue;
        }
        let clean_name = etgold_cvar::strip_colors(&region.name);
        let name = if clean_name.trim().is_empty() {
            format!("Sector {}", region.index + 1)
        } else {
            clean_name.trim().to_owned()
        };
        let base_id = (region.index as u32 + 1).min(64);
        let is_hq = region.is_hq_team == Some(region.owner)
            || (!spectator && region.is_hq_team == Some(team));
        let cut_off = !is_hq && region.cut_off;

        let (kind, supply_status, label) = if is_hq {
            (
                TerritorySpawnKind::Hq,
                "HQ",
                format!("#{base_id} {name} [HQ]"),
            )
        } else if cut_off {
            (
                TerritorySpawnKind::Region,
                "CUT OFF",
                format!("#{base_id} {name} [CUT OFF]"),
            )
        } else if region.contested {
            (
                TerritorySpawnKind::Region,
                "SUPPLIED",
                format!("#{base_id} {name} [CONTESTED]"),
            )
        } else {
            (
                TerritorySpawnKind::Region,
                "SUPPLIED",
                format!("#{base_id} {name}"),
            )
        };

        chips.push(TerritorySpawnChip {
            spawn_id: base_id,
            region_index: region.index,
            kind,
            label,
            available: !cut_off,
            supply_status,
        });

        if region.has_forward_spawn {
            let fwd_id = (TERRITORY_FORWARD_SPAWN_ID_BASE + region.index as u32).min(128);
            chips.push(TerritorySpawnChip {
                spawn_id: fwd_id,
                region_index: region.index,
                kind: TerritorySpawnKind::ForwardSpawn,
                label: if cut_off {
                    format!("{name} [FWD · CUT OFF]")
                } else {
                    format!("{name} [FWD]")
                },
                available: !cut_off,
                supply_status: if cut_off { "CUT OFF" } else { "FWD" },
            });
        }

        if region.has_rally_point {
            let rally_id = (TERRITORY_RALLY_SPAWN_ID_BASE + region.index as u32).min(192);
            chips.push(TerritorySpawnChip {
                spawn_id: rally_id,
                region_index: region.index,
                kind: TerritorySpawnKind::RallyPoint,
                label: if cut_off {
                    format!("{name} [RALLY · CUT OFF]")
                } else {
                    format!("{name} [RALLY]")
                },
                available: !cut_off,
                supply_status: if cut_off { "CUT OFF" } else { "RALLY" },
            });
        }
    }
    chips
}

/// Renders a visually disabled cut-off territory spawn chip with supply-loss indicator.
/// Returns `true` if the player clicked it (so callers can play a denied cue and show a notice).
fn disabled_territory_spawn_chip(ui: &mut egui::Ui, chip: &TerritorySpawnChip) -> bool {
    let cutoff_accent = egui::Color32::from_rgb(0xe8, 0x5c, 0x3f);
    let resp = egui::Frame::new()
        .fill(egui::Color32::from_rgba_unmultiplied(28, 22, 20, 185))
        .stroke(egui::Stroke::new(1.0, cutoff_accent))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::symmetric(6, 3))
        .show(ui, |ui| {
            ui.set_min_height(14.0);
            ui.label(
                egui::RichText::new(&chip.label)
                    .monospace()
                    .size(10.5)
                    .strikethrough()
                    .color(egui_colors::TEXT_MUTED),
            );
        })
        .response
        .interact(egui::Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::NotAllowed);
    }
    let clicked = resp.clicked();
    if clicked {
        queue_egui_ui_audio(ui.ctx(), UiAudioCue::Cancel);
    }
    resp.on_hover_text(format!(
        "Sector #{} ({}) — cut off from HQ supply; spawning and resupply disabled",
        chip.region_index + 1,
        chip.supply_status
    ));
    clicked
}

/// Live command map (`CG_DrawMap` interactive) + compact spawnpoint selector buttons.
pub(super) fn render_live_command_map(
    ui: &mut egui::Ui,
    map: &LiveMap<'_>,
    limbo: &LimboViewModel,
    now_secs: f64,
    spawn_feedback: &mut Option<SpawnFeedback>,
    scratch: &mut MapPaintScratch,
) -> Option<u32> {
    let side = ui.available_width().clamp(220.0, 352.0);
    let coords = map.data.effective_coords(map.state);
    let mut picked = None;

    let territory_active = map.state.territory.is_active();
    let territory_overlay = territory_active.then(|| map.state.territory.map_overlay_ref());
    let selected = limbo.selected_spawn_id;

    let map_feedback = LimboMapFeedback {
        selected_spawn_id: selected.min(u32::from(u8::MAX)) as u8,
        recent_click: spawn_feedback.as_ref().map(|fb| LimboRecentClick {
            age_secs: (now_secs - fb.triggered_at).max(0.0) as f32,
            message: fb.message.as_str(),
            rejected: fb.rejected,
            world_pos: fb.world_pos,
        }),
    };

    let mut map_click = None;
    ui.vertical_centered(|ui| {
        map_click = limbo_command_map_interactive(
            ui,
            egui::vec2(side, side),
            coords.as_ref(),
            map.textures,
            map.icons,
            territory_overlay,
            map.state.active_capture_zone.as_ref(),
            now_secs,
            map_feedback,
            scratch,
        );
    });

    match map_click {
        Some(LimboMapClick::Selected {
            spawn_id,
            label,
            world_pos,
        }) => {
            picked = Some(u32::from(spawn_id));
            *spawn_feedback = Some(SpawnFeedback {
                triggered_at: now_secs,
                message: format!("SPAWN SET: {}", label.to_ascii_uppercase()),
                rejected: false,
                world_pos: Some(world_pos),
                offline_norm_pos: None,
            });
        }
        Some(LimboMapClick::Rejected { reason, world_pos }) => {
            *spawn_feedback = Some(SpawnFeedback {
                triggered_at: now_secs,
                message: format!("UNAVAILABLE: {}", reason.to_ascii_uppercase()),
                rejected: true,
                world_pos: Some(world_pos),
                offline_norm_pos: None,
            });
        }
        None => {}
    }

    ui.add_space(5.0);
    let spectator = matches!(map.live.team, CgTeam::Spectator | CgTeam::Free);
    let territory_chips = if territory_active {
        collect_territory_spawn_chips(map.state.territory.regions(), map.live.team)
    } else {
        Vec::new()
    };

    if territory_active {
        let supplied = territory_chips
            .iter()
            .filter(|c| {
                matches!(c.kind, TerritorySpawnKind::Hq | TerritorySpawnKind::Region) && c.available
            })
            .count();
        let cut_off = territory_chips
            .iter()
            .filter(|c| c.kind == TerritorySpawnKind::Region && !c.available)
            .count();
        let fwd_count = territory_chips
            .iter()
            .filter(|c| c.kind == TerritorySpawnKind::ForwardSpawn && c.available)
            .count();
        let rally_count = territory_chips
            .iter()
            .filter(|c| c.kind == TerritorySpawnKind::RallyPoint && c.available)
            .count();
        ui.horizontal_wrapped(|ui| {
            ui.label(
                egui::RichText::new(format!("SUPPLY: {supplied} OK"))
                    .monospace()
                    .size(10.0)
                    .strong()
                    .color(egui_colors::ACCENT_COMPATIBLE),
            );
            if cut_off > 0 {
                ui.label(
                    egui::RichText::new(format!("· {cut_off} CUT OFF"))
                        .monospace()
                        .size(10.0)
                        .strong()
                        .color(egui::Color32::from_rgb(0xe8, 0x5c, 0x3f)),
                );
            }
            if fwd_count > 0 {
                ui.label(
                    egui::RichText::new(format!("· {fwd_count} FWD"))
                        .monospace()
                        .size(10.0)
                        .color(egui_colors::ACCENT_GOLD),
                );
            }
            if rally_count > 0 {
                ui.label(
                    egui::RichText::new(format!("· {rally_count} RALLY"))
                        .monospace()
                        .size(10.0)
                        .color(egui_colors::ACCENT_COMPATIBLE),
                );
            }
        });
        ui.add_space(2.0);
    }

    ui.horizontal_wrapped(|ui| {
        if spawn_chip_button(ui, "Auto (0)", selected == 0) {
            picked = Some(0);
            *spawn_feedback = Some(SpawnFeedback {
                triggered_at: now_secs,
                message: "SPAWN SET: AUTO (DEFAULT)".to_owned(),
                rejected: false,
                world_pos: None,
                offline_norm_pos: None,
            });
        }
        if territory_active && !territory_chips.is_empty() {
            let regions = map.state.territory.regions();
            for chip in &territory_chips {
                let region_pos = regions
                    .iter()
                    .find(|r| r.index == chip.region_index)
                    .map(|r| r.center.truncate());
                if !chip.available {
                    if disabled_territory_spawn_chip(ui, chip) {
                        *spawn_feedback = Some(SpawnFeedback {
                            triggered_at: now_secs,
                            message: format!(
                                "UNAVAILABLE: {} — CUT OFF FROM HQ",
                                chip.label.to_ascii_uppercase()
                            ),
                            rejected: true,
                            world_pos: region_pos,
                            offline_norm_pos: None,
                        });
                    }
                    continue;
                }
                let is_sel = selected == chip.spawn_id;
                if spawn_chip_button(ui, &chip.label, is_sel) {
                    picked = Some(chip.spawn_id);
                    *spawn_feedback = Some(SpawnFeedback {
                        triggered_at: now_secs,
                        message: format!("SPAWN SET: {}", chip.label.to_ascii_uppercase()),
                        rejected: false,
                        world_pos: region_pos,
                        offline_norm_pos: None,
                    });
                }
            }
        }
        for s in map.state.spawn_points.values() {
            if !s.active || (!spectator && s.team != map.live.team) {
                continue;
            }
            let id = u32::from(s.index);
            if territory_chips.iter().any(|c| c.spawn_id == id) {
                continue;
            }
            let label = format!("#{id} {}", etgold_cvar::strip_colors(&s.name));
            let is_sel = selected == id;
            if spawn_chip_button(ui, &label, is_sel) {
                picked = Some(id);
                let world_pos = s.origin.map(|v| v.truncate()).or_else(|| {
                    map.icons
                        .iter()
                        .find(|ic| ic.spawn_id == Some(s.index))
                        .map(|ic| ic.world)
                });
                *spawn_feedback = Some(SpawnFeedback {
                    triggered_at: now_secs,
                    message: format!("SPAWN SET: {}", label.to_ascii_uppercase()),
                    rejected: false,
                    world_pos,
                    offline_norm_pos: None,
                });
            }
        }
    });
    picked
}

/// Offline tactical Command Map with `A`–`H` / `1`–`8` grid coordinates and clickable spawn pins.
pub(super) fn render_offline_command_map(
    ui: &mut egui::Ui,
    levelshot: Option<egui::TextureId>,
    limbo: &mut LimboViewModel,
    now_secs: f64,
    spawn_feedback: &mut Option<SpawnFeedback>,
    actions: &mut MessageWriter<LimboActionEvent>,
) {
    let side = ui.available_width().clamp(220.0, 340.0);
    let mut clicked_spawn: Option<(u32, String, [f32; 2])> = None;

    ui.vertical_centered(|ui| {
        let (outer, response) =
            ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::click());
        let painter = ui.painter_at(outer);

        // Reserve 16px top/left strips for A-H and 1-8 tactical grid labels.
        let axis_pad = 16.0;
        let map_rect = egui::Rect::from_min_max(
            egui::pos2(outer.left() + axis_pad, outer.top() + axis_pad),
            outer.max,
        );

        // Backdrop and grid header bars.
        painter.rect_filled(outer, egui::CornerRadius::ZERO, egui_colors::ET_TAB_BG);
        painter.rect_filled(
            map_rect,
            egui::CornerRadius::ZERO,
            egui::Color32::from_rgb(0x16, 0x1d, 0x14),
        );
        if let Some(tex) = levelshot {
            painter.image(
                tex,
                map_rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        }

        let cols = GRID_COL_LABELS.len();
        let rows = GRID_ROW_LABELS.len();
        let col_w = map_rect.width() / cols as f32;
        let row_h = map_rect.height() / rows as f32;
        let grid_stroke = egui::Stroke::new(1.0, egui::Color32::from_rgb(0x25, 0x30, 0x22));

        for col in 0..cols {
            let x = map_rect.left() + col as f32 * col_w;
            if col > 0 {
                painter.line_segment(
                    [
                        egui::pos2(x, map_rect.top()),
                        egui::pos2(x, map_rect.bottom()),
                    ],
                    grid_stroke,
                );
            }
            if let Some(label) = grid_col_label(col) {
                painter.text(
                    egui::pos2(x + col_w * 0.5, outer.top() + axis_pad * 0.5),
                    egui::Align2::CENTER_CENTER,
                    label,
                    egui::FontId::monospace(9.5),
                    egui_colors::ET_TEXT_HEADER,
                );
            }
        }

        for row in 0..rows {
            let y = map_rect.top() + row as f32 * row_h;
            if row > 0 {
                painter.line_segment(
                    [
                        egui::pos2(map_rect.left(), y),
                        egui::pos2(map_rect.right(), y),
                    ],
                    grid_stroke,
                );
            }
            if let Some(label) = grid_row_label(row) {
                painter.text(
                    egui::pos2(outer.left() + axis_pad * 0.5, y + row_h * 0.5),
                    egui::Align2::CENTER_CENTER,
                    label,
                    egui::FontId::monospace(9.5),
                    egui_colors::ET_TEXT_HEADER,
                );
            }
        }

        painter.rect_stroke(
            map_rect,
            egui::CornerRadius::ZERO,
            egui::Stroke::new(1.0, egui_colors::ET_BORDER),
            egui::StrokeKind::Inside,
        );
        painter.rect_stroke(
            outer,
            egui::CornerRadius::ZERO,
            egui::Stroke::new(1.0, egui_colors::ET_BORDER),
            egui::StrokeKind::Inside,
        );

        // Helper to draw a legible tactical tag pill behind map labels, clamped inside `map_rect`.
        let paint_map_tag =
            |pos: egui::Pos2, text: String, font: egui::FontId, fg: egui::Color32| {
                let galley = painter.layout_no_wrap(text, font, fg);
                let pad = egui::vec2(4.0, 1.5);
                let sz = galley.size() + pad * 2.0;
                let cx = pos.x.clamp(
                    map_rect.left() + sz.x * 0.5 + 2.0,
                    map_rect.right() - sz.x * 0.5 - 2.0,
                );
                let cy = pos.y.clamp(
                    map_rect.top() + sz.y * 0.5 + 2.0,
                    map_rect.bottom() - sz.y * 0.5 - 2.0,
                );
                let pill = egui::Rect::from_center_size(egui::pos2(cx, cy), sz);
                painter.rect_filled(
                    pill,
                    egui::CornerRadius::ZERO,
                    egui::Color32::from_rgba_unmultiplied(10, 14, 10, 195),
                );
                painter.galley(pill.min + pad, galley, fg);
            };

        // Objective, hazard, and teammate markers.
        for marker in &limbo.markers {
            let pos = map_norm_to_screen(map_rect, marker.norm_pos);
            let (color, glyph, radius) = match marker.kind {
                MapMarkerKind::Objective => (egui_colors::ACCENT_GOLD, "OBJ", 7.5),
                MapMarkerKind::Teammate => (team_egui_color(marker.team), "•", 4.5),
                MapMarkerKind::LocalPlayer => (egui_colors::ACCENT_COMPATIBLE, "YOU", 6.0),
                MapMarkerKind::Hazard => (egui_colors::ACCENT_CRIMSON, "!", 7.0),
            };
            painter.circle_filled(pos, radius, color);
            painter.circle_stroke(
                pos,
                radius + 1.0,
                egui::Stroke::new(1.0, egui::Color32::from_black_alpha(180)),
            );
            // Offset label above marker, shifting further up if a spawn pin sits right above it.
            let near_spawn_above = limbo.spawn_points.iter().any(|p| {
                let sp = map_norm_to_screen(map_rect, p.norm_pos);
                (sp.x - pos.x).abs() < 64.0 && sp.y <= pos.y && (pos.y - sp.y) < 34.0
            });
            let label_y = if near_spawn_above {
                pos.y + radius + 11.0
            } else {
                pos.y - radius - 10.5
            };
            paint_map_tag(
                egui::pos2(pos.x, label_y),
                format!("{glyph}: {}", marker.label),
                egui::FontId::proportional(10.0),
                egui_colors::TEXT_PARCHMENT,
            );
        }

        // Clickable spawnpoint pins.
        let click_pos = response
            .clicked()
            .then(|| response.interact_pointer_pos())
            .flatten();
        let hover_pos = response.hover_pos();
        let mut hovered_pin = false;
        let breathe = 0.65 + 0.35 * objective_breathe_alpha(now_secs, false);

        for pin in &limbo.spawn_points {
            let pos = map_norm_to_screen(map_rect, pin.norm_pos);
            let is_selected = limbo.selected_spawn_id == pin.id;
            let is_hovered = hover_pos.is_some_and(|hp| hp.distance(pos) <= 18.0);
            if is_hovered {
                hovered_pin = true;
            }
            let pin_color = team_egui_color(pin.team);
            let radius = if is_selected { 10.5 } else { 8.0 };

            painter.circle_filled(pos, radius, pin_color);
            painter.circle_stroke(
                pos,
                radius + 2.0,
                egui::Stroke::new(
                    if is_selected { 2.0 } else { 1.0 },
                    if is_selected || is_hovered {
                        egui_colors::ACCENT_GOLD
                    } else {
                        egui_colors::TEXT_PARCHMENT
                    },
                ),
            );
            painter.text(
                pos,
                egui::Align2::CENTER_CENTER,
                format!("{}", pin.id),
                egui::FontId::monospace(10.0),
                egui_colors::TEXT_PARCHMENT,
            );
            if is_selected {
                paint_spawn_reticle(
                    &painter,
                    map_rect,
                    pos,
                    radius,
                    egui_colors::ACCENT_GOLD,
                    breathe,
                    "SPAWN",
                );
            }
            paint_map_tag(
                pos + egui::vec2(0.0, radius + 11.0),
                pin.name.clone(),
                egui::FontId::proportional(10.0),
                if is_selected {
                    egui_colors::ACCENT_GOLD
                } else {
                    egui_colors::TEXT_PARCHMENT
                },
            );

            if let Some(cp) = click_pos
                && cp.distance(pos) <= 18.0
            {
                clicked_spawn = Some((pin.id, pin.name.clone(), pin.norm_pos));
            }
        }
        if hover_pos.is_some() {
            ui.ctx().set_cursor_icon(if hovered_pin {
                egui::CursorIcon::PointingHand
            } else {
                egui::CursorIcon::Default
            });
        }
        if let Some(fb) = spawn_feedback.as_ref() {
            let age = (now_secs - fb.triggered_at).max(0.0) as f32;
            if age < SPAWN_RIPPLE_SECS
                && let Some(norm) = fb.offline_norm_pos
            {
                paint_click_ripple_at(
                    &painter,
                    map_norm_to_screen(map_rect, norm),
                    age,
                    fb.rejected,
                );
            }
            if age < SPAWN_BANNER_SECS {
                paint_spawn_status_banner(&painter, map_rect, &fb.message, age, fb.rejected);
            }
        }
    });

    if let Some((spawn_id, name, norm_pos)) = clicked_spawn {
        queue_egui_ui_audio(ui.ctx(), UiAudioCue::Select);
        limbo.selected_spawn_id = spawn_id;
        actions.write(LimboActionEvent::SelectSpawn(spawn_id));
        *spawn_feedback = Some(SpawnFeedback {
            triggered_at: now_secs,
            message: format!("SPAWN SET: {}", name.to_ascii_uppercase()),
            rejected: false,
            world_pos: None,
            offline_norm_pos: Some(norm_pos),
        });
    }

    ui.add_space(5.0);
    // Compact spawnpoint selector buttons right below the Command Map.
    ui.horizontal_wrapped(|ui| {
        if spawn_chip_button(ui, "Auto (0)", limbo.selected_spawn_id == 0) {
            limbo.selected_spawn_id = 0;
            actions.write(LimboActionEvent::SelectSpawn(0));
            *spawn_feedback = Some(SpawnFeedback {
                triggered_at: now_secs,
                message: "SPAWN SET: AUTO (DEFAULT)".to_owned(),
                rejected: false,
                world_pos: None,
                offline_norm_pos: None,
            });
        }
        let pins: Vec<(u32, String, [f32; 2])> = limbo
            .spawn_points
            .iter()
            .map(|p| (p.id, p.name.clone(), p.norm_pos))
            .collect();
        for (id, name, norm_pos) in pins {
            let label = format!("#{id} {name}");
            if spawn_chip_button(ui, &label, limbo.selected_spawn_id == id) {
                limbo.selected_spawn_id = id;
                actions.write(LimboActionEvent::SelectSpawn(id));
                *spawn_feedback = Some(SpawnFeedback {
                    triggered_at: now_secs,
                    message: format!("SPAWN SET: {}", name.to_ascii_uppercase()),
                    rejected: false,
                    world_pos: None,
                    offline_norm_pos: Some(norm_pos),
                });
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_region(index: usize, name: &str, owner: CgTeam) -> TerritoryRegionView {
        TerritoryRegionView {
            index,
            id: format!("r{index}"),
            name: name.to_owned(),
            owner,
            capturing_team: owner,
            progress_pct: 100,
            is_hq_team: None,
            cut_off: false,
            contested: false,
            has_forward_spawn: false,
            has_rally_point: false,
            attackable_by_axis: false,
            attackable_by_allies: false,
            center: glam::Vec3::ZERO,
            half_extents_xy: [256.0, 256.0],
            points_axis: 0,
            points_allies: 0,
            points_total: 1,
            inactive: false,
        }
    }

    #[test]
    fn territory_spawn_chips_skip_inactive_regions() {
        let mut hq = sample_region(0, "Allied Base", CgTeam::Allies);
        hq.is_hq_team = Some(CgTeam::Allies);
        let mut radar = sample_region(1, "Radar Hill", CgTeam::Allies);
        radar.inactive = true;
        radar.has_forward_spawn = true;
        radar.has_rally_point = true;

        let chips = collect_territory_spawn_chips(&[hq, radar.clone()], CgTeam::Allies);
        assert_eq!(chips.len(), 1);
        assert_eq!(chips[0].kind, TerritorySpawnKind::Hq);
        assert!(collect_territory_spawn_chips(&[radar], CgTeam::Spectator).is_empty());
    }

    #[test]
    fn territory_spawn_chips_surface_hq_region_forward_rally_and_mark_cutoff_disabled() {
        let mut hq = sample_region(0, "Allied Base", CgTeam::Allies);
        hq.is_hq_team = Some(CgTeam::Allies);

        let mut front = sample_region(1, "Bridge", CgTeam::Allies);
        front.has_forward_spawn = true;
        front.has_rally_point = true;

        let mut pocket = sample_region(2, "East Village", CgTeam::Allies);
        pocket.cut_off = true;
        pocket.has_forward_spawn = true;

        let enemy = sample_region(3, "Axis Depot", CgTeam::Axis);

        let chips = collect_territory_spawn_chips(&[hq, front, pocket, enemy], CgTeam::Allies);
        assert_eq!(chips.len(), 6);

        // HQ spawn is always available.
        assert_eq!(chips[0].kind, TerritorySpawnKind::Hq);
        assert!(chips[0].available);
        assert_eq!(chips[0].supply_status, "HQ");
        assert!(chips[0].label.contains("Allied Base"));

        // Supplied front region + constructed forward spawn + squad rally point are available.
        assert_eq!(chips[1].kind, TerritorySpawnKind::Region);
        assert!(chips[1].available);
        assert_eq!(chips[1].supply_status, "SUPPLIED");

        assert_eq!(chips[2].kind, TerritorySpawnKind::ForwardSpawn);
        assert!(chips[2].available);
        assert_eq!(chips[2].supply_status, "FWD");
        assert!(chips[2].label.contains("[FWD]"));

        assert_eq!(chips[3].kind, TerritorySpawnKind::RallyPoint);
        assert!(chips[3].available);
        assert_eq!(chips[3].supply_status, "RALLY");
        assert!(chips[3].label.contains("[RALLY]"));

        // Cut-off region and its forward spawn are visibly disabled/unavailable.
        assert_eq!(chips[4].kind, TerritorySpawnKind::Region);
        assert!(!chips[4].available);
        assert_eq!(chips[4].supply_status, "CUT OFF");
        assert!(chips[4].label.contains("CUT OFF"));

        assert_eq!(chips[5].kind, TerritorySpawnKind::ForwardSpawn);
        assert!(!chips[5].available);
        assert_eq!(chips[5].supply_status, "CUT OFF");

        // Enemy-owned regions are excluded for Allies players.
        assert!(chips.iter().all(|c| !c.label.contains("Axis Depot")));
    }
}
