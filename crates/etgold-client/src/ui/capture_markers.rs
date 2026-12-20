//! Restrained 2D screen-projected tactical capture-point badges (`A`, `B`, ...) in the 2003 W:ET
//! palette (#164).
//!
//! Badges project above each capture point's 3D flagpole (`et_to_bevy_pos`) using a pre-spawned
//! native `bevy_ui` node pool (zero `bevy_egui` work during gameplay), fade smoothly near the
//! screen center so aiming/scoping is never obstructed, clamp by distance, and honor both
//! `cg_drawObjectiveMarkers` and `cg_draw2D 0`.

use std::fmt::Write as _;

use bevy::camera::CameraUpdateSystems;
use bevy::ecs::system::SystemParam;
use bevy::image::TRANSPARENT_IMAGE_HANDLE;
use bevy::platform::collections::HashMap;
use bevy::prelude::*;
use bevy::ui::UiSystems;
use bevy::window::PrimaryWindow;
use bevy_egui::egui;
use etgold_cgame::{GameStateKind, Team as CgTeam};
use etgold_cvar::CvarFlags;
use etgold_physics::EntityFlags;

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::render::coords::et_to_bevy_pos;
use crate::ui::command_map::guidance::{has_guidance, world_targets};
use crate::ui::command_map::{
    CommandMapData, MapIconPriority, action_art, action_label, objective_breathe_alpha,
    write_map_distance,
};
use crate::ui::fill_abs;
use crate::ui::state::{CvarStore, UiOverlays, UiScreen};
use crate::ui::theme;

/// Cvar controlling in-world 2D projected capture-point tactical badges (`1` = enabled).
pub const CG_DRAW_OBJECTIVE_MARKERS: &str = "cg_drawObjectiveMarkers";

/// Maximum 3D world distance (Quake units, ~104 m) at which projected badges remain visible.
pub const CAPTURE_MARKER_MAX_DIST_UNITS: f32 = 4096.0;

/// Z-up height offset (Quake units) placing the projected badge cleanly above the 144-unit pole.
pub const CAPTURE_MARKER_Z_OFFSET: f32 = 156.0;

/// Pre-spawned native `bevy_ui` projected badge slots (bounds per-frame work and avoids spawns).
const MAX_CAPTURE_MARKERS: usize = 24;

/// Translucent in-game badge housing fill (`rgba(6, 8, 7, 224)`, matching `ET_WINDOW_INGAME_BG`).
const BADGE_BG: Color = Color::srgba_u8(6, 8, 7, 224);
/// Crisp 1px badge border (`rgba(136, 136, 136, 136)`, matching `ET_BORDER`).
const BADGE_BORDER: Color = Color::srgba_u8(136, 136, 136, 136);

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

/// Marker on the native `bevy_ui` capture-markers root container.
#[derive(Component)]
pub struct CaptureMarkersRoot;

#[derive(Clone, Copy)]
struct CaptureMarkerSlot {
    root: Entity,
    badge: Entity,
    top_bar: Entity,
    progress_fill: Entity,
    icon: Entity,
    label: Entity,
    dist: Entity,
}

#[derive(Resource)]
struct CaptureMarkerEntities {
    root: Entity,
    slots: [CaptureMarkerSlot; MAX_CAPTURE_MARKERS],
}

