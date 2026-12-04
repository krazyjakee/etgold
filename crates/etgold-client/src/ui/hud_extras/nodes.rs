//! `bevy_ui` nodes of the extra HUD components and their per-frame updates.

use std::sync::Arc;

use bevy::prelude::*;
use etgold_cvar::{EtColor, parse_color_spans};

use crate::input::KeyBindTable;
use crate::render::MapVfsResource;
use crate::ui::crosshair::fade_alpha;
use crate::ui::hud::{HudAnchor, HudVitalsGroup, layout, rgba, spawn_quake_text, visible_if};
use crate::ui::hud_layout::{HudComponentTag, HudLayout};
use crate::ui::state::{CvarStore, UiScreen};
use crate::ui::theme;
use crate::ui::vfs_assets::{UiVfsImages, VfsImageSlot, ensure_ui_image, vfs_image_bundle};
use crate::ui::virtual_screen::{VRect, et_textscale_to_virtual_px};

use super::live::{HudExtrasState, artillery_hint_text};
use super::skills::SkillBlock;
use super::{
    BannerPrint, MORTAR_TARGET, MORTAR_TARGET_ARROW, SKILL_BLOCKS, SKILL_PICS, SKILL_STAR,
};

/// Stock `clipbar` rectangle.
const CLIP_BAR_RECT: VRect = VRect::new(610.0, 388.0, 12.0, 72.0);

/// Text components of this module.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtraText {
    /// `banner`.
    Banner,
    /// `ranktext`.
    Rank,
    /// `cursorhintstext`.
    CursorHint,
    /// `sprinttext`.
    Sprint,
    /// `breathtext`.
    Breath,
    /// `weaponchargetext`.
    WeaponCharge,
    /// `artilleryhint` (ETGold): Field Ops binocular "fire for effect" prompt.
    ArtilleryHint,
}

impl ExtraText {
    const ALL: [Self; 7] = [
        Self::Banner,
        Self::Rank,
        Self::CursorHint,
        Self::Sprint,
        Self::Breath,
        Self::WeaponCharge,
        Self::ArtilleryHint,
    ];

    /// HUD component name.
    #[must_use]
    pub const fn component(self) -> &'static str {
        match self {
            Self::Banner => "banner",
            Self::Rank => "ranktext",
            Self::CursorHint => "cursorhintstext",
            Self::Sprint => "sprinttext",
            Self::Breath => "breathtext",
            Self::WeaponCharge => "weaponchargetext",
            Self::ArtilleryHint => "artilleryhint",
        }
    }

    /// Stock rectangle (`CG_setDefaultHudValues`).
    #[must_use]
    pub const fn rect(self) -> VRect {
        match self {
            Self::Banner => VRect::new(109.0, 20.0, 422.0, 24.0),
            Self::Rank => VRect::new(167.0, 465.0, 57.0, 14.0),
            Self::CursorHint => VRect::new(344.0, 294.0, 57.0, 14.0),
            Self::Sprint | Self::Breath => VRect::new(20.0, 384.0, 57.0, 14.0),
            Self::WeaponCharge => VRect::new(624.0, 384.0, 57.0, 14.0),
            // Below the binocular lenses, above the weapon / ammo row.
            Self::ArtilleryHint => VRect::new(170.0, 352.0, 300.0, 30.0),
        }
    }

    const fn textscale(self) -> f32 {
        match self {
            Self::Banner => 0.23,
            Self::CursorHint | Self::ArtilleryHint => 0.25,
            _ => 0.19,
        }
    }
}

#[derive(Component, Default)]
pub(super) struct ExtraTextCache(String, u8);

#[derive(Component)]
pub(super) struct SkillsRoot;
#[derive(Component, Clone, Copy)]
pub(super) struct SkillBlockNode {
    column: usize,
    level: usize,
}
#[derive(Component, Clone, Copy)]
pub(super) struct SkillStarNode {
    column: usize,
    level: usize,
}
#[derive(Component, Clone, Copy)]
pub(super) struct SkillIconNode(usize);
#[derive(Component)]
pub(super) struct ChargeNeedle;
#[derive(Component)]
pub(super) struct ClipBarRoot;
#[derive(Component)]
pub(super) struct ClipBarFill;

