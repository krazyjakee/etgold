//! Guided 4-step join-flow UI panels (Team, Class, Weapon, Deploy) and graphic slot helpers.

use bevy_egui::egui;
use etgold_cgame::{CGameState, SkillCategory, WeaponId, weapon_def};

use crate::audio::UiAudioCue;
use crate::bridge::cgame_cmds::{secondary_unlocked, secondary_weapons_for};
use crate::bridge::limbo_secondary;
use crate::ui::limbo::{
    LimboAvailability, LimboIcons, cg_class, cg_team, class_fallback_badge, class_index,
    fit_image_size, limit_badge, selected_team_fill, team_egui_color, weapon_limit,
    weapon_number_in_game,
};
use crate::ui::state::{LimboViewModel, PlayerClass, Team};
use crate::ui::theme::{
    egui_colors, et_button, et_primary_button, et_subwindow, wire_ui_button_audio,
};

use super::state::{
    DeployStatus, JoinFlowState, JoinStep, TeamJoinAvailability, deploy_blocker_reason,
    local_reinforce_seconds,
};
use super::{
    CARD_GRID_GAP, CLASS_ROW_HEIGHT, FOOTER_BUTTON_HEIGHT, PRIMARY_CARD_HEIGHT,
    SECONDARY_CARD_HEIGHT, STEP_CHIP_HEIGHT, TEAM_CARD_HEIGHT, WEAPON_GRID_COLS,
    fixed_grid_card_width,
};

/// Top 4-step breadcrumb strip (`1. TEAM > 2. CLASS > 3. WEAPON > 4. DEPLOY`).
pub(super) fn render_step_progress_bar(ui: &mut egui::Ui, join_flow: &mut JoinFlowState) {
    let active_num = join_flow.step.number();
    let gap = 6.0;
    let chip_w = fixed_grid_card_width(ui.available_width(), JoinStep::ALL.len(), gap);

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        for step in JoinStep::ALL {
            let num = step.number();
            let is_active = step == join_flow.step;
            let is_done = num < active_num;
            let fill = if is_active {
                egui_colors::ET_BUTTON_PRIMARY
            } else if is_done {
                egui_colors::ET_HEADER_OLIVE
            } else {
                egui_colors::ET_TAB_BG
            };
            let stroke = if is_active {
                egui::Stroke::new(1.5, egui_colors::ACCENT_GOLD)
            } else if is_done {
                egui::Stroke::new(1.0, egui_colors::ACCENT_COMPATIBLE)
            } else {
                egui::Stroke::new(1.0, egui_colors::ET_BORDER)
            };
            let text_color = if is_active {
                egui_colors::ACCENT_GOLD
            } else if is_done {
                egui_colors::TEXT_PARCHMENT
            } else {
                egui_colors::TEXT_MUTED
            };

            let sense = if is_done {
                egui::Sense::click()
            } else {
                egui::Sense::hover()
            };
            let (rect, resp) = ui.allocate_exact_size(egui::vec2(chip_w, STEP_CHIP_HEIGHT), sense);
            let painter = ui.painter();
            painter.rect_filled(rect, egui::CornerRadius::ZERO, fill);
            painter.rect_stroke(
                rect,
                egui::CornerRadius::ZERO,
                if is_done && resp.hovered() {
                    egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD)
                } else {
                    stroke
                },
                egui::StrokeKind::Inside,
            );

            let label = format!("{num}. {}", step.label());
            let galley =
                painter.layout_no_wrap(label, egui::FontId::proportional(11.0), text_color);
            let text_w = galley.size().x;
            let text_h = galley.size().y;
            let check_w = if is_done { 10.0 } else { 0.0 };
            let check_gap = if is_done { 5.0 } else { 0.0 };
            let total_w = text_w + check_gap + check_w;
            let start_x = rect.center().x - total_w * 0.5;
            let text_pos = egui::pos2(start_x, rect.center().y - text_h * 0.5);
            painter.galley(text_pos, galley, text_color);
            if is_done {
                // Bundled Noto Sans lacks the Unicode checkmark glyph, so draw a crisp vector tick.
                let cx = start_x + text_w + check_gap;
                let cy = rect.center().y;
                let check_stroke = egui::Stroke::new(1.6, egui_colors::ACCENT_COMPATIBLE);
                let p1 = egui::pos2(cx + 1.0, cy + 0.5);
                let p2 = egui::pos2(cx + 3.8, cy + 3.5);
                let p3 = egui::pos2(cx + 9.0, cy - 3.5);
                painter.line_segment([p1, p2], check_stroke);
                painter.line_segment([p2, p3], check_stroke);
            }

            if is_done {
                wire_ui_button_audio(ui, &resp, UiAudioCue::Select);
                if resp.clicked() {
                    join_flow.go_to_step(step);
                }
            }
        }
    });
}

