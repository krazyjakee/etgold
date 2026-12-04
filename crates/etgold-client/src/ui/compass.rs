//! W:ET compass minimap & expanded automap (ET:Legacy `CG_DrawNewCompass`,
//! `CG_DrawAutoMap`, `CG_DrawExpandedAutoMap`).
//!
//! The always-on HUD compass minimap (bezel, GPU circular/square map disc, player FOV cone,
//! teammates, fireteam, objectives, spawn flags, landmines, mortar impact, cardinal markers, and
//! primary-objective caption) is rendered natively via `bevy_ui` (`CompassHudRoot` +
//! [`CompassMapMaterial`]), requiring zero `bevy_egui` work during pure gameplay.
//!
//! `MapZoomIn` / `MapZoomOut` change `cg_automapZoom`, `ToggleAutoMap` hides it, and holding
//! `+mapexpand` slides in the north-up expanded automap (drawn on demand in
//! `EguiPrimaryContextPass`). Without a levelshot the map falls back to a dark disc with icons
//! only; without mapcoords it uses a spawn / objective bounding box.

use bevy::ecs::system::SystemParam;
use bevy::image::TRANSPARENT_IMAGE_HANDLE;
use bevy::prelude::*;
use bevy::ui_render::prelude::{MaterialNode, UiMaterialPlugin};
use bevy::window::PrimaryWindow;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};
use etgold_cgame::{GameStateKind, Team as CgTeam};
use glam::Vec2;

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::ui::command_map::{
    AUTOMAP_ZOOM_DEFAULT, AutomapState, CommandMapData, LiveMapView, MapIcon, MapIconKind,
    MapIconPriority, MapPaintOptions, MapPaintScratch, MapProjection, MapShape, MapTextures,
    collect_map_icons_into, format_map_distance, objective_breathe_alpha,
    paint_active_capture_zone_bar, paint_map_background, paint_map_icons,
    primary_objective_summary, priority_accent_color,
};
use crate::ui::compass_material::{
    CompassMapMaterial, CompassMapUniform, CompassProceduralArt, procedural_player_arrow_image,
    procedural_rim_chevron_image, register_compass_map_shader,
};
use crate::ui::fireteam::{FireteamTable, fireteam_of};
use crate::ui::hud::{HudAnchor, layout, visible_if};
use crate::ui::state::{CvarStore, HudViewModel, UiOverlays, UiScreen};
use crate::ui::theme::{self, egui_colors};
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

/// Four primary compass rim labels (`CARDINALS.iter().step_by(2)`).
const PRIMARY_CARDINALS: [(&str, f32); 4] = [("N", 0.0), ("E", 90.0), ("S", 180.0), ("W", 270.0)];

/// Initial pooled native icon slots pre-spawned at startup (grown lazily if exceeded).
const COMPASS_ICON_POOL_INITIAL: usize = 48;

/// Largest `radius_factor` returned by [`compass_pulse_ring_sample`].
const PULSE_RING_MAX: f32 = 0.58 + 1.05;

/// Title shown on the header tab above the compass objective caption.
const OBJECTIVE_CAPTION_TITLE: &str = "NEXT OBJECTIVE";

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
        | MapIconKind::Revive => 3,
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

/// Per-frame state reused by [`render_compass_system`] for the on-demand `+mapexpand` automap.
#[derive(Default)]
pub struct CompassCache {
    textures: MapTextures,
    live: LiveMapView,
    icons: Vec<MapIcon>,
    expanded_scratch: MapPaintScratch,
    cvars: CompassCvarCache,
}

