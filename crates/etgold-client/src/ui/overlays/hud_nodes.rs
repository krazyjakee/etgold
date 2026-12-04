//! HUD-parented overlay nodes: cursor hint icon + bar, powerup icon, breath bar, weapon flash.

use std::sync::Arc;

use bevy::prelude::*;
use bevy::ui_render::prelude::MaterialNode;
use etgold_cgame::cursor_hints::HINT_NONE;
use etgold_cgame::{CGameModule, Team as CgTeam};
use etgold_physics::DynamicEntityCollider;
use etgold_physics::pmove::{
    HOLDBREATHTIME, PERS_TEAM, STAT_AIRLEFT, STAT_HEALTH, STAT_PLAYER_CLASS, TEAM_SPECTATOR,
};

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::viewmodels::crosshair_view_from_render;
use crate::render::MapVfsResource;
use crate::ui::hud::{HudAnchor, HudDynamicIcon, HudRoot, rgba, visible_if};
use crate::ui::hud_layout::{HudComponentTag, HudLayout};
use crate::ui::state::{CvarStore, UiScreen};
use crate::ui::theme::{HUD_BG, HUD_BORDER};
use crate::ui::vfs_assets::{UiVfsImages, ensure_ui_image};

use super::cursor_hint::{
    CursorHintInput, CursorHintResolver, ResolvedCursorHint, apply_engineer_forward_spawn_hint,
    cursor_hint_needs_dynamic_colliders, cursor_hint_pulse, cursor_hint_scan_due,
    resolve_engineer_forward_spawn_hint, resolve_local_cursor_hint,
    resolve_local_vehicle_cursor_hint_with_registry,
};
use super::scope_material::ScopeReticleMaterial;
use super::{
    BREATHBAR_RECT, BreathBar, BreathBarFill, CURSORHINT_RECT, CURSORHINTBAR_RECT, CursorHintBar,
    CursorHintBarFill, CursorHintIcon, OPTICS_READOUT_COLOR, POWERUPS_RECT, PowerupIcon,
    ReticleRoot, ScopeBearingLabel, ScopeGpuRoot, ScopeGpuSurface, ScopeZoomLabel, abs_node,
    breath_fraction, breath_visible, lerp_rgba, overlay_image_paths, powerup_icon,
    weapon_flash_color,
};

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
pub(super) struct PsView {
    pub(super) powerups: [i32; 16],
    pub(super) team: i32,
    pub(super) health: i32,
    pub(super) air: i32,
    pub(super) weapon: i32,
    pub(super) snap_weapon: i32,
    pub(super) weapon_select: i32,
    pub(super) demo_playback: bool,
    pub(super) weaponstate: i32,
    pub(super) e_flags: i32,
    pub(super) pm_flags: i32,
    pub(super) pitch: f32,
    pub(super) yaw: f32,
    pub(super) aim_spread: f32,
    pub(super) zoom_fov: f32,
    pub(super) base_fov: f32,
}

