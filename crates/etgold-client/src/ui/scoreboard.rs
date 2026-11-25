//! Match Scoreboard (`Tab`), End-of-Round Awards, and Fireteam Squad Overlay (Issues #32, #46).
//!
//! Layout follows the classic W:ET scoreboard: two Axis / Allies header cards with the stock
//! faction flags (`gfx/limbo/flag_*`) and class icons (`gfx/limbo/ic_*`) loaded from the VFS,
//! and the fireteam overlay at its stock `fireteam` HUD rectangle (`10, 10, 350x100` virtual).

use std::collections::HashMap;

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};

use crate::ui::state::{
    FireteamViewModel, PlayerClass, ScoreboardPlayer, ScoreboardViewModel, Team, UiOverlays,
    UiScreen,
};
use crate::ui::theme::{egui_colors, label_quake_colored};
use crate::ui::vfs_assets::{
    UiVfsImages, class_icon_path, egui_texture, fireteam_icon_path, team_flag_path,
};
use crate::ui::virtual_screen::{VRect, VirtualScreen};

/// Stock `fireteam` HUD component rectangle (640x480 virtual).
pub const FIRETEAM_RECT: VRect = VRect::new(10.0, 10.0, 350.0, 100.0);

/// egui textures for stock VFS art used by the scoreboard / fireteam overlay.
#[derive(Default)]
struct SbIcons {
    images: HashMap<&'static str, egui::TextureId>,
    fireteam: Option<egui::TextureId>,
}

impl SbIcons {
    fn get(&self, path: &str) -> Option<egui::TextureId> {
        self.images.get(path).copied()
    }

    fn class(&self, class: PlayerClass) -> Option<egui::TextureId> {
        self.get(class_icon_path(class))
    }

    fn flag(&self, team: Team) -> Option<egui::TextureId> {
        team_flag_path(team).and_then(|p| self.get(p))
    }
}

fn icon(ui: &mut egui::Ui, tex: egui::TextureId, size: f32) {
    ui.add(egui::Image::new(egui::load::SizedTexture::new(tex, egui::vec2(size, size))));
}

/// Renders the match Scoreboard (`Tab`) and always-on Fireteam squad overlay in `UiScreen::InGame`.
pub fn render_scoreboard_and_fireteam_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    overlays: Res<UiOverlays>,
    scoreboard: Res<ScoreboardViewModel>,
    fireteam: Res<FireteamViewModel>,
    ui_images: Res<UiVfsImages>,
) {
    if *screen.get() != UiScreen::InGame {
        return;
    }
    let show_fireteam = fireteam.in_fireteam && !overlays.show_limbo;
    if !show_fireteam && !overlays.show_scoreboard {
        return;
    }

    let mut icons = SbIcons::default();
    if !ui_images.is_empty() {
        let paths = PlayerClass::ALL
            .iter()
            .map(|&c| class_icon_path(c))
            .chain([Team::Axis, Team::Allies].into_iter().filter_map(team_flag_path));
        for path in paths {
            if let Some((tex, _)) = egui_texture(&mut contexts, &ui_images, path) {
                icons.images.insert(path, tex);
            }
        }
        icons.fireteam = fireteam_icon_path(&fireteam.fireteam_name)
            .and_then(|p| egui_texture(&mut contexts, &ui_images, &p))
            .map(|(tex, _)| tex);
    }

    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };

    if show_fireteam {
        render_fireteam_overlay(ctx, &fireteam, &icons);
    }

    if overlays.show_scoreboard {
        render_scoreboard_window(ctx, &scoreboard, &icons);
    }
}

