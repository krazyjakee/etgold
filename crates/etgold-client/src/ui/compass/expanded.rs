use bevy::input::mouse::AccumulatedMouseScroll;
use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use etgold_cgame::GameStateKind;
use glam::Vec2;

use super::math::{
    CompassCvarCache, EXPANDED_SIZE, active_capture_zone_bar_rect_stacked, compass_pass_flags,
    truncate_caption,
};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::ui::command_map::guidance::{local_capture, local_viewer};
use crate::ui::command_map::{
    AutomapState, CommandMapData, ExpandedView, LiveMapView, MapIcon, MapIconPriority,
    MapPaintOptions, MapPaintScratch, MapShape, MapTextures, collect_map_icons_into,
    format_map_distance, objective_breathe_alpha, paint_active_capture_zone_bar,
    paint_map_background, paint_map_icons, primary_objective_summary, priority_accent_color,
};
use crate::ui::fireteam::{FireteamTable, fireteam_of};
use crate::ui::resolve_hud_scale_from_cvar;
use crate::ui::state::{CvarStore, HudViewModel, UiOverlays, UiScreen};
use crate::ui::theme::egui_colors;
use crate::ui::virtual_screen::VirtualScreen;

fn navigate_map(ctx: &egui::Context, rect: egui::Rect, view: &mut ExpandedView, steps: f32) {
    ctx.input(|input| {
        let pointer = &input.pointer;
        let hover = pointer.hover_pos().filter(|p| rect.contains(*p));
        if pointer.primary_pressed() {
            view.dragging = hover.is_some();
        }
        view.dragging &= pointer.primary_down();
        let drag = if view.dragging && !pointer.primary_pressed() {
            pointer.delta()
        } else {
            egui::Vec2::ZERO
        };
        let anchor = hover.unwrap_or(rect.center()) - rect.center();
        view.navigate(
            steps.clamp(-4.0, 4.0),
            Vec2::new(anchor.x, anchor.y) / rect.width(),
            Vec2::new(drag.x, drag.y) / rect.width(),
        );
    });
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
    mut automap: ResMut<AutomapState>,
    data: Res<CommandMapData>,
    fireteams: Res<FireteamTable>,
    layout: Res<crate::ui::hud_layout::HudLayout>,
    mortar: Option<Res<crate::ui::hud_extras::MortarTracker>>,
    time: Option<Res<Time<Real>>>,
    scroll: Option<Res<AccumulatedMouseScroll>>,
    radio: Option<Res<crate::audio::runtime::ObjectiveRadio>>,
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
    let viewer = local_viewer(&session);
    let native_zone = viewer.and_then(|(team, origin)| local_capture(state, team, origin));
    let zone = viewer
        .and_then(|(team, _)| crate::ui::command_map::guidance::territory_capture(state, team))
        .or(native_zone.as_ref());
    let (_, draw_expanded, draw_capture_bar) = compass_pass_flags(
        cache.cvars.draw_2d,
        cache.cvars.draw_compass,
        automap.visible,
        automap.expanded,
        false,
        zone.is_some(),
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
    let hud_scale = resolve_hud_scale_from_cvar(cvar_cache.hud_scale, hud.as_deref());
    let vs = VirtualScreen::new(content.width(), content.height(), hud_scale);
    let now_secs = time.as_deref().map_or(0.0, Time::elapsed_secs_f64);

    if draw_capture_bar && let Some(zone) = zone {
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
    crate::ui::command_map::highlight_announcements(icons, state, live, radio.as_deref());
    let expanded_primary = primary_objective_summary(icons, live.origin.truncate());

    let header_h = vs.px(16.0).max(20.0);
    let side = vs
        .px(EXPANDED_SIZE)
        .min(content.width() - 16.0)
        .min(content.height() - 2.0 * header_h - 16.0)
        .max(1.0);
    let map_rect = egui::Rect::from_center_size(content.center(), egui::Vec2::splat(side));
    let bar = egui::vec2(side, header_h);
    let header_rect =
        egui::Rect::from_min_size(map_rect.left_top() - egui::vec2(0.0, header_h), bar);
    let footer_rect = egui::Rect::from_min_size(map_rect.left_bottom(), bar);
    let frame_rect = header_rect.union(footer_rect);

    if ctx.current_pass_index() == 0
        && !overlays.show_scoreboard
        && !overlays.captures_cursor_or_keys()
    {
        // Read this frame's wheel only. The egui pass can sleep between map holds.
        let steps = scroll.map_or(0.0, |s| crate::input::poll::wheel_steps(s.unit, s.delta.y));
        navigate_map(ctx, map_rect, &mut automap.view, steps);
    }
    let proj = automap.view.projection(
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
    painter.rect_filled(footer_rect, 0.0, egui_colors::ET_HEADER_OLIVE);
    painter.text(
        footer_rect.center(),
        egui::Align2::CENTER_CENTER,
        format!(
            "Wheel to zoom   ·   Drag to pan   ·   {:.1}×",
            automap.view.zoom
        ),
        title_font.clone(),
        egui_colors::ET_TEXT_HOVER,
    );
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
