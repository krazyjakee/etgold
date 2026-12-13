//! Stock `cg_drawCrosshair` image, crosshair target name / health bar and the stability bar.

use bevy::prelude::*;

use crate::bridge::world::ZoomOverlayState;
use crate::ui::hud::{
    HudAnchor, HudDynamicIcon, HudRoot, HudSized, rgba, spawn_quake_text, visible_if,
};
use crate::ui::hud_layout::{HudComponentTag, HudLayout};
use crate::ui::state::{CrosshairTarget, CvarStore, HudViewModel, Team, UiScreen};
use crate::ui::vfs_assets::{class_icon_path, rank_icon_path, vfs_image_bundle};
use crate::ui::virtual_screen::{VRect, et_textscale_to_virtual_px};

use super::{
    CustomCrosshair, color_for_health, crosshair_drawn, crosshair_rect, fade_alpha, parse_et_color,
    rank_path_matches, stability_bar_visible,
};

/// Cached stock-crosshair cvar values invalidated only when `CvarRegistry::generation()` bumps.
pub(super) struct StockCrosshairCvars {
    generation: u64,
    initialized: bool,
    draw: i32,
    custom: Option<CustomCrosshair>,
    size: f32,
    scale: Vec2,
    offset: Vec2,
    pulse: bool,
    health_tint: bool,
    color_main: [f32; 4],
    alpha_main: f32,
    color_alt: [f32; 4],
    alpha_alt: f32,
}

impl Default for StockCrosshairCvars {
    fn default() -> Self {
        Self {
            generation: 0,
            initialized: false,
            draw: 1,
            custom: None,
            size: 48.0,
            scale: Vec2::ONE,
            offset: Vec2::ZERO,
            pulse: true,
            health_tint: false,
            color_main: [1.0; 4],
            alpha_main: 1.0,
            color_alt: [1.0; 4],
            alpha_alt: 1.0,
        }
    }
}

/// Tints, sizes and offsets the stock crosshair shader + `_alt` layer.
#[allow(clippy::too_many_arguments)]
pub(super) fn update_stock_crosshair_system(
    screen: Option<Res<State<UiScreen>>>,
    hud: Res<HudViewModel>,
    cvars: Res<CvarStore>,
    layout: Option<Res<HudLayout>>,
    zoom: Option<Res<ZoomOverlayState>>,
    mut cached: Local<StockCrosshairCvars>,
    mut icons: Query<(&HudDynamicIcon, &mut HudAnchor, &mut ImageNode)>,
) {
    if screen.is_some_and(|s| *s.get() != UiScreen::InGame) {
        return;
    }
    let reg = &cvars.0;
    let cvar_gen = reg.generation();
    if !cached.initialized || cached.generation != cvar_gen {
        cached.generation = cvar_gen;
        cached.initialized = true;
        cached.draw = reg.get_i32("cg_drawCrosshair").unwrap_or(1);
        cached.custom = CustomCrosshair::from_cvar(reg.get_i32("cg_customCrosshair").unwrap_or(0));
        cached.size = reg.get_f32("cg_crosshairSize").unwrap_or(48.0).max(1.0);
        cached.scale = Vec2::new(
            reg.get_f32("cg_crosshairScaleX").unwrap_or(1.0),
            reg.get_f32("cg_crosshairScaleY").unwrap_or(1.0),
        );
        cached.offset = Vec2::new(
            reg.get_f32("cg_crosshairX").unwrap_or(0.0),
            reg.get_f32("cg_crosshairY").unwrap_or(0.0),
        );
        cached.pulse = reg.get_bool("cg_crosshairPulse").unwrap_or(true);
        cached.health_tint = reg.get_i32("cg_crosshairHealth").unwrap_or(0) != 0;
        cached.color_main = reg
            .get_str("cg_crosshairColor")
            .and_then(parse_et_color)
            .unwrap_or([1.0; 4]);
        cached.alpha_main = reg
            .get_f32("cg_crosshairAlpha")
            .unwrap_or(1.0)
            .clamp(0.0, 1.0);
        cached.color_alt = reg
            .get_str("cg_crosshairColorAlt")
            .and_then(parse_et_color)
            .unwrap_or([1.0; 4]);
        cached.alpha_alt = reg
            .get_f32("cg_crosshairAlphaAlt")
            .unwrap_or(1.0)
            .clamp(0.0, 1.0);
    }

    let shown = crosshair_drawn(&hud, cached.draw, zoom.as_deref())
        && cached.custom.is_none()
        && layout
            .as_ref()
            .is_none_or(|l| l.placement("crosshair").is_none_or(|p| p.component.visible));
    let pulse = cached.pulse && hud.crosshair.dynamic_spread;
    let spread = if pulse { hud.feedback.aim_spread } else { 0.0 };
    let rect = crosshair_rect(
        Vec2::splat(cached.size) * cached.scale,
        spread,
        cached.offset,
    );
    // HUD editor / profile placement of the `crosshair` component.
    let target = layout
        .as_ref()
        .and_then(|l| l.map("crosshair", rect))
        .unwrap_or_else(|| HudAnchor::auto(rect));

    for (icon, mut anchor, mut image) in &mut icons {
        let (mut c, alpha) = match icon {
            HudDynamicIcon::Crosshair => (cached.color_main, cached.alpha_main),
            HudDynamicIcon::CrosshairAlt => (cached.color_alt, cached.alpha_alt),
            _ => continue,
        };
        if cached.health_tint {
            c = color_for_health(hud.health, c);
        }
        c[3] = if shown { alpha } else { 0.0 };
        let color = rgba(c);
        if image.color != color {
            image.color = color;
        }
        if *anchor != target {
            *anchor = target;
        }
    }
}

