//! Limbo Menu & Interactive Tactical Command Map (`L` key — Issues #32, #94).
//!
//! While connected the command map is the real `levelshots/<map>_cc` image projected with the
//! worldspawn mapcoords ([`crate::ui::command_map`]), with live objectives, teammates and this
//! team's spawn flags; clicking a flag (or a spawn button) runs `setspawnpt N`. Offline (no
//! live cgame) the procedural mock map from the view-model is shown.

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use etgold_cgame::{CGameState, Team as CgTeam};

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::input::ConsoleCommandEvent;
use crate::ui::command_map::{
    CommandMapData, LiveMapView, MapTextures, collect_map_icons, limbo_command_map,
};
use crate::ui::fireteam::{FireteamTable, fireteam_of};
use crate::ui::state::{
    LimboActionEvent, LimboViewModel, MapMarkerKind, PlayerClass, Team, UiOverlays, UiScreen,
};
use crate::ui::theme::egui_colors;

/// Live command map inputs for one frame.
struct LiveMap<'a> {
    state: &'a CGameState,
    live: LiveMapView,
    fireteam: Vec<i32>,
    data: &'a CommandMapData,
    textures: MapTextures,
}

/// Renders the Limbo Menu overlay (`L`) with Team, Class, Weapon, and interactive Command Map.
#[allow(clippy::too_many_arguments)]
pub fn render_limbo_menu_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    mut overlays: ResMut<UiOverlays>,
    mut limbo: ResMut<LimboViewModel>,
    mut actions: MessageWriter<LimboActionEvent>,
    session: Res<ClientGameSession>,
    frame: Res<LiveFrame>,
    map: Res<CommandMapData>,
    fireteams: Res<FireteamTable>,
    mut console_cmds: MessageWriter<ConsoleCommandEvent>,
) {
    if *screen.get() != UiScreen::InGame || !overlays.show_limbo {
        return;
    }

    let live_map = frame.active.then(|| {
        let state = &session.cgame.state;
        let live = LiveMapView::from_session(&session);
        let fireteam = fireteam_of(&fireteams.fireteams(state), live.local_client)
            .map(|f| f.members.clone())
            .unwrap_or_default();
        LiveMap {
            state,
            live,
            fireteam,
            data: &map,
            textures: MapTextures::register(&mut contexts, &map),
        }
    });

    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let mut spawn_cmd: Option<u32> = None;

    let mut close_limbo = false;

    egui::Window::new("LIMBO — TACTICAL DEPLOYMENT")
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .default_size([860.0, 560.0])
        .show(ctx, |ui| {
            // Top tactical map briefing strip
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!(
                        "OPERATION: {}",
                        limbo.map_name.to_ascii_uppercase()
                    ))
                    .strong()
                    .size(16.0)
                    .color(egui_colors::ACCENT_GOLD),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Close (L)").clicked() {
                        close_limbo = true;
                    }
                    if ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new("DEPLOY / CONFIRM")
                                    .strong()
                                    .color(egui_colors::BG_DARK),
                            )
                            .fill(egui_colors::ACCENT_GOLD),
                        )
                        .clicked()
                    {
                        actions.write(LimboActionEvent::ConfirmAndClose);
                        close_limbo = true;
                    }
                });
            });
            ui.label(
                egui::RichText::new(&limbo.map_briefing)
                    .size(12.5)
                    .color(egui_colors::TEXT_MUTED),
            );
            ui.separator();

            ui.columns(2, |cols| {
                // LEFT COLUMN: Team, 5-Class selector, Primary weapon selector
                render_loadout_column(&mut cols[0], &mut limbo, &mut actions);

                // RIGHT COLUMN: Interactive Command Map with clickable spawn pins
                match &live_map {
                    Some(live) => spawn_cmd = render_live_command_map(&mut cols[1], live, &limbo),
                    None => render_command_map_column(&mut cols[1], &mut limbo, &mut actions),
                }
            });
        });

    if let Some(id) = spawn_cmd {
        limbo.selected_spawn_id = id;
        actions.write(LimboActionEvent::SelectSpawn(id));
        console_cmds.write(ConsoleCommandEvent(format!("setspawnpt {id}")));
    }

    if close_limbo {
        overlays.show_limbo = false;
    }
}

