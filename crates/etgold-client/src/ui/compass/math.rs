use bevy::prelude::*;
use bevy_egui::egui;
use etgold_cgame::Team as CgTeam;
use glam::Vec2;

use crate::ui::command_map::{AUTOMAP_ZOOM_DEFAULT, MapIcon, MapIconKind, MapIconPriority};
use crate::ui::hud::HudAnchor;
use crate::ui::state::HudViewModel;
use crate::ui::theme;
use crate::ui::virtual_screen::VirtualScreen;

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

/// Four primary compass rim labels (`CARDINALS.iter().step_by(2)`).
pub(super) const PRIMARY_CARDINALS: [(&str, f32); 4] =
    [("N", 0.0), ("E", 90.0), ("S", 180.0), ("W", 270.0)];

/// Initial pooled native icon slots pre-spawned at startup (grown lazily if exceeded).
pub(super) const COMPASS_ICON_POOL_INITIAL: usize = 48;

/// Largest `radius_factor` returned by [`compass_pulse_ring_sample`].
pub(super) const PULSE_RING_MAX: f32 = 0.58 + 1.05;

/// Title shown on the header tab above the compass objective caption.
pub(super) const OBJECTIVE_CAPTION_TITLE: &str = "NEXT OBJECTIVE";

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

/// Screen-space rectangle used for native `bevy_ui` compass layout math (logical window pixels).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompassRect {
    /// Left edge (px).
    pub x: f32,
    /// Top edge (px).
    pub y: f32,
    /// Width (px).
    pub w: f32,
    /// Height (px).
    pub h: f32,
}

impl CompassRect {
    /// Constructs a rectangle from top-left origin and extent.
    #[must_use]
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    /// Constructs a rectangle centred on `center` with extent `size`.
    #[must_use]
    pub fn from_center_size(center: Vec2, size: Vec2) -> Self {
        Self {
            x: center.x - size.x * 0.5,
            y: center.y - size.y * 0.5,
            w: size.x,
            h: size.y,
        }
    }

    /// Centre point in pixels.
    #[must_use]
    pub fn center(self) -> Vec2 {
        Vec2::new(self.x + self.w * 0.5, self.y + self.h * 0.5)
    }

    /// Size vector `(w, h)`.
    #[must_use]
    pub const fn size(self) -> Vec2 {
        Vec2::new(self.w, self.h)
    }

    /// Right edge `x + w`.
    #[must_use]
    pub fn right(self) -> f32 {
        self.x + self.w
    }

    /// Bottom edge `y + h`.
    #[must_use]
    pub fn bottom(self) -> f32 {
        self.y + self.h
    }

    /// Insets all four sides by `amount` (clamping dimensions at zero).
    #[must_use]
    pub fn shrink(self, amount: f32) -> Self {
        let w = (self.w - amount * 2.0).max(0.0);
        let h = (self.h - amount * 2.0).max(0.0);
        Self {
            x: self.x + (self.w - w) * 0.5,
            y: self.y + (self.h - h) * 0.5,
            w,
            h,
        }
    }
}

/// Computes the outer bezel rectangle and 1/1.25x inner map rectangle (`CG_DrawCircleCompassCase`)
/// in logical window coordinates.
#[must_use]
pub fn compass_outer_inner_rects(
    anchor: HudAnchor,
    vs: &VirtualScreen,
) -> (CompassRect, CompassRect) {
    let r = vs.to_screen(anchor.rect, anchor.h, anchor.v);
    let outer = CompassRect::new(r.x, r.y, r.w, r.h).shrink(vs.px(4.0));
    let inner = CompassRect::from_center_size(outer.center(), outer.size() / 1.25);
    (outer, inner)
}

/// Computes the primary-objective caption box directly below `outer` (leaving a 2-virtual-unit
/// gap above the stock round timer).
#[must_use]
pub fn compass_caption_rect(outer: CompassRect, vs: &VirtualScreen) -> CompassRect {
    let h = vs.px(14.0).max(16.0);
    let w = outer.w.max(vs.px(116.0));
    let top = (outer.bottom() + vs.px(22.0) - h).max(outer.bottom() + vs.px(2.0));
    CompassRect::new(outer.right() - w, top, w, h)
}

/// Returns `true` when `p` lies inside the compass inner shape (circle or square).
#[must_use]
pub fn compass_shape_contains(inner: CompassRect, square: bool, p: Vec2) -> bool {
    if square {
        p.x >= inner.x && p.x <= inner.right() && p.y >= inner.y && p.y <= inner.bottom()
    } else {
        p.distance(inner.center()) <= inner.w * 0.5
    }
}

