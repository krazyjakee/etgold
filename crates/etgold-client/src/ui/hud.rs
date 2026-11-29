//! Native `bevy_ui` In-Game HUD (Issues #31, #46).
//!
//! Every component is authored at its stock W:ET / ET:Legacy default position in the classic
//! `640x480` virtual space (`CG_setDefaultHudValues`) and mapped to the window by
//! [`VirtualScreen`]: uniform scale (never stretched), with each component anchored to its
//! nearest screen edge so 16:9 / ultrawide keep the classic quadrant layout:
//!
//! * bottom-left: vertical stamina + health bars with `ic_stamina` / `ic_health`, class
//!   portrait with the rank insignia, HP / XP readouts and the `statsdisplay` skill columns
//!   ([`crate::ui::hud_extras`]),
//! * bottom-right: weapon silhouette with overheat gauge, `clip/reserve` ammo, class charge bar,
//! * top-right: round / reinforcement timer under the compass ([`crate::ui::compass`]),
//! * left: vote text and `vsay` menu; centre-bottom chat ([`crate::ui::chat`]),
//! * centre: `cg_drawCrosshair` crosshairs ([`crate::ui::crosshair`]), hitmarker
//!   ([`crate::ui::damage`]), centre-print.
//!
//! Popup messages, timers / readouts and damage feedback live in [`crate::ui::popups`],
//! [`crate::ui::hud_timers`] and [`crate::ui::damage`], parented to [`HudRoot`].
//!
//! Stock art and the `ariblk_27` glyph font are loaded from the user's VFS at runtime
//! ([`crate::ui::vfs_assets`]); missing assets fall back to procedural shapes and the bundled
//! Noto Sans font.

use bevy::input::ButtonState;
use bevy::input::keyboard::{Key, KeyboardInput};
use bevy::prelude::*;
use bevy::ui_render::prelude::MaterialNode;
use bevy::window::PrimaryWindow;
use bevy_egui::{EguiContexts, egui};
use etgold_cvar::{EtColor, parse_color_spans};

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::render::{
    FreeCamController, LoadedMapAssets, RenderSettings, VisualPreset, bevy_to_et_pos,
};
use crate::ui::fonts::{CustomFonts, EtVfsFonts, layout_et_text};
use crate::ui::hud_layout::{HudComponentTag, HudLayout};
use crate::ui::ingame_menu::IngameMenuState;
use crate::ui::state::{
    ChatChannel, ChatSubmitEvent, CvarStore, GraphicsPreset, GraphicsPresetChangedEvent,
    HudViewModel, PlayerClass, Team, UiOverlays, UiScreen,
};
use crate::ui::theme::{
    self, HUD_BG, HUD_BORDER, egui_colors, et_button, et_ingame_frame, et_primary_button,
};
use crate::ui::vfs_assets::{
    UiVfsImages, VfsFallback, VfsImageSlot, class_icon_path, crosshair_path, rank_icon_path,
    vfs_image_bundle, weapon_icon_path,
};
use crate::ui::virtual_screen::{
    HAnchor, VAnchor, VRect, VirtualScreen, et_textscale_to_virtual_px,
};

/// Stock ET:Legacy default HUD component rectangles (`CG_setDefaultHudValues`, 640x480).
pub mod layout {
    use crate::ui::virtual_screen::VRect;

    /// `staminabar`.
    pub const STAMINA_BAR: VRect = VRect::new(4.0, 388.0, 12.0, 72.0);
    /// `healthbar`.
    pub const HEALTH_BAR: VRect = VRect::new(24.0, 388.0, 12.0, 72.0);
    /// `weaponchargebar`.
    pub const CHARGE_BAR: VRect = VRect::new(624.0, 388.0, 12.0, 72.0);
    /// `hudhead` (class/3D head portrait, aligned `388..460` with bars & stats, #318).
    pub const PORTRAIT: VRect = VRect::new(44.0, 388.0, 58.0, 72.0);
    /// `healthtext` (aligned `464..476` with bar icons, #318).
    pub const HEALTH_TEXT: VRect = VRect::new(44.0, 464.0, 58.0, 12.0);
    /// `xptext` (aligned `464..476` with bar icons, #318).
    pub const XP_TEXT: VRect = VRect::new(106.0, 464.0, 52.0, 12.0);
    /// `statsdisplay` (skill columns, aligned `388..460` with bars & portrait, #318).
    pub const STATS: VRect = VRect::new(110.0, 388.0, 44.0, 72.0);
    /// `weaponicon` / `weaponheatbar`.
    pub const WEAPON_ICON: VRect = VRect::new(552.0, 428.0, 60.0, 32.0);
    /// `weaponammo`.
    pub const AMMO_TEXT: VRect = VRect::new(558.0, 458.0, 57.0, 14.0);
    /// `compass`.
    pub const COMPASS: VRect = VRect::new(504.0, 0.0, 132.0, 132.0);
    /// `roundtimer` (reinforcement + round clock).
    pub const ROUND_TIMER: VRect = VRect::new(560.0, 152.0, 77.0, 14.0);
    /// Objective summary line under the timer.
    pub const OBJECTIVE: VRect = VRect::new(400.0, 168.0, 237.0, 12.0);
    /// `popupmessages` (kill feed).
    pub const POPUPS: VRect = VRect::new(4.0, 245.0, 422.0, 96.0);
    /// `votetext`.
    pub const VOTE: VRect = VRect::new(4.0, 202.0, 278.0, 28.0);
    /// `chat`.
    pub const CHAT: VRect = VRect::new(165.0, 406.0, 364.0, 72.0);
    /// `messagemode` input line above the chat.
    pub const CHAT_INPUT: VRect = VRect::new(165.0, 388.0, 364.0, 16.0);
    /// `centerprint`.
    pub const CENTER_PRINT: VRect = VRect::new(109.0, 378.0, 422.0, 24.0);
    /// `crosshair`.
    pub const CROSSHAIR: VRect = VRect::new(296.0, 216.0, 48.0, 48.0);
    /// Screen centre (procedural crosshair arms origin).
    pub const CENTER: VRect = VRect::new(320.0, 240.0, 0.0, 0.0);

    /// Icon below a vertical bar (`CG_FilledBar` `BAR_ICON`: `y + h + 4`, `w x w`).
    #[must_use]
    pub const fn bar_icon(bar: VRect) -> VRect {
        VRect::new(bar.x, bar.y + bar.h + 4.0, bar.w, bar.w)
    }
}

/// ET `textscale` values used by the stock HUD components.
const TS_HUD: f32 = 0.25;
const TS_SMALL: f32 = 0.19;
const TS_POPUP: f32 = 0.22;
const TS_CHAT: f32 = 0.20;

/// Root marker for the native `bevy_ui` HUD hierarchy.
#[derive(Component)]
pub struct HudRoot;

/// Places a node at a `640x480` virtual rectangle with screen-edge anchors.
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct HudAnchor {
    /// Virtual rectangle.
    pub rect: VRect,
    /// Horizontal anchor.
    pub h: HAnchor,
    /// Vertical anchor.
    pub v: VAnchor,
}

impl HudAnchor {
    /// Anchor chosen by [`VRect::auto_anchor`] (ET:Legacy closest-anchor rule).
    #[must_use]
    pub fn auto(rect: VRect) -> Self {
        let (h, v) = rect.auto_anchor();
        Self { rect, h, v }
    }

    /// Top-right anchor (components stacked under the compass, parented to it in ET:Legacy).
    #[must_use]
    pub const fn top_right(rect: VRect) -> Self {
        Self {
            rect,
            h: HAnchor::Right,
            v: VAnchor::Top,
        }
    }
}

/// Font size in virtual units (rescaled with the viewport).
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct HudFontPx(pub f32);

/// Fixed in-flow node size in virtual units (e.g. kill feed icons).
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct HudSized {
    /// Width.
    pub w: f32,
    /// Height.
    pub h: f32,
}

/// Current virtual-screen mapping of the primary window (updated by [`layout_hud_system`]).
#[derive(Resource, Debug, Clone, Copy, PartialEq)]
pub struct HudViewport(pub VirtualScreen);

impl Default for HudViewport {
    fn default() -> Self {
        Self(VirtualScreen::new(1.0, 1.0, 1.0))
    }
}

#[derive(Component, Clone, Copy, PartialEq, Eq, Debug)]
pub enum HudTextRole {
    Timer,
    Reinforce,
    Objective,
    Health,
    ClassBadge,
    Xp,
    Weapon,
    Ammo,
    CenterPrint,
    Vote,
    ChatInput,
}

#[derive(Component, Clone, Copy, PartialEq, Eq)]
pub enum HudBarRole {
    Health,
    Stamina,
    Overheat,
    Charge,
}

#[derive(Component, Clone, Copy, PartialEq, Eq)]
pub enum HudPanelRole {
    Vote,
    CenterPrint,
    ChatInput,
    Overheat,
}

/// Dynamic VFS icon whose path follows the live [`HudViewModel`].
#[derive(Component, Clone, Copy, PartialEq, Eq, Debug)]
pub enum HudDynamicIcon {
    Weapon,
    Class,
    Rank,
    Crosshair,
    CrosshairAlt,
}

/// Container of the local player's vitals (health / stamina / weapon / ammo / charge).
#[derive(Component)]
pub struct HudVitalsGroup;

/// Team-coloured class portrait frame.
#[derive(Component)]
pub struct HudPortraitFrame;

/// Container around the 2D class-icon fallback inside [`HudPortraitFrame`], hidden whenever the
/// live 3D character head portrait ([`HudHeadPortraitImage`]) is active (#317).
#[derive(Component)]
pub struct HudPortraitClassFallback;