/// Step 1: Choose Allies, Axis, or Spectator. Returns `true` if `ConfirmAndClose` should be sent.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_step_team(
    ui: &mut egui::Ui,
    join_flow: &mut JoinFlowState,
    limbo: &mut LimboViewModel,
    icons: &LimboIcons,
    cgame_state: Option<&CGameState>,
    avail: &TeamJoinAvailability,
    current_server_team: Option<Team>,
) -> bool {
    let mut emit_confirm = false;

    et_subwindow(ui, "STEP 1 — CHOOSE YOUR TEAM", |ui| {
        ui.label(
            egui::RichText::new(
                "Select a team to choose your class and loadout, or spectate the match.",
            )
            .size(11.5)
            .color(egui_colors::TEXT_PARCHMENT),
        );
        if avail.teams_locked {
            ui.add_space(4.0);
            render_notice_banner(
                ui,
                egui_colors::ACCENT_GOLD,
                "Team lock is active on this server — locked teams may require a referee invite.",
            );
        }
        if let Some(reason) = &join_flow.last_rejection {
            ui.add_space(4.0);
            render_notice_banner(
                ui,
                egui_colors::ACCENT_CRIMSON,
                &format!("Previous deployment rejected: {reason}"),
            );
        }
        ui.add_space(8.0);

        let gap = CARD_GRID_GAP;
        let card_w = fixed_grid_card_width(ui.available_width(), 3, gap);

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for (team, accent, subtitle) in [
                (
                    Team::Allies,
                    egui_colors::ACCENT_ALLIES,
                    "Join Allied Forces",
                ),
                (Team::Axis, egui_colors::ACCENT_CRIMSON, "Join Axis Forces"),
                (
                    Team::Spectator,
                    egui_colors::ACCENT_GOLD,
                    "Watch the match first",
                ),
            ] {
                let status = avail.status(team);
                let blocked = status.is_some_and(|s| s.blocked);
                let selected = join_flow.chosen_team == Some(team);
                let fill = if blocked {
                    egui_colors::ET_TAB_BG
                } else if selected {
                    selected_team_fill(team)
                } else {
                    egui_colors::ET_BUTTON_BG
                };
                let stroke = if selected {
                    egui::Stroke::new(2.0, accent)
                } else {
                    egui::Stroke::new(1.0, egui_colors::ET_BORDER)
                };

                let sense = if blocked {
                    egui::Sense::hover()
                } else {
                    egui::Sense::click()
                };
                let (rect, resp) =
                    ui.allocate_exact_size(egui::vec2(card_w, TEAM_CARD_HEIGHT), sense);
                let painter = ui.painter();
                painter.rect_filled(rect, egui::CornerRadius::ZERO, fill);
                painter.rect_stroke(
                    rect,
                    egui::CornerRadius::ZERO,
                    if !blocked && !selected && resp.hovered() {
                        egui::Stroke::new(1.5, accent)
                    } else {
                        stroke
                    },
                    egui::StrokeKind::Inside,
                );

                let inner = rect.shrink(10.0);
                let flag_slot =
                    egui::Rect::from_min_size(inner.min, egui::vec2(inner.width(), 46.0));
                paint_team_flag_in_slot(
                    painter,
                    flag_slot,
                    icons,
                    team,
                    egui::vec2(68.0, 44.0),
                    accent,
                    blocked,
                );

                let text_rect = egui::Rect::from_min_max(
                    egui::pos2(inner.left(), flag_slot.bottom() + 6.0),
                    inner.max,
                );
                let mut card_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(text_rect)
                        .layout(egui::Layout::top_down(egui::Align::Center)),
                );
                card_ui.set_clip_rect(rect.intersect(ui.clip_rect()));
                card_ui.label(
                    egui::RichText::new(team.label().to_ascii_uppercase())
                        .size(14.5)
                        .strong()
                        .color(if blocked {
                            egui_colors::TEXT_MUTED
                        } else {
                            egui_colors::TEXT_PARCHMENT
                        }),
                );
                let count_label = match status {
                    Some(s) => match s.max_players {
                        Some(cap) => format!("{} / {cap} players", s.count),
                        None => player_count_label(s.count),
                    },
                    None => spectator_count_label(avail.spectator_count),
                };
                card_ui.label(egui::RichText::new(count_label).size(11.5).color(accent));
                card_ui.add_space(4.0);
                if let Some(reason) = status.and_then(|s| s.reason.as_deref()) {
                    card_ui.add(
                        egui::Label::new(
                            egui::RichText::new(reason)
                                .size(10.5)
                                .color(egui_colors::ACCENT_CRIMSON),
                        )
                        .wrap_mode(egui::TextWrapMode::Wrap),
                    );
                } else {
                    card_ui.add(
                        egui::Label::new(
                            egui::RichText::new(subtitle)
                                .size(10.5)
                                .color(egui_colors::TEXT_MUTED),
                        )
                        .wrap_mode(egui::TextWrapMode::Wrap),
                    );
                }

                wire_ui_button_audio(ui, &resp, UiAudioCue::Select);

                if resp.clicked() {
                    if team == Team::Spectator {
                        emit_confirm = join_flow.choose_spectator(limbo, current_server_team);
                    } else {
                        join_flow.select_team_and_advance(team, limbo, cgame_state, avail);
                    }
                }
            }
        });
    });

    if let Some(team) = join_flow.chosen_team.filter(|&t| !avail.is_blocked(t)) {
        ui.add_space(6.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let next_label = format!("CONTINUE AS {} >", team.label().to_ascii_uppercase());
            if et_primary_button(ui, &next_label, egui::vec2(190.0, FOOTER_BUTTON_HEIGHT)).clicked()
            {
                join_flow.advance_step(limbo, cgame_state, avail);
            }
        });
    }

    emit_confirm
}

