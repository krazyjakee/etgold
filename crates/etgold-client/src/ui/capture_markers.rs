//! Restrained 2D screen-projected tactical capture-point badges (`A`, `B`, ...) in the 2003 W:ET
//! palette (#164).
//!
//! Badges project above each capture point's 3D flagpole (`et_to_bevy_pos`), fade smoothly near
//! the screen center so aiming/scoping is never obstructed, clamp by distance, and honor both
//! `cg_drawObjectiveMarkers` and `cg_draw2D 0`.

use std::collections::HashMap;
use std::fmt::Write as _;

use bevy::prelude::*;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};
use etgold_cgame::{GameStateKind, Team as CgTeam};
use etgold_cvar::CvarFlags;
use etgold_physics::EntityFlags;

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::render::coords::et_to_bevy_pos;
use crate::ui::command_map::guidance::{has_guidance, world_targets};
use crate::ui::command_map::{
    CommandMapData, MapTextures, action_art, action_label, objective_breathe_alpha,
    write_map_distance,
};
use crate::ui::fireteam::viewport_to_egui_pos;
use crate::ui::state::{CvarStore, UiOverlays, UiScreen};
use crate::ui::theme::egui_colors;

/// Cvar controlling in-world 2D projected capture-point tactical badges (`1` = enabled).
pub const CG_DRAW_OBJECTIVE_MARKERS: &str = "cg_drawObjectiveMarkers";

/// Maximum 3D world distance (Quake units, ~104 m) at which projected badges remain visible.
pub const CAPTURE_MARKER_MAX_DIST_UNITS: f32 = 4096.0;

/// Z-up height offset (Quake units) placing the projected badge cleanly above the 144-unit pole.
pub const CAPTURE_MARKER_Z_OFFSET: f32 = 156.0;

/// Converts a capture-point Z-up origin to the Bevy Y-up anchor just above its 3D flagpole.
#[inline]
#[must_use]
pub fn capture_marker_world_pos(origin_et: glam::Vec3) -> Vec3 {
    et_to_bevy_pos(origin_et + glam::Vec3::new(0.0, 0.0, CAPTURE_MARKER_Z_OFFSET))
}

/// Smooth center-screen opacity fade so badges near the crosshair never obstruct aiming or
/// scoped optics (`0.12` at screen center -> `1.0` outside the clear aiming cone).
#[must_use]
pub fn center_screen_fade_alpha(
    screen_pos: egui::Pos2,
    screen_center: egui::Pos2,
    viewport_min_dim: f32,
    zooming: bool,
) -> f32 {
    if !viewport_min_dim.is_finite() || viewport_min_dim <= 0.0 {
        return 1.0;
    }
    let dist = screen_pos.distance(screen_center);
    let inner = (viewport_min_dim * if zooming { 0.09 } else { 0.045 }).clamp(24.0, 96.0);
    let outer = (viewport_min_dim * if zooming { 0.24 } else { 0.14 }).clamp(72.0, 260.0);
    let min_alpha = if zooming { 0.0 } else { 0.12 };
    if dist <= inner {
        return min_alpha;
    }
    if dist >= outer {
        return 1.0;
    }
    let t = ((dist - inner) / (outer - inner)).clamp(0.0, 1.0);
    let smooth = t * t * (3.0 - 2.0 * t);
    min_alpha + (1.0 - min_alpha) * smooth
}

/// Distance attenuation factor (`1.0` nearby, smoothly fading to `0.0` beyond
/// [`CAPTURE_MARKER_MAX_DIST_UNITS`]).
#[must_use]
pub fn distance_fade_alpha(dist_units: f32) -> f32 {
    if !dist_units.is_finite() || dist_units < 0.0 || dist_units > CAPTURE_MARKER_MAX_DIST_UNITS {
        return 0.0;
    }
    let fade_start = CAPTURE_MARKER_MAX_DIST_UNITS * 0.78;
    if dist_units <= fade_start {
        1.0
    } else {
        (1.0 - (dist_units - fade_start) / (CAPTURE_MARKER_MAX_DIST_UNITS - fade_start))
            .clamp(0.0, 1.0)
    }
}

/// Gate deciding whether 2D projected capture-point badges should render on this frame.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub const fn should_draw_capture_markers(
    in_game: bool,
    frame_active: bool,
    show_limbo: bool,
    show_scoreboard: bool,
    intermission: bool,
    objectives_active: bool,
    draw_2d: bool,
    draw_objective_markers: bool,
) -> bool {
    in_game
        && frame_active
        && !show_limbo
        && !show_scoreboard
        && !intermission
        && objectives_active
        && draw_2d
        && draw_objective_markers
}