/// Native `bevy_ui` `ImageNode` displaying the 3D rendered player head (`CG_DrawHead`, #317).
#[derive(Component)]
pub struct HudHeadPortraitImage;

#[derive(Component)]
pub struct HudCrosshairRoot;

/// GPU SDF procedural crosshair layer (takes over from the rectangle arms/dot whenever
/// [`crate::ui::crosshair::CrosshairMaterial`] is registered).
#[derive(Component)]
pub struct HudCrosshairSdf;

#[derive(Component, Clone, Copy, PartialEq, Eq)]
pub struct HudCrosshairArm(pub CrosshairArm);

#[derive(Component)]
pub struct HudCrosshairDot;

#[derive(Component)]
pub struct HudHitmarker;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CrosshairArm {
    Top,
    Bottom,
    Left,
    Right,
}

#[derive(Component)]
pub struct HudChatLogContainer;

/// HUD readout drawn with the stock W:ET `ariblk_27` glyph atlas when present in the VFS.
#[derive(Component, Debug, Clone, PartialEq)]
pub struct HudBitmapLabel {
    /// Value source.
    pub role: HudTextRole,
    /// Current text (Quake colour codes allowed).
    pub text: String,
    /// ET `textscale`.
    pub textscale: f32,
    /// Horizontal alignment inside the box.
    pub align: Justify,
    /// Box size in virtual units.
    pub box_size: Vec2,
    /// Colour for `^7` / uncoloured spans.
    pub color: Color,
}

/// TTF fallback twin of a [`HudBitmapLabel`] (hidden while the VFS glyph font is loaded).
#[derive(Component)]
pub struct HudBitmapTwin;

fn shadow() -> TextShadow {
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

/// Returns `true` when the client is exploring a map offline (neither connected to a server
/// nor replaying a live cgame/demo frame).
///
/// Returns `false` if neither [`ClientGameSession`] nor [`LiveFrame`] is installed (standalone
/// UI-only test harnesses).
#[must_use]
pub fn is_offline_map_explorer(
    session: Option<&ClientGameSession>,
    frame: Option<&LiveFrame>,
) -> bool {
    if session.is_none() && frame.is_none() {
        return false;
    }
    let connected = session.is_some_and(ClientGameSession::is_connected);
    let live_replay = frame.is_some_and(|f| f.active);
    !connected && !live_replay
}

/// Shows the native combat HUD exclusively in `UiScreen::InGame` during live matches/replays
/// (or deterministic HUD previews where `hud.feedback.playing` is set) when Limbo and Debriefing
/// aren't covering the viewport and `cg_draw2D` is on (hidden during offline Map Explorer sessions
/// unless the HUD editor is active).
#[allow(clippy::too_many_arguments)]
pub fn update_hud_visibility_system(
    screen: Res<State<UiScreen>>,
    overlays: Res<UiOverlays>,
    hud: Option<Res<HudViewModel>>,
    debriefing: Option<Res<crate::ui::debriefing::DebriefingState>>,
    layout: Option<Res<HudLayout>>,
    session: Option<Res<ClientGameSession>>,
    frame: Option<Res<LiveFrame>>,
    mut root_q: Query<&mut Visibility, With<HudRoot>>,
) {
    let preview_playing = hud.as_deref().is_some_and(|h| h.feedback.playing);
    let offline_explorer =
        is_offline_map_explorer(session.as_deref(), frame.as_deref()) && !preview_playing;
    let (draw_2d, editing) = layout.map_or((true, false), |l| (l.draw_2d, l.editing));
    let debrief_open = debriefing.as_deref().is_some_and(|d| d.show);
    let in_game = *screen.get() == UiScreen::InGame
        && !overlays.show_limbo
        && !debrief_open
        && (!offline_explorer || editing);
    let visible = crate::ui::hud_layout::draw_2d_gate(in_game, draw_2d || editing, false).0;
    for mut vis in &mut root_q {
        vis.set_if_neq(if visible {
            Visibility::Visible
        } else {
            Visibility::Hidden
        });
    }
}

/// Optional in-game overlay resources checked to hide the offline Map Explorer HUD when
/// modal overlays or a live/sample combat HUD are active.
#[derive(bevy::ecs::system::SystemParam)]
pub struct MapExplorerGuards<'w> {
    hud: Option<Res<'w, HudViewModel>>,
    layout: Option<Res<'w, HudLayout>>,
    debriefing: Option<Res<'w, crate::ui::debriefing::DebriefingState>>,
    ingame_menu: Option<Res<'w, IngameMenuState>>,
}

/// Renders a clean ET:Legacy-styled Map Explorer overlay (map name, visual preset switcher,
/// ET Z-up coordinates, smoothed FPS, and flight controls hint) during offline map exploration.
#[allow(clippy::too_many_arguments)]
pub fn render_map_explorer_overlay_system(
    mut contexts: EguiContexts,
    time: Res<Time>,
    screen: Res<State<UiScreen>>,
    overlays: Res<UiOverlays>,
    guards: MapExplorerGuards<'_>,
    session: Option<Res<ClientGameSession>>,
    frame: Option<Res<LiveFrame>>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    mut render_settings: Option<ResMut<RenderSettings>>,
    mut cvars: Option<ResMut<CvarStore>>,
    mut preset_events: MessageWriter<GraphicsPresetChangedEvent>,
    cameras: Query<&Transform, (With<Camera3d>, With<FreeCamController>)>,
    mut smoothed_fps: Local<f32>,
) {
    let dt = time.delta_secs();
    if dt > 0.0 {
        let instant = 1.0 / dt;
        if *smoothed_fps <= 0.0 {
            *smoothed_fps = instant;
        } else {
            *smoothed_fps += (instant - *smoothed_fps) * (dt * 6.0).min(1.0);
        }
    }

    if *screen.get() != UiScreen::InGame
        || !is_offline_map_explorer(session.as_deref(), frame.as_deref())
        || guards.hud.as_deref().is_some_and(|h| h.feedback.playing)
        || overlays.show_console
        || overlays.show_settings
        || overlays.show_limbo
        || overlays.show_scoreboard
        || guards.debriefing.as_deref().is_some_and(|d| d.show)
        || guards.layout.as_deref().is_some_and(|l| l.editing)
        || guards.ingame_menu.as_deref().is_some_and(|m| m.open)
    {
        return;
    }

    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };

    let map_name = loaded_map
        .as_deref()
        .and_then(|m| m.map_name.as_deref())
        .unwrap_or("No map loaded");
    let cam_et = cameras
        .iter()
        .next()
        .map(|tf| bevy_to_et_pos(tf.translation));
    let active_preset = render_settings
        .as_deref()
        .map_or(VisualPreset::Enhanced, |s| s.preset);
    let fps_display = smoothed_fps.round().max(0.0) as u32;

    let mut chosen_preset: Option<(VisualPreset, GraphicsPreset)> = None;

    egui::Area::new(egui::Id::new("etgold_map_explorer_hud"))
        .anchor(egui::Align2::LEFT_TOP, egui::vec2(14.0, 14.0))
        .interactable(true)
        .show(ctx, |ui| {
            et_ingame_frame().show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.label(
                        egui::RichText::new("MAP EXPLORER")
                            .size(11.5)
                            .strong()
                            .color(egui_colors::ACCENT_GOLD),
                    );
                    ui.label(
                        egui::RichText::new(map_name)
                            .size(12.5)
                            .strong()
                            .color(egui_colors::TEXT_PARCHMENT),
                    );
                    ui.label(
                        egui::RichText::new(format!("{fps_display} FPS"))
                            .size(11.0)
                            .monospace()
                            .color(egui_colors::TEXT_MUTED),
                    );
                });
                if let Some(pos) = cam_et {
                    ui.label(
                        egui::RichText::new(format!(
                            "Pos: ({:.0}, {:.0}, {:.0})",
                            pos.x, pos.y, pos.z
                        ))
                        .size(11.0)
                        .monospace()
                        .color(egui_colors::TEXT_MUTED),
                    );
                }
                ui.add_space(3.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    ui.label(
                        egui::RichText::new("Preset:")
                            .size(11.0)
                            .color(egui_colors::ET_TEXT_BUTTON),
                    );
                    for (vp, gp) in [
                        (VisualPreset::Classic, GraphicsPreset::CompetitiveClassic),
                        (VisualPreset::Enhanced, GraphicsPreset::Enhanced),
                        (VisualPreset::Ultra, GraphicsPreset::Ultra),
                    ] {
                        let size = egui::vec2(66.0, 18.0);
                        let resp = if active_preset == vp {
                            et_primary_button(ui, vp.label(), size)
                        } else {
                            et_button(ui, vp.label(), size)
                        };
                        if resp.clicked() && active_preset != vp {
                            chosen_preset = Some((vp, gp));
                        }
                    }
                });
            });
        });

    egui::Area::new(egui::Id::new("etgold_map_explorer_controls"))
        .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -12.0))
        .interactable(false)
        .show(ctx, |ui| {
            et_ingame_frame().show(ui, |ui| {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(concat!(
                            "WASD Move  •  Space/E Up  •  Ctrl/C Down  •  ",
                            "Shift Boost  •  Alt Slow  •  Mouse Look  •  Esc Menu"
                        ))
                        .size(11.0)
                        .color(egui_colors::ET_TEXT_BUTTON),
                    )
                    .extend(),
                );
            });
        });

    if let Some((vp, gp)) = chosen_preset {
        if let Some(settings) = render_settings.as_deref_mut() {
            settings.set_preset(vp);
        }
        if let Some(cvars) = cvars.as_deref_mut() {
            let _ = cvars.0.set("r_visualPreset", gp.cvar_value());
        }
        preset_events.write(GraphicsPresetChangedEvent(gp));
    }
}

