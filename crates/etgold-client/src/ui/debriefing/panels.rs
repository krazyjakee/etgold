//! Debriefing Scoreboard, Awards, Mission, Campaign, and Player Stats panels.

use bevy_egui::egui;
use etgold_cgame::{CGameState, SK_NUM_SKILLS, SkillLevelTable, Team as CgTeam, rank_title};

use crate::bridge::viewmodels::ui_class;
use crate::ui::scoreboard::rank_short;
use crate::ui::stats::{SKILL_NAMES, WEAPON_STATS_INFO};
use crate::ui::theme::{egui_colors, et_progress_bar, label_quake_colored};

use super::parsers::{
    campaign_map_rows, parse_endgame_awards, select_awards, skill_xp_bar, team_skill_xp, win_string,
};
use super::widgets::{
    DebriefIcons, db_panel_window, draw_icon, fixed_cell, fmt_time, gametype_label, paint_star,
    team_label,
};
use super::{DebriefPanel, DebriefingState, GT_WOLF_LMS, SKILL_SHORT};

/// icons (`gfx/limbo/medals00..06`), level stars (levels the server's `CS_UPGRADERANGE` disables
/// are dimmed red), XP progress bars, and, for the local player, the levels gained this map.
fn skills_panel(ui: &mut egui::Ui, state: &CGameState, db: &DebriefingState, icons: &DebriefIcons) {
    let avail_w = ui.available_width().max(180.0);
    ui.set_width(avail_w);
    let Some(p) = state.players.get(&db.selected_client) else {
        return;
    };
    let promoted = (p.client_num == state.local_client_num)
        .then_some(db.map_start_skills)
        .flatten();
    let points = db.skill_points.get(&p.client_num);
    let compact = avail_w < 310.0;
    const COL_SPACING_X: f32 = 4.0;
    const MEDAL_W: f32 = 16.0;
    let name_w = if compact { 24.0 } else { 88.0 };
    const STARS_W: f32 = 46.0;
    let lvl_w = if compact { 32.0 } else { 52.0 };
    let bar_w =
        (avail_w - (MEDAL_W + name_w + STARS_W + lvl_w) - COL_SPACING_X * 4.0 - 4.0).max(48.0);
    egui::Grid::new("db_skills_grid")
        .num_columns(5)
        .min_col_width(14.0)
        .spacing([COL_SPACING_X, 2.0])
        .show(ui, |ui| {
            for (i, name) in SKILL_NAMES.iter().enumerate() {
                let level = p.skill_levels.get(i).copied().unwrap_or(0);
                fixed_cell(ui, MEDAL_W, 15.0, |ui| {
                    if let Some(medal) = icons.medal(i) {
                        let _ = draw_icon(ui, medal, egui::vec2(15.0, 15.0));
                    } else {
                        ui.label(
                            egui::RichText::new(SKILL_SHORT[i])
                                .size(9.5)
                                .monospace()
                                .color(egui_colors::ACCENT_GOLD),
                        );
                    }
                });
                fixed_cell(ui, name_w, 15.0, |ui| {
                    let text = if compact { SKILL_SHORT[i] } else { *name };
                    ui.label(
                        egui::RichText::new(text)
                            .size(10.5)
                            .color(egui_colors::TEXT_PARCHMENT),
                    );
                });
                fixed_cell(ui, STARS_W, 15.0, |ui| {
                    ui.spacing_mut().item_spacing.x = 1.0;
                    for star in 1..=4u8 {
                        let disabled = state
                            .skill_levels
                            .as_ref()
                            .is_some_and(|t| t[i][usize::from(star - 1)] < 0);
                        let color = if disabled {
                            egui::Color32::from_rgba_unmultiplied(255, 0, 0, 60)
                        } else if level >= star {
                            egui_colors::ACCENT_GOLD
                        } else {
                            egui_colors::TEXT_MUTED.gamma_multiply(0.4)
                        };
                        let (r, _) =
                            ui.allocate_exact_size(egui::vec2(10.0, 12.0), egui::Sense::hover());
                        paint_star(ui.painter(), r.center(), 4.5, color);
                    }
                });
                skill_xp_cell(ui, i, level, points, state.skill_levels.as_ref(), bar_w);
                let gained = promoted.map_or(0, |start| level.saturating_sub(start[i]));
                fixed_cell(ui, lvl_w, 15.0, |ui| {
                    ui.label(if gained > 0 {
                        egui::RichText::new(format!("+{gained}"))
                            .size(10.0)
                            .strong()
                            .color(egui_colors::ACCENT_GOLD)
                    } else {
                        egui::RichText::new(format!("L{level}"))
                            .size(10.0)
                            .color(egui_colors::TEXT_MUTED)
                    });
                });
                ui.end_row();
            }
        });
}