/// Reusable per-frame scratch buffers for the native `bevy_ui` compass updater.
#[derive(Default)]
struct CompassNativeCache {
    live: LiveMapView,
    icons: Vec<MapIcon>,
    order: Vec<u32>,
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

/// Marker component on the root native `bevy_ui` compass container.
#[derive(Component)]
pub struct CompassHudRoot;

/// Pooled entity handles for one compass map icon slot.
#[derive(Clone, Copy)]
struct CompassIconSlotEntities {
    root: Entity,
    highlight_disc: Entity,
    highlight_ring: Entity,
    pulse_ring: Entity,
    select_ring: Entity,
    art: Entity,
    glyph_bg: Entity,
    glyph_text: Entity,
    rim_beacon: Entity,
}

/// Entity handles of the persistent native `bevy_ui` compass hierarchy.
#[derive(Resource)]
struct CompassHudEntities {
    root: Entity,
    outer: Entity,
    decor: Entity,
    inner_map: Entity,
    icons_layer: Entity,
    cardinals_layer: Entity,
    cardinals: [Entity; 4],
    cardinal_texts: [Entity; 4],
    caption_root: Entity,
    caption_tab_text: Entity,
    caption_bar: Entity,
    caption_dot: Entity,
    caption_name: Entity,
    caption_dist: Entity,
    material: Option<Handle<CompassMapMaterial>>,
    icon_pool: Vec<CompassIconSlotEntities>,
}

fn abs_box() -> Node {
    Node {
        position_type: PositionType::Absolute,
        ..default()
    }
}

fn fill_abs() -> Node {
    Node {
        position_type: PositionType::Absolute,
        left: Val::Px(0.0),
        top: Val::Px(0.0),
        width: Val::Percent(100.0),
        height: Val::Percent(100.0),
        ..default()
    }
}

fn spawn_icon_slot(commands: &mut Commands, parent: Entity) -> CompassIconSlotEntities {
    let root = commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                width: Val::Px(0.0),
                height: Val::Px(0.0),
                display: Display::None,
                ..default()
            },
            ZIndex(0),
            Visibility::Hidden,
        ))
        .id();

    let highlight_disc = commands
        .spawn((
            Node {
                border_radius: BorderRadius::MAX,
                ..abs_box()
            },
            BackgroundColor(Color::srgba_u8(10, 14, 10, 185)),
            Visibility::Hidden,
        ))
        .id();

    let highlight_ring = commands
        .spawn((
            Node {
                border: UiRect::all(Val::Px(1.6)),
                border_radius: BorderRadius::MAX,
                ..abs_box()
            },
            BackgroundColor(Color::NONE),
            BorderColor::all(theme::ACCENT_GOLD),
            Visibility::Hidden,
        ))
        .id();

    let pulse_ring = commands
        .spawn((
            Node {
                border: UiRect::all(Val::Px(1.5)),
                border_radius: BorderRadius::MAX,
                ..abs_box()
            },
            BackgroundColor(Color::NONE),
            BorderColor::all(theme::ACCENT_GOLD),
            Visibility::Hidden,
        ))
        .id();

    let select_ring = commands
        .spawn((
            Node {
                border: UiRect::all(Val::Px(2.0)),
                border_radius: BorderRadius::MAX,
                ..abs_box()
            },
            BackgroundColor(Color::NONE),
            BorderColor::all(theme::ACCENT_GOLD),
            Visibility::Hidden,
        ))
        .id();

    let art = commands
        .spawn((
            abs_box(),
            ImageNode {
                color: Color::WHITE,
                image_mode: NodeImageMode::Stretch,
                ..default()
            },
            UiTransform::IDENTITY,
            Visibility::Hidden,
        ))
        .id();

    let glyph_text = commands
        .spawn((
            Text::new(""),
            TextFont::from_font_size(FontSize::Px(8.0)),
            TextColor(Color::WHITE),
            TextLayout::no_wrap().with_justify(Justify::Center),
        ))
        .id();

    let glyph_bg = commands
        .spawn((
            Node {
                border: UiRect::all(Val::Px(1.0)),
                border_radius: BorderRadius::MAX,
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                ..abs_box()
            },
            BackgroundColor(Color::WHITE),
            BorderColor::all(Color::BLACK),
            Visibility::Hidden,
        ))
        .add_child(glyph_text)
        .id();

    let rim_beacon = commands
        .spawn((
            abs_box(),
            ImageNode {
                color: Color::WHITE,
                image_mode: NodeImageMode::Stretch,
                ..default()
            },
            UiTransform::IDENTITY,
            Visibility::Hidden,
        ))
        .id();

    commands.entity(root).add_children(&[
        highlight_disc,
        pulse_ring,
        highlight_ring,
        select_ring,
        art,
        glyph_bg,
        rim_beacon,
    ]);
    commands.entity(parent).add_child(root);

    CompassIconSlotEntities {
        root,
        highlight_disc,
        highlight_ring,
        pulse_ring,
        select_ring,
        art,
        glyph_bg,
        glyph_text,
        rim_beacon,
    }
}

