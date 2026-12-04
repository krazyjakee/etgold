use bevy::prelude::*;
use etgold_cgame::territory::FireteamRallyStatus;

use crate::ui::fill_abs;
use crate::ui::hud::HudAnchor;
use crate::ui::theme;
use crate::ui::vfs_assets::build_alpha_weighted_mip_image;
use crate::ui::virtual_screen::VirtualScreen;

use super::super::MAX_FIRETEAM_MEMBERS;

/// Native `bevy_ui` health status colour (`FT_STATUS_COLOR_*`, `FT_HEALTH_*`).
#[must_use]
pub const fn status_bevy_color(health: i32) -> Color {
    if health <= 0 {
        theme::ACCENT_CRIMSON
    } else if health < 40 {
        Color::srgb_u8(0xe8, 0x9a, 0x2a)
    } else if health < 80 {
        theme::ACCENT_GOLD
    } else {
        Color::WHITE
    }
}

/// Formats the compact squad-rally status row for native `bevy_ui` (`Color` variant of
/// [`super::super::format_rally_status_row`]).
#[must_use]
pub fn format_rally_status_bevy(
    status: Option<FireteamRallyStatus>,
    team_has_rally_region: bool,
) -> Option<(String, Color)> {
    const COMPAT_GREEN: Color = Color::srgb_u8(0x4e, 0xa6, 0x4e);
    if let Some(s) = status {
        if s.active && s.enemy_blocked {
            return Some(("RALLY BLOCKED".to_owned(), theme::ACCENT_GOLD));
        }
        if s.active {
            let mins = s.time_left_secs / 60;
            let secs = s.time_left_secs % 60;
            let text = if s.max_spawns > 0 {
                format!(
                    "RALLY: {}/{} · {mins}:{secs:02}",
                    s.remaining_spawns, s.max_spawns
                )
            } else {
                format!("RALLY: {} · {mins}:{secs:02}", s.remaining_spawns)
            };
            return Some((text, COMPAT_GREEN));
        }
        if s.cooldown_secs > 0 {
            let mins = s.cooldown_secs / 60;
            let secs = s.cooldown_secs % 60;
            return Some((format!("RALLY CD {mins}:{secs:02}"), theme::TEXT_MUTED));
        }
        return None;
    }
    if team_has_rally_region {
        return Some(("RALLY: ACTIVE".to_owned(), COMPAT_GREEN));
    }
    None
}

/// Computes the screen-space `(left, top, max_width, text_scale)` for the compact fireteam box.
#[must_use]
pub fn fireteam_overlay_geometry(anchor: HudAnchor, vs: &VirtualScreen) -> (f32, f32, f32, f32) {
    let r = vs.to_screen(anchor.rect, anchor.h, anchor.v);
    let ts = (vs.scale / 2.0).clamp(0.6, 2.0);
    (r.x, r.y, r.w.max(120.0), ts)
}

/// Builds a crisp 32x32 anti-aliased white diamond with dark outline when `sprites/fireteam` is
/// missing.
#[must_use]
pub fn procedural_fireteam_diamond_image() -> Image {
    const SIZE: u32 = 32;
    const HALF: f32 = SIZE as f32 * 0.5;
    const RADIUS: f32 = 11.0;
    const OUTLINE: f32 = 2.0;
    const AA: f32 = 1.15;

    let mut data = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let px = (x as f32 + 0.5 - HALF).abs();
            let py = (y as f32 + 0.5 - HALF).abs();
            // L1 norm scaled by 1/sqrt(2) gives Euclidean distance to the diamond edges.
            let d_fill = (px + py - RADIUS) * std::f32::consts::FRAC_1_SQRT_2;
            let d_outer = d_fill - OUTLINE;
            let fill_cov = (0.5 - d_fill / AA).clamp(0.0, 1.0);
            let outer_cov = (0.5 - d_outer / AA).clamp(0.0, 1.0);
            let out_a = (outer_cov - fill_cov).max(0.0);
            let total_a = fill_cov + out_a;
            if total_a <= 0.002 {
                data.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let shade = ((fill_cov * 255.0) / total_a).clamp(0.0, 255.0).round() as u8;
            let alpha = (total_a * 255.0).clamp(0.0, 255.0).round() as u8;
            data.extend_from_slice(&[shade, shade, shade, alpha]);
        }
    }
    let rgba = image::RgbaImage::from_raw(SIZE, SIZE, data).expect("exact diamond RGBA buffer");
    build_alpha_weighted_mip_image(rgba)
}

/// Procedural fallback art for overhead fireteam sprites when `sprites/fireteam` is unavailable.
#[derive(Resource, Clone)]
pub struct FireteamProceduralArt {
    /// White diamond with dark border (tinted per member selection state).
    pub diamond: Handle<Image>,
}

/// Marker on the native `bevy_ui` compact fireteam overlay root.
#[derive(Component)]
pub struct FireteamOverlayRoot;

/// Marker on the native `bevy_ui` overhead fireteam sprites root.
#[derive(Component)]
pub struct FireteamSpritesRoot;

