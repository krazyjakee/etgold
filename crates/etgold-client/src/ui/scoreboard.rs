//! Match Scoreboard (`Tab`), End-of-Round Awards, and Fireteam Squad Overlay (Issue #32).

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};

use crate::ui::state::{
    FireteamViewModel, ScoreboardPlayer, ScoreboardViewModel, UiOverlays, UiScreen,
};
use crate::ui::theme::{egui_colors, label_quake_colored};

/// Renders the match Scoreboard (`Tab`) and always-on Fireteam squad overlay in `UiScreen::InGame`.
pub fn render_scoreboard_and_fireteam_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    overlays: Res<UiOverlays>,
    scoreboard: Res<ScoreboardViewModel>,
    fireteam: Res<FireteamViewModel>,
) {
    if *screen.get() != UiScreen::InGame {
        return;
    }

    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };

    if fireteam.in_fireteam && !overlays.show_limbo {
        render_fireteam_overlay(ctx, &fireteam);
    }

    if overlays.show_scoreboard {
        render_scoreboard_window(ctx, &scoreboard);
    }
}

fn render_scoreboard_window(ctx: &egui::Context, sb: &ScoreboardViewModel) {
    egui::Window::new("SCOREBOARD")
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .title_bar(false)
        .default_size([840.0, 520.0])
        .show(ctx, |ui| {
            // Header: Server name, map, campaign, gametype & score
            ui.horizontal(|ui| {
                label_quake_colored(ui, &sb.server_name);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new(format!(
                            "{}  •  {}  •  {}",
                            sb.map_name.to_ascii_uppercase(),
                            sb.campaign_name,
                            sb.gametype
                        ))
                        .color(egui_colors::ACCENT_GOLD)
                        .strong(),
                    );
                });
            });
            ui.separator();

            // Two-column Axis vs Allies rosters
            ui.columns(2, |cols| {
                render_team_column(
                    &mut cols[0],
                    &format!("AXIS ({} — Score {})", sb.axis_players.len(), sb.axis_score),
                    egui_colors::ACCENT_CRIMSON,
                    &sb.axis_players,
                    "sb_axis_grid",
                );
                render_team_column(
                    &mut cols[1],
                    &format!(
                        "ALLIES ({} — Score {})",
                        sb.allies_players.len(),
                        sb.allies_score
                    ),
                    egui_colors::ACCENT_ALLIES,
                    &sb.allies_players,
                    "sb_allies_grid",
                );
            });

            if !sb.spectators.is_empty() {
                ui.add_space(6.0);
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new("SPECTATORS:")
                            .strong()
                            .size(12.0)
                            .color(egui_colors::TEXT_MUTED),
                    );
                    for spec in &sb.spectators {
                        label_quake_colored(ui, spec);
                        ui.label(egui::RichText::new("•").color(egui_colors::TEXT_MUTED));
                    }
                });
            }

            // End-of-round Awards & Campaign Summary
            if sb.show_end_round_awards && !sb.awards.is_empty() {
                ui.add_space(8.0);
                ui.separator();
                ui.label(
                    egui::RichText::new("END-OF-ROUND COMMENDATIONS")
                        .strong()
                        .color(egui_colors::ACCENT_GOLD),
                );
                egui::Grid::new("round_awards_grid")
                    .num_columns(3)
                    .spacing([18.0, 4.0])
                    .show(ui, |ui| {
                        for award in &sb.awards {
                            ui.label(
                                egui::RichText::new(&award.title)
                                    .strong()
                                    .color(egui_colors::ACCENT_GOLD),
                            );
                            label_quake_colored(ui, &award.winner);
                            ui.label(
                                egui::RichText::new(&award.detail).color(egui_colors::TEXT_MUTED),
                            );
                            ui.end_row();
                        }
                    });
            }
        });
}

