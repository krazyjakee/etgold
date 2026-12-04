//! W:ET compass minimap & expanded automap (ET:Legacy `CG_DrawNewCompass`,
//! `CG_DrawAutoMap`, `CG_DrawExpandedAutoMap`).
//!
//! Replaces the old text compass strip: the `levelshots/<map>_cc` image is drawn inside the
//! stock `compass` rectangle (round, or square with `cg_compassStyle & 1`), centred on the
//! predicted player origin and rotated so the view points up (unless `COMPASS_POINT_TOWARD_NORTH`),
//! with teammates, the fireteam, objectives, spawn flags, landmines and cardinal markers.
//! `MapZoomIn` / `MapZoomOut` change `cg_automapZoom`, `ToggleAutoMap` hides it, and holding
//! `+mapexpand` slides in the north-up expanded automap. Without a levelshot the map falls back
//! to a dark disc with icons only; without mapcoords it uses a spawn / objective bounding box.

use bevy::prelude::*;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};
use etgold_cgame::GameStateKind;
use glam::Vec2;

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::ui::command_map::{
    AUTOMAP_ZOOM_DEFAULT, AutomapState, CommandMapData, LiveMapView, MapIcon, MapIconKind,
    MapIconPriority, MapPaintOptions, MapPaintScratch, MapProjection, MapShape, MapTextures,
    PrimaryObjectiveSummary, collect_map_icons_into, format_map_distance, objective_breathe_alpha,
    paint_active_capture_zone_bar, paint_map_background, paint_map_icons,
    primary_objective_summary, priority_accent_color,
};
use crate::ui::fireteam::{FireteamTable, fireteam_of};
use crate::ui::hud::layout;
use crate::ui::state::{CvarStore, HudViewModel, UiOverlays, UiScreen};
use crate::ui::theme::egui_colors;
use crate::ui::virtual_screen::{HAnchor, VAnchor, VRect, VirtualScreen};

/// `CC_2D_W` / `CC_2D_H`: expanded automap size.
pub const EXPANDED_SIZE: f32 = 352.0;
/// `AUTOMAP_PLAYER_ICON_SIZE` (virtual units).
pub const AUTOMAP_ICON_SIZE: f32 = 5.0;

/// `cg_compassStyle` bit: square compass.
pub const COMPASS_SQUARE: i32 = 1;
/// `cg_compassStyle` bit: decorated ring (`gfx/2d/compass`).
pub const COMPASS_DECOR: i32 = 16;
/// `cg_compassStyle` bit: cardinal point markers.
pub const COMPASS_CARDINAL_POINTS: i32 = 64;
/// `cg_compassStyle` bit: map stays north-up, the player arrow rotates.
pub const COMPASS_POINT_TOWARD_NORTH: i32 = 256;

/// Compass cardinal / intercardinal labels and bearings.
pub const CARDINALS: [(&str, f32); 8] = [
    ("N", 0.0),
    ("NE", 45.0),
    ("E", 90.0),
    ("SE", 135.0),
    ("S", 180.0),
    ("SW", 225.0),
    ("W", 270.0),
    ("NW", 315.0),
];

/// Heading (degrees clockwise from north) of a Q3 view yaw (counter-clockwise from +X).
#[must_use]
pub fn heading_deg(yaw_deg: f32) -> f32 {
    (90.0 - yaw_deg).rem_euclid(360.0)
}

/// Screen angle (degrees clockwise from "up") of a world `bearing` on the compass.
#[must_use]
pub fn compass_screen_angle(bearing: f32, yaw_deg: f32, north_up: bool) -> f32 {
    if north_up {
        bearing.rem_euclid(360.0)
    } else {
        (bearing - heading_deg(yaw_deg)).rem_euclid(360.0)
    }
}

/// Unit offset (y-down screen) for a screen angle measured clockwise from up.
#[must_use]
pub fn screen_dir(angle_deg: f32) -> Vec2 {
    let a = angle_deg.to_radians();
    Vec2::new(a.sin(), -a.cos())
}

fn egui_pos(v: Vec2) -> egui::Pos2 {
    egui::pos2(v.x, v.y)
}