/// Step 2: Choose one of the five ET classes.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_step_class(
    ui: &mut egui::Ui,
    join_flow: &mut JoinFlowState,
    limbo: &mut LimboViewModel,
    icons: &LimboIcons,
    cgame_state: Option<&CGameState>,
    limbo_avail: Option<&LimboAvailability>,
    team_avail: &TeamJoinAvailability,
) {
    let chosen_team = join_flow.chosen_team.unwrap_or(limbo.selected_team);
    render_selected_team_strip(ui, chosen_team, None, icons);
    ui.add_space(5.0);

    et_subwindow(ui, "STEP 2 — CHOOSE YOUR CLASS", |ui| {
        let row_w = ui.available_width();
        for (idx, class) in PlayerClass::ALL.into_iter().enumerate() {
            let selected = limbo.selected_class == class;
            let limit = limbo_avail.map(|a| a.classes[class_index(class)]);
            let disabled = !selected && limit.is_some_and(|l| l.disabled);
            let fill = if selected {
                egui_colors::ET_BUTTON_PRIMARY
            } else {
                egui_colors::ET_BUTTON_BG
            };
            let stroke = if selected {
                egui::Stroke::new(1.5, egui_colors::ACCENT_GOLD)
            } else {
                egui::Stroke::new(1.0, egui_colors::ET_BORDER)
            };

            let sense = if disabled {
                egui::Sense::hover()
            } else {
                egui::Sense::click()
            };
            let (rect, resp) = ui.allocate_exact_size(egui::vec2(row_w, CLASS_ROW_HEIGHT), sense);
            let painter = ui.painter();
            painter.rect_filled(rect, egui::CornerRadius::ZERO, fill);
            painter.rect_stroke(
                rect,
                egui::CornerRadius::ZERO,
                if !selected && !disabled && resp.hovered() {
                    egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD)
                } else {
                    stroke
                },
                egui::StrokeKind::Inside,
            );

            let inner = rect.shrink2(egui::vec2(8.0, 6.0));
            let icon_slot = egui::Rect::from_min_size(inner.min, egui::vec2(32.0, inner.height()));
            paint_class_icon_in_slot(painter, icon_slot, icons, class, 28.0, disabled);

            let text_rect = egui::Rect::from_min_max(
                egui::pos2(icon_slot.right() + 8.0, inner.top()),
                inner.max,
            );
            let mut row_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(text_rect)
                    .layout(egui::Layout::top_down(egui::Align::Min)),
            );
            row_ui.set_clip_rect(rect.intersect(ui.clip_rect()));
            row_ui.spacing_mut().item_spacing.y = 2.0;

            let badge = limit.as_ref().map(limit_badge).unwrap_or_default();
            row_ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(class.label())
                        .size(13.0)
                        .strong()
                        .color(if disabled {
                            egui_colors::TEXT_MUTED
                        } else if selected {
                            egui_colors::ACCENT_GOLD
                        } else {
                            egui_colors::TEXT_PARCHMENT
                        }),
                );
                if !badge.is_empty() {
                    let badge_text = if disabled {
                        format!("FULL ({badge})")
                    } else {
                        badge
                    };
                    ui.label(egui::RichText::new(badge_text).size(11.0).strong().color(
                        if disabled {
                            egui_colors::ACCENT_CRIMSON
                        } else {
                            egui_colors::TEXT_MUTED
                        },
                    ));
                }
            });
            row_ui.add(
                egui::Label::new(
                    egui::RichText::new(class.role_summary())
                        .size(11.0)
                        .color(egui_colors::TEXT_MUTED),
                )
                .wrap_mode(egui::TextWrapMode::Wrap),
            );

            wire_ui_button_audio(ui, &resp, UiAudioCue::Select);

            if resp.clicked() {
                join_flow.select_class(class, limbo, cgame_state);
            }
            if resp.double_clicked() && join_flow.select_class(class, limbo, cgame_state) {
                join_flow.advance_step(limbo, cgame_state, team_avail);
            }
            if idx + 1 < PlayerClass::ALL.len() {
                ui.add_space(4.0);
            }
        }
    });

    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if et_button(ui, "< BACK", egui::vec2(110.0, FOOTER_BUTTON_HEIGHT)).clicked() {
            join_flow.go_back();
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if et_primary_button(
                ui,
                "NEXT: WEAPON >",
                egui::vec2(160.0, FOOTER_BUTTON_HEIGHT),
            )
            .clicked()
            {
                join_flow.advance_step(limbo, cgame_state, team_avail);
            }
        });
    });
}

