use bevy::prelude::*;

use super::{CompassHudEntities, CompassHudRoot, CompassIconSlotEntities};
use crate::ui::compass::math::{
    COMPASS_ICON_POOL_INITIAL, OBJECTIVE_CAPTION_TITLE, PRIMARY_CARDINALS,
};
use crate::ui::compass_material::{
    CompassMapMaterial, CompassProceduralArt, procedural_player_arrow_image,
    procedural_rim_chevron_image,
};
use crate::ui::{fill_abs, theme};

/// Base logical diameter of the fixed [`CompassIconSlotEntities::pulse_ring`] node (scaled via
/// [`UiTransform`] instead of resizing `Node` at 20 Hz).
pub(super) const PULSE_RING_BASE_DIAMETER: f32 = 32.0;

/// Base logical size of the fixed [`CompassIconSlotEntities::rim_beacon`] node (positioned,
/// scaled, and rotated via [`UiTransform`] instead of mutating `Node::left`/`top` every frame).
pub(super) const RIM_BEACON_BASE_SIZE: f32 = 9.0;

fn abs_box() -> Node {
    Node {
        position_type: PositionType::Absolute,
        ..default()
    }
}

pub(super) fn spawn_icon_slot(commands: &mut Commands, parent: Entity) -> CompassIconSlotEntities {
    let root = commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                left: Val::Px(0.0),
                top: Val::Px(0.0),
                width: Val::Px(0.0),
                height: Val::Px(0.0),
                ..default()
            },
            UiTransform::IDENTITY,
            ZIndex(0),
            Visibility::Hidden,
        ))
        .id();

    let highlight_disc = commands
        .spawn((
            Node {
                border_radius: BorderRadius::MAX,
                ..abs_box()
            },
            BackgroundColor(Color::srgba_u8(10, 14, 10, 185)),
            Visibility::Hidden,
        ))
        .id();

    let highlight_ring = commands
        .spawn((
            Node {
                border: UiRect::all(Val::Px(1.6)),
                border_radius: BorderRadius::MAX,
                ..abs_box()
            },
            BackgroundColor(Color::NONE),
            BorderColor::all(theme::ACCENT_GOLD),
            Visibility::Hidden,
        ))
        .id();

    let pulse_ring = commands
        .spawn((
            Node {
                left: Val::Px(-PULSE_RING_BASE_DIAMETER * 0.5),
                top: Val::Px(-PULSE_RING_BASE_DIAMETER * 0.5),
                width: Val::Px(PULSE_RING_BASE_DIAMETER),
                height: Val::Px(PULSE_RING_BASE_DIAMETER),
                border: UiRect::all(Val::Px(1.5)),
                border_radius: BorderRadius::MAX,
                ..abs_box()
            },
            BackgroundColor(Color::NONE),
            BorderColor::all(theme::ACCENT_GOLD),
            UiTransform::IDENTITY,
            Visibility::Hidden,
        ))
        .id();

    let select_ring = commands
        .spawn((
            Node {
                border: UiRect::all(Val::Px(2.0)),
                border_radius: BorderRadius::MAX,
                ..abs_box()
            },
            BackgroundColor(Color::NONE),
            BorderColor::all(theme::ACCENT_GOLD),
            Visibility::Hidden,
        ))
        .id();

    let art = commands
        .spawn((
            abs_box(),
            ImageNode {
                color: Color::WHITE,
                image_mode: NodeImageMode::Stretch,
                ..default()
            },
            UiTransform::IDENTITY,
            Visibility::Hidden,
        ))
        .id();

    let glyph_text = commands
        .spawn((
            Text::new(""),
            TextFont::from_font_size(FontSize::Px(8.0)),
            TextColor(Color::WHITE),
            TextLayout::no_wrap().with_justify(Justify::Center),
        ))
        .id();

    let glyph_bg = commands
        .spawn((
            Node {
                border: UiRect::all(Val::Px(1.0)),
                border_radius: BorderRadius::MAX,
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                ..abs_box()
            },
            BackgroundColor(Color::WHITE),
            BorderColor::all(Color::BLACK),
            Visibility::Hidden,
        ))
        .add_child(glyph_text)
        .id();

    let rim_beacon = commands
        .spawn((
            Node {
                left: Val::Px(-RIM_BEACON_BASE_SIZE * 0.5),
                top: Val::Px(-RIM_BEACON_BASE_SIZE * 0.5),
                width: Val::Px(RIM_BEACON_BASE_SIZE),
                height: Val::Px(RIM_BEACON_BASE_SIZE),
                ..abs_box()
            },
            ImageNode {
                color: Color::WHITE,
                image_mode: NodeImageMode::Stretch,
                ..default()
            },
            UiTransform::IDENTITY,
            Visibility::Hidden,
        ))
        .id();

    commands.entity(root).add_children(&[
        highlight_disc,
        pulse_ring,
        highlight_ring,
        select_ring,
        art,
        glyph_bg,
        rim_beacon,
    ]);
    commands.entity(parent).add_child(root);

    CompassIconSlotEntities {
        root,
        highlight_disc,
        highlight_ring,
        pulse_ring,
        select_ring,
        art,
        glyph_bg,
        glyph_text,
        rim_beacon,
    }
}