/// Spawns the native `bevy_ui` compass hierarchy and procedural arrow/chevron textures at startup.
fn spawn_compass_hud_system(
    mut commands: Commands,
    mut images: Option<ResMut<Assets<Image>>>,
    mut materials: Option<ResMut<Assets<CompassMapMaterial>>>,
) {
    if let Some(images) = images.as_deref_mut() {
        let player_arrow = images.add(procedural_player_arrow_image());
        let rim_chevron = images.add(procedural_rim_chevron_image());
        commands.insert_resource(CompassProceduralArt {
            player_arrow,
            rim_chevron,
        });
    }

    let material = materials
        .as_deref_mut()
        .map(|mats| mats.add(CompassMapMaterial::default()));

    let root = commands
        .spawn((
            CompassHudRoot,
            fill_abs(),
            Visibility::Hidden,
            GlobalZIndex(10),
        ))
        .id();

    let outer = commands.spawn(abs_box()).id();

    let decor = commands
        .spawn((
            fill_abs(),
            ImageNode {
                color: Color::WHITE,
                image_mode: NodeImageMode::Stretch,
                ..default()
            },
            BackgroundColor(Color::NONE),
            ZIndex(0),
        ))
        .id();

    let inner_map = if let Some(mat_handle) = material.clone() {
        commands
            .spawn((abs_box(), MaterialNode(mat_handle), ZIndex(1)))
            .id()
    } else {
        commands
            .spawn((
                Node {
                    border: UiRect::all(Val::Px(1.0)),
                    border_radius: BorderRadius::MAX,
                    ..abs_box()
                },
                BackgroundColor(Color::srgb_u8(0x10, 0x14, 0x0f)),
                BorderColor::all(Color::srgba_u8(128, 128, 128, 160)),
                ZIndex(1),
            ))
            .id()
    };

    let icons_layer = commands.spawn((fill_abs(), ZIndex(2))).id();
    let cardinals_layer = commands.spawn((fill_abs(), ZIndex(3))).id();

    let mut cardinals = [Entity::PLACEHOLDER; 4];
    let mut cardinal_texts = [Entity::PLACEHOLDER; 4];
    for (idx, &(label, _)) in PRIMARY_CARDINALS.iter().enumerate() {
        let color = if label == "N" {
            theme::ACCENT_CRIMSON
        } else {
            Color::srgb_u8(210, 210, 210)
        };
        let text_entity = commands
            .spawn((
                Text::new(label),
                TextFont::from_font_size(FontSize::Px(10.0)),
                TextColor(color),
                TextLayout::no_wrap().with_justify(Justify::Center),
                TextShadow {
                    offset: Vec2::splat(0.8),
                    color: Color::srgba_u8(0, 0, 0, 190),
                },
            ))
            .id();
        let holder = commands
            .spawn(Node {
                position_type: PositionType::Absolute,
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                ..default()
            })
            .add_child(text_entity)
            .id();
        commands.entity(cardinals_layer).add_child(holder);
        cardinals[idx] = holder;
        cardinal_texts[idx] = text_entity;
    }

    commands
        .entity(outer)
        .add_children(&[decor, inner_map, icons_layer, cardinals_layer]);

    // Primary-objective caption + "NEXT OBJECTIVE" olive tab directly below the compass bezel.
    let caption_root = commands
        .spawn((abs_box(), ZIndex(4), Visibility::Hidden))
        .id();

    let caption_tab_text = commands
        .spawn((
            Text::new(OBJECTIVE_CAPTION_TITLE),
            TextFont::from_font_size(FontSize::Px(8.0)),
            TextColor(theme::TEXT_MUTED),
            TextLayout::no_wrap(),
        ))
        .id();

    let caption_tab = commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                left: Val::Px(0.0),
                bottom: Val::Percent(100.0),
                padding: UiRect::axes(Val::Px(4.0), Val::Px(1.5)),
                border: UiRect {
                    left: Val::Px(1.0),
                    right: Val::Px(1.0),
                    top: Val::Px(1.0),
                    bottom: Val::Px(0.0),
                },
                ..default()
            },
            BackgroundColor(Color::srgba_u8(62, 74, 65, 214)),
            BorderColor::all(Color::srgba_u8(120, 124, 118, 128)),
        ))
        .add_child(caption_tab_text)
        .id();

    let caption_bar = commands
        .spawn((
            Node {
                width: Val::Px(2.5),
                height: Val::Percent(100.0),
                flex_shrink: 0.0,
                ..default()
            },
            BackgroundColor(theme::ACCENT_GOLD),
        ))
        .id();

    let caption_dot = commands
        .spawn((
            Node {
                width: Val::Px(4.6),
                height: Val::Px(4.6),
                margin: UiRect::axes(Val::Px(3.5), Val::Px(0.0)),
                border_radius: BorderRadius::MAX,
                flex_shrink: 0.0,
                ..default()
            },
            BackgroundColor(theme::ACCENT_GOLD),
        ))
        .id();

    let caption_name = commands
        .spawn((
            Text::new(""),
            TextFont::from_font_size(FontSize::Px(10.0)),
            TextColor(theme::TEXT_PARCHMENT),
            TextLayout::no_wrap(),
            Node {
                flex_grow: 1.0,
                flex_shrink: 1.0,
                overflow: Overflow::clip(),
                margin: UiRect::right(Val::Px(6.0)),
                ..default()
            },
        ))
        .id();

    let caption_dist = commands
        .spawn((
            Text::new(""),
            TextFont::from_font_size(FontSize::Px(10.0)),
            TextColor(Color::srgb_u8(0xb6, 0xba, 0xb4)),
            TextLayout::no_wrap(),
            Node {
                flex_shrink: 0.0,
                margin: UiRect::right(Val::Px(5.0)),
                ..default()
            },
        ))
        .id();

    let caption_body = commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                left: Val::Px(0.0),
                top: Val::Px(0.0),
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::Center,
                border: UiRect::all(Val::Px(1.0)),
                ..default()
            },
            BackgroundColor(Color::srgba_u8(10, 14, 10, 188)),
            BorderColor::all(Color::srgba_u8(120, 124, 118, 128)),
        ))
        .add_children(&[caption_bar, caption_dot, caption_name, caption_dist])
        .id();

    commands
        .entity(caption_root)
        .add_children(&[caption_tab, caption_body]);
    commands.entity(root).add_children(&[outer, caption_root]);

    let mut icon_pool = Vec::with_capacity(COMPASS_ICON_POOL_INITIAL);
    for _ in 0..COMPASS_ICON_POOL_INITIAL {
        icon_pool.push(spawn_icon_slot(&mut commands, icons_layer));
    }

    commands.insert_resource(CompassHudEntities {
        root,
        outer,
        decor,
        inner_map,
        icons_layer,
        cardinals_layer,
        cardinals,
        cardinal_texts,
        caption_root,
        caption_tab_text,
        caption_bar,
        caption_dot,
        caption_name,
        caption_dist,
        material,
        icon_pool,
    });
}

/// Read-only gameplay inputs grouped for [`update_compass_hud_system`].
#[derive(SystemParam)]
struct CompassReadParams<'w, 's> {
    windows: Query<'w, 's, &'static Window, With<PrimaryWindow>>,
    ui_scale: Option<Res<'w, UiScale>>,
    screen: Res<'w, State<UiScreen>>,
    overlays: Res<'w, UiOverlays>,
    frame: Res<'w, LiveFrame>,
    session: Res<'w, ClientGameSession>,
    cvars: Res<'w, CvarStore>,
    hud: Option<Res<'w, HudViewModel>>,
    automap: Res<'w, AutomapState>,
    data: Res<'w, CommandMapData>,
    fireteams: Res<'w, FireteamTable>,
    layout: Res<'w, crate::ui::hud_layout::HudLayout>,
    mortar: Option<Res<'w, crate::ui::hud_extras::MortarTracker>>,
    time: Option<Res<'w, Time<Real>>>,
    art: Option<Res<'w, CompassProceduralArt>>,
}

/// Disjoint per-component UI queries for [`update_compass_hud_system`].
#[derive(SystemParam)]
struct CompassUiQueries<'w, 's> {
    nodes: Query<'w, 's, &'static mut Node>,
    vis: Query<'w, 's, &'static mut Visibility>,
    bgs: Query<'w, 's, &'static mut BackgroundColor>,
    borders: Query<'w, 's, &'static mut BorderColor>,
    images: Query<'w, 's, &'static mut ImageNode>,
    transforms: Query<'w, 's, &'static mut UiTransform>,
    z_indices: Query<'w, 's, &'static mut ZIndex>,
    texts: Query<
        'w,
        's,
        (
            &'static mut Text,
            &'static mut TextFont,
            &'static mut TextColor,
        ),
    >,
}