fn resolve_hud_scale(cvar: Option<f32>, hud: Option<&HudViewModel>) -> f32 {
    let vm = hud
        .map(|h| h.hud_scale)
        .filter(|s| s.is_finite() && *s > 0.0);
    match (cvar, vm) {
        (Some(c), _) if (c - 1.0).abs() > f32::EPSILON => c,
        (_, Some(v)) if (v - 1.0).abs() > f32::EPSILON => v,
        (Some(c), _) => c,
        (None, Some(v)) => v,
        (None, None) => 1.0,
    }
}

/// Resolves the active HUD scale (`cg_hudScale` cvar / [`HudViewModel::hud_scale`]) so the
/// compass stays aligned with `hud_editor` when `cg_hudScale != 1.0`.
#[must_use]
pub fn compass_hud_scale(cvars: &etgold_cvar::CvarRegistry, hud: Option<&HudViewModel>) -> f32 {
    let cvar = cvars
        .get_f32("cg_hudScale")
        .filter(|s| s.is_finite() && *s > 0.0);
    resolve_hud_scale(cvar, hud)
}

/// Generation-keyed compass cvar cache so steady-state frames skip `BTreeMap` name lookups.
#[derive(Default)]
struct CompassCvarCache {
    generation: Option<u64>,
    draw_2d: bool,
    draw_compass: bool,
    hud_scale: Option<f32>,
    draw_unit: i32,
    style: i32,
    zoom: f32,
    spawns: bool,
    edge_scale: f32,
}

impl CompassCvarCache {
    fn refresh(&mut self, reg: &etgold_cvar::CvarRegistry) {
        let generation = reg.generation();
        if self.generation == Some(generation) {
            return;
        }
        self.generation = Some(generation);
        self.draw_2d = reg.get_i32("cg_draw2D").unwrap_or(1) != 0;
        self.draw_compass = reg.get_i32("cg_drawCompass").unwrap_or(1) != 0;
        self.hud_scale = reg
            .get_f32("cg_hudScale")
            .filter(|s| s.is_finite() && *s > 0.0);
        self.draw_unit = reg.get_i32("cg_drawUnit").unwrap_or(0);
        self.style = reg
            .get_i32("cg_compassStyle")
            .unwrap_or(COMPASS_DECOR | COMPASS_CARDINAL_POINTS);
        self.zoom = reg
            .get_f32("cg_automapZoom")
            .filter(|z| z.is_finite() && *z > 0.0)
            .unwrap_or(AUTOMAP_ZOOM_DEFAULT);
        self.spawns = reg.get_i32("cg_drawSpawnpoints").unwrap_or(1) != 0;
        self.edge_scale = reg.get_f32("cg_compassIconsEdgeScale").unwrap_or(0.75);
    }
}

/// Per-frame state reused by [`render_compass_system`] (egui texture ids synced only when the
/// command map art changes, plus scratch buffers so steady-state frames do not allocate).
#[derive(Default)]
pub struct CompassCache {
    textures: MapTextures,
    live: LiveMapView,
    icons: Vec<MapIcon>,
    scratch: MapPaintScratch,
    expanded_scratch: MapPaintScratch,
    cvars: CompassCvarCache,
}

