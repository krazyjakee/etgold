//! Native `bevy_ui` HUD entity hierarchy spawning and virtual-screen layout positioning.

use bevy::prelude::*;
use bevy::ui_render::prelude::MaterialNode;
use bevy::window::PrimaryWindow;

use crate::ui::hud_layout::HudComponentTag;
use crate::ui::state::HudViewModel;
use crate::ui::theme::{self, HUD_BG, HUD_BORDER};
use crate::ui::vfs_assets::{VfsFallback, vfs_image_bundle};
use crate::ui::virtual_screen::{VRect, VirtualScreen, et_textscale_to_virtual_px};

use super::{
    CrosshairArm, HudAnchor, HudBarRole, HudBitmapLabel, HudBitmapTwin, HudChatLogContainer,
    HudCrosshairArm, HudCrosshairDot, HudCrosshairRoot, HudCrosshairSdf, HudDynamicIcon, HudFontPx,
    HudHeadPortraitImage, HudHitmarker, HudPanelRole, HudPortraitClassFallback, HudPortraitFrame,
    HudRoot, HudSized, HudTextRole, HudViewport, HudVitalsGroup, TS_CHAT, TS_HUD, TS_POPUP,
    TS_SMALL, layout,
};

pub(super) fn shadow() -> TextShadow {
    TextShadow {
        offset: Vec2::splat(1.0),
        color: Color::srgba(0.0, 0.0, 0.0, 0.8),
    }
}

/// Text bundle sized in virtual units (`textscale`) with an ET-style drop shadow.
fn hud_text(
    text: impl Into<String>,
    textscale: f32,
    color: Color,
    justify: Justify,
) -> impl Bundle {
    let px = et_textscale_to_virtual_px(textscale);
    (
        Text::new(text),
        TextFont::from_font_size(FontSize::Px(px)),
        HudFontPx(px),
        TextColor(color),
        TextLayout::justify(justify),
        shadow(),
        Node {
            width: Val::Percent(100.0),
            ..default()
        },
    )
}

/// Absolutely positioned node anchored to a virtual rectangle.
fn anchored(rect: VRect) -> (HudAnchor, Node) {
    (
        HudAnchor::auto(rect),
        Node {
            position_type: PositionType::Absolute,
            ..default()
        },
    )
}

/// Absolutely positioned node authored at `rect` inside HUD component `name`
/// ([`crate::ui::hud_layout`] moves / hides it with the active HUD profile).
fn component(name: &'static str, rect: VRect) -> (HudComponentTag, HudAnchor, Node) {
    let (anchor, node) = anchored(rect);
    (HudComponentTag::new(name, rect), anchor, node)
}

/// Node filling its parent (overlay layers inside an anchored box).
fn fill_parent() -> Node {
    Node {
        position_type: PositionType::Absolute,
        left: Val::Px(0.0),
        top: Val::Px(0.0),
        width: Val::Percent(100.0),
        height: Val::Percent(100.0),
        ..default()
    }
}

/// Spawns the complete native `bevy_ui` HUD tree at startup (initially hidden until `InGame`).
pub fn spawn_hud_system(mut commands: Commands) {
    commands
        .spawn((
            HudRoot,
            Node {
                position_type: PositionType::Absolute,
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                ..default()
            },
            Visibility::Hidden,
            GlobalZIndex(10),
        ))
        .with_children(|root| {
            spawn_timers(root);
            spawn_feeds_and_messages(root);
            spawn_crosshair_and_center_print(root);
            // Own vitals, hidden while free-fly spectating (#57).
            root.spawn((HudVitalsGroup, fill_parent(), Visibility::Inherited))
                .with_children(|vitals| {
                    spawn_bottom_left_vitals(vitals);
                    spawn_bottom_right_weapon(vitals);
                });
        });
}