/// Step 3: Choose primary and supported secondary weapons.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_step_weapon(
    ui: &mut egui::Ui,
    join_flow: &mut JoinFlowState,
    limbo: &mut LimboViewModel,
    icons: &LimboIcons,
    cgame_state: Option<&CGameState>,
    skills: &[u8],
    team_avail: &TeamJoinAvailability,
) {
    let chosen_team = join_flow.chosen_team.unwrap_or(limbo.selected_team);
    render_selected_team_strip(ui, chosen_team, Some(limbo.selected_class), icons);
    ui.add_space(5.0);

    et_subwindow(ui, "STEP 3 — PRIMARY WEAPON", |ui| {
        let weapons = limbo.primary_weapons();
        let gap = CARD_GRID_GAP;
        let card_w = fixed_grid_card_width(ui.available_width(), WEAPON_GRID_COLS, gap);

        for (row_idx, row_weapons) in weapons.chunks(WEAPON_GRID_COLS).enumerate() {
            if row_idx > 0 {
                ui.add_space(gap);
            }
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for &weapon in row_weapons {
                    let selected = limbo.selected_weapon == weapon;
                    let limit = cgame_state.and_then(|s| weapon_limit(s, limbo, weapon));
                    let disabled = !selected && limit.is_some_and(|l| l.disabled);
                    let badge = limit.as_ref().map(limit_badge).unwrap_or_default();
                    let fill = if selected {
                        egui_colors::ET_BUTTON_PRIMARY
                    } else {
                        egui_colors::ET_BUTTON_BG
                    };
                    let stroke = if selected {
                        egui::Stroke::new(1.5, egui_colors::ACCENT_GOLD)
                    } else {
                        egui::Stroke::new(1.0, egui_colors::ET_BORDER)
                    };

                    let sense = if disabled {
                        egui::Sense::hover()
                    } else {
                        egui::Sense::click()
                    };
                    let (rect, resp) =
                        ui.allocate_exact_size(egui::vec2(card_w, PRIMARY_CARD_HEIGHT), sense);
                    let painter = ui.painter();
                    painter.rect_filled(rect, egui::CornerRadius::ZERO, fill);
                    painter.rect_stroke(
                        rect,
                        egui::CornerRadius::ZERO,
                        if !selected && !disabled && resp.hovered() {
                            egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD)
                        } else {
                            stroke
                        },
                        egui::StrokeKind::Inside,
                    );

                    let inner = rect.shrink2(egui::vec2(8.0, 8.0));
                    let icon_slot =
                        egui::Rect::from_min_size(inner.min, egui::vec2(inner.width(), 34.0));
                    paint_weapon_graphic_in_slot(
                        painter,
                        icon_slot,
                        icons,
                        weapon,
                        egui::vec2(84.0, 30.0),
                        disabled,
                    );

                    let text_rect = egui::Rect::from_min_max(
                        egui::pos2(inner.left(), icon_slot.bottom() + 4.0),
                        inner.max,
                    );
                    let mut card_ui = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(text_rect)
                            .layout(egui::Layout::top_down(egui::Align::Center)),
                    );
                    card_ui.set_clip_rect(rect.intersect(ui.clip_rect()));
                    card_ui.spacing_mut().item_spacing.y = 2.0;
                    if badge.is_empty() && text_rect.width() >= 170.0 {
                        card_ui.add_space(((text_rect.height() - 16.0) * 0.5).max(0.0));
                    }
                    card_ui.add(
                        egui::Label::new(egui::RichText::new(weapon).size(11.5).strong().color(
                            if disabled {
                                egui_colors::TEXT_MUTED
                            } else if selected {
                                egui_colors::ACCENT_GOLD
                            } else {
                                egui_colors::TEXT_PARCHMENT
                            },
                        ))
                        .wrap_mode(egui::TextWrapMode::Wrap),
                    );
                    if !badge.is_empty() {
                        let badge_text = if disabled {
                            format!("FULL ({badge})")
                        } else {
                            badge
                        };
                        card_ui.add(
                            egui::Label::new(
                                egui::RichText::new(badge_text).size(10.0).strong().color(
                                    if disabled {
                                        egui_colors::ACCENT_CRIMSON
                                    } else {
                                        egui_colors::TEXT_MUTED
                                    },
                                ),
                            )
                            .wrap_mode(egui::TextWrapMode::Wrap),
                        );
                    }

                    wire_ui_button_audio(ui, &resp, UiAudioCue::Select);

                    if resp.clicked() {
                        join_flow.select_weapon(weapon, limbo, cgame_state);
                    }
                    if resp.double_clicked() && join_flow.select_weapon(weapon, limbo, cgame_state)
                    {
                        join_flow.advance_step(limbo, cgame_state, team_avail);
                    }
                }
            });
        }
    });

    ui.add_space(5.0);
    et_subwindow(ui, "SECONDARY WEAPON", |ui| {
        let team = cg_team(chosen_team);
        let class = cg_class(limbo.selected_class);
        let primary =
            weapon_number_in_game(limbo, &limbo.selected_weapon).unwrap_or(WeaponId::None);
        let current = limbo_secondary(limbo, team, class, primary, skills);
        let secondaries = secondary_weapons_for(team, class);
        let gap = CARD_GRID_GAP;
        let card_w = fixed_grid_card_width(ui.available_width(), WEAPON_GRID_COLS, gap);

        for (row_idx, row_entries) in secondaries.chunks(WEAPON_GRID_COLS).enumerate() {
            if row_idx > 0 {
                ui.add_space(gap);
            }
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for &entry in row_entries {
                    let weapon = entry.0;
                    let skill_ok = secondary_unlocked(&entry, skills);
                    let same_as_primary = weapon == primary;
                    let unlocked = skill_ok && !same_as_primary;
                    let selected = weapon == current;
                    let name = weapon_def(weapon).name;
                    let fill = if selected {
                        egui_colors::ET_BUTTON_PRIMARY
                    } else {
                        egui_colors::ET_BUTTON_BG
                    };
                    let stroke = if selected {
                        egui::Stroke::new(1.5, egui_colors::ACCENT_GOLD)
                    } else {
                        egui::Stroke::new(1.0, egui_colors::ET_BORDER)
                    };

                    let sense = if unlocked {
                        egui::Sense::click()
                    } else {
                        egui::Sense::hover()
                    };
                    let (rect, resp) =
                        ui.allocate_exact_size(egui::vec2(card_w, SECONDARY_CARD_HEIGHT), sense);
                    let painter = ui.painter();
                    painter.rect_filled(rect, egui::CornerRadius::ZERO, fill);
                    painter.rect_stroke(
                        rect,
                        egui::CornerRadius::ZERO,
                        if unlocked && !selected && resp.hovered() {
                            egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD)
                        } else {
                            stroke
                        },
                        egui::StrokeKind::Inside,
                    );

                    let inner = rect.shrink2(egui::vec2(8.0, 6.0));
                    let icon_slot =
                        egui::Rect::from_min_size(inner.min, egui::vec2(42.0, inner.height()));
                    paint_weapon_graphic_in_slot(
                        painter,
                        icon_slot,
                        icons,
                        name,
                        egui::vec2(40.0, 20.0),
                        !unlocked,
                    );

                    let subtitle = if !skill_ok {
                        Some(format!("Requires {} Lv{}", skill_label(entry.1), entry.2))
                    } else if same_as_primary {
                        Some("Equipped as primary".to_owned())
                    } else {
                        None
                    };
                    let text_rect = egui::Rect::from_min_max(
                        egui::pos2(icon_slot.right() + 6.0, inner.top()),
                        inner.max,
                    );
                    let mut card_ui = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(text_rect)
                            .layout(egui::Layout::top_down(egui::Align::Min)),
                    );
                    card_ui.set_clip_rect(rect.intersect(ui.clip_rect()));
                    card_ui.spacing_mut().item_spacing.y = 2.0;
                    if text_rect.width() >= 130.0 {
                        let block_h = if subtitle.is_some() { 29.0 } else { 15.0 };
                        card_ui.add_space(((text_rect.height() - block_h) * 0.5).max(0.0));
                    }
                    card_ui.add(
                        egui::Label::new(egui::RichText::new(name).size(11.5).strong().color(
                            if !unlocked {
                                egui_colors::TEXT_MUTED
                            } else if selected {
                                egui_colors::ACCENT_GOLD
                            } else {
                                egui_colors::TEXT_PARCHMENT
                            },
                        ))
                        .wrap_mode(egui::TextWrapMode::Wrap),
                    );
                    if let Some(sub) = subtitle {
                        card_ui.add(
                            egui::Label::new(
                                egui::RichText::new(sub)
                                    .size(9.5)
                                    .color(egui_colors::TEXT_MUTED),
                            )
                            .wrap_mode(egui::TextWrapMode::Wrap),
                        );
                    }

                    wire_ui_button_audio(ui, &resp, UiAudioCue::Select);
                    if unlocked && resp.clicked() {
                        join_flow.select_secondary(weapon, limbo);
                    }
                }
            });
        }
    });

    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if et_button(ui, "< BACK", egui::vec2(110.0, FOOTER_BUTTON_HEIGHT)).clicked() {
            join_flow.go_back();
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if et_primary_button(
                ui,
                "NEXT: DEPLOY >",
                egui::vec2(160.0, FOOTER_BUTTON_HEIGHT),
            )
            .clicked()
            {
                join_flow.advance_step(limbo, cgame_state, team_avail);
            }
        });
    });
}