#[derive(Default)]
pub struct CaptureMarkerCvarCache {
    generation: Option<u64>,
    draw_2d: bool,
    draw_markers: bool,
    draw_unit: i32,
    occupied: Vec<Rect>,
    anchor_positions: HashMap<usize, glam::Vec3>,
    label_cache: Vec<(Option<&'static str>, String, String)>,
    label_scratch: String,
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

    fn write_label_into_scratch(
        &mut self,
        tag: Option<&'static str>,
        raw: &str,
        seconds: Option<i32>,
    ) -> bool {
        let Self {
            label_cache,
            label_scratch,
            ..
        } = self;
        let base_label: &str = if let Some(pos) = label_cache
            .iter()
            .position(|(t, r, _)| *t == tag && r == raw)
        {
            label_cache[pos].2.as_str()
        } else {
            if label_cache.len() >= 64 {
                label_cache.clear();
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
            label_cache.push((tag, raw.to_owned(), formatted));
            label_cache
                .last()
                .map_or("", |(_, _, formatted)| formatted.as_str())
        };
        if base_label.is_empty() {
            return false;
        }
        label_scratch.clear();
        label_scratch.push_str(base_label);
        if let Some(seconds) = seconds {
            let _ = write!(label_scratch, " {seconds}s");
        }
        true
    }
}

#[inline]
fn mul_alpha(color: Color, alpha: f32) -> Color {
    let s = color.to_srgba();
    Color::srgba(s.red, s.green, s.blue, s.alpha * alpha.clamp(0.0, 1.0))
}

#[inline]
fn rects_overlap(a: Rect, b: Rect) -> bool {
    a.min.x < b.max.x && a.max.x > b.min.x && a.min.y < b.max.y && a.max.y > b.min.y
}

fn set_display(node: &mut Mut<'_, Node>, visible: bool) {
    let target = if visible {
        Display::Flex
    } else {
        Display::None
    };
    if (**node).display != target {
        node.display = target;
    }
}

fn spawn_marker_slot(commands: &mut Commands, parent: Entity) -> CaptureMarkerSlot {
    let root = commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                left: Val::Px(0.0),
                top: Val::Px(0.0),
                width: Val::Px(0.0),
                height: Val::Px(0.0),
                flex_direction: FlexDirection::Column,
                align_items: AlignItems::Center,
                ..default()
            },
            UiTransform::IDENTITY,
            Visibility::Hidden,
        ))
        .id();

    let top_bar = commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                left: Val::Px(0.0),
                right: Val::Px(0.0),
                top: Val::Px(0.0),
                height: Val::Px(2.0),
                ..default()
            },
            BackgroundColor(theme::TEXT_MUTED),
        ))
        .id();

    let progress_fill = commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                left: Val::Px(0.0),
                bottom: Val::Px(0.0),
                width: Val::Percent(0.0),
                height: Val::Px(1.5),
                ..default()
            },
            BackgroundColor(theme::ACCENT_GOLD),
            Visibility::Hidden,
        ))
        .id();

    let icon = commands
        .spawn((
            Node {
                width: Val::Px(16.0),
                height: Val::Px(16.0),
                flex_shrink: 0.0,
                display: Display::None,
                ..default()
            },
            ImageNode {
                image: TRANSPARENT_IMAGE_HANDLE,
                color: Color::WHITE,
                image_mode: NodeImageMode::Stretch,
                ..default()
            },
        ))
        .id();

    let label = commands
        .spawn((
            Text::new(""),
            TextFont::from_font_size(FontSize::Px(11.0)),
            TextColor(theme::TEXT_PARCHMENT),
            TextLayout::no_wrap(),
        ))
        .id();

    let badge = commands
        .spawn((
            Node {
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::Center,
                justify_content: JustifyContent::Center,
                flex_shrink: 0.0,
                column_gap: Val::Px(2.0),
                min_width: Val::Px(22.0),
                height: Val::Px(20.0),
                padding: UiRect {
                    left: Val::Px(5.0),
                    right: Val::Px(5.0),
                    top: Val::Px(2.0),
                    bottom: Val::Px(1.0),
                },
                border: UiRect::all(Val::Px(1.0)),
                ..default()
            },
            BackgroundColor(BADGE_BG),
            BorderColor::all(BADGE_BORDER),
        ))
        .add_children(&[top_bar, progress_fill, icon, label])
        .id();

    let dist = commands
        .spawn((
            Node {
                margin: UiRect::top(Val::Px(1.5)),
                flex_shrink: 0.0,
                ..default()
            },
            Text::new(""),
            TextFont::from_font_size(FontSize::Px(8.5)),
            TextColor(theme::TEXT_PARCHMENT),
            TextLayout::no_wrap(),
            Visibility::Hidden,
        ))
        .id();

    commands.entity(root).add_children(&[badge, dist]);
    commands.entity(parent).add_child(root);

    CaptureMarkerSlot {
        root,
        badge,
        top_bar,
        progress_fill,
        icon,
        label,
        dist,
    }
}