#[derive(Component)]
pub(super) struct CrosshairNameText;
#[derive(Component)]
pub(super) struct CrosshairBarRoot;
#[derive(Component)]
pub(super) struct CrosshairBarFill;
#[derive(Component, Clone, Copy, PartialEq, Eq)]
pub(super) enum CrosshairBarIcon {
    Class,
    Rank,
}
#[derive(Component)]
pub(super) struct StabilityBarRoot;
#[derive(Component)]
pub(super) struct StabilityBarFill;

/// `crosshairtext` (640x480).
const NAME_RECT: VRect = VRect::new(170.0, 166.0, 300.0, 16.0);
/// `crosshairbar`.
const BAR_RECT: VRect = VRect::new(265.0, 183.0, 110.0, 10.0);
/// `weaponstability`.
const STABILITY_RECT: VRect = VRect::new(50.0, 208.0, 10.0, 64.0);

/// Maps a left-anchored horizontal fill fraction (`0..=1`) onto a fixed `100% x 100%` node via
/// [`UiTransform`] so changing target health never triggers UI relayout.
fn health_bar_transform(frac: f32) -> UiTransform {
    let f = frac.clamp(0.0, 1.0);
    UiTransform {
        translation: Val2::new(Val::Percent((f - 1.0) * 50.0), Val::Px(0.0)),
        scale: Vec2::new(f, 1.0),
        ..UiTransform::IDENTITY
    }
}

/// Maps a vertically-centred spread fraction (`0..=1`) onto a fixed `100% x 100%` node via
/// [`UiTransform`] so weapon spread changes never trigger UI relayout.
fn stability_bar_transform(spread: f32) -> UiTransform {
    UiTransform::from_scale(Vec2::new(1.0, spread.clamp(0.0, 1.0)))
}

