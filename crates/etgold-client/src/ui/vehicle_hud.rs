//! Bevy + egui HUD overlay for Native drivable multi-crew vehicles.
//!
//! Matches ETGold's authentic Wolfenstein: Enemy Territory / ET:Legacy visual language:
//! - Translucent olive-charcoal HUD container (`CornerRadius::ZERO`, 1px `ET_BORDER` hairline)
//! - Signature olive-slate horizontal gradient titlebar (`paint_et_titlebar_bg`) with team accent
//!   bar and monospace telemetry
//! - Sharp-cornered recessed tactical gauges (`ET_FLAP_BG` track, 1px `ET_BORDER`, muted W:ET
//!   palette: `ACCENT_COMPATIBLE`, `ACCENT_GOLD`, `ACCENT_CRIMSON`)
//! - Top-down Tank hull-vs-turret orientation schematic so drivers immediately read hull heading
//!   relative to turret aim
//! - Crew roster with player names, alternating `ET_ROW_DARK`/`ET_ROW_ALT` rows,
//!   `ET_SCOREBOARD_SELF_ROW` highlight, recessed LED status lamps, and crimson `EXPOSED` pills
//! - Compact icon-oriented keybind hints (`crate::ui::input_hints`) resolved from `KeyBindTable`
//! - On-foot proximity boarding prompt (`[F] Board Battle Tank`) and 1P Tank gunner reload caption
//! - Scales with `VirtualScreen` (`cg_hudScale`), avoids overlapping the stock bottom-right weapon
//!   cluster, and hides cleanly under Limbo, Scoreboard, Console, Settings, In-Game Menu,
//!   Debriefing, and `cg_draw2D 0`.

mod paint;

use std::borrow::Cow;
use std::collections::BTreeMap;

use bevy::prelude::*;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};
use etgold_cgame::{
    PlayerInfo, VehicleCameraMode, VehicleHudState, build_vehicle_hud_with_registry,
};
use etgold_net::{ET_VEHICLE, VehicleNetState, decode_entity_vehicle_def_id};
use etgold_physics::{OrientedBox, PERS_TEAM, STAT_HEALTH, SeatRole, VehicleDefId};
use paint::{
    paint_tactical_gauge, paint_tank_orientation_schematic, render_crew_seat_row,
    render_tank_optic_reticle,
};

use crate::bridge::ClientGameSession;
use crate::i18n::{tr_fmt, tr_shared};
use crate::input::KeyBindTable;
use crate::ui::debriefing::DebriefingState;
use crate::ui::ingame_menu::IngameMenuState;
use crate::ui::input_hints::{render_input_hint, render_input_hint_row};
use crate::ui::state::{CvarStore, HudViewModel, UiOverlays, UiScreen};
use crate::ui::theme::{egui_colors, et_ingame_frame, paint_et_titlebar_bg};
use crate::ui::virtual_screen::VirtualScreen;

/// Boardable centre distance (Quake units), matching `etgold_server::VEHICLE_ENTER_RADIUS`.
const BOARD_PROMPT_RADIUS: f32 = 220.0;

/// Boardable hull-surface reach (Quake units), matching `etgold_server::VEHICLE_ENTER_REACH` so
/// long hulls (e.g. Jagdpanther, Opel Blitz) show the boarding prompt from the nose and rear too.
const BOARD_PROMPT_REACH: f32 = 96.0;

/// Plain, single-line crew name for both HUDs. A pending or colour-only name still
/// identifies an occupied seat by client slot.
pub(crate) fn vehicle_crew_name(slot: u8, player: Option<&PlayerInfo>) -> Cow<'_, str> {
    let name = player.map_or("", |p| p.clean_name.trim());
    if name.is_empty() {
        Cow::Owned(format!("#{slot}"))
    } else if name.chars().nth(24).is_some() || name.contains(char::is_control) {
        Cow::Owned(crate::ui::compass::truncate_caption(name, 24).replace(char::is_control, " "))
    } else {
        Cow::Borrowed(name)
    }
}

/// Closest distance (Quake units) from `player_origin` to a vehicle's oriented hull box (`0.0`
/// when inside), matching `etgold_server`'s `hull_closest_point` boarding reach check.
#[must_use]
pub(crate) fn vehicle_boarding_surface_distance(
    origin: glam::Vec3,
    hull_angles: glam::Vec3,
    hull_mins: glam::Vec3,
    hull_maxs: glam::Vec3,
    player_origin: glam::Vec3,
) -> Option<f32> {
    if !player_origin.is_finite() {
        return None;
    }
    let obb = OrientedBox::new(origin, hull_angles, hull_mins, hull_maxs)?;
    let rel = player_origin - obb.center;
    let mut closest = obb.center;
    for (axis, half) in obb.axes.iter().zip(obb.half_extents.to_array()) {
        closest += *axis * rel.dot(*axis).clamp(-half, half);
    }
    closest.is_finite().then(|| closest.distance(player_origin))
}

