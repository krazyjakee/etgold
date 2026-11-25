//! Match Scoreboard (`Tab`) and end-of-round awards (Issues #32, #46, #97).
//!
//! Layout follows the classic W:ET scoreboard: two Axis / Allies header cards with the stock
//! faction flags (`gfx/limbo/flag_*`) and class icons (`gfx/limbo/ic_*`) loaded from the VFS.
//! While connected, rows come straight from the cgame `sc0` / `sc1` scores (`CG_DrawPlayer_*`
//! columns: fireteam, rank, XP, time, lives, ping / BOT, ready); offline the
//! [`ScoreboardViewModel`] is shown. At intermission the `CS_ENDGAME_STATS` awards from the
//! [`crate::ui::debriefing`] are listed. The fireteam overlay lives in [`crate::ui::fireteam`].

use std::collections::BTreeMap;

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use etgold_cgame::{CGameState, FireteamInfo, Team as CgTeam, rank_title};

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::viewmodels::ui_class;
use crate::ui::debriefing::{DebriefingState, parse_endgame_awards, select_awards};
use crate::ui::fireteam::FireteamTable;
use crate::ui::state::{PlayerClass, ScoreboardViewModel, Team, UiOverlays, UiScreen};
use crate::ui::theme::{
    egui_colors, et_ingame_frame, et_subwindow, et_subwindow_frame, et_titlebar,
    label_quake_colored,
};
use crate::ui::vfs_assets::{
    UiVfsImages, class_icon_path, egui_texture, rank_icon_path, team_flag_path,
};

/// One scoreboard row (`score_t` + `clientInfo_t`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScoreRow {
    /// Client slot.
    pub client: i32,
    /// Name (color codes).
    pub name: String,
    /// Team.
    pub team: CgTeam,
    /// Class.
    pub class: PlayerClass,
    /// Rank index.
    pub rank: u8,
    /// Fireteam initial (teammates only).
    pub fireteam: Option<char>,
    /// XP / score.
    pub xp: i32,
    /// Minutes played.
    pub time_min: i32,
    /// Lives left (`None` = unlimited, shown as `-`).
    pub lives: Option<i32>,
    /// Ping text (`BOT`, `CONN` or milliseconds).
    pub ping: String,
    /// Ping in ms for colouring (`0` for bots).
    pub ping_ms: i32,
    /// Ready (`scoreflags & 1`, warmup only).
    pub ready: bool,
    /// In limbo / dead (`respawnsLeft == -2`).
    pub dead: bool,
}

/// Builds the rows in server score order (`cg.scores`), appending players the last `sc0` /
/// `sc1` did not cover. Fireteam initials are shown for the viewer's team only.
#[must_use]
pub fn build_score_rows(
    state: &CGameState,
    fireteams: &BTreeMap<u8, FireteamInfo>,
) -> Vec<ScoreRow> {
    let viewer_team = state.local_player().map_or(CgTeam::Spectator, |p| p.team);
    let mut seen = Vec::new();
    let mut rows = Vec::new();
    let push = |rows: &mut Vec<ScoreRow>, client: i32, score: Option<&etgold_cgame::ScoreEntry>| {
        let Some(p) = state.players.get(&client) else {
            return;
        };
        let fireteam = (viewer_team == CgTeam::Spectator || p.team == viewer_team)
            .then(|| fireteams.values().find(|f| f.members.contains(&client)))
            .flatten()
            .and_then(|f| f.name.chars().next());
        let (ping, ping_ms) = match score {
            Some(s) if s.score_flags & 2 != 0 => ("BOT".to_owned(), 0),
            Some(s) if s.ping < 0 => ("CONN".to_owned(), 0),
            Some(s) => (s.ping.to_string(), s.ping),
            None => (p.ping.max(0).to_string(), p.ping.max(0)),
        };
        rows.push(ScoreRow {
            client,
            name: p.name.clone(),
            team: p.team,
            class: ui_class(p.class),
            rank: p.rank,
            fireteam,
            xp: score.map_or(p.score, |s| s.score),
            time_min: score.map_or(0, |s| s.time_min),
            lives: score.and_then(|s| (s.respawns_left >= 0).then_some(s.respawns_left)),
            ping,
            ping_ms,
            ready: score.is_some_and(|s| s.score_flags & 1 != 0),
            dead: score.is_some_and(|s| s.respawns_left == -2),
        });
    };
    for s in &state.scores {
        if !seen.contains(&s.client_num) {
            seen.push(s.client_num);
            push(&mut rows, s.client_num, Some(s));
        }
    }
    for p in state.scoreboard_sorted() {
        if !seen.contains(&p.client_num) {
            push(&mut rows, p.client_num, None);
        }
    }
    rows
}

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