/// One skill's XP bar (`skillpoints` towards the next level), or a dash before `gstats`.
fn skill_xp_cell(
    ui: &mut egui::Ui,
    skill: usize,
    level: u8,
    points: Option<&[i32; SK_NUM_SKILLS]>,
    table: Option<&SkillLevelTable>,
    bar_w: f32,
) {
    let Some(&xp) = points.and_then(|p| p.get(skill)) else {
        fixed_cell(ui, bar_w, 14.0, |ui| {
            ui.label(
                egui::RichText::new("-")
                    .size(10.5)
                    .color(egui_colors::TEXT_MUTED),
            );
        });
        return;
    };
    let bar = skill_xp_bar(skill, level, xp, table);
    let text = match bar.next {
        Some(next) => format!("{}/{next} XP", bar.xp),
        None => format!("{} XP", bar.xp),
    };
    ui.allocate_ui(egui::vec2(bar_w, 13.0), |ui| {
        et_progress_bar(ui, bar.fraction, 13.0, egui::RichText::new(text).size(10.0));
    });
}

/// `CG_Debriefing_TeamSkillXP_Draw`: per-skill XP of both teams (winner first) with faction
/// flags and the total.
fn team_xp_panel(ui: &mut egui::Ui, state: &CGameState, icons: &DebriefIcons) {
    let avail_w = ui.available_width().max(260.0);
    ui.set_width(avail_w);
    let gametype = state.match_info.gametype;
    let winner = state.match_info.winner;
    let order = if winner == Some(CgTeam::Allies) {
        [CgTeam::Allies, CgTeam::Axis]
    } else {
        [CgTeam::Axis, CgTeam::Allies]
    };
    const COL_SPACING_X: f32 = 4.0;
    const TEAM_W: f32 = 76.0;
    const TOTAL_W: f32 = 44.0;
    let skill_w = ((avail_w - TEAM_W - TOTAL_W - COL_SPACING_X * 8.0 - 4.0) / 7.0).max(24.0);
    egui::Grid::new("db_team_xp_grid")
        .num_columns(9)
        .striped(true)
        .min_col_width(20.0)
        .spacing([COL_SPACING_X, 3.0])
        .show(ui, |ui| {
            fixed_cell(ui, TEAM_W, 14.0, |ui| {
                ui.label(
                    egui::RichText::new("TEAM")
                        .size(10.5)
                        .strong()
                        .color(egui_colors::TEXT_MUTED),
                );
            });
            for h in SKILL_SHORT {
                fixed_cell(ui, skill_w, 14.0, |ui| {
                    ui.label(
                        egui::RichText::new(h)
                            .size(10.5)
                            .strong()
                            .color(egui_colors::TEXT_MUTED),
                    );
                });
            }
            fixed_cell(ui, TOTAL_W, 14.0, |ui| {
                ui.label(
                    egui::RichText::new("TOTAL")
                        .size(10.5)
                        .strong()
                        .color(egui_colors::TEXT_MUTED),
                );
            });
            ui.end_row();
            for team in order {
                let (name, color) = team_label(team);
                let is_winner = winner == Some(team);
                let size = if is_winner { 11.5 } else { 11.0 };
                fixed_cell(ui, TEAM_W, 16.0, |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if let Some(flag) = icons.flag(team) {
                        let _ = draw_icon(ui, flag, egui::vec2(20.0, 11.0));
                    }
                    ui.label(
                        egui::RichText::new(name.to_ascii_uppercase())
                            .size(size)
                            .strong()
                            .color(color),
                    );
                });
                for (col_idx, xp) in team_skill_xp(state, team, gametype).into_iter().enumerate() {
                    let col_w = if col_idx == SK_NUM_SKILLS {
                        TOTAL_W
                    } else {
                        skill_w
                    };
                    fixed_cell(ui, col_w, 16.0, |ui| {
                        let rt = egui::RichText::new(xp.to_string()).monospace().size(size);
                        ui.label(if col_idx == SK_NUM_SKILLS && is_winner {
                            rt.strong().color(egui_colors::ACCENT_GOLD)
                        } else if col_idx == SK_NUM_SKILLS {
                            rt.strong().color(egui_colors::TEXT_PARCHMENT)
                        } else {
                            rt
                        });
                    });
                }
                ui.end_row();
            }
        });
}