pub(super) fn ps_view(session: &ClientGameSession) -> Option<PsView> {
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

/// Generation-keyed cvar cache and ~30 Hz local cursor-hint trace cache for
/// [`resolve_cursor_hint_system`].
#[derive(Default)]
pub(super) struct CursorHintScanCache {
    cvar_gen: Option<u64>,
    hints_enabled: bool,
    fade_ms: i32,
    hint_alpha: f32,
    last_scan_ms: Option<i32>,
    last_client_num: Option<i32>,
    last_weapon: Option<i32>,
    last_fallback: Option<(i32, i32)>,
}

impl CursorHintScanCache {
    fn refresh_cvars(&mut self, reg: &etgold_cvar::CvarRegistry) {
        let generation = reg.generation();
        if self.cvar_gen == Some(generation) {
            return;
        }
        self.cvar_gen = Some(generation);
        self.hints_enabled = reg.get_i32("cg_cursorHints").unwrap_or(1) != 0;
        self.fade_ms = reg.get_i32("cg_cursorHintsFade").unwrap_or(50).max(0);
        self.hint_alpha = reg
            .get_f32("cg_cursorHintsAlpha")
            .unwrap_or(1.0)
            .clamp(0.0, 1.0);
    }

    fn reset_scan(&mut self) {
        self.last_scan_ms = None;
        self.last_client_num = None;
        self.last_weapon = None;
        self.last_fallback = None;
    }
}

/// Resolves cursor hint type, progress, text, and fade lifetime once per frame into
/// [`ResolvedCursorHint`] for `cursorhints`, `cursorhintsbar`, and `cursorhintstext`.
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_cursor_hint_system(
    screen: Option<Res<State<UiScreen>>>,
    cvars: Res<CvarStore>,
    frame: Option<Res<LiveFrame>>,
    session: Option<Res<ClientGameSession>>,
    mut resolver: Local<CursorHintResolver>,
    mut colliders: Local<Vec<DynamicEntityCollider>>,
    mut scan_cache: Local<CursorHintScanCache>,
    mut resolved: ResMut<ResolvedCursorHint>,
) {
    let in_game = screen.is_none_or(|s| *s.get() == UiScreen::InGame);
    scan_cache.refresh_cvars(&cvars.0);
    let hints_enabled = scan_cache.hints_enabled;
    let fade_ms = scan_cache.fade_ms;
    let hint_alpha = scan_cache.hint_alpha;

    let next = if let Some(frame) = frame.as_deref().filter(|f| f.active && in_game)
        && let Some(session) = session.as_deref()
        && let Some(snap) = session.cgame.interpolator.snap()
    {
        let ps = &snap.player_state;
        let pred = session.cgame.prediction.predicted_player_state();
        let team = ps.persistant.get(PERS_TEAM).copied().map_or(0, i32::from);
        let health = ps.stats.get(STAT_HEALTH).copied().map_or(0, i32::from);
        let local_fallback =
            if hints_enabled && team != TEAM_SPECTATOR && ps.server_cursor_hint == HINT_NONE {
                let view = crosshair_view_from_render(&frame.output.render, pred);
                if view.third_person {
                    scan_cache.reset_scan();
                    None
                } else {
                    let context_changed = scan_cache.last_client_num != Some(ps.client_num)
                        || scan_cache.last_weapon != Some(ps.weapon);
                    if context_changed
                        || cursor_hint_scan_due(scan_cache.last_scan_ms, frame.cg_time_ms)
                    {
                        scan_cache.last_scan_ms = Some(frame.cg_time_ms);
                        scan_cache.last_client_num = Some(ps.client_num);
                        scan_cache.last_weapon = Some(ps.weapon);
                        // Ladder and water hints only trace static world geometry; rebuild dynamic
                        // entity colliders when holding a melee weapon or when drivable vehicles
                        // exist in the snapshot so looking at a tank shows the hand hint.
                        let entities_all = session.cgame.interpolated_entities();
                        let has_vehicles = session.cgame.prediction.seated_vehicle().is_none()
                            && health > 0
                            && entities_all
                                .iter()
                                .any(|e| e.e_type == etgold_net::ET_VEHICLE);
                        let (entities, active_colliders) =
                            if cursor_hint_needs_dynamic_colliders(ps.weapon) || has_vehicles {
                                session.cgame.interpolator.build_dynamic_colliders_into(
                                    entities_all,
                                    ps.client_num,
                                    &mut colliders,
                                );
                                (entities_all, colliders.as_slice())
                            } else {
                                (&[][..], &[][..])
                            };
                        scan_cache.last_fallback = resolve_local_cursor_hint(
                            view,
                            ps.weapon,
                            ps.pm_flags,
                            ps.viewangles.y,
                            fade_ms,
                            session.link.clipmap.as_deref(),
                            entities,
                            active_colliders,
                        )
                        .or_else(|| {
                            has_vehicles
                                .then(|| {
                                    resolve_local_vehicle_cursor_hint_with_registry(
                                        view,
                                        pred.origin,
                                        team,
                                        fade_ms,
                                        session.link.clipmap.as_deref(),
                                        entities,
                                        active_colliders,
                                        &session.cgame.state.vehicle_defs,
                                    )
                                })
                                .flatten()
                        });
                    }
                    scan_cache.last_fallback
                }
            } else {
                scan_cache.reset_scan();
                None
            };
        let mut next = resolver.update(&CursorHintInput {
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
        });
        if !next.visible && hints_enabled && ps.server_cursor_hint == HINT_NONE {
            let player_class = ps
                .stats
                .get(STAT_PLAYER_CLASS)
                .copied()
                .map_or(0, i32::from);
            let player_team = match team {
                1 => CgTeam::Axis,
                2 => CgTeam::Allies,
                _ => CgTeam::Spectator,
            };
            if let Some(hint) = resolve_engineer_forward_spawn_hint(
                &session.cgame.state.territory,
                pred.origin,
                player_team,
                player_class,
                ps.weapon,
                None,
            ) {
                apply_engineer_forward_spawn_hint(&mut next, hint, hint_alpha);
            }
        }
        next
    } else {
        scan_cache.reset_scan();
        resolver.update(&CursorHintInput {
            active: false,
            now_ms: 0.0,
            hints_enabled,
            fade_ms,
            hint_alpha,
            team: TEAM_SPECTATOR,
            health: 0,
            client_num: 0,
            server_hint: HINT_NONE,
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
        vis.set_if_neq(visible_if(bar_on));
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
        vis.set_if_neq(visible_if(resolved.is_some()));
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
        vis.set_if_neq(visible_if(breath.is_some()));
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
