//! Debriefing reusable egui widgets, icons, titlebar, chat bar, and navigation panel.

use bevy_egui::{EguiContexts, egui};
use etgold_cgame::{CGameState, SK_NUM_SKILLS, Team as CgTeam};

use crate::ui::state::{ChatChannel, ChatSubmitEvent, PlayerClass, Team};
use crate::ui::theme::{
    egui_colors, et_button, et_close_x_button, et_primary_button, et_tab_button,
    label_quake_colored, paint_et_titlebar_bg,
};
use crate::ui::vfs_assets::{
    UiCoreIcons, UiVfsImages, draw_fitted_icon, egui_texture, skill_medal_path, team_win_flag_path,
    team_win_text_path,
};

use super::{
    DebriefPanel, DebriefingState, GT_WOLF_CAMPAIGN, GT_WOLF_LMS, GT_WOLF_MAPVOTE, MapVoteState,
};

/// Compact icon-oriented reopen hint while a closed debriefing can be reopened (#322).
pub(super) fn render_reopen_hint(ctx: &egui::Context) {
    egui::Area::new(egui::Id::new("etgold_debriefing_reopen"))
        .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 48.0))
        .interactable(false)
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(egui::Color32::from_black_alpha(165))
                .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
                .inner_margin(egui::Margin::symmetric(10, 4))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("INTERMISSION")
                                .size(12.0)
                                .strong()
                                .color(egui_colors::ACCENT_GOLD),
                        );
                        ui.separator();
                        crate::ui::input_hints::render_input_hint_row(
                            ui,
                            &[("TAB", "Debriefing"), ("L", "Limbo")],
                            12.0,
                        );
                    });
                });
        });
}

/// Remaining intermission countdown seconds (`CG_Debriefing_ReadyButton_Draw`: 60s window from
/// `CS_INTERMISSION_START_TIME`), or `None` when the server sent no intermission start time.
#[must_use]
pub fn intermission_time_left_secs(state: &CGameState) -> Option<i32> {
    let start = state.objective_cs.intermission_start_time_ms;
    if start <= 0 {
        return None;
    }
    let elapsed = (state.server_time_ms - start).max(0) / 1000;
    Some((60 - elapsed).max(0))
}