/// Returns `true` when a disc of radius `r` around `p` lies completely inside the compass shape.
#[must_use]
pub fn compass_shape_contains_disc(inner: CompassRect, square: bool, p: Vec2, r: f32) -> bool {
    let r = r.max(0.0);
    if square {
        p.x >= inner.x + r
            && p.x <= inner.right() - r
            && p.y >= inner.y + r
            && p.y <= inner.bottom() - r
    } else {
        p.distance(inner.center()) + r <= inner.w * 0.5
    }
}

/// Pulls `p` onto the compass inner shape's rim shrunk by `inset`.
#[must_use]
pub fn compass_shape_clamp(inner: CompassRect, square: bool, p: Vec2, inset: f32) -> Vec2 {
    if square {
        let s = inner.shrink(inset);
        Vec2::new(p.x.clamp(s.x, s.right()), p.y.clamp(s.y, s.bottom()))
    } else {
        let center = inner.center();
        let d = p - center;
        let r = (inner.w * 0.5 - inset).max(0.0);
        let len = d.length();
        if len > r && len > 1e-6 {
            center + (d / len) * r
        } else {
            p
        }
    }
}

/// Clockwise rotation (radians) that rotates an upward-pointing sprite (`Vec2::NEG_Y`) onto `dir`.
#[must_use]
pub fn compass_arrow_rotation_rad(dir: Vec2) -> f32 {
    dir.x.atan2(-dir.y)
}

/// Draw-order bucket for compass icons (local player on top, then teammates, primary objectives,
/// spawn flags, and secondary entities at the bottom).
#[must_use]
pub fn compass_icon_draw_order(icon: &MapIcon) -> i32 {
    match icon.kind {
        MapIconKind::LocalPlayer => 4,
        MapIconKind::Teammate
        | MapIconKind::FireteamMate
        | MapIconKind::Disguised
        | MapIconKind::Revive
        | MapIconKind::SpottedEnemy
        | MapIconKind::EnemyVehicle => 3,
        _ if icon.priority >= MapIconPriority::Primary => 2,
        MapIconKind::SpawnFlag => 1,
        _ => 0,
    }
}

/// Expanding radar-ring sample `(radius_factor, alpha)` matching `command_map::paint`.
#[must_use]
pub fn compass_pulse_ring_sample(now_secs: f64, urgent: bool) -> (f32, f32) {
    let freq = if urgent { 0.85 } else { 0.45 };
    let t = if now_secs.is_finite() {
        now_secs.max(0.0)
    } else {
        0.0
    };
    let phase = (t * freq).fract() as f32;
    let ease = 1.0 - (1.0 - phase).powi(2);
    let radius_factor = 0.58 + ease * 1.05;
    let max_alpha = if urgent { 0.65 } else { 0.50 };
    let alpha = (1.0 - phase).powi(2) * max_alpha;
    (radius_factor, alpha)
}

/// Bevy team accent colour matching `command_map::team_color`.
#[must_use]
pub const fn bevy_team_color(team: CgTeam) -> Color {
    match team {
        CgTeam::Axis => theme::ACCENT_CRIMSON,
        CgTeam::Allies => theme::ACCENT_ALLIES,
        CgTeam::Spectator | CgTeam::Free => theme::TEXT_MUTED,
    }
}

/// Bevy objective priority accent colour matching `command_map::priority_accent_color`.
#[must_use]
pub const fn bevy_priority_accent_color(priority: MapIconPriority) -> Color {
    match priority {
        MapIconPriority::Urgent => Color::srgb_u8(0xe8, 0x5c, 0x3f),
        MapIconPriority::Primary => theme::ACCENT_GOLD,
        MapIconPriority::Normal => theme::TEXT_PARCHMENT,
    }
}

pub(super) fn resolve_hud_scale(cvar: Option<f32>, hud: Option<&HudViewModel>) -> f32 {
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
pub(super) struct CompassCvarCache {
    generation: Option<u64>,
    pub(super) draw_2d: bool,
    pub(super) draw_compass: bool,
    pub(super) hud_scale: Option<f32>,
    pub(super) draw_unit: i32,
    pub(super) style: i32,
    pub(super) zoom: f32,
    pub(super) spawns: bool,
    pub(super) edge_scale: f32,
}

impl CompassCvarCache {
    pub(super) fn refresh(&mut self, reg: &etgold_cvar::CvarRegistry) {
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

/// Per-frame pass flags deciding which compass-layer overlays draw:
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

/// Screen-space rectangle for the top-center active territory capture-zone progress bar.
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
/// aspect ratio.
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