/// Step 4: Summary card + explicit Deploy action, waiting-to-spawn feedback, and rejection
/// recovery. Returns `true` when `LimboActionEvent::ConfirmAndClose` should be emitted.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_step_deploy(
    ui: &mut egui::Ui,
    join_flow: &mut JoinFlowState,
    limbo: &mut LimboViewModel,
    icons: &LimboIcons,
    cgame_state: Option<&CGameState>,
    skills: &[u8],
    team_avail: &TeamJoinAvailability,
    cg_time_ms: i32,
    now_secs: f64,
) -> bool {
    let mut emit_confirm = false;
    let chosen_team = join_flow.chosen_team.unwrap_or(limbo.selected_team);
    let primary = weapon_number_in_game(limbo, &limbo.selected_weapon).unwrap_or(WeaponId::None);
    let secondary_id = limbo_secondary(
        limbo,
        cg_team(chosen_team),
        cg_class(limbo.selected_class),
        primary,
        skills,
    );
    let secondary_name = weapon_def(secondary_id).name;
    let next_wave_secs = cgame_state.map_or(0, |s| {
        local_reinforce_seconds(s, cg_time_ms, cg_team(chosen_team))
    });
    let blocker = deploy_blocker_reason(limbo, chosen_team, cgame_state, team_avail);

    et_subwindow(ui, "STEP 4 — REVIEW & DEPLOY", |ui| {
        let col_gap = 12.0;
        let col_w = fixed_grid_card_width(ui.available_width(), 2, col_gap);

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = col_gap;

            // Left column: TEAM
            let (team_rect, _) =
                ui.allocate_exact_size(egui::vec2(col_w, 36.0), egui::Sense::hover());
            let flag_slot =
                egui::Rect::from_min_size(team_rect.min, egui::vec2(42.0, team_rect.height()));
            paint_team_flag_in_slot(
                ui.painter(),
                flag_slot,
                icons,
                chosen_team,
                egui::vec2(38.0, 26.0),
                team_egui_color(chosen_team),
                false,
            );
            let mut team_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(egui::Rect::from_min_max(
                        egui::pos2(flag_slot.right() + 8.0, team_rect.top()),
                        team_rect.max,
                    ))
                    .layout(egui::Layout::top_down(egui::Align::Min)),
            );
            team_ui.set_clip_rect(team_rect.intersect(ui.clip_rect()));
            team_ui.spacing_mut().item_spacing.y = 1.0;
            team_ui.label(
                egui::RichText::new("TEAM")
                    .size(9.5)
                    .color(egui_colors::TEXT_MUTED),
            );
            team_ui.label(
                egui::RichText::new(chosen_team.label().to_ascii_uppercase())
                    .size(13.5)
                    .strong()
                    .color(team_egui_color(chosen_team)),
            );

            // Right column: CLASS
            let (class_rect, _) =
                ui.allocate_exact_size(egui::vec2(col_w, 36.0), egui::Sense::hover());
            let class_slot =
                egui::Rect::from_min_size(class_rect.min, egui::vec2(32.0, class_rect.height()));
            paint_class_icon_in_slot(
                ui.painter(),
                class_slot,
                icons,
                limbo.selected_class,
                28.0,
                false,
            );
            let mut class_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(egui::Rect::from_min_max(
                        egui::pos2(class_slot.right() + 8.0, class_rect.top()),
                        class_rect.max,
                    ))
                    .layout(egui::Layout::top_down(egui::Align::Min)),
            );
            class_ui.set_clip_rect(class_rect.intersect(ui.clip_rect()));
            class_ui.spacing_mut().item_spacing.y = 1.0;
            class_ui.label(
                egui::RichText::new("CLASS")
                    .size(9.5)
                    .color(egui_colors::TEXT_MUTED),
            );
            class_ui.label(
                egui::RichText::new(limbo.selected_class.label())
                    .size(13.5)
                    .strong()
                    .color(egui_colors::TEXT_PARCHMENT),
            );
        });

        ui.add_space(6.0);
        ui.separator();
        ui.add_space(6.0);

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = col_gap;

            // Left column: PRIMARY WEAPON
            let (pri_rect, _) =
                ui.allocate_exact_size(egui::vec2(col_w, 44.0), egui::Sense::hover());
            let mut pri_hdr = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(egui::Rect::from_min_size(
                        pri_rect.min,
                        egui::vec2(pri_rect.width(), 14.0),
                    ))
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
            );
            pri_hdr.label(
                egui::RichText::new("PRIMARY WEAPON")
                    .size(9.5)
                    .color(egui_colors::TEXT_MUTED),
            );
            let pri_body = egui::Rect::from_min_max(
                egui::pos2(pri_rect.left(), pri_rect.top() + 16.0),
                pri_rect.max,
            );
            let pri_slot =
                egui::Rect::from_min_size(pri_body.min, egui::vec2(60.0, pri_body.height()));
            paint_weapon_graphic_in_slot(
                ui.painter(),
                pri_slot,
                icons,
                &limbo.selected_weapon,
                egui::vec2(56.0, 22.0),
                false,
            );
            let mut pri_text = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(egui::Rect::from_min_max(
                        egui::pos2(pri_slot.right() + 8.0, pri_body.top()),
                        pri_body.max,
                    ))
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
            );
            pri_text.set_clip_rect(pri_rect.intersect(ui.clip_rect()));
            pri_text.add(
                egui::Label::new(
                    egui::RichText::new(&limbo.selected_weapon)
                        .size(12.5)
                        .strong()
                        .color(egui_colors::ACCENT_GOLD),
                )
                .wrap_mode(egui::TextWrapMode::Wrap),
            );

            // Right column: SECONDARY WEAPON
            let (sec_rect, _) =
                ui.allocate_exact_size(egui::vec2(col_w, 44.0), egui::Sense::hover());
            let mut sec_hdr = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(egui::Rect::from_min_size(
                        sec_rect.min,
                        egui::vec2(sec_rect.width(), 14.0),
                    ))
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
            );
            sec_hdr.label(
                egui::RichText::new("SECONDARY WEAPON")
                    .size(9.5)
                    .color(egui_colors::TEXT_MUTED),
            );
            let sec_body = egui::Rect::from_min_max(
                egui::pos2(sec_rect.left(), sec_rect.top() + 16.0),
                sec_rect.max,
            );
            let sec_slot =
                egui::Rect::from_min_size(sec_body.min, egui::vec2(48.0, sec_body.height()));
            paint_weapon_graphic_in_slot(
                ui.painter(),
                sec_slot,
                icons,
                secondary_name,
                egui::vec2(44.0, 18.0),
                false,
            );
            let mut sec_text = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(egui::Rect::from_min_max(
                        egui::pos2(sec_slot.right() + 8.0, sec_body.top()),
                        sec_body.max,
                    ))
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
            );
            sec_text.set_clip_rect(sec_rect.intersect(ui.clip_rect()));
            sec_text.add(
                egui::Label::new(
                    egui::RichText::new(secondary_name)
                        .size(12.0)
                        .color(egui_colors::TEXT_PARCHMENT),
                )
                .wrap_mode(egui::TextWrapMode::Wrap),
            );
        });

        ui.add_space(6.0);
        let wave_hint = if next_wave_secs > 0 {
            format!("Next reinforcement wave in {next_wave_secs}s")
        } else {
            "Ready to deploy on the next available spawn".to_owned()
        };
        ui.label(
            egui::RichText::new(wave_hint)
                .size(11.0)
                .color(egui_colors::TEXT_MUTED),
        );
    });

    if let Some(reason) = &blocker {
        ui.add_space(6.0);
        render_notice_banner(ui, egui_colors::ACCENT_CRIMSON, reason);
    }

    match &join_flow.deploy_status {
        DeployStatus::Ready => {}
        DeployStatus::Submitting {
            requested_team,
            requested_class,
            ..
        } => {
            ui.add_space(6.0);
            render_notice_banner(
                ui,
                egui_colors::ACCENT_GOLD,
                &format!(
                    "Deploying as {} {} — waiting for server confirmation...",
                    requested_team.label(),
                    requested_class.label()
                ),
            );
        }
        DeployStatus::WaitingToSpawn {
            team,
            class,
            reinforce_secs,
        } => {
            ui.add_space(6.0);
            let msg = if *reinforce_secs > 0 {
                format!(
                    "Queued for {} {} — waiting to spawn in {}s.",
                    team.label(),
                    class.label(),
                    reinforce_secs
                )
            } else {
                format!(
                    "Queued for {} {} — waiting for the next spawn wave.",
                    team.label(),
                    class.label()
                )
            };
            render_notice_banner(ui, egui_colors::ACCENT_COMPATIBLE, &msg);
        }
        DeployStatus::Rejected { reason } => {
            ui.add_space(6.0);
            render_notice_banner(
                ui,
                egui_colors::ACCENT_CRIMSON,
                &format!("Deployment rejected: {reason}"),
            );
        }
    }

    ui.add_space(8.0);
    let is_submitting = matches!(join_flow.deploy_status, DeployStatus::Submitting { .. });
    let is_waiting = matches!(join_flow.deploy_status, DeployStatus::WaitingToSpawn { .. });
    let is_rejected = matches!(join_flow.deploy_status, DeployStatus::Rejected { .. });

    ui.horizontal(|ui| {
        if et_button(ui, "< BACK", egui::vec2(110.0, FOOTER_BUTTON_HEIGHT)).clicked() {
            join_flow.go_back();
        }
        if is_rejected
            && et_button(ui, "CHANGE TEAM", egui::vec2(126.0, FOOTER_BUTTON_HEIGHT)).clicked()
        {
            join_flow.go_to_step(JoinStep::Team);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if is_waiting {
                if et_primary_button(ui, "CLOSE & WATCH", egui::vec2(150.0, FOOTER_BUTTON_HEIGHT))
                    .clicked()
                {
                    join_flow.close();
                }
            } else {
                let can_deploy = !is_submitting && blocker.is_none();
                let deploy_label = if is_submitting {
                    "DEPLOYING..."
                } else {
                    "DEPLOY"
                };
                ui.add_enabled_ui(can_deploy, |ui| {
                    if et_primary_button(ui, deploy_label, egui::vec2(150.0, FOOTER_BUTTON_HEIGHT))
                        .clicked()
                        && join_flow.begin_deploy(limbo, cgame_state, team_avail, now_secs)
                    {
                        emit_confirm = true;
                    }
                });
            }
        });
    });

    emit_confirm
}