/// Popularity fill fraction (`0.0..=1.0`) for candidate map `map_idx` (`CG_MapVoteList_Draw`),
/// using `immaphistory` + `g_minMapAge` when available and falling back to relative `times_played`.
#[must_use]
pub fn map_popularity_fraction(mv: &MapVoteState, map_idx: usize) -> f32 {
    if mv.min_age > 0 && !mv.history.is_empty() {
        let idx = map_idx as i32;
        let count = mv.history.iter().filter(|&&h| h == idx).count() as f32;
        let denom = (mv.history.len() as f32 / mv.min_age as f32).max(1.0);
        return (count / denom).clamp(0.0, 1.0);
    }
    let max_times = mv.maps.iter().map(|m| m.times_played).max().unwrap_or(0);
    if max_times > 0 {
        let times = mv.maps.get(map_idx).map_or(0, |m| m.times_played.max(0));
        (times as f32 / max_times as f32).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Formats an ET:Legacy `immaplist` skill-rating bias (`0.0..=1.0`, Axis win probability) as
/// `Axis XX.X%`, `Allies XX.X%`, or `Balanced (50.0%)`.
#[must_use]
pub fn format_map_bias(bias: f32) -> (String, egui::Color32) {
    let pct = (bias.clamp(0.0, 1.0) * 100.0 * 10.0).round() / 10.0;
    if (pct - 50.0).abs() < 0.05 {
        ("50.0% (Even)".to_owned(), egui_colors::TEXT_PARCHMENT)
    } else if pct > 50.0 {
        (format!("Axis {pct:.1}%"), egui_colors::ACCENT_CRIMSON)
    } else {
        (
            format!("Allies {:.1}%", 100.0 - pct),
            egui_colors::ACCENT_ALLIES,
        )
    }
}

/// Red → yellow → green popularity bar color matching `CG_MapVoteList_Draw`.
pub(super) fn popularity_color(frac: f32) -> egui::Color32 {
    let f = frac.clamp(0.0, 1.0);
    if f <= 0.5 {
        egui::Color32::from_rgb(235, (f * 2.0 * 235.0) as u8, 24)
    } else {
        egui::Color32::from_rgb(((1.0 - (f - 0.5) * 2.0) * 235.0) as u8, 225, 40)
    }
}

/// Paints a crisp vector 5-point star (bundled Noto Sans lacks the `★` glyph).
pub(super) fn paint_star(
    painter: &egui::Painter,
    center: egui::Pos2,
    outer_r: f32,
    color: egui::Color32,
) {
    let inner_r = outer_r * 0.42;
    let mut inner = Vec::with_capacity(5);
    let mut outer = Vec::with_capacity(5);
    for i in 0..5 {
        let a_out = -std::f32::consts::FRAC_PI_2 + i as f32 * std::f32::consts::TAU / 5.0;
        let a_in = a_out + std::f32::consts::PI / 5.0;
        outer.push(center + egui::vec2(a_out.cos() * outer_r, a_out.sin() * outer_r));
        inner.push(center + egui::vec2(a_in.cos() * inner_r, a_in.sin() * inner_r));
    }
    painter.add(egui::Shape::convex_polygon(
        inner.clone(),
        color,
        egui::Stroke::NONE,
    ));
    for i in 0..5 {
        let prev_in = inner[(i + 4) % 5];
        painter.add(egui::Shape::convex_polygon(
            vec![prev_in, outer[i], inner[i]],
            color,
            egui::Stroke::NONE,
        ));
    }
}

/// Paints a crisp vector checkbox with checkmark or multi-vote rank digit (bundled Noto Sans
/// lacks `✓` / `✔` glyphs, matching `CG_MapVoteList_Draw`'s `CHECKBOX_SIZE` box + tick).
pub(super) fn paint_map_vote_checkbox(
    painter: &egui::Painter,
    rect: egui::Rect,
    multi: bool,
    pick_rank: Option<usize>,
) {
    let filled = pick_rank.is_some();
    let fill = if filled {
        egui::Color32::from_rgba_premultiplied(54, 68, 52, 230)
    } else {
        egui_colors::BG_DARK
    };
    let border = if filled {
        egui_colors::ACCENT_GOLD
    } else {
        egui_colors::ET_BORDER
    };
    painter.rect_filled(rect, egui::CornerRadius::ZERO, fill);
    painter.rect_stroke(
        rect,
        egui::CornerRadius::ZERO,
        egui::Stroke::new(1.0, border),
        egui::StrokeKind::Inside,
    );
    match (multi, pick_rank) {
        (true, Some(r)) => {
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                (r + 1).to_string(),
                egui::FontId::monospace(9.5),
                egui_colors::ACCENT_GOLD,
            );
        }
        (false, Some(_)) => {
            let w = rect.width();
            let h = rect.height();
            let p1 = egui::pos2(rect.left() + w * 0.22, rect.top() + h * 0.54);
            let p2 = egui::pos2(rect.left() + w * 0.44, rect.top() + h * 0.76);
            let p3 = egui::pos2(rect.left() + w * 0.80, rect.top() + h * 0.26);
            let stroke = egui::Stroke::new(1.8, egui_colors::ACCENT_COMPATIBLE);
            painter.line_segment([p1, p2], stroke);
            painter.line_segment([p2, p3], stroke);
        }
        (_, None) => {}
    }
}

/// Translucent dark W:ET debriefing window (`CG_PanelButtonsRender_Window`: dark translucent
/// fill, crisp 1px border, sage-olive header strip).
pub(super) fn db_panel_window(
    ui: &mut egui::Ui,
    title: &str,
    size: egui::Vec2,
    add_body: impl FnOnce(&mut egui::Ui, f32),
) {
    ui.allocate_ui_with_layout(size, egui::Layout::top_down(egui::Align::Min), |ui| {
        ui.set_min_size(size);
        ui.set_max_size(size);
        let frame = egui::Frame::new()
            .fill(egui::Color32::from_rgba_premultiplied(8, 10, 9, 206))
            .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
            .corner_radius(egui::CornerRadius::ZERO)
            .inner_margin(egui::Margin::same(4));
        frame.show(ui, |ui| {
            let inner_w = (size.x - 10.0).max(80.0);
            let inner_h = (size.y - 10.0).max(40.0);
            ui.set_min_size(egui::vec2(inner_w, inner_h));
            ui.set_max_size(egui::vec2(inner_w, inner_h));
            let header_h = 18.0;
            let (hdr_rect, _) =
                ui.allocate_exact_size(egui::vec2(inner_w, header_h), egui::Sense::hover());
            paint_et_titlebar_bg(ui.painter(), hdr_rect, 0.72);
            ui.painter().rect_stroke(
                hdr_rect,
                egui::CornerRadius::ZERO,
                egui::Stroke::new(1.0, egui_colors::ET_TITLE_BORDER),
                egui::StrokeKind::Inside,
            );
            ui.painter().text(
                egui::pos2(hdr_rect.left() + 6.0, hdr_rect.center().y),
                egui::Align2::LEFT_CENTER,
                title,
                egui::FontId::proportional(11.0),
                egui_colors::ET_TEXT_HEADER,
            );
            ui.add_space(3.0);
            let body_h = (inner_h - header_h - 3.0).max(20.0);
            let mut clip = ui.clip_rect();
            let top = ui.cursor().top();
            clip.max.y = clip.max.y.min(top + body_h + 1.0);
            ui.set_clip_rect(clip);
            add_body(ui, body_h);
        });
    });
}

/// Intermission `CHAT` panel (`chatPanelWindow`: log + channel toggle + input + `READY` timer).
pub(super) fn chat_panel(
    ui: &mut egui::Ui,
    state: &CGameState,
    db: &mut DebriefingState,
    ready: bool,
    body_h: f32,
    chat_out: &mut Vec<ChatSubmitEvent>,
    sends: &mut Vec<String>,
) {
    let avail_w = ui.available_width().max(260.0);
    ui.set_width(avail_w);
    let log_h = (body_h - 26.0).max(40.0);
    egui::ScrollArea::vertical()
        .id_salt("db_chat")
        .max_height(log_h)
        .min_scrolled_height(log_h)
        .stick_to_bottom(true)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_width((avail_w - 8.0).max(200.0));
            if db.chat.is_empty() {
                ui.label(egui::RichText::new("No messages yet.").color(egui_colors::TEXT_MUTED));
            }
            for (_, line) in &db.chat {
                label_quake_colored(ui, line);
            }
        });
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        // `CG_Debriefing_ChatButton_Draw`: single button cycling Global -> Team -> Fireteam.
        let (chan_label, chan_color) = match db.chat_channel {
            ChatChannel::Global => ("TO GLOBAL", egui_colors::ACCENT_COMPATIBLE),
            ChatChannel::Team => ("TO TEAM", egui::Color32::from_rgb(90, 210, 235)),
            ChatChannel::Fireteam => ("TO FIRETEAM", egui_colors::ACCENT_GOLD),
        };
        let chan_btn = egui::Button::new(
            egui::RichText::new(chan_label)
                .size(10.5)
                .strong()
                .color(chan_color),
        )
        .min_size(egui::vec2(86.0, 20.0));
        if ui.add(chan_btn).clicked() {
            db.chat_channel = match db.chat_channel {
                ChatChannel::Global => ChatChannel::Team,
                ChatChannel::Team => ChatChannel::Fireteam,
                ChatChannel::Fireteam => ChatChannel::Global,
            };
        }

        // `CG_Debriefing_ReadyButton_Draw`: READY (M:SS) or (M:SS) when ready / mapvote.
        let mapvote = state.match_info.gametype == GT_WOLF_MAPVOTE;
        let timer_str =
            intermission_time_left_secs(state).map(|s| format!("({}:{:02})", s / 60, s % 60));
        let ready_w = 98.0;
        let send_w = 54.0;
        let edit_w = (avail_w - 86.0 - send_w - ready_w - 16.0).max(90.0);
        let edit = ui.add(
            egui::TextEdit::singleline(&mut db.chat_draft)
                .char_limit(crate::ui::chat::MAX_CHAT_INPUT_CHARS)
                .desired_width(edit_w)
                .hint_text("Type message..."),
        );
        let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if (et_button(ui, "SEND", egui::vec2(send_w, 20.0)).clicked() || enter)
            && let Some(event) = take_debrief_chat(db)
        {
            chat_out.push(event);
            if enter {
                edit.request_focus();
            }
        }
        let can_ready = !mapvote && !ready;
        let ready_label = match (can_ready, timer_str) {
            (true, Some(t)) => format!("READY {t}"),
            (true, None) => "READY".to_owned(),
            (false, Some(t)) => t,
            (false, None) if mapvote => "MAP VOTE".to_owned(),
            (false, None) => "READY".to_owned(),
        };
        if ui
            .add_enabled_ui(can_ready, |ui| {
                et_primary_button(ui, &ready_label, egui::vec2(ready_w, 20.0))
            })
            .inner
            .clicked()
        {
            db.ready_sent = true;
            sends.push("imready".to_owned());
        }
    });
}