/// `CG_Debriefing_Maps_Draw`: the campaign's maps with each played map's faction flag & result.
fn campaign_panel(
    ui: &mut egui::Ui,
    state: &CGameState,
    db: &DebriefingState,
    icons: &DebriefIcons,
) {
    let avail_w = ui.available_width().max(240.0);
    ui.set_width(avail_w);
    let Some(campaign) = &db.campaign else {
        return;
    };
    let (_, current) = db.campaign_progress();
    ui.label(
        egui::RichText::new(campaign.name.to_ascii_uppercase())
            .size(11.5)
            .strong()
            .color(egui_colors::ACCENT_GOLD),
    );
    ui.add_space(2.0);
    const COL_SPACING_X: f32 = 6.0;
    const IDX_W: f32 = 28.0;
    const RES_W: f32 = 104.0;
    let map_w = (avail_w - IDX_W - RES_W - COL_SPACING_X * 2.0 - 4.0).max(80.0);
    egui::Grid::new("db_campaign_grid")
        .num_columns(3)
        .striped(true)
        .min_col_width(24.0)
        .spacing([COL_SPACING_X, 2.0])
        .show(ui, |ui| {
            for (i, (name, result)) in campaign_map_rows(campaign, current, state)
                .into_iter()
                .enumerate()
            {
                let is_current = i32::try_from(i).is_ok_and(|i| i == current);
                let map_winner = state.objective_cs.campaign_map_winner(i);
                let marker = if is_current { ">" } else { " " };
                fixed_cell(ui, IDX_W, 16.0, |ui| {
                    ui.label(
                        egui::RichText::new(format!("{marker} {}", i + 1))
                            .size(11.0)
                            .monospace()
                            .color(if is_current {
                                egui_colors::ACCENT_GOLD
                            } else {
                                egui_colors::TEXT_MUTED
                            }),
                    );
                });
                fixed_cell(ui, map_w, 16.0, |ui| {
                    label_quake_colored(ui, &name);
                });
                fixed_cell(ui, RES_W, 16.0, |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if let Some(winner_team) = map_winner
                        && let Some(flag) = icons.flag(winner_team)
                    {
                        let _ = draw_icon(ui, flag, egui::vec2(20.0, 11.0));
                    }
                    let color = match map_winner {
                        Some(t) => team_label(t).1,
                        None if is_current => egui_colors::ACCENT_GOLD,
                        None => egui_colors::TEXT_MUTED,
                    };
                    ui.label(
                        egui::RichText::new(result.unwrap_or("UPCOMING"))
                            .size(10.5)
                            .strong()
                            .color(color),
                    );
                });
                ui.end_row();
            }
        });
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_scoreboard_panel(
    ui: &mut egui::Ui,
    state: &CGameState,
    db: &mut DebriefingState,
    icons: &DebriefIcons,
    width: f32,
    height: f32,
    sends: &mut Vec<String>,
) {
    let mut axis: Vec<_> = state
        .players
        .values()
        .filter(|p| p.team == CgTeam::Axis)
        .collect();
    let mut allies: Vec<_> = state
        .players
        .values()
        .filter(|p| p.team == CgTeam::Allies)
        .collect();
    let specs: Vec<_> = state
        .players
        .values()
        .filter(|p| matches!(p.team, CgTeam::Spectator | CgTeam::Free))
        .collect();
    let cmp = |a: &&etgold_cgame::PlayerInfo, b: &&etgold_cgame::PlayerInfo| {
        b.score.cmp(&a.score).then(a.client_num.cmp(&b.client_num))
    };
    axis.sort_by(cmp);
    allies.sort_by(cmp);

    let spec_h = if specs.is_empty() { 0.0 } else { 26.0 };
    let teams_h = (height - spec_h - if specs.is_empty() { 0.0 } else { 4.0 }).max(180.0);
    const COL_GAP: f32 = 6.0;
    let half_w = ((width - COL_GAP) * 0.5).floor();
    let right_w = width - COL_GAP - half_w;

    let mut inspected_client: Option<i32> = None;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = COL_GAP;
        for (team, list, col_w, score) in [
            (CgTeam::Axis, &axis, half_w, state.team_scores[0]),
            (CgTeam::Allies, &allies, right_w, state.team_scores[1]),
        ] {
            let (tname, _) = team_label(team);
            let hdr_title = format!(
                "{}  —  {} PLAYER{}  •  SCORE {}",
                tname.to_ascii_uppercase(),
                list.len(),
                if list.len() == 1 { "" } else { "S" },
                score
            );
            db_panel_window(ui, &hdr_title, egui::vec2(col_w, teams_h), |ui, body_h| {
                if let Some(cid) = render_scoreboard_team_table(
                    ui,
                    team,
                    list,
                    state.local_client_num,
                    db,
                    icons,
                    body_h,
                ) {
                    inspected_client = Some(cid);
                }
            });
        }
    });
    if let Some(cid) = inspected_client {
        sends.extend(db.select_client(cid));
        db.active_panel = DebriefPanel::Stats;
    }

    if !specs.is_empty() {
        ui.add_space(4.0);
        egui::Frame::new()
            .fill(egui::Color32::from_rgba_premultiplied(8, 10, 9, 196))
            .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
            .corner_radius(egui::CornerRadius::ZERO)
            .inner_margin(egui::Margin::symmetric(8, 4))
            .show(ui, |ui| {
                ui.set_width((width - 18.0).max(200.0));
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new(format!("SPECTATORS ({}):", specs.len()))
                            .size(10.5)
                            .strong()
                            .color(egui_colors::TEXT_MUTED),
                    );
                    for p in &specs {
                        label_quake_colored(ui, &p.name);
                        ui.add_space(6.0);
                    }
                });
            });
    }
}

