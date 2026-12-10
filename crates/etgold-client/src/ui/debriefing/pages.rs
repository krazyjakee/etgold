//! Debriefing pages: scoreboard, awards, mission and per-player stats.

use super::*;

pub(super) fn debrief_rating_enabled(state: &CGameState, db: &DebriefingState) -> bool {
    state.skill_rating.is_enabled() || db.skill_rating_enabled()
}

/// Resolves `(rating, delta)` for `client` in debriefing: prefers `imsr` data (from `db` or
/// `state.skill_rating`), falling back to the live scoreboard `sra` / `sr` rating before `imsr`
/// arrives.
#[must_use]
pub(super) fn debrief_client_rating(
    state: &CGameState,
    db: &DebriefingState,
    client: i32,
) -> (Option<f32>, Option<f32>) {
    if !debrief_rating_enabled(state, db) {
        return (None, None);
    }
    if let Some((r, d)) = db
        .skill_ratings
        .get(&client)
        .copied()
        .or_else(|| state.skill_rating.debrief_rating(client))
    {
        return (Some(r), Some(d));
    }
    (state.skill_rating.client_rating(client), None)
}

/// Panel 0 (`dbMode == 0`): full-width classic W:ET Axis vs Allies intermission scoreboard.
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

    let show_rating = debrief_rating_enabled(state, db);
    let territory_summary = state.territory.is_active().then(|| {
        territory_debrief_summary(state.territory.map_overlay_ref(), state.match_info.winner)
    });
    let (axis_score, allies_score) = if let Some(ref t) = territory_summary {
        (t.axis_score as i32, t.allies_score as i32)
    } else {
        (state.team_scores[0], state.team_scores[1])
    };
    let mut inspected_client: Option<i32> = None;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = COL_GAP;
        for (team, list, col_w, score) in [
            (CgTeam::Axis, &axis, half_w, axis_score),
            (CgTeam::Allies, &allies, right_w, allies_score),
        ] {
            let tname = if team == CgTeam::Axis {
                tr("AXIS")
            } else {
                tr("ALLIES")
            };
            let players_lbl = tr_n("%s PLAYER", "%s PLAYERS", list.len());
            let mut hdr_title = tr_fmt(
                "%s  —  %s  •  SCORE %s",
                &[&tname, &players_lbl, &score.to_string()],
            );
            if let Some(ref t) = territory_summary {
                let owned = if team == CgTeam::Axis {
                    t.axis_sectors
                } else {
                    t.allies_sectors
                };
                hdr_title.push_str(&format!("  •  SECTORS {owned}/{}", t.total_sectors));
                if t.mode == TerritoryPreset::Conquest {
                    let tickets = if team == CgTeam::Axis {
                        t.axis_tickets
                    } else {
                        t.allies_tickets
                    };
                    hdr_title.push_str(&format!("  •  TICKETS {tickets}"));
                }
            }
            if show_rating {
                let prob = state.skill_rating.team_win_prob(team).unwrap_or(0.0);
                hdr_title.push_str(&format!("  •  WIN {prob:.1}%"));
            }
            db_panel_window(ui, &hdr_title, egui::vec2(col_w, teams_h), |ui, body_h| {
                if let Some(cid) =
                    render_scoreboard_team_table(ui, team, list, state, db, icons, body_h)
                {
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
        et_box_frame(
            egui::Color32::from_rgba_premultiplied(8, 10, 9, 196),
            egui_colors::ET_BORDER,
            egui::Margin::symmetric(8, 4),
        )
        .show(ui, |ui| {
            ui.set_width((width - 18.0).max(200.0));
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    egui::RichText::new(tr_fmt("SPECTATORS (%s):", &[&specs.len().to_string()]))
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

pub(super) fn render_scoreboard_team_table(
    ui: &mut egui::Ui,
    team: CgTeam,
    players: &[&etgold_cgame::PlayerInfo],
    state: &CGameState,
    db: &DebriefingState,
    icons: &DebriefIcons,
    body_h: f32,
) -> Option<i32> {
    let local_client = state.local_client_num;
    let show_rating = debrief_rating_enabled(state, db);
    let avail_w = ui.available_width().max(260.0);
    let inner_w = (avail_w - 8.0).max(240.0);
    const SP: f32 = 4.0;
    const RNK_W: f32 = 28.0;
    const CLS_W: f32 = 20.0;
    const XP_W: f32 = 42.0;
    const SR_W: f32 = 40.0;
    const DELTA_W: f32 = 42.0;
    const K_W: f32 = 26.0;
    const D_W: f32 = 26.0;
    const KD_RATIO_W: f32 = 38.0;
    const PING_W: f32 = 34.0;
    let extra_w = if show_rating { SR_W + DELTA_W } else { 0.0 };
    let num_cols = if show_rating { 10 } else { 8 };
    let cols_w = RNK_W + CLS_W + XP_W + extra_w + K_W + D_W + KD_RATIO_W + PING_W;
    let name_w = (inner_w - cols_w - SP * (num_cols - 1) as f32).max(68.0);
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
                .num_columns(num_cols)
                .striped(true)
                .min_col_width(16.0)
                .spacing([SP, 3.0])
                .show(ui, |ui| {
                    hdr(ui, RNK_W, "RNK");
                    hdr(ui, name_w, &tr("NAME"));
                    hdr(ui, CLS_W, "CLS");
                    hdr(ui, XP_W, "XP");
                    if show_rating {
                        hdr(ui, SR_W, "SR");
                        hdr(ui, DELTA_W, "+/-");
                    }
                    hdr(ui, K_W, "K");
                    hdr(ui, D_W, "D");
                    hdr(ui, KD_RATIO_W, "K/D");
                    hdr(ui, PING_W, &tr("PING"));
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
                        if show_rating {
                            let (rating, delta) = debrief_client_rating(state, db, p.client_num);
                            let (delta_text, delta_color) = format_skill_rating_delta(delta);
                            fixed_cell(ui, SR_W, 17.0, |ui| {
                                ui.label(
                                    egui::RichText::new(format_skill_rating(rating))
                                        .monospace()
                                        .size(10.5)
                                        .color(egui_colors::TEXT_PARCHMENT),
                                );
                            });
                            fixed_cell(ui, DELTA_W, 17.0, |ui| {
                                ui.label(
                                    egui::RichText::new(delta_text)
                                        .monospace()
                                        .size(10.5)
                                        .color(delta_color),
                                );
                            });
                        }
                        let (kills, deaths) = db
                            .kills
                            .get(&p.client_num)
                            .map_or((p.kills, p.deaths), |kd| (kd.kills, kd.deaths));
                        fixed_cell(ui, K_W, 17.0, |ui| {
                            ui.label(
                                egui::RichText::new(kills.to_string())
                                    .monospace()
                                    .size(10.5),
                            );
                        });
                        fixed_cell(ui, D_W, 17.0, |ui| {
                            ui.label(
                                egui::RichText::new(deaths.to_string())
                                    .monospace()
                                    .size(10.5),
                            );
                        });
                        fixed_cell(ui, KD_RATIO_W, 17.0, |ui| {
                            ui.label(
                                egui::RichText::new(format_kd_ratio(kills, deaths))
                                    .monospace()
                                    .size(10.5)
                                    .color(kd_ratio_color(kills, deaths)),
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
            tr("CAMPAIGN")
        } else {
            tr("MISSION")
        };
        db_panel_window(
            ui,
            &mission_title,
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
                &tr("ROLL OF HONOR"),
                egui::vec2(right_w, awards_h),
                |ui, body_h| {
                    awards_panel(ui, state, db, icons, body_h);
                },
            );
            if show_team_xp {
                db_panel_window(
                    ui,
                    &tr("MISSION STATS"),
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
pub(super) fn render_mission_panel(
    ui: &mut egui::Ui,
    state: &CGameState,
    db: &DebriefingState,
    icons: &DebriefIcons,
    preview_levelshot: Option<(egui::TextureId, egui::Vec2)>,
    body_h: f32,
) {
    let avail_w = ui.available_width().max(180.0);
    let territory_summary = state.territory.is_active().then(|| {
        territory_debrief_summary(state.territory.map_overlay_ref(), state.match_info.winner)
    });
    let winner = territory_summary
        .as_ref()
        .map_or(state.match_info.winner, |t| t.winner);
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
                    et_box_frame(egui_colors::BG_DARK, accent, egui::Margin::same(2)).show(
                        ui,
                        |ui| {
                            let _ = draw_icon(ui, flag_tex, egui::vec2(avail_w - 24.0, 120.0));
                        },
                    );
                    ui.add_space(4.0);
                }
                let used_wordmark = winner.is_some_and(|t| {
                    if let (Some(team_tex), Some(win_tex)) = (icons.win_text(t), icons.text_win) {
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
            if let Some(ref t) = territory_summary {
                ui.add_space(6.0);
                et_parchment_frame().show(ui, |ui| {
                    ui.set_width((avail_w - 22.0).max(140.0));
                    ui.label(
                        egui::RichText::new(&t.headline)
                            .monospace()
                            .size(10.5)
                            .strong()
                            .color(egui::Color32::from_rgb(0x6b, 0x20, 0x16)),
                    );
                    ui.label(
                        egui::RichText::new(format!(
                            "MODE: {}  •  SCORE: {} – {}",
                            t.mode_label, t.axis_score, t.allies_score
                        ))
                        .monospace()
                        .size(10.0)
                        .color(egui_colors::ET_PARCHMENT_MUTED),
                    );
                    ui.label(
                        egui::RichText::new(format!(
                            "SECTORS: AXIS {}/{}  |  ALLIES {}/{}",
                            t.axis_sectors, t.total_sectors, t.allies_sectors, t.total_sectors
                        ))
                        .monospace()
                        .size(10.5)
                        .strong()
                        .color(egui_colors::ET_PARCHMENT_TEXT),
                    );
                    if t.mode == TerritoryPreset::Conquest {
                        ui.label(
                            egui::RichText::new(format!(
                                "TICKETS: AXIS {}  |  ALLIES {}",
                                t.axis_tickets, t.allies_tickets
                            ))
                            .monospace()
                            .size(10.5)
                            .strong()
                            .color(egui_colors::ET_PARCHMENT_TEXT),
                        );
                    }
                });
            }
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
            &tr("PLAYER STATS"),
            egui::vec2(left_w, height),
            |ui, body_h| {
                render_player_stats_card(ui, state, db, icons, body_h);
            },
        );
        db_panel_window(
            ui,
            &tr("PLAYERS"),
            egui::vec2(right_w, height),
            |ui, body_h| {
                player_list(ui, state, db, icons, body_h, sends);
            },
        );
    });
}

/// Left column of `STATS` (`debriefPlayerInfoWindow`): player summary, 7 skills, hit regions, and
/// `Weapon Stats` table (`Name | Shots | Hits | Kills | Acc`).
pub(super) fn render_player_stats_card(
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
                    egui::RichText::new(tr("Select a player to inspect stats."))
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
                    row(ui, &tr("Rank:"), rank_title(p.team, p.rank).to_owned());
                    row(ui, &tr("Time:"), time_str);
                    row(ui, "XP:", p.score.to_string());
                    let (kills, deaths) = db
                        .kills
                        .get(&p.client_num)
                        .map_or((p.kills, p.deaths), |kd| (kd.kills, kd.deaths));
                    row(
                        ui,
                        "K / D (K/D):",
                        format!("{kills} / {deaths} ({})", format_kd_ratio(kills, deaths)),
                    );
                    if debrief_rating_enabled(state, db) {
                        let (rating, delta) = debrief_client_rating(state, db, p.client_num);
                        let (delta_text, delta_color) = format_skill_rating_delta(delta);
                        ui.label(
                            egui::RichText::new("SR:")
                                .size(10.5)
                                .color(egui_colors::TEXT_MUTED),
                        );
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            ui.label(
                                egui::RichText::new(format_skill_rating(rating))
                                    .size(10.5)
                                    .monospace()
                                    .color(egui_colors::TEXT_PARCHMENT),
                            );
                            ui.label(
                                egui::RichText::new(delta_text)
                                    .size(10.5)
                                    .monospace()
                                    .color(delta_color),
                            );
                        });
                        ui.end_row();
                    }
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
pub(super) fn player_list(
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

    let show_rating = debrief_rating_enabled(state, db);
    const COL_SPACING_X: f32 = 4.0;
    const RNK_W: f32 = 24.0;
    const TIME_W: f32 = 38.0;
    const STAT_W: f32 = 22.0;
    const KD_RATIO_W: f32 = 34.0;
    const XP_W: f32 = 38.0;
    const SR_W: f32 = 40.0;
    const DELTA_W: f32 = 42.0;
    const FIXED_SUM: f32 = RNK_W + TIME_W + STAT_W * 7.0 + KD_RATIO_W + XP_W;
    let fixed_sum = FIXED_SUM + if show_rating { SR_W + DELTA_W } else { 0.0 };
    let num_cols = if show_rating { 14 } else { 12 };
    let player_w = (inner_w - fixed_sum - COL_SPACING_X * (num_cols - 1) as f32).max(72.0);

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
                .num_columns(num_cols)
                .striped(true)
                .min_col_width(16.0)
                .spacing([COL_SPACING_X, 3.0])
                .show(ui, |ui| {
                    hdr(ui, RNK_W, "RNK");
                    hdr(ui, player_w, "NAME");
                    hdr(ui, TIME_W, "TIME");
                    hdr(ui, STAT_W, "K");
                    hdr(ui, STAT_W, "D");
                    hdr(ui, KD_RATIO_W, "K/D");
                    hdr(ui, STAT_W, "A");
                    hdr(ui, STAT_W, "G");
                    hdr(ui, STAT_W, "SK");
                    hdr(ui, STAT_W, "TK");
                    hdr(ui, STAT_W, "TG");
                    hdr(ui, XP_W, "XP");
                    if show_rating {
                        hdr(ui, SR_W, "SR");
                        hdr(ui, DELTA_W, "+/-");
                    }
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
                        let kd = db.kills.get(&p.client_num).copied().unwrap_or(KillStats {
                            kills: p.kills,
                            deaths: p.deaths,
                            ..KillStats::default()
                        });
                        for val in [kd.kills, kd.deaths] {
                            fixed_cell(ui, STAT_W, 16.0, |ui| {
                                ui.label(
                                    egui::RichText::new(val.to_string()).monospace().size(10.5),
                                );
                            });
                        }
                        fixed_cell(ui, KD_RATIO_W, 16.0, |ui| {
                            ui.label(
                                egui::RichText::new(format_kd_ratio(kd.kills, kd.deaths))
                                    .monospace()
                                    .size(10.5)
                                    .color(kd_ratio_color(kd.kills, kd.deaths)),
                            );
                        });
                        for val in [
                            kd.assists,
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
                        if show_rating {
                            let (rating, delta) = debrief_client_rating(state, db, p.client_num);
                            let (delta_text, delta_color) = format_skill_rating_delta(delta);
                            fixed_cell(ui, SR_W, 16.0, |ui| {
                                ui.label(
                                    egui::RichText::new(format_skill_rating(rating))
                                        .monospace()
                                        .size(10.5)
                                        .color(egui_colors::TEXT_PARCHMENT),
                                );
                            });
                            fixed_cell(ui, DELTA_W, 16.0, |ui| {
                                ui.label(
                                    egui::RichText::new(delta_text)
                                        .monospace()
                                        .size(10.5)
                                        .color(delta_color),
                                );
                            });
                        }
                        ui.end_row();
                    }
                });
        });
}

pub(super) fn awards_panel(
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
