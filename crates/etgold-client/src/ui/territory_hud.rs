//! W:ET-style top-of-HUD Territory / Frontline / Conquest status strip, ticket counter, and
//! dominance hold countdown bar (#163).
//!
//! Registered in [`HudLayout`] as `"territory_status"` (anchored `TopMiddle`) so `edithud`,
//! `cg_altHud`, `cg_hudScale`, and `cg_draw2D 0` integrate cleanly. Uses the restrained 2003
//! W:ET military-field palette (`CornerRadius::ZERO`, 1px `ET_BORDER`, `ET_HEADER_OLIVE`,
//! `ET_FLAP_BG`, `ACCENT_CRIMSON`, `ACCENT_ALLIES`, `ACCENT_GOLD`, `TEXT_PARCHMENT`).

use std::collections::VecDeque;

use bevy::prelude::*;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};
use etgold_cgame::territory::{DOMINANCE_FINAL_WARNING_MS, TerritoryMapOverlayRef};
use etgold_cgame::{GameStateKind, Team as CgTeam, TerritoryPreset};

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::ui::command_map::{objective_breathe_alpha, territory_owner_color};
use crate::ui::hud_layout::HudLayout;
use crate::ui::state::{CvarStore, HudViewModel, UiOverlays, UiScreen};
use crate::ui::theme::egui_colors;
use crate::ui::vfs_assets::{UiVfsImages, egui_texture};
use crate::ui::virtual_screen::{VRect, VirtualScreen};

/// [`HudLayout`] component name for the top-of-HUD territory status strip.
pub const TERRITORY_STATUS_COMPONENT: &str = "territory_status";

/// Stock `640x480` virtual rectangle for [`TERRITORY_STATUS_COMPONENT`] (centered at top edge,
/// clear of top-left `fireteam` and top-right `compass`).
pub const TERRITORY_STATUS_RECT: VRect = VRect::new(224.0, 4.0, 192.0, 24.0);

/// Cut-off HQ supply warning tint (`#e85c3f`), matching command-map cut-off highlights.
const CUT_OFF_COLOR: egui::Color32 = egui::Color32::from_rgb(0xe8, 0x5c, 0x3f);

/// Neutral sector pip fill (muted slate olive-grey).
const NEUTRAL_PIP_COLOR: egui::Color32 = egui::Color32::from_rgb(0x52, 0x58, 0x54);

/// One compact sector pip in the top-of-HUD territory status strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SectorPipView {
    /// Region index in [`TerritoryMapOverlayRef::regions`].
    pub region_index: usize,
    /// Current owning team (`Team::Free` = neutral).
    pub owner: CgTeam,
    /// `true` when the sector is actively contested.
    pub contested: bool,
    /// `true` when the sector is disconnected from its owning team's HQ.
    pub cut_off: bool,
    /// `true` when this sector is the active Frontline sector (`active_front_index`).
    pub is_active_front: bool,
}

/// Mode-specific top-of-HUD territory status summary (zero-clone except caller-owned pip slice).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerritoryStatusCounts {
    /// Active territory mode preset.
    pub mode: TerritoryPreset,
    /// Non-HQ sectors controlled by Axis.
    pub axis_sectors: usize,
    /// Non-HQ sectors controlled by Allies.
    pub allies_sectors: usize,
    /// Non-HQ neutral sectors.
    pub neutral_sectors: usize,
    /// Total non-HQ sectors (falls back to all regions if a map has only HQ sectors).
    pub total_sectors: usize,
    /// Axis Conquest tickets (`0` outside Conquest).
    pub axis_tickets: u32,
    /// Allies Conquest tickets (`0` outside Conquest).
    pub allies_tickets: u32,
    /// `true` in Conquest when Allies hold more sectors and Axis is bleeding tickets.
    pub axis_bleeding: bool,
    /// `true` in Conquest when Axis holds more sectors and Allies is bleeding tickets.
    pub allies_bleeding: bool,
    /// Axis team territory score.
    pub axis_score: u32,
    /// Allies team territory score.
    pub allies_score: u32,
    /// Team currently holding the dominance threshold, if any.
    pub hold_team: Option<CgTeam>,
    /// Dominance hold countdown progress (`0..=100`).
    pub hold_progress_pct: u8,
    /// Milliseconds left on the dominance hold (`None` when no hold is running or the server
    /// does not advertise the hold duration).
    pub hold_remaining_ms: Option<i32>,
}

impl TerritoryStatusCounts {
    /// Whether the secondary dominance-hold countdown bar should appear beneath the main strip.
    #[must_use]
    pub const fn shows_dominance_bar(self) -> bool {
        self.hold_team.is_some() && self.hold_progress_pct > 0
    }
}