/// The chat event for the debriefing's draft (cleared), if it holds text.
pub(super) fn take_debrief_chat(db: &mut DebriefingState) -> Option<ChatSubmitEvent> {
    let text = std::mem::take(&mut db.chat_draft);
    let text = text.trim();
    (!text.is_empty()).then(|| ChatSubmitEvent {
        channel: db.chat_channel,
        text: text.to_owned(),
    })
}

/// Allocates a fixed-width, horizontally clipped table cell so debriefing tables fill 100% of
/// their parent subwindow without overflowing into neighbouring columns.
pub(super) fn fixed_cell(
    ui: &mut egui::Ui,
    width: f32,
    height: f32,
    add: impl FnOnce(&mut egui::Ui),
) {
    ui.allocate_ui_with_layout(
        egui::vec2(width, height),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            let rect = ui.max_rect();
            ui.set_min_size(egui::vec2(width, height));
            ui.set_max_size(egui::vec2(width, height));
            let mut clip = ui.clip_rect();
            clip.max.x = clip.max.x.min(rect.left() + width);
            ui.set_clip_rect(clip);
            add(ui);
        },
    );
}

pub(super) fn team_label(team: CgTeam) -> (&'static str, egui::Color32) {
    (
        team.display_name(),
        crate::ui::command_map::team_color(team),
    )
}