/// Spawns the native `bevy_ui` compass hierarchy and procedural arrow/chevron textures at startup.
pub(in crate::ui::compass) fn spawn_compass_hud_system(
    mut commands: Commands,
    mut images: Option<ResMut<Assets<Image>>>,
    mut materials: Option<ResMut<Assets<CompassMapMaterial>>>,
) {
    if let Some(images) = images.as_deref_mut() {
        let player_arrow = images.add(procedural_player_arrow_image());
        let rim_chevron = images.add(procedural_rim_chevron_image());
        commands.insert_resource(CompassProceduralArt {
            player_arrow,
            rim_chevron,
        });
    }

    let material = materials
        .as_deref_mut()
        .map(|mats| mats.add(CompassMapMaterial::default()));

    let root = commands
        .spawn((
            CompassHudRoot,
            fill_abs(),
            Visibility::Hidden,
            GlobalZIndex(10),
        ))
        .id();

    // Separate root so hiding the minimap never hides a local interaction.
    let prompt_text = commands
        .spawn((
            Text::new(""),
            TextFont::from_font_size(FontSize::Px(12.0)),
            TextColor(theme::TEXT_PARCHMENT),
            TextLayout::no_wrap(),
        ))
        .id();
    let prompt_root = commands
        .spawn((
            Node {
                flex_direction: FlexDirection::Column,
                align_items: AlignItems::Center,
                justify_content: JustifyContent::SpaceEvenly,
                border: UiRect::all(Val::Px(1.0)),
                ..abs_box()
            },
            BackgroundColor(Color::srgba_u8(10, 14, 10, 224)),
            BorderColor::all(theme::ACCENT_GOLD),
            Visibility::Hidden,
            GlobalZIndex(11),
        ))
        .add_child(prompt_text)
        .id();

    let outer = commands.spawn(abs_box()).id();

    let decor = commands
        .spawn((
            fill_abs(),
            ImageNode {
                color: Color::WHITE,
                image_mode: NodeImageMode::Stretch,
                ..default()
            },
            BackgroundColor(Color::NONE),
            ZIndex(0),
        ))
        .id();

    let inner_map = if let Some(mat_handle) = material.clone() {
        commands
            .spawn((abs_box(), MaterialNode(mat_handle), ZIndex(1)))
            .id()
    } else {
        commands
            .spawn((
                Node {
                    border: UiRect::all(Val::Px(1.0)),
                    border_radius: BorderRadius::MAX,
                    ..abs_box()
                },
                BackgroundColor(Color::srgb_u8(0x10, 0x14, 0x0f)),
                BorderColor::all(Color::srgba_u8(128, 128, 128, 160)),
                ZIndex(1),
            ))
            .id()
    };

    let icons_layer = commands.spawn((fill_abs(), ZIndex(2))).id();
    let cardinals_layer = commands.spawn((fill_abs(), ZIndex(3))).id();

    let mut cardinals = [Entity::PLACEHOLDER; 4];
    let mut cardinal_texts = [Entity::PLACEHOLDER; 4];
    for (idx, &(label, _)) in PRIMARY_CARDINALS.iter().enumerate() {
        let color = if label == "N" {
            theme::ACCENT_CRIMSON
        } else {
            Color::srgb_u8(210, 210, 210)
        };
        let text_entity = commands
            .spawn((
                Text::new(label),
                TextFont::from_font_size(FontSize::Px(10.0)),
                TextColor(color),
                TextLayout::no_wrap().with_justify(Justify::Center),
                TextShadow {
                    offset: Vec2::splat(0.8),
                    color: Color::srgba_u8(0, 0, 0, 190),
                },
            ))
            .id();
        let holder = commands
            .spawn((
                Node {
                    position_type: PositionType::Absolute,
                    left: Val::Px(0.0),
                    top: Val::Px(0.0),
                    justify_content: JustifyContent::Center,
                    align_items: AlignItems::Center,
                    ..default()
                },
                UiTransform::IDENTITY,
            ))
            .add_child(text_entity)
            .id();
        commands.entity(cardinals_layer).add_child(holder);
        cardinals[idx] = holder;
        cardinal_texts[idx] = text_entity;
    }

    commands
        .entity(outer)
        .add_children(&[decor, inner_map, icons_layer, cardinals_layer]);

    // Primary-objective caption + "NEXT OBJECTIVE" olive tab directly below the compass bezel.
    let caption_root = commands
        .spawn((abs_box(), ZIndex(4), Visibility::Hidden))
        .id();

    let caption_tab_text = commands
        .spawn((
            Text::new(OBJECTIVE_CAPTION_TITLE),
            TextFont::from_font_size(FontSize::Px(8.0)),
            TextColor(theme::TEXT_MUTED),
            TextLayout::no_wrap(),
        ))
        .id();

    let caption_tab = commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                left: Val::Px(0.0),
                bottom: Val::Percent(100.0),
                padding: UiRect::axes(Val::Px(4.0), Val::Px(1.5)),
                border: UiRect {
                    left: Val::Px(1.0),
                    right: Val::Px(1.0),
                    top: Val::Px(1.0),
                    bottom: Val::Px(0.0),
                },
                ..default()
            },
            BackgroundColor(Color::srgba_u8(62, 74, 65, 214)),
            BorderColor::all(Color::srgba_u8(120, 124, 118, 128)),
        ))
        .add_child(caption_tab_text)
        .id();

    let caption_bar = commands
        .spawn((
            Node {
                width: Val::Px(2.5),
                height: Val::Percent(100.0),
                flex_shrink: 0.0,
                ..default()
            },
            BackgroundColor(theme::ACCENT_GOLD),
        ))
        .id();

    let caption_dot = commands
        .spawn((
            Node {
                width: Val::Px(4.6),
                height: Val::Px(4.6),
                margin: UiRect::axes(Val::Px(3.5), Val::Px(0.0)),
                border_radius: BorderRadius::MAX,
                flex_shrink: 0.0,
                ..default()
            },
            BackgroundColor(theme::ACCENT_GOLD),
        ))
        .id();

    let caption_name = commands
        .spawn((
            Text::new(""),
            TextFont::from_font_size(FontSize::Px(10.0)),
            TextColor(theme::TEXT_PARCHMENT),
            TextLayout::no_wrap(),
            Node {
                flex_grow: 1.0,
                flex_shrink: 1.0,
                overflow: Overflow::clip(),
                margin: UiRect::right(Val::Px(6.0)),
                ..default()
            },
        ))
        .id();

    let caption_dist = commands
        .spawn((
            Text::new(""),
            TextFont::from_font_size(FontSize::Px(10.0)),
            TextColor(Color::srgb_u8(0xb6, 0xba, 0xb4)),
            TextLayout::no_wrap(),
            Node {
                flex_shrink: 0.0,
                margin: UiRect::right(Val::Px(5.0)),
                ..default()
            },
        ))
        .id();

    let caption_body = commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                left: Val::Px(0.0),
                top: Val::Px(0.0),
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::Center,
                border: UiRect::all(Val::Px(1.0)),
                ..default()
            },
            BackgroundColor(Color::srgba_u8(10, 14, 10, 188)),
            BorderColor::all(Color::srgba_u8(120, 124, 118, 128)),
        ))
        .add_children(&[caption_bar, caption_dot, caption_name, caption_dist])
        .id();

    commands
        .entity(caption_root)
        .add_children(&[caption_tab, caption_body]);
    commands.entity(root).add_children(&[outer, caption_root]);

    let mut icon_pool = Vec::with_capacity(COMPASS_ICON_POOL_INITIAL);
    for _ in 0..COMPASS_ICON_POOL_INITIAL {
        icon_pool.push(spawn_icon_slot(&mut commands, icons_layer));
    }

    commands.insert_resource(CompassHudEntities {
        root,
        outer,
        decor,
        inner_map,
        icons_layer,
        cardinals_layer,
        cardinals,
        cardinal_texts,
        prompt_root,
        prompt_text,
        caption_root,
        caption_tab_text,
        caption_bar,
        caption_dot,
        caption_name,
        caption_dist,
        material,
        icon_pool,
    });
}