/// Scales a texture of `natural` pixel dimensions to fit inside `max_box` while preserving its
/// exact natural aspect ratio (e.g. 2:1 `flag_axis` / `flag_allied` -> 44x22).
#[must_use]
pub fn fit_scoreboard_icon_size(natural: egui::Vec2, max_box: egui::Vec2) -> egui::Vec2 {
    if !natural.x.is_finite() || !natural.y.is_finite() || natural.x <= 0.0 || natural.y <= 0.0 {
        return max_box;
    }
    let scale = (max_box.x / natural.x).min(max_box.y / natural.y);
    egui::vec2(natural.x * scale, natural.y * scale)
}

fn icon(
    ui: &mut egui::Ui,
    tex: (egui::TextureId, egui::Vec2),
    max_box: egui::Vec2,
) -> egui::Response {
    let size = fit_scoreboard_icon_size(tex.1, max_box);
    ui.add(egui::Image::new(egui::load::SizedTexture::new(tex.0, size)))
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
    mut icons_cache: Local<Option<SbIcons>>,
) {
    // Re-register only when the VFS art changes (checked before the early-out so a remount
    // while the scoreboard is closed is not missed).
    if ui_images.is_changed() {
        *icons_cache = None;
    }
    if *screen.get() != UiScreen::InGame || !overlays.show_scoreboard {
        return;
    }
    let state = &session.cgame.state;
    let rows: Vec<ScoreRow> = if frame.active {
        build_score_rows(state, &fireteams.fireteams(state))
    } else {
        offline_rows(&scoreboard)
    };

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
    let awards = if frame.active && debriefing.intermission {
        select_awards(&parse_endgame_awards(&debriefing.endgame), state)
            .into_iter()
            .map(|a| (a.title.to_owned(), a.winner, a.detail))
            .collect()
    } else if scoreboard.show_end_round_awards {
        scoreboard
            .awards
            .iter()
            .map(|a| (a.title.clone(), a.winner.clone(), a.detail.clone()))
            .collect()
    } else {
        Vec::new()
    };
    let (axis_score, allies_score) = if frame.active {
        (state.team_scores[0], state.team_scores[1])
    } else {
        (scoreboard.axis_score, scoreboard.allies_score)
    };
    render_scoreboard_window(
        ctx,
        &scoreboard,
        &rows,
        (axis_score, allies_score),
        &awards,
        &icons,
    );
}

fn offline_rows(sb: &ScoreboardViewModel) -> Vec<ScoreRow> {
    let row = |team: CgTeam, p: &crate::ui::state::ScoreboardPlayer| ScoreRow {
        client: -1,
        name: p.name.clone(),
        team,
        class: p.class,
        rank: 0,
        fireteam: None,
        xp: p.xp,
        time_min: 0,
        lives: None,
        ping: if p.is_bot {
            "BOT".to_owned()
        } else {
            p.ping_ms.to_string()
        },
        ping_ms: p.ping_ms as i32,
        ready: p.ready,
        dead: false,
    };
    sb.axis_players
        .iter()
        .map(|p| row(CgTeam::Axis, p))
        .chain(sb.allies_players.iter().map(|p| row(CgTeam::Allies, p)))
        .chain(sb.spectators.iter().map(|name| ScoreRow {
            client: -1,
            name: name.clone(),
            team: CgTeam::Spectator,
            class: PlayerClass::Soldier,
            rank: 0,
            fireteam: None,
            xp: 0,
            time_min: 0,
            lives: None,
            ping: String::new(),
            ping_ms: 0,
            ready: false,
            dead: false,
        }))
        .collect()
}