fn render_scoreboard_team_table(
    ui: &mut egui::Ui,
    team: CgTeam,
    players: &[&etgold_cgame::PlayerInfo],
    local_client: i32,
    db: &DebriefingState,
    icons: &DebriefIcons,
    body_h: f32,
) -> Option<i32> {
    let avail_w = ui.available_width().max(260.0);
    let inner_w = (avail_w - 8.0).max(240.0);
    const SP: f32 = 4.0;
    const RNK_W: f32 = 28.0;
    const CLS_W: f32 = 20.0;
    const XP_W: f32 = 42.0;
    const KD_W: f32 = 42.0;
    const PING_W: f32 = 34.0;
    let name_w = (inner_w - (RNK_W + CLS_W + XP_W + KD_W + PING_W) - SP * 5.0).max(80.0);
    let hdr = |ui: &mut egui::Ui, width: f32, label: &str| {
        fixed_cell(ui, width, 15.0, |ui| {
            ui.label(
                egui::RichText::new(label)
                    .size(10.5)
                    .strong()
                    .color(egui_colors::TEXT_MUTED),
            );
        });
    };

    let mut clicked = None;
    let salt = if team == CgTeam::Axis {
        "db_sb_axis"
    } else {
        "db_sb_allies"
    };
    egui::ScrollArea::vertical()
        .id_salt(salt)
        .max_height(body_h)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_width(inner_w);
            egui::Grid::new(format!("{salt}_grid"))
                .num_columns(6)
                .striped(true)
                .min_col_width(16.0)
                .spacing([SP, 3.0])
                .show(ui, |ui| {
                    hdr(ui, RNK_W, "RNK");
                    hdr(ui, name_w, "NAME");
                    hdr(ui, CLS_W, "CLS");
                    hdr(ui, XP_W, "XP");
                    hdr(ui, KD_W, "K/D");
                    hdr(ui, PING_W, "PING");
                    ui.end_row();
                    for p in players {
                        let is_self = p.client_num == local_client;
                        fixed_cell(ui, RNK_W, 17.0, |ui| {
                            if let Some(rank_tex) = icons.rank(p.rank) {
                                draw_icon(ui, rank_tex, egui::vec2(14.0, 14.0))
                                    .on_hover_text(rank_title(p.team, p.rank));
                            } else {
                                ui.label(
                                    egui::RichText::new(rank_short(p.team, p.rank))
                                        .size(10.0)
                                        .color(team_label(p.team).1),
                                );
                            }
                        });
                        fixed_cell(ui, name_w, 17.0, |ui| {
                            let display = if is_self {
                                format!("^3* ^7{}", p.name)
                            } else {
                                p.name.clone()
                            };
                            if label_quake_colored(ui, &display)
                                .interact(egui::Sense::click())
                                .clicked()
                            {
                                clicked = Some(p.client_num);
                            }
                        });
                        let cls = ui_class(p.class);
                        fixed_cell(ui, CLS_W, 17.0, |ui| {
                            if let Some(cls_tex) = icons.class(cls) {
                                let _ = draw_icon(ui, cls_tex, egui::vec2(14.0, 14.0));
                            } else {
                                ui.label(
                                    egui::RichText::new(cls.short_code())
                                        .size(10.0)
                                        .monospace()
                                        .color(egui_colors::ACCENT_GOLD),
                                );
                            }
                        });
                        fixed_cell(ui, XP_W, 17.0, |ui| {
                            ui.label(
                                egui::RichText::new(p.score.to_string())
                                    .monospace()
                                    .size(11.0)
                                    .color(if is_self {
                                        egui_colors::ACCENT_GOLD
                                    } else {
                                        egui_colors::TEXT_PARCHMENT
                                    }),
                            );
                        });
                        let kd = db.kills.get(&p.client_num).copied().unwrap_or_default();
                        fixed_cell(ui, KD_W, 17.0, |ui| {
                            ui.label(
                                egui::RichText::new(format!("{}/{}", kd.kills, kd.deaths))
                                    .monospace()
                                    .size(10.5),
                            );
                        });
                        fixed_cell(ui, PING_W, 17.0, |ui| {
                            ui.label(
                                egui::RichText::new(p.ping.to_string())
                                    .monospace()
                                    .size(10.5)
                                    .color(egui_colors::TEXT_MUTED),
                            );
                        });
                        ui.end_row();
                    }
                });
        });
    clicked
}