fn set_centered_box(node: &mut Node, cx: f32, cy: f32, w: f32, h: f32) {
    let left = Val::Px(cx - w * 0.5);
    let top = Val::Px(cy - h * 0.5);
    let width = Val::Px(w);
    let height = Val::Px(h);
    if node.left != left || node.top != top || node.width != width || node.height != height {
        node.left = left;
        node.top = top;
        node.width = width;
        node.height = height;
    }
}

/// Updates the native `bevy_ui` compass minimap and objective caption every frame during gameplay
/// without touching `bevy_egui`.
#[allow(clippy::too_many_lines)]
fn update_compass_hud_system(
    mut commands: Commands,
    params: CompassReadParams<'_, '_>,
    mut entities: Option<ResMut<CompassHudEntities>>,
    mut materials: Option<ResMut<Assets<CompassMapMaterial>>>,
    mut ui: CompassUiQueries<'_, '_>,
    mut cache: Local<CompassNativeCache>,
) {
    let Some(entities) = entities.as_deref_mut() else {
        return;
    };
    let state = &params.session.cgame.state;
    let in_game = *params.screen.get() == UiScreen::InGame
        && params.frame.active
        && !params.overlays.show_limbo
        && state.match_info.game_state != GameStateKind::Intermission;
    let placement = params.layout.place("compass", layout::COMPASS);
    cache.cvars.refresh(&params.cvars.0);
    let (draw_compass, _, _) = compass_pass_flags(
        cache.cvars.draw_2d,
        cache.cvars.draw_compass,
        params.automap.visible,
        params.automap.expanded,
        placement.is_some(),
        state.active_capture_zone.is_some(),
    );

    if !in_game || !draw_compass {
        if let Ok(mut vis) = ui.vis.get_mut(entities.root) {
            vis.set_if_neq(Visibility::Hidden);
        }
        return;
    }
    if let Ok(mut vis) = ui.vis.get_mut(entities.root) {
        vis.set_if_neq(Visibility::Visible);
    }

    let (win_w, win_h) = params
        .windows
        .single()
        .map_or((1920.0, 1080.0), |w| (w.width(), w.height()));
    let inv = 1.0 / params.ui_scale.as_deref().map_or(1.0, |s| s.0).max(0.01);
    let hud_scale = resolve_hud_scale(cache.cvars.hud_scale, params.hud.as_deref());
    let vs = VirtualScreen::new(win_w, win_h, hud_scale);
    let now_secs = params.time.as_deref().map_or(0.0, Time::elapsed_secs_f64);

    let anchor = placement.unwrap_or(HudAnchor {
        rect: layout::COMPASS,
        h: HAnchor::Right,
        v: VAnchor::Top,
    });
    let (outer, inner) = compass_outer_inner_rects(anchor, &vs);
    let style = cache.cvars.style;
    let square = style & COMPASS_SQUARE != 0;
    let north_up = style & COMPASS_POINT_TOWARD_NORTH != 0;

    // Position the outer bezel box and inner map viewport.
    if let Ok(mut node) = ui.nodes.get_mut(entities.outer) {
        let (l, t, w, h) = (
            Val::Px(outer.x * inv),
            Val::Px(outer.y * inv),
            Val::Px(outer.w * inv),
            Val::Px(outer.h * inv),
        );
        if node.left != l || node.top != t || node.width != w || node.height != h {
            node.left = l;
            node.top = t;
            node.width = w;
            node.height = h;
        }
    }
    let inner_local =
        CompassRect::from_center_size(Vec2::new(outer.w * 0.5, outer.h * 0.5), inner.size());
    if let Ok(mut node) = ui.nodes.get_mut(entities.inner_map) {
        let (l, t, w, h) = (
            Val::Px(inner_local.x * inv),
            Val::Px(inner_local.y * inv),
            Val::Px(inner_local.w * inv),
            Val::Px(inner_local.h * inv),
        );
        if node.left != l || node.top != t || node.width != w || node.height != h {
            node.left = l;
            node.top = t;
            node.width = w;
            node.height = h;
        }
        if entities.material.is_none() {
            let br = if square {
                BorderRadius::ZERO
            } else {
                BorderRadius::MAX
            };
            if node.border_radius != br {
                node.border_radius = br;
            }
        }
    }

    // Bezel decor ring (`gfx/2d/compass`) or translucent fallback disc/square.
    let show_decor = style & COMPASS_DECOR != 0;
    if let Ok(mut vis) = ui.vis.get_mut(entities.decor) {
        vis.set_if_neq(visible_if(show_decor));
    }
    if show_decor {
        let compass_art = params.data.icons.get("gfx/2d/compass");
        if let Ok(mut img) = ui.images.get_mut(entities.decor) {
            let target = compass_art.map_or(TRANSPARENT_IMAGE_HANDLE, |i| i.handle.clone());
            if img.image != target {
                img.image = target;
            }
        }
        if let Ok(mut bg) = ui.bgs.get_mut(entities.decor) {
            let target = if compass_art.is_some() {
                Color::NONE
            } else {
                Color::srgba_u8(0x29, 0x33, 0x2b, 128)
            };
            if bg.0 != target {
                bg.0 = target;
            }
        }
        if let Ok(mut node) = ui.nodes.get_mut(entities.decor) {
            let br = if square || compass_art.is_some() {
                BorderRadius::ZERO
            } else {
                BorderRadius::MAX
            };
            if node.border_radius != br {
                node.border_radius = br;
            }
        }
    }

    // Gather live entities, fireteam, mortar marker, and map projection.
    let CompassNativeCache {
        live,
        icons,
        order,
        cvars: cvar_cache,
    } = &mut *cache;
    live.refresh(&params.session);
    let coords = params.data.effective_coords(state);
    let fireteams = params.fireteams.fireteams(state);
    let fireteam =
        fireteam_of(&fireteams, live.local_client).map_or(&[][..], |f| f.members.as_slice());
    let mortar_marker = params.mortar.as_deref().and_then(|m| m.impact_marker());
    collect_map_icons_into(icons, state, live, fireteam, cvar_cache.spawns, false);
    if let Some(marker) = mortar_marker.as_ref() {
        icons.push(MapIcon::mortar_impact(marker, live.team));
    }
    let primary = primary_objective_summary(icons, live.origin.truncate());

    let centre_local = inner_local.center();
    let inner_size = inner_local.size();
    let proj = if let Some(c) = coords.as_ref() {
        MapProjection::automap(
            c,
            centre_local,
            inner_size,
            live.origin.truncate(),
            cvar_cache.zoom,
            live.yaw,
            north_up,
        )
    } else {
        MapProjection {
            center_px: centre_local,
            center_world: live.origin.truncate(),
            scale: Vec2::new(1.0, -1.0),
            rotation: if north_up {
                0.0
            } else {
                crate::ui::command_map::compass_rotation_deg(live.yaw).to_radians()
            },
        }
    };

    // Update GPU compass map material (levelshot, rotation, zoom, FOV cone, circle/square mask).
    if let (Some(mat_handle), Some(materials)) =
        (entities.material.as_ref(), materials.as_deref_mut())
        && let Some(mut mat) = materials.get_mut(mat_handle)
    {
        let levelshot_handle = params
            .data
            .coords
            .and(params.data.levelshot.as_ref())
            .map(|i| i.handle.clone());
        let has_levelshot = levelshot_handle.is_some();
        let new_params = CompassMapUniform::from_projection(
            &proj,
            coords.as_ref(),
            inner_size,
            has_levelshot,
            square,
            Some(live.yaw),
            1.0,
        );
        if mat.params != new_params {
            mat.params = new_params;
        }
        if mat.levelshot != levelshot_handle {
            mat.levelshot = levelshot_handle;
        }
    }

    // Sort and position pooled native icon nodes.
    let icon_px = vs.px(AUTOMAP_ICON_SIZE).max(4.0);
    let edge_scale = cvar_cache.edge_scale;
    order.clear();
    if coords.is_some() {
        order.extend(0..icons.len() as u32);
        order.sort_by_key(|&i| compass_icon_draw_order(&icons[i as usize]));
    } else if let Some(me_idx) = icons
        .iter()
        .position(|i| i.kind == MapIconKind::LocalPlayer)
    {
        order.push(me_idx as u32);
    }

    let mut used = 0_usize;
    for &idx in order.iter() {
        let icon = &icons[idx as usize];
        let raw_p = proj.world_to_screen(icon.world);
        let mut p = raw_p;
        let highlighted = icon.priority >= MapIconPriority::Primary;
        let mut size = icon_px * icon.kind.size_factor();
        if highlighted {
            size *= 1.15;
        }
        let mut clamped = false;
        if !compass_shape_contains(inner_local, square, p) {
            if coords.is_some() && icon.kind.clamps_to_edge() && edge_scale > 0.0 {
                let eff_scale = if highlighted {
                    edge_scale.max(0.88)
                } else {
                    edge_scale
                };
                size *= eff_scale;
                p = compass_shape_clamp(inner_local, square, p, size * 0.5);
                clamped = true;
            } else {
                continue;
            }
        }

        if used >= entities.icon_pool.len() {
            let slot = spawn_icon_slot(&mut commands, entities.icons_layer);
            entities.icon_pool.push(slot);
            // Deferred entity becomes queryable next frame.
            used += 1;
            continue;
        }
        let slot = entities.icon_pool[used];
        used += 1;

        if let Ok(mut node) = ui.nodes.get_mut(slot.root) {
            let l = Val::Px(p.x * inv);
            let t = Val::Px(p.y * inv);
            if node.display != Display::Flex || node.left != l || node.top != t {
                node.display = Display::Flex;
                node.left = l;
                node.top = t;
            }
        }
        if let Ok(mut vis) = ui.vis.get_mut(slot.root) {
            vis.set_if_neq(Visibility::Inherited);
        }
        if let Ok(mut z) = ui.z_indices.get_mut(slot.root) {
            let target_z = compass_icon_draw_order(icon);
            if z.0 != target_z {
                z.0 = target_z;
            }
        }

        // Objective highlight backing disc, breathing ring, and expanding radar ripple.
        if highlighted {
            let urgent = icon.priority == MapIconPriority::Urgent;
            let accent = bevy_priority_accent_color(icon.priority);
            let breathe = objective_breathe_alpha(now_secs, urgent);
            let rim_tight = coords.is_some()
                && !compass_shape_contains_disc(inner_local, square, p, size * PULSE_RING_MAX);
            let compact = clamped || rim_tight;
            let (ring_r, ring_a) = compass_pulse_ring_sample(now_secs, urgent);

            let disc_d = size * 1.12 * inv;
            if let Ok(mut node) = ui.nodes.get_mut(slot.highlight_disc) {
                set_centered_box(&mut node, 0.0, 0.0, disc_d, disc_d);
            }
            if let Ok(mut vis) = ui.vis.get_mut(slot.highlight_disc) {
                vis.set_if_neq(Visibility::Inherited);
            }

            let inner_d = size * 1.16 * inv;
            if let Ok(mut node) = ui.nodes.get_mut(slot.highlight_ring) {
                set_centered_box(&mut node, 0.0, 0.0, inner_d, inner_d);
            }
            if let Ok(mut border) = ui.borders.get_mut(slot.highlight_ring) {
                *border = BorderColor::all(accent.with_alpha(breathe.clamp(0.0, 1.0)));
            }
            if let Ok(mut vis) = ui.vis.get_mut(slot.highlight_ring) {
                vis.set_if_neq(Visibility::Inherited);
            }

            let (pulse_r, pulse_a) = if compact {
                (0.55 + (ring_r - 0.58) * 0.45, ring_a * 0.85)
            } else {
                (ring_r, ring_a)
            };
            let show_pulse = pulse_a > 0.01;
            if let Ok(mut vis) = ui.vis.get_mut(slot.pulse_ring) {
                vis.set_if_neq(visible_if(show_pulse));
            }
            if show_pulse {
                let pulse_d = size * pulse_r * 2.0 * inv;
                if let Ok(mut node) = ui.nodes.get_mut(slot.pulse_ring) {
                    set_centered_box(&mut node, 0.0, 0.0, pulse_d, pulse_d);
                }
                if let Ok(mut border) = ui.borders.get_mut(slot.pulse_ring) {
                    *border = BorderColor::all(accent.with_alpha(pulse_a.clamp(0.0, 1.0)));
                }
            }
        } else {
            for e in [slot.highlight_disc, slot.highlight_ring, slot.pulse_ring] {
                if let Ok(mut vis) = ui.vis.get_mut(e) {
                    vis.set_if_neq(Visibility::Hidden);
                }
            }
        }

        // Selected spawn gold ring.
        if let Ok(mut vis) = ui.vis.get_mut(slot.select_ring) {
            vis.set_if_neq(visible_if(icon.selected));
        }
        if icon.selected {
            let sel_d = size * 1.3 * inv;
            if let Ok(mut node) = ui.nodes.get_mut(slot.select_ring) {
                set_centered_box(&mut node, 0.0, 0.0, sel_d, sel_d);
            }
        }

        // Icon visual body: VFS texture, procedural player arrow, or procedural glyph disc.
        let base_color = match icon.kind {
            MapIconKind::FireteamMate => Color::srgb_u8(0x4e, 0xa6, 0x4e),
            MapIconKind::ObjectiveCarrier | MapIconKind::Objective => theme::ACCENT_GOLD,
            MapIconKind::LocalPlayer => Color::WHITE,
            _ => bevy_team_color(icon.team),
        };
        let vfs_art = icon
            .kind
            .art_path(icon.team)
            .and_then(|path| params.data.icons.get(path));
        let is_player_arrow = matches!(
            icon.kind,
            MapIconKind::LocalPlayer
                | MapIconKind::Teammate
                | MapIconKind::FireteamMate
                | MapIconKind::Disguised
        ) && icon.yaw.is_some();

        if let Some(img_asset) = vfs_art {
            let is_mortar = matches!(
                icon.kind,
                MapIconKind::MortarImpact | MapIconKind::MortarImpactOutOfMap
            );
            let tint = if icon.kind == MapIconKind::MortarImpactOutOfMap {
                Color::srgba(1.0, 1.0, 1.0, 0.5)
            } else {
                Color::WHITE
            };
            let angle = if is_mortar {
                let yaw = icon.yaw.unwrap_or(0.0).to_radians();
                let dir = proj.world_dir_to_screen(Vec2::new(yaw.cos(), yaw.sin()));
                dir.y.atan2(dir.x) + 135_f32.to_radians()
            } else {
                0.0
            };
            let sz = size * inv;
            if let Ok(mut node) = ui.nodes.get_mut(slot.art) {
                set_centered_box(&mut node, 0.0, 0.0, sz, sz);
            }
            if let Ok(mut img) = ui.images.get_mut(slot.art) {
                if img.image != img_asset.handle {
                    img.image = img_asset.handle.clone();
                }
                if img.color != tint {
                    img.color = tint;
                }
            }
            if let Ok(mut tf) = ui.transforms.get_mut(slot.art) {
                *tf = UiTransform::from_rotation(Rot2::radians(angle));
            }
            if let Ok(mut vis) = ui.vis.get_mut(slot.art) {
                vis.set_if_neq(Visibility::Inherited);
            }
            if let Ok(mut vis) = ui.vis.get_mut(slot.glyph_bg) {
                vis.set_if_neq(Visibility::Hidden);
            }
        } else if is_player_arrow && let Some(art_res) = params.art.as_deref() {
            let yaw_rad = icon.yaw.unwrap_or(0.0).to_radians();
            let raw_dir = proj.world_dir_to_screen(Vec2::new(yaw_rad.cos(), yaw_rad.sin()));
            let dir = if raw_dir.length_squared() > 1e-6 {
                raw_dir.normalize()
            } else {
                Vec2::NEG_Y
            };
            let angle = compass_arrow_rotation_rad(dir);
            let sz = size * 1.45 * inv;
            if let Ok(mut node) = ui.nodes.get_mut(slot.art) {
                set_centered_box(&mut node, 0.0, 0.0, sz, sz);
            }
            if let Ok(mut img) = ui.images.get_mut(slot.art) {
                if img.image != art_res.player_arrow {
                    img.image = art_res.player_arrow.clone();
                }
                if img.color != base_color {
                    img.color = base_color;
                }
            }
            if let Ok(mut tf) = ui.transforms.get_mut(slot.art) {
                *tf = UiTransform::from_rotation(Rot2::radians(angle));
            }
            if let Ok(mut vis) = ui.vis.get_mut(slot.art) {
                vis.set_if_neq(Visibility::Inherited);
            }
            if let Ok(mut vis) = ui.vis.get_mut(slot.glyph_bg) {
                vis.set_if_neq(Visibility::Hidden);
            }
        } else {
            let is_player_dot = matches!(
                icon.kind,
                MapIconKind::LocalPlayer
                    | MapIconKind::Teammate
                    | MapIconKind::FireteamMate
                    | MapIconKind::Disguised
            );
            let diameter = if is_player_dot { size } else { size * 0.9 } * inv;
            let fill = if is_player_dot {
                base_color
            } else {
                let s = base_color.to_srgba();
                Color::srgba(s.red * 0.85, s.green * 0.85, s.blue * 0.85, s.alpha)
            };
            if let Ok(mut node) = ui.nodes.get_mut(slot.glyph_bg) {
                set_centered_box(&mut node, 0.0, 0.0, diameter, diameter);
            }
            if let Ok(mut bg) = ui.bgs.get_mut(slot.glyph_bg)
                && bg.0 != fill
            {
                bg.0 = fill;
            }
            if let Ok((mut txt, mut font, _)) = ui.texts.get_mut(slot.glyph_text) {
                let glyph = icon.kind.glyph();
                if txt.0 != glyph {
                    txt.0.clear();
                    txt.0.push_str(glyph);
                }
                font.font_size = FontSize::Px((size * 0.55).max(7.0) * inv);
            }
            if let Ok(mut vis) = ui.vis.get_mut(slot.glyph_bg) {
                vis.set_if_neq(Visibility::Inherited);
            }
            if let Ok(mut vis) = ui.vis.get_mut(slot.art) {
                vis.set_if_neq(Visibility::Hidden);
            }
        }

        // Outward directional rim-beacon chevron for off-compass primary / urgent objectives.
        let delta = raw_p - centre_local;
        let show_beacon = clamped && highlighted && delta.length() >= 1e-2 && params.art.is_some();
        if let Ok(mut vis) = ui.vis.get_mut(slot.rim_beacon) {
            vis.set_if_neq(visible_if(show_beacon));
        }
        if show_beacon && let Some(art_res) = params.art.as_deref() {
            let dir = delta.normalize();
            let urgent = icon.priority == MapIconPriority::Urgent;
            let accent = bevy_priority_accent_color(icon.priority);
            let alpha = 0.72 + 0.28 * objective_breathe_alpha(now_secs, urgent);
            let offset = dir * (size * 0.62 + 2.5) * inv;
            let beacon_sz = 9.0 * inv;
            if let Ok(mut node) = ui.nodes.get_mut(slot.rim_beacon) {
                set_centered_box(&mut node, offset.x, offset.y, beacon_sz, beacon_sz);
            }
            if let Ok(mut img) = ui.images.get_mut(slot.rim_beacon) {
                if img.image != art_res.rim_chevron {
                    img.image = art_res.rim_chevron.clone();
                }
                img.color = accent.with_alpha(alpha.clamp(0.0, 1.0));
            }
            if let Ok(mut tf) = ui.transforms.get_mut(slot.rim_beacon) {
                *tf = UiTransform::from_rotation(Rot2::radians(compass_arrow_rotation_rad(dir)));
            }
        }
    }

    // Park unused pooled icon slots cleanly.
    for slot in entities.icon_pool.iter().skip(used) {
        if let Ok(mut node) = ui.nodes.get_mut(slot.root)
            && node.display != Display::None
        {
            node.display = Display::None;
        }
        if let Ok(mut vis) = ui.vis.get_mut(slot.root) {
            vis.set_if_neq(Visibility::Hidden);
        }
    }

    // Cardinal markers (`N`, `E`, `S`, `W`) around the bezel ring.
    let show_cardinals = style & COMPASS_CARDINAL_POINTS != 0;
    if let Ok(mut vis) = ui.vis.get_mut(entities.cardinals_layer) {
        vis.set_if_neq(visible_if(show_cardinals));
    }
    if show_cardinals {
        let radius = inner.w * 0.5 + (outer.w - inner.w) * 0.25;
        let font_px = vs.px(7.0).max(8.0) * inv;
        let box_w = (font_px * 2.2).max(16.0);
        let box_h = (font_px * 1.5).max(12.0);
        for (idx, &(_, bearing)) in PRIMARY_CARDINALS.iter().enumerate() {
            let dir = screen_dir(compass_screen_angle(bearing, live.yaw, north_up));
            let pos = (centre_local + dir * radius) * inv;
            if let Ok(mut node) = ui.nodes.get_mut(entities.cardinals[idx]) {
                set_centered_box(&mut node, pos.x, pos.y, box_w, box_h);
            }
            if let Ok((_, mut font, _)) = ui.texts.get_mut(entities.cardinal_texts[idx]) {
                font.font_size = FontSize::Px(font_px);
            }
        }
    }

    // Primary-objective caption below the compass bezel.
    if let Some(obj) = primary.as_ref() {
        let cap = compass_caption_rect(outer, &vs);
        if let Ok(mut vis) = ui.vis.get_mut(entities.caption_root) {
            vis.set_if_neq(Visibility::Inherited);
        }
        if let Ok(mut node) = ui.nodes.get_mut(entities.caption_root) {
            let (l, t, w, h) = (
                Val::Px(cap.x * inv),
                Val::Px(cap.y * inv),
                Val::Px(cap.w * inv),
                Val::Px(cap.h * inv),
            );
            if node.left != l || node.top != t || node.width != w || node.height != h {
                node.left = l;
                node.top = t;
                node.width = w;
                node.height = h;
            }
        }
        let urgent = obj.priority == MapIconPriority::Urgent;
        let accent = bevy_priority_accent_color(obj.priority);
        let breathe = objective_breathe_alpha(now_secs, urgent).clamp(0.0, 1.0);
        let accent_live = accent.with_alpha(breathe);
        if let Ok(mut bg) = ui.bgs.get_mut(entities.caption_bar) {
            bg.0 = accent_live;
        }
        if let Ok(mut bg) = ui.bgs.get_mut(entities.caption_dot) {
            bg.0 = accent_live;
        }
        if let Ok((_, mut font, _)) = ui.texts.get_mut(entities.caption_tab_text) {
            font.font_size = FontSize::Px(vs.px(4.4).clamp(7.5, 10.0) * inv);
        }
        let font_px = vs.px(6.6).clamp(9.0, 13.0);
        let dist_text = format_map_distance(obj.distance_units, cvar_cache.draw_unit);
        let approx_dist_w = dist_text.chars().count() as f32 * font_px * 0.62;
        let avail_name_w = (cap.w - 5.0 - approx_dist_w - 6.0 - 14.5).max(20.0);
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
            theme::TEXT_PARCHMENT
        };

        if let Ok((mut txt, mut font, mut col)) = ui.texts.get_mut(entities.caption_name) {
            if txt.0 != label {
                txt.0 = label;
            }
            font.font_size = FontSize::Px(font_px * inv);
            col.0 = name_color;
        }
        if let Ok((mut txt, mut font, _)) = ui.texts.get_mut(entities.caption_dist) {
            if txt.0 != dist_text {
                txt.0 = dist_text;
            }
            font.font_size = FontSize::Px(font_px * inv);
        }
    } else if let Ok(mut vis) = ui.vis.get_mut(entities.caption_root) {
        vis.set_if_neq(Visibility::Hidden);
    }
}

