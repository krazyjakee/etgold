//! Reticle root nodes: quad reticles, GPU scope optics and their zoom / bearing readouts.

use std::fmt::Write as _;

use bevy::prelude::*;
use bevy::ui_render::prelude::MaterialNode;
use bevy::window::PrimaryWindow;
use etgold_cgame::WeaponId;
use etgold_cvar::CvarRegistry;
use etgold_physics::pmove::TEAM_SPECTATOR;

use crate::bridge::ClientGameSession;
use crate::bridge::viewmodels::PMF_FOLLOW;
use crate::bridge::world::ZoomOverlayState;
use crate::ui::crosshair::parse_et_color;
use crate::ui::hud::{rgba, visible_if};
use crate::ui::state::{CvarStore, UiOverlays, UiScreen};
use crate::ui::vfs_assets::UiVfsImages;

use super::hud_nodes::{PsView, ps_view};
use super::reticle::{
    BLACK, QuadKind, Reticle, ReticleInputs, ReticleQuad, binocular_reticle_quads,
    mortar_reticle_quads, reticle_for, scope_reticle_quads, select_reticle_weapon,
};
use super::scope_material::{
    RETICLE_BINOC, RETICLE_SCOPE, ScopeReticleMaterial, ScopeReticleUniform, optical_magnification,
    write_compass_bearing, zoom_progress_fraction,
};
use super::{ReticleRoot, ScopeBearingLabel, ScopeGpuRoot, ScopeGpuSurface, ScopeZoomLabel};

pub(super) fn same_reticle_topology(a: &[ReticleQuad], b: &[ReticleQuad]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b.iter()).all(|(x, y)| {
            x.flip_x == y.flip_x
                && match (&x.kind, &y.kind) {
                    (QuadKind::Fill, QuadKind::Fill)
                    | (QuadKind::Ring, QuadKind::Ring)
                    | (QuadKind::Text(..), QuadKind::Text(..)) => true,
                    (QuadKind::Image(p1), QuadKind::Image(p2)) => p1 == p2,
                    _ => false,
                }
        })
}

/// Inputs of the last reticle build in [`update_reticle_system`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ReticleKey {
    kind: Reticle,
    size: (u32, u32),
    cvar_generation: u64,
    aim: (u32, u32),
    markers: u64,
}

/// Hash of the mortar markers (rebuilds the reticle while they move or fade).
fn marker_signature(m: &crate::ui::hud_extras::MortarReticleMarkers) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    if let Some((p, y)) = m.mounted_angles {
        (p.to_bits(), y.to_bits()).hash(&mut h);
    }
    if let Some((p, y, a)) = m.last_fire {
        (p.to_bits(), y.to_bits(), a.to_bits()).hash(&mut h);
    }
    for (y, a) in &m.requests {
        (y.to_bits(), a.to_bits()).hash(&mut h);
    }
    h.finish()
}

/// Resolves the active [`Reticle`] and optical weapon for the current frame.
fn active_reticle_state(
    in_game: bool,
    ps: Option<PsView>,
    zoom: Option<&ZoomOverlayState>,
    reg: &CvarRegistry,
) -> (Reticle, Option<WeaponId>) {
    match (ps, zoom) {
        (Some(p), Some(z)) if in_game => {
            let following = p.pm_flags & PMF_FOLLOW != 0 || p.team == TEAM_SPECTATOR;
            let weapon = select_reticle_weapon(
                z.scoped,
                following || p.demo_playback,
                p.snap_weapon,
                p.weapon,
                p.weapon_select,
            );
            let kind = reticle_for(&ReticleInputs {
                scoped: z.scoped,
                binoculars: z.binoculars,
                third_person: z.third_person,
                alive: p.health > 0,
                following,
                weapon,
                weaponstate: p.weaponstate,
                e_flags: p.e_flags,
                scope_style: reg.get_i32("cg_scopeReticleStyle").unwrap_or(0),
            });
            let opt_weapon = if matches!(kind, Reticle::Binoculars) {
                Some(WeaponId::Binoculars)
            } else {
                WeaponId::from_i32(weapon)
            };
            (kind, opt_weapon)
        }
        _ => (Reticle::None, None),
    }
}