/// Team affiliation displayed on the boarding prompt / HUD: active crew's team when occupied
/// (so a commandeered enemy vehicle displays the capturing team's accent), else the spawn team.
#[must_use]
pub(crate) fn vehicle_display_team(
    net: &VehicleNetState,
    players: &BTreeMap<i32, PlayerInfo>,
) -> i32 {
    for &cid in net.occupants.iter().flatten() {
        if let Some(info) = players.get(&i32::from(cid)) {
            let team = info.team as i32;
            if team == 1 || team == 2 {
                return team;
            }
        }
    }
    net.team_num
}

/// Translucent olive-charcoal HUD panel fill matching `fireteam/overlay.rs` and `HUD_BG`.
const VEHICLE_HUD_BG: egui::Color32 = egui::Color32::from_rgba_premultiplied(28, 34, 29, 212);

/// Returns `true` when `player_team` may not board `net` because spectators cannot board or an
/// opposing-team occupant is currently aboard. Unoccupied enemy vehicles remain boardable.
#[must_use]
pub(crate) fn vehicle_blocked_by_enemy_crew(
    net: &VehicleNetState,
    player_team: i32,
    players: &BTreeMap<i32, PlayerInfo>,
) -> bool {
    if player_team == 3 {
        return true;
    }
    if player_team != 1 && player_team != 2 {
        return false;
    }
    let mut saw_occupant = false;
    let mut saw_known_team = false;
    for &cid in net.occupants.iter().flatten() {
        saw_occupant = true;
        if let Some(info) = players.get(&i32::from(cid)) {
            let occ_team = info.team as i32;
            if occ_team == 1 || occ_team == 2 {
                saw_known_team = true;
                if occ_team != player_team {
                    return true;
                }
            }
        }
    }
    saw_occupant && !saw_known_team && net.team_num != 0 && net.team_num != player_team
}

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
    /// Effective team accent for the currently occupied vehicle (local crew team when seated in a
    /// commandeered enemy vehicle, else the vehicle's spawn team).
    pub active_team_num: i32,
    /// Nearest boardable vehicle while on foot (`None` when seated, dead, or out of range).
    pub nearby: Option<NearbyBoardableVehicle>,
    /// Active vehicle camera mode (first-person optic vs third-person chase).
    pub camera_mode: VehicleCameraMode,
}

/// Per-system cache gating snapshot-derived vehicle HUD rebuilds and proximity scans.
#[derive(Default)]
pub struct VehicleHudSyncCache {
    last_snap: Option<(i32, i32, u64, usize)>,
    snap_has_vehicles: bool,
    last_nearby_key: Option<((i32, i32, u64, usize), [u32; 3], bool, i32)>,
}