fn spawn_capture_markers_system(mut commands: Commands) {
    // Behind HUD/scope optics (`GlobalZIndex(8)`), matching overhead fireteam sprites.
    let root = commands
        .spawn((
            CaptureMarkersRoot,
            fill_abs(),
            Visibility::Hidden,
            GlobalZIndex(8),
        ))
        .id();
    let slots = std::array::from_fn(|_| spawn_marker_slot(&mut commands, root));
    commands.insert_resource(CaptureMarkerEntities { root, slots });
}

/// Registers `cg_drawObjectiveMarkers` (`1` = enabled) on startup.
pub fn register_capture_marker_cvars_system(mut cvars: ResMut<CvarStore>) {
    let _ = cvars
        .0
        .register(CG_DRAW_OBJECTIVE_MARKERS, "1", CvarFlags::ARCHIVE);
}

#[derive(SystemParam)]
struct CaptureMarkerReadParams<'w, 's> {
    windows: Query<'w, 's, &'static Window, With<PrimaryWindow>>,
    ui_scale: Option<Res<'w, UiScale>>,
    screen: Res<'w, State<UiScreen>>,
    overlays: Res<'w, UiOverlays>,
    frame: Res<'w, LiveFrame>,
    session: Res<'w, ClientGameSession>,
    cvars: Res<'w, CvarStore>,
    time: Option<Res<'w, Time<Real>>>,
    map: Res<'w, CommandMapData>,
    anchors: Query<
        'w,
        's,
        (
            &'static crate::render::bsp_loader::InlineBrushModel,
            &'static Transform,
        ),
    >,
    cameras: Query<
        'w,
        's,
        (&'static Camera, &'static GlobalTransform),
        (
            With<Camera3d>,
            Without<crate::render::SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
}

#[derive(SystemParam)]
struct CaptureMarkerUiQueries<'w, 's> {
    nodes: Query<'w, 's, &'static mut Node>,
    transforms: Query<'w, 's, &'static mut UiTransform>,
    vis: Query<'w, 's, &'static mut Visibility>,
    bgs: Query<'w, 's, &'static mut BackgroundColor>,
    borders: Query<'w, 's, &'static mut BorderColor>,
    images: Query<'w, 's, &'static mut ImageNode>,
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

/// Projects nearby territory and mission objectives into native `bevy_ui` badge nodes after
/// camera and transform propagation (zero `bevy_egui` work during gameplay).
#[allow(clippy::too_many_lines)]
pub(crate) fn update_capture_markers_system(
    params: CaptureMarkerReadParams<'_, '_>,
    entities: Option<Res<CaptureMarkerEntities>>,
    mut ui: CaptureMarkerUiQueries<'_, '_>,
    mut cvar_cache: Local<CaptureMarkerCvarCache>,
) {
    let Some(entities) = entities.as_deref() else {
        return;
    };
    let state = &params.session.cgame.state;
    cvar_cache.refresh(&params.cvars.0);
    if !should_draw_capture_markers(
        *params.screen.get() == UiScreen::InGame,
        params.frame.active,
        params.overlays.show_limbo,
        params.overlays.show_scoreboard,
        state.match_info.game_state == GameStateKind::Intermission,
        has_guidance(state),
        cvar_cache.draw_2d,
        cvar_cache.draw_markers,
    ) {
        if let Ok(mut vis) = ui.vis.get_mut(entities.root) {
            vis.set_if_neq(Visibility::Hidden);
        }
        return;
    }
    let Some((camera, cam_tf)) = params
        .cameras
        .iter()
        .filter(|(c, _)| c.is_active)
        .min_by_key(|(c, _)| c.order)
    else {
        if let Ok(mut vis) = ui.vis.get_mut(entities.root) {
            vis.set_if_neq(Visibility::Hidden);
        }
        return;
    };

    if let Ok(mut vis) = ui.vis.get_mut(entities.root) {
        vis.set_if_neq(Visibility::Visible);
    }

    let (win_w, win_h) = params
        .windows
        .single()
        .map_or((1920.0, 1080.0), |w| (w.width(), w.height()));
    let inv = 1.0 / params.ui_scale.as_deref().map_or(1.0, |s| s.0).max(0.01);
    let screen_center = Vec2::new(win_w * 0.5, win_h * 0.5);
    let min_dim = win_w.min(win_h);
    let ps = params.session.cgame.prediction.predicted_player_state();
    let viewer_origin = ps.origin;
    let zooming = ps.e_flags as u32 & EntityFlags::ZOOMING.bits() != 0;
    let now_secs = params.time.as_deref().map_or(0.0, Time::elapsed_secs_f64);
    let anim_secs = (now_secs * 20.0).floor() / 20.0;
    let draw_unit = cvar_cache.draw_unit;
    let team = CgTeam::from_i32(i32::from(
        ps.persistant
            .get(etgold_physics::pmove::PERS_TEAM)
            .copied()
            .unwrap_or(3),
    ));

    let cache = &mut *cvar_cache;
    cache.occupied.clear();
    let mut anchors_built = false;
    let mut used = 0usize;

    let badge_h = Val::Px(20.0 * inv);
    let badge_min_w = Val::Px(22.0 * inv);
    let badge_gap = Val::Px(2.0 * inv);
    let badge_pad = UiRect {
        left: Val::Px(5.0 * inv),
        right: Val::Px(5.0 * inv),
        top: Val::Px(2.0 * inv),
        bottom: Val::Px(1.0 * inv),
    };
    let top_bar_h = Val::Px(2.0 * inv);
    let prog_h = Val::Px(1.5 * inv);
    let icon_sz = Val::Px(16.0 * inv);
    let label_font = FontSize::Px(11.0 * inv);
    let dist_font = FontSize::Px(8.5 * inv);
    let dist_margin = UiRect::top(Val::Px(1.5 * inv));

    world_targets(
        state,
        team,
        viewer_origin,
        params.frame.cg_time_ms,
        |mut pt| {
            if used >= MAX_CAPTURE_MARKERS {
                return;
            }
            if let Some(index) = pt.anchor {
                if !anchors_built {
                    cache.anchor_positions.clear();
                    for (b, coach) in &params.anchors {
                        cache
                            .anchor_positions
                            .entry(b.model_index)
                            .or_insert_with(|| {
                                crate::render::coords::bevy_to_et_pos(coach.translation)
                            });
                    }
                    anchors_built = true;
                }
                if let Some(&pos) = cache.anchor_positions.get(&index) {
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
            let Ok(screen_pos) = camera.world_to_viewport(cam_tf, world_bevy) else {
                return;
            };
            if screen_pos.x < -24.0
                || screen_pos.x > win_w + 24.0
                || screen_pos.y < -24.0
                || screen_pos.y > win_h + 24.0
            {
                return;
            }

            if !cache.write_label_into_scratch(pt.tag, pt.label, pt.seconds) {
                return;
            }

            let symbol = action_art(pt.tag).and_then(|path| params.map.icons.get(path));
            let inset = if symbol.is_some() { 18.0 } else { 0.0 };
            let approx_text_w = cache.label_scratch.chars().count() as f32 * 6.6;
            let box_size = Vec2::new((approx_text_w + inset + 10.0).max(22.0), 20.0);
            let mut badge = Rect::from_center_size(screen_pos, box_size);
            if box_size.x > 22.0 {
                // Adjacent objectives can project to the same pixel. Include the distance
                // line and allow at most two rows of displacement from the anchor.
                let Some(rect) = [0.0, -36.0, 36.0, -72.0, 72.0].into_iter().find_map(|dy| {
                    let rect = Rect::from_center_size(screen_pos + Vec2::new(0.0, dy), box_size);
                    let c = rect.center();
                    let in_bounds = c.x >= 0.0 && c.x <= win_w && c.y >= 0.0 && c.y <= win_h;
                    (in_bounds && !cache.occupied.iter().any(|&r| rects_overlap(r, rect)))
                        .then_some(rect)
                }) else {
                    return;
                };
                badge = rect;
            }

            // A long label must fade before its leading edge crosses the reticle.
            let aim_pos = if box_size.x > 22.0 {
                screen_center.clamp(badge.min, badge.max)
            } else {
                screen_pos
            };
            let center_alpha = center_screen_fade_alpha(
                egui::pos2(aim_pos.x, aim_pos.y),
                egui::pos2(screen_center.x, screen_center.y),
                min_dim,
                zooming,
            );
            let raw_alpha = (dist_alpha * center_alpha).clamp(0.0, 1.0);
            if raw_alpha <= 0.02 {
                return;
            }
            // Quantize opacity to 64 steps so steady sub-pixel jitter doesn't churn styles.
            let alpha = (raw_alpha * 64.0).round() / 64.0;

            if box_size.x > 22.0 {
                cache.occupied.push(Rect {
                    min: badge.min - Vec2::new(2.0, 14.0),
                    max: badge.max + Vec2::new(2.0, 14.0),
                });
            }

            let slot = entities.slots[used];
            used += 1;

            let center = badge.center();
            if let Ok(mut tf) = ui.transforms.get_mut(slot.root) {
                tf.set_if_neq(UiTransform::from_translation(Val2::new(
                    Val::Px(center.x * inv),
                    Val::Px(badge.min.y * inv),
                )));
            }
            if let Ok(mut vis) = ui.vis.get_mut(slot.root) {
                vis.set_if_neq(Visibility::Inherited);
            }

            let contested = pt.contested;
            let cut_off = pt.cut_off;
            let pct = pt.progress * 100.0;
            let accent = match pt.owner {
                CgTeam::Axis => theme::ACCENT_CRIMSON,
                CgTeam::Allies => theme::ACCENT_ALLIES,
                CgTeam::Free | CgTeam::Spectator => theme::TEXT_MUTED,
            };
            let border_col = if cut_off || pt.priority == MapIconPriority::Urgent {
                mul_alpha(theme::ACCENT_URGENT, alpha)
            } else if contested {
                let pulse = 0.55 + 0.45 * objective_breathe_alpha(anim_secs, true);
                mul_alpha(theme::ACCENT_GOLD, alpha * pulse)
            } else {
                mul_alpha(BADGE_BORDER, alpha)
            };

            if let Ok(mut node) = ui.nodes.get_mut(slot.badge) {
                let cur: &Node = &node;
                if cur.min_width != badge_min_w
                    || cur.height != badge_h
                    || cur.column_gap != badge_gap
                    || cur.padding != badge_pad
                {
                    node.min_width = badge_min_w;
                    node.height = badge_h;
                    node.column_gap = badge_gap;
                    node.padding = badge_pad;
                }
            }
            if let Ok(mut bg) = ui.bgs.get_mut(slot.badge) {
                bg.set_if_neq(BackgroundColor(mul_alpha(BADGE_BG, alpha)));
            }
            if let Ok(mut border) = ui.borders.get_mut(slot.badge) {
                border.set_if_neq(BorderColor::all(border_col));
            }

            // 2px faction accent bar along the top edge.
            if let Ok(mut node) = ui.nodes.get_mut(slot.top_bar)
                && node.height != top_bar_h
            {
                node.height = top_bar_h;
            }
            if let Ok(mut bg) = ui.bgs.get_mut(slot.top_bar) {
                bg.set_if_neq(BackgroundColor(mul_alpha(accent, alpha)));
            }

            // Optional action pictogram.
            if let Ok(mut node) = ui.nodes.get_mut(slot.icon) {
                set_display(&mut node, symbol.is_some());
                if symbol.is_some() && (node.width != icon_sz || node.height != icon_sz) {
                    node.width = icon_sz;
                    node.height = icon_sz;
                }
            }
            if let Some(art) = symbol
                && let Ok(mut img) = ui.images.get_mut(slot.icon)
            {
                if img.image != art.handle {
                    img.image = art.handle.clone();
                }
                let tint = mul_alpha(Color::WHITE, alpha);
                if img.color != tint {
                    img.color = tint;
                }
            }

            // Badge label text.
            let letter_col = if cut_off {
                mul_alpha(theme::ACCENT_URGENT, alpha)
            } else if contested {
                mul_alpha(theme::ACCENT_GOLD, alpha)
            } else {
                mul_alpha(theme::TEXT_PARCHMENT, alpha)
            };
            if let Ok((mut txt, mut font, mut col)) = ui.texts.get_mut(slot.label) {
                if txt.0 != cache.label_scratch {
                    txt.0.clone_from(&cache.label_scratch);
                }
                if font.font_size != label_font {
                    font.font_size = label_font;
                }
                if col.0 != letter_col {
                    col.0 = letter_col;
                }
            }

            // Subtle bottom progress strip inside the badge while actively capturing.
            let show_prog = pct > 1.0 && pct < 99.5;
            if let Ok(mut vis) = ui.vis.get_mut(slot.progress_fill) {
                vis.set_if_neq(if show_prog {
                    Visibility::Inherited
                } else {
                    Visibility::Hidden
                });
            }
            if show_prog {
                let cap_col = match pt.capturing {
                    CgTeam::Axis => theme::ACCENT_CRIMSON,
                    CgTeam::Allies => theme::ACCENT_ALLIES,
                    CgTeam::Free | CgTeam::Spectator => theme::ACCENT_GOLD,
                };
                let pct_q = (pct.clamp(0.0, 100.0) * 2.0).round() * 0.5;
                let w = Val::Percent(pct_q);
                if let Ok(mut node) = ui.nodes.get_mut(slot.progress_fill)
                    && (node.width != w || node.height != prog_h)
                {
                    node.width = w;
                    node.height = prog_h;
                }
                if let Ok(mut bg) = ui.bgs.get_mut(slot.progress_fill) {
                    bg.set_if_neq(BackgroundColor(mul_alpha(cap_col, alpha)));
                }
            }

            // Compact distance readout (and cut-off tag) underneath when not faded near crosshair.
            let show_dist = raw_alpha >= 0.35;
            if let Ok(mut vis) = ui.vis.get_mut(slot.dist) {
                vis.set_if_neq(if show_dist {
                    Visibility::Inherited
                } else {
                    Visibility::Hidden
                });
            }
            if show_dist {
                cache.scratch.clear();
                write_map_distance(&mut cache.scratch, dist_units, draw_unit);
                if cut_off {
                    cache.scratch.push_str(" !");
                }
                let dist_col = mul_alpha(
                    if cut_off {
                        theme::ACCENT_URGENT
                    } else {
                        theme::TEXT_PARCHMENT
                    },
                    alpha * 0.9,
                );
                if let Ok(mut node) = ui.nodes.get_mut(slot.dist)
                    && node.margin != dist_margin
                {
                    node.margin = dist_margin;
                }
                if let Ok((mut txt, mut font, mut col)) = ui.texts.get_mut(slot.dist) {
                    if txt.0 != cache.scratch {
                        txt.0.clone_from(&cache.scratch);
                    }
                    if font.font_size != dist_font {
                        font.font_size = dist_font;
                    }
                    if col.0 != dist_col {
                        col.0 = dist_col;
                    }
                }
            }
        },
    );

    // Park unused pooled marker slots cleanly without mutating `Node::display`.
    for slot in entities.slots.iter().skip(used) {
        if let Ok(mut vis) = ui.vis.get_mut(slot.root) {
            vis.set_if_neq(Visibility::Hidden);
        }
    }
}

/// Bevy plugin for 2D screen-projected territory capture-point tactical badges (#164).
pub struct CaptureMarkersPlugin;

impl Plugin for CaptureMarkersPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(
            Startup,
            (
                register_capture_marker_cvars_system,
                spawn_capture_markers_system,
            ),
        )
        .add_systems(
            PostUpdate,
            update_capture_markers_system
                .after(TransformSystems::Propagate)
                .after(CameraUpdateSystems)
                .before(UiSystems::Layout),
        );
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