pub(super) fn render_selected_team_strip(
    ui: &mut egui::Ui,
    team: Team,
    class: Option<PlayerClass>,
    icons: &LimboIcons,
) {
    egui::Frame::new()
        .fill(egui_colors::ET_TAB_BG)
        .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::symmetric(8, 4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_min_height(20.0);
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("SELECTED:")
                        .size(10.5)
                        .color(egui_colors::TEXT_MUTED),
                );
                if let Some((tex, nat)) = icons.team_flag(team) {
                    let sz = fit_image_size(nat, egui::vec2(24.0, 16.0));
                    ui.add(egui::Image::new(egui::load::SizedTexture::new(tex, sz)));
                }
                ui.label(
                    egui::RichText::new(team.label().to_ascii_uppercase())
                        .size(11.5)
                        .strong()
                        .color(team_egui_color(team)),
                );
                if let Some(c) = class {
                    ui.label(egui::RichText::new("•").color(egui_colors::ET_BORDER));
                    if let Some((tex, _)) = icons.class_icon(c) {
                        ui.add(egui::Image::new(egui::load::SizedTexture::new(
                            tex,
                            egui::vec2(18.0, 18.0),
                        )));
                    } else {
                        ui.label(
                            egui::RichText::new(class_fallback_badge(c))
                                .monospace()
                                .size(11.0)
                                .strong()
                                .color(egui_colors::ACCENT_GOLD),
                        );
                    }
                    ui.label(
                        egui::RichText::new(c.label())
                            .size(11.5)
                            .strong()
                            .color(egui_colors::TEXT_PARCHMENT),
                    );
                }
            });
        });
}