pub(super) fn pct(v: f32) -> Val {
    Val::Percent(v * 100.0)
}

pub(super) fn spawn_hud_extras_system(
    mut commands: Commands,
    vitals: Query<Entity, With<HudVitalsGroup>>,
    root: Query<Entity, With<crate::ui::hud::HudRoot>>,
) {
    let Ok(root) = root.single() else {
        return;
    };
    let vitals = vitals.single().unwrap_or(root);
    commands.entity(root).with_children(|hud| {
        for kind in ExtraText::ALL {
            hud.spawn((
                kind,
                ExtraTextCache::default(),
                HudComponentTag::placement_only(kind.component(), kind.rect()),
                HudAnchor::auto(kind.rect()),
                Node {
                    position_type: PositionType::Absolute,
                    flex_direction: FlexDirection::Column,
                    justify_content: JustifyContent::Center,
                    align_items: if kind == ExtraText::CursorHint {
                        AlignItems::Start
                    } else {
                        AlignItems::Center
                    },
                    display: Display::None,
                    ..default()
                },
            ));
        }
    });
    commands.entity(vitals).with_children(|v| {
        // `statsdisplay`: three `CG_DrawSkillBar` columns + skill icons.
        let r = layout::STATS;
        let col_w = ((r.w - 3.0) / 3.0).floor();
        let bars_h = r.h - col_w;
        let block_h = (bars_h - 4.0) / SKILL_BLOCKS as f32;
        v.spawn((
            SkillsRoot,
            HudComponentTag::placement_only("statsdisplay", r),
            HudAnchor::auto(r),
            Node {
                position_type: PositionType::Absolute,
                display: Display::None,
                ..default()
            },
        ))
        .with_children(|cols| {
            for column in 0..3 {
                let x = column as f32 * (col_w + 1.0);
                for level in 0..SKILL_BLOCKS {
                    let y = bars_h - (level as f32 + 1.0) * block_h - level as f32;
                    cols.spawn((
                        SkillBlockNode { column, level },
                        Node {
                            position_type: PositionType::Absolute,
                            left: pct(x / r.w),
                            top: pct(y / r.h),
                            width: pct(col_w / r.w),
                            height: pct(block_h / r.h),
                            border: UiRect::all(Val::Px(1.0)),
                            ..default()
                        },
                        BackgroundColor(rgba(SkillBlock::Empty.color())),
                        BorderColor::all(Color::BLACK),
                    ))
                    .with_children(|b| {
                        b.spawn((
                            SkillStarNode { column, level },
                            Node {
                                position_type: PositionType::Absolute,
                                width: Val::Percent(100.0),
                                height: Val::Percent(100.0),
                                ..default()
                            },
                            ImageNode {
                                color: Color::WHITE,
                                image_mode: NodeImageMode::Stretch,
                                ..default()
                            },
                            Visibility::Hidden,
                        ));
                    });
                }
                cols.spawn((
                    SkillIconNode(column),
                    Node {
                        position_type: PositionType::Absolute,
                        left: pct(x / r.w),
                        top: pct(bars_h / r.h),
                        width: pct(col_w / r.w),
                        height: pct(col_w / r.h),
                        ..default()
                    },
                    vfs_image_bundle(""),
                ));
            }
        });
        // `BAR_NEEDLE` of the charge bar: the current ability's cost.
        v.spawn((
            HudComponentTag::new("weaponchargebar", layout::CHARGE_BAR),
            HudAnchor::auto(layout::CHARGE_BAR),
            Node {
                position_type: PositionType::Absolute,
                ..default()
            },
        ))
        .with_children(|bar| {
            bar.spawn((
                ChargeNeedle,
                Node {
                    position_type: PositionType::Absolute,
                    left: Val::Px(0.0),
                    width: Val::Percent(100.0),
                    height: Val::Px(1.0),
                    bottom: Val::Percent(0.0),
                    ..default()
                },
                BackgroundColor(Color::srgba(1.0, 1.0, 1.0, 0.75)),
                Visibility::Hidden,
            ));
        });
        // `clipbar` (hidden in the stock HUD).
        v.spawn((
            ClipBarRoot,
            HudComponentTag::placement_only("clipbar", CLIP_BAR_RECT),
            HudAnchor::auto(CLIP_BAR_RECT),
            Node {
                position_type: PositionType::Absolute,
                display: Display::None,
                ..default()
            },
            BackgroundColor(Color::srgba(0.16, 0.2, 0.17, 0.5)),
        ))
        .with_children(|bar| {
            bar.spawn((
                ClipBarFill,
                Node {
                    position_type: PositionType::Absolute,
                    left: Val::Px(0.0),
                    bottom: Val::Px(0.0),
                    width: Val::Percent(100.0),
                    height: Val::Percent(0.0),
                    ..default()
                },
                BackgroundColor(Color::srgba(1.0, 1.0, 1.0, 0.75)),
            ));
        });
    });
}

