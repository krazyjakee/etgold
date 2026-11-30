//! HUD visibility gating and offline Map Explorer / FreeCam status overlay.

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::render::{FreeCamController, LoadedMapAssets, bevy_to_et_pos};
use crate::ui::hud_layout::HudLayout;
use crate::ui::ingame_menu::IngameMenuState;
use crate::ui::state::{CvarStore, HudViewModel, UiOverlays, UiScreen};
use crate::ui::theme::{egui_colors, et_ingame_frame};

use super::HudRoot;

#[must_use]
pub fn is_offline_map_explorer(
    session: Option<&ClientGameSession>,
    frame: Option<&LiveFrame>,
) -> bool {
    if session.is_none() && frame.is_none() {
        return false;
    }
    let connected = session.is_some_and(ClientGameSession::is_connected);
    let live_replay = frame.is_some_and(|f| f.active);
    !connected && !live_replay
}

/// Shows the native combat HUD exclusively in `UiScreen::InGame` during live matches/replays
/// (or deterministic HUD previews where `hud.feedback.playing` is set) when Limbo and Debriefing
/// aren't covering the viewport and `cg_draw2D` is on (hidden during offline Map Explorer sessions
/// unless the HUD editor is active).
#[allow(clippy::too_many_arguments)]
pub fn update_hud_visibility_system(
    screen: Res<State<UiScreen>>,
    overlays: Res<UiOverlays>,
    hud: Option<Res<HudViewModel>>,
    debriefing: Option<Res<crate::ui::debriefing::DebriefingState>>,
    layout: Option<Res<HudLayout>>,
    session: Option<Res<ClientGameSession>>,
    frame: Option<Res<LiveFrame>>,
    mut root_q: Query<&mut Visibility, With<HudRoot>>,
) {
    let preview_playing = hud.as_deref().is_some_and(|h| h.feedback.playing);
    let offline_explorer =
        is_offline_map_explorer(session.as_deref(), frame.as_deref()) && !preview_playing;
    let (draw_2d, editing) = layout.map_or((true, false), |l| (l.draw_2d, l.editing));
    let debrief_open = debriefing.as_deref().is_some_and(|d| d.show);
    let in_game = *screen.get() == UiScreen::InGame
        && !overlays.show_limbo
        && !debrief_open
        && (!offline_explorer || editing);
    let visible = crate::ui::hud_layout::draw_2d_gate(in_game, draw_2d || editing, false).0;
    for mut vis in &mut root_q {
        vis.set_if_neq(if visible {
            Visibility::Visible
        } else {
            Visibility::Hidden
        });
    }
}

/// Optional in-game overlay resources checked to hide the offline Map Explorer HUD when
/// modal overlays or a live/sample combat HUD are active.
#[derive(bevy::ecs::system::SystemParam)]
pub struct MapExplorerGuards<'w> {
    hud: Option<Res<'w, HudViewModel>>,
    layout: Option<Res<'w, HudLayout>>,
    debriefing: Option<Res<'w, crate::ui::debriefing::DebriefingState>>,
    ingame_menu: Option<Res<'w, IngameMenuState>>,
}

/// Renders a clean ET:Legacy-styled Map Explorer overlay (map name, ET Z-up coordinates,
/// smoothed FPS, and flight controls hint) during offline map exploration.
#[allow(clippy::too_many_arguments)]
pub fn render_map_explorer_overlay_system(
    mut contexts: EguiContexts,
    time: Res<Time>,
    screen: Res<State<UiScreen>>,
    overlays: Res<UiOverlays>,
    guards: MapExplorerGuards<'_>,
    session: Option<Res<ClientGameSession>>,
    frame: Option<Res<LiveFrame>>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    cvars: Option<Res<CvarStore>>,
    cameras: Query<&Transform, (With<Camera3d>, With<FreeCamController>)>,
    mut smoothed_fps: Local<f32>,
) {
    let dt = time.delta_secs();
    if dt > 0.0 {
        let instant = 1.0 / dt;
        if *smoothed_fps <= 0.0 {
            *smoothed_fps = instant;
        } else {
            *smoothed_fps += (instant - *smoothed_fps) * (dt * 6.0).min(1.0);
        }
    }

    if *screen.get() != UiScreen::InGame
        || !is_offline_map_explorer(session.as_deref(), frame.as_deref())
        || guards.hud.as_deref().is_some_and(|h| h.feedback.playing)
        || overlays.show_console
        || overlays.show_settings
        || overlays.show_limbo
        || overlays.show_scoreboard
        || guards.debriefing.as_deref().is_some_and(|d| d.show)
        || guards.layout.as_deref().is_some_and(|l| l.editing)
        || guards.ingame_menu.as_deref().is_some_and(|m| m.open)
        || cvars
            .as_deref()
            .and_then(|c| c.0.get_i32("cg_draw2D"))
            .is_some_and(|v| v == 0)
    {
        return;
    }

    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };

    let map_name = loaded_map
        .as_deref()
        .and_then(|m| m.map_name.as_deref())
        .unwrap_or("No map loaded");
    let cam_et = cameras
        .iter()
        .next()
        .map(|tf| bevy_to_et_pos(tf.translation));
    let fps_display = smoothed_fps.round().max(0.0) as u32;

    egui::Area::new(egui::Id::new("etgold_map_explorer_hud"))
        .anchor(egui::Align2::LEFT_TOP, egui::vec2(14.0, 14.0))
        .interactable(false)
        .show(ctx, |ui| {
            et_ingame_frame().show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.label(
                        egui::RichText::new("MAP EXPLORER")
                            .size(11.5)
                            .strong()
                            .color(egui_colors::ACCENT_GOLD),
                    );
                    ui.label(
                        egui::RichText::new(map_name)
                            .size(12.5)
                            .strong()
                            .color(egui_colors::TEXT_PARCHMENT),
                    );
                    ui.label(
                        egui::RichText::new(format!("{fps_display} FPS"))
                            .size(11.0)
                            .monospace()
                            .color(egui_colors::TEXT_MUTED),
                    );
                });
                if let Some(pos) = cam_et {
                    ui.label(
                        egui::RichText::new(format!(
                            "Pos: ({:.0}, {:.0}, {:.0})",
                            pos.x, pos.y, pos.z
                        ))
                        .size(11.0)
                        .monospace()
                        .color(egui_colors::TEXT_MUTED),
                    );
                }
            });
        });

    egui::Area::new(egui::Id::new("etgold_map_explorer_controls"))
        .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -12.0))
        .interactable(false)
        .show(ctx, |ui| {
            et_ingame_frame().show(ui, |ui| {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(concat!(
                            "WASD Move  •  Space/E Up  •  Ctrl/C Down  •  ",
                            "Shift Boost  •  Alt Slow  •  Mouse Look  •  Esc Menu"
                        ))
                        .size(11.0)
                        .color(egui_colors::ET_TEXT_BUTTON),
                    )
                    .extend(),
                );
            });
        });
}
