use std::borrow::Cow;

use bevy::input::mouse::{AccumulatedMouseScroll, MouseScrollUnit};
use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use etgold_cgame::{Team as CgTeam, rank_title};

use super::model::{
    CachedRowsKey, ScoreRow, ScoreboardCache, ScoreboardRating, ScoreboardTerritoryInfo,
    format_kd_ratio, format_scoreboard_banner_territory, format_scoreboard_map_bias,
    format_scoreboard_team_territory, format_skill_rating, kd_ratio_color, rank_short,
    scoreboard_territory_info,
};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::i18n::{tr, tr_fmt, tr_n, tr_noop};
use crate::ui::debriefing::DebriefingState;
use crate::ui::fireteam::FireteamTable;
use crate::ui::limbo::fit_image_size;
use crate::ui::state::{PlayerClass, ScoreboardViewModel, Team, UiOverlays, UiScreen};
use crate::ui::theme::{
    egui_colors, et_subwindow, et_subwindow_frame, label_quake_colored, quake_colored_layout_job,
};
use crate::ui::vfs_assets::{
    UiVfsImages, class_icon_path, egui_texture, rank_icon_path, team_flag_path,
};

/// egui textures (with natural dimensions) for stock VFS art used by the scoreboard.
#[derive(Debug, Clone, Copy, Default)]
pub struct SbIcons {
    axis_flag: Option<(egui::TextureId, egui::Vec2)>,
    allies_flag: Option<(egui::TextureId, egui::Vec2)>,
    classes: [Option<(egui::TextureId, egui::Vec2)>; 5],
    ranks: [Option<(egui::TextureId, egui::Vec2)>; 10],
}

impl SbIcons {
    fn register(contexts: &mut EguiContexts, ui_images: &UiVfsImages) -> Self {
        let mut out = Self::default();
        if ui_images.is_empty() {
            return out;
        }
        out.axis_flag =
            team_flag_path(Team::Axis).and_then(|p| egui_texture(contexts, ui_images, p));
        out.allies_flag =
            team_flag_path(Team::Allies).and_then(|p| egui_texture(contexts, ui_images, p));
        for (slot, class) in out.classes.iter_mut().zip(PlayerClass::ALL) {
            *slot = egui_texture(contexts, ui_images, class_icon_path(class));
        }
        for (idx, slot) in out.ranks.iter_mut().enumerate() {
            let rank = (idx + 1) as u8;
            *slot = rank_icon_path(rank).and_then(|p| egui_texture(contexts, ui_images, &p));
        }
        out
    }

    fn flag(&self, team: Team) -> Option<(egui::TextureId, egui::Vec2)> {
        match team {
            Team::Axis => self.axis_flag,
            Team::Allies => self.allies_flag,
            Team::Spectator => None,
        }
    }

    fn class(&self, class: PlayerClass) -> Option<(egui::TextureId, egui::Vec2)> {
        let idx = match class {
            PlayerClass::Soldier => 0,
            PlayerClass::Medic => 1,
            PlayerClass::Engineer => 2,
            PlayerClass::FieldOps => 3,
            PlayerClass::CovertOps => 4,
        };
        self.classes[idx]
    }

    fn rank(&self, rank: u8) -> Option<(egui::TextureId, egui::Vec2)> {
        (1..=10)
            .contains(&rank)
            .then(|| self.ranks[(rank - 1) as usize])
            .flatten()
    }
}

fn icon(
    ui: &mut egui::Ui,
    tex: (egui::TextureId, egui::Vec2),
    max_box: egui::Vec2,
) -> egui::Response {
    let size = fit_image_size(tex.1, max_box);
    ui.add(egui::Image::new(egui::load::SizedTexture::new(tex.0, size)))
}

