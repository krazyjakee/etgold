//! Bevy + egui HUD overlay for Native drivable multi-crew vehicles (issue #58 / plan §7b.3).
//!
//! Matches ETGold's authentic Wolfenstein: Enemy Territory / ET:Legacy visual language:
//! - Translucent olive-charcoal HUD container (`CornerRadius::ZERO`, 1px `ET_BORDER` hairline)
//! - Signature olive-slate horizontal gradient titlebar (`paint_et_titlebar_bg`) with team accent
//!   bar and monospace telemetry
//! - Sharp-cornered recessed tactical gauges (`ET_FLAP_BG` track, 1px `ET_BORDER`, muted W:ET
//!   palette: `ACCENT_COMPATIBLE`, `ACCENT_GOLD`, `ACCENT_CRIMSON`)
//! - Top-down Tank hull-vs-turret orientation schematic so drivers immediately read hull heading
//!   relative to turret aim
//! - Field-dossier crew roster with alternating `ET_ROW_DARK`/`ET_ROW_ALT` rows,
//!   `ET_SCOREBOARD_SELF_ROW` highlight, recessed LED status lamps, and crimson `EXPOSED` pills
//! - Compact icon-oriented keybind hints (`crate::ui::input_hints`) resolved from `KeyBindTable`
//! - On-foot proximity boarding prompt (`[F] Board Battle Tank`) and 1P Tank gunner stadia reticle
//! - Scales with `VirtualScreen` (`cg_hudScale`), avoids overlapping the stock bottom-right weapon
//!   cluster, and hides cleanly under Limbo, Scoreboard, Console, Settings, In-Game Menu,
//!   Debriefing, and `cg_draw2D 0`.

use bevy::prelude::*;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};
use etgold_cgame::{
    VehicleCameraMode, VehicleHudSeat, VehicleHudState, build_vehicle_hud_with_registry,
};
use etgold_net::{ET_VEHICLE, VehicleNetState, decode_entity_vehicle_def_id};
use etgold_physics::{PERS_TEAM, STAT_HEALTH, SeatRole, VehicleDefId};

use crate::bridge::ClientGameSession;
use crate::input::KeyBindTable;
use crate::ui::debriefing::DebriefingState;
use crate::ui::ingame_menu::IngameMenuState;
use crate::ui::input_hints::{render_input_hint, render_input_hint_row};
use crate::ui::state::{CvarStore, HudViewModel, UiOverlays, UiScreen};
use crate::ui::theme::{egui_colors, et_ingame_frame, paint_et_titlebar_bg};
use crate::ui::virtual_screen::VirtualScreen;

/// Boardable proximity distance (Quake units), matching `etgold_server::VEHICLE_ENTER_RADIUS`.
const BOARD_PROMPT_RADIUS: f32 = 220.0;

/// Translucent olive-charcoal HUD panel fill matching `fireteam/overlay.rs` and `HUD_BG`.
const VEHICLE_HUD_BG: egui::Color32 = egui::Color32::from_rgba_premultiplied(28, 34, 29, 212);

/// Nearest boardable vehicle detected while the local player is on foot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NearbyBoardableVehicle {
    /// Display name (`"Battle Tank"`, `"Transport Truck"`, or custom definition display name).
    pub display_name: String,
    /// Team affiliation (`0 = Neutral`, `1 = Axis`, `2 = Allies`).
    pub team_num: i32,
    /// Number of free seats available.
    pub free_seats: usize,
    /// Total seat capacity.
    pub seat_count: usize,
}

/// Live vehicle HUD state synced from `ClientGameSession` snapshots.
#[derive(Resource, Debug, Default, Clone)]
pub struct VehicleHudResource {
    /// Current vehicle HUD view-model (`None` when on foot).
    pub state: Option<VehicleHudState>,
    /// Nearest boardable vehicle while on foot (`None` when seated, dead, or out of range).
    pub nearby: Option<NearbyBoardableVehicle>,
    /// Active vehicle camera mode (first-person optic vs third-person chase).
    pub camera_mode: VehicleCameraMode,
}