/// Truncates a map caption cleanly to at most `max_chars` characters, appending an ellipsis when
/// clipped.
#[must_use]
pub fn truncate_caption(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if max_chars == 0 {
        return String::new();
    }
    let count = trimmed.chars().count();
    if count <= max_chars {
        return trimmed.to_owned();
    }
    if max_chars == 1 {
        return "…".to_owned();
    }
    let mut out: String = trimmed.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

/// Title shown on the header tab above the compass objective caption.
const OBJECTIVE_CAPTION_TITLE: &str = "NEXT OBJECTIVE";

/// Lays out the "NEXT OBJECTIVE" title shown on the caption's header tab.
fn layout_objective_title(
    painter: &egui::Painter,
    vs: &VirtualScreen,
) -> std::sync::Arc<egui::Galley> {
    let font = egui::FontId::proportional(vs.px(4.4).clamp(7.5, 10.0));
    painter.layout_no_wrap(
        OBJECTIVE_CAPTION_TITLE.to_owned(),
        font,
        egui_colors::TEXT_MUTED,
    )
}

/// Total height of the header tab for a laid-out title galley.
fn objective_title_tab_height(galley: &egui::Galley) -> f32 {
    galley.size().y + OBJECTIVE_TAB_PAD_Y * 2.0
}

const OBJECTIVE_TAB_PAD_X: f32 = 4.0;
const OBJECTIVE_TAB_PAD_Y: f32 = 1.5;

/// Draws a compact olive header tab ("NEXT OBJECTIVE") hanging off the caption's top-left edge.
/// The caption is pushed down by the tab's height so the tab clears the compass bezel.
fn paint_compass_objective_title_tab(
    painter: &egui::Painter,
    caption: egui::Rect,
    galley: std::sync::Arc<egui::Galley>,
) {
    let pad_x = OBJECTIVE_TAB_PAD_X;
    let pad_y = OBJECTIVE_TAB_PAD_Y;
    let size = egui::vec2(
        (galley.size().x + pad_x * 2.0).min(caption.width()),
        objective_title_tab_height(&galley),
    );
    let tab = egui::Rect::from_min_size(egui::pos2(caption.left(), caption.top() - size.y), size);
    painter.rect_filled(tab, egui::CornerRadius::ZERO, egui_colors::ET_HEADER_OLIVE);
    let edge = egui::Stroke::new(
        1.0,
        egui::Color32::from_rgba_unmultiplied(120, 124, 118, 128),
    );
    // Outline the top and sides only so the tab reads as part of the caption box below it.
    let (l, r, t, b) = (
        tab.left() + 0.5,
        tab.right() - 0.5,
        tab.top() + 0.5,
        tab.bottom(),
    );
    painter.line_segment([egui::pos2(l, b), egui::pos2(l, t)], edge);
    painter.line_segment([egui::pos2(l, t), egui::pos2(r, t)], edge);
    painter.line_segment([egui::pos2(r, t), egui::pos2(r, b)], edge);
    painter.galley(
        egui::pos2(tab.left() + pad_x, tab.top() + pad_y),
        galley,
        egui_colors::TEXT_MUTED,
    );
}

/// Draws a sleek, minimal primary-objective caption directly below the compass bezel (fits within
/// the 20-virtual-px gap between the stock compass and round timer without cluttering the world).
fn paint_compass_objective_caption(
    painter: &egui::Painter,
    outer: egui::Rect,
    obj: &PrimaryObjectiveSummary,
    draw_unit: i32,
    now_secs: f64,
    vs: &VirtualScreen,
) {
    let h = vs.px(14.0).max(16.0);
    let w = outer.width().max(vs.px(116.0));
    let title = layout_objective_title(painter, vs);
    // Sit the caption a fixed 2 virtual units above the stock round timer (which starts 24 units
    // below the bezel) so the gap is identical at every resolution. The title tab grows upwards
    // into the empty corner beside the round bezel; the caption body never rises above it.
    let top = (outer.bottom() + vs.px(22.0) - h).max(outer.bottom() + vs.px(2.0));
    let rect = egui::Rect::from_min_size(egui::pos2(outer.right() - w, top), egui::vec2(w, h));
    let urgent = obj.priority == MapIconPriority::Urgent;
    let accent = priority_accent_color(obj.priority);
    let breathe = objective_breathe_alpha(now_secs, urgent);
    let accent_a = (breathe.clamp(0.0, 1.0) * 255.0).round() as u8;
    let accent_live =
        egui::Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), accent_a);

    painter.rect_filled(
        rect,
        egui::CornerRadius::ZERO,
        egui::Color32::from_rgba_unmultiplied(10, 14, 10, 188),
    );
    painter.rect_stroke(
        rect,
        egui::CornerRadius::ZERO,
        egui::Stroke::new(
            1.0,
            egui::Color32::from_rgba_unmultiplied(120, 124, 118, 128),
        ),
        egui::StrokeKind::Inside,
    );
    paint_compass_objective_title_tab(painter, rect, title);
    // Subtle left accent bar indicating primary (gold) or urgent (crimson-amber) priority.
    let bar = egui::Rect::from_min_max(
        rect.left_top(),
        egui::pos2(rect.left() + 2.5, rect.bottom()),
    );
    painter.rect_filled(bar, egui::CornerRadius::ZERO, accent_live);

    // Breathing tactical dot.
    let dot_center = egui::pos2(rect.left() + 8.5, rect.center().y);
    painter.circle_filled(dot_center, 2.3, accent_live);

    let font_px = vs.px(6.6).clamp(9.0, 13.0);
    let font = egui::FontId::proportional(font_px);
    let dist_text = format_map_distance(obj.distance_units, draw_unit);
    let dist_galley = painter.layout_no_wrap(dist_text, font.clone(), egui_colors::ET_TEXT_HEADER);
    let dist_w = dist_galley.size().x;
    let pad_r = 5.0;
    let name_x = dot_center.x + 6.0;
    let avail_name_w = (rect.right() - pad_r - dist_w - 6.0 - name_x).max(20.0);
    let approx_chars = ((avail_name_w / (font_px * 0.56)).floor() as usize).clamp(6, 26);
    let display_name = if matches!(obj.tag, "DEFEND" | "CUT OFF" | "CAPTURE") {
        format!("{}: {}", obj.tag, obj.name)
    } else {
        obj.name.clone()
    };
    let label = truncate_caption(&display_name, approx_chars);
    let name_color = if urgent {
        accent
    } else {
        egui_colors::TEXT_PARCHMENT
    };

    painter.text(
        egui::pos2(name_x, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        font,
        name_color,
    );
    painter.galley(
        egui::pos2(
            rect.right() - pad_r - dist_w,
            rect.center().y - dist_galley.size().y * 0.5,
        ),
        dist_galley,
        egui_colors::ET_TEXT_HEADER,
    );
}