/// Formats an `impt` play duration in milliseconds (`client->sess.time_played`) as `MM:SS`.
pub(super) fn fmt_time(ms: i32) -> String {
    let secs = ms.max(0) / 1000;
    format!("{}:{:02}", secs / 60, secs % 60)
}

/// Human-readable W:ET gametype label for the debriefing banner (`cg_debriefing.c`).
#[must_use]
pub fn gametype_label(gametype: i32) -> &'static str {
    match gametype {
        2 => "OBJECTIVE",
        3 => "STOPWATCH",
        GT_WOLF_CAMPAIGN => "CAMPAIGN",
        GT_WOLF_LMS => "LAST MAN STANDING",
        GT_WOLF_MAPVOTE => "MAP VOTING",
        _ => "MATCH",
    }
}

/// Local player's personal round outcome badge (`VICTORY` / `DEFEAT`) when playing on Axis/Allies.
#[must_use]
pub fn local_round_outcome(
    winner: Option<CgTeam>,
    local_team: Option<CgTeam>,
) -> Option<(&'static str, egui::Color32)> {
    let winner = winner.filter(|t| matches!(t, CgTeam::Axis | CgTeam::Allies))?;
    let local = local_team.filter(|t| matches!(t, CgTeam::Axis | CgTeam::Allies))?;
    if winner == local {
        Some(("VICTORY", egui_colors::ACCENT_COMPATIBLE))
    } else {
        Some(("DEFEAT", egui_colors::ACCENT_CRIMSON))
    }
}

/// Pre-registered VFS textures for the debriefing panels (win flags, class/rank/medal icons).
#[derive(Debug, Clone, Copy, Default)]
pub struct DebriefIcons {
    core: UiCoreIcons,
    axis_win_flag: Option<(egui::TextureId, egui::Vec2)>,
    allies_win_flag: Option<(egui::TextureId, egui::Vec2)>,
    text_axis: Option<(egui::TextureId, egui::Vec2)>,
    text_allies: Option<(egui::TextureId, egui::Vec2)>,
    text_win: Option<(egui::TextureId, egui::Vec2)>,
    medals: [Option<(egui::TextureId, egui::Vec2)>; SK_NUM_SKILLS],
}