/// Sync [`VehicleHudResource`] from the latest interpolated network snapshot.
pub fn sync_vehicle_hud_system(
    session: Option<Res<ClientGameSession>>,
    mut hud: ResMut<VehicleHudResource>,
) {
    let Some(session) = session else {
        hud.state = None;
        hud.nearby = None;
        return;
    };
    let Some(snap) = session.cgame.interpolator.snap() else {
        hud.state = None;
        hud.nearby = None;
        return;
    };
    hud.state = build_vehicle_hud_with_registry(
        &snap.player_state,
        &snap.entities,
        snap.server_time,
        &session.cgame.state.vehicle_defs,
    );
    let seated = session.cgame.prediction.seated_vehicle();
    let chase = match seated {
        Some(s) if s.role.is_driver() => {
            session.cgame.view.settings.third_person != 0
                || !session.cgame.vehicle_driver_first_person
        }
        _ => session.cgame.view.settings.third_person != 0,
    };
    hud.camera_mode = if chase {
        VehicleCameraMode::ThirdPerson
    } else {
        VehicleCameraMode::FirstPerson
    };

    // When seated, sync predicted hull/turret yaw and speed into the HUD so the schematic and
    // speedometer respond at full frame rate without snapshot quantization lag.
    if let (Some(state), Some(local)) = (hud.state.as_mut(), seated)
        && local.vehicle_entity_num == state.vehicle_entity_num
    {
        state.hull_yaw_deg = local.state.hull_angles.y;
        state.turret_yaw_deg = local.state.turret_yaw;
        state.turret_rel_yaw_deg =
            etgold_physics::shortest_deg_delta(local.state.hull_angles.y, local.state.turret_yaw);
        state.speed_kmh = local.state.forward_speed() * (3.6 / 32.0);
    }

    // When on foot and alive, check for a nearby boardable vehicle to show the interact prompt.
    if hud.state.is_some() {
        hud.nearby = None;
        return;
    }
    let ps = session.cgame.prediction.predicted_player_state();
    let health = ps.stats.get(STAT_HEALTH).copied().map_or(0, i32::from);
    if health <= 0 {
        hud.nearby = None;
        return;
    }
    let player_team = i32::from(ps.persistant[PERS_TEAM]);
    let mut best: Option<(f32, NearbyBoardableVehicle)> = None;
    for es in &snap.entities {
        if es.e_type != ET_VEHICLE {
            continue;
        }
        let Some(net) = VehicleNetState::from_entity_state(es) else {
            continue;
        };
        if net.destroyed {
            continue;
        }
        if net.team_num != 0 && player_team != 0 && net.team_num != player_team {
            continue;
        }
        let Some(def_id) = decode_entity_vehicle_def_id(es) else {
            continue;
        };
        let Some(spec) = session
            .cgame
            .state
            .vehicle_defs
            .get_spec(VehicleDefId(def_id))
        else {
            continue;
        };
        let seat_count = spec.seats.len();
        let free_seats = seat_count.saturating_sub(net.occupied_count());
        if free_seats == 0 {
            continue;
        }
        let dist = net.origin.distance(ps.origin);
        if dist <= BOARD_PROMPT_RADIUS && best.as_ref().is_none_or(|(d, _)| dist < *d) {
            best = Some((
                dist,
                NearbyBoardableVehicle {
                    display_name: spec.display_name.clone(),
                    team_num: net.team_num,
                    free_seats,
                    seat_count,
                },
            ));
        }
    }
    hud.nearby = best.map(|(_, v)| v);
}

/// Optional UI/modal guards checked to hide the vehicle HUD whenever menus or `cg_draw2D 0` cover
/// the viewport.
#[derive(bevy::ecs::system::SystemParam)]
pub struct VehicleHudGuards<'w> {
    overlays: Option<Res<'w, UiOverlays>>,
    debriefing: Option<Res<'w, DebriefingState>>,
    ingame_menu: Option<Res<'w, IngameMenuState>>,
    cvars: Option<Res<'w, CvarStore>>,
    hud_vm: Option<Res<'w, HudViewModel>>,
    binds: Option<Res<'w, KeyBindTable>>,
}