/// Per-frame pass flags deciding which compass-layer overlays draw (#53):
/// `(draw_compass, draw_expanded, draw_capture_bar)`.
///
/// The active territory capture-zone HUD bar draws whenever 2D HUD rendering is enabled and the
/// local player stands inside a capture zone, even if the compass itself is hidden
/// (`cg_drawCompass 0`, `ToggleAutoMap`, or hidden in the HUD editor).
#[must_use]
pub const fn compass_pass_flags(
    draw_2d: bool,
    draw_compass_cvar: bool,
    automap_visible: bool,
    automap_expanded: bool,
    has_compass_placement: bool,
    has_active_capture_zone: bool,
) -> (bool, bool, bool) {
    let draw_compass = draw_compass_cvar && automap_visible && has_compass_placement;
    let draw_capture_bar = draw_2d && has_active_capture_zone;
    (draw_compass, automap_expanded, draw_capture_bar)
}

/// Screen-space rectangle for the top-center active territory capture-zone progress bar (#53).
#[must_use]
pub fn active_capture_zone_bar_rect(content: egui::Rect, vs: &VirtualScreen) -> egui::Rect {
    let bar_w = vs.px(196.0).max(160.0);
    let bar_h = vs.px(24.0).max(20.0);
    egui::Rect::from_center_size(
        egui::pos2(content.center().x, content.top() + vs.px(52.0)),
        egui::vec2(bar_w, bar_h),
    )
}

/// Screen-space rectangle for the active capture-zone bar stacked cleanly beneath the top-of-HUD
/// `"territory_status"` strip (`territory_status_rect`) with zero overlap at any `cg_hudScale` or
/// aspect ratio (#163).
#[must_use]
pub fn active_capture_zone_bar_rect_stacked(
    content: egui::Rect,
    vs: &VirtualScreen,
    territory_status_rect: Option<egui::Rect>,
) -> egui::Rect {
    let base = active_capture_zone_bar_rect(content, vs);
    let Some(status) = territory_status_rect else {
        return base;
    };
    let horiz_overlap = base.left() < status.right() && base.right() > status.left();
    if !horiz_overlap || status.top() >= content.center().y {
        return base;
    }
    let min_top = status.bottom() + vs.px(4.0).max(4.0);
    if base.top() >= min_top {
        base
    } else {
        egui::Rect::from_min_size(egui::pos2(base.left(), min_top), base.size())
    }
}