/// Panel 1 (`dbMode == 1`, `teamDebriefPanelButtons`): Left 32% `MISSION` (victory flag portrait,
/// campaign maps / levelshot) + Right 68% `ROLL OF HONOR` (top) & `MISSION STATS` (bottom).
pub(super) fn render_awards_panel(
    ui: &mut egui::Ui,
    state: &CGameState,
    db: &DebriefingState,
    icons: &DebriefIcons,
    preview_levelshot: Option<(egui::TextureId, egui::Vec2)>,
    width: f32,
    height: f32,
) {
    const COL_GAP: f32 = 6.0;
    let left_w = (width * 0.32).clamp(210.0, 340.0).floor();
    let right_w = (width - COL_GAP - left_w).max(360.0);

    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = COL_GAP;
        let mission_title = if db.campaign.is_some() {
            "CAMPAIGN"
        } else {
            "MISSION"
        };
        db_panel_window(
            ui,
            mission_title,
            egui::vec2(left_w, height),
            |ui, body_h| {
                render_mission_panel(ui, state, db, icons, preview_levelshot, body_h);
            },
        );

        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            let show_team_xp = state.match_info.gametype != GT_WOLF_LMS;
            let stats_h = if show_team_xp { 104.0 } else { 0.0 };
            let awards_h = (height - stats_h - if show_team_xp { 6.0 } else { 0.0 }).max(140.0);
            db_panel_window(
                ui,
                "ROLL OF HONOR",
                egui::vec2(right_w, awards_h),
                |ui, body_h| {
                    awards_panel(ui, state, db, icons, body_h);
                },
            );
            if show_team_xp {
                db_panel_window(
                    ui,
                    "MISSION STATS",
                    egui::vec2(right_w, stats_h),
                    |ui, _| {
                        team_xp_panel(ui, state, icons);
                    },
                );
            }
        });
    });
}

/// Left column of `AWARDS` (`debriefMissionTitleWindow` + `debriefMissionImage` +
/// `debriefMissionMaps`).
fn render_mission_panel(
    ui: &mut egui::Ui,
    state: &CGameState,
    db: &DebriefingState,
    icons: &DebriefIcons,
    preview_levelshot: Option<(egui::TextureId, egui::Vec2)>,
    body_h: f32,
) {
    let avail_w = ui.available_width().max(180.0);
    let winner = state.match_info.winner;
    let accent = winner
        .filter(|t| matches!(t, CgTeam::Axis | CgTeam::Allies))
        .map_or(egui_colors::ACCENT_GOLD, |t| team_label(t).1);

    egui::ScrollArea::vertical()
        .id_salt("db_mission_scroll")
        .max_height(body_h)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_width((avail_w - 6.0).max(160.0));
            ui.vertical_centered(|ui| {
                if let Some(win_team) = winner
                    && let Some(flag_tex) = icons.win_flag(win_team)
                {
                    egui::Frame::new()
                        .fill(egui_colors::BG_DARK)
                        .stroke(egui::Stroke::new(1.0, accent))
                        .corner_radius(egui::CornerRadius::ZERO)
                        .inner_margin(egui::Margin::same(2))
                        .show(ui, |ui| {
                            let _ = draw_icon(ui, flag_tex, egui::vec2(avail_w - 24.0, 120.0));
                        });
                    ui.add_space(4.0);
                }
                let used_wordmark = winner.is_some_and(|t| {
                    if let (Some(team_tex), Some(win_tex)) = (icons.win_text(t), icons.text_win()) {
                        ui.horizontal(|ui| {
                            let _ = draw_icon(ui, team_tex, egui::vec2(88.0, 24.0));
                            let _ = draw_icon(ui, win_tex, egui::vec2(58.0, 24.0));
                        });
                        true
                    } else {
                        false
                    }
                });
                if !used_wordmark {
                    ui.label(
                        egui::RichText::new(win_string(winner))
                            .strong()
                            .size(18.0)
                            .color(accent),
                    );
                }
            });
            ui.add_space(6.0);
            if db.campaign.is_some() {
                ui.separator();
                campaign_panel(ui, state, db, icons);
            } else if let Some(shot) = preview_levelshot {
                ui.separator();
                ui.vertical_centered(|ui| {
                    let _ = draw_icon(ui, shot, egui::vec2(avail_w - 16.0, 130.0));
                });
                if !state.match_info.map_name.trim().is_empty() {
                    ui.add_space(3.0);
                    ui.label(
                        egui::RichText::new(format!(
                            "Map: {} ({})",
                            state.match_info.map_name.trim(),
                            gametype_label(state.match_info.gametype)
                        ))
                        .size(10.5)
                        .color(egui_colors::TEXT_MUTED),
                    );
                }
            }
        });
}