/// Extracts sector counts, Conquest ticket bleed cues, and ordered non-HQ sector pips into
/// `pips_out` (reusing its capacity across frames).
#[must_use]
pub fn build_territory_status_into(
    overlay: TerritoryMapOverlayRef<'_>,
    pips_out: &mut Vec<SectorPipView>,
) -> TerritoryStatusCounts {
    pips_out.clear();
    let has_non_hq = overlay
        .regions
        .iter()
        .any(|r| r.is_hq_team.is_none() && !r.inactive);

    let mut axis_sectors = 0usize;
    let mut allies_sectors = 0usize;
    let mut neutral_sectors = 0usize;

    let mut push_region = |r: &etgold_cgame::TerritoryRegionView| {
        // Inactive regions (small-population layout) are out of play: no pip, not counted.
        if r.inactive || (has_non_hq && r.is_hq_team.is_some()) {
            return;
        }
        match r.owner {
            CgTeam::Axis => axis_sectors += 1,
            CgTeam::Allies => allies_sectors += 1,
            CgTeam::Free | CgTeam::Spectator => neutral_sectors += 1,
        }
        pips_out.push(SectorPipView {
            region_index: r.index,
            owner: r.owner,
            contested: r.contested,
            cut_off: r.cut_off,
            is_active_front: overlay.mode == TerritoryPreset::Frontline
                && overlay.active_front_index == Some(r.index),
        });
    };

    if overlay.mode == TerritoryPreset::Frontline && !overlay.links.is_empty() {
        let ordered = frontline_chain_order(overlay);
        for idx in ordered {
            if let Some(r) = overlay.regions.iter().find(|reg| reg.index == idx) {
                push_region(r);
            }
        }
    } else {
        for r in overlay.regions {
            push_region(r);
        }
    }

    let total_sectors = axis_sectors + allies_sectors + neutral_sectors;
    let axis_bleeding = overlay.mode == TerritoryPreset::Conquest && axis_sectors < allies_sectors;
    let allies_bleeding =
        overlay.mode == TerritoryPreset::Conquest && allies_sectors < axis_sectors;

    TerritoryStatusCounts {
        mode: overlay.mode,
        axis_sectors,
        allies_sectors,
        neutral_sectors,
        total_sectors,
        axis_tickets: overlay.axis_tickets,
        allies_tickets: overlay.allies_tickets,
        axis_bleeding,
        allies_bleeding,
        axis_score: overlay.axis_score,
        allies_score: overlay.allies_score,
        hold_team: overlay.hold_team,
        hold_progress_pct: overlay.hold_progress_pct.min(100),
        hold_remaining_ms: None,
    }
}

/// Orders region indices along the Frontline chain starting from the Axis HQ via adjacency links.
fn frontline_chain_order(overlay: TerritoryMapOverlayRef<'_>) -> Vec<usize> {
    let Some(start) = overlay
        .regions
        .iter()
        .find(|r| r.is_hq_team == Some(CgTeam::Axis))
        .map(|r| r.index)
    else {
        return overlay.regions.iter().map(|r| r.index).collect();
    };
    let mut visited = Vec::with_capacity(overlay.regions.len());
    let mut queue = VecDeque::with_capacity(overlay.regions.len());
    visited.push(start);
    queue.push_back(start);

    while let Some(curr) = queue.pop_front() {
        let mut neighbors: Vec<usize> = overlay
            .links
            .iter()
            .filter_map(|link| {
                if link.from == curr {
                    Some(link.to)
                } else if link.to == curr {
                    Some(link.from)
                } else {
                    None
                }
            })
            .collect();
        neighbors.sort_unstable();
        for next in neighbors {
            if !visited.contains(&next) {
                visited.push(next);
                queue.push_back(next);
            }
        }
    }
    for r in overlay.regions {
        if !visited.contains(&r.index) {
            visited.push(r.index);
        }
    }
    visited
}

/// Uppercase mode tag shown in the territory HUD header tab.
#[must_use]
pub const fn mode_header_label(mode: TerritoryPreset) -> &'static str {
    match mode {
        TerritoryPreset::Territory => "TERRITORY",
        TerritoryPreset::Frontline => "FRONTLINE",
        TerritoryPreset::Conquest => "CONQUEST",
    }
}

/// Formats the side numeric tile text for `team` (Conquest tickets with bleed cue, or controlled
/// sector count in Territory / Frontline).
#[must_use]
pub fn format_side_counter(counts: TerritoryStatusCounts, team: CgTeam) -> String {
    match (counts.mode, team) {
        (TerritoryPreset::Conquest, CgTeam::Axis) => {
            if counts.axis_bleeding {
                format!("{} ▼", counts.axis_tickets)
            } else {
                counts.axis_tickets.to_string()
            }
        }
        (TerritoryPreset::Conquest, CgTeam::Allies) => {
            if counts.allies_bleeding {
                format!("▼ {}", counts.allies_tickets)
            } else {
                counts.allies_tickets.to_string()
            }
        }
        (_, CgTeam::Axis) => counts.axis_sectors.to_string(),
        (_, CgTeam::Allies) => counts.allies_sectors.to_string(),
        _ => "0".to_owned(),
    }
}