pub(super) fn spawn_crosshair_info_system(
    mut commands: Commands,
    root: Query<Entity, With<HudRoot>>,
) {
    let Ok(root) = root.single() else {
        return;
    };
    commands.entity(root).with_children(|hud| {
        hud.spawn((
            CrosshairNameText,
            HudComponentTag::new("crosshairtext", NAME_RECT),
            HudAnchor::auto(NAME_RECT),
            Node {
                position_type: PositionType::Absolute,
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                ..default()
            },
        ));
        hud.spawn((
            CrosshairBarRoot,
            HudComponentTag::new("crosshairbar", BAR_RECT),
            HudAnchor::auto(BAR_RECT),
            Node {
                position_type: PositionType::Absolute,
                ..default()
            },
            Visibility::Hidden,
        ))
        .with_children(|bar| {
            let h = BAR_RECT.h;
            bar.spawn((
                CrosshairBarIcon::Class,
                Node::default(),
                HudSized { w: h, h },
                vfs_image_bundle(""),
            ));
            bar.spawn((
                Node {
                    flex_grow: 1.0,
                    height: Val::Percent(100.0),
                    border: UiRect::all(Val::Px(1.0)),
                    ..default()
                },
                BackgroundColor(Color::srgba(0.16, 0.2, 0.17, 0.5)),
                BorderColor::all(Color::srgba(0.5, 0.5, 0.5, 0.5)),
            ))
            .with_children(|track| {
                // Fixed full-width bar; fill extent is driven by `UiTransform`.
                track.spawn((
                    CrosshairBarFill,
                    Node {
                        width: Val::Percent(100.0),
                        height: Val::Percent(100.0),
                        ..default()
                    },
                    health_bar_transform(1.0),
                    BackgroundColor(Color::WHITE),
                ));
            });
            bar.spawn((
                CrosshairBarIcon::Rank,
                Node::default(),
                HudSized { w: h, h },
                vfs_image_bundle(""),
            ));
        });
        hud.spawn((
            StabilityBarRoot,
            HudComponentTag::new("weaponstability", STABILITY_RECT),
            HudAnchor::auto(STABILITY_RECT),
            Node {
                position_type: PositionType::Absolute,
                ..default()
            },
            Visibility::Hidden,
        ))
        .with_children(|bar| {
            // Fixed full-height bar; centred spread extent is driven by `UiTransform`.
            bar.spawn((
                StabilityBarFill,
                Node {
                    position_type: PositionType::Absolute,
                    left: Val::Px(0.0),
                    top: Val::Px(0.0),
                    width: Val::Percent(100.0),
                    height: Val::Percent(100.0),
                    ..default()
                },
                stability_bar_transform(0.0),
                BackgroundColor(Color::srgba(0.0, 1.0, 0.0, 0.5)),
            ));
        });
    });
}

/// Cached crosshair info / stability cvars, refreshed only when `CvarRegistry::generation` bumps.
#[derive(Default)]
struct CrosshairInfoCvars {
    generation: Option<u64>,
    fade_ms: f64,
    draw: i32,
    info: i32,
    names: bool,
    spread_scale: i32,
}

impl CrosshairInfoCvars {
    fn refresh(&mut self, reg: &etgold_cvar::CvarRegistry) {
        let generation = reg.generation();
        if self.generation == Some(generation) {
            return;
        }
        self.generation = Some(generation);
        self.fade_ms = f64::from(reg.get_i32("cg_drawCrosshairFade").unwrap_or(250).max(0));
        self.draw = reg.get_i32("cg_drawCrosshair").unwrap_or(1);
        self.info = reg.get_i32("cg_drawCrosshairInfo").unwrap_or(7);
        self.names = reg.get_i32("cg_drawCrosshairNames").unwrap_or(1) != 0;
        self.spread_scale = reg.get_i32("cg_drawSpreadScale").unwrap_or(1);
    }
}

/// Last crosshair target seen and when (`cg.crosshairClientNum` / `cg.crosshairEntTime`).
#[derive(Default)]
pub(super) struct TargetMemory {
    target: Option<CrosshairTarget>,
    seen_ms: f64,
    drawn_alpha: Option<u8>,
    cvars: CrosshairInfoCvars,
}

/// Grow upwards from the name so even a full transport leaves the bar and reticle clear.
fn spawn_vehicle_crew(
    parent: &mut ChildSpawnerCommands<'_>,
    crew: &[(String, String)],
    alpha: f32,
) {
    if crew.is_empty() {
        return;
    }
    parent
        .spawn(Node {
            position_type: PositionType::Absolute,
            bottom: Val::Percent(100.0),
            width: Val::Percent(100.0),
            flex_direction: FlexDirection::Column,
            align_items: AlignItems::Center,
            ..default()
        })
        .with_children(|rows| {
            let px = et_textscale_to_virtual_px(0.20);
            for (label, name) in crew {
                let label = crate::ui::compass::truncate_caption(label, 18).replace('^', "^^");
                let name = name.replace('^', "^^");
                spawn_quake_text(rows, &format!("^3{label}  ^7{name}"), px, alpha);
            }
        });
}

