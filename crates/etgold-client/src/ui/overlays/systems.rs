//! Bevy systems spawning and updating cursor hints, reticles, GPU scopes, powerups, and breath.

use std::sync::Arc;

use bevy::prelude::*;
use bevy::ui_render::prelude::MaterialNode;
use bevy::window::PrimaryWindow;
use etgold_cgame::entity_const::{PERS_TEAM, STAT_AIRLEFT, STAT_HEALTH, TEAM_SPECTATOR};
use etgold_cgame::{CGameModule, WeaponId};
use etgold_cvar::{CvarFlags, CvarRegistry};
use etgold_physics::HOLDBREATHTIME;

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::viewmodels::crosshair_view_from_render;
use crate::bridge::world::ZoomOverlayState;
use crate::render::MapVfsResource;
use crate::ui::crosshair::parse_et_color;
use crate::ui::hud::{HudAnchor, HudDynamicIcon, HudRoot};
use crate::ui::hud_layout::{HudComponentTag, HudLayout};
use crate::ui::state::{CvarStore, UiOverlays, UiScreen};
use crate::ui::theme::{HUD_BG, HUD_BORDER};
use crate::ui::vfs_assets::{UiVfsImages, ensure_ui_image};
use crate::ui::virtual_screen::VRect;

use super::cursor_hint::{
    CursorHintInput, CursorHintResolver, HintIcon, ResolvedCursorHint, breath_fraction,
    breath_visible, cursor_hint_icon, cursor_hint_pulse, lerp_rgba, powerup_icon,
    resolve_local_cursor_hint, weapon_flash_color,
};
use super::reticle_quads::{
    BLACK, QuadKind, Reticle, ReticleInputs, ReticleQuad, binocular_reticle_quads,
    mortar_reticle_quads, reticle_for, scope_reticle_quads, select_reticle_weapon,
};
use super::scope_gpu::{
    RETICLE_BINOC, RETICLE_SCOPE, ScopeReticleMaterial, ScopeReticleUniform,
    format_compass_bearing, optical_magnification, zoom_progress_fraction,
};
use super::{PMF_FOLLOW, hint};

/// Every VFS image the overlays may use.
pub(super) fn overlay_image_paths() -> Vec<&'static str> {
    let mut out = vec![
        RETICLE_SCOPE,
        RETICLE_BINOC,
        "sprites/objective",
        "sprites/uniform_allied_hud",
        "sprites/uniform_axis_hud",
        "gfx/hud/adrenaline",
        "sprites/shield",
    ];
    for hint_type in 0..=hint::NO_DARM_FIRST_REVIVE {
        if let HintIcon::Paths(paths) = cursor_hint_icon(hint_type) {
            for p in paths {
                if !out.contains(p) {
                    out.push(p);
                }
            }
        }
    }
    out
}