/// Formats the dominance-hold countdown label underneath the status strip: a `m:ss` countdown
/// to the holder's victory when the server advertises the hold duration, else the hold progress.
#[must_use]
pub fn format_dominance_hold_label(
    team: CgTeam,
    progress_pct: u8,
    remaining_ms: Option<i32>,
) -> String {
    let team_name = team.display_name().to_ascii_uppercase();
    match remaining_ms {
        Some(ms) => {
            let secs = (ms.max(0) + 999) / 1000;
            format!(
                "{team_name} WIN IN {}:{:02} · DOMINANCE",
                secs / 60,
                secs % 60
            )
        }
        None => format!("{team_name} DOMINANCE HOLD · {}%", progress_pct.min(100)),
    }
}

/// Screen-space rectangle of the main `"territory_status"` HUD strip (`None` when hidden or
/// `cg_draw2D 0`).
#[must_use]
pub fn territory_status_strip_rect(
    content: egui::Rect,
    vs: &VirtualScreen,
    layout: &HudLayout,
) -> Option<egui::Rect> {
    let anchor = layout.place(TERRITORY_STATUS_COMPONENT, TERRITORY_STATUS_RECT)?;
    let r = vs.to_screen(anchor.rect, anchor.h, anchor.v);
    let min_w = vs.px(180.0).max(168.0);
    let min_h = vs.px(22.0).max(20.0);
    let w = r.w.max(min_w);
    let h = r.h.max(min_h);
    let cx = content.min.x + r.x + r.w * 0.5;
    let top = content.min.y + r.y;
    Some(egui::Rect::from_min_size(
        egui::pos2(cx - w * 0.5, top),
        egui::vec2(w, h),
    ))
}

/// Screen-space rectangle of the dominance hold countdown bar stacked directly under `strip_rect`.
#[must_use]
pub fn dominance_hold_bar_rect(strip_rect: egui::Rect, vs: &VirtualScreen) -> egui::Rect {
    let gap = vs.px(2.0).max(2.0);
    let h = vs.px(13.0).max(14.0);
    egui::Rect::from_min_size(
        egui::pos2(strip_rect.left(), strip_rect.bottom() + gap),
        egui::vec2(strip_rect.width(), h),
    )
}

/// Full screen-space footprint occupied by the top-of-HUD territory status widget (including the
/// dominance hold strip when active), or `None` when hidden / `cg_draw2D 0`.
///
/// Used by [`crate::ui::compass::active_capture_zone_bar_rect_stacked`] so the capture-zone bar
/// stacks cleanly underneath with zero overlap at any `cg_hudScale` or aspect ratio.
#[must_use]
pub fn territory_status_occupied_rect(
    content: egui::Rect,
    vs: &VirtualScreen,
    layout: &HudLayout,
    has_dominance_bar: bool,
) -> Option<egui::Rect> {
    let strip = territory_status_strip_rect(content, vs, layout)?;
    if has_dominance_bar {
        Some(strip.union(dominance_hold_bar_rect(strip, vs)))
    } else {
        Some(strip)
    }
}

/// Whether the territory status HUD should draw on this frame.
#[must_use]
pub const fn should_draw_territory_status(
    in_game: bool,
    frame_active: bool,
    show_limbo: bool,
    intermission: bool,
    territory_active: bool,
    draw_2d: bool,
    has_placement: bool,
) -> bool {
    in_game
        && frame_active
        && !show_limbo
        && !intermission
        && territory_active
        && draw_2d
        && has_placement
}

#[derive(Default)]
pub struct TerritoryHudCache {
    cvar_gen: Option<u64>,
    draw_2d: bool,
    hud_scale: Option<f32>,
    axis_flag: Option<(egui::TextureId, egui::Vec2)>,
    allies_flag: Option<(egui::TextureId, egui::Vec2)>,
    flags_synced: bool,
    pips: Vec<SectorPipView>,
}

impl TerritoryHudCache {
    fn refresh_cvars(&mut self, reg: &etgold_cvar::CvarRegistry) {
        let generation = reg.generation();
        if self.cvar_gen == Some(generation) {
            return;
        }
        self.cvar_gen = Some(generation);
        self.draw_2d = reg.get_i32("cg_draw2D").unwrap_or(1) != 0;
        self.hud_scale = reg
            .get_f32("cg_hudScale")
            .filter(|s| s.is_finite() && *s > 0.0);
    }