impl VehicleHudGuards<'_> {
    fn hidden(&self) -> bool {
        if let Some(ov) = self.overlays.as_deref()
            && (ov.show_limbo || ov.show_scoreboard || ov.show_console || ov.show_settings)
        {
            return true;
        }
        if self.debriefing.as_deref().is_some_and(|d| d.show) {
            return true;
        }
        if self.ingame_menu.as_deref().is_some_and(|m| m.open) {
            return true;
        }
        if self
            .cvars
            .as_deref()
            .and_then(|c| c.0.get_i32("cg_draw2D"))
            .is_some_and(|v| v == 0)
        {
            return true;
        }
        false
    }

    fn hud_scale(&self) -> f32 {
        self.cvars
            .as_deref()
            .and_then(|c| c.0.get_f32("cg_hudScale"))
            .filter(|s| s.is_finite() && *s > 0.0)
            .or_else(|| {
                self.hud_vm
                    .as_deref()
                    .map(|h| h.hud_scale)
                    .filter(|s| s.is_finite() && *s > 0.0)
            })
            .unwrap_or(1.0)
            .clamp(0.5, 2.0)
    }

    fn bind_label(&self, command: &str, fallback: &'static str) -> String {
        self.binds
            .as_deref()
            .and_then(|b| b.key_for_command(command))
            .map_or_else(
                || fallback.to_owned(),
                |k| k.to_quake_name().to_ascii_uppercase(),
            )
    }
}

/// Team accent color matching `theme.rs` (`ACCENT_CRIMSON` Axis, `ACCENT_ALLIES` Allies).
const fn team_accent_color(team_num: i32) -> egui::Color32 {
    match team_num {
        1 => egui_colors::ACCENT_CRIMSON,
        2 => egui_colors::ACCENT_ALLIES,
        _ => egui_colors::ACCENT_GOLD,
    }
}

/// Sharp-cornered recessed W:ET tactical gauge bar (`ET_FLAP_BG` track, 1px `ET_BORDER` frame,
/// centered bold monospace readout).
fn paint_tactical_gauge(
    ui: &mut egui::Ui,
    fraction: f32,
    height: f32,
    fill: egui::Color32,
    label: &str,
    font_size: f32,
) {
    let width = ui.available_width().max(80.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, egui::CornerRadius::ZERO, egui_colors::ET_FLAP_BG);

    let clamped = fraction.clamp(0.0, 1.0);
    if clamped > 0.0 {
        let fill_rect = egui::Rect::from_min_size(
            rect.min + egui::vec2(1.0, 1.0),
            egui::vec2(
                (rect.width() - 2.0) * clamped,
                (rect.height() - 2.0).max(1.0),
            ),
        );
        painter.rect_filled(fill_rect, egui::CornerRadius::ZERO, fill);
        // Subtle top bevel sheen matching W:ET steel plates.
        painter.line_segment(
            [fill_rect.left_top(), fill_rect.right_top()],
            egui::Stroke::new(
                1.0,
                egui::Color32::from_rgba_unmultiplied(255, 255, 255, 42),
            ),
        );
    }

    painter.rect_stroke(
        rect,
        egui::CornerRadius::ZERO,
        egui::Stroke::new(1.0, egui_colors::ET_BORDER),
        egui::StrokeKind::Inside,
    );

    let font = egui::FontId::monospace(font_size);
    let shadow_pos = rect.center() + egui::vec2(1.0, 1.0);
    painter.text(
        shadow_pos,
        egui::Align2::CENTER_CENTER,
        label,
        font.clone(),
        egui::Color32::from_rgba_unmultiplied(0, 0, 0, 185),
    );
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        font,
        egui_colors::ET_TEXT_HOVER,
    );
}