/// Loads the skill / mortar art not in the stock UI image list.
pub(super) fn load_hud_extras_images_system(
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
    for path in SKILL_PICS
        .iter()
        .copied()
        .chain([SKILL_STAR, MORTAR_TARGET, MORTAR_TARGET_ARROW])
    {
        let _ = ensure_ui_image(&vfs, path, &mut images, &mut ui_images);
    }
}

pub(super) fn display(on: bool) -> Display {
    if on { Display::Flex } else { Display::None }
}

/// Skill columns, charge needle and clip bar.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
pub(super) fn update_hud_extras_nodes_system(
    screen: Option<Res<State<UiScreen>>>,
    state: Res<HudExtrasState>,
    layout: Res<HudLayout>,
    ui_images: Res<UiVfsImages>,
    mut root: Query<&mut Node, (With<SkillsRoot>, Without<ClipBarRoot>)>,
    mut blocks: Query<(&SkillBlockNode, &mut BackgroundColor), Without<ClipBarFill>>,
    mut stars: Query<(&SkillStarNode, &mut ImageNode, &mut Visibility), Without<ChargeNeedle>>,
    mut icons: Query<(&SkillIconNode, &mut VfsImageSlot)>,
    mut needle: Query<
        (&mut Node, &mut Visibility),
        (
            With<ChargeNeedle>,
            Without<SkillsRoot>,
            Without<ClipBarRoot>,
            Without<ClipBarFill>,
        ),
    >,
    mut clip_root: Query<
        &mut Node,
        (
            With<ClipBarRoot>,
            Without<SkillsRoot>,
            Without<ClipBarFill>,
            Without<ChargeNeedle>,
        ),
    >,
    mut clip_fill: Query<
        (&mut Node, &mut BackgroundColor),
        (
            With<ClipBarFill>,
            Without<SkillsRoot>,
            Without<ClipBarRoot>,
            Without<ChargeNeedle>,
            Without<SkillBlockNode>,
        ),
    >,
) {
    if screen.is_some_and(|s| *s.get() != UiScreen::InGame) {
        return;
    }
    if !state.is_changed() && !layout.is_changed() && !ui_images.is_changed() {
        return;
    }
    let skills = state.skills.filter(|_| state.player_hud);
    let show_skills = skills.is_some() && layout.draws("statsdisplay");
    for mut node in &mut root {
        let d = display(show_skills);
        if node.display != d {
            node.display = d;
        }
    }
    if let Some(cols) = skills {
        for (b, mut bg) in &mut blocks {
            let c = rgba(cols[b.column].blocks[b.level].color());
            if bg.0 != c {
                bg.0 = c;
            }
        }
        let star = ui_images.get(SKILL_STAR);
        for (s, mut img, mut vis) in &mut stars {
            let earned = cols[s.column].blocks[s.level] == SkillBlock::Earned;
            match star.filter(|_| earned) {
                Some(art) => {
                    if img.image != art.handle {
                        img.image = art.handle.clone();
                    }
                    // `trap_R_DrawStretchPic(..., 0, 0, 1, 0.5, limboStar_roll)`.
                    let rect = Some(Rect::new(
                        0.0,
                        0.0,
                        art.size.x as f32,
                        art.size.y as f32 * 0.5,
                    ));
                    if img.rect != rect {
                        img.rect = rect;
                    }
                    vis.set_if_neq(Visibility::Inherited);
                }
                None => {
                    vis.set_if_neq(Visibility::Hidden);
                }
            }
        }
        for (i, mut slot) in &mut icons {
            let path = SKILL_PICS[cols[i.0].skill];
            if slot.path != path {
                path.clone_into(&mut slot.path);
            }
        }
    }

    let bar = state.charge;
    for (mut node, mut vis) in &mut needle {
        let on = state.player_hud && bar.needle > 0.0 && bar.needle < 1.0;
        vis.set_if_neq(visible_if(on));
        let b = pct(bar.needle.clamp(0.0, 1.0));
        if node.bottom != b {
            node.bottom = b;
        }
    }

    let clip = state.clip_fraction.filter(|_| state.player_hud);
    let show_clip = clip.is_some() && layout.draws("clipbar");
    for mut node in &mut clip_root {
        let d = display(show_clip);
        if node.display != d {
            node.display = d;
        }
    }
    if let Some(frac) = clip {
        for (mut node, mut bg) in &mut clip_fill {
            let h = pct(frac);
            if node.height != h {
                node.height = h;
            }
            // `BAR_LERP_COLOR` from `colorSecondary` (`1 0 0 .25`) to `colorMain`.
            let c = Color::srgba(1.0, frac, frac, 0.25 + 0.5 * frac);
            if bg.0 != c {
                bg.0 = c;
            }
        }
    }
}