/// Draws the on-demand expanded automap (`+mapexpand`) and active territory capture-zone bar when
/// active. Never runs during normal gameplay (gated by `any_egui_overlay_visible`).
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
    cache.cvars.refresh(&cvars.0);
    let (_, draw_expanded, draw_capture_bar) = compass_pass_flags(
        cache.cvars.draw_2d,
        cache.cvars.draw_compass,
        automap.visible,
        automap.expanded,
        false,
        state.active_capture_zone.is_some(),
    );
    if !draw_expanded && !draw_capture_bar {
        return;
    }
    let CompassCache {
        textures,
        live,
        icons,
        expanded_scratch,
        cvars: cvar_cache,
    } = &mut *cache;
    if draw_expanded && (data.is_changed() || textures.synced.is_none()) {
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

    if draw_capture_bar && let Some(zone) = state.active_capture_zone.as_ref() {
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Background,
            egui::Id::new("etgold_compass"),
        ));
        let status_rect = state.territory.is_active().then(|| {
            let ov = state.territory.map_overlay_ref();
            let has_dom = ov.hold_team.is_some() && ov.hold_progress_pct > 0;
            crate::ui::territory_hud::territory_status_occupied_rect(content, &vs, &layout, has_dom)
        });
        let bar_rect = active_capture_zone_bar_rect_stacked(content, &vs, status_rect.flatten());
        paint_active_capture_zone_bar(&painter, bar_rect, zone, now_secs);
    }
    if !draw_expanded {
        return;
    }
    let coords = data.effective_coords(state);
    let Some(c) = coords.as_ref() else {
        return;
    };
    let draw_unit = cvar_cache.draw_unit;
    live.refresh(&session);
    let live = &*live;
    let fireteams = fireteams.fireteams(state);
    let fireteam =
        fireteam_of(&fireteams, live.local_client).map_or(&[][..], |f| f.members.as_slice());
    let mortar_marker = mortar.as_deref().and_then(|m| m.impact_marker());

    collect_map_icons_into(icons, state, live, fireteam, cvar_cache.spawns, true);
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