/// Top-down tactical Tank hull-vs-turret orientation schematic.
///
/// Up (`-Y` on screen) is always the current turret/gun direction; the hull box and tracks rotate
/// by `turret_rel_yaw_deg` so the driver can tell at a glance where the chassis will move when
/// pressing W/S.
fn paint_tank_orientation_schematic(
    ui: &mut egui::Ui,
    turret_rel_yaw_deg: f32,
    cannon_ready: bool,
    size: f32,
) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, egui::CornerRadius::ZERO, egui_colors::ET_FLAP_BG);
    painter.rect_stroke(
        rect,
        egui::CornerRadius::ZERO,
        egui::Stroke::new(1.0, egui_colors::ET_BORDER),
        egui::StrokeKind::Inside,
    );

    let center = rect.center();
    // Subtle cross-ticks on the bezel.
    let tick = egui::Stroke::new(1.0, egui_colors::BORDER_GUNMETAL);
    painter.line_segment(
        [
            egui::pos2(center.x, rect.top() + 2.0),
            egui::pos2(center.x, rect.top() + 6.0),
        ],
        tick,
    );
    painter.line_segment(
        [
            egui::pos2(center.x, rect.bottom() - 2.0),
            egui::pos2(center.x, rect.bottom() - 6.0),
        ],
        tick,
    );

    // If turret is rotated +theta left of hull, hull points +theta right (clockwise) on screen.
    let rad = turret_rel_yaw_deg.to_radians();
    let (sin_a, cos_a) = rad.sin_cos();
    let rot = |x: f32, y: f32| -> egui::Pos2 {
        egui::pos2(
            center.x + x * cos_a - y * sin_a,
            center.y + x * sin_a + y * cos_a,
        )
    };

    let hw = size * 0.21;
    let hl = size * 0.32;
    let hull_pts = vec![rot(-hw, -hl), rot(hw, -hl), rot(hw, hl), rot(-hw, hl)];
    painter.add(egui::Shape::convex_polygon(
        hull_pts,
        egui::Color32::from_rgba_unmultiplied(62, 74, 65, 190),
        egui::Stroke::new(1.2, egui_colors::ET_TEXT_HEADER),
    ));

    // Left & right track rails.
    let track_stroke = egui::Stroke::new(2.2, egui_colors::TEXT_MUTED);
    painter.line_segment([rot(-hw - 2.0, -hl), rot(-hw - 2.0, hl)], track_stroke);
    painter.line_segment([rot(hw + 2.0, -hl), rot(hw + 2.0, hl)], track_stroke);

    // Front glacis chevron showing hull forward direction.
    let front_stroke = egui::Stroke::new(1.4, egui_colors::TEXT_PARCHMENT);
    painter.line_segment(
        [rot(-hw * 0.55, -hl + 4.0), rot(0.0, -hl - 1.5)],
        front_stroke,
    );
    painter.line_segment(
        [rot(hw * 0.55, -hl + 4.0), rot(0.0, -hl - 1.5)],
        front_stroke,
    );

    // Fixed turret silhouette & cannon barrel pointing straight up (aim direction).
    let turret_color = if cannon_ready {
        egui_colors::ACCENT_GOLD
    } else {
        egui::Color32::from_rgb(0xb8, 0x86, 0x3b)
    };
    let turret_r = size * 0.13;
    painter.circle_filled(center, turret_r, egui_colors::ET_LIMBO_PLATE);
    painter.circle_stroke(center, turret_r, egui::Stroke::new(1.3, turret_color));
    painter.line_segment(
        [
            egui::pos2(center.x, center.y - turret_r),
            egui::pos2(center.x, rect.top() + 5.0),
        ],
        egui::Stroke::new(2.2, turret_color),
    );
}