/// Height (logical px) of one scoreboard player row.
const SCOREBOARD_ROW_H: f32 = 19.0;
/// Maximum scroll viewport height (logical px) for each team roster column.
const SCOREBOARD_SCROLL_MAX_H: f32 = 320.0;
/// Rows scrolled per discrete mouse-wheel line notch while holding `Tab`.
const SCOREBOARD_WHEEL_ROWS_PER_LINE: f32 = 3.0;
/// Rows scrolled per `PageUp` / `PageDown` press while holding `Tab`.
const SCOREBOARD_PAGE_ROWS: f32 = 14.0;
/// Pixel-scroll multiplier for touchpad / high-resolution scroll events.
const SCOREBOARD_PIXEL_SCROLL_SCALE: f32 = 2.0;

/// Scroll state for the live hold-to-view Tab scoreboard.
///
/// While holding `Tab` (`+scores`), gameplay keeps pointer lock active so the player can keep
/// moving and releasing `Tab` closes the overlay cleanly. Because a locked/hidden cursor cannot
/// hover an individual `egui::ScrollArea`, wheel and `PageUp`/`PageDown` input drives both team
/// columns in lockstep through this offset.
#[derive(Debug, Default)]
pub struct ScoreboardScrollState {
    was_open: bool,
    pub(super) offset_y: f32,
}

impl ScoreboardScrollState {
    pub(super) fn reset(&mut self) {
        self.was_open = false;
        self.offset_y = 0.0;
    }

    pub(super) fn apply_input(
        &mut self,
        scroll: Option<&AccumulatedMouseScroll>,
        keys: Option<&ButtonInput<KeyCode>>,
        max_offset: f32,
    ) -> bool {
        if !self.was_open {
            self.was_open = true;
            self.offset_y = 0.0;
        }
        let max_offset = max_offset.max(0.0);
        let mut delta_y = 0.0_f32;
        if let Some(scroll) = scroll
            && scroll.delta.y.is_finite()
            && scroll.delta.y != 0.0
        {
            delta_y -= match scroll.unit {
                MouseScrollUnit::Line => {
                    scroll.delta.y * SCOREBOARD_ROW_H * SCOREBOARD_WHEEL_ROWS_PER_LINE
                }
                MouseScrollUnit::Pixel => scroll.delta.y * SCOREBOARD_PIXEL_SCROLL_SCALE,
            };
        }
        let mut jumped = false;
        if let Some(keys) = keys {
            if keys.just_pressed(KeyCode::PageDown) {
                delta_y += SCOREBOARD_ROW_H * SCOREBOARD_PAGE_ROWS;
            }
            if keys.just_pressed(KeyCode::PageUp) {
                delta_y -= SCOREBOARD_ROW_H * SCOREBOARD_PAGE_ROWS;
            }
            if keys.just_pressed(KeyCode::Home) {
                self.offset_y = 0.0;
                jumped = true;
            } else if keys.just_pressed(KeyCode::End) {
                self.offset_y = max_offset;
                jumped = true;
            }
        }
        let had_input = jumped || delta_y != 0.0;
        self.offset_y = (self.offset_y + delta_y).clamp(0.0, max_offset);
        had_input
    }
}