#[derive(Default)]
pub struct CaptureMarkerCvarCache {
    generation: Option<u64>,
    draw_2d: bool,
    draw_markers: bool,
    draw_unit: i32,
    occupied: Vec<egui::Rect>,
    anchor_positions: HashMap<usize, glam::Vec3>,
    label_cache: Vec<(Option<&'static str>, String, String)>,
    scratch: String,
}

impl CaptureMarkerCvarCache {
    fn refresh(&mut self, reg: &etgold_cvar::CvarRegistry) {
        let generation = reg.generation();
        if self.generation == Some(generation) {
            return;
        }
        self.generation = Some(generation);
        self.draw_2d = reg.get_i32("cg_draw2D").unwrap_or(1) != 0;
        self.draw_markers = reg.get_i32(CG_DRAW_OBJECTIVE_MARKERS).unwrap_or(1) != 0;
        self.draw_unit = reg.get_i32("cg_drawUnit").unwrap_or(0);
    }

    fn cached_base_label(&mut self, tag: Option<&'static str>, raw: &str) -> &str {
        if let Some(pos) = self
            .label_cache
            .iter()
            .position(|(t, r, _)| *t == tag && r == raw)
        {
            return self.label_cache[pos].2.as_str();
        }
        if self.label_cache.len() >= 64 {
            self.label_cache.clear();
        }
        let clean = etgold_cvar::strip_colors(raw);
        let sanitized: String = clean
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .take(24)
            .collect();
        let formatted = if sanitized.is_empty() {
            String::new()
        } else {
            action_label(tag, &sanitized)
        };
        self.label_cache.push((tag, raw.to_owned(), formatted));
        self.label_cache
            .last()
            .map_or("", |(_, _, formatted)| formatted.as_str())
    }
}

fn scale_alpha(color: egui::Color32, alpha: f32) -> egui::Color32 {
    color.gamma_multiply(alpha.clamp(0.0, 1.0))
}

/// Registers `cg_drawObjectiveMarkers` (`1` = enabled) on startup.
pub fn register_capture_marker_cvars_system(mut cvars: ResMut<CvarStore>) {
    let _ = cvars
        .0
        .register(CG_DRAW_OBJECTIVE_MARKERS, "1", CvarFlags::ARCHIVE);
}

/// Projects nearby territory and mission objectives with the same badge and aim fade.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) fn render_capture_markers_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    overlays: Res<UiOverlays>,
    frame: Res<LiveFrame>,
    session: Res<ClientGameSession>,
    cvars: Res<CvarStore>,
    time: Option<Res<Time<Real>>>,
    mut cvar_cache: Local<CaptureMarkerCvarCache>,
    map: Res<CommandMapData>,
    mut textures: Local<MapTextures>,
    anchors: Query<(&crate::render::bsp_loader::InlineBrushModel, &Transform)>,
    cameras: Query<
        (&Camera, &GlobalTransform),
        (
            With<Camera3d>,
            Without<crate::render::SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
) {
    let state = &session.cgame.state;
    cvar_cache.refresh(&cvars.0);
    if !should_draw_capture_markers(
        *screen.get() == UiScreen::InGame,
        frame.active,
        overlays.show_limbo,
        overlays.show_scoreboard,
        state.match_info.game_state == GameStateKind::Intermission,
        has_guidance(state),
        cvar_cache.draw_2d,
        cvar_cache.draw_markers,
    ) {
        return;
    }
    let Some((camera, cam_tf)) = cameras
        .iter()
        .filter(|(c, _)| c.is_active)
        .min_by_key(|(c, _)| c.order)
    else {
        return;
    };
    if map.is_changed() || textures.synced.is_none() {
        textures.sync(&mut contexts, &map);
    }
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };

    let ps = session.cgame.prediction.predicted_player_state();
    let viewer_origin = ps.origin;
    let zooming = ps.e_flags as u32 & EntityFlags::ZOOMING.bits() != 0;
    let content = ctx.content_rect();
    let screen_center = content.center();
    let min_dim = content.width().min(content.height());
    let target_scale = camera.target_scaling_factor().unwrap_or(1.0);
    let pixels_per_point = ctx.pixels_per_point();
    let now_secs = time.as_deref().map_or(0.0, Time::elapsed_secs_f64);
    let draw_unit = cvar_cache.draw_unit;
    let team = CgTeam::from_i32(i32::from(
        ps.persistant
            .get(etgold_physics::pmove::PERS_TEAM)
            .copied()
            .unwrap_or(3),
    ));

    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Background,
        egui::Id::new("etgold_capture_point_markers"),
    ));

    cvar_cache.occupied.clear();
    let mut anchors_built = false;
    world_targets(state, team, viewer_origin, frame.cg_time_ms, |mut pt| {
        if let Some(index) = pt.anchor {
            if !anchors_built {
                cvar_cache.anchor_positions.clear();
                for (b, coach) in &anchors {
                    cvar_cache
                        .anchor_positions
                        .entry(b.model_index)
                        .or_insert_with(|| {
                            crate::render::coords::bevy_to_et_pos(coach.translation)
                        });
                }
                anchors_built = true;
            }
            if let Some(&pos) = cvar_cache.anchor_positions.get(&index) {
                pt.origin = pos;
            }
        }
        if !pt.origin.is_finite() {
            return;
        }
        let dist_units = pt.origin.distance(viewer_origin);
        let dist_alpha = distance_fade_alpha(dist_units);
        if dist_alpha <= 0.01 {
            return;
        }
        let world_bevy = capture_marker_world_pos(pt.origin);
        let Ok(vp) = camera.world_to_viewport(cam_tf, world_bevy) else {
            return;
        };
        let screen_pos = viewport_to_egui_pos(vp, target_scale, pixels_per_point);
        if !content.expand(24.0).contains(screen_pos) {
            return;
        }
        // Keep single-letter badges compact. Bound and measure longer map-supplied labels.
        let base_label = cvar_cache.cached_base_label(pt.tag, pt.label);
        if base_label.is_empty() {
            return;
        }
        let label = if let Some(seconds) = pt.seconds {
            let mut s = String::with_capacity(base_label.len() + 6);
            s.push_str(base_label);
            let _ = write!(s, " {seconds}s");
            s
        } else {
            base_label.to_owned()
        };
        let symbol = action_art(pt.tag).and_then(|path| textures.icons.get(path));
        let inset = if symbol.is_some() { 18. } else { 0. };
        let font = egui::FontId::monospace(11.0);
        let galley = painter.layout_no_wrap(label, font, egui::Color32::PLACEHOLDER);
        let width = galley.size().x;
        let box_size = egui::vec2((width + inset + 10.).max(22.), 20.);
        let mut badge = egui::Rect::from_center_size(screen_pos, box_size);
        if box_size.x > 22. {
            // Adjacent objectives can project to the same pixel. Include the distance
            // line and allow at most two rows of displacement from the anchor.
            let Some(rect) = [0., -36., 36., -72., 72.].into_iter().find_map(|dy| {
                let rect = badge.translate(egui::vec2(0., dy));
                (content.contains(rect.center())
                    && !cvar_cache.occupied.iter().any(|r| r.intersects(rect)))
                .then_some(rect)
            }) else {
                return;
            };
            badge = rect;
        }
        // A long label must fade before its leading edge crosses the reticle.
        let aim_pos = if box_size.x > 22. {
            badge.clamp(screen_center)
        } else {
            screen_pos
        };
        let center_alpha = center_screen_fade_alpha(aim_pos, screen_center, min_dim, zooming);
        let alpha = (dist_alpha * center_alpha).clamp(0.0, 1.0);
        if alpha <= 0.02 {
            return;
        }

        if box_size.x > 22. {
            cvar_cache.occupied.push(badge.expand2(egui::vec2(2., 14.)));
        }
        let contested = pt.contested;
        let cut_off = pt.cut_off;
        let pct = pt.progress * 100.;
        let accent = match pt.owner {
            CgTeam::Axis => egui_colors::ACCENT_CRIMSON,
            CgTeam::Allies => egui_colors::ACCENT_ALLIES,
            CgTeam::Free | CgTeam::Spectator => egui_colors::TEXT_MUTED,
        };
        let border_col =
            if cut_off || pt.priority == crate::ui::command_map::MapIconPriority::Urgent {
                scale_alpha(egui_colors::ACCENT_URGENT, alpha)
            } else if contested {
                let pulse = 0.55 + 0.45 * objective_breathe_alpha(now_secs, true);
                scale_alpha(egui_colors::ACCENT_GOLD, alpha * pulse)
            } else {
                scale_alpha(egui_colors::ET_BORDER, alpha)
            };

        painter.rect_filled(
            badge,
            egui::CornerRadius::ZERO,
            scale_alpha(egui_colors::ET_WINDOW_INGAME_BG, alpha),
        );
        // 2px faction accent bar along the top edge.
        let top_bar = egui::Rect::from_min_max(
            badge.left_top() + egui::vec2(1.0, 1.0),
            egui::pos2(badge.right() - 1.0, badge.top() + 3.0),
        );
        painter.rect_filled(
            top_bar,
            egui::CornerRadius::ZERO,
            scale_alpha(accent, alpha),
        );
        painter.rect_stroke(
            badge,
            egui::CornerRadius::ZERO,
            egui::Stroke::new(1.0, border_col),
            egui::StrokeKind::Inside,
        );

        let letter_col = if cut_off {
            scale_alpha(egui_colors::ACCENT_URGENT, alpha)
        } else if contested {
            scale_alpha(egui_colors::ACCENT_GOLD, alpha)
        } else {
            scale_alpha(egui_colors::TEXT_PARCHMENT, alpha)
        };
        if let Some(&texture) = symbol {
            painter.image(
                texture,
                egui::Rect::from_center_size(
                    badge.left_center() + egui::vec2(11., 1.),
                    egui::Vec2::splat(16.),
                ),
                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
                scale_alpha(egui::Color32::WHITE, alpha),
            );
        }
        let text_pos = egui::Align2::CENTER_CENTER
            .anchor_size(badge.center() + egui::vec2(inset * 0.5, 1.0), galley.size())
            .min;
        painter.galley(text_pos, galley, letter_col);

        // Subtle bottom progress strip inside the badge while actively capturing.
        if pct > 1.0 && pct < 99.5 {
            let cap_col = match pt.capturing {
                CgTeam::Axis => egui_colors::ACCENT_CRIMSON,
                CgTeam::Allies => egui_colors::ACCENT_ALLIES,
                CgTeam::Free | CgTeam::Spectator => egui_colors::ACCENT_GOLD,
            };
            let fill_w = ((badge.width() - 2.0) * (pct / 100.0).clamp(0.0, 1.0)).max(1.0);
            let prog = egui::Rect::from_min_max(
                egui::pos2(badge.left() + 1.0, badge.bottom() - 2.5),
                egui::pos2(badge.left() + 1.0 + fill_w, badge.bottom() - 1.0),
            );
            painter.rect_filled(prog, egui::CornerRadius::ZERO, scale_alpha(cap_col, alpha));
        }

        // Compact distance readout (and cut-off tag) underneath when not faded near crosshair.
        if alpha >= 0.35 {
            cvar_cache.scratch.clear();
            write_map_distance(&mut cvar_cache.scratch, dist_units, draw_unit);
            if cut_off {
                cvar_cache.scratch.push_str(" !");
            }
            painter.text(
                egui::pos2(badge.center().x, badge.bottom() + 6.5),
                egui::Align2::CENTER_CENTER,
                cvar_cache.scratch.as_str(),
                egui::FontId::monospace(8.5),
                scale_alpha(
                    if cut_off {
                        egui_colors::ACCENT_URGENT
                    } else {
                        egui_colors::TEXT_PARCHMENT
                    },
                    alpha * 0.9,
                ),
            );
        }
    });
}