/// Live command map (`CG_DrawMap` interactive) + spawn buttons. Returns the spawn to select.
fn render_live_command_map(
    ui: &mut egui::Ui,
    map: &LiveMap<'_>,
    limbo: &LimboViewModel,
) -> Option<u32> {
    ui.label(
        egui::RichText::new("4. COMMAND MAP — CLICK SPAWNPOINT")
            .strong()
            .color(egui_colors::ACCENT_GOLD),
    );
    let side = ui.available_width().clamp(160.0, 400.0);
    let icons = collect_map_icons(map.state, &map.live, &map.fireteam, true, true);
    let coords = map.data.effective_coords(map.state);
    let mut picked = limbo_command_map(
        ui,
        egui::vec2(side, side),
        coords.as_ref(),
        &map.textures,
        &icons,
    )
    .map(u32::from);

    ui.add_space(6.0);
    let selected = u32::from(map.state.limbo.selected_spawn_point);
    let spectator = matches!(map.live.team, CgTeam::Spectator | CgTeam::Free);
    ui.horizontal_wrapped(|ui| {
        if ui
            .selectable_label(selected == 0, "Auto Spawn (0)")
            .clicked()
        {
            picked = Some(0);
        }
        for s in map.state.spawn_points.values() {
            if !s.active || (!spectator && s.team != map.live.team) {
                continue;
            }
            let id = u32::from(s.index);
            let label = format!("#{id} {}", etgold_cvar::strip_colors(&s.name));
            if ui
                .selectable_label(
                    selected == id || limbo.selected_spawn_id == id && selected == 0,
                    label,
                )
                .clicked()
            {
                picked = Some(id);
            }
        }
    });
    picked
}

fn render_loadout_column(
    ui: &mut egui::Ui,
    limbo: &mut LimboViewModel,
    actions: &mut MessageWriter<LimboActionEvent>,
) {
    ui.label(
        egui::RichText::new("1. SELECT TEAM")
            .strong()
            .color(egui_colors::ACCENT_GOLD),
    );
    ui.horizontal(|ui| {
        for (team, accent) in [
            (Team::Axis, egui_colors::ACCENT_CRIMSON),
            (Team::Allies, egui_colors::ACCENT_ALLIES),
            (Team::Spectator, egui_colors::BORDER_GUNMETAL),
        ] {
            let selected = limbo.selected_team == team;
            let fill = if selected {
                accent
            } else {
                egui_colors::BG_ELEVATED
            };
            let btn = egui::Button::new(
                egui::RichText::new(team.label().to_ascii_uppercase())
                    .strong()
                    .color(egui_colors::TEXT_PARCHMENT),
            )
            .fill(fill)
            .min_size(egui::vec2(115.0, 32.0));

            if ui.add(btn).clicked() && limbo.selected_team != team {
                limbo.selected_team = team;
                ensure_valid_weapon(limbo);
                actions.write(LimboActionEvent::JoinTeam(team));
            }
        }
    });

    ui.add_space(10.0);
    ui.label(
        egui::RichText::new("2. SELECT CLASS")
            .strong()
            .color(egui_colors::ACCENT_GOLD),
    );

    for class in PlayerClass::ALL {
        let selected = limbo.selected_class == class;
        let fill = if selected {
            egui::Color32::from_rgb(0x3a, 0x35, 0x1e)
        } else {
            egui_colors::BG_ELEVATED
        };
        let stroke = if selected {
            egui::Stroke::new(1.5, egui_colors::ACCENT_GOLD)
        } else {
            egui::Stroke::new(1.0, egui_colors::BORDER_GUNMETAL)
        };

        let frame = egui::Frame::default()
            .fill(fill)
            .stroke(stroke)
            .corner_radius(2.0)
            .inner_margin(egui::Margin::same(6));

        let resp = frame
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!("[{}]", class.short_code()))
                            .monospace()
                            .strong()
                            .color(egui_colors::ACCENT_GOLD),
                    );
                    ui.label(
                        egui::RichText::new(class.label())
                            .strong()
                            .color(egui_colors::TEXT_PARCHMENT),
                    );
                });
                ui.label(
                    egui::RichText::new(class.role_summary())
                        .size(11.5)
                        .color(egui_colors::TEXT_MUTED),
                );
            })
            .response
            .interact(egui::Sense::click());

        if resp.clicked() && limbo.selected_class != class {
            limbo.selected_class = class;
            ensure_valid_weapon(limbo);
            actions.write(LimboActionEvent::SelectClass(class));
        }
        ui.add_space(3.0);
    }

    ui.add_space(8.0);
    ui.label(
        egui::RichText::new("3. PRIMARY WEAPON")
            .strong()
            .color(egui_colors::ACCENT_GOLD),
    );

    let weapons = limbo.selected_class.primary_weapons(limbo.selected_team);
    ui.horizontal_wrapped(|ui| {
        for &weapon in weapons {
            let selected = limbo.selected_weapon == weapon;
            let fill = if selected {
                egui_colors::ACCENT_GOLD
            } else {
                egui_colors::BG_ELEVATED
            };
            let text_col = if selected {
                egui_colors::BG_DARK
            } else {
                egui_colors::TEXT_PARCHMENT
            };
            if ui
                .add(
                    egui::Button::new(egui::RichText::new(weapon).strong().color(text_col))
                        .fill(fill),
                )
                .clicked()
            {
                limbo.selected_weapon = weapon.to_owned();
                actions.write(LimboActionEvent::SelectWeapon(weapon.to_owned()));
            }
        }
    });
}