/// `mm:ss` clock.
#[must_use]
pub fn format_clock(secs: u32) -> String {
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

/// Round clock: time remaining when a limit is set, elapsed time otherwise.
#[must_use]
pub fn round_clock_secs(elapsed: u32, limit: u32) -> u32 {
    if limit > 0 {
        limit.saturating_sub(elapsed)
    } else {
        elapsed
    }
}

/// `ET_HealthColor`-style bar colour: white when healthy, through yellow, to red.
#[must_use]
pub fn health_bar_color(frac: f32) -> Color {
    let f = frac.clamp(0.0, 1.0);
    if f >= 0.5 {
        let t = (f - 0.5) * 2.0;
        Color::srgba(1.0, 1.0, t, 0.6)
    } else {
        let t = f * 2.0;
        Color::srgba(1.0, t, 0.0, 0.6)
    }
}

fn lerp_color(empty: Color, full: Color, frac: f32) -> Color {
    let a = empty.to_srgba();
    let b = full.to_srgba();
    let t = frac.clamp(0.0, 1.0);
    Color::srgba(
        a.red + (b.red - a.red) * t,
        a.green + (b.green - a.green) * t,
        a.blue + (b.blue - a.blue) * t,
        a.alpha + (b.alpha - a.alpha) * t,
    )
}

const fn team_color_code(team: Team) -> char {
    match team {
        Team::Axis => '1',
        Team::Allies => '5',
        Team::Spectator => '9',
    }
}

/// Text for a HUD readout role (`None` = leave unchanged).
fn role_text(role: HudTextRole, hud: &HudViewModel, overlays: &UiOverlays) -> Option<String> {
    Some(match role {
        HudTextRole::Timer => {
            format_clock(round_clock_secs(hud.round_time_secs, hud.round_limit_secs))
        }
        HudTextRole::Reinforce => hud.reinforce_secs.to_string(),
        HudTextRole::Objective => etgold_cvar::strip_colors(&hud.objective_summary),
        HudTextRole::Health => format!("{} HP", hud.health.max(0)),
        HudTextRole::ClassBadge => hud.player_class.short_code().to_owned(),
        HudTextRole::Xp => format!("{} XP", hud.xp),
        HudTextRole::Weapon => hud.weapon_name.to_ascii_uppercase(),
        HudTextRole::Ammo => {
            if hud.ammo_akimbo >= 0 {
                format!(
                    "{}:{}/{}",
                    hud.ammo_akimbo,
                    hud.ammo_clip.max(0),
                    hud.ammo_reserve.max(0)
                )
            } else if hud.ammo_clip < 0
                || (hud.ammo_clip == 0 && hud.ammo_reserve == 0 && hud.weapon_name.is_empty())
            {
                String::new()
            } else if hud.ammo_reserve < 0 {
                hud.ammo_clip.to_string()
            } else {
                format!("{}/{}", hud.ammo_clip, hud.ammo_reserve)
            }
        }
        // Plain text nodes: drop `^N` colour codes rather than printing them raw.
        HudTextRole::CenterPrint => etgold_cvar::strip_colors(hud.center_print.as_deref()?),
        HudTextRole::Vote => {
            let vote = hud.active_vote.as_ref()?;
            let status = match vote.local_voted {
                Some(true) => " (voted YES)",
                Some(false) => " (voted NO)",
                None => "",
            };
            format!(
                "VOTE({:.0}): {}\nYes(F1): {}, No(F2): {}{}",
                vote.time_left_secs.max(0.0),
                etgold_cvar::strip_colors(&vote.description),
                vote.yes_votes,
                vote.no_votes,
                status
            )
        }
        HudTextRole::ChatInput => {
            if !overlays.show_chat_input {
                return None;
            }
            format!(
                "{}: {}",
                overlays.chat_channel.label(),
                crate::ui::chat::draft_with_cursor(&hud.chat_draft, hud.chat_cursor)
            )
        }
    })
}

/// Text for a glyph-font readout (timer merges reinforcement + clock with colour codes).
fn bitmap_role_text(
    role: HudTextRole,
    hud: &HudViewModel,
    overlays: &UiOverlays,
) -> Option<String> {
    match role {
        HudTextRole::Timer => Some(format!(
            "^{}{} ^7{}",
            team_color_code(hud.team),
            hud.reinforce_secs,
            format_clock(round_clock_secs(hud.round_time_secs, hud.round_limit_secs))
        )),
        other => role_text(other, hud, overlays),
    }
}

#[derive(Default)]
pub struct HudMetricsCache {
    initialized: bool,
    round_clock: u32,
    reinforce_secs: u32,
    team: Team,
    health: i32,
    max_health: i32,
    player_class: PlayerClass,
    xp: i32,
    weapon_name: String,
    ammo_clip: i32,
    ammo_reserve: i32,
    ammo_akimbo: i32,
    objective_summary: String,
    center_print: Option<String>,
    chat_draft: String,
    chat_cursor: usize,
    show_chat_input: bool,
    chat_channel: ChatChannel,
    vote_key: Option<(u32, u32, u32, Option<bool>, String)>,
}

/// Decays the hitmarker, centre-print, kill-feed and chat timers by `dt`; returns whether a
/// visible entry expired (centre print cleared, kill-feed / chat lines dropped).
pub fn decay_hud_timers(hud: &mut HudViewModel, dt: f32) -> bool {
    let mut expired = false;
    if hud.crosshair.hitmarker_alpha > 0.0 {
        hud.crosshair.hitmarker_alpha = (hud.crosshair.hitmarker_alpha - dt * 3.5).max(0.0);
    }
    if hud.center_print_ttl > 0.0 {
        hud.center_print_ttl = (hud.center_print_ttl - dt).max(0.0);
        if hud.center_print_ttl == 0.0 {
            expired |= hud.center_print.take().is_some();
        }
    }
    if !hud.kill_feed.is_empty() {
        let before = hud.kill_feed.len();
        for entry in &mut hud.kill_feed {
            entry.ttl_secs -= dt;
        }
        hud.kill_feed.retain(|e| e.ttl_secs > 0.0);
        expired |= hud.kill_feed.len() != before;
    }
    if !hud.chat_log.is_empty() {
        let before = hud.chat_log.len();
        for entry in &mut hud.chat_log {
            entry.ttl_secs -= dt;
        }
        hud.chat_log.retain(|e| e.ttl_secs > 0.0);
        expired |= hud.chat_log.len() != before;
    }
    expired
}

/// Decays transient HUD timers and updates HUD text labels, bars, rank pips, and panels.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_hud_metrics_system(
    time: Res<Time>,
    screen: Option<Res<State<UiScreen>>>,
    overlays: Res<UiOverlays>,
    cvars: Option<Res<CvarStore>>,
    mut synced_cvars: Local<bool>,
    mut cache: Local<HudMetricsCache>,
    mut hud: ResMut<HudViewModel>,
    mut texts: Query<(&HudTextRole, &mut Text, &mut TextColor)>,
    mut labels: Query<&mut HudBitmapLabel>,
    extras: Option<Res<crate::ui::hud_extras::HudExtrasState>>,
    mut bars: Query<(&HudBarRole, &mut Node, &mut BackgroundColor)>,
    mut panels: Query<(&HudPanelRole, &mut Visibility), Without<HudVitalsGroup>>,
    mut vitals: Query<&mut Visibility, (With<HudVitalsGroup>, Without<HudPanelRole>)>,
) {
    if let Some(cvars) = cvars
        && (!*synced_cvars || cvars.is_changed())
    {
        *synced_cvars = true;
        if let Some(scale) = cvars.0.get_f32("cg_hudScale").filter(|v| v.is_finite()) {
            let clamped = scale.clamp(0.5, 2.0);
            if (hud.hud_scale - clamped).abs() > 1e-4 {
                hud.hud_scale = clamped;
            }
        }
    }

    if screen.is_some_and(|s| *s.get() != UiScreen::InGame) {
        return;
    }

    // Timers decay every frame without flagging the view-model; only visible transitions
    // (an entry expiring, the centre print clearing) mark it changed so the
    // `hud.is_changed()` early-outs below and in the crosshair / feed systems stay effective.
    if decay_hud_timers(hud.bypass_change_detection(), time.delta_secs()) {
        hud.set_changed();
    }

    if cache.initialized
        && !hud.is_changed()
        && !overlays.is_changed()
        && !extras.as_ref().is_some_and(|e| e.is_changed())
    {
        return;
    }

    for mut vis in &mut vitals {
        vis.set_if_neq(if hud.feedback.free_spectating {
            Visibility::Hidden
        } else {
            Visibility::Inherited
        });
    }

    let round_clock = round_clock_secs(hud.round_time_secs, hud.round_limit_secs);
    let vote_key = hud.active_vote.as_ref().map(|v| {
        (
            v.time_left_secs.max(0.0).round() as u32,
            v.yes_votes,
            v.no_votes,
            v.local_voted,
            v.description.clone(),
        )
    });
    let first = !cache.initialized;
    let timer_changed = first || cache.round_clock != round_clock;
    let reinforce_changed = first || cache.reinforce_secs != hud.reinforce_secs;
    let team_changed = first || cache.team != hud.team;
    let health_changed = first || cache.health != hud.health || cache.max_health != hud.max_health;
    let class_changed = first || cache.player_class != hud.player_class;
    let xp_changed = first || cache.xp != hud.xp;
    let weapon_changed = first || cache.weapon_name != hud.weapon_name;
    let ammo_changed = first
        || weapon_changed
        || cache.ammo_clip != hud.ammo_clip
        || cache.ammo_reserve != hud.ammo_reserve
        || cache.ammo_akimbo != hud.ammo_akimbo;
    let objective_changed = first || cache.objective_summary != hud.objective_summary;
    let center_changed = first || cache.center_print != hud.center_print;
    let vote_changed = first || cache.vote_key != vote_key;
    let chat_input_changed = first
        || cache.show_chat_input != overlays.show_chat_input
        || cache.chat_channel != overlays.chat_channel
        || cache.chat_draft != hud.chat_draft
        || cache.chat_cursor != hud.chat_cursor;

    let role_dirty = |role: HudTextRole, bitmap: bool| match role {
        HudTextRole::Timer => timer_changed || (bitmap && (reinforce_changed || team_changed)),
        HudTextRole::Reinforce => reinforce_changed,
        HudTextRole::Objective => objective_changed,
        HudTextRole::Health => health_changed,
        HudTextRole::ClassBadge => class_changed,
        HudTextRole::Xp => xp_changed,
        HudTextRole::Weapon => weapon_changed,
        HudTextRole::Ammo => ammo_changed,
        HudTextRole::CenterPrint => center_changed,
        HudTextRole::Vote => vote_changed,
        HudTextRole::ChatInput => chat_input_changed,
    };

    let team_color = match hud.team {
        Team::Axis => theme::ACCENT_CRIMSON,
        Team::Allies => theme::ACCENT_ALLIES,
        Team::Spectator => theme::TEXT_MUTED,
    };

    for (role, mut text, mut color) in &mut texts {
        if role_dirty(*role, false)
            && let Some(value) = role_text(*role, &hud, &overlays)
            && text.0 != value
        {
            text.0 = value;
        }
        match role {
            HudTextRole::ClassBadge | HudTextRole::Reinforce => {
                if color.0 != team_color {
                    color.0 = team_color;
                }
            }
            HudTextRole::Health => {
                let low = hud.health <= hud.max_health.max(1) / 4;
                let target = if low {
                    theme::ACCENT_CRIMSON
                } else {
                    theme::TEXT_PARCHMENT
                };
                if color.0 != target {
                    color.0 = target;
                }
            }
            _ => {}
        }
    }

    for mut label in &mut labels {
        if role_dirty(label.role, true)
            && let Some(value) = bitmap_role_text(label.role, &hud, &overlays)
            && label.text != value
        {
            label.text = value;
        }
    }

    cache.initialized = true;
    cache.round_clock = round_clock;
    cache.reinforce_secs = hud.reinforce_secs;
    cache.team = hud.team;
    cache.health = hud.health;
    cache.max_health = hud.max_health;
    cache.player_class = hud.player_class;
    cache.xp = hud.xp;
    if weapon_changed {
        cache.weapon_name.clone_from(&hud.weapon_name);
    }
    cache.ammo_clip = hud.ammo_clip;
    cache.ammo_reserve = hud.ammo_reserve;
    cache.ammo_akimbo = hud.ammo_akimbo;
    if objective_changed {
        cache.objective_summary.clone_from(&hud.objective_summary);
    }
    if center_changed {
        cache.center_print.clone_from(&hud.center_print);
    }
    if chat_input_changed {
        cache.chat_draft.clone_from(&hud.chat_draft);
        cache.chat_cursor = hud.chat_cursor;
        cache.show_chat_input = overlays.show_chat_input;
        cache.chat_channel = overlays.chat_channel;
    }
    if vote_changed {
        cache.vote_key = vote_key;
    }

    let hp_frac = (hud.health as f32 / hud.max_health.max(1) as f32).clamp(0.0, 1.0);
    for (role, mut node, mut bg) in &mut bars {
        let (frac, color, vertical) = match role {
            HudBarRole::Health => (hp_frac, health_bar_color(hp_frac), true),
            HudBarRole::Stamina => (
                hud.stamina,
                lerp_color(
                    Color::srgba(1.0, 0.0, 0.1, 0.5),
                    Color::srgba(0.0, 1.0, 0.1, 0.5),
                    hud.stamina,
                ),
                true,
            ),
            // `CG_DrawWeapRecharge`: the followed player's charge, red below the ability cost.
            HudBarRole::Charge => match extras.as_deref().filter(|e| e.player_hud) {
                Some(e) => {
                    let c = crate::ui::hud_extras::charge_bar_color(&e.charge);
                    (
                        e.charge.fraction,
                        Color::srgba(c[0], c[1], c[2], c[3]),
                        true,
                    )
                }
                None => (
                    hud.charge_fraction,
                    lerp_color(
                        Color::srgba(1.0, 1.0, 0.1, 0.25),
                        Color::srgba(1.0, 1.0, 1.0, 0.75),
                        hud.charge_fraction,
                    ),
                    true,
                ),
            },
            HudBarRole::Overheat => (
                hud.weapon_heat,
                lerp_color(
                    Color::srgba(1.0, 1.0, 0.0, 0.3),
                    Color::srgba(1.0, 0.0, 0.0, 0.7),
                    hud.weapon_heat,
                ),
                false,
            ),
        };
        let pct = Val::Percent(frac.clamp(0.0, 1.0) * 100.0);
        if vertical {
            if node.height != pct {
                node.height = pct;
            }
        } else if node.width != pct {
            node.width = pct;
        }
        if bg.0 != color {
            bg.0 = color;
        }
    }

    for (panel, mut vis) in &mut panels {
        let show = match panel {
            HudPanelRole::Vote => hud.active_vote.is_some(),
            HudPanelRole::CenterPrint => hud.center_print.is_some(),
            HudPanelRole::ChatInput => overlays.show_chat_input,
            HudPanelRole::Overheat => hud.weapon_heat > 0.001,
        };
        vis.set_if_neq(if show {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        });
    }
}