/// Panel 2 (`dbMode == 2`, `debriefPanelButtons`): Left 32% `PLAYER STATS` (selected player info,
/// 7 skills, hit regions, weapon stats) + Right 68% `PLAYERS` (11-column clickable table).
pub(super) fn render_stats_panel(
    ui: &mut egui::Ui,
    state: &CGameState,
    db: &mut DebriefingState,
    icons: &DebriefIcons,
    width: f32,
    height: f32,
    sends: &mut Vec<String>,
) {
    const COL_GAP: f32 = 6.0;
    let left_w = (width * 0.34).clamp(240.0, 380.0).floor();
    let right_w = (width - COL_GAP - left_w).max(360.0);

    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = COL_GAP;
        db_panel_window(
            ui,
            "PLAYER STATS",
            egui::vec2(left_w, height),
            |ui, body_h| {
                render_player_stats_card(ui, state, db, icons, body_h);
            },
        );
        db_panel_window(ui, "PLAYERS", egui::vec2(right_w, height), |ui, body_h| {
            player_list(ui, state, db, icons, body_h, sends);
        });
    });
}

/// Left column of `STATS` (`debriefPlayerInfoWindow`): player summary, 7 skills, hit regions, and
/// `Weapon Stats` table (`Name | Shots | Hits | Kills | Acc`).
fn render_player_stats_card(
    ui: &mut egui::Ui,
    state: &CGameState,
    db: &DebriefingState,
    icons: &DebriefIcons,
    body_h: f32,
) {
    let avail_w = ui.available_width().max(200.0);
    let inner_w = (avail_w - 8.0).max(180.0);
    egui::ScrollArea::vertical()
        .id_salt("db_player_stats_scroll")
        .max_height(body_h)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_width(inner_w);
            let Some(p) = state.players.get(&db.selected_client) else {
                ui.label(
                    egui::RichText::new("Select a player to inspect stats.")
                        .color(egui_colors::TEXT_MUTED),
                );
                return;
            };
            ui.horizontal(|ui| {
                if let Some(flag) = icons.flag(p.team) {
                    let _ = draw_icon(ui, flag, egui::vec2(20.0, 11.0));
                }
                label_quake_colored(ui, &p.name);
            });
            ui.add_space(2.0);
            let time_str = db
                .times
                .get(&p.client_num)
                .map_or_else(|| "-".to_owned(), |t| fmt_time(t.2));
            let (acc_str, hs_str) = db.accuracies.get(&p.client_num).map_or_else(
                || ("-".to_owned(), "-".to_owned()),
                |(a, hs)| (format!("{a:.1}%"), format!("{hs:.1}%")),
            );
            egui::Grid::new("db_pinfo_meta")
                .num_columns(2)
                .spacing([8.0, 1.0])
                .show(ui, |ui| {
                    let row = |ui: &mut egui::Ui, k: &str, v: String| {
                        ui.label(
                            egui::RichText::new(k)
                                .size(10.5)
                                .color(egui_colors::TEXT_MUTED),
                        );
                        ui.label(
                            egui::RichText::new(v)
                                .size(10.5)
                                .monospace()
                                .color(egui_colors::TEXT_PARCHMENT),
                        );
                        ui.end_row();
                    };
                    row(ui, "Rank:", rank_title(p.team, p.rank).to_owned());
                    row(ui, "Time:", time_str);
                    row(ui, "XP:", p.score.to_string());
                    row(ui, "ACC / HS:", format!("{acc_str} / {hs_str}"));
                });

            ui.add_space(4.0);
            ui.separator();
            skills_panel(ui, state, db, icons);

            if let Some(ws) = &db.weapon_stats {
                ui.add_space(4.0);
                ui.separator();
                ui.label(
                    egui::RichText::new(format!(
                        "HIT REGIONS  H:{}  A:{}  B:{}  L:{}",
                        ws.hit_regions[0], ws.hit_regions[1], ws.hit_regions[2], ws.hit_regions[3]
                    ))
                    .size(10.5)
                    .monospace()
                    .color(egui_colors::TEXT_PARCHMENT),
                );
                ui.add_space(3.0);
                ui.label(
                    egui::RichText::new("WEAPON STATS")
                        .size(10.5)
                        .strong()
                        .color(egui_colors::ACCENT_GOLD),
                );
                const W_SP: f32 = 4.0;
                const SHOTS_W: f32 = 38.0;
                const HITS_W: f32 = 34.0;
                const KILLS_W: f32 = 32.0;
                const ACC_W: f32 = 40.0;
                let weap_w =
                    (inner_w - (SHOTS_W + HITS_W + KILLS_W + ACC_W) - W_SP * 4.0).max(60.0);
                let hdr = |ui: &mut egui::Ui, w: f32, lbl: &str| {
                    fixed_cell(ui, w, 14.0, |ui| {
                        ui.label(
                            egui::RichText::new(lbl)
                                .size(10.0)
                                .strong()
                                .color(egui_colors::TEXT_MUTED),
                        );
                    });
                };
                egui::Grid::new("db_weapons")
                    .num_columns(5)
                    .striped(true)
                    .min_col_width(20.0)
                    .spacing([W_SP, 2.0])
                    .show(ui, |ui| {
                        hdr(ui, weap_w, "Name");
                        hdr(ui, SHOTS_W, "Shots");
                        hdr(ui, HITS_W, "Hits");
                        hdr(ui, KILLS_W, "Kills");
                        hdr(ui, ACC_W, "Acc");
                        ui.end_row();
                        for &(w, shots, hits, kills) in &ws.weapons {
                            fixed_cell(ui, weap_w, 15.0, |ui| {
                                ui.label(egui::RichText::new(WEAPON_STATS_INFO[w].1).size(10.5));
                            });
                            fixed_cell(ui, SHOTS_W, 15.0, |ui| {
                                ui.label(
                                    egui::RichText::new(shots.to_string())
                                        .monospace()
                                        .size(10.5),
                                );
                            });
                            fixed_cell(ui, HITS_W, 15.0, |ui| {
                                ui.label(
                                    egui::RichText::new(hits.to_string()).monospace().size(10.5),
                                );
                            });
                            fixed_cell(ui, KILLS_W, 15.0, |ui| {
                                ui.label(
                                    egui::RichText::new(kills.to_string())
                                        .monospace()
                                        .size(10.5),
                                );
                            });
                            fixed_cell(ui, ACC_W, 15.0, |ui| {
                                ui.label(
                                    egui::RichText::new(if shots > 0 {
                                        format!("{:.0}%", hits as f32 * 100.0 / shots as f32)
                                    } else {
                                        "-".to_owned()
                                    })
                                    .monospace()
                                    .size(10.5),
                                );
                            });
                            ui.end_row();
                        }
                    });
            }
        });
}