/// Registers the overlay cvars.
pub fn register_overlay_cvars(reg: &mut CvarRegistry) {
    let _ = reg.register_i32("cg_cursorHints", 1, CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_cursorHintsFade", 50, CvarFlags::ARCHIVE);
    let _ = reg.register_f32("cg_cursorHintsAlpha", 1.0, CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_scopeOptics", 1, CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_scopeReticleStyle", 0, CvarFlags::ARCHIVE);
    let _ = reg.register("cg_scopeReticleColor", "#000000FF", CvarFlags::ARCHIVE);
    let _ = reg.register("cg_scopeReticleDotColor", "#000000FF", CvarFlags::ARCHIVE);
    let _ = reg.register_f32("cg_scopeReticleLineThickness", 2.0, CvarFlags::ARCHIVE);
    let _ = reg.register_f32("cg_scopeReticleDotThickness", 2.0, CvarFlags::ARCHIVE);
    let _ = reg.register_f32("cg_zoomDefaultSniper", 20.0, CvarFlags::ARCHIVE);
    let _ = reg.register_f32("cg_scopedSensitivityScaler", 0.6, CvarFlags::ARCHIVE);
}

#[derive(Component)]
pub(super) struct CursorHintIcon;
#[derive(Component)]
pub(super) struct CursorHintBar;
#[derive(Component)]
pub(super) struct CursorHintBarFill;
#[derive(Component)]
pub(super) struct PowerupIcon;
#[derive(Component)]
pub(super) struct BreathBar;
#[derive(Component)]
pub(super) struct BreathBarFill;
/// Full-screen reticle layer (below the HUD) for classic VFS reticles and mortar scales.
#[derive(Component)]
pub struct ReticleRoot;
/// Full-screen GPU SDF optics layer (below the HUD) for enhanced sniper scope & binoculars.
#[derive(Component)]
pub(super) struct ScopeGpuRoot;
#[derive(Component)]
pub(super) struct ScopeGpuSurface;
#[derive(Component)]
pub(super) struct ScopeZoomLabel;
#[derive(Component)]
pub(super) struct ScopeBearingLabel;

const CURSORHINT_RECT: VRect = VRect::new(296.0, 260.0, 48.0, 48.0);
const CURSORHINTBAR_RECT: VRect = VRect::new(296.0, 316.0, 48.0, 8.0);
const POWERUPS_RECT: VRect = VRect::new(600.0, 344.0, 36.0, 36.0);
const BREATHBAR_RECT: VRect = VRect::new(4.0, 388.0, 12.0, 72.0);
/// Warm muted brass colour for etched optical rim readouts (magnification, bearing).
const OPTICS_READOUT_COLOR: Color = Color::srgba(0.84, 0.78, 0.64, 0.86);

fn abs_node() -> Node {
    Node {
        position_type: PositionType::Absolute,
        ..default()
    }
}

pub(super) fn spawn_overlays_system(
    mut commands: Commands,
    root: Query<Entity, With<HudRoot>>,
    mut scope_materials: Option<ResMut<Assets<ScopeReticleMaterial>>>,
) {
    commands.spawn((
        ReticleRoot,
        Node {
            position_type: PositionType::Absolute,
            width: Val::Percent(100.0),
            height: Val::Percent(100.0),
            ..default()
        },
        Visibility::Hidden,
        GlobalZIndex(9),
    ));
    if let Some(materials) = scope_materials.as_deref_mut() {
        let handle = materials.add(ScopeReticleMaterial::default());
        commands
            .spawn((
                ScopeGpuRoot,
                Node {
                    position_type: PositionType::Absolute,
                    width: Val::Percent(100.0),
                    height: Val::Percent(100.0),
                    ..default()
                },
                Visibility::Hidden,
                GlobalZIndex(9),
            ))
            .with_children(|layer| {
                layer.spawn((
                    ScopeGpuSurface,
                    Node {
                        position_type: PositionType::Absolute,
                        width: Val::Percent(100.0),
                        height: Val::Percent(100.0),
                        ..default()
                    },
                    MaterialNode(handle),
                ));
                layer.spawn((
                    ScopeZoomLabel,
                    abs_node(),
                    Text::new(""),
                    TextFont::from_font_size(FontSize::Px(13.0)),
                    TextColor(OPTICS_READOUT_COLOR),
                    Visibility::Hidden,
                ));
                layer.spawn((
                    ScopeBearingLabel,
                    abs_node(),
                    Text::new(""),
                    TextFont::from_font_size(FontSize::Px(13.0)),
                    TextColor(OPTICS_READOUT_COLOR),
                    TextLayout::justify(Justify::Center),
                    Visibility::Hidden,
                ));
            });
    }
    let Ok(root) = root.single() else {
        return;
    };
    let image = || ImageNode {
        color: Color::WHITE,
        image_mode: NodeImageMode::Stretch,
        ..default()
    };
    commands.entity(root).with_children(|hud| {
        hud.spawn((
            CursorHintIcon,
            HudComponentTag::new("cursorhints", CURSORHINT_RECT),
            HudAnchor::auto(CURSORHINT_RECT),
            abs_node(),
            image(),
            UiTransform::IDENTITY,
            Visibility::Hidden,
        ));
        hud.spawn((
            CursorHintBar,
            HudComponentTag::new("cursorhintsbar", CURSORHINTBAR_RECT),
            HudAnchor::auto(CURSORHINTBAR_RECT),
            Node {
                border: UiRect::all(Val::Px(1.0)),
                ..abs_node()
            },
            BackgroundColor(HUD_BG),
            BorderColor::all(HUD_BORDER),
            Visibility::Hidden,
        ))
        .with_children(|bar| {
            bar.spawn((
                CursorHintBarFill,
                Node {
                    width: Val::Percent(0.0),
                    height: Val::Percent(100.0),
                    ..default()
                },
                BackgroundColor(Color::WHITE),
            ));
        });
        hud.spawn((
            PowerupIcon,
            HudComponentTag::new("powerups", POWERUPS_RECT),
            HudAnchor::auto(POWERUPS_RECT),
            abs_node(),
            image(),
            Visibility::Hidden,
        ));
        hud.spawn((
            BreathBar,
            HudComponentTag::new("breathbar", BREATHBAR_RECT),
            HudAnchor::auto(BREATHBAR_RECT),
            abs_node(),
            BackgroundColor(HUD_BG),
            Visibility::Hidden,
        ))
        .with_children(|bar| {
            bar.spawn((
                BreathBarFill,
                Node {
                    position_type: PositionType::Absolute,
                    left: Val::Px(0.0),
                    bottom: Val::Px(0.0),
                    width: Val::Percent(100.0),
                    height: Val::Percent(100.0),
                    ..default()
                },
                BackgroundColor(Color::WHITE),
            ));
        });
    });
}

/// Loads the hint / reticle / powerup art into [`UiVfsImages`] when the VFS is (re)mounted.
pub(super) fn load_overlay_images_system(
    vfs: Option<Res<MapVfsResource>>,
    mut images: ResMut<Assets<Image>>,
    mut ui_images: ResMut<UiVfsImages>,
    mut loaded_from: Local<Option<usize>>,
) {
    let source = vfs.as_ref().map(|v| Arc::as_ptr(&v.vfs) as usize);
    if source == *loaded_from {
        return;
    }
    *loaded_from = source;
    let Some(vfs) = vfs else {
        return;
    };
    // Shared with the popups / command map / stock UI loads: each VFS image is decoded once.
    for path in overlay_image_paths() {
        let _ = ensure_ui_image(&vfs, path, &mut images, &mut ui_images);
    }
}

/// Snapshot of the player-state fields the overlays read.
#[derive(Debug, Clone, Copy, Default)]
struct PsView {
    powerups: [i32; 16],
    team: i32,
    health: i32,
    air: i32,
    weapon: i32,
    snap_weapon: i32,
    weapon_select: i32,
    demo_playback: bool,
    weaponstate: i32,
    e_flags: i32,
    pm_flags: i32,
    pitch: f32,
    yaw: f32,
    aim_spread: f32,
    zoom_fov: f32,
    base_fov: f32,
}

fn ps_view(session: &ClientGameSession) -> Option<PsView> {
    let snap = &session.cgame.interpolator.snap()?.player_state;
    let pred = session.cgame.prediction.predicted_player_state();
    let mut powerups = [0; 16];
    for (dst, src) in powerups.iter_mut().zip(snap.powerups.iter()) {
        *dst = *src;
    }
    Some(PsView {
        powerups,
        team: snap.persistant.get(PERS_TEAM).copied().map_or(0, i32::from),
        health: snap.stats.get(STAT_HEALTH).copied().map_or(0, i32::from),
        air: pred
            .stats
            .get(STAT_AIRLEFT)
            .copied()
            .map_or(HOLDBREATHTIME, i32::from),
        weapon: pred.weapon,
        snap_weapon: snap.weapon,
        weapon_select: session.cgame.weapon_selection.weapon_select,
        demo_playback: session.cgame.demo_playback(),
        weaponstate: pred.weaponstate,
        e_flags: pred.e_flags,
        pm_flags: snap.pm_flags,
        pitch: pred.viewangles.x,
        yaw: pred.viewangles.y,
        aim_spread: (pred.aim_spread_scale as f32 / 255.0).clamp(0.0, 1.0),
        zoom_fov: session.cgame.view.zoom_val,
        base_fov: session.cgame.view.settings.fov,
    })
}

fn rgba(c: [f32; 4]) -> Color {
    Color::srgba(c[0], c[1], c[2], c[3])
}

fn show(on: bool) -> Visibility {
    if on {
        Visibility::Inherited
    } else {
        Visibility::Hidden
    }
}

/// Resolves cursor hint type, progress, text, and fade lifetime once per frame into
/// [`ResolvedCursorHint`] for `cursorhints`, `cursorhintsbar`, and `cursorhintstext` (#379).
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_cursor_hint_system(
    screen: Option<Res<State<UiScreen>>>,
    cvars: Res<CvarStore>,
    frame: Option<Res<LiveFrame>>,
    session: Option<Res<ClientGameSession>>,
    mut resolver: Local<CursorHintResolver>,
    mut resolved: ResMut<ResolvedCursorHint>,
) {
    let in_game = screen.is_none_or(|s| *s.get() == UiScreen::InGame);
    let reg = &cvars.0;
    let hints_enabled = reg.get_i32("cg_cursorHints").unwrap_or(1) != 0;
    let fade_ms = reg.get_i32("cg_cursorHintsFade").unwrap_or(50).max(0);
    let hint_alpha = reg
        .get_f32("cg_cursorHintsAlpha")
        .unwrap_or(1.0)
        .clamp(0.0, 1.0);

    let next = if let Some(frame) = frame.as_deref().filter(|f| f.active && in_game)
        && let Some(session) = session.as_deref()
        && let Some(snap) = session.cgame.interpolator.snap()
    {
        let ps = &snap.player_state;
        let pred = session.cgame.prediction.predicted_player_state();
        let team = ps.persistant.get(PERS_TEAM).copied().map_or(0, i32::from);
        let health = ps.stats.get(STAT_HEALTH).copied().map_or(0, i32::from);
        let local_fallback =
            if hints_enabled && team != TEAM_SPECTATOR && ps.server_cursor_hint == hint::NONE {
                let view = crosshair_view_from_render(&frame.output.render, pred);
                if view.third_person {
                    None
                } else {
                    let entities = session.cgame.interpolated_entities();
                    resolve_local_cursor_hint(
                        view,
                        ps.weapon,
                        ps.pm_flags,
                        ps.viewangles.y,
                        fade_ms,
                        session.link.clipmap.as_deref(),
                        entities,
                        session.cgame.dynamic_colliders(),
                    )
                }
            } else {
                None
            };
        resolver.update(&CursorHintInput {
            active: true,
            now_ms: f64::from(frame.cg_time_ms),
            hints_enabled,
            fade_ms,
            hint_alpha,
            team,
            health,
            client_num: ps.client_num,
            server_hint: ps.server_cursor_hint,
            server_hint_val: ps.server_cursor_hint_val,
            local_fallback,
        })
    } else {
        resolver.update(&CursorHintInput {
            active: false,
            now_ms: 0.0,
            hints_enabled,
            fade_ms,
            hint_alpha,
            team: TEAM_SPECTATOR,
            health: 0,
            client_num: 0,
            server_hint: hint::NONE,
            server_hint_val: 0,
            local_fallback: None,
        })
    };
    if *resolved != next {
        *resolved = next;
    }
}

/// Updates cursor hints, the powerup icon, the breath bar and the weapon icon flash.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub(super) fn update_hud_overlays_system(
    time: Res<Time>,
    screen: Option<Res<State<UiScreen>>>,
    layout: Res<HudLayout>,
    ui_images: Res<UiVfsImages>,
    session: Option<Res<ClientGameSession>>,
    cursor_hint: Res<ResolvedCursorHint>,
    mut icon_q: Query<
        (
            &mut ImageNode,
            &mut Visibility,
            &mut UiTransform,
            &HudAnchor,
        ),
        (With<CursorHintIcon>, Without<PowerupIcon>),
    >,
    mut bar_q: Query<
        &mut Visibility,
        (
            With<CursorHintBar>,
            Without<CursorHintIcon>,
            Without<PowerupIcon>,
            Without<BreathBar>,
        ),
    >,
    mut bar_fill_q: Query<
        (&mut Node, &mut BackgroundColor),
        (With<CursorHintBarFill>, Without<BreathBarFill>),
    >,
    mut powerup_q: Query<
        (&mut ImageNode, &mut Visibility),
        (With<PowerupIcon>, Without<CursorHintIcon>),
    >,
    mut breath_q: Query<
        &mut Visibility,
        (
            With<BreathBar>,
            Without<CursorHintIcon>,
            Without<PowerupIcon>,
            Without<CursorHintBar>,
        ),
    >,
    mut breath_fill_q: Query<
        (&mut Node, &mut BackgroundColor),
        (With<BreathBarFill>, Without<CursorHintBarFill>),
    >,
    mut weapon_icons: Query<
        (&HudDynamicIcon, &mut ImageNode),
        (Without<CursorHintIcon>, Without<PowerupIcon>),
    >,
) {
    if screen.is_some_and(|s| *s.get() != UiScreen::InGame) {
        return;
    }
    let now = time.elapsed_secs_f64() * 1000.0;
    let ps = session.as_deref().and_then(ps_view);
    let image_of = |paths: &[&'static str]| paths.iter().copied().find(|p| ui_images.contains(p));

    // --- Cursor hints (driven from single ResolvedCursorHint) --------------------------------
    let hint_live = cursor_hint.visible;
    let hint_alpha = cursor_hint.alpha;
    let active_hint_path = if hint_live {
        cursor_hint.icon_paths.and_then(image_of)
    } else {
        None
    };
    if let Some(path) = active_hint_path {
        let style = layout
            .placement("cursorhints")
            .map_or(1, |p| p.component.style);
        let (extra, pulse_alpha) = cursor_hint_pulse(style, now);
        let color = Color::srgba(1.0, 1.0, 1.0, hint_alpha * pulse_alpha);
        let loaded = ui_images.get(path);
        for (mut image, mut vis, mut transform, anchor) in &mut icon_q {
            vis.set_if_neq(Visibility::Inherited);
            if let Some(img) = loaded
                && image.image != img.handle
            {
                image.image = img.handle.clone();
            }
            if image.color != color {
                image.color = color;
            }
            let w = anchor.rect.w.max(1.0);
            let h = anchor.rect.h.max(1.0);
            let scale = Vec2::new((w + extra) / w, (h + extra) / h);
            if transform.scale != scale {
                transform.scale = scale;
            }
        }
    } else {
        for (_, mut vis, _, _) in &mut icon_q {
            vis.set_if_neq(Visibility::Hidden);
        }
    }
    let progress = cursor_hint.progress;
    let bar_on = hint_live && progress.is_some();
    for mut vis in &mut bar_q {
        vis.set_if_neq(show(bar_on));
    }
    if let Some(frac) = progress.filter(|_| hint_live) {
        let (main, secondary) = layout
            .placement("cursorhintsbar")
            .map_or(([0.0, 1.0, 0.0, 1.0], [1.0, 0.0, 0.0, 1.0]), |p| {
                (p.component.main_color, p.component.secondary_color)
            });
        let mut c = lerp_rgba(secondary, main, frac);
        c[3] *= hint_alpha;
        let fill_color = rgba(c);
        let width = Val::Percent(frac * 100.0);
        for (mut node, mut bg) in &mut bar_fill_q {
            if node.width != width {
                node.width = width;
            }
            if bg.0 != fill_color {
                bg.0 = fill_color;
            }
        }
    }

    // --- Powerups / objective carried --------------------------------------------------------
    let powerup = ps.and_then(|p| powerup_icon(&p.powerups, p.team, p.pm_flags));
    for (mut image, mut vis) in &mut powerup_q {
        let resolved = powerup.filter(|(path, _)| ui_images.contains(path));
        vis.set_if_neq(show(resolved.is_some()));
        if let Some((path, pulse)) = resolved {
            if let Some(img) = ui_images.get(path)
                && image.image != img.handle
            {
                image.image = img.handle.clone();
            }
            let color = if pulse {
                Color::srgba(1.0, 0.0, 0.0, (0.5 + 0.5 * (now / 150.0).sin()) as f32)
            } else {
                Color::WHITE
            };
            if image.color != color {
                image.color = color;
            }
        }
    }

    // --- Breath bar ---------------------------------------------------------------------------
    let breath = ps.filter(|p| breath_visible(p.team, p.health, p.air));
    for mut vis in &mut breath_q {
        vis.set_if_neq(show(breath.is_some()));
    }
    if let Some(p) = breath {
        let frac = breath_fraction(p.air);
        let (main, secondary) = layout
            .placement("breathbar")
            .map_or(([0.0, 0.1, 1.0, 0.5], [1.0, 0.1, 0.0, 0.5]), |c| {
                (c.component.main_color, c.component.secondary_color)
            });
        let height = Val::Percent(frac * 100.0);
        let color = rgba(lerp_rgba(secondary, main, frac));
        for (mut node, mut bg) in &mut breath_fill_q {
            if node.height != height {
                node.height = height;
            }
            if bg.0 != color {
                bg.0 = color;
            }
        }
    }

    // --- Weapon icon flash --------------------------------------------------------------------
    let (style, main) = layout.placement("weaponicon").map_or((1, [1.0; 4]), |p| {
        (p.component.style, p.component.main_color)
    });
    let tint = rgba(ps.map_or(main, |p| weapon_flash_color(style, p.weaponstate, main)));
    for (icon, mut image) in &mut weapon_icons {
        if *icon == HudDynamicIcon::Weapon && image.color != tint {
            image.color = tint;
        }
    }
}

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
    vis.set_if_neq(show(!quads.is_empty()));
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
        && let Some(mut mat) = materials.get_mut(&mat_node.0)
        && mat.params != uniform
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
            let label = format!("{mag:.1}x");
            if text.0 != label {
                text.0 = label;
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
            let bearing = format_compass_bearing(p.yaw);
            if text.0 != bearing {
                text.0 = bearing;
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