/// Resolves the VFS weapon icon path, falling back from the ET:Legacy Browning icon to the stock
/// W:ET MG42 icon on vanilla 2.60b installs that lack `iconw_browning_1_select`.
fn resolved_weapon_icon_path(
    weapon_name: &str,
    ui_images: Option<&UiVfsImages>,
) -> Option<&'static str> {
    let path = weapon_icon_path(weapon_name)?;
    if path == "icons/iconw_browning_1_select"
        && let Some(imgs) = ui_images
        && !imgs.contains(path)
        && imgs.contains("icons/iconw_mg42_1_select")
    {
        return Some("icons/iconw_mg42_1_select");
    }
    Some(path)
}

/// VFS path for a dynamic HUD icon.
fn dynamic_icon_path(
    icon: HudDynamicIcon,
    hud: &HudViewModel,
    draw_crosshair: i32,
    ui_images: Option<&UiVfsImages>,
) -> String {
    let crosshair = || {
        if hud.crosshair.visible {
            crosshair_path(draw_crosshair)
        } else {
            None
        }
    };
    match icon {
        HudDynamicIcon::Weapon => resolved_weapon_icon_path(&hud.weapon_name, ui_images)
            .unwrap_or_default()
            .to_owned(),
        HudDynamicIcon::Class => {
            if hud.team == Team::Spectator {
                String::new()
            } else {
                class_icon_path(hud.player_class).to_owned()
            }
        }
        HudDynamicIcon::Rank => rank_icon_path(hud.rank).unwrap_or_default(),
        HudDynamicIcon::Crosshair => crosshair().unwrap_or_default(),
        HudDynamicIcon::CrosshairAlt => crosshair().map(|p| format!("{p}_alt")).unwrap_or_default(),
    }
}

/// Computes `(width_pct, height_pct)` inside `slot` so an image of `natural` pixels preserves its
/// natural aspect ratio without stretching (e.g. square/vertical tool icons inside the 60x32
/// weapon slot, #318).
#[must_use]
pub fn fit_icon_percent(natural: UVec2, slot: VRect) -> (f32, f32) {
    if natural.x == 0 || natural.y == 0 || slot.w <= 0.0 || slot.h <= 0.0 {
        return (100.0, 100.0);
    }
    let img_aspect = natural.x as f32 / natural.y as f32;
    let box_aspect = slot.w / slot.h;
    if img_aspect >= box_aspect {
        (100.0, ((box_aspect / img_aspect) * 100.0).clamp(1.0, 100.0))
    } else {
        (((img_aspect / box_aspect) * 100.0).clamp(1.0, 100.0), 100.0)
    }
}

/// Updates dynamic icon paths, aspect-preserving weapon icon sizing (#318), and portrait border.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
pub fn update_hud_decor_system(
    screen: Option<Res<State<UiScreen>>>,
    hud: Res<HudViewModel>,
    cvars: Res<CvarStore>,
    ui_images: Option<Res<UiVfsImages>>,
    mut last: Local<Option<(String, Team, PlayerClass, u8, bool, i32, Option<UVec2>)>>,
    mut icons: Query<(
        &HudDynamicIcon,
        Option<&mut VfsImageSlot>,
        Option<&mut VfsFallback>,
        Option<&mut Node>,
    )>,
    mut frames: Query<&mut BorderColor, With<HudPortraitFrame>>,
) {
    if screen.is_some_and(|s| *s.get() != UiScreen::InGame) {
        return;
    }
    let draw_crosshair = cvars.0.get_i32("cg_drawCrosshair").unwrap_or(0);
    let weapon_img_size = resolved_weapon_icon_path(&hud.weapon_name, ui_images.as_deref())
        .and_then(|p| ui_images.as_deref().and_then(|imgs| imgs.get(p)))
        .map(|img| img.size);
    if let Some((w, t, c, r, v, d, sz)) = last.as_ref()
        && *w == hud.weapon_name
        && *t == hud.team
        && *c == hud.player_class
        && *r == hud.rank
        && *v == hud.crosshair.visible
        && *d == draw_crosshair
        && *sz == weapon_img_size
    {
        return;
    }
    *last = Some((
        hud.weapon_name.clone(),
        hud.team,
        hud.player_class,
        hud.rank,
        hud.crosshair.visible,
        draw_crosshair,
        weapon_img_size,
    ));

    for (icon, slot, fallback, node) in &mut icons {
        let path = dynamic_icon_path(*icon, &hud, draw_crosshair, ui_images.as_deref());
        if let Some(mut slot) = slot {
            if slot.path != path {
                slot.path.clone_from(&path);
            }
            if *icon == HudDynamicIcon::Weapon
                && let Some(mut node) = node
            {
                let (w_pct, h_pct) = weapon_img_size.map_or((100.0, 100.0), |sz| {
                    fit_icon_percent(sz, layout::WEAPON_ICON)
                });
                node.width = Val::Percent(w_pct);
                node.height = Val::Percent(h_pct);
            }
        }
        if let Some(mut fallback) = fallback
            && fallback.path != path
        {
            fallback.path = path;
        }
    }

    for mut border in &mut frames {
        if border.top != Color::NONE && border.top != HUD_BORDER {
            border.set_all(HUD_BORDER);
        }
    }
}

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
        *sdf_handle = Some(materials.add(crate::ui::crosshair::CrosshairMaterial {
            params: uniform,
        }));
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