fn render_team_column(
    ui: &mut egui::Ui,
    header: &str,
    accent: egui::Color32,
    players: &[ScoreboardPlayer],
    grid_id: &str,
) {
    egui::Frame::default()
        .fill(egui_colors::BG_ELEVATED)
        .stroke(egui::Stroke::new(1.0, accent))
        .corner_radius(2.0)
        .inner_margin(egui::Margin::same(6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(egui::RichText::new(header).strong().color(accent));
        });

    ui.add_space(4.0);
    egui::ScrollArea::vertical()
        .id_salt(grid_id)
        .max_height(300.0)
        .show(ui, |ui| {
            egui::Grid::new(grid_id)
                .num_columns(5)
                .striped(true)
                .spacing([10.0, 4.0])
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new("PLAYER")
                            .strong()
                            .size(11.5)
                            .color(egui_colors::TEXT_MUTED),
                    );
                    ui.label(
                        egui::RichText::new("CLS")
                            .strong()
                            .size(11.5)
                            .color(egui_colors::TEXT_MUTED),
                    );
                    ui.label(
                        egui::RichText::new("XP")
                            .strong()
                            .size(11.5)
                            .color(egui_colors::TEXT_MUTED),
                    );
                    ui.label(
                        egui::RichText::new("PING")
                            .strong()
                            .size(11.5)
                            .color(egui_colors::TEXT_MUTED),
                    );
                    ui.label(
                        egui::RichText::new("RDY")
                            .strong()
                            .size(11.5)
                            .color(egui_colors::TEXT_MUTED),
                    );
                    ui.end_row();

                    for p in players {
                        label_quake_colored(ui, &p.name);
                        ui.label(
                            egui::RichText::new(p.class.short_code())
                                .monospace()
                                .color(egui_colors::ACCENT_GOLD),
                        );
                        ui.label(egui::RichText::new(p.xp.to_string()).monospace());
                        let (ping_label, ping_color) = if p.is_bot {
                            ("BOT".to_owned(), egui_colors::TEXT_MUTED)
                        } else {
                            let c = if p.ping_ms < 60 {
                                egui_colors::ACCENT_COMPATIBLE
                            } else if p.ping_ms < 130 {
                                egui_colors::ACCENT_GOLD
                            } else {
                                egui_colors::ACCENT_CRIMSON
                            };
                            (format!("{}ms", p.ping_ms), c)
                        };
                        ui.label(
                            egui::RichText::new(ping_label)
                                .monospace()
                                .color(ping_color),
                        );
                        ui.label(egui::RichText::new(if p.ready { "✓" } else { "·" }).color(
                            if p.ready {
                                egui_colors::ACCENT_COMPATIBLE
                            } else {
                                egui_colors::TEXT_MUTED
                            },
                        ));
                        ui.end_row();
                    }
                });
        });
}

fn render_fireteam_overlay(ctx: &egui::Context, ft: &FireteamViewModel) {
    egui::Area::new(egui::Id::new("etgold_fireteam_overlay"))
        .fixed_pos(egui::pos2(18.0, 18.0))
        .order(egui::Order::Middle)
        .show(ctx, |ui| {
            egui::Frame::default()
                .fill(egui::Color32::from_rgba_unmultiplied(0x16, 0x1b, 0x14, 215))
                .stroke(egui::Stroke::new(1.0, egui_colors::BORDER_GUNMETAL))
                .corner_radius(2.0)
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(format!(
                            "FIRETEAM • {}",
                            ft.fireteam_name.to_ascii_uppercase()
                        ))
                        .strong()
                        .size(11.5)
                        .color(egui_colors::ACCENT_GOLD),
                    );
                    ui.separator();

                    for member in &ft.members {
                        let hp_frac = (member.health as f32 / member.max_health.max(1) as f32)
                            .clamp(0.0, 1.0);
                        let hp_color = if member.health <= 0 {
                            egui_colors::ACCENT_CRIMSON
                        } else if hp_frac < 0.4 {
                            egui_colors::ACCENT_GOLD
                        } else {
                            egui_colors::ACCENT_COMPATIBLE
                        };

                        ui.horizontal(|ui| {
                            let prefix = if member.is_leader { "★" } else { " " };
                            ui.label(
                                egui::RichText::new(format!(
                                    "{prefix}[{}]",
                                    member.class.short_code()
                                ))
                                .monospace()
                                .size(11.0)
                                .color(egui_colors::ACCENT_GOLD),
                            );
                            label_quake_colored(ui, &member.name);
                            ui.label(
                                egui::RichText::new(format!("{} HP", member.health.max(0)))
                                    .monospace()
                                    .size(11.0)
                                    .color(hp_color),
                            );
                            ui.label(
                                egui::RichText::new(format!("@ {}", member.location))
                                    .size(11.0)
                                    .color(egui_colors::TEXT_MUTED),
                            );
                        });
                    }
                });
        });
}