/// Rebuilds the classic reticle / mortar scale layer when the reticle (or window) changes.
/// When enhanced GPU optics (`cg_scopeOptics != 0`) are active and available, sniper scope
/// and binocular views are rendered by [`update_gpu_scope_optics_system`] instead.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub(super) fn update_reticle_system(
    mut commands: Commands,
    screen: Res<State<UiScreen>>,
    overlays: Res<UiOverlays>,
    cvars: Res<CvarStore>,
    ui_scale: Res<UiScale>,
    ui_images: Res<UiVfsImages>,
    scope_materials: Option<Res<Assets<ScopeReticleMaterial>>>,
    zoom: Option<Res<ZoomOverlayState>>,
    session: Option<Res<ClientGameSession>>,
    mortar: Option<Res<crate::ui::hud_extras::MortarTracker>>,
    windows: Query<&Window, With<PrimaryWindow>>,
    mut root: Query<(Entity, &mut Visibility), With<ReticleRoot>>,
    children_q: Query<&Children>,
    mut quad_nodes: Query<
        (
            &mut Node,
            Option<&mut BackgroundColor>,
            Option<&mut ImageNode>,
            Option<&mut Text>,
            Option<&mut TextFont>,
            Option<&mut TextColor>,
        ),
        Without<ReticleRoot>,
    >,
    mut last: Local<Vec<ReticleQuad>>,
    mut last_key: Local<Option<ReticleKey>>,
) {
    let Ok((root, mut vis)) = root.single_mut() else {
        return;
    };
    let in_game = *screen.get() == UiScreen::InGame && !overlays.show_limbo;
    if !in_game && last.is_empty() {
        vis.set_if_neq(Visibility::Hidden);
        return;
    }
    let Ok(window) = windows.single() else {
        return;
    };
    let reg = &cvars.0;
    let ps = session.as_deref().and_then(ps_view);
    let (mut kind, _) = active_reticle_state(in_game, ps, zoom.as_deref(), reg);
    let gpu_optics = reg.get_i32("cg_scopeOptics").unwrap_or(1) != 0 && scope_materials.is_some();
    if gpu_optics && matches!(kind, Reticle::Scope(_) | Reticle::Binoculars) {
        kind = Reticle::None;
    }
    let (w, h) = (window.width(), window.height());
    // Skip rebuilding (cvar colour parsing + quad allocation) while nothing feeding the reticle
    // changed; the mortar scales also follow the view angles.
    let aim = match (kind, ps) {
        (Reticle::Mortar, Some(p)) => (p.yaw.to_bits(), p.pitch.to_bits()),
        _ => (0, 0),
    };
    let markers = match (kind, mortar.as_deref()) {
        (Reticle::Mortar, Some(t)) => t.reticle_markers(),
        _ => crate::ui::hud_extras::MortarReticleMarkers::default(),
    };
    let key = ReticleKey {
        kind,
        size: (w.to_bits(), h.to_bits()),
        cvar_generation: reg.generation(),
        aim,
        markers: marker_signature(&markers),
    };
    if *last_key == Some(key)
        && !ui_images.is_changed()
        && !ui_scale.is_changed()
        && !cvars.is_added()
    {
        return;
    }
    *last_key = Some(key);
    let quads = match kind {
        Reticle::None => Vec::new(),
        Reticle::Scope(style) => {
            let color = reg
                .get_str("cg_scopeReticleColor")
                .and_then(parse_et_color)
                .unwrap_or(BLACK);
            let dot_color = reg
                .get_str("cg_scopeReticleDotColor")
                .and_then(parse_et_color)
                .unwrap_or(BLACK);
            scope_reticle_quads(
                style,
                w,
                h,
                reg.get_f32("cg_scopeReticleLineThickness")
                    .unwrap_or(2.0)
                    .clamp(1.0, 5.0),
                reg.get_f32("cg_scopeReticleDotThickness")
                    .unwrap_or(2.0)
                    .clamp(1.0, 5.0),
                color,
                dot_color,
                ui_images.contains(RETICLE_SCOPE),
            )
        }
        Reticle::Binoculars => binocular_reticle_quads(w, h, ui_images.contains(RETICLE_BINOC)),
        Reticle::Mortar => {
            let p = ps.unwrap_or_default();
            let art = ui_images.contains(crate::ui::hud_extras::MORTAR_TARGET)
                && ui_images.contains(crate::ui::hud_extras::MORTAR_TARGET_ARROW);
            mortar_reticle_quads(w, h, p.yaw, p.pitch, &markers, art)
        }
    };
    vis.set_if_neq(visible_if(!quads.is_empty()));
    if *last == quads && !ui_images.is_changed() && !ui_scale.is_changed() {
        return;
    }
    let inv = 1.0 / ui_scale.0.max(0.01);

    // Update existing children in-place when the reticle layout topology matches (e.g. Mortar).
    if !quads.is_empty()
        && !ui_images.is_changed()
        && same_reticle_topology(&last, &quads)
        && let Ok(children) = children_q.get(root)
    {
        let child_list: &[Entity] = children;
        if child_list.len() == quads.len() {
            for (&child, q) in child_list.iter().zip(quads.iter()) {
                if let Ok((mut node, bg, img, text, font, text_color)) = quad_nodes.get_mut(child) {
                    let (l, t, nw, nh) = (
                        Val::Px(q.rect.x * inv),
                        Val::Px(q.rect.y * inv),
                        Val::Px(q.rect.w * inv),
                        Val::Px(q.rect.h * inv),
                    );
                    if node.left != l || node.top != t || node.width != nw || node.height != nh {
                        node.left = l;
                        node.top = t;
                        node.width = nw;
                        node.height = nh;
                    }
                    let c = rgba(q.color);
                    match &q.kind {
                        QuadKind::Fill => {
                            if let Some(mut bg) = bg
                                && bg.0 != c
                            {
                                bg.0 = c;
                            }
                        }
                        QuadKind::Image(_) => {
                            if let Some(mut img) = img {
                                if img.color != c {
                                    img.color = c;
                                }
                                if img.flip_x != q.flip_x {
                                    img.flip_x = q.flip_x;
                                }
                            }
                        }
                        QuadKind::Ring => {
                            let b = UiRect::all(Val::Px(q.rect.w * 0.02 * inv));
                            if node.border != b {
                                node.border = b;
                            }
                        }
                        QuadKind::Text(s, px) => {
                            if let Some(mut text) = text
                                && text.0 != *s
                            {
                                text.0.clone_from(s);
                            }
                            let desired_px = FontSize::Px((px * inv).max(1.0));
                            if let Some(mut font) = font
                                && font.font_size != desired_px
                            {
                                font.font_size = desired_px;
                            }
                            if let Some(mut tc) = text_color
                                && tc.0 != c
                            {
                                tc.0 = c;
                            }
                        }
                    }
                }
            }
            *last = quads;
            return;
        }
    }

    if children_q.get(root).is_ok() {
        commands.entity(root).despawn_related::<Children>();
    }
    if !quads.is_empty() {
        commands.entity(root).with_children(|layer| {
            for q in &quads {
                let node = Node {
                    position_type: PositionType::Absolute,
                    left: Val::Px(q.rect.x * inv),
                    top: Val::Px(q.rect.y * inv),
                    width: Val::Px(q.rect.w * inv),
                    height: Val::Px(q.rect.h * inv),
                    ..default()
                };
                match &q.kind {
                    QuadKind::Fill => {
                        layer.spawn((node, BackgroundColor(rgba(q.color))));
                    }
                    QuadKind::Image(path) => {
                        if let Some(img) = ui_images.get(path) {
                            layer.spawn((
                                node,
                                ImageNode {
                                    image: img.handle.clone(),
                                    color: rgba(q.color),
                                    image_mode: NodeImageMode::Stretch,
                                    flip_x: q.flip_x,
                                    ..default()
                                },
                            ));
                        }
                    }
                    QuadKind::Ring => {
                        layer.spawn((
                            Node {
                                border: UiRect::all(Val::Px(q.rect.w * 0.02 * inv)),
                                border_radius: BorderRadius::MAX,
                                ..node
                            },
                            BorderColor::all(Color::BLACK),
                        ));
                    }
                    QuadKind::Text(text, px) => {
                        layer.spawn((
                            node,
                            Text::new(text.clone()),
                            TextFont::from_font_size(FontSize::Px((px * inv).max(1.0))),
                            TextColor(rgba(q.color)),
                            TextLayout::justify(Justify::Center),
                        ));
                    }
                }
            }
        });
    }
    *last = quads;
}