/// Vertical `CG_FilledBar` (`BAR_LEFT | BAR_VERT | BAR_BG | BAR_DECOR | BAR_ICON`).
fn spawn_vertical_bar(
    root: &mut ChildSpawnerCommands<'_>,
    name: &'static str,
    rect: VRect,
    role: HudBarRole,
    icon: &'static str,
    icon_rect: VRect,
) {
    root.spawn((component(name, rect), BackgroundColor(HUD_BG)))
        .with_children(|bar| {
            bar.spawn((
                role,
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
            // Stock `sprintbar` decoration frame; procedural border when missing.
            bar.spawn((fill_parent(), vfs_image_bundle("ui/assets/hudsprint")));
            bar.spawn((
                Node {
                    border: UiRect::all(Val::Px(1.0)),
                    ..fill_parent()
                },
                BorderColor::all(HUD_BORDER),
                VfsFallback::new("ui/assets/hudsprint"),
            ));
        });
    root.spawn((component(name, icon_rect), vfs_image_bundle(icon)));
}

fn spawn_bottom_left_vitals(root: &mut ChildSpawnerCommands<'_>) {
    spawn_vertical_bar(
        root,
        "staminabar",
        layout::STAMINA_BAR,
        HudBarRole::Stamina,
        "gfx/hud/ic_stamina",
        layout::bar_icon(layout::STAMINA_BAR),
    );
    spawn_vertical_bar(
        root,
        "healthbar",
        layout::HEALTH_BAR,
        HudBarRole::Health,
        "gfx/hud/ic_health",
        layout::bar_icon(layout::HEALTH_BAR),
    );

    // 3D character head portrait (`hudhead`, #317) with 2D `ic_<class>` fallback when headless /
    // spectating / before VFS mounts, plus the top-right rank insignia.
    root.spawn((
        HudComponentTag::new("hudhead", layout::PORTRAIT),
        HudAnchor::auto(layout::PORTRAIT),
        Node {
            position_type: PositionType::Absolute,
            border: UiRect::all(Val::Px(1.0)),
            ..default()
        },
        HudPortraitFrame,
        BackgroundColor(HUD_BG),
        BorderColor::all(HUD_BORDER),
    ))
    .with_children(|frame| {
        frame
            .spawn((fill_parent(), HudPortraitClassFallback))
            .with_children(|fallback_box| {
                fallback_box.spawn((
                    Node {
                        position_type: PositionType::Absolute,
                        left: Val::Percent(0.0),
                        top: Val::Percent(11.25),
                        width: Val::Percent(100.0),
                        height: Val::Percent(77.5),
                        ..default()
                    },
                    HudDynamicIcon::Class,
                    vfs_image_bundle(""),
                ));
                fallback_box
                    .spawn((
                        Node {
                            justify_content: JustifyContent::Center,
                            align_items: AlignItems::Center,
                            ..fill_parent()
                        },
                        HudDynamicIcon::Class,
                        VfsFallback::new(""),
                    ))
                    .with_children(|fb| {
                        fb.spawn((
                            HudTextRole::ClassBadge,
                            hud_text("", TS_HUD, theme::TEXT_PARCHMENT, Justify::Center),
                        ));
                    });
            });
        // 3D rendered character face (`CG_DrawHead`, driven by `ui::hud_head`).
        frame.spawn((
            fill_parent(),
            HudHeadPortraitImage,
            ImageNode::default(),
            Visibility::Hidden,
        ));
        // Rank insignia badge (the `statsdisplay` slot holds the skill columns).
        frame.spawn((
            Node {
                position_type: PositionType::Absolute,
                right: Val::Percent(2.0),
                top: Val::Percent(2.0),
                width: Val::Percent(25.0),
                height: Val::Percent(19.375),
                ..default()
            },
            HudDynamicIcon::Rank,
            vfs_image_bundle(""),
        ));
    });

    spawn_readout(
        root,
        "healthtext",
        layout::HEALTH_TEXT,
        HudTextRole::Health,
        TS_HUD,
        Justify::Center,
    );
    spawn_readout(
        root,
        "xptext",
        layout::XP_TEXT,
        HudTextRole::Xp,
        TS_HUD,
        Justify::Center,
    );

    // `statsdisplay` draws the three skill columns ([`crate::ui::hud_extras`]).
}

/// Readout box with a TTF [`Text`] twin and a VFS glyph-font [`HudBitmapLabel`].
fn spawn_readout(
    root: &mut ChildSpawnerCommands<'_>,
    name: &'static str,
    rect: VRect,
    role: HudTextRole,
    textscale: f32,
    align: Justify,
) {
    root.spawn((
        HudComponentTag::new(name, rect),
        HudAnchor::auto(rect),
        Node {
            position_type: PositionType::Absolute,
            align_items: AlignItems::Center,
            ..default()
        },
    ))
    .with_children(|bx| {
        bx.spawn((
            role,
            HudBitmapTwin,
            hud_text("", textscale, theme::TEXT_PARCHMENT, align),
        ));
        bx.spawn((
            HudBitmapLabel {
                role,
                text: String::new(),
                textscale,
                align,
                box_size: Vec2::new(rect.w, rect.h),
                color: Color::WHITE,
            },
            fill_parent(),
            Visibility::Hidden,
        ));
    });
}

fn spawn_bottom_right_weapon(root: &mut ChildSpawnerCommands<'_>) {
    // `weaponheatbar` (horizontal, behind the icon) + `weaponicon`.
    root.spawn((
        component("weaponheatbar", layout::WEAPON_ICON),
        HudPanelRole::Overheat,
        BackgroundColor(HUD_BG),
        Visibility::Hidden,
    ))
    .with_children(|heat| {
        heat.spawn((
            HudBarRole::Overheat,
            Node {
                position_type: PositionType::Absolute,
                left: Val::Px(0.0),
                top: Val::Px(0.0),
                width: Val::Percent(0.0),
                height: Val::Percent(100.0),
                ..default()
            },
            BackgroundColor(Color::srgba(1.0, 1.0, 0.0, 0.3)),
        ));
    });
    root.spawn((
        HudComponentTag::new("weaponicon", layout::WEAPON_ICON),
        HudAnchor::auto(layout::WEAPON_ICON),
        Node {
            position_type: PositionType::Absolute,
            justify_content: JustifyContent::FlexEnd,
            align_items: AlignItems::Center,
            ..default()
        },
    ))
    .with_children(|slot| {
        slot.spawn((
            Node {
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                ..default()
            },
            HudDynamicIcon::Weapon,
            vfs_image_bundle(""),
        ));
    });
    root.spawn((
        HudComponentTag::new("weaponicon", layout::WEAPON_ICON),
        HudAnchor::auto(layout::WEAPON_ICON),
        Node {
            position_type: PositionType::Absolute,
            align_items: AlignItems::Center,
            ..default()
        },
        HudDynamicIcon::Weapon,
        VfsFallback::new(""),
    ))
    .with_children(|fb| {
        fb.spawn((
            HudTextRole::Weapon,
            hud_text("", TS_SMALL, theme::ACCENT_GOLD, Justify::Right),
        ));
    });

    spawn_readout(
        root,
        "weaponammo",
        layout::AMMO_TEXT,
        HudTextRole::Ammo,
        TS_HUD,
        Justify::Right,
    );

    // `weaponchargebar` + half-width `ic_power`.
    let icon = layout::bar_icon(layout::CHARGE_BAR);
    spawn_vertical_bar(
        root,
        "weaponchargebar",
        layout::CHARGE_BAR,
        HudBarRole::Charge,
        "gfx/hud/ic_power",
        VRect::new(icon.x + icon.w * 0.25, icon.y, icon.w * 0.5, icon.h),
    );
}

fn spawn_timers(root: &mut ChildSpawnerCommands<'_>) {
    // `roundtimer`: reinforcement (team colour) + round clock.
    root.spawn((
        HudComponentTag::new("roundtimer", layout::ROUND_TIMER),
        HudAnchor::top_right(layout::ROUND_TIMER),
        Node {
            position_type: PositionType::Absolute,
            border: UiRect::all(Val::Px(1.0)),
            align_items: AlignItems::Center,
            ..default()
        },
        BackgroundColor(HUD_BG),
        BorderColor::all(HUD_BORDER),
    ))
    .with_children(|timer| {
        timer
            .spawn((
                HudBitmapTwin,
                Node {
                    width: Val::Percent(100.0),
                    justify_content: JustifyContent::Center,
                    column_gap: Val::Px(6.0),
                    ..default()
                },
            ))
            .with_children(|row| {
                row.spawn((
                    HudTextRole::Reinforce,
                    hud_text("", TS_SMALL, theme::ACCENT_ALLIES, Justify::Right),
                ));
                row.spawn((
                    HudTextRole::Timer,
                    hud_text("", TS_SMALL, theme::TEXT_PARCHMENT, Justify::Left),
                ));
            });
        let r = layout::ROUND_TIMER;
        timer.spawn((
            HudBitmapLabel {
                role: HudTextRole::Timer,
                text: String::new(),
                textscale: TS_SMALL,
                align: Justify::Center,
                box_size: Vec2::new(r.w, r.h),
                color: Color::WHITE,
            },
            fill_parent(),
            Visibility::Hidden,
        ));
    });
}

fn spawn_feeds_and_messages(root: &mut ChildSpawnerCommands<'_>) {
    // `chat`.
    root.spawn((
        HudChatLogContainer,
        HudComponentTag::new("chat", layout::CHAT),
        HudAnchor::auto(layout::CHAT),
        Node {
            position_type: PositionType::Absolute,
            flex_direction: FlexDirection::Column,
            justify_content: JustifyContent::FlexEnd,
            ..default()
        },
    ));

    // `messagemode` input line.
    root.spawn((
        HudPanelRole::ChatInput,
        HudComponentTag::new("chat", layout::CHAT_INPUT),
        HudAnchor::auto(layout::CHAT_INPUT),
        Node {
            position_type: PositionType::Absolute,
            border: UiRect::all(Val::Px(1.0)),
            align_items: AlignItems::Center,
            padding: UiRect::horizontal(Val::Px(4.0)),
            ..default()
        },
        BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.6)),
        BorderColor::all(theme::ACCENT_GOLD),
        Visibility::Hidden,
    ))
    .with_children(|input| {
        input.spawn((
            HudTextRole::ChatInput,
            hud_text("", TS_CHAT, theme::TEXT_PARCHMENT, Justify::Left),
        ));
    });

    // `votetext` (yellow, no panel in stock ET).
    root.spawn((
        HudPanelRole::Vote,
        component("votetext", layout::VOTE),
        Visibility::Hidden,
    ))
    .with_children(|vote| {
        vote.spawn((
            HudTextRole::Vote,
            hud_text("", TS_POPUP, Color::srgb(1.0, 1.0, 0.0), Justify::Left),
        ));
    });
}

