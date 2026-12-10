//! Debriefing side panels: chat, skills, team XP and campaign progress, plus the reopen hint.

use super::*;

/// Formats a concise banner explaining why the match is in intermission (outcome + reason +
/// countdown) for [`render_reopen_hint`].
pub(super) fn intermission_banner_text(state: &CGameState) -> String {
    let outcome = if state.territory.is_active() {
        territory_debrief_summary(state.territory.map_overlay_ref(), state.match_info.winner)
            .headline
    } else {
        match state.match_info.winner {
            Some(CgTeam::Axis) => "AXIS WIN".to_owned(),
            Some(CgTeam::Allies) => "ALLIES WIN".to_owned(),
            _ => "MATCH OVER".to_owned(),
        }
    };
    match intermission_time_left_secs(state) {
        Some(secs) if secs > 0 => format!("INTERMISSION · {outcome} · Next round in {secs}s"),
        Some(_) => format!("INTERMISSION · {outcome} · Restarting..."),
        None => format!("INTERMISSION · {outcome}"),
    }
}

/// Compact icon-oriented reopen hint while a closed debriefing can be reopened.
pub(super) fn render_reopen_hint(ctx: &egui::Context, state: &CGameState) {
    let banner = intermission_banner_text(state);
    egui::Area::new(egui::Id::new("etgold_debriefing_reopen"))
        .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 48.0))
        .interactable(false)
        .show(ctx, |ui| {
            et_box_frame(
                egui::Color32::from_black_alpha(165),
                egui_colors::ET_BORDER,
                egui::Margin::symmetric(10, 4),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(&banner)
                            .size(12.0)
                            .strong()
                            .color(egui_colors::ACCENT_GOLD),
                    );
                    ui.separator();
                    let db_hint = tr("Debriefing");
                    crate::ui::input_hints::render_input_hint_row(
                        ui,
                        &[("TAB", db_hint.as_str())],
                        12.0,
                    );
                });
            });
        });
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
        let frame = et_box_frame(
            egui::Color32::from_rgba_premultiplied(8, 10, 9, 206),
            egui_colors::ET_BORDER,
            egui::Margin::same(4),
        );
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
                ui.label(
                    egui::RichText::new(tr("No messages yet.")).color(egui_colors::TEXT_MUTED),
                );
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
            ChatChannel::Global => (tr("TO GLOBAL"), egui_colors::ACCENT_COMPATIBLE),
            ChatChannel::Team => (tr("TO TEAM"), egui::Color32::from_rgb(90, 210, 235)),
            ChatChannel::Fireteam => (tr("TO FIRETEAM"), egui_colors::ACCENT_GOLD),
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
                .hint_text(tr("Type message...")),
        );
        let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if (et_button(ui, &tr("SEND"), egui::vec2(send_w, 20.0)).clicked() || enter)
            && let Some(event) = take_debrief_chat(db)
        {
            chat_out.push(event);
            if enter {
                edit.request_focus();
            }
        }
        let can_ready = !mapvote && !ready;
        let ready_label = match (can_ready, timer_str) {
            (true, Some(t)) => format!("{} {t}", tr("READY")),
            (true, None) => tr("READY"),
            (false, Some(t)) => t,
            (false, None) if mapvote => tr("MAP VOTE"),
            (false, None) => tr("READY"),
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

/// `CG_Debriefing_PlayerSkills_Draw`: the selected player's 7 skills with stock W:ET medal
/// icons (`gfx/limbo/medals00..06`), level stars (levels the server's `CS_UPGRADERANGE` disables
/// are dimmed red), XP progress bars, and, for the local player, the levels gained this map.
pub(super) fn skills_panel(
    ui: &mut egui::Ui,
    state: &CGameState,
    db: &DebriefingState,
    icons: &DebriefIcons,
) {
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
pub(super) fn skill_xp_cell(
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
pub(super) fn team_xp_panel(ui: &mut egui::Ui, state: &CGameState, icons: &DebriefIcons) {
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
pub(super) fn campaign_panel(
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