/// Updates the resolution-independent GPU SDF scope / binocular optics layer and its etched
/// rim readouts (magnification and binocular compass bearing).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub(super) fn update_gpu_scope_optics_system(
    screen: Res<State<UiScreen>>,
    overlays: Res<UiOverlays>,
    cvars: Res<CvarStore>,
    ui_scale: Res<UiScale>,
    zoom: Option<Res<ZoomOverlayState>>,
    session: Option<Res<ClientGameSession>>,
    mut scope_materials: Option<ResMut<Assets<ScopeReticleMaterial>>>,
    windows: Query<&Window, With<PrimaryWindow>>,
    mut gpu_root: Query<
        &mut Visibility,
        (
            With<ScopeGpuRoot>,
            Without<ScopeZoomLabel>,
            Without<ScopeBearingLabel>,
        ),
    >,
    gpu_surface: Query<&MaterialNode<ScopeReticleMaterial>, With<ScopeGpuSurface>>,
    mut zoom_label: Query<
        (&mut Node, &mut Text, &mut TextFont, &mut Visibility),
        (
            With<ScopeZoomLabel>,
            Without<ScopeGpuRoot>,
            Without<ScopeBearingLabel>,
        ),
    >,
    mut bearing_label: Query<
        (&mut Node, &mut Text, &mut TextFont, &mut Visibility),
        (
            With<ScopeBearingLabel>,
            Without<ScopeGpuRoot>,
            Without<ScopeZoomLabel>,
        ),
    >,
    mut scratch: Local<String>,
) {
    let Ok(mut root_vis) = gpu_root.single_mut() else {
        return;
    };
    let Some(materials) = scope_materials.as_deref_mut() else {
        root_vis.set_if_neq(Visibility::Hidden);
        return;
    };
    let in_game = *screen.get() == UiScreen::InGame && !overlays.show_limbo;
    let reg = &cvars.0;
    let gpu_optics = reg.get_i32("cg_scopeOptics").unwrap_or(1) != 0;
    if !in_game || !gpu_optics {
        root_vis.set_if_neq(Visibility::Hidden);
        return;
    }
    let ps = session.as_deref().and_then(ps_view);
    let (kind, opt_weapon) = active_reticle_state(in_game, ps, zoom.as_deref(), reg);
    if !matches!(kind, Reticle::Scope(_) | Reticle::Binoculars) {
        root_vis.set_if_neq(Visibility::Hidden);
        return;
    }
    let Ok(window) = windows.single() else {
        return;
    };
    let (w, h) = (window.width(), window.height());
    let p = ps.unwrap_or_default();
    let zoom_fov = if p.zoom_fov > 0.0 {
        p.zoom_fov
    } else {
        reg.get_f32("cg_zoomDefaultSniper").unwrap_or(20.0)
    };
    let base_fov = if p.base_fov > 0.0 {
        p.base_fov
    } else {
        reg.get_f32("cg_fov").unwrap_or(90.0)
    };
    let zoom_frac = zoom_progress_fraction(opt_weapon, zoom_fov);

    let uniform = match kind {
        Reticle::Scope(style) => {
            let color = reg
                .get_str("cg_scopeReticleColor")
                .and_then(parse_et_color)
                .unwrap_or(BLACK);
            let dot_color = reg
                .get_str("cg_scopeReticleDotColor")
                .and_then(parse_et_color)
                .unwrap_or(BLACK);
            let line = reg
                .get_f32("cg_scopeReticleLineThickness")
                .unwrap_or(2.0)
                .clamp(1.0, 5.0);
            let dot = reg
                .get_f32("cg_scopeReticleDotThickness")
                .unwrap_or(2.0)
                .clamp(1.0, 5.0);
            ScopeReticleUniform::for_scope(
                style,
                w,
                h,
                line,
                dot,
                color,
                dot_color,
                p.aim_spread,
                zoom_frac,
            )
        }
        Reticle::Binoculars => ScopeReticleUniform::for_binoculars(w, h, zoom_frac),
        _ => return,
    };

    root_vis.set_if_neq(Visibility::Inherited);
    if let Ok(mat_node) = gpu_surface.single()
        && materials
            .get(&mat_node.0)
            .is_some_and(|mat| mat.params != uniform)
        && let Some(mut mat) = materials.get_mut(&mat_node.0)
    {
        mat.params = uniform;
    }

    let inv = 1.0 / ui_scale.0.max(0.01);
    let font_px = ((h * 0.018).clamp(11.0, 18.0) * inv).max(1.0);
    let desired_font = FontSize::Px(font_px);

    // Variable-zoom magnification readout tucked alongside the etched lower-right zoom arc.
    if let Ok((mut node, mut text, mut font, mut vis)) = zoom_label.single_mut() {
        if zoom_frac.is_some() {
            let mag = optical_magnification(base_fov, zoom_fov);
            scratch.clear();
            let _ = write!(&mut *scratch, "{mag:.1}x");
            if text.0 != *scratch {
                text.0.clone_from(&scratch);
            }
            if font.font_size != desired_font {
                font.font_size = desired_font;
            }
            let (lx, ly) = match kind {
                Reticle::Binoculars => {
                    let r_binoc = (h * 0.43).min(w * 0.30);
                    let sep = r_binoc * 0.62;
                    let bevel = (r_binoc * 0.017).max(2.5);
                    let rad = r_binoc + bevel * 4.2;
                    (
                        (w * 0.5 + sep + rad * 0.78).min(w - 58.0),
                        (h * 0.5 + rad * 0.54).min(h - 28.0),
                    )
                }
                _ => {
                    let r = w.min(h) * 0.485;
                    let bevel = (r * 0.016).max(2.5);
                    let rad = r + bevel * 4.2;
                    (
                        (w * 0.5 + rad * 0.79).min(w - 58.0),
                        (h * 0.5 + rad * 0.56).min(h - 28.0),
                    )
                }
            };
            let (left, top) = (Val::Px(lx.max(4.0) * inv), Val::Px(ly.max(4.0) * inv));
            if node.left != left || node.top != top {
                node.left = left;
                node.top = top;
            }
            vis.set_if_neq(Visibility::Inherited);
        } else {
            vis.set_if_neq(Visibility::Hidden);
        }
    }

    // Compass bearing tucked neatly beneath the lower binocular bridge.
    if let Ok((mut node, mut text, mut font, mut vis)) = bearing_label.single_mut() {
        if matches!(kind, Reticle::Binoculars) {
            scratch.clear();
            write_compass_bearing(&mut scratch, p.yaw);
            if text.0 != *scratch {
                text.0.clone_from(&scratch);
            }
            if font.font_size != desired_font {
                font.font_size = desired_font;
            }
            let r_binoc = (h * 0.43).min(w * 0.30);
            let box_w = 96.0;
            let left = Val::Px((w * 0.5 - box_w * 0.5) * inv);
            let top = Val::Px((h * 0.5 + r_binoc * 0.86).min(h - 28.0) * inv);
            let width = Val::Px(box_w * inv);
            if node.left != left || node.top != top || node.width != width {
                node.left = left;
                node.top = top;
                node.width = width;
            }
            vis.set_if_neq(Visibility::Inherited);
        } else {
            vis.set_if_neq(Visibility::Hidden);
        }
    }
}