/// Rebuilds the bottom-middle short-messaging / chat rows (`CG_DrawTeamInfo` + `Con_DrawNotify`):
/// recent console notify lines (respecting `con_notifytime` / `con_numNotifies`) together with the
/// newest `cg_teamChatHeight` chat lines, team and fireteam chat on a team-coloured background.
#[allow(clippy::too_many_arguments)]
pub fn update_hud_feeds_system(
    mut commands: Commands,
    screen: Option<Res<State<UiScreen>>>,
    time: Option<Res<Time>>,
    overlays: Option<Res<UiOverlays>>,
    console: Option<Res<crate::ui::console::ConsoleState>>,
    hud: Res<HudViewModel>,
    cvars: Res<CvarStore>,
    mut last: Local<Vec<(Option<ChatChannel>, String)>>,
    chat_log_root: Query<Entity, With<HudChatLogContainer>>,
) {
    if screen.is_some_and(|s| *s.get() != UiScreen::InGame) {
        return;
    }
    let draw_notify = cvars.0.get_bool("con_drawnotify").unwrap_or(false);
    let console_open = overlays.as_deref().is_some_and(|o| o.show_console)
        || console.as_deref().is_some_and(|c| c.open_fraction > 0.01);
    let has_notify_candidates =
        draw_notify && !console_open && console.as_deref().is_some_and(|c| !c.notify.is_empty());
    if hud.chat_log.is_empty() && !has_notify_candidates && last.is_empty() {
        return;
    }
    let console_changed = console.as_ref().is_some_and(|c| c.is_changed());
    let overlays_changed = overlays.as_ref().is_some_and(|o| o.is_changed());
    if !hud.is_changed()
        && !cvars.is_changed()
        && !console_changed
        && !overlays_changed
        && !has_notify_candidates
        && !last.is_empty()
    {
        return;
    }

    let now = time.as_deref().map_or_else(
        || console.as_deref().map_or(0.0, |c| c.now),
        Time::elapsed_secs_f64,
    );
    let notify_time = cvars
        .0
        .get_f32("con_notifytime")
        .unwrap_or(crate::ui::console::DEFAULT_NOTIFY_TIME);
    let max_notifies = cvars
        .0
        .get_i32("con_numNotifies")
        .map_or(crate::ui::console::DEFAULT_NUM_NOTIFIES, |n| {
            usize::try_from(n).unwrap_or(0)
        })
        .min(crate::ui::console::MAX_NOTIFY_LINES);
    let notify_lines: Vec<&str> = if has_notify_candidates {
        console
            .as_deref()
            .map(|c| c.notify_lines(now, notify_time, max_notifies))
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let height = cvars
        .0
        .get_i32("cg_teamChatHeight")
        .unwrap_or(crate::ui::chat::DEFAULT_TEAM_CHAT_HEIGHT)
        .clamp(0, 32) as usize;
    let chat_start = hud.chat_log.len().saturating_sub(height);
    let visible_chat = &hud.chat_log[chat_start..];
    let total_limit = height.max(max_notifies);
    let notify_cap = total_limit.saturating_sub(visible_chat.len());
    let notify_start = notify_lines.len().saturating_sub(notify_cap);
    let visible_notify = &notify_lines[notify_start..];

    // Compare against the drawn rows before formatting / cloning anything.
    if last.len() == visible_notify.len() + visible_chat.len()
        && last[..visible_notify.len()]
            .iter()
            .zip(visible_notify)
            .all(|((ch, text), line)| ch.is_none() && text.as_str() == *line)
        && last[visible_notify.len()..]
            .iter()
            .zip(visible_chat)
            .all(|((ch, text), entry)| *ch == Some(entry.channel) && chat_row_is(text, entry))
    {
        return;
    }

    let mut rows: Vec<(Option<ChatChannel>, String)> =
        Vec::with_capacity(visible_notify.len() + visible_chat.len());
    for &line in visible_notify {
        rows.push((None, line.to_owned()));
    }
    for entry in visible_chat {
        // Server chat lines arrive pre-formatted (`name^7: text`) with no sender.
        let text = if entry.sender.is_empty() {
            entry.message.clone()
        } else {
            format!("{}^7: {}", entry.sender, entry.message)
        };
        rows.push((Some(entry.channel), text));
    }
    if *last == rows {
        return;
    }
    let team_bg = match hud.team {
        Team::Axis => Color::srgba(0.75, 0.0, 0.0, 0.2),
        Team::Allies => Color::srgba(0.0, 0.0, 0.75, 0.2),
        Team::Spectator => Color::srgba(0.5, 0.5, 0.5, 0.2),
    };
    let chat_px = et_textscale_to_virtual_px(TS_CHAT);
    if let Ok(chat_entity) = chat_log_root.single() {
        commands.entity(chat_entity).despawn_related::<Children>();
        commands.entity(chat_entity).with_children(|parent| {
            for (channel, text) in &rows {
                let bg = match channel {
                    None | Some(ChatChannel::Global) => Color::NONE,
                    Some(ChatChannel::Team | ChatChannel::Fireteam) => team_bg,
                };
                parent
                    .spawn((Node::default(), BackgroundColor(bg)))
                    .with_children(|row| spawn_quake_text(row, text, chat_px, 1.0));
            }
        });
    }
    *last = rows;
}

/// Whether `text` is the drawn row for `entry` (`message`, or `sender^7: message`).
fn chat_row_is(text: &str, entry: &crate::ui::state::ChatEntry) -> bool {
    if entry.sender.is_empty() {
        text == entry.message
    } else {
        text.strip_prefix(entry.sender.as_str())
            .and_then(|rest| rest.strip_prefix("^7: "))
            .is_some_and(|message| message == entry.message)
    }
}

/// Spawns one shadowed Quake-coloured text line sized in virtual units, with `alpha` applied to
/// every span (popup fades).
pub fn spawn_quake_text(
    parent: &mut ChildSpawnerCommands<'_>,
    quake_text: &str,
    font_px: f32,
    alpha: f32,
) {
    let spans = parse_color_spans(quake_text);
    let a = alpha.clamp(0.0, 1.0);
    parent
        .spawn((
            Text::new(""),
            TextFont::from_font_size(FontSize::Px(font_px)),
            HudFontPx(font_px),
            TextColor(theme::TEXT_PARCHMENT.with_alpha(a)),
            TextShadow {
                offset: Vec2::splat(1.0),
                color: Color::srgba(0.0, 0.0, 0.0, 0.8 * a),
            },
        ))
        .with_children(|text_root| {
            for span in spans {
                let color = if span.color == EtColor::WHITE {
                    theme::TEXT_PARCHMENT
                } else {
                    theme::et_color_to_bevy(span.color)
                };
                text_root.spawn((
                    TextSpan::new(span.text),
                    TextFont::from_font_size(FontSize::Px(font_px)),
                    HudFontPx(font_px),
                    TextColor(color.with_alpha(color.alpha() * a)),
                ));
            }
        });
}

/// Pooled glyph quad child of a [`HudBitmapLabel`]: the shadow pass slots followed by the
/// character slots, repositioned in place when the label text changes (no despawn / respawn
/// churn per shot). Slots beyond the current text are hidden and kept for reuse.
#[derive(Component, Debug)]
pub struct HudBitmapGlyph;

/// Rebuilds [`HudBitmapLabel`] glyph quads from the VFS `ariblk_27` atlas and toggles the TTF
/// twins (bundled font) when the glyph font is unavailable. Glyph children are pooled
/// ([`HudBitmapGlyph`]) and updated in place.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
pub fn update_hud_bitmap_text_system(
    mut commands: Commands,
    fonts: Res<EtVfsFonts>,
    custom: Option<Res<CustomFonts>>,
    viewport: Res<HudViewport>,
    ui_scale: Res<UiScale>,
    mut labels: Query<
        (
            Entity,
            Ref<HudBitmapLabel>,
            &mut Visibility,
            Option<&Children>,
        ),
        (Without<HudBitmapTwin>, Without<HudBitmapGlyph>),
    >,
    mut twins: Query<
        &mut Visibility,
        (
            With<HudBitmapTwin>,
            Without<HudBitmapLabel>,
            Without<HudBitmapGlyph>,
        ),
    >,
    mut glyphs: Query<
        (&mut Node, &mut ImageNode, &mut Visibility),
        (
            With<HudBitmapGlyph>,
            Without<HudBitmapLabel>,
            Without<HudBitmapTwin>,
        ),
    >,
) {
    // A `cg_customFont1` TrueType face replaces the stock glyph font (TTF twins shown).
    let custom_hud = custom.as_ref().is_some_and(|c| c.hud.is_some());
    let has_vfs_hud = !custom_hud && (fonts.hud.is_some() || fonts.hud_small.is_some());
    let (label_vis, twin_vis) = if has_vfs_hud {
        (Visibility::Inherited, Visibility::Hidden)
    } else {
        (Visibility::Hidden, Visibility::Inherited)
    };
    for mut vis in &mut twins {
        vis.set_if_neq(twin_vis);
    }

    let relayout_all = fonts.is_changed()
        || viewport.is_changed()
        || ui_scale.is_changed()
        || custom.as_ref().is_some_and(|c| c.is_changed());
    let k = viewport.0.scale / ui_scale.0.max(0.01);
    for (entity, label, mut vis, children) in &mut labels {
        vis.set_if_neq(label_vis);
        if !relayout_all && !label.is_changed() {
            continue;
        }
        // Every child of a label is a pooled glyph slot, in draw order.
        let pool: &[Entity] = children.map_or(&[][..], |c| &c[..]);
        let mut used = 0_usize;
        let font = (!custom_hud)
            .then(|| fonts.best_hud_for_px(et_textscale_to_virtual_px(label.textscale)))
            .flatten();
        if let Some(font) = font {
            let layout = layout_et_text(&font.info, &label.text, label.textscale);
            let off_x = match label.align {
                Justify::Center => (label.box_size.x - layout.width) * 0.5,
                Justify::Right | Justify::End => label.box_size.x - layout.width,
                _ => 0.0,
            };
            let off_y = (label.box_size.y - layout.height) * 0.5;
            // Shadow pass (ITEM_TEXTSTYLE_SHADOWED, 1 unit offset) then the glyphs.
            for (shadow_pass, offset) in [(true, 1.0_f32), (false, 0.0)] {
                for quad in &layout.quads {
                    let Some((handle, size)) = font.pages.get(quad.page) else {
                        continue;
                    };
                    let size = size.as_vec2();
                    let color = if shadow_pass {
                        Color::srgba(0.0, 0.0, 0.0, 0.8)
                    } else if quad.color == EtColor::WHITE {
                        label.color
                    } else {
                        theme::et_color_to_bevy(quad.color)
                    };
                    let (left, top, width, height) = (
                        Val::Px((off_x + quad.x + offset) * k),
                        Val::Px((off_y + quad.y + offset) * k),
                        Val::Px(quad.w * k),
                        Val::Px(quad.h * k),
                    );
                    let rect = Some(Rect::new(
                        quad.uv[0] * size.x,
                        quad.uv[1] * size.y,
                        quad.uv[2] * size.x,
                        quad.uv[3] * size.y,
                    ));
                    if let Some(&slot) = pool.get(used)
                        && let Ok((mut node, mut image, mut slot_vis)) = glyphs.get_mut(slot)
                    {
                        if node.left != left
                            || node.top != top
                            || node.width != width
                            || node.height != height
                        {
                            node.left = left;
                            node.top = top;
                            node.width = width;
                            node.height = height;
                        }
                        if image.image != *handle || image.rect != rect || image.color != color {
                            image.image = handle.clone();
                            image.rect = rect;
                            image.color = color;
                        }
                        slot_vis.set_if_neq(Visibility::Inherited);
                    } else {
                        let child = commands
                            .spawn((
                                HudBitmapGlyph,
                                Node {
                                    position_type: PositionType::Absolute,
                                    left,
                                    top,
                                    width,
                                    height,
                                    ..default()
                                },
                                ImageNode {
                                    image: handle.clone(),
                                    rect,
                                    color,
                                    image_mode: NodeImageMode::Stretch,
                                    ..default()
                                },
                            ))
                            .id();
                        commands.entity(entity).add_child(child);
                    }
                    used += 1;
                }
            }
        }
        // Park the unused tail of the pool.
        for &slot in pool.iter().skip(used) {
            if let Ok((_, _, mut slot_vis)) = glyphs.get_mut(slot) {
                slot_vis.set_if_neq(Visibility::Hidden);
            }
        }
    }
}

/// Handles interactive in-game chat typing (`messagemode` / `messagemode2` / `messagemode3`).
///
/// Quick-voice (`vsay`) menus are handled by [`crate::ui::quickmessage`]; vote keys flow
/// exclusively through the Quake keybind table (`bind F1 "vote yes"`, `bind F2 "vote no"`)
/// and authoritative server `CS_VOTE_*` configstrings.
#[allow(clippy::too_many_arguments)]
pub fn handle_hud_interactive_input_system(
    screen: Res<State<UiScreen>>,
    mut key_messages: MessageReader<KeyboardInput>,
    mut overlays: ResMut<UiOverlays>,
    mut hud: ResMut<HudViewModel>,
    mut chat_writer: MessageWriter<ChatSubmitEvent>,
    mut was_typing: Local<bool>,
    mut editor: Local<crate::ui::chat::ChatLineEditor>,
    keys: Option<Res<ButtonInput<KeyCode>>>,
    mut clipboard: Option<ResMut<bevy_egui::EguiClipboard>>,
) {
    use crate::ui::chat::ChatLineEditor;
    let typing = *screen.get() == UiScreen::InGame
        && !overlays.show_console
        && !overlays.show_settings
        && overlays.show_chat_input;
    let just_opened = typing && !*was_typing;
    *was_typing = typing;
    // `KeyboardInput` is double-buffered and a reader only advances when drained, so always
    // consume it while the prompt is not taking text, and drop the frame it opens on: that
    // frame holds the `T` / `Y` / `U` trigger and any gameplay keys pressed alongside it.
    if !typing || just_opened {
        if just_opened {
            hud.chat_cursor = hud.chat_draft.chars().count();
            editor.reset_browse();
        }
        key_messages.clear();
        return;
    }

    if key_messages.is_empty() {
        return;
    }
    let held = |codes: [KeyCode; 2]| keys.as_deref().is_some_and(|k| k.any_pressed(codes));
    let ctrl = held([KeyCode::ControlLeft, KeyCode::ControlRight]);
    let shift = held([KeyCode::ShiftLeft, KeyCode::ShiftRight]);
    // Active chat input typing capture (`Field_KeyDownEvent` / `Field_CharEvent`).
    let hud = &mut *hud;
    let (draft, cursor) = (&mut hud.chat_draft, &mut hud.chat_cursor);
    ChatLineEditor::clamp(draft, cursor);
    for ev in key_messages.read() {
        if ev.state != ButtonState::Pressed {
            continue;
        }
        let paste = (ctrl
            && matches!(&ev.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("v")))
            || (shift && ev.logical_key == Key::Insert);
        if paste {
            if let Some(text) = clipboard.as_deref_mut().and_then(|c| c.get_text()) {
                ChatLineEditor::insert(draft, cursor, text.lines().next().unwrap_or(""));
            }
            continue;
        }
        match &ev.logical_key {
            Key::Escape => {
                overlays.show_chat_input = false;
                draft.clear();
                *cursor = 0;
            }
            Key::Enter => {
                let text = std::mem::take(draft);
                *cursor = 0;
                let trimmed = text.trim();
                editor.push_history(trimmed);
                if !trimmed.is_empty() {
                    let channel = overlays.chat_channel;
                    // The server echoes the line back as `chat` / `tchat`.
                    chat_writer.write(ChatSubmitEvent {
                        channel,
                        text: trimmed.to_owned(),
                    });
                }
                overlays.show_chat_input = false;
            }
            Key::Backspace => ChatLineEditor::backspace(draft, cursor),
            Key::Delete => ChatLineEditor::delete(draft, *cursor),
            Key::ArrowLeft => *cursor = cursor.saturating_sub(1),
            Key::ArrowRight => {
                *cursor += 1;
                ChatLineEditor::clamp(draft, cursor);
            }
            Key::Home => *cursor = 0,
            Key::End => *cursor = draft.chars().count(),
            Key::ArrowUp => editor.recall(true, draft, cursor),
            Key::ArrowDown => editor.recall(false, draft, cursor),
            Key::Space => ChatLineEditor::insert(draft, cursor, " "),
            Key::Character(s) if !ctrl => ChatLineEditor::insert(draft, cursor, s),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat_app() -> App {
        let mut app = App::new();
        app.add_plugins(bevy::state::app::StatesPlugin)
            .init_state::<UiScreen>()
            .init_resource::<UiOverlays>()
            .init_resource::<HudViewModel>()
            .add_message::<KeyboardInput>()
            .add_message::<ChatSubmitEvent>()
            .add_systems(Update, handle_hud_interactive_input_system);
        app.world_mut()
            .resource_mut::<NextState<UiScreen>>()
            .set(UiScreen::InGame);
        app.update();
        app
    }

    fn type_key(app: &mut App, key_code: KeyCode, text: &str) {
        app.world_mut().write_message(KeyboardInput {
            key_code,
            logical_key: Key::Character(text.into()),
            state: ButtonState::Pressed,
            text: Some(text.into()),
            repeat: false,
            window: Entity::PLACEHOLDER,
        });
    }

    #[test]
    fn opening_chat_does_not_leak_trigger_or_gameplay_keys() {
        let mut app = chat_app();
        // Gameplay frame: W and D held while walking; nobody reads them as text.
        type_key(&mut app, KeyCode::KeyW, "w");
        type_key(&mut app, KeyCode::KeyD, "d");
        app.update();
        // Trigger frame: `T` runs `messagemode`, which opens the prompt this same frame.
        type_key(&mut app, KeyCode::KeyT, "t");
        app.world_mut().resource_mut::<UiOverlays>().show_chat_input = true;
        app.update();
        assert_eq!(app.world().resource::<HudViewModel>().chat_draft, "");
        // Still nothing stale on the next frame (`Messages` double-buffering).
        app.update();
        assert_eq!(app.world().resource::<HudViewModel>().chat_draft, "");

        // Real typing after the prompt is open is captured.
        type_key(&mut app, KeyCode::KeyH, "h");
        type_key(&mut app, KeyCode::KeyI, "i");
        app.update();
        assert_eq!(app.world().resource::<HudViewModel>().chat_draft, "hi");
    }

    fn press_named(app: &mut App, key_code: KeyCode, logical_key: Key) {
        app.world_mut().write_message(KeyboardInput {
            key_code,
            logical_key,
            state: ButtonState::Pressed,
            text: None,
            repeat: false,
            window: Entity::PLACEHOLDER,
        });
    }

    #[test]
    fn chat_prompt_edits_at_the_cursor_and_recalls_history() {
        let mut app = chat_app();
        app.world_mut().resource_mut::<UiOverlays>().show_chat_input = true;
        app.update();
        for (code, ch) in [(KeyCode::KeyA, "a"), (KeyCode::KeyC, "c")] {
            type_key(&mut app, code, ch);
        }
        press_named(&mut app, KeyCode::ArrowLeft, Key::ArrowLeft);
        type_key(&mut app, KeyCode::KeyB, "b");
        app.update();
        let hud = app.world().resource::<HudViewModel>();
        assert_eq!((hud.chat_draft.as_str(), hud.chat_cursor), ("abc", 2));
        press_named(&mut app, KeyCode::Home, Key::Home);
        press_named(&mut app, KeyCode::Delete, Key::Delete);
        press_named(&mut app, KeyCode::End, Key::End);
        app.update();
        let hud = app.world().resource::<HudViewModel>();
        assert_eq!((hud.chat_draft.as_str(), hud.chat_cursor), ("bc", 2));

        press_named(&mut app, KeyCode::Enter, Key::Enter);
        app.update();
        assert!(!app.world().resource::<UiOverlays>().show_chat_input);
        // Reopen: `Up` brings the sent line back.
        app.world_mut().resource_mut::<UiOverlays>().show_chat_input = true;
        app.update();
        press_named(&mut app, KeyCode::ArrowUp, Key::ArrowUp);
        app.update();
        let hud = app.world().resource::<HudViewModel>();
        assert_eq!((hud.chat_draft.as_str(), hud.chat_cursor), ("bc", 2));
    }

    #[test]
    fn round_clock_counts_down_with_limit() {
        assert_eq!(round_clock_secs(60, 600), 540);
        assert_eq!(round_clock_secs(700, 600), 0);
        assert_eq!(round_clock_secs(75, 0), 75);
        assert_eq!(format_clock(540), "09:00");
        assert_eq!(format_clock(75), "01:15");
    }

    #[test]
    fn crosshair_px_scale_uses_virtual_screen_and_divides_ui_scale() {
        let vs_4_3 = VirtualScreen::new(640.0, 480.0, 1.0);
        let vs_1080 = VirtualScreen::new(1920.0, 1080.0, 1.0);
        let vs_21_9 = VirtualScreen::new(2560.0, 1080.0, 1.0);
        assert!((crosshair_px_scale(&vs_4_3, 1.0) - 1.0).abs() < 1e-4);
        assert!((crosshair_px_scale(&vs_1080, 1.0) - 2.25).abs() < 1e-4);
        assert!(
            (crosshair_px_scale(&vs_21_9, 1.0) - crosshair_px_scale(&vs_1080, 1.0)).abs() < 1e-4
        );
        assert!((crosshair_px_scale(&vs_1080, 2.0) - 1.125).abs() < 1e-4);
    }

    #[test]
    fn stock_layout_anchors_to_classic_quadrants() {
        use crate::ui::virtual_screen::{HAnchor, VAnchor};
        let bl = [
            layout::STAMINA_BAR,
            layout::HEALTH_BAR,
            layout::PORTRAIT,
            layout::HEALTH_TEXT,
        ];
        for rect in bl {
            assert_eq!(
                rect.auto_anchor(),
                (HAnchor::Left, VAnchor::Bottom),
                "{rect:?}"
            );
        }
        for rect in [layout::CHARGE_BAR, layout::WEAPON_ICON, layout::AMMO_TEXT] {
            assert_eq!(
                rect.auto_anchor(),
                (HAnchor::Right, VAnchor::Bottom),
                "{rect:?}"
            );
        }
        assert_eq!(
            layout::COMPASS.auto_anchor(),
            (HAnchor::Right, VAnchor::Top)
        );
        // Timer / objective stack under the compass regardless of the window height.
        for rect in [layout::ROUND_TIMER, layout::OBJECTIVE] {
            assert_eq!(rect.auto_anchor().0, HAnchor::Right, "{rect:?}");
            let a = HudAnchor::top_right(rect);
            assert_eq!((a.h, a.v), (HAnchor::Right, VAnchor::Top));
        }
        assert_eq!(
            layout::CENTER.auto_anchor(),
            (HAnchor::Center, VAnchor::Middle)
        );
        assert_eq!(
            layout::CROSSHAIR.auto_anchor(),
            (HAnchor::Center, VAnchor::Middle)
        );
        assert_eq!(layout::POPUPS.auto_anchor().0, HAnchor::Left);
        assert_eq!(
            layout::bar_icon(layout::STAMINA_BAR),
            VRect::new(4.0, 464.0, 12.0, 12.0)
        );
    }

    #[test]
    fn widescreen_hud_keeps_edge_margins() {
        let vs = VirtualScreen::new(2560.0, 1080.0, 1.0);
        let a = HudAnchor::auto(layout::CHARGE_BAR);
        let r = vs.to_screen(a.rect, a.h, a.v);
        assert!((2560.0 - (r.x + r.w) - 4.0 * vs.scale).abs() < 1e-3);
        let c = HudAnchor::auto(layout::CROSSHAIR);
        let r = vs.to_screen(c.rect, c.h, c.v);
        assert!((r.x + r.w * 0.5 - 1280.0).abs() < 1e-3);
    }

    #[test]
    fn health_bar_color_goes_white_to_red() {
        let full = health_bar_color(1.0).to_srgba();
        assert!(full.red > 0.99 && full.green > 0.99 && full.blue > 0.99);
        let empty = health_bar_color(0.0).to_srgba();
        assert!(empty.red > 0.99 && empty.green < 0.01);
    }

    #[test]
    fn dynamic_icons_follow_view_model() {
        let mut hud = HudViewModel {
            weapon_name: "Thompson".to_owned(),
            team: Team::Allies,
            rank: 3,
            ..Default::default()
        };
        assert_eq!(
            dynamic_icon_path(HudDynamicIcon::Weapon, &hud, 1, None),
            "icons/iconw_thompson_1_select"
        );
        assert_eq!(
            dynamic_icon_path(HudDynamicIcon::Class, &hud, 1, None),
            "gfx/limbo/ic_soldier"
        );
        assert_eq!(
            dynamic_icon_path(HudDynamicIcon::Rank, &hud, 1, None),
            "gfx/hud/ranks/rank4"
        );
        assert_eq!(
            dynamic_icon_path(HudDynamicIcon::Crosshair, &hud, 1, None),
            "gfx/2d/crosshairb"
        );
        assert_eq!(
            dynamic_icon_path(HudDynamicIcon::CrosshairAlt, &hud, 1, None),
            "gfx/2d/crosshairb_alt"
        );
        hud.team = Team::Spectator;
        hud.crosshair.visible = false;
        assert_eq!(dynamic_icon_path(HudDynamicIcon::Class, &hud, 1, None), "");
        assert_eq!(
            dynamic_icon_path(HudDynamicIcon::Crosshair, &hud, 1, None),
            ""
        );

        // Mounted gun ammo suppression & Browning -> MG42 fallback on vanilla installs.
        hud.weapon_name = "Browning".to_owned();
        hud.ammo_clip = -1;
        hud.ammo_reserve = -1;
        assert_eq!(
            dynamic_icon_path(HudDynamicIcon::Weapon, &hud, 1, None),
            "icons/iconw_browning_1_select"
        );
        assert_eq!(
            role_text(HudTextRole::Ammo, &hud, &UiOverlays::default()),
            Some(String::new())
        );

        // #383 & #392: single-count (landmines), clip/reserve, and two-magazine akimbo formats.
        hud.weapon_name = "Landmine".to_owned();
        hud.ammo_clip = 7;
        hud.ammo_reserve = -1;
        hud.ammo_akimbo = -1;
        assert_eq!(
            role_text(HudTextRole::Ammo, &hud, &UiOverlays::default()),
            Some("7".to_owned())
        );
        hud.weapon_name = "Thompson".to_owned();
        hud.ammo_clip = 24;
        hud.ammo_reserve = 60;
        assert_eq!(
            role_text(HudTextRole::Ammo, &hud, &UiOverlays::default()),
            Some("24/60".to_owned())
        );
        hud.weapon_name = "Akimbo Colts".to_owned();
        hud.ammo_akimbo = 6;
        hud.ammo_clip = 5;
        hud.ammo_reserve = 32;
        assert_eq!(
            role_text(HudTextRole::Ammo, &hud, &UiOverlays::default()),
            Some("6:5/32".to_owned())
        );
        hud.weapon_name = "Knife".to_owned();
        hud.ammo_clip = -1;
        hud.ammo_reserve = -1;
        hud.ammo_akimbo = -1;
        assert_eq!(
            role_text(HudTextRole::Ammo, &hud, &UiOverlays::default()),
            Some(String::new())
        );
        let mut vanilla_imgs = UiVfsImages::default();
        vanilla_imgs.insert(
            "icons/iconw_mg42_1_select",
            crate::ui::vfs_assets::UiVfsImage::shared(Handle::default(), UVec2::new(64, 32)),
        );
        hud.weapon_name = "Browning".to_owned();
        assert_eq!(
            dynamic_icon_path(HudDynamicIcon::Weapon, &hud, 1, Some(&vanilla_imgs)),
            "icons/iconw_mg42_1_select"
        );
    }

    #[test]
    fn hud_input_does_not_mutate_vote_on_raw_f1_f2() {
        let mut app = App::new();
        app.add_plugins(bevy::state::app::StatesPlugin)
            .init_state::<UiScreen>()
            .init_resource::<ButtonInput<KeyCode>>()
            .init_resource::<UiOverlays>()
            .init_resource::<HudViewModel>()
            .add_message::<KeyboardInput>()
            .add_message::<ChatSubmitEvent>()
            .add_systems(Update, handle_hud_interactive_input_system);

        app.world_mut()
            .resource_mut::<NextState<UiScreen>>()
            .set(UiScreen::InGame);
        app.world_mut().resource_mut::<HudViewModel>().active_vote =
            Some(crate::ui::state::ActiveVote {
                description: "Change map to oasis?".to_owned(),
                yes_votes: 2,
                no_votes: 1,
                time_left_secs: 20.0,
                local_voted: None,
            });
        app.update();

        for key in [KeyCode::F1, KeyCode::F2] {
            {
                let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
                keys.clear();
                keys.press(key);
            }
            app.update();
            let vote = app
                .world()
                .resource::<HudViewModel>()
                .active_vote
                .as_ref()
                .unwrap();
            assert_eq!(vote.yes_votes, 2, "raw {key:?} must not mutate yes_votes");
            assert_eq!(vote.no_votes, 1, "raw {key:?} must not mutate no_votes");
            assert_eq!(
                vote.local_voted, None,
                "raw {key:?} must not mutate local_voted"
            );
        }
    }

    #[test]
    fn offline_map_explorer_hides_combat_hud_root() {
        let mut app = App::new();
        app.add_plugins(bevy::state::app::StatesPlugin)
            .init_state::<UiScreen>()
            .init_resource::<UiOverlays>()
            .init_resource::<HudLayout>()
            .init_resource::<ClientGameSession>()
            .init_resource::<LiveFrame>()
            .add_systems(Update, update_hud_visibility_system);

        let root = app.world_mut().spawn((HudRoot, Visibility::Visible)).id();
        app.world_mut()
            .resource_mut::<NextState<UiScreen>>()
            .set(UiScreen::InGame);
        app.update();
        app.update();

        // Offline map exploration (`!session.is_connected() && !frame.active`) hides combat HUD.
        assert_eq!(
            *app.world().get::<Visibility>(root).unwrap(),
            Visibility::Hidden
        );

        // Active live match/replay frame shows the combat HUD again.
        app.world_mut().resource_mut::<LiveFrame>().active = true;
        app.update();
        assert_eq!(
            *app.world().get::<Visibility>(root).unwrap(),
            Visibility::Visible
        );
    }

    #[test]
    fn cg_hud_scale_syncs_to_hud_view_model_across_full_range() {
        let mut app = App::new();
        let mut store = CvarStore::default();
        store.0.set_f32("cg_hudScale", 1.85).unwrap();
        app.init_resource::<Time>()
            .init_resource::<UiOverlays>()
            .insert_resource(store)
            .init_resource::<HudViewModel>()
            .add_systems(Update, update_hud_metrics_system);

        app.update();
        assert!((app.world().resource::<HudViewModel>().hud_scale - 1.85).abs() < 1e-4);

        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set_f32("cg_hudScale", 0.5)
            .unwrap();
        app.update();
        assert!((app.world().resource::<HudViewModel>().hud_scale - 0.5).abs() < 1e-4);

        // Values outside 0.5..=2.0 clamp cleanly.
        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set_f32("cg_hudScale", 3.5)
            .unwrap();
        app.update();
        assert!((app.world().resource::<HudViewModel>().hud_scale - 2.0).abs() < 1e-4);
    }

    fn glyph_font() -> crate::ui::fonts::LoadedEtFont {
        use crate::ui::fonts::{EtFontInfo, EtGlyph, LoadedEtFont};
        let glyph = EtGlyph {
            height: 8,
            top: 8,
            bottom: 0,
            x_skip: 8,
            image_width: 8,
            image_height: 8,
            uv: [0.0, 0.0, 0.5, 0.5],
            page: "fonts/test_0_27".to_owned(),
        };
        LoadedEtFont {
            info: EtFontInfo {
                glyphs: vec![glyph; 256],
                glyph_scale: 1.0,
                name: "test".to_owned(),
            },
            pages: vec![(Handle::default(), UVec2::new(16, 16))],
        }
    }

    #[test]
    fn bitmap_label_glyphs_are_pooled_not_respawned() {
        let mut app = App::new();
        app.insert_resource(EtVfsFonts {
            hud: Some(glyph_font()),
            ..default()
        })
        .init_resource::<HudViewport>()
        .insert_resource(UiScale(1.0))
        .add_systems(Update, update_hud_bitmap_text_system);
        let label = app
            .world_mut()
            .spawn((
                HudBitmapLabel {
                    role: HudTextRole::Ammo,
                    text: "30".to_owned(),
                    textscale: 0.25,
                    align: Justify::Left,
                    box_size: Vec2::new(40.0, 12.0),
                    color: Color::WHITE,
                },
                Node::default(),
                Visibility::Hidden,
            ))
            .id();
        let slots = |app: &App| -> Vec<Entity> {
            app.world()
                .get::<Children>(label)
                .map(|c| c.to_vec())
                .unwrap_or_default()
        };
        let shown = |app: &App| {
            slots(app)
                .iter()
                .filter(|e| app.world().get::<Visibility>(**e) == Some(&Visibility::Inherited))
                .count()
        };
        app.update();
        let first = slots(&app);
        assert_eq!(first.len(), 4, "shadow + glyph per character");

        // A shorter readout reuses the same entities and parks the tail.
        app.world_mut()
            .get_mut::<HudBitmapLabel>(label)
            .unwrap()
            .text = "9".to_owned();
        app.update();
        assert_eq!(slots(&app), first);
        assert_eq!(shown(&app), 2);

        // A longer one keeps every pooled slot and only appends the missing ones.
        app.world_mut()
            .get_mut::<HudBitmapLabel>(label)
            .unwrap()
            .text = "120".to_owned();
        app.update();
        let grown = slots(&app);
        assert_eq!(grown.len(), 6);
        assert_eq!(&grown[..4], &first[..]);
        assert_eq!(shown(&app), 6);

        // Unchanged text: nothing respawned or re-laid out.
        app.update();
        assert_eq!(slots(&app), grown);
    }

    #[test]
    fn timer_decay_only_reports_visible_expiry() {
        let mut hud = HudViewModel::default();
        hud.crosshair.hitmarker_alpha = 1.0;
        hud.center_print = Some("hello".to_owned());
        hud.center_print_ttl = 1.0;
        assert!(
            !decay_hud_timers(&mut hud, 0.1),
            "plain decay is not a HUD change"
        );
        assert!(hud.crosshair.hitmarker_alpha < 1.0);
        assert!(decay_hud_timers(&mut hud, 1.0), "centre print cleared");
        assert!(hud.center_print.is_none());
        assert!(!decay_hud_timers(&mut hud, 1.0));
    }

    #[test]
    fn chat_rows_compare_without_formatting() {
        let entry = crate::ui::state::ChatEntry {
            channel: ChatChannel::Team,
            sender: "^1Bob".to_owned(),
            message: "hi".to_owned(),
            ttl_secs: 1.0,
        };
        assert!(chat_row_is("^1Bob^7: hi", &entry));
        assert!(!chat_row_is("^1Bob^7: ho", &entry));
        let server = crate::ui::state::ChatEntry {
            sender: String::new(),
            message: "Bob^7: hi".to_owned(),
            ..entry
        };
        assert!(chat_row_is("Bob^7: hi", &server));
    }

    #[test]
    fn hud_chat_feed_includes_console_notify_lines_when_enabled() {
        let mut app = App::new();
        let mut cvars = CvarStore::default();
        let _ = cvars
            .0
            .register("con_drawnotify", "1", etgold_cvar::CvarFlags::TEMP);
        let mut console = crate::ui::console::ConsoleState::default();
        console.push_line("^3[BOT]^7 Merki entered the game");
        let mut hud = HudViewModel::default();
        hud.chat_log.push(crate::ui::state::ChatEntry {
            channel: ChatChannel::Global,
            sender: String::new(),
            message: "Alice^7: ^2hi".to_owned(),
            ttl_secs: 8.0,
        });

        app.insert_resource(cvars)
            .insert_resource(console)
            .insert_resource(hud)
            .add_systems(Update, update_hud_feeds_system);

        let container = app
            .world_mut()
            .spawn((HudChatLogContainer, Node::default()))
            .id();
        app.update();

        let rows = app
            .world()
            .get::<Children>(container)
            .map_or(0, |c| c.len());
        assert_eq!(rows, 2, "notify line + chat line share bottom-middle feed");

        // Disabling `con_drawnotify` removes the notify row while keeping chat.
        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set("con_drawnotify", "0")
            .unwrap();
        app.update();
        let rows = app
            .world()
            .get::<Children>(container)
            .map_or(0, |c| c.len());
        assert_eq!(rows, 1, "only chat row remains when con_drawnotify is 0");
    }
}