    fn sync_flags(&mut self, contexts: &mut EguiContexts, ui_images: Option<&UiVfsImages>) {
        self.flags_synced = true;
        self.axis_flag = None;
        self.allies_flag = None;
        let Some(imgs) = ui_images else {
            return;
        };
        if imgs.is_empty() {
            return;
        }
        self.axis_flag = egui_texture(contexts, imgs, "gfx/limbo/flag_axis")
            .or_else(|| egui_texture(contexts, imgs, "gfx/limbo/cm_flagaxis"));
        self.allies_flag = egui_texture(contexts, imgs, "gfx/limbo/flag_allied")
            .or_else(|| egui_texture(contexts, imgs, "gfx/limbo/cm_flagallied"));
    }
}

fn effective_hud_scale(cvar: Option<f32>, hud: Option<&HudViewModel>) -> f32 {
    let vm = hud
        .map(|h| h.hud_scale)
        .filter(|s| s.is_finite() && *s > 0.0);
    match (cvar, vm) {
        (Some(c), _) if (c - 1.0).abs() > f32::EPSILON => c,
        (_, Some(v)) if (v - 1.0).abs() > f32::EPSILON => v,
        (Some(c), _) => c,
        (None, Some(v)) => v,
        (None, None) => 1.0,
    }
}

/// Paints a stock faction flag texture or crisp 2003 W:ET procedural fallback swatch inside `rect`.
fn paint_faction_flag(
    painter: &egui::Painter,
    rect: egui::Rect,
    team: CgTeam,
    tex: Option<(egui::TextureId, egui::Vec2)>,
) {
    if let Some((id, _)) = tex {
        painter.image(
            id,
            rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
    } else {
        let fill = match team {
            CgTeam::Axis => egui_colors::ACCENT_CRIMSON,
            CgTeam::Allies => egui_colors::ACCENT_ALLIES,
            _ => NEUTRAL_PIP_COLOR,
        };
        painter.rect_filled(rect, egui::CornerRadius::ZERO, fill);
        let mark = match team {
            CgTeam::Axis => "X",
            CgTeam::Allies => "★",
            _ => "",
        };
        if !mark.is_empty() {
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                mark,
                egui::FontId::monospace((rect.height() * 0.65).clamp(7.0, 11.0)),
                egui_colors::TEXT_PARCHMENT,
            );
        }
    }
    painter.rect_stroke(
        rect,
        egui::CornerRadius::ZERO,
        egui::Stroke::new(1.0, egui_colors::ET_BUTTON_BORDER),
        egui::StrokeKind::Inside,
    );
}