fn paint_team_flag_in_slot(
    painter: &egui::Painter,
    slot: egui::Rect,
    icons: &LimboIcons,
    team: Team,
    max_size: egui::Vec2,
    accent: egui::Color32,
    muted: bool,
) {
    let full_uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    if let Some((tex, nat)) = icons.team_flag(team) {
        let sz = fit_image_size(nat, max_size);
        let img_rect = egui::Rect::from_center_size(slot.center(), sz);
        let tint = if muted {
            egui::Color32::from_rgba_unmultiplied(170, 170, 170, 150)
        } else {
            egui::Color32::WHITE
        };
        painter.image(tex, img_rect, full_uv, tint);
    } else {
        let fallback = match team {
            Team::Allies => "[ ALLIES ]",
            Team::Axis => "[ AXIS ]",
            Team::Spectator => "[ OBSERVER ]",
        };
        let font_size = if max_size.x < 48.0 { 9.5 } else { 13.0 };
        painter.text(
            slot.center(),
            egui::Align2::CENTER_CENTER,
            fallback,
            egui::FontId::monospace(font_size),
            if muted {
                egui_colors::TEXT_MUTED
            } else {
                accent
            },
        );
    }
}

fn paint_class_icon_in_slot(
    painter: &egui::Painter,
    slot: egui::Rect,
    icons: &LimboIcons,
    class: PlayerClass,
    size: f32,
    muted: bool,
) {
    let full_uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    if let Some((tex, _)) = icons.class_icon(class) {
        let img_rect = egui::Rect::from_center_size(slot.center(), egui::vec2(size, size));
        let tint = if muted {
            egui::Color32::from_rgba_unmultiplied(170, 170, 170, 150)
        } else {
            egui::Color32::WHITE
        };
        painter.image(tex, img_rect, full_uv, tint);
    } else {
        painter.text(
            slot.center(),
            egui::Align2::CENTER_CENTER,
            class_fallback_badge(class),
            egui::FontId::monospace(13.0),
            if muted {
                egui_colors::TEXT_MUTED
            } else {
                egui_colors::ACCENT_GOLD
            },
        );
    }
}

