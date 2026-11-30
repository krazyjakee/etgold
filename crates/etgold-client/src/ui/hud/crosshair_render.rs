//! Stock and custom SDF crosshair rendering inside the native `bevy_ui` HUD.

use bevy::prelude::*;
use bevy::ui_render::prelude::MaterialNode;

use crate::ui::state::{CvarStore, HudViewModel, UiScreen};
use crate::ui::vfs_assets::{UiVfsImages, crosshair_path};
use crate::ui::virtual_screen::VirtualScreen;

use super::{CrosshairArm, HudCrosshairArm, HudCrosshairDot, HudCrosshairSdf, HudViewport};

/// Converts virtual crosshair units (`640x480` space) into Bevy UI logical pixels,
/// matching [`layout_hud_system`] by scaling via [`VirtualScreen`] and dividing by [`UiScale`].
#[must_use]
pub fn crosshair_px_scale(vs: &VirtualScreen, ui_scale: f32) -> f32 {
    vs.scale / ui_scale.max(0.01)
}

/// Local cache for [`update_hud_crosshair_system`].
#[derive(Default)]
pub struct HudCrosshairCache {
    initialized: bool,
    custom_cvars: Option<(u64, Option<crate::ui::crosshair::CustomCrosshairCvars>)>,
    sdf_handle: Option<Handle<crate::ui::crosshair::CrosshairMaterial>>,
}