/// Paints the W:ET-style top-of-HUD territory status strip and optional dominance hold bar.
#[allow(clippy::too_many_arguments)]
pub fn paint_territory_status_strip(
    painter: &egui::Painter,
    strip_rect: egui::Rect,
    counts: TerritoryStatusCounts,
    pips: &[SectorPipView],
    axis_flag: Option<(egui::TextureId, egui::Vec2)>,
    allies_flag: Option<(egui::TextureId, egui::Vec2)>,
    now_secs: f64,
    vs: &VirtualScreen,
) {
    // 1. Main recessed military-field HUD housing (zero rounded corners, 1px hairline border).
    painter.rect_filled(
        strip_rect,
        egui::CornerRadius::ZERO,
        egui::Color32::from_rgba_unmultiplied(28, 35, 30, 198),
    );
    painter.rect_stroke(
        strip_rect,
        egui::CornerRadius::ZERO,
        egui::Stroke::new(1.0, egui_colors::ET_BORDER),
        egui::StrokeKind::Inside,
    );

    // Subtle olive top header strip inside the frame for the mode tag.
    let pad_x = vs.px(3.5).max(4.0);
    let pad_y = vs.px(2.5).max(3.0);
    let inner = strip_rect.shrink2(egui::vec2(pad_x, pad_y));
    let flag_h = (inner.height() * 0.78).clamp(10.0, 18.0);
    let flag_w = (flag_h * 1.45).clamp(14.0, 26.0);
    let counter_w = if counts.mode == TerritoryPreset::Conquest {
        vs.px(32.0).max(36.0)
    } else {
        vs.px(18.0).max(20.0)
    };
    let counter_h = (inner.height() * 0.88).clamp(13.0, 20.0);
    let gap = vs.px(3.0).max(3.0);

    // Left faction: Axis flag + recessed mechanical numeric tile.
    let axis_flag_rect = egui::Rect::from_min_size(
        egui::pos2(inner.left(), inner.center().y - flag_h * 0.5),
        egui::vec2(flag_w, flag_h),
    );
    paint_faction_flag(painter, axis_flag_rect, CgTeam::Axis, axis_flag);

    let axis_tile = egui::Rect::from_min_size(
        egui::pos2(
            axis_flag_rect.right() + gap,
            inner.center().y - counter_h * 0.5,
        ),
        egui::vec2(counter_w, counter_h),
    );
    paint_counter_tile(
        painter,
        axis_tile,
        &format_side_counter(counts, CgTeam::Axis),
        egui_colors::ACCENT_CRIMSON,
        counts.axis_bleeding,
        now_secs,
    );

    // Right faction: mirrored Allies recessed numeric tile + flag.
    let allies_flag_rect = egui::Rect::from_min_size(
        egui::pos2(inner.right() - flag_w, inner.center().y - flag_h * 0.5),
        egui::vec2(flag_w, flag_h),
    );
    paint_faction_flag(painter, allies_flag_rect, CgTeam::Allies, allies_flag);

    let allies_tile = egui::Rect::from_min_size(
        egui::pos2(
            allies_flag_rect.left() - gap - counter_w,
            inner.center().y - counter_h * 0.5,
        ),
        egui::vec2(counter_w, counter_h),
    );
    paint_counter_tile(
        painter,
        allies_tile,
        &format_side_counter(counts, CgTeam::Allies),
        egui_colors::ACCENT_ALLIES,
        counts.allies_bleeding,
        now_secs,
    );

    // Center block: compact mode label on top + row of sector pips beneath.
    let center_left = axis_tile.right() + gap * 1.5;
    let center_right = allies_tile.left() - gap * 1.5;
    if center_right > center_left + 8.0 {
        let center_w = center_right - center_left;
        let label_font = egui::FontId::monospace(vs.px(4.5).clamp(7.5, 10.5));
        let label_y = inner.top() + (inner.height() * 0.22).max(4.0);
        painter.text(
            egui::pos2((center_left + center_right) * 0.5, label_y),
            egui::Align2::CENTER_CENTER,
            mode_header_label(counts.mode),
            label_font,
            egui_colors::ET_TEXT_HEADER,
        );

        let pip_count = pips.len();
        if pip_count > 0 {
            let pip_gap = vs.px(2.5).clamp(2.0, 5.0);
            let max_pip_w = ((center_w - pip_gap * (pip_count.saturating_sub(1) as f32))
                / pip_count as f32)
                .clamp(5.0, vs.px(11.0).max(11.0));
            let pip_h = (inner.height() * 0.38).clamp(6.0, 10.0);
            let total_w =
                max_pip_w * pip_count as f32 + pip_gap * (pip_count.saturating_sub(1) as f32);
            let start_x = (center_left + center_right - total_w) * 0.5;
            let pip_top = inner.bottom() - pip_h - 0.5;

            for (idx, pip) in pips.iter().enumerate() {
                let x = start_x + idx as f32 * (max_pip_w + pip_gap);
                let origin = egui::pos2(x, pip_top);
                let size = egui::vec2(max_pip_w, pip_h);
                let rect = egui::Rect::from_min_size(origin, size);
                paint_sector_pip(painter, rect, *pip, now_secs);
            }
        }
    }

    // 2. Restrained Dominance Hold countdown strip directly underneath when active.
    if counts.shows_dominance_bar()
        && let Some(hold_team) = counts.hold_team
    {
        let bar_rect = dominance_hold_bar_rect(strip_rect, vs);
        paint_dominance_hold_bar(
            painter,
            bar_rect,
            hold_team,
            counts.hold_progress_pct,
            counts.hold_remaining_ms,
            now_secs,
        );
    }
}

fn paint_counter_tile(
    painter: &egui::Painter,
    rect: egui::Rect,
    text: &str,
    team_accent: egui::Color32,
    bleeding: bool,
    now_secs: f64,
) {
    painter.rect_filled(rect, egui::CornerRadius::ZERO, egui_colors::ET_FLAP_BG);
    let border_color = if bleeding {
        let a = (0.55 + 0.45 * objective_breathe_alpha(now_secs, true)).clamp(0.0, 1.0);
        egui::Color32::from_rgba_unmultiplied(
            CUT_OFF_COLOR.r(),
            CUT_OFF_COLOR.g(),
            CUT_OFF_COLOR.b(),
            (a * 255.0).round() as u8,
        )
    } else {
        egui_colors::ET_BORDER
    };
    painter.rect_stroke(
        rect,
        egui::CornerRadius::ZERO,
        egui::Stroke::new(1.0, border_color),
        egui::StrokeKind::Inside,
    );
    // Crisp 2px faction accent bar on the bottom edge of the recessed tile.
    let accent_strip = egui::Rect::from_min_max(
        egui::pos2(rect.left() + 1.0, rect.bottom() - 2.0),
        egui::pos2(rect.right() - 1.0, rect.bottom() - 1.0),
    );
    painter.rect_filled(accent_strip, egui::CornerRadius::ZERO, team_accent);

    let text_color = if bleeding {
        CUT_OFF_COLOR
    } else {
        egui_colors::TEXT_PARCHMENT
    };
    painter.text(
        rect.center() - egui::vec2(0.0, 0.5),
        egui::Align2::CENTER_CENTER,
        text,
        egui::FontId::monospace((rect.height() * 0.62).clamp(8.5, 13.0)),
        text_color,
    );
}