fn spawn_crosshair_and_center_print(root: &mut ChildSpawnerCommands<'_>) {
    // Stock `cg_drawCrosshair` shader + `_alt` layer (hidden when missing / disabled).
    root.spawn((
        anchored(layout::CROSSHAIR),
        HudDynamicIcon::Crosshair,
        vfs_image_bundle(""),
    ));
    root.spawn((
        anchored(layout::CROSSHAIR),
        HudDynamicIcon::CrosshairAlt,
        vfs_image_bundle(""),
    ));

    // Procedural crosshair container (screen centre).
    root.spawn((HudCrosshairRoot, component("crosshair", layout::CENTER)))
        .with_children(|ch| {
            ch.spawn((
                HudCrosshairSdf,
                MaterialNode::<crate::ui::crosshair::CrosshairMaterial>::default(),
                Node {
                    position_type: PositionType::Absolute,
                    left: Val::Px(-32.0),
                    top: Val::Px(-32.0),
                    width: Val::Px(64.0),
                    height: Val::Px(64.0),
                    ..default()
                },
                Visibility::Hidden,
            ));

            for arm in [
                CrosshairArm::Top,
                CrosshairArm::Bottom,
                CrosshairArm::Left,
                CrosshairArm::Right,
            ] {
                ch.spawn((
                    HudCrosshairArm(arm),
                    Node {
                        position_type: PositionType::Absolute,
                        width: Val::Px(2.0),
                        height: Val::Px(10.0),
                        ..default()
                    },
                    BackgroundColor(theme::ACCENT_GOLD),
                    BorderColor::all(Color::NONE),
                ));
            }

            ch.spawn((
                HudCrosshairDot,
                Node {
                    position_type: PositionType::Absolute,
                    left: Val::Px(-1.5),
                    top: Val::Px(-1.5),
                    width: Val::Px(3.0),
                    height: Val::Px(3.0),
                    ..default()
                },
                BackgroundColor(theme::ACCENT_GOLD),
                BorderColor::all(Color::NONE),
            ));

            ch.spawn((
                HudHitmarker,
                Node {
                    position_type: PositionType::Absolute,
                    left: Val::Px(-13.0),
                    top: Val::Px(-13.0),
                    width: Val::Px(26.0),
                    height: Val::Px(26.0),
                    ..default()
                },
                ImageNode {
                    color: Color::NONE,
                    image_mode: NodeImageMode::Stretch,
                    ..default()
                },
                Visibility::Hidden,
            ));
        });

    // `centerprint` (shadowed text, no panel in stock ET).
    root.spawn((
        HudPanelRole::CenterPrint,
        HudComponentTag::new("centerprint", layout::CENTER_PRINT),
        HudAnchor::auto(layout::CENTER_PRINT),
        Node {
            position_type: PositionType::Absolute,
            align_items: AlignItems::Center,
            ..default()
        },
        Visibility::Hidden,
    ))
    .with_children(|cp| {
        cp.spawn((
            HudTextRole::CenterPrint,
            hud_text("", TS_POPUP * 1.2, theme::ACCENT_GOLD, Justify::Center),
        ));
    });
}