/// Render one W:ET field-dossier crew seat row with square seat badge, status LED, label, and
/// exposed/weapons pill.
fn render_crew_seat_row(ui: &mut egui::Ui, seat: &VehicleHudSeat, row_idx: usize, ts: f32) {
    let row_bg = if seat.is_local_player {
        egui_colors::ET_SCOREBOARD_SELF_ROW
    } else if row_idx.is_multiple_of(2) {
        egui_colors::ET_ROW_DARK
    } else {
        egui_colors::ET_ROW_ALT
    };
    let row_border = if seat.is_local_player {
        egui_colors::ACCENT_GOLD.gamma_multiply(0.55)
    } else {
        egui::Color32::TRANSPARENT
    };

    egui::Frame::new()
        .fill(row_bg)
        .stroke(egui::Stroke::new(1.0, row_border))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::symmetric(5, 2))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0 * ts;

                // Square seat number badge matching W:ET keycap style.
                let badge_sz = (15.0 * ts).clamp(13.0, 20.0);
                let (badge_rect, _) =
                    ui.allocate_exact_size(egui::vec2(badge_sz, badge_sz), egui::Sense::hover());
                let bp = ui.painter();
                bp.rect_filled(
                    badge_rect,
                    egui::CornerRadius::ZERO,
                    if seat.is_local_player {
                        egui::Color32::from_rgb(0x2d, 0x34, 0x28)
                    } else {
                        egui_colors::ET_FLAP_BG
                    },
                );
                bp.rect_stroke(
                    badge_rect,
                    egui::CornerRadius::ZERO,
                    egui::Stroke::new(
                        1.0,
                        if seat.is_local_player {
                            egui_colors::ACCENT_GOLD
                        } else {
                            egui_colors::ET_BORDER
                        },
                    ),
                    egui::StrokeKind::Inside,
                );
                bp.text(
                    badge_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    format!("{}", seat.index + 1),
                    egui::FontId::monospace(10.0 * ts),
                    if seat.is_local_player {
                        egui_colors::ACCENT_GOLD
                    } else if seat.occupied {
                        egui_colors::TEXT_PARCHMENT
                    } else {
                        egui_colors::TEXT_MUTED
                    },
                );

                // Recessed LED status indicator (`et_led_lamp` visual vocabulary).
                let led_sz = (8.0 * ts).clamp(7.0, 11.0);
                let (led_rect, _) =
                    ui.allocate_exact_size(egui::vec2(led_sz, led_sz), egui::Sense::hover());
                let lp = ui.painter();
                let c = led_rect.center();
                let r = led_sz * 0.45;
                lp.circle_filled(c, r + 0.8, egui_colors::ET_LIMBO_BEVEL_DARK);
                let led_color = if seat.is_local_player {
                    egui_colors::ET_LED_GREEN_ON
                } else if seat.occupied {
                    egui_colors::ACCENT_GOLD
                } else {
                    egui::Color32::from_rgb(0x2c, 0x31, 0x2d)
                };
                lp.circle_filled(c, r, led_color);

                let name_color = if seat.is_local_player {
                    egui_colors::ET_TEXT_HOVER
                } else if seat.occupied {
                    egui_colors::TEXT_PARCHMENT
                } else {
                    egui_colors::TEXT_MUTED
                };
                let mut label_text = egui::RichText::new(seat.label.to_ascii_uppercase())
                    .size(10.5 * ts)
                    .color(name_color);
                if seat.is_local_player {
                    label_text = label_text.strong();
                }
                ui.label(label_text);

                if seat.exposed {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        egui::Frame::new()
                            .fill(egui::Color32::from_rgba_unmultiplied(0xb8, 0x22, 0x1e, 48))
                            .stroke(egui::Stroke::new(
                                1.0,
                                egui_colors::ACCENT_CRIMSON.gamma_multiply(0.8),
                            ))
                            .corner_radius(egui::CornerRadius::ZERO)
                            .inner_margin(egui::Margin::symmetric(4, 0))
                            .show(ui, |ui| {
                                ui.label(
                                    egui::RichText::new("EXPOSED")
                                        .size(8.5 * ts)
                                        .strong()
                                        .color(egui::Color32::from_rgb(0xe8, 0x7c, 0x74)),
                                );
                            });
                    });
                }
            });
        });
}

/// Subtle etched brass stadia reticle drawn in First-Person Tank Gunner Optic mode.
fn render_tank_optic_reticle(ctx: &egui::Context, state: &VehicleHudState, ts: f32) {
    let rect = ctx.content_rect();
    let center = rect.center();
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Background,
        egui::Id::new("etgold_tank_optic_reticle"),
    ));
    let brass = egui::Color32::from_rgba_unmultiplied(0xd8, 0xae, 0x48, 178);
    let dim = egui::Color32::from_rgba_unmultiplied(0x13, 0x17, 0x12, 160);
    let span = 92.0 * ts;
    let gap = 14.0 * ts;

    // Horizontal stadia lines with dark outline + brass core.
    for (stroke_w, col) in [(2.6, dim), (1.2, brass)] {
        let s = egui::Stroke::new(stroke_w, col);
        painter.line_segment(
            [
                egui::pos2(center.x - span, center.y),
                egui::pos2(center.x - gap, center.y),
            ],
            s,
        );
        painter.line_segment(
            [
                egui::pos2(center.x + gap, center.y),
                egui::pos2(center.x + span, center.y),
            ],
            s,
        );
        // Bottom vertical drop-range line.
        painter.line_segment(
            [
                egui::pos2(center.x, center.y + gap),
                egui::pos2(center.x, center.y + span * 0.72),
            ],
            s,
        );
    }

    // Mil range ticks along the lower vertical stadia line.
    let tick_s = egui::Stroke::new(1.1, brass);
    for (i, half_w) in [14.0, 10.0, 6.0].into_iter().enumerate() {
        let y = center.y + gap + (i as f32 + 1.0) * 16.0 * ts;
        painter.line_segment(
            [
                egui::pos2(center.x - half_w * ts, y),
                egui::pos2(center.x + half_w * ts, y),
            ],
            tick_s,
        );
    }

    // Center chevron pip & compact reload caption.
    let status = if state.cannon_ready {
        "READY".to_owned()
    } else {
        format!("{:.1}S", state.cannon_reload_remaining_secs)
    };
    let status_color = if state.cannon_ready {
        egui_colors::ACCENT_GOLD
    } else {
        egui_colors::ACCENT_CRIMSON
    };
    painter.text(
        egui::pos2(center.x, center.y + span * 0.85),
        egui::Align2::CENTER_TOP,
        status,
        egui::FontId::monospace(10.5 * ts),
        status_color,
    );
}