/// Right column of `STATS` (`debriefPlayerListWindow`): 11-column original `cg_debriefing.c` table
/// (`Rank | Name | Time | K | A | D | G | SK | TK | TG | XP`).
fn player_list(
    ui: &mut egui::Ui,
    state: &CGameState,
    db: &mut DebriefingState,
    icons: &DebriefIcons,
    body_h: f32,
    sends: &mut Vec<String>,
) {
    let avail_w = ui.available_width().max(320.0);
    let inner_w = (avail_w - 10.0).max(300.0);
    let mut players: Vec<_> = state
        .players
        .values()
        .filter(|p| matches!(p.team, CgTeam::Axis | CgTeam::Allies))
        .collect();
    players.sort_by(|a, b| b.score.cmp(&a.score).then(a.client_num.cmp(&b.client_num)));

    const COL_SPACING_X: f32 = 4.0;
    const RNK_W: f32 = 24.0;
    const TIME_W: f32 = 38.0;
    const STAT_W: f32 = 24.0;
    const XP_W: f32 = 38.0;
    const FIXED_SUM: f32 = RNK_W + TIME_W + STAT_W * 7.0 + XP_W;
    let player_w = (inner_w - FIXED_SUM - COL_SPACING_X * 10.0).max(80.0);

    let hdr = |ui: &mut egui::Ui, width: f32, label: &str| {
        fixed_cell(ui, width, 15.0, |ui| {
            ui.label(
                egui::RichText::new(label)
                    .size(10.0)
                    .strong()
                    .color(egui_colors::TEXT_MUTED),
            );
        });
    };

    egui::ScrollArea::vertical()
        .id_salt("db_players")
        .max_height(body_h)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_width(inner_w);
            egui::Grid::new("db_players_grid")
                .num_columns(11)
                .striped(true)
                .min_col_width(16.0)
                .spacing([COL_SPACING_X, 3.0])
                .show(ui, |ui| {
                    hdr(ui, RNK_W, "RNK");
                    hdr(ui, player_w, "NAME");
                    hdr(ui, TIME_W, "TIME");
                    hdr(ui, STAT_W, "K");
                    hdr(ui, STAT_W, "A");
                    hdr(ui, STAT_W, "D");
                    hdr(ui, STAT_W, "G");
                    hdr(ui, STAT_W, "SK");
                    hdr(ui, STAT_W, "TK");
                    hdr(ui, STAT_W, "TG");
                    hdr(ui, XP_W, "XP");
                    ui.end_row();
                    for p in players {
                        let selected = db.selected_client == p.client_num;
                        fixed_cell(ui, RNK_W, 16.0, |ui| {
                            if let Some(rank_tex) = icons.rank(p.rank) {
                                draw_icon(ui, rank_tex, egui::vec2(15.0, 15.0))
                                    .on_hover_text(rank_title(p.team, p.rank));
                            } else if let Some(flag) = icons.flag(p.team) {
                                let _ = draw_icon(ui, flag, egui::vec2(18.0, 10.0));
                            } else {
                                ui.label(
                                    egui::RichText::new(rank_short(p.team, p.rank))
                                        .size(10.0)
                                        .color(team_label(p.team).1),
                                );
                            }
                        });
                        let name = if selected {
                            format!("^3> ^7{}", p.name)
                        } else {
                            p.name.clone()
                        };
                        fixed_cell(ui, player_w, 16.0, |ui| {
                            if label_quake_colored(ui, &name)
                                .interact(egui::Sense::click())
                                .clicked()
                                && !selected
                            {
                                sends.extend(db.select_client(p.client_num));
                            }
                        });
                        fixed_cell(ui, TIME_W, 16.0, |ui| {
                            ui.label(
                                egui::RichText::new(
                                    db.times
                                        .get(&p.client_num)
                                        .map_or_else(|| "-".to_owned(), |t| fmt_time(t.2)),
                                )
                                .monospace()
                                .size(10.5),
                            );
                        });
                        let kd = db.kills.get(&p.client_num).copied().unwrap_or_default();
                        for val in [
                            kd.kills,
                            kd.assists,
                            kd.deaths,
                            kd.gibs,
                            kd.self_kills,
                            kd.team_kills,
                            kd.team_gibs,
                        ] {
                            fixed_cell(ui, STAT_W, 16.0, |ui| {
                                ui.label(
                                    egui::RichText::new(val.to_string()).monospace().size(10.5),
                                );
                            });
                        }
                        fixed_cell(ui, XP_W, 16.0, |ui| {
                            ui.label(
                                egui::RichText::new(p.score.to_string())
                                    .monospace()
                                    .size(10.5)
                                    .color(if selected {
                                        egui_colors::ACCENT_GOLD
                                    } else {
                                        egui_colors::TEXT_PARCHMENT
                                    }),
                            );
                        });
                        ui.end_row();
                    }
                });
        });
}