fn render_scoreboard_window(
    ctx: &egui::Context,
    sb: &ScoreboardViewModel,
    rows: &[ScoreRow],
    scores: (i32, i32),
    awards: &[(String, String, String)],
    icons: &SbIcons,
) {
    let viewport = ctx.content_rect().size();
    let win_w = (viewport.x - 32.0).clamp(520.0, 980.0);
    let win_h = (viewport.y - 64.0).clamp(340.0, 560.0);
    let mut header_parts: Vec<String> = Vec::new();
    let map_upper = sb.map_name.trim().to_ascii_uppercase();
    if !map_upper.is_empty() {
        header_parts.push(map_upper);
    }
    if !sb.campaign_name.trim().is_empty() {
        header_parts.push(sb.campaign_name.trim().to_owned());
    }
    if !sb.gametype.trim().is_empty() {
        header_parts.push(sb.gametype.trim().to_owned());
    }
    let header_meta = header_parts.join("  •  ");

    egui::Window::new("SCOREBOARD")
        .id(egui::Id::new("etgold_scoreboard"))
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .title_bar(false)
        .frame(et_ingame_frame())
        .default_size([win_w, win_h])
        .max_size([win_w, win_h])
        .show(ctx, |ui| {
            et_titlebar(ui, "SCOREBOARD", |ui| {
                if !header_meta.is_empty() {
                    ui.label(
                        egui::RichText::new(&header_meta)
                            .size(12.0)
                            .color(egui_colors::ACCENT_GOLD)
                            .strong(),
                    );
                }
            });
            if !sb.server_name.trim().is_empty() {
                ui.add_space(4.0);
                et_subwindow_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        label_quake_colored(ui, &sb.server_name);
                    });
                });
            }
            ui.add_space(6.0);

            ui.columns(2, |cols| {
                for (col, team, name, score, accent, grid) in [
                    (
                        0,
                        CgTeam::Axis,
                        "AXIS",
                        scores.0,
                        egui_colors::ACCENT_CRIMSON,
                        "sb_axis_grid",
                    ),
                    (
                        1,
                        CgTeam::Allies,
                        "ALLIES",
                        scores.1,
                        egui_colors::ACCENT_ALLIES,
                        "sb_allies_grid",
                    ),
                ] {
                    let team_rows: Vec<&ScoreRow> =
                        rows.iter().filter(|r| r.team == team).collect();
                    render_team_column(
                        &mut cols[col],
                        team,
                        name,
                        score,
                        accent,
                        &team_rows,
                        grid,
                        icons,
                    );
                }
            });

            let spectators: Vec<&ScoreRow> = rows
                .iter()
                .filter(|r| matches!(r.team, CgTeam::Spectator | CgTeam::Free))
                .collect();
            if !spectators.is_empty() {
                ui.add_space(6.0);
                et_subwindow(ui, "SPECTATORS", |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for (idx, spec) in spectators.iter().enumerate() {
                            if idx > 0 {
                                ui.label(egui::RichText::new("•").color(egui_colors::TEXT_MUTED));
                            }
                            label_quake_colored(ui, &spec.name);
                        }
                    });
                });
            }

            if !awards.is_empty() {
                ui.add_space(6.0);
                et_subwindow(ui, "END-OF-ROUND COMMENDATIONS", |ui| {
                    egui::Grid::new("round_awards_grid")
                        .num_columns(3)
                        .spacing([18.0, 4.0])
                        .show(ui, |ui| {
                            for (title, winner, detail) in awards {
                                ui.label(
                                    egui::RichText::new(title)
                                        .strong()
                                        .color(egui_colors::ACCENT_GOLD),
                                );
                                label_quake_colored(ui, winner);
                                ui.label(
                                    egui::RichText::new(detail).color(egui_colors::TEXT_MUTED),
                                );
                                ui.end_row();
                            }
                        });
                });
            }
        });
}