/// Updates existing Quake-coloured text lines and spans in place (including fade alpha),
/// returning `false` when the line/span structure changed so the caller can fall back to respawn.
#[allow(clippy::type_complexity)]
fn try_update_quake_lines_in_place(
    root: Entity,
    text: &str,
    alpha: f32,
    children_q: &Query<&Children>,
    line_styles_q: &mut Query<(&mut TextColor, &mut TextShadow), Without<TextSpan>>,
    spans_q: &mut Query<(&mut TextSpan, &mut TextColor), Without<TextShadow>>,
) -> bool {
    if text.is_empty() {
        return false;
    }
    let Ok(line_children) = children_q.get(root) else {
        return false;
    };
    let line_entities: &[Entity] = line_children;
    if text.split('\n').count() != line_entities.len() {
        return false;
    }
    let a = alpha.clamp(0.0, 1.0);
    let line_color = theme::TEXT_PARCHMENT.with_alpha(a);
    let shadow_color = Color::srgba(0.0, 0.0, 0.0, 0.8 * a);
    for (line, &line_ent) in text.split('\n').zip(line_entities) {
        let Ok(span_children) = children_q.get(line_ent) else {
            return false;
        };
        let span_entities: &[Entity] = span_children;
        let parsed = parse_color_spans(line);
        if span_entities.len() != parsed.len()
            || !line_styles_q.contains(line_ent)
            || !span_entities.iter().all(|e| spans_q.contains(*e))
        {
            return false;
        }
        if let Ok((mut root_color, mut shadow)) = line_styles_q.get_mut(line_ent) {
            if root_color.0 != line_color {
                root_color.0 = line_color;
            }
            if shadow.color != shadow_color {
                shadow.color = shadow_color;
            }
        }
        for (&span_ent, span) in span_entities.iter().zip(parsed) {
            if let Ok((mut text_span, mut text_color)) = spans_q.get_mut(span_ent) {
                if text_span.0 != span.text {
                    text_span.0 = span.text;
                }
                let base = if span.color == EtColor::WHITE {
                    theme::TEXT_PARCHMENT
                } else {
                    theme::et_color_to_bevy(span.color)
                };
                let color = base.with_alpha(base.alpha() * a);
                if text_color.0 != color {
                    text_color.0 = color;
                }
            }
        }
    }
    true
}