#[allow(clippy::type_complexity)]
fn hide_crosshair_nodes(
    arms: &mut Query<
        (
            &HudCrosshairArm,
            &mut Node,
            &mut BackgroundColor,
            &mut BorderColor,
            &mut Visibility,
        ),
        (Without<HudCrosshairDot>, Without<HudCrosshairSdf>),
    >,
    dot: &mut Query<
        (
            &mut Node,
            &mut BackgroundColor,
            &mut BorderColor,
            &mut Visibility,
        ),
        (
            With<HudCrosshairDot>,
            Without<HudCrosshairArm>,
            Without<HudCrosshairSdf>,
        ),
    >,
) {
    for (_, _, _, _, mut vis) in arms.iter_mut() {
        vis.set_if_neq(Visibility::Hidden);
    }
    for (_, _, _, mut vis) in dot.iter_mut() {
        vis.set_if_neq(Visibility::Hidden);
    }
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn apply_sdf_crosshair(
    sdf_materials: &mut Option<ResMut<Assets<crate::ui::crosshair::CrosshairMaterial>>>,
    sdf_handle: &mut Option<Handle<crate::ui::crosshair::CrosshairMaterial>>,
    sdf_layer: &mut Query<
        (
            &mut MaterialNode<crate::ui::crosshair::CrosshairMaterial>,
            &mut Node,
            &mut Visibility,
        ),
        (
            With<HudCrosshairSdf>,
            Without<HudCrosshairArm>,
            Without<HudCrosshairDot>,
        ),
    >,
    uniform: crate::ui::crosshair::CrosshairUniform,
    box_size: f32,
    off: Vec2,
    visible: bool,
) -> bool {
    let Some(materials) = sdf_materials.as_deref_mut() else {
        return false;
    };
    if sdf_layer.is_empty() {
        return false;
    }
    let mut updated = false;
    if let Some(handle) = sdf_handle.as_ref()
        && let Some(mut mat) = materials.get_mut(handle)
    {
        if mat.params != uniform {
            mat.params = uniform;
        }
        updated = true;
    }
    if !updated {
        *sdf_handle =
            Some(materials.add(crate::ui::crosshair::CrosshairMaterial { params: uniform }));
    }
    let Some(handle) = sdf_handle.as_ref() else {
        return false;
    };
    let half = box_size * 0.5;
    let (l, t, sz) = (
        Val::Px(off.x.round() - half),
        Val::Px(off.y.round() - half),
        Val::Px(box_size),
    );
    let target_vis = if visible {
        Visibility::Inherited
    } else {
        Visibility::Hidden
    };
    for (mut mat_node, mut node, mut vis) in sdf_layer.iter_mut() {
        if mat_node.0 != *handle {
            mat_node.0 = handle.clone();
        }
        if node.left != l || node.top != t || node.width != sz || node.height != sz {
            node.left = l;
            node.top = t;
            node.width = sz;
            node.height = sz;
        }
        vis.set_if_neq(target_vis);
    }
    true
}

/// Updates the procedural crosshair: the ET:Legacy custom crosshair (`cg_customCrosshair`,
/// rendered via the GPU SDF [`crate::ui::crosshair::CrosshairMaterial`] when available, with
/// `bevy_ui` rectangle fallback for headless apps) or, when the stock `cg_drawCrosshair` image
/// is missing, the crisp outlined fallback crosshair. The hitmarker is driven by
/// [`crate::ui::damage`].
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_hud_crosshair_system(
    screen: Option<Res<State<UiScreen>>>,
    hud: Res<HudViewModel>,
    cvars: Res<CvarStore>,
    ui_images: Res<UiVfsImages>,
    viewport: Res<HudViewport>,
    ui_scale: Res<UiScale>,
    zoom: Option<Res<crate::bridge::world::ZoomOverlayState>>,
    mut sdf_materials: Option<ResMut<Assets<crate::ui::crosshair::CrosshairMaterial>>>,
    mut cache: Local<HudCrosshairCache>,
    mut sdf_layer: Query<
        (
            &mut MaterialNode<crate::ui::crosshair::CrosshairMaterial>,
            &mut Node,
            &mut Visibility,
        ),
        (
            With<HudCrosshairSdf>,
            Without<HudCrosshairArm>,
            Without<HudCrosshairDot>,
        ),
    >,
    mut arms: Query<
        (
            &HudCrosshairArm,
            &mut Node,
            &mut BackgroundColor,
            &mut BorderColor,
            &mut Visibility,
        ),
        (Without<HudCrosshairDot>, Without<HudCrosshairSdf>),
    >,
    mut dot: Query<
        (
            &mut Node,
            &mut BackgroundColor,
            &mut BorderColor,
            &mut Visibility,
        ),
        (
            With<HudCrosshairDot>,
            Without<HudCrosshairArm>,
            Without<HudCrosshairSdf>,
        ),
    >,
) {
    use crate::ui::crosshair::{
        CROSSHAIR_FLAG_HAS_CROSS, CROSSHAIR_FLAG_HAS_DOT, CrosshairUniform, CustomCrosshairCvars,
        crosshair_drawn,
    };

    if screen.is_some_and(|s| *s.get() != UiScreen::InGame) {
        return;
    }
    if cache.initialized
        && !hud.is_changed()
        && !cvars.is_changed()
        && !ui_images.is_changed()
        && !viewport.is_changed()
        && !ui_scale.is_changed()
        && !zoom.as_ref().is_some_and(|z| z.is_changed())
    {
        return;
    }
    cache.initialized = true;

    let reg = &cvars.0;
    let cfg = hud.crosshair;
    let draw = reg.get_i32("cg_drawCrosshair").unwrap_or(0);
    let drawn = crosshair_drawn(&hud, draw, zoom.as_deref());
    // `cg_customCrosshair*` cvars (colours included) are parsed once per cvar generation.
    let generation = reg.generation();
    let parsed = match cache.custom_cvars {
        Some((cached, parsed)) if cached == generation && !cvars.is_added() => parsed,
        _ => {
            let parsed = CustomCrosshairCvars::from_cvars(reg);
            cache.custom_cvars = Some((generation, parsed));
            parsed
        }
    };
    let feedback = &hud.feedback;
    let custom = parsed.map(|c| c.resolve(hud.health, feedback.aim_spread, feedback.airborne));
    let px = crosshair_px_scale(&viewport.0, ui_scale.0);
    let rgba = |c: [f32; 4]| Color::srgba(c[0], c[1], c[2], c[3]);
    let show = |on: bool| {
        if on {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        }
    };

    if let Some(style) = custom {
        let (uniform, box_size) = CrosshairUniform::from_custom_style(&style, px);
        let has_any = (uniform.flags.x & (CROSSHAIR_FLAG_HAS_CROSS | CROSSHAIR_FLAG_HAS_DOT)) != 0;
        if apply_sdf_crosshair(
            &mut sdf_materials,
            &mut cache.sdf_handle,
            &mut sdf_layer,
            uniform,
            box_size,
            style.offset * px,
            drawn && has_any,
        ) {
            hide_crosshair_nodes(&mut arms, &mut dot);
            return;
        }

        for (_, _, mut vis) in &mut sdf_layer {
            vis.set_if_neq(Visibility::Hidden);
        }
        let (w, len, o) = (
            (style.cross_width * px).round().max(1.0),
            (style.cross_length * px).round().max(1.0),
            (style.cross_outline_width * px).round().max(0.0),
        );
        let gap = (w * 0.5 + style.cross_gap * px).round();
        let (thick, long) = (w + 2.0 * o, len + 2.0 * o);
        let off = (style.offset * px).round();
        let arm_border = UiRect::all(Val::Px(o));
        let arm_radius = if style.cross_rounded && o > 0.0 {
            BorderRadius::all(Val::Px(o.min(thick * 0.5)))
        } else {
            BorderRadius::ZERO
        };
        let arm_bg = rgba(style.cross_color);
        let arm_outline = rgba(style.cross_outline_color);
        for (arm, mut node, mut bg, mut border, mut vis) in &mut arms {
            vis.set_if_neq(show(drawn && style.kind.has_cross()));
            let (left, top, nw, nh) = match arm.0 {
                CrosshairArm::Top => (-thick * 0.5, -(gap + long), thick, long),
                CrosshairArm::Bottom => (-thick * 0.5, gap, thick, long),
                CrosshairArm::Left => (-(gap + long), -thick * 0.5, long, thick),
                CrosshairArm::Right => (gap, -thick * 0.5, long, thick),
            };
            let (l, t, w, h) = (
                Val::Px(off.x + left),
                Val::Px(off.y + top),
                Val::Px(nw),
                Val::Px(nh),
            );
            if node.left != l
                || node.top != t
                || node.width != w
                || node.height != h
                || node.border != arm_border
                || node.border_radius != arm_radius
            {
                node.left = l;
                node.top = t;
                node.width = w;
                node.height = h;
                node.border = arm_border;
                node.border_radius = arm_radius;
            }
            if bg.0 != arm_bg {
                bg.0 = arm_bg;
            }
            if border.top != arm_outline {
                border.set_all(arm_outline);
            }
        }
        let dot_outline = (style.dot_outline_width * px).round().max(0.0);
        let d = (style.dot_width * px).round().max(1.0) + 2.0 * dot_outline;
        let dot_border = UiRect::all(Val::Px(dot_outline));
        let dot_radius = if style.dot_rounded {
            BorderRadius::all(Val::Percent(50.0))
        } else {
            BorderRadius::ZERO
        };
        let dot_bg = rgba(style.dot_color);
        let dot_outline_color = rgba(style.dot_outline_color);
        let (dl, dt, dw, dh) = (
            Val::Px(off.x - d * 0.5),
            Val::Px(off.y - d * 0.5),
            Val::Px(d),
            Val::Px(d),
        );
        for (mut node, mut bg, mut border, mut vis) in &mut dot {
            vis.set_if_neq(show(drawn && style.kind.has_dot() && style.dot_width > 0.0));
            if node.left != dl
                || node.top != dt
                || node.width != dw
                || node.height != dh
                || node.border != dot_border
                || node.border_radius != dot_radius
            {
                node.left = dl;
                node.top = dt;
                node.width = dw;
                node.height = dh;
                node.border = dot_border;
                node.border_radius = dot_radius;
            }
            if bg.0 != dot_bg {
                bg.0 = dot_bg;
            }
            if border.top != dot_outline_color {
                border.set_all(dot_outline_color);
            }
        }
        return;
    }

    // Fallback crosshair while the stock shader image is unavailable.
    let stock = crosshair_path(draw).is_some_and(|p| ui_images.contains(&p));
    let procedural = drawn && !stock;
    if !procedural {
        for (_, _, mut vis) in &mut sdf_layer {
            vis.set_if_neq(Visibility::Hidden);
        }
        hide_crosshair_nodes(&mut arms, &mut dot);
        return;
    }

    let spread = if cfg.dynamic_spread {
        hud.spread_px.clamp(0.0, 48.0)
    } else {
        0.0
    };
    let gap = (cfg.gap + spread) * px;
    let arm_len = (cfg.size * 0.22).clamp(4.0, 24.0) * px;
    let thick = cfg.thickness.clamp(1.0, 8.0) * px;
    let dot_sz = if cfg.center_dot { 2.5 * px } else { 0.0 };
    let outline = (1.0 * px).max(1.0);
    let (uniform, box_size) =
        CrosshairUniform::from_fallback(thick, arm_len, gap, dot_sz, outline, cfg.color);
    if apply_sdf_crosshair(
        &mut sdf_materials,
        &mut cache.sdf_handle,
        &mut sdf_layer,
        uniform,
        box_size,
        Vec2::ZERO,
        true,
    ) {
        hide_crosshair_nodes(&mut arms, &mut dot);
        return;
    }

    for (_, _, mut vis) in &mut sdf_layer {
        vis.set_if_neq(Visibility::Hidden);
    }
    let fb_border = UiRect::all(Val::Px(outline));
    let fb_outline = Color::srgba(0.0, 0.0, 0.0, 0.85);
    let fb_radius = BorderRadius::all(Val::Px(outline.min(thick * 0.5)));

    for (arm, mut node, mut bg, mut border, mut vis) in &mut arms {
        vis.set_if_neq(Visibility::Inherited);
        if bg.0 != cfg.color {
            bg.0 = cfg.color;
        }
        if border.top != fb_outline {
            border.set_all(fb_outline);
        }
        let (nw, nh) = (thick + 2.0 * outline, arm_len + 2.0 * outline);
        let (left, top, w, h) = match arm.0 {
            CrosshairArm::Top => (-nw * 0.5, -(gap + nh), nw, nh),
            CrosshairArm::Bottom => (-nw * 0.5, gap, nw, nh),
            CrosshairArm::Left => (-(gap + nh), -nw * 0.5, nh, nw),
            CrosshairArm::Right => (gap, -nw * 0.5, nh, nw),
        };
        let (l, t, nw, nh) = (Val::Px(left), Val::Px(top), Val::Px(w), Val::Px(h));
        if node.left != l
            || node.top != t
            || node.width != nw
            || node.height != nh
            || node.border != fb_border
            || node.border_radius != fb_radius
        {
            node.left = l;
            node.top = t;
            node.width = nw;
            node.height = nh;
            node.border = fb_border;
            node.border_radius = fb_radius;
        }
    }

    let d = dot_sz + 2.0 * outline;
    let half_dot = d * 0.5;
    let (dl, dt, dw, dh) = (
        Val::Px(-half_dot),
        Val::Px(-half_dot),
        Val::Px(d),
        Val::Px(d),
    );
    let dot_radius = BorderRadius::all(Val::Percent(50.0));
    for (mut node, mut bg, mut border, mut vis) in &mut dot {
        if bg.0 != cfg.color {
            bg.0 = cfg.color;
        }
        if border.top != fb_outline {
            border.set_all(fb_outline);
        }
        if node.left != dl
            || node.top != dt
            || node.width != dw
            || node.height != dh
            || node.border != fb_border
            || node.border_radius != dot_radius
        {
            node.left = dl;
            node.top = dt;
            node.width = dw;
            node.height = dh;
            node.border = fb_border;
            node.border_radius = dot_radius;
        }
        vis.set_if_neq(show(cfg.center_dot));
    }
}