fn paint_sector_pip(painter: &egui::Painter, rect: egui::Rect, pip: SectorPipView, now_secs: f64) {
    let fill = match pip.owner {
        CgTeam::Axis => egui_colors::ACCENT_CRIMSON,
        CgTeam::Allies => egui_colors::ACCENT_ALLIES,
        CgTeam::Free | CgTeam::Spectator => NEUTRAL_PIP_COLOR,
    };
    painter.rect_filled(rect, egui::CornerRadius::ZERO, fill);

    let border = if pip.cut_off {
        egui::Stroke::new(1.4, CUT_OFF_COLOR)
    } else if pip.contested {
        let a = (0.55 + 0.45 * objective_breathe_alpha(now_secs, true)).clamp(0.0, 1.0);
        egui::Stroke::new(
            1.4,
            egui::Color32::from_rgba_unmultiplied(
                egui_colors::ACCENT_GOLD.r(),
                egui_colors::ACCENT_GOLD.g(),
                egui_colors::ACCENT_GOLD.b(),
                (a * 255.0).round() as u8,
            ),
        )
    } else {
        egui::Stroke::new(1.0, egui_colors::ET_BUTTON_BORDER)
    };
    painter.rect_stroke(
        rect,
        egui::CornerRadius::ZERO,
        border,
        egui::StrokeKind::Inside,
    );

    if pip.cut_off {
        // Diagonal cut-off tick across the pip in `#e85c3f`.
        painter.line_segment(
            [
                egui::pos2(rect.left() + 1.5, rect.bottom() - 1.5),
                egui::pos2(rect.right() - 1.5, rect.top() + 1.5),
            ],
            egui::Stroke::new(1.1, CUT_OFF_COLOR),
        );
    }

    if pip.is_active_front {
        // Active Frontline sector: crisp gold outer frame + top/bottom front-line pips.
        let frame = rect.expand(1.5);
        painter.rect_stroke(
            frame,
            egui::CornerRadius::ZERO,
            egui::Stroke::new(1.3, egui_colors::ACCENT_GOLD),
            egui::StrokeKind::Outside,
        );
    }
}

fn paint_dominance_hold_bar(
    painter: &egui::Painter,
    rect: egui::Rect,
    hold_team: CgTeam,
    progress_pct: u8,
    remaining_ms: Option<i32>,
    now_secs: f64,
) {
    // Last 30 s before a dominance victory: pulse the frame in the holder's colour.
    let urgent = remaining_ms.is_some_and(|ms| ms <= DOMINANCE_FINAL_WARNING_MS);
    painter.rect_filled(
        rect,
        egui::CornerRadius::ZERO,
        egui_colors::ET_WINDOW_INGAME_BG,
    );
    let team_tint = territory_owner_color(hold_team);
    let frac = (f32::from(progress_pct.min(100)) / 100.0).clamp(0.0, 1.0);
    if frac > 0.0 {
        let inner = rect.shrink(1.0);
        let fill_rect = egui::Rect::from_min_size(
            inner.min,
            egui::vec2((inner.width() * frac).max(1.0), inner.height()),
        );
        let bar_color =
            egui::Color32::from_rgba_unmultiplied(team_tint.r(), team_tint.g(), team_tint.b(), 165);
        painter.rect_filled(fill_rect, egui::CornerRadius::ZERO, bar_color);
    }
    painter.rect_stroke(
        rect,
        egui::CornerRadius::ZERO,
        egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD),
        egui::StrokeKind::Inside,
    );
    if urgent {
        let alpha = objective_breathe_alpha(now_secs, true);
        let pulse = egui::Color32::from_rgba_unmultiplied(
            team_tint.r(),
            team_tint.g(),
            team_tint.b(),
            (alpha * 255.0).round() as u8,
        );
        painter.rect_stroke(
            rect,
            egui::CornerRadius::ZERO,
            egui::Stroke::new(2.0, pulse),
            egui::StrokeKind::Outside,
        );
    }
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        format_dominance_hold_label(hold_team, progress_pct, remaining_ms),
        egui::FontId::monospace((rect.height() * 0.72).clamp(9.0, 12.0)),
        egui_colors::TEXT_PARCHMENT,
    );
}

