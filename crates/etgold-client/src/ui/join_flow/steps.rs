//! The four join-flow steps: team, class, weapon and deploy.

use super::*;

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

    et_subwindow(ui, &tr("STEP 1 — CHOOSE YOUR TEAM"), |ui| {
        ui.label(
            egui::RichText::new(tr(
                "Select a team to choose your class and loadout, or spectate the match.",
            ))
            .size(11.5)
            .color(egui_colors::TEXT_PARCHMENT),
        );
        if avail.teams_locked {
            ui.add_space(4.0);
            render_notice_banner(
                ui,
                egui_colors::ACCENT_GOLD,
                &tr(
                    "Team lock is active on this server — locked teams may require a referee \
                     invite.",
                ),
            );
        }
        if let Some(reason) = &join_flow.last_rejection {
            ui.add_space(4.0);
            render_notice_banner(
                ui,
                egui_colors::ACCENT_CRIMSON,
                &tr_fmt("Previous deployment rejected: %s", &[reason]),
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
                    tr_noop("Join Allied Forces"),
                ),
                (
                    Team::Axis,
                    egui_colors::ACCENT_CRIMSON,
                    tr_noop("Join Axis Forces"),
                ),
                (
                    Team::Spectator,
                    egui_colors::ACCENT_GOLD,
                    tr_noop("Watch the match first"),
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
                    egui::RichText::new(tr(team.label()).to_uppercase())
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
                        Some(cap) => {
                            tr_fmt("%s / %s players", &[&s.count.to_string(), &cap.to_string()])
                        }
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
                            egui::RichText::new(tr(subtitle))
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
            let next_label = tr_fmt("CONTINUE AS %s >", &[&tr(team.label()).to_uppercase()]);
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

    et_subwindow(ui, &tr("STEP 2 — CHOOSE YOUR CLASS"), |ui| {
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
                    egui::RichText::new(tr(class.label()))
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
                        tr_fmt("FULL (%s)", &[&badge])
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
                    egui::RichText::new(tr(class.role_summary()))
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
        if et_button(ui, &tr("< BACK"), egui::vec2(110.0, FOOTER_BUTTON_HEIGHT)).clicked() {
            join_flow.go_back();
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if et_primary_button(
                ui,
                &tr("NEXT: WEAPON >"),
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

    et_subwindow(ui, &tr("STEP 3 — PRIMARY WEAPON"), |ui| {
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
                            tr_fmt("FULL (%s)", &[&badge])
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
    et_subwindow(ui, &tr("SECONDARY WEAPON"), |ui| {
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
                        Some(tr_fmt(
                            "Requires %s Lv%s",
                            &[&tr(skill_label(entry.1)), &entry.2.to_string()],
                        ))
                    } else if same_as_primary {
                        Some(tr("Equipped as primary"))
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
        if et_button(ui, &tr("< BACK"), egui::vec2(110.0, FOOTER_BUTTON_HEIGHT)).clicked() {
            join_flow.go_back();
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if et_primary_button(
                ui,
                &tr("NEXT: DEPLOY >"),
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
    interrupted: bool,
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

    et_subwindow(ui, &tr("STEP 4 — REVIEW & DEPLOY"), |ui| {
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
                egui::RichText::new(tr("TEAM"))
                    .size(9.5)
                    .color(egui_colors::TEXT_MUTED),
            );
            team_ui.label(
                egui::RichText::new(tr(chosen_team.label()).to_uppercase())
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
                egui::RichText::new(tr("CLASS"))
                    .size(9.5)
                    .color(egui_colors::TEXT_MUTED),
            );
            class_ui.label(
                egui::RichText::new(tr(limbo.selected_class.label()))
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
                egui::RichText::new(tr("PRIMARY WEAPON"))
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
                egui::RichText::new(tr("SECONDARY WEAPON"))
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
            tr_fmt(
                "Next reinforcement wave in %ss",
                &[&next_wave_secs.to_string()],
            )
        } else {
            tr("Ready to deploy on the next available spawn")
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

    if interrupted {
        ui.add_space(6.0);
        render_notice_banner(
            ui,
            egui_colors::ACCENT_GOLD,
            &tr("Connection interrupted — waiting for the server to respond..."),
        );
    } else {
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
                    &tr_fmt(
                        "Deploying as %s %s — waiting for server confirmation...",
                        &[&tr(requested_team.label()), &tr(requested_class.label())],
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
                    tr_fmt(
                        "Queued for %s %s — waiting to spawn in %ss.",
                        &[
                            &tr(team.label()),
                            &tr(class.label()),
                            &reinforce_secs.to_string(),
                        ],
                    )
                } else {
                    tr_fmt(
                        "Queued for %s %s — waiting for the next spawn wave.",
                        &[&tr(team.label()), &tr(class.label())],
                    )
                };
                render_notice_banner(ui, egui_colors::ACCENT_COMPATIBLE, &msg);
            }
            DeployStatus::Rejected { reason } => {
                ui.add_space(6.0);
                render_notice_banner(
                    ui,
                    egui_colors::ACCENT_CRIMSON,
                    &tr_fmt("Deployment rejected: %s", &[reason]),
                );
            }
        }
    }

    ui.add_space(8.0);
    let is_submitting = matches!(join_flow.deploy_status, DeployStatus::Submitting { .. });
    let is_waiting = matches!(join_flow.deploy_status, DeployStatus::WaitingToSpawn { .. });
    let is_rejected = matches!(join_flow.deploy_status, DeployStatus::Rejected { .. });

    ui.horizontal(|ui| {
        if et_button(ui, &tr("< BACK"), egui::vec2(110.0, FOOTER_BUTTON_HEIGHT)).clicked() {
            join_flow.go_back();
        }
        if is_rejected
            && !interrupted
            && et_button(
                ui,
                &tr("CHANGE TEAM"),
                egui::vec2(126.0, FOOTER_BUTTON_HEIGHT),
            )
            .clicked()
        {
            join_flow.go_to_step(JoinStep::Team);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if is_waiting {
                if et_primary_button(
                    ui,
                    &tr("CLOSE & WATCH"),
                    egui::vec2(150.0, FOOTER_BUTTON_HEIGHT),
                )
                .clicked()
                {
                    join_flow.close();
                }
            } else {
                let can_deploy = !interrupted && !is_submitting && blocker.is_none();
                let deploy_label = if is_submitting {
                    tr("DEPLOYING...")
                } else {
                    tr("DEPLOY")
                };
                ui.add_enabled_ui(can_deploy, |ui| {
                    if et_primary_button(ui, &deploy_label, egui::vec2(150.0, FOOTER_BUTTON_HEIGHT))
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