#[derive(Clone, Copy)]
pub(super) struct FireteamRowEntities {
    pub(super) row: Entity,
    pub(super) prefix: Entity,
    pub(super) class_icon: Entity,
    pub(super) class_code: Entity,
    pub(super) latched_arrow: Entity,
    pub(super) latched_icon: Entity,
    pub(super) latched_code: Entity,
    pub(super) name: Entity,
    pub(super) health_text: Entity,
    pub(super) health_bar: Entity,
    pub(super) health_bar_fill: Entity,
    pub(super) location: Entity,
}

/// Entity handles of the pre-spawned native `bevy_ui` compact fireteam overlay.
#[derive(Resource)]
pub(in crate::ui::fireteam) struct FireteamHudEntities {
    pub(super) root: Entity,
    pub(super) panel: Entity,
    pub(super) header_row: Entity,
    pub(super) header_icon: Entity,
    pub(super) header_title: Entity,
    pub(super) header_private: Entity,
    pub(super) rows: [FireteamRowEntities; MAX_FIRETEAM_MEMBERS],
    pub(super) rally: Entity,
}

/// Entity handles of the pre-spawned native `bevy_ui` overhead fireteam sprites.
#[derive(Resource)]
pub(in crate::ui::fireteam) struct FireteamSpriteEntities {
    pub(super) root: Entity,
    pub(super) slots: [Entity; MAX_FIRETEAM_MEMBERS],
}

fn spawn_row(commands: &mut Commands, parent: Entity) -> FireteamRowEntities {
    let row = commands
        .spawn((
            Node {
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::Center,
                column_gap: Val::Px(3.5),
                padding: UiRect::axes(Val::Px(2.0), Val::Px(0.5)),
                display: Display::None,
                ..default()
            },
            BackgroundColor(Color::NONE),
        ))
        .id();

    let prefix = commands
        .spawn((
            Text::new(" "),
            TextFont::from_font_size(FontSize::Px(11.0)),
            TextColor(theme::ACCENT_GOLD),
            TextLayout::no_wrap(),
        ))
        .id();

    let class_icon = commands
        .spawn((
            Node {
                width: Val::Px(14.0),
                height: Val::Px(14.0),
                flex_shrink: 0.0,
                display: Display::None,
                ..default()
            },
            ImageNode {
                color: Color::WHITE,
                image_mode: NodeImageMode::Stretch,
                ..default()
            },
        ))
        .id();

    let class_code = commands
        .spawn((
            Text::new(""),
            TextFont::from_font_size(FontSize::Px(11.0)),
            TextColor(theme::ACCENT_GOLD),
            TextLayout::no_wrap(),
            Node {
                display: Display::None,
                ..default()
            },
        ))
        .id();

    let latched_arrow = commands
        .spawn((
            Text::new("->"),
            TextFont::from_font_size(FontSize::Px(10.0)),
            TextColor(theme::TEXT_MUTED),
            TextLayout::no_wrap(),
            Node {
                display: Display::None,
                ..default()
            },
        ))
        .id();

    let latched_icon = commands
        .spawn((
            Node {
                width: Val::Px(14.0),
                height: Val::Px(14.0),
                flex_shrink: 0.0,
                display: Display::None,
                ..default()
            },
            ImageNode {
                color: Color::WHITE,
                image_mode: NodeImageMode::Stretch,
                ..default()
            },
        ))
        .id();

    let latched_code = commands
        .spawn((
            Text::new(""),
            TextFont::from_font_size(FontSize::Px(11.0)),
            TextColor(theme::ACCENT_GOLD),
            TextLayout::no_wrap(),
            Node {
                display: Display::None,
                ..default()
            },
        ))
        .id();

    let name = commands
        .spawn((
            Text::new(""),
            TextFont::from_font_size(FontSize::Px(11.0)),
            TextColor(theme::TEXT_PARCHMENT),
            TextLayout::no_wrap(),
        ))
        .id();

    let health_text = commands
        .spawn((
            Text::new(""),
            TextFont::from_font_size(FontSize::Px(11.0)),
            TextColor(Color::WHITE),
            TextLayout::no_wrap(),
            Node {
                display: Display::None,
                ..default()
            },
        ))
        .id();

    let health_bar_fill = commands
        .spawn((
            Node {
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                ..default()
            },
            BackgroundColor(Color::WHITE),
        ))
        .id();

    let health_bar = commands
        .spawn((
            Node {
                width: Val::Px(28.0),
                height: Val::Px(6.0),
                flex_shrink: 0.0,
                display: Display::None,
                ..default()
            },
            BackgroundColor(Color::srgba_u8(0, 0, 0, 160)),
        ))
        .add_child(health_bar_fill)
        .id();

    let location = commands
        .spawn((
            Text::new(""),
            TextFont::from_font_size(FontSize::Px(11.0)),
            TextColor(theme::TEXT_MUTED),
            TextLayout::no_wrap(),
        ))
        .id();

    commands.entity(row).add_children(&[
        prefix,
        class_icon,
        class_code,
        latched_arrow,
        latched_icon,
        latched_code,
        name,
        health_text,
        health_bar,
        location,
    ]);
    commands.entity(parent).add_child(row);

    FireteamRowEntities {
        row,
        prefix,
        class_icon,
        class_code,
        latched_arrow,
        latched_icon,
        latched_code,
        name,
        health_text,
        health_bar,
        health_bar_fill,
        location,
    }
}