/// Renders the persistent top-of-HUD territory status strip when a Territory / Frontline /
/// Conquest match is active.
#[allow(clippy::too_many_arguments)]
pub fn render_territory_status_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    overlays: Res<UiOverlays>,
    frame: Res<LiveFrame>,
    session: Res<ClientGameSession>,
    cvars: Res<CvarStore>,
    hud: Option<Res<HudViewModel>>,
    ui_images: Option<Res<UiVfsImages>>,
    layout: Res<HudLayout>,
    time: Option<Res<Time<Real>>>,
    mut cache: Local<TerritoryHudCache>,
) {
    if ui_images.as_ref().is_some_and(|u| u.is_changed()) {
        cache.flags_synced = false;
    }
    let state = &session.cgame.state;
    cache.refresh_cvars(&cvars.0);
    let placement = layout.place(TERRITORY_STATUS_COMPONENT, TERRITORY_STATUS_RECT);
    if !should_draw_territory_status(
        *screen.get() == UiScreen::InGame,
        frame.active,
        overlays.show_limbo,
        state.match_info.game_state == GameStateKind::Intermission,
        state.territory.is_active(),
        cache.draw_2d,
        placement.is_some(),
    ) {
        return;
    }
    if !cache.flags_synced {
        cache.sync_flags(&mut contexts, ui_images.as_deref());
    }
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let content = ctx.content_rect();
    let hud_scale = effective_hud_scale(cache.hud_scale, hud.as_deref());
    let vs = VirtualScreen::new(content.width(), content.height(), hud_scale);
    let Some(strip_rect) = territory_status_strip_rect(content, &vs, &layout) else {
        return;
    };
    let mut counts =
        build_territory_status_into(state.territory.map_overlay_ref(), &mut cache.pips);
    counts.hold_remaining_ms = state.territory.dominance_hold_remaining_ms();
    let now_secs = time.as_deref().map_or(0.0, Time::elapsed_secs_f64);
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Background,
        egui::Id::new("etgold_territory_status_hud"),
    ));
    paint_territory_status_strip(
        &painter,
        strip_rect,
        counts,
        &cache.pips,
        cache.axis_flag,
        cache.allies_flag,
        now_secs,
        &vs,
    );
}

/// Bevy plugin for the top-of-HUD Territory / Frontline / Conquest status strip.
pub struct TerritoryHudPlugin;

impl Plugin for TerritoryHudPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(EguiPrimaryContextPass, render_territory_status_system);
    }
}

#[cfg(test)]
mod tests {
    use etgold_cgame::{TerritoryLinkView, TerritoryMapOverlay, TerritoryRegionView};
    use glam::Vec3;

    use crate::ui::compass::active_capture_zone_bar_rect_stacked;

    use super::*;

    fn region(
        index: usize,
        name: &str,
        owner: CgTeam,
        hq: Option<CgTeam>,
        contested: bool,
        cut_off: bool,
    ) -> TerritoryRegionView {
        TerritoryRegionView {
            index,
            id: format!("r{index}"),
            name: name.to_owned(),
            owner,
            capturing_team: owner,
            progress_pct: 100,
            is_hq_team: hq,
            cut_off,
            contested,
            has_forward_spawn: false,
            has_rally_point: false,
            attackable_by_axis: owner != CgTeam::Axis,
            attackable_by_allies: owner != CgTeam::Allies,
            center: Vec3::ZERO,
            half_extents_xy: [500.0, 500.0],
            points_axis: u8::from(owner == CgTeam::Axis),
            points_allies: u8::from(owner == CgTeam::Allies),
            points_total: 1,
            inactive: false,
        }
    }