/// Renders the match Scoreboard (`Tab`) in `UiScreen::InGame`.
#[allow(clippy::too_many_arguments)]
pub fn render_scoreboard_and_fireteam_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    overlays: Res<UiOverlays>,
    scoreboard: Res<ScoreboardViewModel>,
    ui_images: Res<UiVfsImages>,
    frame: Res<LiveFrame>,
    session: Res<ClientGameSession>,
    fireteams: Res<FireteamTable>,
    debriefing: Res<DebriefingState>,
    mouse_scroll: Option<Res<AccumulatedMouseScroll>>,
    keys: Option<Res<ButtonInput<KeyCode>>>,
    mut icons_cache: Local<Option<SbIcons>>,
    mut sb_cache: Local<ScoreboardCache>,
    mut scroll_state: Local<ScoreboardScrollState>,
    pad: Option<Res<crate::input::PadKeyInput>>,
) {
    // Re-register only when the VFS art changes (checked before the early-out so a remount
    // while the scoreboard is closed is not missed).
    if ui_images.is_changed() {
        *icons_cache = None;
    }
    if scoreboard.is_changed() && sb_cache.rows_key == Some(CachedRowsKey::Offline) {
        sb_cache.rows_key = None;
    }
    if *screen.get() != UiScreen::InGame || !overlays.show_scoreboard || debriefing.intermission {
        scroll_state.reset();
        return;
    }
    let state = &session.cgame.state;
    let cache = &mut *sb_cache;
    if frame.active {
        let fts = fireteams.fireteams(state);
        cache.refresh_live_rows(state, &fts);
        cache.refresh_live_header(state, &debriefing.serverinfo);
        if debriefing.intermission {
            cache.refresh_awards(&debriefing.endgame, state);
        }
    } else {
        cache.refresh_offline_rows(&scoreboard);
    }

    let max_team_rows = cache.axis_indices.len().max(cache.allies_indices.len());
    let max_scroll_offset =
        ((max_team_rows as f32 * SCOREBOARD_ROW_H) - SCOREBOARD_SCROLL_MAX_H).max(0.0);
    let mut had_scroll_input =
        scroll_state.apply_input(mouse_scroll.as_deref(), keys.as_deref(), max_scroll_offset);

    if let Some(pad) = pad {
        use crate::input::PadKey;
        let down = pad.0.just_pressed(PadKey::DpadDown);
        let up = pad.0.just_pressed(PadKey::DpadUp);
        if down != up {
            let page = SCOREBOARD_ROW_H * SCOREBOARD_PAGE_ROWS;
            let delta = if down { page } else { -page };
            scroll_state.offset_y = (scroll_state.offset_y + delta).clamp(0.0, max_scroll_offset);
            had_scroll_input = true;
        }
    }

    let icons = match *icons_cache {
        Some(icons) => icons,
        None => {
            let icons = SbIcons::register(&mut contexts, &ui_images);
            *icons_cache = Some(icons);
            icons
        }
    };

    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let awards: &[(String, String, String)] = if frame.active && debriefing.intermission {
        &cache.awards
    } else {
        &[]
    };
    let territory_info = (frame.active && state.territory.is_active()).then(|| {
        let viewer_team = state.local_player().map_or(CgTeam::Spectator, |p| p.team);
        scoreboard_territory_info(state.territory.map_overlay_ref(), viewer_team)
    });
    let (axis_score, allies_score) = if let Some(ref t) = territory_info {
        (t.axis_score as i32, t.allies_score as i32)
    } else if frame.active {
        (state.team_scores[0], state.team_scores[1])
    } else {
        (scoreboard.axis_score, scoreboard.allies_score)
    };
    let header: (&str, &str) = if frame.active {
        (&cache.header.0, &cache.header.1)
    } else {
        (&scoreboard.campaign_name, &scoreboard.gametype)
    };
    let local_client = frame.active.then_some(state.local_client_num);
    let rating_info = if frame.active && state.skill_rating.is_enabled() {
        Some(ScoreboardRating {
            axis_prob: state.skill_rating.axis_prob,
            allies_prob: state.skill_rating.allies_prob,
            map_prob: (state.skill_rating.enabled > 1 && state.skill_rating.map_prob != 0.0)
                .then_some(state.skill_rating.map_prob),
        })
    } else {
        None
    };
    let dragged_offset = render_scoreboard_window(
        ctx,
        &scoreboard,
        header,
        cache,
        local_client,
        (axis_score, allies_score),
        rating_info,
        territory_info.as_ref(),
        awards,
        &icons,
        scroll_state.offset_y,
    );
    if !had_scroll_input && let Some(next_y) = dragged_offset {
        scroll_state.offset_y = next_y.clamp(0.0, max_scroll_offset);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_scoreboard_window(
    ctx: &egui::Context,
    sb: &ScoreboardViewModel,
    (campaign, gametype): (&str, &str),
    cache: &ScoreboardCache,
    local_client: Option<i32>,
    scores: (i32, i32),
    rating_info: Option<ScoreboardRating>,
    territory_info: Option<&ScoreboardTerritoryInfo>,
    awards: &[(String, String, String)],
    icons: &SbIcons,
    scroll_offset_y: f32,
) -> Option<f32> {
    let mut dragged_offset: Option<f32> = None;
    let viewport = ctx.content_rect().size();
    let win_w = (viewport.x - 32.0).clamp(560.0, 1140.0);
    let win_h = (viewport.y - 64.0).clamp(340.0, 560.0);
    let map_upper = sb.map_name.trim().to_ascii_uppercase();

    // Translucent classic W:ET / ET:Legacy scoreboard overlay (`15_tab_scoreboard.png`).
    let sb_frame = egui::Frame::new()
        .fill(egui::Color32::from_rgba_premultiplied(0, 0, 0, 76))
        .stroke(egui::Stroke::NONE)
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::same(6));

    egui::Window::new(tr("SCOREBOARD"))
        .id(egui::Id::new("etgold_scoreboard"))
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .title_bar(false)
        .frame(sb_frame)
        .default_size([win_w, win_h])
        .max_size([win_w, win_h])
        .show(ctx, |ui| {
            // Top translucent olive banner (`#39423b` with 1px neutral border).
            egui::Frame::new()
                .fill(egui_colors::ET_SCOREBOARD_BANNER)
                .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
                .corner_radius(egui::CornerRadius::ZERO)
                .inner_margin(egui::Margin::symmetric(8, 5))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let left_meta = if !gametype.trim().is_empty() {
                            gametype.trim().to_ascii_uppercase()
                        } else {
                            tr("SCOREBOARD")
                        };
                        ui.label(
                            egui::RichText::new(left_meta)
                                .size(13.0)
                                .strong()
                                .color(egui_colors::ET_TEXT_HOVER),
                        );
                        if !campaign.trim().is_empty() {
                            ui.label(
                                egui::RichText::new(format!("  •  {}", campaign.trim()))
                                    .monospace()
                                    .size(11.0)
                                    .color(egui_colors::ET_TEXT_BUTTON),
                            );
                        }
                        if let Some(t) = territory_info {
                            ui.label(
                                egui::RichText::new(format!(
                                    "  •  {}",
                                    format_scoreboard_banner_territory(t)
                                ))
                                .monospace()
                                .size(11.0)
                                .color(egui_colors::TEXT_PARCHMENT),
                            );
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if !map_upper.is_empty() {
                                ui.label(
                                    egui::RichText::new(tr_fmt("MAP: %s", &[&map_upper]))
                                        .size(13.0)
                                        .strong()
                                        .color(egui_colors::ET_TEXT_HOVER),
                                );
                            }
                        });
                    });
                    let cut_off = territory_info.and_then(|t| t.cut_off_note.as_deref());
                    if !sb.server_name.trim().is_empty() || cut_off.is_some() {
                        ui.add_space(2.0);
                        ui.horizontal(|ui| {
                            if !sb.server_name.trim().is_empty() {
                                ui.label(quake_colored_layout_job(
                                    sb.server_name.trim(),
                                    egui::FontId::monospace(11.0),
                                    egui_colors::ET_TEXT_BUTTON,
                                ));
                            }
                            if let Some(note) = cut_off {
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            egui::RichText::new(note)
                                                .monospace()
                                                .size(10.5)
                                                .color(egui_colors::ACCENT_URGENT),
                                        );
                                    },
                                );
                            }
                        });
                    }
                });
            ui.add_space(6.0);

            ui.columns(2, |cols| {
                for (col, team, name, score, avg_ping, indices, grid) in [
                    (
                        0,
                        CgTeam::Axis,
                        tr_noop("AXIS"),
                        scores.0,
                        cache.axis_avg_ping,
                        cache.axis_indices.as_slice(),
                        "sb_axis_grid",
                    ),
                    (
                        1,
                        CgTeam::Allies,
                        tr_noop("ALLIES"),
                        scores.1,
                        cache.allies_avg_ping,
                        cache.allies_indices.as_slice(),
                        "sb_allies_grid",
                    ),
                ] {
                    let team_name = tr(name);
                    if let Some(next_y) = render_team_column(
                        &mut cols[col],
                        team,
                        &team_name,
                        score,
                        avg_ping,
                        rating_info,
                        territory_info,
                        local_client,
                        &cache.rows,
                        indices,
                        grid,
                        icons,
                        scroll_offset_y,
                    ) {
                        dragged_offset = Some(next_y);
                    }
                }
            });

            if !cache.spectator_indices.is_empty() {
                ui.add_space(6.0);
                et_subwindow(ui, &tr("SPECTATORS"), |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for (idx, &row_idx) in cache.spectator_indices.iter().enumerate() {
                            if idx > 0 {
                                ui.label(egui::RichText::new("•").color(egui_colors::TEXT_MUTED));
                            }
                            label_quake_colored(ui, &cache.rows[row_idx].name);
                        }
                    });
                });
            }

            if !awards.is_empty() {
                ui.add_space(6.0);
                et_subwindow(ui, &tr("END-OF-ROUND COMMENDATIONS"), |ui| {
                    egui::Grid::new("round_awards_grid")
                        .num_columns(3)
                        .spacing([18.0, 4.0])
                        .show(ui, |ui| {
                            for (title, winner, detail) in awards {
                                ui.label(
                                    egui::RichText::new(title)
                                        .monospace()
                                        .strong()
                                        .color(egui_colors::ET_TEXT_HOVER),
                                );
                                label_quake_colored(ui, winner);
                                ui.label(
                                    egui::RichText::new(detail)
                                        .monospace()
                                        .color(egui_colors::TEXT_MUTED),
                                );
                                ui.end_row();
                            }
                        });
                });
            }
        });
    dragged_offset
}