fn awards_panel(
    ui: &mut egui::Ui,
    state: &CGameState,
    db: &DebriefingState,
    icons: &DebriefIcons,
    max_height: f32,
) {
    let avail_w = ui.available_width().max(240.0);
    ui.set_width(avail_w);
    let rows = select_awards(&parse_endgame_awards(&db.endgame), state);
    if rows.is_empty() {
        ui.label(egui::RichText::new("Awards pending...").color(egui_colors::TEXT_MUTED));
        return;
    }
    const COL_SPACING_X: f32 = 6.0;
    const FLAG_W: f32 = 22.0;
    let inner_w = (avail_w - 10.0).max(220.0);
    let rest = (inner_w - FLAG_W - COL_SPACING_X * 2.0).max(160.0);
    let title_w = (rest * 0.54).floor();
    let winner_w = (rest - title_w).max(70.0);
    egui::ScrollArea::vertical()
        .id_salt("db_awards")
        .max_height(max_height)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_width(inner_w);
            egui::Grid::new("db_awards_grid")
                .num_columns(3)
                .striped(true)
                .min_col_width(20.0)
                .spacing([COL_SPACING_X, 3.0])
                .show(ui, |ui| {
                    for row in rows {
                        fixed_cell(ui, FLAG_W, 16.0, |ui| {
                            if let Some(flag) = icons.flag(row.team) {
                                let _ = draw_icon(ui, flag, egui::vec2(20.0, 11.0));
                            } else {
                                let (r, _) = ui.allocate_exact_size(
                                    egui::vec2(14.0, 14.0),
                                    egui::Sense::hover(),
                                );
                                paint_star(ui.painter(), r.center(), 5.0, team_label(row.team).1);
                            }
                        });
                        fixed_cell(ui, title_w, 16.0, |ui| {
                            ui.label(
                                egui::RichText::new(row.title)
                                    .size(11.0)
                                    .strong()
                                    .color(team_label(row.team).1),
                            );
                        });
                        fixed_cell(ui, winner_w, 16.0, |ui| {
                            label_quake_colored(ui, &row.winner);
                            if !row.detail.is_empty() {
                                ui.label(
                                    egui::RichText::new(row.detail)
                                        .size(10.5)
                                        .monospace()
                                        .color(egui_colors::ACCENT_GOLD),
                                );
                            }
                        });
                        ui.end_row();
                    }
                });
        });
}
