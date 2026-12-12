//! Debriefing Stats page: per-player stats card and clickable player table.

use super::*;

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