/// Draws the compass minimap and, while `+mapexpand` is held, the expanded automap.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn render_compass_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    overlays: Res<UiOverlays>,
    frame: Res<LiveFrame>,
    session: Res<ClientGameSession>,
    cvars: Res<CvarStore>,
    hud: Option<Res<HudViewModel>>,
    automap: Res<AutomapState>,
    data: Res<CommandMapData>,
    fireteams: Res<FireteamTable>,
    layout: Res<crate::ui::hud_layout::HudLayout>,
    mortar: Option<Res<crate::ui::hud_extras::MortarTracker>>,
    time: Option<Res<Time<Real>>>,
    mut cache: Local<CompassCache>,
) {
    if data.is_changed() {
        cache.textures.synced = None;
    }
    let state = &session.cgame.state;
    if *screen.get() != UiScreen::InGame
        || !frame.active
        || overlays.show_limbo
        || state.match_info.game_state == GameStateKind::Intermission
    {
        return;
    }
    // Placement comes from the HUD layout registry (`edithud`); `None` when hidden or `cg_draw2D 0`.
    let placement = layout.place("compass", layout::COMPASS);
    cache.cvars.refresh(&cvars.0);
    let (draw_compass, draw_expanded, draw_capture_bar) = compass_pass_flags(
        cache.cvars.draw_2d,
        cache.cvars.draw_compass,
        automap.visible,
        automap.expanded,
        placement.is_some(),
        state.active_capture_zone.is_some(),
    );
    if !draw_compass && !draw_expanded && !draw_capture_bar {
        return;
    }
    let CompassCache {
        textures,
        live,
        icons,
        scratch,
        expanded_scratch,
        cvars: cvar_cache,
    } = &mut *cache;
    if (draw_compass || draw_expanded) && (data.is_changed() || textures.synced.is_none()) {
        textures.sync(&mut contexts, &data);
    }
    let textures = &*textures;
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let content = ctx.content_rect();
    let hud_scale = resolve_hud_scale(cvar_cache.hud_scale, hud.as_deref());
    let vs = VirtualScreen::new(content.width(), content.height(), hud_scale);
    let now_secs = time.as_deref().map_or(0.0, Time::elapsed_secs_f64);
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Background,
        egui::Id::new("etgold_compass"),
    ));
    // Paint the independent active territory capture-zone HUD bar before checking whether the
    // compass/automap is hidden, so players who hide the compass still see capture progress (#53).
    if draw_capture_bar && let Some(zone) = state.active_capture_zone.as_ref() {
        let status_rect = state.territory.is_active().then(|| {
            let ov = state.territory.map_overlay_ref();
            let has_dom = ov.hold_team.is_some() && ov.hold_progress_pct > 0;
            crate::ui::territory_hud::territory_status_occupied_rect(content, &vs, &layout, has_dom)
        });
        let bar_rect = active_capture_zone_bar_rect_stacked(content, &vs, status_rect.flatten());
        paint_active_capture_zone_bar(&painter, bar_rect, zone, now_secs);
    }
    if !draw_compass && !draw_expanded {
        return;
    }
    let draw_unit = cvar_cache.draw_unit;
    live.refresh(&session);
    let live = &*live;
    let coords = data.effective_coords(state);
    let style = cvar_cache.style;
    let zoom = cvar_cache.zoom;
    let spawns = cvar_cache.spawns;
    let edge_scale = cvar_cache.edge_scale;
    let fireteams = fireteams.fireteams(state);
    let fireteam =
        fireteam_of(&fireteams, live.local_client).map_or(&[][..], |f| f.members.as_slice());
    let mortar_marker = mortar.as_deref().and_then(|m| m.impact_marker());
    collect_map_icons_into(icons, state, live, fireteam, spawns, false);
    // `CG_DrawMortarMarker`: where the followed Soldier's last shell landed.
    if let Some(marker) = mortar_marker.as_ref() {
        icons.push(MapIcon::mortar_impact(marker, live.team));
    }
    let primary = primary_objective_summary(icons, live.origin.truncate());
    let icon_px = vs.px(AUTOMAP_ICON_SIZE).max(4.0);

    if draw_compass {
        let anchor = placement.unwrap_or(crate::ui::hud::HudAnchor {
            rect: layout::COMPASS,
            h: HAnchor::Right,
            v: VAnchor::Top,
        });
        let r = vs.to_screen(anchor.rect, anchor.h, anchor.v);
        let outer =
            egui::Rect::from_min_size(content.min + egui::vec2(r.x, r.y), egui::vec2(r.w, r.h))
                .shrink(vs.px(4.0));
        // The decor ring is drawn 1.25x the map area (`CG_DrawCircleCompassCase`).
        let inner = egui::Rect::from_center_size(outer.center(), outer.size() / 1.25);
        let square = style & COMPASS_SQUARE != 0;
        let north_up = style & COMPASS_POINT_TOWARD_NORTH != 0;
        let shape = if square {
            MapShape::Rect(inner)
        } else {
            MapShape::Circle {
                center: inner.center(),
                radius: inner.width() * 0.5,
            }
        };

        if style & COMPASS_DECOR != 0 {
            if let Some(tex) = textures.icons.get("gfx/2d/compass") {
                painter.image(
                    *tex,
                    outer,
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    egui::Color32::WHITE,
                );
            } else if square {
                painter.rect_filled(
                    outer,
                    0.0,
                    egui::Color32::from_rgba_unmultiplied(0x29, 0x33, 0x2b, 128),
                );
            } else {
                painter.circle_filled(
                    outer.center(),
                    outer.width() * 0.5,
                    egui::Color32::from_rgba_unmultiplied(0x29, 0x33, 0x2b, 128),
                );
            }
        }

        // Map content never paints outside the compass (#90): the layer painter is unclipped, so
        // scissor the map layers to the bezel. Territory geometry is further clipped to the map
        // shape itself; only rim-clamped objective markers may overlap the bezel ring.
        let map = painter.with_clip_rect(outer);
        let centre = Vec2::new(inner.center().x, inner.center().y);
        let size = Vec2::new(inner.width(), inner.height());
        let proj = coords.as_ref().map(|c| {
            MapProjection::automap(
                c,
                centre,
                size,
                live.origin.truncate(),
                zoom,
                live.yaw,
                north_up,
            )
        });
        let paint_opts = MapPaintOptions {
            now_secs,
            draw_fov_cone: true,
            label_primary_objectives: false,
            labels: false,
        };
        if let (Some(c), Some(proj)) = (coords.as_ref(), proj.as_ref()) {
            paint_map_background(&map, shape, proj, Some(c), textures, 1.0, scratch);
            if state.territory.is_active() {
                scratch.paint_territory_overlay(
                    &map,
                    shape,
                    proj,
                    state.territory.map_overlay_ref(),
                    now_secs,
                    false,
                );
            }
            paint_map_icons(
                &map,
                shape,
                proj,
                textures,
                icons,
                icon_px,
                Some(edge_scale),
                paint_opts,
                scratch,
            );
        } else {
            // No map data at all: dark disc + local arrow.
            let fallback = MapProjection {
                center_px: centre,
                center_world: live.origin.truncate(),
                scale: Vec2::new(1.0, -1.0),
                rotation: if north_up {
                    0.0
                } else {
                    crate::ui::command_map::compass_rotation_deg(live.yaw).to_radians()
                },
            };
            paint_map_background(&map, shape, &fallback, None, textures, 1.0, scratch);
            // `collect_map_icons_into` emits exactly one local-player icon.
            let me = icons
                .iter()
                .find(|i| i.kind == MapIconKind::LocalPlayer)
                .map_or(&[][..], std::slice::from_ref);
            paint_map_icons(
                &map, shape, &fallback, textures, me, icon_px, None, paint_opts, scratch,
            );
        }

        let border = egui::Stroke::new(
            1.0,
            egui::Color32::from_rgba_unmultiplied(128, 128, 128, 160),
        );
        match shape {
            MapShape::Circle { center, radius } => {
                painter.circle_stroke(center, radius, border);
            }
            MapShape::Rect(rect) => {
                painter.rect_stroke(rect, 0.0, border, egui::StrokeKind::Outside);
            }
        }

        if style & COMPASS_CARDINAL_POINTS != 0 {
            let radius = inner.width() * 0.5 + (outer.width() - inner.width()) * 0.25;
            let font = egui::FontId::proportional(vs.px(7.0).max(8.0));
            for (label, bearing) in CARDINALS.iter().step_by(2) {
                let dir = screen_dir(compass_screen_angle(*bearing, live.yaw, north_up));
                let p = egui_pos(centre + dir * radius);
                painter.text(
                    p + egui::vec2(0.8, 0.8),
                    egui::Align2::CENTER_CENTER,
                    *label,
                    font.clone(),
                    egui::Color32::from_black_alpha(190),
                );
                painter.text(
                    p,
                    egui::Align2::CENTER_CENTER,
                    *label,
                    font.clone(),
                    if *label == "N" {
                        egui_colors::ACCENT_CRIMSON
                    } else {
                        egui::Color32::from_gray(210)
                    },
                );
            }
        }

        if let Some(obj) = primary.as_ref() {
            paint_compass_objective_caption(&painter, outer, obj, draw_unit, now_secs, &vs);
        }
    }

    if automap.expanded
        && let Some(c) = coords.as_ref()
    {
        // Include all active objectives on the full tactical map (`+mapexpand`).
        collect_map_icons_into(icons, state, live, fireteam, spawns, true);
        if let Some(marker) = mortar_marker.as_ref() {
            icons.push(MapIcon::mortar_impact(marker, live.team));
        }
        let expanded_primary = primary_objective_summary(icons, live.origin.truncate());

        let r = vs.to_screen(
            VRect::new(
                640.0 - EXPANDED_SIZE - 20.0,
                20.0,
                EXPANDED_SIZE,
                EXPANDED_SIZE,
            ),
            HAnchor::Right,
            VAnchor::Top,
        );
        let header_h = vs.px(16.0).max(20.0);
        let map_rect =
            egui::Rect::from_min_size(content.min + egui::vec2(r.x, r.y), egui::vec2(r.w, r.h));
        let header_rect = egui::Rect::from_min_max(
            egui::pos2(
                map_rect.left(),
                (map_rect.top() - header_h).max(content.top() + 2.0),
            ),
            egui::pos2(map_rect.right(), map_rect.top()),
        );
        let frame_rect = header_rect.union(map_rect);

        let proj = MapProjection::full_map(
            c,
            Vec2::new(map_rect.min.x, map_rect.min.y),
            Vec2::new(map_rect.width(), map_rect.height()),
        );
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Middle,
            egui::Id::new("etgold_expanded_automap"),
        ));

        // Tactical olive header bar with map title and active next-objective callout.
        painter.rect_filled(
            header_rect,
            egui::CornerRadius::ZERO,
            egui_colors::ET_HEADER_OLIVE,
        );
        let title_font = egui::FontId::proportional(vs.px(7.5).clamp(10.0, 14.0));
        let map_title = if data.map_name.is_empty() {
            "COMMAND MAP".to_owned()
        } else {
            data.map_name.to_ascii_uppercase()
        };
        painter.text(
            egui::pos2(header_rect.left() + 8.0, header_rect.center().y),
            egui::Align2::LEFT_CENTER,
            map_title,
            title_font.clone(),
            egui_colors::ET_TEXT_HOVER,
        );
        if let Some(obj) = expanded_primary.as_ref() {
            let urgent = obj.priority == MapIconPriority::Urgent;
            let accent = priority_accent_color(obj.priority);
            let breathe = objective_breathe_alpha(now_secs, urgent);
            let dot_color = egui::Color32::from_rgba_unmultiplied(
                accent.r(),
                accent.g(),
                accent.b(),
                (breathe.clamp(0.0, 1.0) * 255.0).round() as u8,
            );
            let callout = format!(
                "{}: {} · {}",
                obj.tag,
                truncate_caption(&obj.name, 26),
                format_map_distance(obj.distance_units, draw_unit),
            );
            let galley = painter.layout_no_wrap(callout, title_font, accent);
            let text_left = header_rect.right() - 8.0 - galley.size().x;
            painter.circle_filled(
                egui::pos2(text_left - 7.0, header_rect.center().y),
                3.0,
                dot_color,
            );
            painter.galley(
                egui::pos2(text_left, header_rect.center().y - galley.size().y * 0.5),
                galley,
                accent,
            );
        }

        let map_painter = painter.with_clip_rect(map_rect);
        let shape = MapShape::Rect(map_rect);
        paint_map_background(
            &map_painter,
            shape,
            &proj,
            Some(c),
            textures,
            0.86,
            expanded_scratch,
        );
        if state.territory.is_active() {
            expanded_scratch.paint_territory_overlay(
                &map_painter,
                shape,
                &proj,
                state.territory.map_overlay_ref(),
                now_secs,
                true,
            );
        }
        paint_map_icons(
            &map_painter,
            shape,
            &proj,
            textures,
            icons,
            vs.px(6.0).max(5.0),
            None,
            MapPaintOptions {
                now_secs,
                draw_fov_cone: true,
                label_primary_objectives: true,
                labels: true,
            },
            expanded_scratch,
        );
        painter.line_segment(
            [map_rect.left_top(), map_rect.right_top()],
            egui::Stroke::new(1.0, egui_colors::ET_BORDER),
        );
        painter.rect_stroke(
            frame_rect,
            0.0,
            egui::Stroke::new(1.5, egui_colors::BORDER_GUNMETAL),
            egui::StrokeKind::Outside,
        );
    }
}