fn render_scoreboard_window(ctx: &egui::Context, sb: &ScoreboardViewModel, icons: &SbIcons) {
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
                    TeamCard {
                        team: Team::Axis,
                        name: "AXIS",
                        score: sb.axis_score,
                        accent: egui_colors::ACCENT_CRIMSON,
                    },
                    &sb.axis_players,
                    "sb_axis_grid",
                    icons,
                );
                render_team_column(
                    &mut cols[1],
                    TeamCard {
                        team: Team::Allies,
                        name: "ALLIES",
                        score: sb.allies_score,
                        accent: egui_colors::ACCENT_ALLIES,
                    },
                    &sb.allies_players,
                    "sb_allies_grid",
                    icons,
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

/// Military header card contents for one team column.
struct TeamCard {
    team: Team,
    name: &'static str,
    score: i32,
    accent: egui::Color32,
}

fn render_team_column(
    ui: &mut egui::Ui,
    card: TeamCard,
    players: &[ScoreboardPlayer],
    grid_id: &str,
    icons: &SbIcons,
) {
    let accent = card.accent;
    egui::Frame::default()
        .fill(egui_colors::BG_ELEVATED)
        .stroke(egui::Stroke::new(1.0, accent))
        .corner_radius(2.0)
        .inner_margin(egui::Margin::same(6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                if let Some(flag) = icons.flag(card.team) {
                    icon(ui, flag, 28.0);
                }
                ui.label(
                    egui::RichText::new(card.name)
                        .strong()
                        .size(18.0)
                        .color(accent),
                );
                ui.label(
                    egui::RichText::new(format!("{} players", players.len()))
                        .size(11.0)
                        .color(egui_colors::TEXT_MUTED),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new(card.score.to_string())
                            .strong()
                            .size(22.0)
                            .color(egui_colors::TEXT_PARCHMENT),
                    );
                });
            });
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
                        if let Some(tex) = icons.class(p.class) {
                            icon(ui, tex, 16.0);
                        } else {
                            ui.label(
                                egui::RichText::new(p.class.short_code())
                                    .monospace()
                                    .color(egui_colors::ACCENT_GOLD),
                            );
                        }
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

fn render_fireteam_overlay(ctx: &egui::Context, ft: &FireteamViewModel, icons: &SbIcons) {
    // Stock `fireteam` component rectangle, top-left anchored like the bevy_ui HUD.
    let screen = ctx.content_rect();
    let vs = VirtualScreen::new(screen.width(), screen.height(), 1.0);
    let rect = vs.to_screen_auto(FIRETEAM_RECT);
    let text_scale = (vs.scale / 2.0).clamp(0.6, 2.0);
    egui::Area::new(egui::Id::new("etgold_fireteam_overlay"))
        .fixed_pos(egui::pos2(screen.min.x + rect.x, screen.min.y + rect.y))
        .order(egui::Order::Middle)
        .show(ctx, |ui| {
            ui.set_max_width(rect.w);
            egui::Frame::default()
                .fill(egui::Color32::from_rgba_unmultiplied(0x29, 0x33, 0x2b, 128))
                .stroke(egui::Stroke::new(
                    1.0,
                    egui::Color32::from_rgba_unmultiplied(128, 128, 128, 128),
                ))
                .corner_radius(0.0)
                .inner_margin(egui::Margin::same(4))
                .show(ui, |ui| {
                    ui.set_width(rect.w - 8.0);
                    ui.horizontal(|ui| {
                        if let Some(tex) = icons.fireteam {
                            icon(ui, tex, 14.0 * text_scale);
                        }
                        ui.label(
                            egui::RichText::new(format!(
                                "FIRETEAM: {}",
                                ft.fireteam_name.to_ascii_uppercase()
                            ))
                            .strong()
                            .size(11.0 * text_scale)
                            .color(egui_colors::ACCENT_GOLD),
                        );
                    });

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
                                egui::RichText::new(prefix)
                                    .size(11.0 * text_scale)
                                    .color(egui_colors::ACCENT_GOLD),
                            );
                            if let Some(tex) = icons.class(member.class) {
                                icon(ui, tex, 14.0 * text_scale);
                            } else {
                                ui.label(
                                    egui::RichText::new(member.class.short_code())
                                        .monospace()
                                        .size(11.0 * text_scale)
                                        .color(egui_colors::ACCENT_GOLD),
                                );
                            }
                            label_quake_colored(ui, &member.name);
                            ui.label(
                                egui::RichText::new(format!("{} HP", member.health.max(0)))
                                    .monospace()
                                    .size(11.0 * text_scale)
                                    .color(hp_color),
                            );
                            ui.label(
                                egui::RichText::new(format!("@ {}", member.location))
                                    .size(11.0 * text_scale)
                                    .color(egui_colors::TEXT_MUTED),
                            );
                        });
                    }
                });
        });
}