fn paint_weapon_graphic_in_slot(
    painter: &egui::Painter,
    slot: egui::Rect,
    icons: &LimboIcons,
    weapon_name: &str,
    max_size: egui::Vec2,
    muted: bool,
) {
    let full_uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    if let Some((tex, nat)) = icons.weapon_icon(weapon_name) {
        let sz = fit_image_size(nat, max_size);
        let img_rect = egui::Rect::from_center_size(slot.center(), sz);
        let tint = if muted {
            egui::Color32::from_rgba_unmultiplied(180, 180, 180, 150)
        } else {
            egui::Color32::WHITE
        };
        painter.image(tex, img_rect, full_uv, tint);
    } else {
        let tag_size = egui::vec2(slot.width().min(54.0), slot.height().min(20.0));
        let tag_rect = egui::Rect::from_center_size(slot.center(), tag_size);
        painter.rect_filled(tag_rect, egui::CornerRadius::ZERO, egui_colors::BG_DARK);
        painter.rect_stroke(
            tag_rect,
            egui::CornerRadius::ZERO,
            egui::Stroke::new(1.0, egui_colors::ET_BORDER),
            egui::StrokeKind::Inside,
        );
        painter.text(
            tag_rect.center(),
            egui::Align2::CENTER_CENTER,
            weapon_fallback_tag(weapon_name),
            egui::FontId::monospace(10.0),
            if muted {
                egui_colors::TEXT_MUTED
            } else {
                egui_colors::ACCENT_GOLD
            },
        );
    }
}

pub(super) fn render_notice_banner(ui: &mut egui::Ui, accent: egui::Color32, message: &str) {
    egui::Frame::new()
        .fill(egui_colors::BG_ELEVATED)
        .stroke(egui::Stroke::new(1.0, accent))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(
                egui::Label::new(
                    egui::RichText::new(message)
                        .size(11.5)
                        .strong()
                        .color(accent),
                )
                .wrap_mode(egui::TextWrapMode::Wrap),
            );
        });
}

#[must_use]
fn weapon_fallback_tag(weapon_name: &str) -> String {
    let initials: String = weapon_name
        .split_whitespace()
        .filter_map(|word| word.chars().next())
        .take(4)
        .collect();
    if initials.is_empty() {
        "WPN".to_owned()
    } else {
        initials.to_ascii_uppercase()
    }
}

#[must_use]
fn player_count_label(count: usize) -> String {
    if count == 1 {
        "1 player".to_owned()
    } else {
        format!("{count} players")
    }
}

#[must_use]
fn spectator_count_label(count: usize) -> String {
    if count == 1 {
        "1 spectator".to_owned()
    } else {
        format!("{count} spectators")
    }
}

#[must_use]
const fn skill_label(skill: SkillCategory) -> &'static str {
    match skill {
        SkillCategory::BattleSense => "Battle Sense",
        SkillCategory::ExplosivesAndConstruction => "Engineering",
        SkillCategory::FirstAid => "First Aid",
        SkillCategory::Signals => "Signals",
        SkillCategory::LightWeapons => "Light Weapons",
        SkillCategory::HeavyWeapons => "Heavy Weapons",
        SkillCategory::MilitaryIntelligence => "Covert Ops",
    }
}