    #[test]
    fn cg_draw2d_zero_suppresses_territory_status_strip() {
        let mut layout = HudLayout::default();
        let content = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1920.0, 1080.0));
        let vs = VirtualScreen::new(1920.0, 1080.0, 1.0);
        assert!(territory_status_strip_rect(content, &vs, &layout).is_some());
        assert!(should_draw_territory_status(
            true, true, false, false, true, true, true
        ));
        assert!(!should_draw_territory_status(
            true, true, false, false, true, false, true
        ));

        layout.draw_2d = false;
        assert!(territory_status_strip_rect(content, &vs, &layout).is_none());
        assert!(territory_status_occupied_rect(content, &vs, &layout, true).is_none());
    }

    #[test]
    fn territory_status_and_capture_zone_bar_never_overlap_across_scales_and_aspects() {
        let layout = HudLayout::default();
        for (w, h) in [
            (640.0, 480.0),
            (1280.0, 720.0),
            (1920.0, 1080.0),
            (3440.0, 1440.0),
            (3840.0, 2160.0),
        ] {
            for scale in [0.75_f32, 1.0, 1.25, 1.5, 2.0] {
                let content = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(w, h));
                let vs = VirtualScreen::new(w, h, scale);
                for has_dom in [false, true] {
                    let occupied = territory_status_occupied_rect(content, &vs, &layout, has_dom)
                        .expect("territory_status registered in stock layout");
                    let cap_bar =
                        active_capture_zone_bar_rect_stacked(content, &vs, Some(occupied));
                    assert!(
                        cap_bar.top() >= occupied.bottom() + 3.5,
                        "overlap at {w}x{h} s={scale} dom={has_dom}: {occupied:?} vs {cap_bar:?}"
                    );
                    assert!(
                        !occupied.intersects(cap_bar),
                        "rects intersect at {w}x{h} scale={scale} dom={has_dom}"
                    );
                }
            }
        }
    }

    #[test]
    fn mode_specific_territory_frontline_and_conquest_formatting() {
        // Territory mode with dominance hold and cut-off / contested flags.
        let ter_overlay = TerritoryMapOverlay {
            mode: TerritoryPreset::Territory,
            regions: vec![
                region(0, "Axis HQ", CgTeam::Axis, Some(CgTeam::Axis), false, false),
                region(1, "Depot", CgTeam::Axis, None, false, false),
                region(2, "Millford", CgTeam::Axis, None, true, false),
                region(3, "Bridge", CgTeam::Allies, None, false, true),
                region(4, "Town", CgTeam::Free, None, false, false),
                region(
                    5,
                    "Allies HQ",
                    CgTeam::Allies,
                    Some(CgTeam::Allies),
                    false,
                    false,
                ),
            ],
            hold_team: Some(CgTeam::Axis),
            hold_progress_pct: 65,
            ..Default::default()
        };
        let mut pips = Vec::new();
        let ter = build_territory_status_into(ter_overlay.as_overlay_ref(), &mut pips);
        assert_eq!(mode_header_label(ter.mode), "TERRITORY");
        assert_eq!(ter.axis_sectors, 2);
        assert_eq!(ter.allies_sectors, 1);
        assert_eq!(ter.neutral_sectors, 1);
        assert_eq!(ter.total_sectors, 4);
        assert_eq!(pips.len(), 4);
        assert!(pips[1].contested);
        assert!(pips[2].cut_off);
        assert!(ter.shows_dominance_bar());
        assert_eq!(format_side_counter(ter, CgTeam::Axis), "2");
        assert_eq!(format_side_counter(ter, CgTeam::Allies), "1");
        assert_eq!(
            format_dominance_hold_label(CgTeam::Axis, 65, None),
            "AXIS DOMINANCE HOLD · 65%"
        );
        assert_eq!(
            format_dominance_hold_label(CgTeam::Allies, 30, Some(41_200)),
            "ALLIES WIN IN 0:42 · DOMINANCE"
        );

        // Frontline mode: pips follow chain order from Axis HQ with active_front highlighted.
        let fl_overlay = TerritoryMapOverlay {
            mode: TerritoryPreset::Frontline,
            regions: vec![
                region(0, "Axis HQ", CgTeam::Axis, Some(CgTeam::Axis), false, false),
                region(1, "Sector C", CgTeam::Allies, None, false, false),
                region(2, "Sector A", CgTeam::Axis, None, false, false),
                region(3, "Sector B", CgTeam::Free, None, true, false),
                region(
                    4,
                    "Allies HQ",
                    CgTeam::Allies,
                    Some(CgTeam::Allies),
                    false,
                    false,
                ),
            ],
            links: vec![
                TerritoryLinkView { from: 0, to: 2 },
                TerritoryLinkView { from: 2, to: 3 },
                TerritoryLinkView { from: 1, to: 3 },
                TerritoryLinkView { from: 1, to: 4 },
            ],
            active_front_index: Some(3),
            ..Default::default()
        };
        let fl = build_territory_status_into(fl_overlay.as_overlay_ref(), &mut pips);
        assert_eq!(mode_header_label(fl.mode), "FRONTLINE");
        let chain_indices: Vec<usize> = pips.iter().map(|p| p.region_index).collect();
        assert_eq!(chain_indices, vec![2, 3, 1]);
        assert!(!pips[0].is_active_front);
        assert!(pips[1].is_active_front);
        assert!(!pips[2].is_active_front);

        // Conquest mode: ticket counters + bleed cue on trailing team.
        let conq_overlay = TerritoryMapOverlay {
            mode: TerritoryPreset::Conquest,
            regions: vec![
                region(0, "Axis HQ", CgTeam::Axis, Some(CgTeam::Axis), false, false),
                region(1, "North", CgTeam::Axis, None, false, false),
                region(2, "Mid", CgTeam::Axis, None, false, false),
                region(3, "South", CgTeam::Allies, None, false, false),
                region(
                    4,
                    "Allies HQ",
                    CgTeam::Allies,
                    Some(CgTeam::Allies),
                    false,
                    false,
                ),
            ],
            axis_tickets: 310,
            allies_tickets: 245,
            ..Default::default()
        };
        let conq = build_territory_status_into(conq_overlay.as_overlay_ref(), &mut pips);
        assert_eq!(mode_header_label(conq.mode), "CONQUEST");
        assert!(!conq.axis_bleeding);
        assert!(conq.allies_bleeding);
        assert_eq!(format_side_counter(conq, CgTeam::Axis), "310");
        assert_eq!(format_side_counter(conq, CgTeam::Allies), "▼ 245");
    }
}