/// Text components (`banner`, `ranktext`, `cursorhintstext`, `sprinttext`, `breathtext`,
/// `weaponchargetext`).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub(super) fn update_extra_texts_system(
    mut commands: Commands,
    time: Res<Time>,
    screen: Option<Res<State<UiScreen>>>,
    state: Res<HudExtrasState>,
    layout: Res<HudLayout>,
    cvars: Res<CvarStore>,
    binds: Option<Res<KeyBindTable>>,
    mut banner: ResMut<BannerPrint>,
    mut banner_cvar: Local<(Option<u64>, f64)>,
    mut texts: Query<(Entity, &ExtraText, &mut ExtraTextCache, &mut Node)>,
    children_q: Query<&Children>,
    mut line_styles_q: Query<(&mut TextColor, &mut TextShadow), Without<TextSpan>>,
    mut spans_q: Query<(&mut TextSpan, &mut TextColor), Without<TextShadow>>,
) {
    if screen.is_some_and(|s| *s.get() != UiScreen::InGame) {
        return;
    }
    let binds_changed = binds.as_ref().is_some_and(Res::is_changed);
    if banner.start_ms.is_none() && !state.is_changed() && !layout.is_changed() && !binds_changed {
        return;
    }
    let artillery_text = state
        .artillery_hint
        .map(|h| artillery_hint_text(h, binds.as_deref()))
        .unwrap_or_default();
    let now = time.elapsed_secs_f64() * 1000.0;
    let cvar_gen = cvars.0.generation();
    if banner_cvar.0 != Some(cvar_gen) {
        banner_cvar.0 = Some(cvar_gen);
        banner_cvar.1 = f64::from(cvars.0.get_i32("cg_bannerTime").unwrap_or(10_000));
    }
    let banner_ms = banner_cvar.1;
    let banner_alpha = banner
        .start_ms
        .and_then(|start| fade_alpha(now - start, banner_ms));
    if banner.start_ms.is_some() && banner_alpha.is_none() {
        banner.start_ms = None;
    }
    for (entity, kind, mut cache, mut node) in &mut texts {
        let (text, alpha): (&str, f32) = match kind {
            ExtraText::Banner => match banner_alpha {
                Some(a) => (banner.text.as_str(), a),
                None => ("", 1.0),
            },
            _ if !state.player_hud => ("", 1.0),
            ExtraText::Rank => (state.rank_text.as_str(), 1.0),
            ExtraText::CursorHint => (state.hint_text.as_str(), 1.0),
            ExtraText::Sprint => (state.sprint_text.as_str(), 1.0),
            ExtraText::Breath => (state.breath_text.as_str(), 1.0),
            ExtraText::WeaponCharge => (state.charge_text.as_str(), 1.0),
            ExtraText::ArtilleryHint => (artillery_text.as_str(), 1.0),
        };
        let shown = !text.is_empty() && layout.draws(kind.component());
        let d = display(shown);
        if node.display != d {
            node.display = d;
        }
        let text = if shown { text } else { "" };
        // Alpha quantized to 16 steps: fade updates happen in place without entity churn.
        let alpha_step = (alpha.clamp(0.0, 1.0) * 15.0).round() as u8;
        if cache.0 == text && cache.1 == alpha_step {
            continue;
        }
        text.clone_into(&mut cache.0);
        cache.1 = alpha_step;
        let a = f32::from(alpha_step) / 15.0;
        if try_update_quake_lines_in_place(
            entity,
            text,
            a,
            &children_q,
            &mut line_styles_q,
            &mut spans_q,
        ) {
            continue;
        }
        if children_q.get(entity).is_ok() {
            commands.entity(entity).despawn_related::<Children>();
        }
        if text.is_empty() {
            continue;
        }
        let px = et_textscale_to_virtual_px(kind.textscale());
        commands.entity(entity).with_children(|p| {
            for line in text.split('\n') {
                spawn_quake_text(p, line, px, a);
            }
        });
    }
}