impl DebriefIcons {
    pub(super) fn register(contexts: &mut EguiContexts, ui_images: &UiVfsImages) -> Self {
        let mut out = Self {
            core: UiCoreIcons::register(contexts, ui_images, true),
            ..Self::default()
        };
        if ui_images.is_empty() {
            return out;
        }
        out.axis_win_flag =
            team_win_flag_path(Team::Axis).and_then(|p| egui_texture(contexts, ui_images, p));
        out.allies_win_flag =
            team_win_flag_path(Team::Allies).and_then(|p| egui_texture(contexts, ui_images, p));
        out.text_axis =
            team_win_text_path(Team::Axis).and_then(|p| egui_texture(contexts, ui_images, p));
        out.text_allies =
            team_win_text_path(Team::Allies).and_then(|p| egui_texture(contexts, ui_images, p));
        out.text_win = egui_texture(contexts, ui_images, "ui/assets/portraits/text_win");
        for (idx, slot) in out.medals.iter_mut().enumerate() {
            *slot = skill_medal_path(idx).and_then(|p| egui_texture(contexts, ui_images, p));
        }
        out
    }

    pub(super) fn win_flag(&self, team: CgTeam) -> Option<(egui::TextureId, egui::Vec2)> {
        match team {
            CgTeam::Axis => self.axis_win_flag.or(self.core.axis_flag),
            CgTeam::Allies => self.allies_win_flag.or(self.core.allies_flag),
            _ => None,
        }
    }

    pub(super) fn flag(&self, team: CgTeam) -> Option<(egui::TextureId, egui::Vec2)> {
        match team {
            CgTeam::Axis => self.core.axis_flag,
            CgTeam::Allies => self.core.allies_flag,
            _ => None,
        }
    }

    pub(super) fn win_text(&self, team: CgTeam) -> Option<(egui::TextureId, egui::Vec2)> {
        match team {
            CgTeam::Axis => self.text_axis,
            CgTeam::Allies => self.text_allies,
            _ => None,
        }
    }

    pub(super) fn text_win(&self) -> Option<(egui::TextureId, egui::Vec2)> {
        self.text_win
    }

    pub(super) fn class(&self, class: PlayerClass) -> Option<(egui::TextureId, egui::Vec2)> {
        self.core.class(class)
    }

    pub(super) fn rank(&self, rank: u8) -> Option<(egui::TextureId, egui::Vec2)> {
        self.core.rank(rank)
    }

    pub(super) fn medal(&self, skill: usize) -> Option<(egui::TextureId, egui::Vec2)> {
        self.medals.get(skill).copied().flatten()
    }
}

pub(super) fn draw_icon(
    ui: &mut egui::Ui,
    tex: (egui::TextureId, egui::Vec2),
    max_box: egui::Vec2,
) -> egui::Response {
    draw_fitted_icon(ui, tex, max_box)
}

/// Top mission outcome bar (`debriefTitleWindow`, `CG_Debriefing_MissionTitle_Draw`).
#[allow(clippy::too_many_arguments)]
pub(super) fn render_title_bar(
    ui: &mut egui::Ui,
    state: &CGameState,
    db: &mut DebriefingState,
    width: f32,
    height: f32,
    show_map_vote: bool,
    voted: bool,
    close: &mut bool,
) {
    let winner = state.match_info.winner;
    let accent = winner
        .filter(|t| matches!(t, CgTeam::Axis | CgTeam::Allies))
        .map_or(egui_colors::ACCENT_GOLD, |t| team_label(t).1);
    let local_team = state.local_player().map(|p| p.team);
    let headline = match winner {
        Some(t @ (CgTeam::Axis | CgTeam::Allies)) => {
            format!("{} WIN!", t.display_name().to_ascii_uppercase())
        }
        _ => "IT'S A TIE!".to_owned(),
    };
    let map_upper = state.match_info.map_name.trim().to_ascii_uppercase();
    let meta = if map_upper.is_empty() {
        gametype_label(state.match_info.gametype).to_owned()
    } else {
        format!(
            "{map_upper}  •  {}",
            gametype_label(state.match_info.gametype)
        )
    };

    ui.allocate_ui_with_layout(
        egui::vec2(width, height),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_size(egui::vec2(width, height));
            ui.set_max_size(egui::vec2(width, height));
            egui::Frame::new()
                .fill(egui_colors::ET_HEADER_OLIVE)
                .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
                .corner_radius(egui::CornerRadius::ZERO)
                .inner_margin(egui::Margin::symmetric(8, 3))
                .show(ui, |ui| {
                    ui.set_width((width - 18.0).max(200.0));
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(&headline)
                                .strong()
                                .size(14.0)
                                .color(accent),
                        );
                        if let Some((badge, badge_color)) = local_round_outcome(winner, local_team)
                        {
                            egui::Frame::new()
                                .fill(egui_colors::BG_DARK)
                                .stroke(egui::Stroke::new(1.0, badge_color))
                                .corner_radius(egui::CornerRadius::ZERO)
                                .inner_margin(egui::Margin::symmetric(5, 1))
                                .show(ui, |ui| {
                                    ui.label(
                                        egui::RichText::new(badge)
                                            .strong()
                                            .size(10.0)
                                            .color(badge_color),
                                    );
                                });
                        }
                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new(meta)
                                .size(11.0)
                                .color(egui_colors::TEXT_PARCHMENT),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if et_close_x_button(ui).clicked() {
                                *close = true;
                            }
                            if show_map_vote && !voted && db.active_panel != DebriefPanel::MapVote {
                                ui.add_space(6.0);
                                let btn = egui::Button::new(
                                    egui::RichText::new("VOTE NOW")
                                        .size(10.5)
                                        .strong()
                                        .color(egui::Color32::from_rgb(255, 232, 64)),
                                )
                                .fill(egui::Color32::from_rgba_premultiplied(150, 32, 24, 210))
                                .stroke(egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD))
                                .corner_radius(egui::CornerRadius::ZERO)
                                .min_size(egui::vec2(78.0, 18.0));
                                if ui.add(btn).clicked() {
                                    db.active_panel = DebriefPanel::MapVote;
                                }
                            }
                        });
                    });
                });
        },
    );
}