/// Bevy plugin for the compass minimap.
pub struct CompassPlugin;

impl Plugin for CompassPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(EguiPrimaryContextPass, render_compass_system);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heading_converts_q3_yaw() {
        assert!((heading_deg(90.0) - 0.0).abs() < 1e-4);
        assert!((heading_deg(0.0) - 90.0).abs() < 1e-4);
        assert!((heading_deg(270.0) - 180.0).abs() < 1e-4);
        assert!((heading_deg(-90.0) - 180.0).abs() < 1e-4);
    }

    #[test]
    fn cardinals_rotate_with_view() {
        // Facing north: N at the top.
        assert!(compass_screen_angle(0.0, 90.0, false).abs() < 1e-3);
        // Facing east: N is on the left (270 clockwise from up), E at the top.
        assert!((compass_screen_angle(0.0, 0.0, false) - 270.0).abs() < 1e-3);
        assert!(compass_screen_angle(90.0, 0.0, false).abs() < 1e-3);
        // North-up style ignores the view.
        assert!((compass_screen_angle(90.0, 0.0, true) - 90.0).abs() < 1e-3);
        let up = screen_dir(0.0);
        assert!(up.x.abs() < 1e-6 && (up.y + 1.0).abs() < 1e-6);
        let right = screen_dir(90.0);
        assert!((right.x - 1.0).abs() < 1e-6 && right.y.abs() < 1e-6);
    }

    #[test]
    fn cardinals_agree_with_map_projection() {
        use crate::ui::command_map::MapCoords;
        let c = MapCoords::from_worldspawn(Some("-4096 4096"), Some("4096 -4096")).unwrap();
        for yaw in [0.0f32, 33.0, 90.0, 200.0, 315.0] {
            let proj = MapProjection::automap(
                &c,
                Vec2::ZERO,
                Vec2::splat(100.0),
                Vec2::ZERO,
                5.0,
                yaw,
                false,
            );
            let north = proj.world_to_screen(Vec2::new(0.0, 100.0)).normalize();
            let marker = screen_dir(compass_screen_angle(0.0, yaw, false));
            assert!((north - marker).length() < 1e-3, "yaw {yaw}");
        }
    }

    #[test]
    fn compass_honors_cg_hud_scale() {
        let mut reg = etgold_cvar::CvarRegistry::new();
        let _ = reg.register_f32("cg_hudScale", 1.25, etgold_cvar::CvarFlags::ARCHIVE);
        let scale = compass_hud_scale(&reg, None);
        assert!((scale - 1.25).abs() < 1e-4);
        let vs_default = VirtualScreen::new(1920.0, 1080.0, 1.0);
        let vs_scaled = VirtualScreen::new(1920.0, 1080.0, scale);
        let r0 = vs_default.to_screen_auto(layout::COMPASS);
        let r1 = vs_scaled.to_screen_auto(layout::COMPASS);
        assert!((r1.w - r0.w * 1.25).abs() < 1e-2);
    }

    #[test]
    fn truncate_caption_clips_safely_on_char_boundaries() {
        assert_eq!(truncate_caption("Old City Wall", 20), "Old City Wall");
        assert_eq!(truncate_caption("Old City Water Pump", 10), "Old City …");
        assert_eq!(truncate_caption("  Tank  ", 4), "Tank");
        assert_eq!(truncate_caption("Tank", 1), "…");
        assert_eq!(truncate_caption("Tank", 0), "");
    }

    #[test]
    fn active_capture_zone_bar_renders_even_when_compass_is_hidden() {
        // Compass disabled via `cg_drawCompass 0`, `ToggleAutoMap`, or HUD editor placement,
        // while standing in an active capture zone -> capture bar still draws.
        assert_eq!(
            compass_pass_flags(true, false, false, false, false, true),
            (false, false, true)
        );
        // No active capture zone and compass hidden -> nothing draws.
        assert_eq!(
            compass_pass_flags(true, false, false, false, false, false),
            (false, false, false)
        );
        // `cg_draw2D 0` suppresses the HUD capture bar cleanly.
        assert_eq!(
            compass_pass_flags(false, false, false, false, false, true),
            (false, false, false)
        );
        // Bar rectangle stays centered near the top of the viewport with minimum legible bounds.
        let content = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1280.0, 720.0));
        let vs = VirtualScreen::new(1280.0, 720.0, 1.0);
        let rect = active_capture_zone_bar_rect(content, &vs);
        assert!((rect.center().x - 640.0).abs() < 1e-3);
        assert!(rect.width() >= 160.0 && rect.height() >= 20.0);
    }
}