/// Bevy plugin for the native HUD compass minimap and on-demand expanded automap.
pub struct CompassPlugin;

impl Plugin for CompassPlugin {
    fn build(&self, app: &mut App) {
        register_compass_map_shader(app);
        // `UiMaterialPlugin` needs the asset server; headless apps keep the plain `bevy_ui` disc.
        if app.world().contains_resource::<AssetServer>()
            && !app.is_plugin_added::<UiMaterialPlugin<CompassMapMaterial>>()
        {
            app.add_plugins(UiMaterialPlugin::<CompassMapMaterial>::default());
        }
        app.add_systems(Startup, spawn_compass_hud_system)
            .add_systems(
                Update,
                update_compass_hud_system.after(crate::ui::hud::layout_hud_system),
            )
            .add_systems(
                EguiPrimaryContextPass,
                render_compass_system.run_if(crate::ui::any_egui_overlay_visible),
            );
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

    #[test]
    fn native_compass_layout_and_marker_helpers_match_bezel_geometry() {
        let vs = VirtualScreen::new(1920.0, 1080.0, 1.0);
        let anchor = HudAnchor::top_right(layout::COMPASS);
        let (outer, inner) = compass_outer_inner_rects(anchor, &vs);
        assert!((outer.w / inner.w - 1.25).abs() < 1e-4);
        assert!((outer.center() - inner.center()).length() < 1e-4);

        // Caption sits below the compass bezel and clears the round timer (24 virtual units below).
        let cap = compass_caption_rect(outer, &vs);
        assert!(cap.y >= outer.bottom());
        assert!((cap.right() - outer.right()).abs() < 1e-3);
        assert!(cap.w >= outer.w);

        // Circular & square rim clamping pull exterior points strictly inside the inset rim.
        let c_inner = CompassRect::new(0.0, 0.0, 100.0, 100.0);
        assert!(compass_shape_contains(
            c_inner,
            false,
            Vec2::new(50.0, 50.0)
        ));
        assert!(!compass_shape_contains(c_inner, false, Vec2::new(5.0, 5.0)));
        assert!(compass_shape_contains(c_inner, true, Vec2::new(5.0, 5.0)));
        let clamped_circle = compass_shape_clamp(c_inner, false, Vec2::new(200.0, 50.0), 6.0);
        assert!((clamped_circle.x - 94.0).abs() < 1e-3);
        assert!((clamped_circle.y - 50.0).abs() < 1e-3);
        let clamped_sq = compass_shape_clamp(c_inner, true, Vec2::new(200.0, -50.0), 6.0);
        assert!((clamped_sq.x - 94.0).abs() < 1e-3);
        assert!((clamped_sq.y - 6.0).abs() < 1e-3);

        // Arrow rotation maps cardinal screen directions clockwise from up (-Y).
        assert!(compass_arrow_rotation_rad(Vec2::NEG_Y).abs() < 1e-5);
        assert!((compass_arrow_rotation_rad(Vec2::X) - std::f32::consts::FRAC_PI_2).abs() < 1e-5);
        assert!(
            (compass_arrow_rotation_rad(Vec2::NEG_X) + std::f32::consts::FRAC_PI_2).abs() < 1e-5
        );
    }
}