#[allow(clippy::too_many_arguments)]
fn render_team_column(
    ui: &mut egui::Ui,
    team: CgTeam,
    name: &str,
    score: i32,
    accent: egui::Color32,
    rows: &[&ScoreRow],
    grid_id: &str,
    icons: &SbIcons,
) {
    egui::Frame::new()
        .fill(egui_colors::ET_HEADER_OLIVE)
        .stroke(egui::Stroke::new(1.0, accent))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::symmetric(6, 5))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let ui_team = crate::bridge::viewmodels::ui_team(team);
                if let Some(flag) = icons.flag(ui_team) {
                    let _ = icon(ui, flag, egui::vec2(48.0, 24.0));
                }
                ui.label(egui::RichText::new(name).strong().size(18.0).color(accent));
                ui.label(
                    egui::RichText::new(format!("{} players", rows.len()))
                        .size(11.0)
                        .color(egui_colors::TEXT_MUTED),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new(score.to_string())
                            .strong()
                            .size(22.0)
                            .color(egui_colors::TEXT_PARCHMENT),
                    );
                });
            });
        });

    ui.add_space(4.0);
    let header = |ui: &mut egui::Ui, text: &str| {
        ui.label(
            egui::RichText::new(text)
                .strong()
                .size(11.5)
                .color(egui_colors::TEXT_MUTED),
        );
    };
    et_subwindow_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        egui::ScrollArea::vertical()
            .id_salt(grid_id)
            .max_height(320.0)
            .show(ui, |ui| {
                egui::Grid::new(grid_id)
                    .num_columns(9)
                    .striped(true)
                    .min_col_width(14.0)
                    .spacing([6.0, 4.0])
                    .show(ui, |ui| {
                        for h in [
                            "FT", "PLAYER", "CLS", "RNK", "XP", "TIME", "LIV", "PING", "RDY",
                        ] {
                            header(ui, h);
                        }
                        ui.end_row();

                        for r in rows {
                            ui.label(
                                egui::RichText::new(
                                    r.fireteam.map(String::from).unwrap_or_default(),
                                )
                                .monospace()
                                .color(egui_colors::ACCENT_GOLD),
                            );
                            let name = if r.dead {
                                format!("^9{}", etgold_cvar::strip_colors(&r.name))
                            } else {
                                r.name.clone()
                            };
                            label_quake_colored(ui, &name);
                            if let Some(tex) = icons.class(r.class) {
                                let _ = icon(ui, tex, egui::vec2(16.0, 16.0));
                            } else {
                                ui.label(
                                    egui::RichText::new(r.class.short_code())
                                        .monospace()
                                        .color(egui_colors::ACCENT_GOLD),
                                );
                            }
                            if let Some(tex) = icons.rank(r.rank) {
                                icon(ui, tex, egui::vec2(16.0, 16.0))
                                    .on_hover_text(rank_title(r.team, r.rank));
                            } else {
                                ui.label(
                                    egui::RichText::new(rank_short(r.team, r.rank)).size(11.0),
                                );
                            }
                            ui.label(egui::RichText::new(r.xp.to_string()).monospace());
                            ui.label(egui::RichText::new(r.time_min.to_string()).monospace());
                            ui.label(
                                egui::RichText::new(
                                    r.lives.map_or_else(|| "-".to_owned(), |l| l.to_string()),
                                )
                                .monospace(),
                            );
                            let ping_color = if r.ping_ms <= 0 {
                                egui_colors::TEXT_MUTED
                            } else if r.ping_ms < 60 {
                                egui_colors::ACCENT_COMPATIBLE
                            } else if r.ping_ms < 130 {
                                egui_colors::ACCENT_GOLD
                            } else {
                                egui_colors::ACCENT_CRIMSON
                            };
                            ui.label(egui::RichText::new(&r.ping).monospace().color(ping_color));
                            ui.label(egui::RichText::new(if r.ready { "✔" } else { "·" }).color(
                                if r.ready {
                                    egui_colors::ACCENT_COMPATIBLE
                                } else {
                                    egui_colors::TEXT_MUTED
                                },
                            ));
                            ui.end_row();
                        }
                    });
            });
    });
}