fn apply_text_alpha_recursive(
    entity: Entity,
    alpha: f32,
    children_q: &Query<&Children>,
    fade_text_q: &mut Query<(Option<&mut TextColor>, Option<&mut TextShadow>)>,
) {
    if let Ok((text_color, shadow)) = fade_text_q.get_mut(entity) {
        if let Some(mut tc) = text_color {
            let next = tc.0.with_alpha(alpha);
            if tc.0 != next {
                tc.0 = next;
            }
        }
        if let Some(mut sh) = shadow {
            let next = sh.color.with_alpha(0.8 * alpha);
            if sh.color != next {
                sh.color = next;
            }
        }
    }
    if let Ok(children) = children_q.get(entity) {
        let list: &[Entity] = children;
        for &child in list {
            apply_text_alpha_recursive(child, alpha, children_q, fade_text_q);
        }
    }
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub(super) fn update_crosshair_info_system(
    mut commands: Commands,
    time: Res<Time>,
    screen: Option<Res<State<UiScreen>>>,
    hud: Res<HudViewModel>,
    cvars: Res<CvarStore>,
    mut memory: Local<TargetMemory>,
    name_root: Query<Entity, With<CrosshairNameText>>,
    children_q: Query<&Children>,
    mut fade_text_q: Query<(Option<&mut TextColor>, Option<&mut TextShadow>)>,
    mut bar_root: Query<&mut Visibility, (With<CrosshairBarRoot>, Without<StabilityBarRoot>)>,
    mut bar_fill: Query<
        (&mut UiTransform, &mut BackgroundColor),
        (With<CrosshairBarFill>, Without<StabilityBarFill>),
    >,
    mut bar_icons: Query<(
        &CrosshairBarIcon,
        &mut crate::ui::vfs_assets::VfsImageSlot,
        &mut ImageNode,
    )>,
    mut stab_root: Query<&mut Visibility, (With<StabilityBarRoot>, Without<CrosshairBarRoot>)>,
    mut stab_fill: Query<
        (&mut UiTransform, &mut BackgroundColor),
        (With<StabilityBarFill>, Without<CrosshairBarFill>),
    >,
) {
    if screen.is_some_and(|s| *s.get() != UiScreen::InGame) {
        return;
    }
    let now = time.elapsed_secs_f64() * 1000.0;
    let memory = &mut *memory;
    memory.cvars.refresh(&cvars.0);
    let mut text_changed = false;
    if let Some(t) = &hud.feedback.crosshair_target {
        // A seat change can alter the text while the vehicle name stays the same.
        match &mut memory.target {
            Some(m) if m.name == t.name && m.vehicle_crew == t.vehicle_crew => {
                m.client_num = t.client_num;
                m.health = t.health;
                m.max_health = t.max_health;
                m.class = t.class;
                m.rank = t.rank;
                m.team = t.team;
                m.is_player = t.is_player;
            }
            slot => {
                *slot = Some(t.clone());
                text_changed = true;
            }
        }
        memory.seen_ms = now;
    }
    let fade_ms = memory.cvars.fade_ms;
    let draw = memory.cvars.draw;
    let alpha = memory
        .target
        .as_ref()
        .and_then(|_| fade_alpha(now - memory.seen_ms, fade_ms))
        .filter(|_| draw >= 0);
    let info = memory.cvars.info;
    let names = memory.cvars.names;

    // Name (`CG_DrawCrosshairNames`, white 75 %).
    let wanted_alpha = alpha
        .filter(|_| names)
        .map(|a| (a * 0.75 * 16.0).round() as u8);
    if (text_changed || memory.drawn_alpha != wanted_alpha)
        && let Ok(entity) = name_root.single()
    {
        if !text_changed
            && let Some(q) = wanted_alpha
            && children_q.get(entity).is_ok()
        {
            apply_text_alpha_recursive(entity, f32::from(q) / 16.0, &children_q, &mut fade_text_q);
        } else {
            if children_q.get(entity).is_ok() {
                commands.entity(entity).despawn_related::<Children>();
            }
            if let (Some(target), Some(q)) = (&memory.target, wanted_alpha) {
                let px = et_textscale_to_virtual_px(0.25);
                let opacity = f32::from(q) / 16.0;
                commands.entity(entity).with_children(|p| {
                    spawn_quake_text(p, &format!("^7{}", target.name), px, opacity);
                    spawn_vehicle_crew(p, &target.vehicle_crew, opacity);
                });
            }
        }
        memory.drawn_alpha = wanted_alpha;
    }

    // Health bar (`CG_DrawCrosshairHealthBar`): only shown when target has a health bar
    // (`max_health > 0`); non-player interactives (tanks) omit class and rank insignia.
    let bar = alpha
        .filter(|_| info & 1 != 0)
        .zip(memory.target.as_ref().filter(|t| t.max_health > 0));
    for mut vis in &mut bar_root {
        vis.set_if_neq(visible_if(bar.is_some()));
    }
    if let Some((a, target)) = bar {
        let frac = (target.health as f32 / target.max_health.max(1) as f32).clamp(0.0, 1.0);
        let color_hp = if target.is_player {
            target.health
        } else {
            (frac * 100.0).round() as i32
        };
        let mut c = color_for_health(color_hp, [1.0, 1.0, 1.0, 0.75]);
        c[3] = 0.75 * a;
        let target_transform = health_bar_transform(frac);
        let fill_color = rgba(c);
        for (mut transform, mut bg) in &mut bar_fill {
            if *transform != target_transform {
                *transform = target_transform;
            }
            if bg.0 != fill_color {
                bg.0 = fill_color;
            }
        }
        let icon_color = Color::srgba(1.0, 1.0, 1.0, a);
        for (icon, mut slot, mut image) in &mut bar_icons {
            // Compare before allocating: the icon path rarely changes.
            match icon {
                CrosshairBarIcon::Class if target.is_player && info & 2 != 0 => {
                    let path = class_icon_path(target.class);
                    if slot.path != path {
                        slot.path = path.to_owned();
                    }
                }
                CrosshairBarIcon::Rank if target.is_player && info & 4 != 0 => {
                    if !rank_path_matches(&slot.path, target.rank) {
                        slot.path = rank_icon_path(target.rank).unwrap_or_default();
                    }
                }
                _ => {
                    if !slot.path.is_empty() {
                        slot.path.clear();
                    }
                }
            }
            if image.color != icon_color {
                image.color = icon_color;
            }
        }
    }

    // Weapon stability (`CG_DrawWeapStability`): green steady -> red full spread.
    let mode = memory.cvars.spread_scale;
    let visible = stability_bar_visible(mode, &hud.weapon_name, hud.team == Team::Spectator)
        && hud.health > 0;
    for mut vis in &mut stab_root {
        vis.set_if_neq(visible_if(visible));
    }
    if visible {
        let spread = if hud.feedback.airborne {
            1.0
        } else {
            hud.feedback.aim_spread.clamp(0.0, 1.0)
        };
        let target_transform = stability_bar_transform(spread);
        let stab_color = Color::srgba(spread, 1.0 - spread, 0.0, 0.5);
        for (mut transform, mut bg) in &mut stab_fill {
            if *transform != target_transform {
                *transform = target_transform;
            }
            if bg.0 != stab_color {
                bg.0 = stab_color;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bar_transforms_avoid_node_relayout() {
        let full_hp = health_bar_transform(1.0);
        assert_eq!(full_hp.scale, Vec2::ONE);
        assert_eq!(
            full_hp.translation,
            Val2::new(Val::Percent(0.0), Val::Px(0.0))
        );

        let half_hp = health_bar_transform(0.5);
        assert_eq!(half_hp.scale, Vec2::new(0.5, 1.0));
        assert_eq!(
            half_hp.translation,
            Val2::new(Val::Percent(-25.0), Val::Px(0.0))
        );

        let zero_hp = health_bar_transform(0.0);
        assert_eq!(zero_hp.scale, Vec2::new(0.0, 1.0));
        assert_eq!(
            zero_hp.translation,
            Val2::new(Val::Percent(-50.0), Val::Px(0.0))
        );

        assert_eq!(stability_bar_transform(0.0).scale, Vec2::new(1.0, 0.0));
        assert_eq!(stability_bar_transform(0.4).scale, Vec2::new(1.0, 0.4));
        assert_eq!(stability_bar_transform(1.5).scale, Vec2::ONE);
    }
}
