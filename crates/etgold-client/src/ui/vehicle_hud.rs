//! Bevy + egui HUD overlay for Native drivable multi-crew vehicles (issue #58 / plan §7b.3).
//!
//! Displays vehicle name, hull health bar, speed (km/h), seat occupancy list (highlighting the
//! local player's seat and exposed seats), Tank main cannon reload / top-MG heat gauges, and
//! wreck respawn timer whenever the local player occupies an `ET_VEHICLE`.

use bevy::prelude::*;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};
use etgold_cgame::{VehicleCameraMode, VehicleHudState, build_vehicle_hud};

use crate::bridge::ClientGameSession;
use crate::ui::state::UiScreen;
use crate::ui::theme::et_ingame_frame;

/// Live vehicle HUD state synced from `ClientGameSession` snapshots.
#[derive(Resource, Debug, Default, Clone)]
pub struct VehicleHudResource {
    /// Current vehicle HUD view-model (`None` when on foot).
    pub state: Option<VehicleHudState>,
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
        return;
    };
    let Some(snap) = session.cgame.interpolator.snap() else {
        hud.state = None;
        return;
    };
    hud.state = build_vehicle_hud(&snap.player_state, &snap.entities, snap.server_time);
}

/// Render the vehicle status, seat occupancy, and weapon gauges panel while in game.
pub fn render_vehicle_hud_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    hud: Res<VehicleHudResource>,
) {
    if *screen.get() != UiScreen::InGame {
        return;
    }
    let Some(ref state) = hud.state else {
        return;
    };
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };

    egui::Area::new(egui::Id::new("etgold_vehicle_hud"))
        .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-18.0, -18.0))
        .interactable(false)
        .show(ctx, |ui| {
            et_ingame_frame().show(ui, |ui| {
                ui.set_min_width(240.0);
                ui.horizontal(|ui| {
                    ui.strong(state.display_name);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(format!("{:+.0} km/h", state.speed_kmh));
                    });
                });

                ui.add_space(4.0);
                if state.destroyed {
                    ui.colored_label(
                        egui::Color32::from_rgb(235, 90, 75),
                        format!("WRECK — Respawn in {:.1}s", state.respawn_remaining_secs),
                    );
                } else {
                    let hp_color = if state.health_fraction > 0.55 {
                        egui::Color32::from_rgb(95, 205, 110)
                    } else if state.health_fraction > 0.25 {
                        egui::Color32::from_rgb(235, 185, 65)
                    } else {
                        egui::Color32::from_rgb(235, 80, 70)
                    };
                    ui.add(
                        egui::ProgressBar::new(state.health_fraction)
                            .fill(hp_color)
                            .text(format!("HULL {}/{}", state.health, state.max_health)),
                    );
                }

                if state.has_main_cannon {
                    ui.add_space(3.0);
                    let label = if state.cannon_ready {
                        "MAIN CANNON: READY".to_owned()
                    } else {
                        format!(
                            "MAIN CANNON: {:.0}%",
                            state.cannon_reload_fraction * 100.0
                        )
                    };
                    ui.add(
                        egui::ProgressBar::new(state.cannon_reload_fraction)
                            .fill(if state.cannon_ready {
                                egui::Color32::from_rgb(100, 195, 240)
                            } else {
                                egui::Color32::from_rgb(180, 140, 70)
                            })
                            .text(label),
                    );
                }

                if state.has_top_mg {
                    ui.add_space(3.0);
                    let heat_label = if state.top_mg_overheated {
                        "TOP MG: OVERHEATED!".to_owned()
                    } else {
                        format!("TOP MG HEAT: {:.0}%", state.top_mg_heat_fraction * 100.0)
                    };
                    ui.add(
                        egui::ProgressBar::new(state.top_mg_heat_fraction)
                            .fill(if state.top_mg_overheated {
                                egui::Color32::from_rgb(235, 70, 60)
                            } else {
                                egui::Color32::from_rgb(225, 145, 55)
                            })
                            .text(heat_label),
                    );
                }

                if state.can_fire_personal_weapon {
                    ui.add_space(3.0);
                    ui.colored_label(
                        egui::Color32::from_rgb(150, 215, 160),
                        "Rear Bed: Personal Weapons Active",
                    );
                }

                ui.add_space(5.0);
                ui.separator();
                ui.small("CREW SEATS");
                for seat in &state.seats {
                    let marker = if seat.is_local_player {
                        ">"
                    } else if seat.occupied {
                        "*"
                    } else {
                        "-"
                    };
                    let suffix = if seat.exposed { " [EXPOSED]" } else { "" };
                    let text = format!("{marker} [{}] {}{suffix}", seat.index + 1, seat.label);
                    if seat.is_local_player {
                        ui.colored_label(egui::Color32::from_rgb(245, 220, 115), text);
                    } else if seat.occupied {
                        ui.label(text);
                    } else {
                        ui.weak(text);
                    }
                }

                ui.add_space(4.0);
                let cam_label = match hud.camera_mode {
                    VehicleCameraMode::FirstPerson => "1P",
                    VehicleCameraMode::ThirdPerson => "3P",
                };
                ui.weak(format!("[F] Exit  |  seat <N> Switch  |  Cam: {cam_label}"));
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