/// Rank abbreviation from the full title (initials, e.g. `Private First Class` → `PFC`).
#[must_use]
pub fn rank_short(team: CgTeam, rank: u8) -> String {
    rank_title(team, rank)
        .split_whitespace()
        .filter_map(|w| w.chars().next())
        .collect()
}

#[cfg(test)]
mod tests {
    use etgold_cgame::{CGameOutput, CS_PLAYERS};

    use super::*;

    #[test]
    fn score_rows_use_full_sc0_fields() {
        let mut s = CGameState::new();
        s.local_client_num = 1;
        s.apply_configstring(CS_PLAYERS + 1, "n\\Me\\t\\2\\c\\1\\r\\3");
        s.apply_configstring(CS_PLAYERS + 4, "n\\Bot\\t\\2\\c\\0");
        s.apply_configstring(CS_PLAYERS + 6, "n\\Enemy\\t\\1\\c\\2");
        // sc0 <axis> <allies> <n> (client score ping time powerups flags lives)*
        s.apply_server_command(
            "sc0 2 5 3 6 30 80 12 0 0 -1 1 120 45 20 0 1 3 4 10 0 5 0 2 -2",
            &mut CGameOutput::new(),
        );
        let mut fts = BTreeMap::new();
        fts.insert(
            0,
            FireteamInfo {
                id: 0,
                name: "Able".into(),
                team: CgTeam::Allies,
                leader_client_num: 1,
                members: vec![1, 4],
                private: false,
            },
        );
        let rows = build_score_rows(&s, &fts);
        assert_eq!(rows.len(), 3);
        let me = rows.iter().find(|r| r.client == 1).unwrap();
        assert_eq!(
            (me.xp, me.time_min, me.lives, me.ready),
            (120, 20, Some(3), true)
        );
        assert_eq!(me.fireteam, Some('A'));
        let bot = rows.iter().find(|r| r.client == 4).unwrap();
        assert_eq!(bot.ping, "BOT");
        assert!(bot.dead);
        assert_eq!(bot.lives, None);
        let enemy = rows.iter().find(|r| r.client == 6).unwrap();
        assert_eq!(enemy.fireteam, None);
        assert_eq!(enemy.ping, "80");
        assert_eq!(rank_short(CgTeam::Allies, 1), "PFC");
    }

    #[test]
    fn scoreboard_flag_preserves_2_to_1_natural_aspect_ratio() {
        // Stock `gfx/limbo/flag_axis` / `flag_allied` are 2:1 (e.g. 256x128 or 128x64).
        let flag = fit_scoreboard_icon_size(egui::vec2(256.0, 128.0), egui::vec2(48.0, 24.0));
        assert!((flag.x - 48.0).abs() < 1e-3);
        assert!((flag.y - 24.0).abs() < 1e-3);
        assert!((flag.x / flag.y - 2.0).abs() < 1e-3);

        // Even inside a square max box, a 2:1 flag keeps its 2:1 ratio instead of squashing.
        let flag_in_sq = fit_scoreboard_icon_size(egui::vec2(128.0, 64.0), egui::vec2(28.0, 28.0));
        assert!((flag_in_sq.x / flag_in_sq.y - 2.0).abs() < 1e-3);
        assert!((flag_in_sq.x - 28.0).abs() < 1e-3);
        assert!((flag_in_sq.y - 14.0).abs() < 1e-3);

        // 1:1 class/rank icons stay 1:1.
        let cls = fit_scoreboard_icon_size(egui::vec2(64.0, 64.0), egui::vec2(16.0, 16.0));
        assert_eq!(cls, egui::vec2(16.0, 16.0));
    }
}