/// Render the vehicle status panel, crew roster, 1P gunner optic reticle, and on-foot boarding
/// prompt while in game.
#[allow(clippy::too_many_lines)]
pub fn render_vehicle_hud_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    hud: Res<VehicleHudResource>,
    guards: VehicleHudGuards<'_>,
) {
    if *screen.get() != UiScreen::InGame || guards.hidden() {
        return;
    }
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };

    let content = ctx.content_rect();
    let vs = VirtualScreen::new(content.width(), content.height(), guards.hud_scale());
    let ts = (vs.scale / 2.0).clamp(0.75, 1.85);
    let activate_key = guards.bind_label("+activate", "F");
    let optic_key = guards.bind_label("weapalt", "MOUSE2");

    // 1. On-foot proximity boarding prompt (when next to an enterable vehicle).
    if hud.state.is_none() {
        let Some(ref nearby) = hud.nearby else {
            return;
        };
        let prompt_y = content.bottom() - vs.px(116.0);
        egui::Area::new(egui::Id::new("etgold_vehicle_board_prompt"))
            .anchor(
                egui::Align2::CENTER_BOTTOM,
                egui::vec2(0.0, -(content.bottom() - prompt_y)),
            )
            .order(egui::Order::Middle)
            .interactable(false)
            .show(ctx, |ui| {
                et_ingame_frame()
                    .fill(VEHICLE_HUD_BG)
                    .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
                    .inner_margin(egui::Margin::symmetric(10, 5))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0 * ts;
                            let (pip, _) = ui.allocate_exact_size(
                                egui::vec2(3.0, 16.0 * ts),
                                egui::Sense::hover(),
                            );
                            ui.painter().rect_filled(
                                pip,
                                egui::CornerRadius::ZERO,
                                team_accent_color(nearby.team_num),
                            );
                            render_input_hint(
                                ui,
                                &activate_key,
                                &format!("Board {}", nearby.display_name),
                                11.5 * ts,
                            );
                            ui.label(
                                egui::RichText::new(format!(
                                    "{}/{} FREE",
                                    nearby.free_seats, nearby.seat_count
                                ))
                                .monospace()
                                .size(10.0 * ts)
                                .color(egui_colors::TEXT_MUTED),
                            );
                        });
                    });
            });
        return;
    }

    let Some(ref state) = hud.state else {
        return;
    };

    // 2. First-person Tank gunner optic stadia overlay.
    if state.local_seat_role == SeatRole::DriverGunner
        && hud.camera_mode == VehicleCameraMode::FirstPerson
        && !state.destroyed
    {
        render_tank_optic_reticle(ctx, state, ts);
    }

    // 3. Vehicle telemetry, gauges, schematic, crew roster, and icon keybind strip.
    // Positioned cleanly above the stock bottom-right weapon/charge cluster (`y = 388..476` in
    // 640x480 virtual space) so nothing ever overlaps.
    let bottom_clearance = vs.px(100.0).max(96.0);
    let right_inset = vs.px(6.0).max(10.0);
    let panel_width = (256.0 * ts).clamp(220.0, 360.0);

    egui::Area::new(egui::Id::new("etgold_vehicle_hud"))
        .anchor(
            egui::Align2::RIGHT_BOTTOM,
            egui::vec2(-right_inset, -bottom_clearance),
        )
        .order(egui::Order::Middle)
        .interactable(false)
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(VEHICLE_HUD_BG)
                .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
                .corner_radius(egui::CornerRadius::ZERO)
                .inner_margin(egui::Margin::same(5))
                .show(ui, |ui| {
                    ui.set_width(panel_width);
                    ui.spacing_mut().item_spacing.y = 4.0 * ts;

                    // Signature W:ET olive-slate horizontal gradient titlebar.
                    let bar_h = (20.0 * ts).clamp(18.0, 28.0);
                    let (title_rect, _) = ui
                        .allocate_exact_size(egui::vec2(panel_width, bar_h), egui::Sense::hover());
                    paint_et_titlebar_bg(ui.painter(), title_rect, 0.48);

                    // Left team stripe inside the titlebar.
                    let stripe = egui::Rect::from_min_max(
                        title_rect.min + egui::vec2(1.0, 1.0),
                        egui::pos2(title_rect.left() + 4.0, title_rect.bottom() - 1.0),
                    );
                    ui.painter().rect_filled(
                        stripe,
                        egui::CornerRadius::ZERO,
                        team_accent_color(state.team_num),
                    );

                    let title_inner = title_rect.shrink2(egui::vec2(8.0, 1.0));
                    let mut left_ui = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(title_inner)
                            .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    );
                    left_ui.label(
                        egui::RichText::new(state.display_name.to_ascii_uppercase())
                            .size(11.5 * ts)
                            .strong()
                            .color(egui_colors::ET_TEXT_HEADER),
                    );

                    let speed_abs = state.speed_kmh.abs();
                    let speed_str = if speed_abs < 0.5 {
                        "0 KM/H".to_owned()
                    } else {
                        format!("{:+.0} KM/H", state.speed_kmh)
                    };
                    let cam_badge = match hud.camera_mode {
                        VehicleCameraMode::FirstPerson => "1P",
                        VehicleCameraMode::ThirdPerson => "3P",
                    };
                    let mut right_ui = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(title_inner)
                            .layout(egui::Layout::right_to_left(egui::Align::Center)),
                    );
                    right_ui.spacing_mut().item_spacing.x = 6.0 * ts;
                    right_ui.label(
                        egui::RichText::new(cam_badge)
                            .monospace()
                            .size(9.5 * ts)
                            .color(egui_colors::TEXT_MUTED),
                    );
                    right_ui.label(
                        egui::RichText::new(speed_str)
                            .monospace()
                            .strong()
                            .size(10.5 * ts)
                            .color(if speed_abs >= 2.0 {
                                egui_colors::ACCENT_GOLD
                            } else {
                                egui_colors::TEXT_PARCHMENT
                            }),
                    );

                    // Gauges + Tank hull/turret schematic.
                    let gauge_h = (16.0 * ts).clamp(14.0, 22.0);
                    let gauge_font = 9.5 * ts;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0 * ts;
                        if state.has_main_cannon && !state.destroyed {
                            let schematic_sz = (gauge_h * 3.0 + 8.0 * ts).clamp(48.0, 76.0);
                            paint_tank_orientation_schematic(
                                ui,
                                state.turret_rel_yaw_deg,
                                state.cannon_ready,
                                schematic_sz,
                            );
                        }

                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 4.0 * ts;
                            if state.destroyed {
                                let wreck_bg =
                                    egui::Color32::from_rgba_unmultiplied(0xb8, 0x22, 0x1e, 56);
                                egui::Frame::new()
                                    .fill(wreck_bg)
                                    .stroke(egui::Stroke::new(1.0, egui_colors::ACCENT_CRIMSON))
                                    .corner_radius(egui::CornerRadius::ZERO)
                                    .inner_margin(egui::Margin::symmetric(6, 4))
                                    .show(ui, |ui| {
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "WRECK · RESPAWN {:.1}S",
                                                state.respawn_remaining_secs
                                            ))
                                            .monospace()
                                            .strong()
                                            .size(10.0 * ts)
                                            .color(egui::Color32::from_rgb(0xf0, 0x8a, 0x82)),
                                        );
                                    });
                            } else {
                                let hp_fill = if state.health_fraction > 0.55 {
                                    egui_colors::ACCENT_COMPATIBLE
                                } else if state.health_fraction > 0.25 {
                                    egui_colors::ACCENT_GOLD
                                } else {
                                    egui_colors::ACCENT_CRIMSON
                                };
                                paint_tactical_gauge(
                                    ui,
                                    state.health_fraction,
                                    gauge_h,
                                    hp_fill,
                                    &format!("HULL  {} / {}", state.health, state.max_health),
                                    gauge_font,
                                );
                            }

                            if state.has_main_cannon {
                                let (fill, text) = if state.cannon_ready {
                                    (
                                        egui::Color32::from_rgb(0x4e, 0x62, 0x52),
                                        "CANNON  READY".to_owned(),
                                    )
                                } else if state.cannon_reload_remaining_secs > 0.05 {
                                    (
                                        egui::Color32::from_rgb(0x9b, 0x77, 0x32),
                                        format!(
                                            "RELOAD  {:.1}S",
                                            state.cannon_reload_remaining_secs
                                        ),
                                    )
                                } else {
                                    (
                                        egui::Color32::from_rgb(0x9b, 0x77, 0x32),
                                        format!(
                                            "RELOAD  {:.0}%",
                                            state.cannon_reload_fraction * 100.0
                                        ),
                                    )
                                };
                                paint_tactical_gauge(
                                    ui,
                                    state.cannon_reload_fraction,
                                    gauge_h,
                                    fill,
                                    &text,
                                    gauge_font,
                                );
                            }

                            if state.has_top_mg {
                                let (fill, text) = if state.top_mg_overheated {
                                    (egui_colors::ACCENT_CRIMSON, "TOP MG  OVERHEATED".to_owned())
                                } else {
                                    let heat_col = if state.top_mg_heat_fraction > 0.72 {
                                        egui::Color32::from_rgb(0xc6, 0x60, 0x2c)
                                    } else {
                                        egui::Color32::from_rgb(0x9a, 0x7c, 0x38)
                                    };
                                    (
                                        heat_col,
                                        format!(
                                            "TOP MG  {:.0}%",
                                            state.top_mg_heat_fraction * 100.0
                                        ),
                                    )
                                };
                                paint_tactical_gauge(
                                    ui,
                                    state.top_mg_heat_fraction,
                                    gauge_h,
                                    fill,
                                    &text,
                                    gauge_font,
                                );
                            }

                            if state.can_fire_personal_weapon {
                                ui.label(
                                    egui::RichText::new("PERSONAL WEAPONS ACTIVE")
                                        .size(9.5 * ts)
                                        .strong()
                                        .color(egui_colors::ACCENT_COMPATIBLE),
                                );
                            }
                        });
                    });

                    // Field-dossier crew roster.
                    let (sep_rect, _) =
                        ui.allocate_exact_size(egui::vec2(panel_width, 1.0), egui::Sense::hover());
                    ui.painter().rect_filled(
                        sep_rect,
                        egui::CornerRadius::ZERO,
                        egui_colors::ET_BORDER,
                    );

                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("CREW")
                                .size(9.5 * ts)
                                .strong()
                                .color(egui_colors::TEXT_MUTED),
                        );
                        let occupied = state.seats.iter().filter(|s| s.occupied).count();
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                egui::RichText::new(format!("{occupied}/{}", state.seats.len()))
                                    .monospace()
                                    .size(9.5 * ts)
                                    .color(egui_colors::TEXT_MUTED),
                            );
                        });
                    });

                    ui.spacing_mut().item_spacing.y = 2.0;
                    for (idx, seat) in state.seats.iter().enumerate() {
                        render_crew_seat_row(ui, seat, idx, ts);
                    }

                    // Compact icon-oriented keybind strip matching `spectator.rs` / `fireteam`.
                    ui.add_space(2.0);
                    let (foot_sep, _) =
                        ui.allocate_exact_size(egui::vec2(panel_width, 1.0), egui::Sense::hover());
                    ui.painter().rect_filled(
                        foot_sep,
                        egui::CornerRadius::ZERO,
                        egui_colors::ET_TITLE_BORDER,
                    );

                    let hint_size = 9.5 * ts;
                    let seat_keys = format!("1-{}", state.seats.len());
                    if state.local_seat_role.is_driver() {
                        let cam_action = match hud.camera_mode {
                            VehicleCameraMode::FirstPerson => "Chase",
                            VehicleCameraMode::ThirdPerson => {
                                if state.local_seat_role == SeatRole::DriverGunner {
                                    "Optic"
                                } else {
                                    "1P Cam"
                                }
                            }
                        };
                        render_input_hint_row(
                            ui,
                            &[
                                (activate_key.as_str(), "Exit"),
                                (seat_keys.as_str(), "Seat"),
                                (optic_key.as_str(), cam_action),
                            ],
                            hint_size,
                        );
                    } else if !state.can_fire_personal_weapon {
                        render_input_hint_row(
                            ui,
                            &[
                                (activate_key.as_str(), "Exit"),
                                (seat_keys.as_str(), "Seat"),
                            ],
                            hint_size,
                        );
                    } else {
                        render_input_hint_row(ui, &[(activate_key.as_str(), "Exit")], hint_size);
                    }
                });
        });
}

/// Bevy plugin wiring the Native vehicle HUD into [`crate::ui::EtUiPlugin`].
#[derive(Debug, Default, Clone, Copy)]
pub struct VehicleHudPlugin;

impl Plugin for VehicleHudPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<VehicleHudResource>()
            .add_systems(Update, sync_vehicle_hud_system)
            .add_systems(EguiPrimaryContextPass, render_vehicle_hud_system);
    }
}