fn paint_scoreboard_cell(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    clip: egui::Rect,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    let mut cell = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    cell.set_clip_rect(rect.intersect(clip));
    add_contents(&mut cell);
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn render_team_column(
    ui: &mut egui::Ui,
    team: CgTeam,
    name: &str,
    score: i32,
    avg_ping: i32,
    rating_info: Option<ScoreboardRating>,
    territory_info: Option<&ScoreboardTerritoryInfo>,
    local_client: Option<i32>,
    all_rows: &[ScoreRow],
    row_indices: &[usize],
    grid_id: &str,
    icons: &SbIcons,
    scroll_offset_y: f32,
) -> Option<f32> {
    // Muted sage team header strip (`#545b56`) matching `15_tab_scoreboard.png`.
    egui::Frame::new()
        .fill(egui_colors::ET_SCOREBOARD_TEAM_HDR)
        .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::symmetric(6, 4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let ui_team = crate::bridge::viewmodels::ui_team(team);
                if let Some(flag) = icons.flag(ui_team) {
                    let _ = icon(ui, flag, egui::vec2(38.0, 19.0));
                }
                let players_lbl = tr_n("%s PLAYER", "%s PLAYERS", row_indices.len());
                ui.label(
                    egui::RichText::new(format!("{name} [{score}] ({players_lbl})"))
                        .strong()
                        .size(13.5)
                        .color(egui_colors::ET_TEXT_HOVER),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new(tr_fmt("AVG PING: %sms", &[&avg_ping.to_string()]))
                            .monospace()
                            .size(10.5)
                            .color(egui_colors::ET_TEXT_BUTTON),
                    );
                    if let Some(t) = territory_info {
                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new(format_scoreboard_team_territory(t, team))
                                .monospace()
                                .size(10.5)
                                .color(egui_colors::TEXT_PARCHMENT),
                        );
                    }
                    if let Some(sr) = rating_info {
                        if let Some(map_prob) = sr.map_prob {
                            let (bias_text, bias_color) =
                                format_scoreboard_map_bias(map_prob, team);
                            ui.add_space(6.0);
                            ui.label(
                                egui::RichText::new(format!("BIAS: {bias_text}"))
                                    .monospace()
                                    .size(10.5)
                                    .color(bias_color),
                            );
                        }
                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new(format!("WIN: {:.1}%", sr.team_prob(team)))
                                .monospace()
                                .strong()
                                .size(10.5)
                                .color(egui_colors::ACCENT_GOLD),
                        );
                    }
                });
            });
        });

    ui.add_space(2.0);
    let header_label = |ui: &mut egui::Ui, text: &str| {
        ui.label(
            egui::RichText::new(text)
                .monospace()
                .strong()
                .size(11.0)
                .color(egui_colors::ET_TEXT_HOVER),
        );
    };
    let mut dragged_offset: Option<f32> = None;
    et_subwindow_frame().show(ui, |ui| {
        let avail_w = ui.available_width().max(260.0);
        ui.set_width(avail_w);
        // Distribute full container width cleanly across all columns so the flexible PLAYER
        // column expands to fill the team panel.
        let show_rating = rating_info.is_some();
        const COL_SPACING_X: f32 = 5.0;
        const W_FT: f32 = 16.0;
        const W_CLASS: f32 = 20.0;
        const W_RANK: f32 = 20.0;
        const W_XP: f32 = 34.0;
        const W_SR: f32 = 38.0;
        const W_K: f32 = 24.0;
        const W_D: f32 = 24.0;
        const W_KD: f32 = 36.0;
        const W_TIME: f32 = 28.0;
        const W_LIVES: f32 = 22.0;
        const W_PING: f32 = 34.0;
        const W_RDY: f32 = 20.0;
        const FIXED_COLS_W: f32 =
            W_FT + W_CLASS + W_RANK + W_XP + W_K + W_D + W_KD + W_TIME + W_LIVES + W_PING + W_RDY;
        const ROW_H: f32 = SCOREBOARD_ROW_H;
        let fixed_w = FIXED_COLS_W + if show_rating { W_SR } else { 0.0 };
        let num_cols = if show_rating { 13 } else { 12 };
        let player_col_w =
            (avail_w - fixed_w - COL_SPACING_X * (num_cols - 1) as f32 - 8.0).max(76.0);
        let local_row_idx = local_client.filter(|&c| c >= 0).and_then(|c| {
            row_indices
                .iter()
                .position(|&idx| all_rows[idx].client == c)
        });

        // Pinned column header strip above the virtualized scroll viewport.
        let (hdr_rect, _) =
            ui.allocate_exact_size(egui::vec2(avail_w, ROW_H), egui::Sense::hover());
        ui.painter()
            .rect_filled(hdr_rect, egui::CornerRadius::ZERO, egui_colors::ET_ROW_DARK);
        let hdr_clip = ui.clip_rect();
        let mut hx = hdr_rect.left() + 4.0;
        let mut draw_hdr = |title: &str, width: f32| {
            let rect = egui::Rect::from_min_max(
                egui::pos2(hx, hdr_rect.top()),
                egui::pos2(hx + width, hdr_rect.bottom()),
            );
            paint_scoreboard_cell(ui, rect, hdr_clip, |ui| header_label(ui, title));
            hx += width + COL_SPACING_X;
        };
        draw_hdr("FT", W_FT);
        draw_hdr(&tr("Name"), player_col_w);
        draw_hdr("C", W_CLASS);
        draw_hdr("R", W_RANK);
        draw_hdr("XP", W_XP);
        if show_rating {
            draw_hdr("SR", W_SR);
        }
        draw_hdr("K", W_K);
        draw_hdr("D", W_D);
        draw_hdr("K/D", W_KD);
        draw_hdr(&tr("Time"), W_TIME);
        draw_hdr(&tr("Liv"), W_LIVES);
        draw_hdr(&tr("Ping"), W_PING);
        draw_hdr(&tr("Rdy"), W_RDY);

        let col_max_offset =
            ((row_indices.len() as f32 * ROW_H) - SCOREBOARD_SCROLL_MAX_H).max(0.0);
        let col_offset = scroll_offset_y.clamp(0.0, col_max_offset);
        let bar_visibility = if col_max_offset > 0.0 {
            egui::scroll_area::ScrollBarVisibility::AlwaysVisible
        } else {
            egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded
        };

        let scroll_out = egui::ScrollArea::vertical()
            .id_salt(grid_id)
            .max_height(SCOREBOARD_SCROLL_MAX_H)
            .auto_shrink([false, true])
            .scroll_bar_visibility(bar_visibility)
            .vertical_scroll_offset(col_offset)
            .show_rows(ui, ROW_H, row_indices.len(), |ui, row_range| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let scroll_clip = ui.clip_rect();
                for row_idx in row_range {
                    let r = &all_rows[row_indices[row_idx]];
                    let (row_rect, _) =
                        ui.allocate_exact_size(egui::vec2(avail_w, ROW_H), egui::Sense::hover());
                    let bg = if local_row_idx == Some(row_idx) {
                        egui_colors::ET_SCOREBOARD_SELF_ROW
                    } else if row_idx % 2 == 1 {
                        egui_colors::ET_ROW_ALT
                    } else {
                        egui_colors::ET_ROW_DARK
                    };
                    ui.painter()
                        .rect_filled(row_rect, egui::CornerRadius::ZERO, bg);

                    let mut x = row_rect.left() + 4.0;
                    let cell_rect = |left: f32, width: f32| {
                        egui::Rect::from_min_max(
                            egui::pos2(left, row_rect.top()),
                            egui::pos2(left + width, row_rect.bottom()),
                        )
                    };

                    // FT
                    if let Some(ft) = r.fireteam {
                        let mut buf = [0u8; 4];
                        let s = ft.encode_utf8(&mut buf);
                        paint_scoreboard_cell(ui, cell_rect(x, W_FT), scroll_clip, |ui| {
                            ui.label(
                                egui::RichText::new(s)
                                    .monospace()
                                    .color(egui_colors::ET_TEXT_HOVER),
                            );
                        });
                    }
                    x += W_FT + COL_SPACING_X;

                    // Name
                    let name: Cow<'_, str> = if r.dead {
                        Cow::Owned(format!("^9{}", etgold_cvar::strip_colors(&r.name)))
                    } else {
                        Cow::Borrowed(&r.name)
                    };
                    paint_scoreboard_cell(ui, cell_rect(x, player_col_w), scroll_clip, |ui| {
                        ui.label(quake_colored_layout_job(
                            &name,
                            egui::FontId::monospace(12.0),
                            egui_colors::ET_TEXT_HOVER,
                        ));
                    });
                    x += player_col_w + COL_SPACING_X;

                    // Class
                    paint_scoreboard_cell(ui, cell_rect(x, W_CLASS), scroll_clip, |ui| {
                        if let Some(tex) = icons.class(r.class) {
                            let _ = icon(ui, tex, egui::vec2(16.0, 16.0));
                        } else {
                            ui.label(
                                egui::RichText::new(r.class.short_code())
                                    .monospace()
                                    .color(egui_colors::ET_TEXT_BUTTON),
                            );
                        }
                    });
                    x += W_CLASS + COL_SPACING_X;

                    // Rank
                    paint_scoreboard_cell(ui, cell_rect(x, W_RANK), scroll_clip, |ui| {
                        if let Some(tex) = icons.rank(r.rank) {
                            icon(ui, tex, egui::vec2(16.0, 16.0))
                                .on_hover_text(rank_title(r.team, r.rank));
                        } else {
                            ui.label(
                                egui::RichText::new(rank_short(r.team, r.rank))
                                    .monospace()
                                    .size(11.0),
                            );
                        }
                    });
                    x += W_RANK + COL_SPACING_X;

                    // XP
                    paint_scoreboard_cell(ui, cell_rect(x, W_XP), scroll_clip, |ui| {
                        ui.label(egui::RichText::new(r.xp.to_string()).monospace());
                    });
                    x += W_XP + COL_SPACING_X;

                    // SR (optional)
                    if show_rating {
                        paint_scoreboard_cell(ui, cell_rect(x, W_SR), scroll_clip, |ui| {
                            ui.label(
                                egui::RichText::new(format_skill_rating(r.rating))
                                    .monospace()
                                    .color(egui_colors::ET_TEXT_HOVER),
                            );
                        });
                        x += W_SR + COL_SPACING_X;
                    }

                    // Kills
                    paint_scoreboard_cell(ui, cell_rect(x, W_K), scroll_clip, |ui| {
                        ui.label(egui::RichText::new(r.kills.to_string()).monospace());
                    });
                    x += W_K + COL_SPACING_X;

                    // Deaths
                    paint_scoreboard_cell(ui, cell_rect(x, W_D), scroll_clip, |ui| {
                        ui.label(egui::RichText::new(r.deaths.to_string()).monospace());
                    });
                    x += W_D + COL_SPACING_X;

                    // K/D ratio
                    paint_scoreboard_cell(ui, cell_rect(x, W_KD), scroll_clip, |ui| {
                        ui.label(
                            egui::RichText::new(format_kd_ratio(r.kills, r.deaths))
                                .monospace()
                                .color(kd_ratio_color(r.kills, r.deaths)),
                        );
                    });
                    x += W_KD + COL_SPACING_X;

                    // Time
                    paint_scoreboard_cell(ui, cell_rect(x, W_TIME), scroll_clip, |ui| {
                        ui.label(egui::RichText::new(r.time_min.to_string()).monospace());
                    });
                    x += W_TIME + COL_SPACING_X;

                    // Lives
                    paint_scoreboard_cell(ui, cell_rect(x, W_LIVES), scroll_clip, |ui| {
                        ui.label(
                            egui::RichText::new(
                                r.lives.map_or_else(|| "-".to_owned(), |l| l.to_string()),
                            )
                            .monospace(),
                        );
                    });
                    x += W_LIVES + COL_SPACING_X;

                    // Ping
                    let ping_color = if r.ping_ms <= 0 {
                        egui_colors::TEXT_MUTED
                    } else if r.ping_ms < 60 {
                        egui_colors::ACCENT_COMPATIBLE
                    } else if r.ping_ms < 130 {
                        egui_colors::ACCENT_GOLD
                    } else {
                        egui_colors::ACCENT_CRIMSON
                    };
                    paint_scoreboard_cell(ui, cell_rect(x, W_PING), scroll_clip, |ui| {
                        ui.label(egui::RichText::new(&r.ping).monospace().color(ping_color));
                    });
                    x += W_PING + COL_SPACING_X;

                    // Ready
                    paint_scoreboard_cell(ui, cell_rect(x, W_RDY), scroll_clip, |ui| {
                        ui.label(egui::RichText::new(if r.ready { "✔" } else { "·" }).color(
                            if r.ready {
                                egui_colors::ACCENT_COMPATIBLE
                            } else {
                                egui_colors::TEXT_MUTED
                            },
                        ));
                    });
                }
            });
        if col_max_offset > 0.0 && (scroll_out.state.offset.y - col_offset).abs() > 0.5 {
            dragged_offset = Some(scroll_out.state.offset.y);
        }
    });
    dragged_offset
}