/// Spawns the native `bevy_ui` compact fireteam box and overhead sprite pool at startup.
pub(in crate::ui::fireteam) fn spawn_fireteam_hud_system(
    mut commands: Commands,
    mut images: Option<ResMut<Assets<Image>>>,
) {
    if let Some(images) = images.as_deref_mut() {
        let diamond = images.add(procedural_fireteam_diamond_image());
        commands.insert_resource(FireteamProceduralArt { diamond });
    }

    // 1. Compact fireteam overlay box (`GlobalZIndex(11)`).
    let root = commands
        .spawn((
            FireteamOverlayRoot,
            fill_abs(),
            Visibility::Hidden,
            GlobalZIndex(11),
        ))
        .id();

    let panel = commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                flex_direction: FlexDirection::Column,
                row_gap: Val::Px(1.5),
                padding: UiRect::axes(Val::Px(5.0), Val::Px(3.0)),
                border: UiRect::all(Val::Px(1.0)),
                overflow: Overflow::clip(),
                ..default()
            },
            BackgroundColor(Color::srgba_u8(0x29, 0x33, 0x2b, 128)),
            BorderColor::all(Color::srgba_u8(136, 136, 136, 136)),
        ))
        .id();

    let header_icon = commands
        .spawn((
            Node {
                width: Val::Px(12.0),
                height: Val::Px(12.0),
                flex_shrink: 0.0,
                display: Display::None,
                ..default()
            },
            ImageNode {
                color: Color::WHITE,
                image_mode: NodeImageMode::Stretch,
                ..default()
            },
        ))
        .id();

    let header_title = commands
        .spawn((
            Text::new(""),
            TextFont::from_font_size(FontSize::Px(10.5)),
            TextColor(theme::ACCENT_GOLD),
            TextLayout::no_wrap(),
        ))
        .id();

    let header_private = commands
        .spawn((
            Text::new("(private)"),
            TextFont::from_font_size(FontSize::Px(9.5)),
            TextColor(theme::TEXT_MUTED),
            TextLayout::no_wrap(),
            Node {
                display: Display::None,
                ..default()
            },
        ))
        .id();

    let header_row = commands
        .spawn(Node {
            flex_direction: FlexDirection::Row,
            align_items: AlignItems::Center,
            column_gap: Val::Px(4.0),
            ..default()
        })
        .add_children(&[header_icon, header_title, header_private])
        .id();

    commands.entity(panel).add_child(header_row);

    let mut rows = [FireteamRowEntities {
        row: Entity::PLACEHOLDER,
        prefix: Entity::PLACEHOLDER,
        class_icon: Entity::PLACEHOLDER,
        class_code: Entity::PLACEHOLDER,
        latched_arrow: Entity::PLACEHOLDER,
        latched_icon: Entity::PLACEHOLDER,
        latched_code: Entity::PLACEHOLDER,
        name: Entity::PLACEHOLDER,
        health_text: Entity::PLACEHOLDER,
        health_bar: Entity::PLACEHOLDER,
        health_bar_fill: Entity::PLACEHOLDER,
        location: Entity::PLACEHOLDER,
    }; MAX_FIRETEAM_MEMBERS];
    for slot in &mut rows {
        *slot = spawn_row(&mut commands, panel);
    }

    let rally = commands
        .spawn((
            Text::new(""),
            TextFont::from_font_size(FontSize::Px(9.5)),
            TextColor(theme::TEXT_MUTED),
            TextLayout::no_wrap(),
            Node {
                margin: UiRect::top(Val::Px(1.0)),
                display: Display::None,
                ..default()
            },
        ))
        .id();
    commands.entity(panel).add_child(rally);
    commands.entity(root).add_child(panel);

    commands.insert_resource(FireteamHudEntities {
        root,
        panel,
        header_row,
        header_icon,
        header_title,
        header_private,
        rows,
        rally,
    });

    // 2. Overhead 3D-projected fireteam sprites (`GlobalZIndex(8)`, behind HUD & scope lenses).
    let sprites_root = commands
        .spawn((
            FireteamSpritesRoot,
            fill_abs(),
            Visibility::Hidden,
            GlobalZIndex(8),
        ))
        .id();
    let mut slots = [Entity::PLACEHOLDER; MAX_FIRETEAM_MEMBERS];
    for slot in &mut slots {
        let e = commands
            .spawn((
                Node {
                    position_type: PositionType::Absolute,
                    display: Display::None,
                    ..default()
                },
                ImageNode {
                    color: Color::WHITE,
                    image_mode: NodeImageMode::Stretch,
                    ..default()
                },
                Visibility::Hidden,
            ))
            .id();
        commands.entity(sprites_root).add_child(e);
        *slot = e;
    }
    commands.insert_resource(FireteamSpriteEntities {
        root: sprites_root,
        slots,
    });
}