/// Bottom-right `PANELS` navigation stack (`buttonPanelWindow`: `SCOREBOARD`, `AWARDS`, `STATS`,
/// pulsing `VOTE NOW` / `MAP VOTE`, and `NEXT`).
pub(super) fn render_panels_nav(
    ui: &mut egui::Ui,
    db: &mut DebriefingState,
    show_map_vote: bool,
    voted: bool,
    pulse_secs: f32,
    body_h: f32,
) {
    let btn_w = ui.available_width().max(110.0);
    const GAP: f32 = 3.0;
    let btn_h = ((body_h - GAP * 4.0) / 5.0).clamp(18.0, 23.0);
    ui.spacing_mut().item_spacing.y = GAP;

    if et_tab_button(
        ui,
        "SCOREBOARD",
        db.active_panel == DebriefPanel::Scoreboard,
        egui::vec2(btn_w, btn_h),
    )
    .clicked()
    {
        db.active_panel = DebriefPanel::Scoreboard;
    }
    if et_tab_button(
        ui,
        "AWARDS",
        db.active_panel == DebriefPanel::Awards,
        egui::vec2(btn_w, btn_h),
    )
    .clicked()
    {
        db.active_panel = DebriefPanel::Awards;
    }
    if et_tab_button(
        ui,
        "STATS",
        db.active_panel == DebriefPanel::Stats,
        egui::vec2(btn_w, btn_h),
    )
    .clicked()
    {
        db.active_panel = DebriefPanel::Stats;
    }
    if show_map_vote {
        if !voted && db.active_panel != DebriefPanel::MapVote {
            // `CG_Debriefing_VoteButton_Draw`: flashing red/yellow highlight until voted.
            let pulse = (pulse_secs * 3.5).sin().abs();
            let fill = egui::Color32::from_rgba_unmultiplied(
                (110.0 + 135.0 * pulse) as u8,
                (38.0 + 28.0 * pulse) as u8,
                22,
                215,
            );
            let btn = egui::Button::new(
                egui::RichText::new("VOTE NOW")
                    .size(11.5)
                    .strong()
                    .color(egui::Color32::from_rgb(255, 235, 60)),
            )
            .fill(fill)
            .stroke(egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD))
            .corner_radius(egui::CornerRadius::ZERO)
            .min_size(egui::vec2(btn_w, btn_h));
            if ui.add(btn).clicked() {
                db.active_panel = DebriefPanel::MapVote;
            }
        } else {
            let label = if voted { "MAP VOTE" } else { "VOTE NOW" };
            if et_tab_button(
                ui,
                label,
                db.active_panel == DebriefPanel::MapVote,
                egui::vec2(btn_w, btn_h),
            )
            .clicked()
            {
                db.active_panel = DebriefPanel::MapVote;
            }
        }
    } else {
        ui.allocate_exact_size(egui::vec2(btn_w, btn_h), egui::Sense::hover());
    }
    if et_button(ui, "NEXT", egui::vec2(btn_w, btn_h)).clicked() {
        db.active_panel = db.active_panel.next(show_map_vote);
    }
}