/// Bevy plugin for 2D screen-projected territory capture-point tactical badges (#164).
pub struct CaptureMarkersPlugin;

impl Plugin for CaptureMarkersPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Startup, register_capture_marker_cvars_system)
            .add_systems(EguiPrimaryContextPass, render_capture_markers_system);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn center_screen_fade_protects_crosshair_and_scopes() {
        let center = egui::pos2(960.0, 540.0);
        let at_center = center_screen_fade_alpha(center, center, 1080.0, false);
        let mid = center_screen_fade_alpha(egui::pos2(1055.0, 540.0), center, 1080.0, false);
        let far = center_screen_fade_alpha(egui::pos2(1260.0, 540.0), center, 1080.0, false);
        assert!(at_center <= 0.15);
        assert!(mid > at_center && mid < far);
        assert!((far - 1.0).abs() < 1e-4);

        // Scoped / zooming completely clears the center optics area.
        assert_eq!(center_screen_fade_alpha(center, center, 1080.0, true), 0.0);
        let zoomed_mid = center_screen_fade_alpha(egui::pos2(1055.0, 540.0), center, 1080.0, true);
        assert!(zoomed_mid < mid);
    }

    #[test]
    fn marker_gates_suppress_on_cg_draw2d_zero_and_cvar_zero() {
        assert!(should_draw_capture_markers(
            true, true, false, false, false, true, true, true
        ));
        // `cg_draw2D 0` suppresses badges.
        assert!(!should_draw_capture_markers(
            true, true, false, false, false, true, false, true
        ));
        // `cg_drawObjectiveMarkers 0` suppresses badges.
        assert!(!should_draw_capture_markers(
            true, true, false, false, false, true, true, false
        ));
        // Distance attenuation clamps past CAPTURE_MARKER_MAX_DIST_UNITS.
        assert_eq!(distance_fade_alpha(512.0), 1.0);
        assert!(distance_fade_alpha(CAPTURE_MARKER_MAX_DIST_UNITS * 0.9) > 0.0);
        assert!(distance_fade_alpha(CAPTURE_MARKER_MAX_DIST_UNITS * 0.9) < 1.0);
        assert_eq!(
            distance_fade_alpha(CAPTURE_MARKER_MAX_DIST_UNITS + 10.0),
            0.0
        );

        // Z-up -> Bevy Y-up mapping elevates marker above the flagpole.
        let world = capture_marker_world_pos(glam::Vec3::new(100.0, -250.0, 40.0));
        assert_eq!(
            world,
            Vec3::new(100.0, 40.0 + CAPTURE_MARKER_Z_OFFSET, 250.0)
        );
    }
}