fn render_command_map_column(
    ui: &mut egui::Ui,
    limbo: &mut LimboViewModel,
    actions: &mut MessageWriter<LimboActionEvent>,
) {
    ui.label(
        egui::RichText::new("4. COMMAND MAP — CLICK SPAWNPOINT")
            .strong()
            .color(egui_colors::ACCENT_GOLD),
    );

    let map_size = egui::vec2(ui.available_width().min(400.0), 360.0);
    let (rect, response) = ui.allocate_exact_size(map_size, egui::Sense::click());
    let painter = ui.painter_at(rect);

    // Tactical olive topographic backdrop + grid
    painter.rect_filled(rect, 2.0, egui::Color32::from_rgb(0x16, 0x1d, 0x14));
    let grid_stroke = egui::Stroke::new(1.0, egui::Color32::from_rgb(0x25, 0x30, 0x22));
    for i in 1..6 {
        let t = i as f32 / 6.0;
        let x = rect.left() + rect.width() * t;
        let y = rect.top() + rect.height() * t;
        painter.line_segment(
            [egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())],
            grid_stroke,
        );
        painter.line_segment(
            [egui::pos2(rect.left(), y), egui::pos2(rect.right(), y)],
            grid_stroke,
        );
    }
    painter.rect_stroke(
        rect,
        2.0,
        egui::Stroke::new(1.5, egui_colors::BORDER_GUNMETAL),
        egui::StrokeKind::Inside,
    );

    // Draw objective, hazard, and teammate markers
    for marker in &limbo.markers {
        let pos = map_norm_to_screen(rect, marker.norm_pos);
        let (color, glyph, radius) = match marker.kind {
            MapMarkerKind::Objective => (egui_colors::ACCENT_GOLD, "OBJ", 8.0),
            MapMarkerKind::Teammate => (team_egui_color(marker.team), "•", 5.0),
            MapMarkerKind::LocalPlayer => (egui_colors::ACCENT_COMPATIBLE, "YOU", 6.5),
            MapMarkerKind::Hazard => (egui_colors::ACCENT_CRIMSON, "!", 7.5),
        };
        painter.circle_filled(pos, radius, color);
        painter.text(
            pos + egui::vec2(0.0, -radius - 8.0),
            egui::Align2::CENTER_CENTER,
            format!("{glyph}: {}", marker.label),
            egui::FontId::proportional(10.5),
            egui_colors::TEXT_PARCHMENT,
        );
    }

    // Draw clickable spawnpoint pins
    let click_pos = response
        .clicked()
        .then(|| response.interact_pointer_pos())
        .flatten();
    let mut clicked_spawn: Option<u32> = None;

    for pin in &limbo.spawn_points {
        let pos = map_norm_to_screen(rect, pin.norm_pos);
        let is_selected = limbo.selected_spawn_id == pin.id;
        let pin_color = team_egui_color(pin.team);
        let radius = if is_selected { 11.0 } else { 8.5 };

        painter.circle_filled(pos, radius, pin_color);
        painter.circle_stroke(
            pos,
            radius + 2.0,
            egui::Stroke::new(
                if is_selected { 2.5 } else { 1.0 },
                if is_selected {
                    egui_colors::ACCENT_GOLD
                } else {
                    egui_colors::TEXT_PARCHMENT
                },
            ),
        );
        painter.text(
            pos,
            egui::Align2::CENTER_CENTER,
            format!("{}", pin.id),
            egui::FontId::monospace(10.5),
            egui_colors::TEXT_PARCHMENT,
        );
        painter.text(
            pos + egui::vec2(0.0, radius + 10.0),
            egui::Align2::CENTER_CENTER,
            &pin.name,
            egui::FontId::proportional(11.0),
            if is_selected {
                egui_colors::ACCENT_GOLD
            } else {
                egui_colors::TEXT_PARCHMENT
            },
        );

        if let Some(cp) = click_pos
            && cp.distance(pos) <= 18.0
        {
            clicked_spawn = Some(pin.id);
        }
    }

    if let Some(spawn_id) = clicked_spawn {
        limbo.selected_spawn_id = spawn_id;
        actions.write(LimboActionEvent::SelectSpawn(spawn_id));
    }

    ui.add_space(6.0);
    // Fallback explicit spawn buttons for quick keyboard/accessibility selection
    ui.horizontal_wrapped(|ui| {
        if ui
            .selectable_label(limbo.selected_spawn_id == 0, "Auto Spawn (0)")
            .clicked()
        {
            limbo.selected_spawn_id = 0;
            actions.write(LimboActionEvent::SelectSpawn(0));
        }
        let pins: Vec<(u32, String)> = limbo
            .spawn_points
            .iter()
            .map(|p| (p.id, p.name.clone()))
            .collect();
        for (id, name) in pins {
            if ui
                .selectable_label(limbo.selected_spawn_id == id, format!("#{id} {name}"))
                .clicked()
            {
                limbo.selected_spawn_id = id;
                actions.write(LimboActionEvent::SelectSpawn(id));
            }
        }
    });
}

fn ensure_valid_weapon(limbo: &mut LimboViewModel) {
    let valid = limbo.selected_class.primary_weapons(limbo.selected_team);
    if !valid.iter().any(|&w| w == limbo.selected_weapon)
        && let Some(&first) = valid.first()
    {
        limbo.selected_weapon = first.to_owned();
    }
}

fn map_norm_to_screen(rect: egui::Rect, norm_pos: [f32; 2]) -> egui::Pos2 {
    egui::pos2(
        rect.left() + norm_pos[0].clamp(0.05, 0.95) * rect.width(),
        rect.top() + norm_pos[1].clamp(0.05, 0.95) * rect.height(),
    )
}

fn team_egui_color(team: Team) -> egui::Color32 {
    match team {
        Team::Axis => egui_colors::ACCENT_CRIMSON,
        Team::Allies => egui_colors::ACCENT_ALLIES,
        Team::Spectator => egui_colors::TEXT_MUTED,
    }
}