/// Sync [`VehicleHudResource`] from the latest interpolated network snapshot.
pub fn sync_vehicle_hud_system(
    session: Option<Res<ClientGameSession>>,
    mut hud: ResMut<VehicleHudResource>,
    mut cache: Local<VehicleHudSyncCache>,
) {
    let Some(session) = session else {
        cache.last_snap = None;
        cache.snap_has_vehicles = false;
        cache.last_nearby_key = None;
        if hud.state.is_some() {
            hud.state = None;
        }
        if hud.nearby.is_some() {
            hud.nearby = None;
        }
        return;
    };
    let Some(snap) = session.cgame.interpolator.snap() else {
        cache.last_snap = None;
        cache.snap_has_vehicles = false;
        cache.last_nearby_key = None;
        if hud.state.is_some() {
            hud.state = None;
        }
        if hud.nearby.is_some() {
            hud.nearby = None;
        }
        return;
    };
    let snap_key = (
        snap.server_time,
        snap.message_num,
        session.cgame.state.vehicle_defs_revision,
        std::ptr::from_ref(snap) as usize,
    );
    if cache.last_snap != Some(snap_key) {
        cache.last_snap = Some(snap_key);
        cache.snap_has_vehicles = snap.entities.iter().any(|es| es.e_type == ET_VEHICLE);
        let new_state = build_vehicle_hud_with_registry(
            &snap.player_state,
            &snap.entities,
            snap.server_time,
            &session.cgame.state.vehicle_defs,
        );
        let seated_team = new_state.as_ref().map_or(0, |s| {
            let pt = i32::from(snap.player_state.persistant[PERS_TEAM]);
            if pt == 1 || pt == 2 { pt } else { s.team_num }
        });
        if hud.active_team_num != seated_team {
            hud.active_team_num = seated_team;
        }
        if new_state.is_some() || hud.state.is_some() {
            hud.state = new_state;
        }
    }
    let seated = session.cgame.prediction.seated_vehicle();
    let third_person_cvar = session.cgame.view.settings.third_person != 0;
    let camera_mode = match seated {
        Some(s) => s.camera_mode(third_person_cvar, session.cgame.vehicle_driver_first_person),
        None if third_person_cvar => VehicleCameraMode::ThirdPerson,
        None => VehicleCameraMode::FirstPerson,
    };
    if hud.camera_mode != camera_mode {
        hud.camera_mode = camera_mode;
    }

    // When seated, sync predicted hull/turret yaw and speed into the HUD so the schematic and
    // speedometer respond at full frame rate without snapshot quantization lag.
    if let (Some(state), Some(local)) = (hud.state.as_ref(), seated)
        && local.vehicle_entity_num == state.vehicle_entity_num
    {
        let hull_yaw = local.state.hull_angles.y;
        let turret_yaw = local.state.turret_yaw;
        let turret_rel = etgold_physics::shortest_deg_delta(hull_yaw, turret_yaw);
        let speed_kmh = local.state.forward_speed() * (3.6 / 32.0);
        if (state.hull_yaw_deg != hull_yaw
            || state.turret_yaw_deg != turret_yaw
            || state.turret_rel_yaw_deg != turret_rel
            || state.speed_kmh != speed_kmh)
            && let Some(state) = hud.state.as_mut()
        {
            state.hull_yaw_deg = hull_yaw;
            state.turret_yaw_deg = turret_yaw;
            state.turret_rel_yaw_deg = turret_rel;
            state.speed_kmh = speed_kmh;
        }
    }

    // When on foot and alive, check for a nearby boardable vehicle to show the interact prompt.
    if hud.state.is_some() {
        cache.last_nearby_key = None;
        if hud.nearby.is_some() {
            hud.nearby = None;
        }
        return;
    }
    if !cache.snap_has_vehicles {
        cache.last_nearby_key = None;
        if hud.nearby.is_some() {
            hud.nearby = None;
        }
        return;
    }
    let ps = session.cgame.prediction.predicted_player_state();
    let alive = ps.stats.get(STAT_HEALTH).copied().map_or(0, i32::from) > 0;
    let player_team = i32::from(ps.persistant[PERS_TEAM]);
    let origin_bits = [
        ps.origin.x.to_bits(),
        ps.origin.y.to_bits(),
        ps.origin.z.to_bits(),
    ];
    let nearby_key = (snap_key, origin_bits, alive, player_team);
    if cache.last_nearby_key == Some(nearby_key) {
        return;
    }
    cache.last_nearby_key = Some(nearby_key);
    if !alive {
        if hud.nearby.is_some() {
            hud.nearby = None;
        }
        return;
    }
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
        if vehicle_blocked_by_enemy_crew(&net, player_team, &session.cgame.state.players) {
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
        let centre_dist = net.origin.distance(ps.origin);
        let surface_dist = vehicle_boarding_surface_distance(
            net.origin,
            net.hull_angles,
            spec.hull_mins,
            spec.hull_maxs,
            ps.origin,
        )
        .unwrap_or(centre_dist);
        if (surface_dist <= BOARD_PROMPT_REACH || centre_dist <= BOARD_PROMPT_RADIUS)
            && best.as_ref().is_none_or(|(d, _)| surface_dist < *d)
        {
            best = Some((
                surface_dist,
                NearbyBoardableVehicle {
                    display_name: spec.display_name.clone(),
                    team_num: vehicle_display_team(&net, &session.cgame.state.players),
                    free_seats,
                    seat_count,
                },
            ));
        }
    }
    let new_nearby = best.map(|(_, v)| v);
    if hud.nearby != new_nearby {
        hud.nearby = new_nearby;
    }
}