/// Maps every [`HudAnchor`] / [`HudFontPx`] / [`HudSized`] from virtual to window units when the
/// window size, `cg_hudScale`, or the set of HUD nodes changes.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn layout_hud_system(
    windows: Query<&Window, With<PrimaryWindow>>,
    hud: Res<HudViewModel>,
    ui_scale: Res<UiScale>,
    mut viewport: ResMut<HudViewport>,
    mut anchors: Query<(Ref<HudAnchor>, &mut Node), Without<HudSized>>,
    mut sized: Query<(Ref<HudSized>, &mut Node), Without<HudAnchor>>,
    mut fonts: Query<(Ref<HudFontPx>, &mut TextFont)>,
) {
    let Ok(window) = windows.single() else {
        return;
    };
    let vs = VirtualScreen::new(window.width(), window.height(), hud.hud_scale);
    let all = viewport.0 != vs || ui_scale.is_changed();
    if viewport.0 != vs {
        viewport.0 = vs;
    }
    let inv = 1.0 / ui_scale.0.max(0.01);

    for (anchor, mut node) in &mut anchors {
        if !all && !anchor.is_changed() {
            continue;
        }
        let r = vs.to_screen(anchor.rect, anchor.h, anchor.v);
        node.left = Val::Px(r.x * inv);
        node.top = Val::Px(r.y * inv);
        node.width = Val::Px(r.w * inv);
        node.height = Val::Px(r.h * inv);
    }
    for (size, mut node) in &mut sized {
        if !all && !size.is_changed() {
            continue;
        }
        node.width = Val::Px(vs.px(size.w) * inv);
        node.height = Val::Px(vs.px(size.h) * inv);
    }
    for (px, mut font) in &mut fonts {
        if !all && !px.is_changed() {
            continue;
        }
        font.font_size = FontSize::Px((vs.px(px.0) * inv).max(1.0));
    }
}