/// Optional UI/modal guards checked to hide the vehicle HUD whenever menus or `cg_draw2D 0` cover
/// the viewport.
#[derive(bevy::ecs::system::SystemParam)]
pub struct VehicleHudGuards<'w> {
    hints: crate::ui::controller_nav::PadHints<'w>,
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
        if let Some(style) = self.hints.style()
            && let Some(key) = self
                .binds
                .as_deref()
                .and_then(|b| crate::ui::controller_ui::pad_key_for_command(b, command))
        {
            return style.short_label(key).to_owned();
        }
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

/// Render the vehicle status panel, crew roster, 1P gunner optic reticle, and on-foot boarding
/// prompt while in game.
#[allow(clippy::too_many_lines)]
pub fn render_vehicle_hud_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    hud: Res<VehicleHudResource>,
    session: Option<Res<ClientGameSession>>,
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
                                &tr_fmt("Board %s", &[nearby.display_name.as_str()]),
                                11.5 * ts,
                            );
                            let free = nearby.free_seats.to_string();
                            let total = nearby.seat_count.to_string();
                            ui.label(
                                egui::RichText::new(tr_fmt("%s/%s FREE", &[&free, &total]))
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

    // 2. First-person Tank gunner optic reload caption.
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
                        team_accent_color(hud.active_team_num),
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
                                state.turret_yaw_limits_deg,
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
                                        let secs = format!("{:.1}", state.respawn_remaining_secs);
                                        ui.label(
                                            egui::RichText::new(tr_fmt(
                                                "WRECK · RESPAWN %sS",
                                                &[&secs],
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
                                let hp = state.health.to_string();
                                let max_hp = state.max_health.to_string();
                                paint_tactical_gauge(
                                    ui,
                                    state.health_fraction,
                                    gauge_h,
                                    hp_fill,
                                    &tr_fmt("HULL  %s / %s", &[&hp, &max_hp]),
                                    gauge_font,
                                );
                            }

                            if state.has_main_cannon {
                                let (fill, text) = if state.cannon_ready {
                                    (
                                        egui::Color32::from_rgb(0x4e, 0x62, 0x52),
                                        tr_shared("CANNON  READY").to_string(),
                                    )
                                } else if state.cannon_reload_remaining_secs > 0.05 {
                                    let secs = format!("{:.1}", state.cannon_reload_remaining_secs);
                                    (
                                        egui::Color32::from_rgb(0x9b, 0x77, 0x32),
                                        tr_fmt("RELOAD  %sS", &[&secs]),
                                    )
                                } else {
                                    let pct =
                                        format!("{:.0}", state.cannon_reload_fraction * 100.0);
                                    (
                                        egui::Color32::from_rgb(0x9b, 0x77, 0x32),
                                        tr_fmt("RELOAD  %s%", &[&pct]),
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
                                    (
                                        egui_colors::ACCENT_CRIMSON,
                                        tr_shared("TOP MG  OVERHEATED").to_string(),
                                    )
                                } else {
                                    let heat_col = if state.top_mg_heat_fraction > 0.72 {
                                        egui::Color32::from_rgb(0xc6, 0x60, 0x2c)
                                    } else {
                                        egui::Color32::from_rgb(0x9a, 0x7c, 0x38)
                                    };
                                    let pct = format!("{:.0}", state.top_mg_heat_fraction * 100.0);
                                    (heat_col, tr_fmt("TOP MG  %s%", &[&pct]))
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
                                    egui::RichText::new(
                                        tr_shared("PERSONAL WEAPONS ACTIVE").as_ref(),
                                    )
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
                            egui::RichText::new(tr_shared("CREW").as_ref())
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
                        let name = seat.occupant_client.map(|slot| {
                            let player = session
                                .as_ref()
                                .and_then(|s| s.cgame.state.players.get(&i32::from(slot)));
                            vehicle_crew_name(slot, player)
                        });
                        render_crew_seat_row(ui, seat, name.as_deref(), idx, ts);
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
                    let exit_label = tr_shared("Exit");
                    let seat_label = tr_shared("Seat");
                    if state.allows_chase_camera {
                        let cam_action = match hud.camera_mode {
                            VehicleCameraMode::FirstPerson => tr_shared("Chase"),
                            VehicleCameraMode::ThirdPerson => {
                                if state.local_seat_role == SeatRole::DriverGunner {
                                    tr_shared("Optic")
                                } else {
                                    tr_shared("1P Cam")
                                }
                            }
                        };
                        render_input_hint_row(
                            ui,
                            &[
                                (activate_key.as_str(), exit_label.as_ref()),
                                (seat_keys.as_str(), seat_label.as_ref()),
                                (optic_key.as_str(), cam_action.as_ref()),
                            ],
                            hint_size,
                        );
                    } else if !state.can_fire_personal_weapon {
                        render_input_hint_row(
                            ui,
                            &[
                                (activate_key.as_str(), exit_label.as_ref()),
                                (seat_keys.as_str(), seat_label.as_ref()),
                            ],
                            hint_size,
                        );
                    } else {
                        render_input_hint_row(
                            ui,
                            &[(activate_key.as_str(), exit_label.as_ref())],
                            hint_size,
                        );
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

#[cfg(test)]
mod tests {
    use super::*;

    fn player_on_team(client_num: i32, team: i32) -> PlayerInfo {
        PlayerInfo::parse_configstring(client_num, &format!(r"n\P{client_num}\t\{team}"))
            .expect("player info")
    }

    #[test]
    fn crew_names_are_single_line_and_fall_back_to_the_client_slot() {
        let mut player = player_on_team(75, 2);
        player.clean_name = "  River\nStone  ".to_owned();
        assert_eq!(vehicle_crew_name(75, Some(&player)), "River Stone");
        player.clean_name = "é".repeat(25);
        let clipped = vehicle_crew_name(75, Some(&player));
        assert_eq!(clipped.chars().count(), 24);
        assert!(clipped.ends_with('…'));
        player.clean_name = " ".to_owned();
        assert_eq!(vehicle_crew_name(75, Some(&player)), "#75");
        assert_eq!(vehicle_crew_name(0, None), "#0");
    }

    #[test]
    fn enemy_vehicle_boarding_is_allowed_unless_enemy_crew_is_aboard() {
        let mut players = BTreeMap::new();
        players.insert(0, player_on_team(0, 1));
        players.insert(1, player_on_team(1, 2));

        let mut axis_tank = VehicleNetState {
            team_num: 1,
            seat_count: 2,
            ..Default::default()
        };

        // Unoccupied Axis tank is boardable by Allies (2) and Axis (1), never by spectators (3).
        assert!(!vehicle_blocked_by_enemy_crew(&axis_tank, 2, &players));
        assert!(!vehicle_blocked_by_enemy_crew(&axis_tank, 1, &players));
        assert!(vehicle_blocked_by_enemy_crew(&axis_tank, 3, &players));

        // Occupied by an Axis driver: blocked for Allies, allowed for Axis.
        axis_tank.occupants[0] = Some(0);
        assert!(vehicle_blocked_by_enemy_crew(&axis_tank, 2, &players));
        assert!(!vehicle_blocked_by_enemy_crew(&axis_tank, 1, &players));

        // Commandeered by an Allied driver: allowed for Allies, blocked for Axis.
        axis_tank.occupants[0] = Some(1);
        assert!(!vehicle_blocked_by_enemy_crew(&axis_tank, 2, &players));
        assert!(vehicle_blocked_by_enemy_crew(&axis_tank, 1, &players));
        assert_eq!(vehicle_display_team(&axis_tank, &players), 2);
    }

    #[test]
    fn boarding_surface_distance_reaches_long_hull_nose_beyond_centre_radius() {
        // Jagdpanther-sized hull: nose at +158, tail at -176.
        let hull_mins = glam::Vec3::new(-176.0, -78.0, 0.0);
        let hull_maxs = glam::Vec3::new(158.0, 78.0, 124.0);
        let origin = glam::Vec3::ZERO;
        let angles = glam::Vec3::ZERO;

        // Player standing 70u ahead of the nose: 228u from centre (> 220u) but 70u from hull
        // surface (<= 96u BOARD_PROMPT_REACH).
        let at_nose = glam::Vec3::new(228.0, 0.0, 24.0);
        let surface_dist =
            vehicle_boarding_surface_distance(origin, angles, hull_mins, hull_maxs, at_nose)
                .expect("finite distance");
        assert!(origin.distance(at_nose) > BOARD_PROMPT_RADIUS);
        assert!(
            (surface_dist - 70.0).abs() < 0.01,
            "expected 70u from nose, got {surface_dist}"
        );
        assert!(surface_dist <= BOARD_PROMPT_REACH);

        // Player well past the reach threshold is rejected.
        let far_away = glam::Vec3::new(320.0, 0.0, 24.0);
        let far_dist =
            vehicle_boarding_surface_distance(origin, angles, hull_mins, hull_maxs, far_away)
                .expect("finite distance");
        assert!(far_dist > BOARD_PROMPT_REACH);
    }
}
