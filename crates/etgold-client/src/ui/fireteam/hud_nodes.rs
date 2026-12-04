//! Native `bevy_ui` compact fireteam overlay box and 3D-projected overhead fireteam sprites.
//!
//! Replaces the always-on egui fireteam HUD elements so pure gameplay with an active fireteam
//! executes zero `bevy_egui` work.

use bevy::ecs::system::SystemParam;
use bevy::image::TRANSPARENT_IMAGE_HANDLE;
use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use etgold_cgame::territory::FireteamRallyStatus;
use etgold_cgame::{CGameModule, PlayerClass as CgClass, Team as CgTeam};
use etgold_cvar::{EtColor, parse_color_spans};
use glam::Vec3;

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::viewmodels::ui_class;
use crate::ui::command_map::CommandMapData;
use crate::ui::hud::HudAnchor;
use crate::ui::hud_layout::HudLayout;
use crate::ui::state::{CvarStore, FireteamViewModel, HudViewModel, UiOverlays, UiScreen};
use crate::ui::theme;
use crate::ui::vfs_assets::{
    UiVfsImages, build_alpha_weighted_mip_image, class_icon_path, fireteam_icon_path,
};
use crate::ui::virtual_screen::VirtualScreen;

use super::commands::FireteamUiState;
use super::overlay::{
    FIRETEAM_ICON_PATHS, FormattedFireteamRow, RowFormatKey, cg_class_slot, fireteam_hud_scale,
    fireteam_sprite_z_offset, format_fireteam_rows, rows_signature,
};
use super::{
    ET_PLAYER, FIRETEAM_RECT, FT_COLORLESS_NAME, FT_HEALTH_TEXT, FT_LATCHED_CLASS,
    FT_MINI_HEALTH_BAR, FT_NO_HEADER, FT_SPAWN_POINT, FT_SPAWN_POINT_LOC, FT_STATUS_COLOR_NAME,
    FT_STATUS_COLOR_ROW, FireteamRow, FireteamTable, MAX_FIRETEAM_MEMBERS, STAT_HEALTH, build_rows,
    fireteam_of, parse_color,
};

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
/// [`super::format_rally_status_row`]).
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
struct FireteamRowEntities {
    row: Entity,
    prefix: Entity,
    class_icon: Entity,
    class_code: Entity,
    latched_arrow: Entity,
    latched_icon: Entity,
    latched_code: Entity,
    name: Entity,
    health_text: Entity,
    health_bar: Entity,
    health_bar_fill: Entity,
    location: Entity,
}

/// Entity handles of the pre-spawned native `bevy_ui` compact fireteam overlay.
#[derive(Resource)]
pub(super) struct FireteamHudEntities {
    root: Entity,
    panel: Entity,
    header_row: Entity,
    header_icon: Entity,
    header_title: Entity,
    header_private: Entity,
    rows: [FireteamRowEntities; MAX_FIRETEAM_MEMBERS],
    rally: Entity,
}

/// Entity handles of the pre-spawned native `bevy_ui` overhead fireteam sprites.
#[derive(Resource)]
pub(super) struct FireteamSpriteEntities {
    root: Entity,
    slots: [Entity; MAX_FIRETEAM_MEMBERS],
}

fn fill_abs() -> Node {
    Node {
        position_type: PositionType::Absolute,
        left: Val::Px(0.0),
        top: Val::Px(0.0),
        width: Val::Percent(100.0),
        height: Val::Percent(100.0),
        ..default()
    }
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
pub(super) fn spawn_fireteam_hud_system(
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

#[derive(Default, PartialEq)]
struct QuakeTextKey {
    text: String,
    color_bits: [u32; 4],
    font_px_bits: u32,
}

impl QuakeTextKey {
    fn new(text: &str, color: Color, font_px: f32) -> Self {
        let s = color.to_srgba();
        Self {
            text: text.to_owned(),
            color_bits: [
                s.red.to_bits(),
                s.green.to_bits(),
                s.blue.to_bits(),
                s.alpha.to_bits(),
            ],
            font_px_bits: font_px.to_bits(),
        }
    }

    fn matches(&self, text: &str, color: Color, font_px: f32) -> bool {
        let s = color.to_srgba();
        self.text == text
            && self.font_px_bits == font_px.to_bits()
            && self.color_bits
                == [
                    s.red.to_bits(),
                    s.green.to_bits(),
                    s.blue.to_bits(),
                    s.alpha.to_bits(),
                ]
    }
}

/// Cached rows, formatted strings, image handles, and per-row Quake-span invalidation keys for
/// [`update_fireteam_hud_system`].
#[derive(Default)]
pub(super) struct FireteamNativeCache {
    rows_key: Option<u64>,
    rows: Vec<FireteamRow>,
    formatted_rows: Vec<FormattedFireteamRow>,
    row_fmt_key: Option<RowFormatKey>,
    header_source: String,
    header_text: String,
    class_synced: bool,
    class_handles: [Option<Handle<Image>>; 5],
    ft_key: Option<(Option<u8>, String)>,
    ft_handle: Option<Handle<Image>>,
    name_keys: [QuakeTextKey; MAX_FIRETEAM_MEMBERS],
    loc_keys: [QuakeTextKey; MAX_FIRETEAM_MEMBERS],
}

/// Read-only gameplay inputs grouped for [`update_fireteam_hud_system`].
#[derive(SystemParam)]
pub(super) struct FireteamHudReadParams<'w, 's> {
    windows: Query<'w, 's, &'static Window, With<PrimaryWindow>>,
    ui_scale: Option<Res<'w, UiScale>>,
    screen: Res<'w, State<UiScreen>>,
    overlays: Res<'w, UiOverlays>,
    debriefing: Option<Res<'w, crate::ui::debriefing::DebriefingState>>,
    frame: Res<'w, LiveFrame>,
    session: Res<'w, ClientGameSession>,
    cvars: Res<'w, CvarStore>,
    hud: Option<Res<'w, HudViewModel>>,
    layout: Option<Res<'w, HudLayout>>,
    map: Res<'w, CommandMapData>,
    images: Res<'w, UiVfsImages>,
    fallback: Res<'w, FireteamViewModel>,
    table: Res<'w, FireteamTable>,
    ui_state: Res<'w, FireteamUiState>,
}

/// Disjoint per-component UI queries for [`update_fireteam_hud_system`].
#[derive(SystemParam)]
pub(super) struct FireteamHudUiQueries<'w, 's> {
    nodes: Query<'w, 's, &'static mut Node>,
    vis: Query<'w, 's, &'static mut Visibility>,
    bgs: Query<'w, 's, &'static mut BackgroundColor>,
    images: Query<'w, 's, &'static mut ImageNode>,
    texts: Query<
        'w,
        's,
        (
            &'static mut Text,
            &'static mut TextFont,
            &'static mut TextColor,
        ),
    >,
    children: Query<'w, 's, &'static Children>,
}

fn set_display(node: &mut Node, visible: bool) {
    let target = if visible {
        Display::Flex
    } else {
        Display::None
    };
    if node.display != target {
        node.display = target;
    }
}

#[allow(clippy::too_many_arguments)]
fn sync_quake_text_slot(
    commands: &mut Commands,
    entity: Entity,
    text: &str,
    default_color: Color,
    font_px: f32,
    cache_key: &mut QuakeTextKey,
    texts: &mut Query<(&mut Text, &mut TextFont, &mut TextColor)>,
    children_q: &Query<&Children>,
) {
    if cache_key.matches(text, default_color, font_px) {
        return;
    }
    *cache_key = QuakeTextKey::new(text, default_color, font_px);
    if children_q.get(entity).is_ok() {
        commands.entity(entity).despawn_related::<Children>();
    }
    if !text.contains('^') {
        if let Ok((mut txt, mut font, mut col)) = texts.get_mut(entity) {
            txt.0.clear();
            txt.0.push_str(text);
            font.font_size = FontSize::Px(font_px);
            col.0 = default_color;
        }
        return;
    }
    if let Ok((mut txt, mut font, mut col)) = texts.get_mut(entity) {
        txt.0.clear();
        font.font_size = FontSize::Px(font_px);
        col.0 = default_color;
    }
    let spans = parse_color_spans(text);
    commands.entity(entity).with_children(|parent| {
        for span in spans {
            let color = if span.color == EtColor::WHITE {
                default_color
            } else {
                theme::et_color_to_bevy(span.color)
            };
            parent.spawn((
                TextSpan::new(span.text),
                TextFont::from_font_size(FontSize::Px(font_px)),
                TextColor(color),
            ));
        }
    });
}

/// Updates the native `bevy_ui` compact fireteam overlay box every frame without touching egui.
#[allow(clippy::too_many_lines)]
pub(super) fn update_fireteam_hud_system(
    mut commands: Commands,
    params: FireteamHudReadParams<'_, '_>,
    entities: Option<Res<FireteamHudEntities>>,
    mut ui: FireteamHudUiQueries<'_, '_>,
    mut cache: Local<FireteamNativeCache>,
) {
    let Some(entities) = entities.as_deref() else {
        return;
    };
    let cache = &mut *cache;
    if params.images.is_changed() {
        cache.class_synced = false;
        cache.ft_key = None;
    }
    if params.map.is_changed() {
        cache.rows_key = None;
        cache.row_fmt_key = None;
    }

    if *params.screen.get() != UiScreen::InGame {
        if let Ok(mut vis) = ui.vis.get_mut(entities.root) {
            vis.set_if_neq(Visibility::Hidden);
        }
        return;
    }

    let state = &params.session.cgame.state;
    let cv_i = |n: &str, d: i32| params.cvars.0.get_i32(n).unwrap_or(d);
    let fireteams = params.table.fireteams(state);
    let ft = fireteam_of(&fireteams, state.local_client_num);
    let debrief_open = params.debriefing.as_deref().is_some_and(|d| d.show);
    let ft_placement = params
        .layout
        .as_deref()
        .map_or(Some(HudAnchor::auto(FIRETEAM_RECT)), |l| {
            l.place("fireteam", FIRETEAM_RECT)
        });
    let has_rows = if params.frame.active {
        ft.is_some_and(|f| !f.members.is_empty())
    } else {
        !params.fallback.members.is_empty()
    };
    let draw_overlay = has_rows
        && !params.overlays.show_limbo
        && !params.overlays.show_scoreboard
        && !debrief_open
        && ft_placement.is_some();

    if !draw_overlay {
        if let Ok(mut vis) = ui.vis.get_mut(entities.root) {
            vis.set_if_neq(Visibility::Hidden);
        }
        return;
    }

    let style = cv_i("cg_fireteamOverlayStyle", FT_HEALTH_TEXT);
    let ft_name: &str = ft.map_or(params.fallback.fireteam_name.as_str(), |f| f.name.as_str());
    let name_max = cv_i("cg_fireteamNameMaxChars", 0).max(0) as usize;
    let name_align = cv_i("cg_fireteamNameAlign", 0);
    let fmt_style =
        style & (FT_COLORLESS_NAME | FT_STATUS_COLOR_NAME | FT_SPAWN_POINT | FT_SPAWN_POINT_LOC);
    let sp = state.limbo.selected_spawn_point;
    let spawn_name: &str = if fmt_style & (FT_SPAWN_POINT | FT_SPAWN_POINT_LOC) != 0 {
        sp.checked_sub(1)
            .and_then(|slot| state.spawn_points.get(&slot))
            .map_or("Auto Pick", |s| s.name.as_str())
    } else {
        ""
    };

    let mut fallback_rows: Vec<FireteamRow> = Vec::new();
    let mut fallback_formatted: Vec<FormattedFireteamRow> = Vec::new();
    let use_live_rows = params.frame.active;
    if use_live_rows {
        let ps = params.session.cgame.prediction.predicted_player_state();
        let local_health = Some(ps.stats.get(STAT_HEALTH).copied().map_or(0, i32::from));
        let loc_flags = cv_i("cg_locations", 3);
        let loc_max = cv_i("cg_locationMaxChars", 0).max(0) as usize;
        let key = rows_signature(
            state,
            &fireteams,
            loc_flags,
            loc_max,
            &params.ui_state.selected,
            local_health,
        );
        let rows_rebuilt = if cache.rows_key != Some(key) {
            cache.rows = build_rows(
                state,
                &fireteams,
                &params.map.locations,
                loc_flags,
                loc_max,
                &params.ui_state.selected,
                local_health,
            );
            cache.rows_key = Some(key);
            true
        } else {
            false
        };
        let fmt_stale = rows_rebuilt
            || cache.row_fmt_key.as_ref().is_none_or(|k| {
                k.rows_key != key
                    || k.fmt_style != fmt_style
                    || k.name_max != name_max
                    || k.name_align != name_align
                    || k.selected_spawn_point != sp
                    || k.spawn_name != spawn_name
            });
        if fmt_stale {
            format_fireteam_rows(
                &mut cache.formatted_rows,
                &cache.rows,
                style,
                name_max,
                name_align,
                spawn_name,
            );
            cache.row_fmt_key = Some(RowFormatKey {
                rows_key: key,
                fmt_style,
                name_max,
                name_align,
                selected_spawn_point: sp,
                spawn_name: spawn_name.to_owned(),
            });
        }
    } else {
        fallback_rows = params
            .fallback
            .members
            .iter()
            .enumerate()
            .map(|(i, m)| FireteamRow {
                client: i as i32,
                name: m.name.clone(),
                class: CgClass::from_i32(m.class as i32).unwrap_or_default(),
                latched_class: CgClass::from_i32(m.class as i32).unwrap_or_default(),
                health: m.health,
                location: m.location.clone(),
                leader: m.is_leader,
                selected: false,
                is_local: false,
            })
            .collect();
        format_fireteam_rows(
            &mut fallback_formatted,
            &fallback_rows,
            style,
            name_max,
            name_align,
            spawn_name,
        );
    }

    let (rows, formatted_rows): (&[FireteamRow], &[FormattedFireteamRow]) = if use_live_rows {
        (&cache.rows, &cache.formatted_rows)
    } else {
        (&fallback_rows, &fallback_formatted)
    };
    if rows.is_empty() {
        if let Ok(mut vis) = ui.vis.get_mut(entities.root) {
            vis.set_if_neq(Visibility::Hidden);
        }
        return;
    }

    let Some(anchor) = ft_placement else {
        return;
    };
    if let Ok(mut vis) = ui.vis.get_mut(entities.root) {
        vis.set_if_neq(Visibility::Visible);
    }

    // Sync cached VFS handles for class icons and the fireteam badge.
    if cache.header_text.is_empty() || cache.header_source != ft_name {
        cache.header_source.clear();
        cache.header_source.push_str(ft_name);
        cache.header_text.clear();
        cache.header_text.push_str("FIRETEAM: ");
        for ch in ft_name.chars() {
            cache.header_text.push(ch.to_ascii_uppercase());
        }
    }
    if !cache.class_synced {
        for (slot, class) in cache.class_handles.iter_mut().zip([
            CgClass::Soldier,
            CgClass::Medic,
            CgClass::Engineer,
            CgClass::FieldOps,
            CgClass::CovertOps,
        ]) {
            *slot = params
                .images
                .get(class_icon_path(ui_class(class)))
                .map(|img| img.handle.clone());
        }
        cache.class_synced = true;
    }
    let ft_id = ft.map(|f| f.id);
    let ft_stale = cache
        .ft_key
        .as_ref()
        .is_none_or(|(id, name)| *id != ft_id || (ft_id.is_none() && name != ft_name));
    if ft_stale {
        cache.ft_handle = match ft.and_then(|f| FIRETEAM_ICON_PATHS.get(usize::from(f.id))) {
            Some(path) => params.images.get(path),
            None => ft
                .map(|f| format!("gfx/hud/fireteam/fireteam{}", u32::from(f.id) + 1))
                .or_else(|| fireteam_icon_path(ft_name))
                .and_then(|p| params.images.get(&p)),
        }
        .map(|img| img.handle.clone());
        cache.ft_key = Some((
            ft_id,
            if ft_id.is_none() {
                ft_name.to_owned()
            } else {
                String::new()
            },
        ));
    }

    let (win_w, win_h) = params
        .windows
        .single()
        .map_or((1920.0, 1080.0), |w| (w.width(), w.height()));
    let inv = 1.0 / params.ui_scale.as_deref().map_or(1.0, |s| s.0).max(0.01);
    let hud_scale = fireteam_hud_scale(&params.cvars.0, params.hud.as_deref());
    let vs = VirtualScreen::new(win_w, win_h, hud_scale);
    let (px_x, px_y, max_w, ts) = fireteam_overlay_geometry(anchor, &vs);

    // Panel geometry.
    if let Ok(mut node) = ui.nodes.get_mut(entities.panel) {
        let l = Val::Px(px_x * inv);
        let t = Val::Px(px_y * inv);
        let mw = Val::Px(max_w * inv);
        let pad = UiRect::axes(Val::Px(5.0 * inv), Val::Px(3.0 * inv));
        let gap = Val::Px(1.5 * inv);
        if node.left != l
            || node.top != t
            || node.max_width != mw
            || node.padding != pad
            || node.row_gap != gap
        {
            node.left = l;
            node.top = t;
            node.max_width = mw;
            node.padding = pad;
            node.row_gap = gap;
        }
    }

    // Header row (`FT_NO_HEADER`).
    let show_header = style & FT_NO_HEADER == 0;
    if let Ok(mut node) = ui.nodes.get_mut(entities.header_row) {
        set_display(&mut node, show_header);
    }
    if show_header {
        if let Ok(mut node) = ui.nodes.get_mut(entities.header_icon) {
            set_display(&mut node, cache.ft_handle.is_some());
            let sz = Val::Px(12.0 * ts * inv);
            if node.width != sz || node.height != sz {
                node.width = sz;
                node.height = sz;
            }
        }
        if let Some(handle) = cache.ft_handle.as_ref()
            && let Ok(mut img) = ui.images.get_mut(entities.header_icon)
            && img.image != *handle
        {
            img.image = handle.clone();
        }
        if let Ok((mut txt, mut font, _)) = ui.texts.get_mut(entities.header_title) {
            if txt.0 != cache.header_text {
                txt.0.clone_from(&cache.header_text);
            }
            font.font_size = FontSize::Px(10.5 * ts * inv);
        }
        let is_private = ft.is_some_and(|f| f.private);
        if let Ok(mut node) = ui.nodes.get_mut(entities.header_private) {
            set_display(&mut node, is_private);
        }
        if is_private && let Ok((_, mut font, _)) = ui.texts.get_mut(entities.header_private) {
            font.font_size = FontSize::Px(9.5 * ts * inv);
        }
    }

    // Member rows (up to `MAX_FIRETEAM_MEMBERS`).
    let text_px = 11.0 * ts * inv;
    let icon_px = 14.0 * ts * inv;
    let active_count = rows.len().min(MAX_FIRETEAM_MEMBERS);
    for idx in 0..active_count {
        let row = &rows[idx];
        let formatted = &formatted_rows[idx];
        let ent = entities.rows[idx];
        let status = status_bevy_color(row.health);

        if let Ok(mut node) = ui.nodes.get_mut(ent.row) {
            set_display(&mut node, true);
        }
        if let Ok(mut bg) = ui.bgs.get_mut(ent.row) {
            let target = if style & FT_STATUS_COLOR_ROW != 0 && row.health < 80 {
                status.with_alpha(0.25)
            } else if row.selected {
                Color::srgba_u8(0xd8, 0xae, 0x48, 40)
            } else {
                Color::NONE
            };
            if bg.0 != target {
                bg.0 = target;
            }
        }

        // Prefix (`*` leader, `>` selected, ` ` normal).
        let prefix_str = if row.leader {
            "*"
        } else if row.selected {
            ">"
        } else {
            " "
        };
        if let Ok((mut txt, mut font, _)) = ui.texts.get_mut(ent.prefix) {
            if txt.0 != prefix_str {
                txt.0.clear();
                txt.0.push_str(prefix_str);
            }
            font.font_size = FontSize::Px(text_px);
        }

        // Primary class icon or fallback short code.
        let class_handle = cache.class_handles[cg_class_slot(row.class)].as_ref();
        if let Ok(mut node) = ui.nodes.get_mut(ent.class_icon) {
            set_display(&mut node, class_handle.is_some());
            let sz = Val::Px(icon_px);
            if node.width != sz || node.height != sz {
                node.width = sz;
                node.height = sz;
            }
        }
        if let Some(handle) = class_handle
            && let Ok(mut img) = ui.images.get_mut(ent.class_icon)
            && img.image != *handle
        {
            img.image = handle.clone();
        }
        if let Ok(mut node) = ui.nodes.get_mut(ent.class_code) {
            set_display(&mut node, class_handle.is_none());
        }
        if class_handle.is_none()
            && let Ok((mut txt, mut font, _)) = ui.texts.get_mut(ent.class_code)
        {
            let code = ui_class(row.class).short_code();
            if txt.0 != code {
                txt.0.clear();
                txt.0.push_str(code);
            }
            font.font_size = FontSize::Px(text_px);
        }

        // Latched class (`FT_LATCHED_CLASS`).
        let show_latched = style & FT_LATCHED_CLASS != 0 && row.latched_class != row.class;
        if let Ok(mut node) = ui.nodes.get_mut(ent.latched_arrow) {
            set_display(&mut node, show_latched);
        }
        if show_latched {
            if let Ok((_, mut font, _)) = ui.texts.get_mut(ent.latched_arrow) {
                font.font_size = FontSize::Px(10.0 * ts * inv);
            }
            let latched_handle = cache.class_handles[cg_class_slot(row.latched_class)].as_ref();
            if let Ok(mut node) = ui.nodes.get_mut(ent.latched_icon) {
                set_display(&mut node, latched_handle.is_some());
                let sz = Val::Px(icon_px);
                if node.width != sz || node.height != sz {
                    node.width = sz;
                    node.height = sz;
                }
            }
            if let Some(handle) = latched_handle
                && let Ok(mut img) = ui.images.get_mut(ent.latched_icon)
                && img.image != *handle
            {
                img.image = handle.clone();
            }
            if let Ok(mut node) = ui.nodes.get_mut(ent.latched_code) {
                set_display(&mut node, latched_handle.is_none());
            }
            if latched_handle.is_none()
                && let Ok((mut txt, mut font, _)) = ui.texts.get_mut(ent.latched_code)
            {
                let code = ui_class(row.latched_class).short_code();
                if txt.0 != code {
                    txt.0.clear();
                    txt.0.push_str(code);
                }
                font.font_size = FontSize::Px(text_px);
            }
        } else {
            if let Ok(mut node) = ui.nodes.get_mut(ent.latched_icon) {
                set_display(&mut node, false);
            }
            if let Ok(mut node) = ui.nodes.get_mut(ent.latched_code) {
                set_display(&mut node, false);
            }
        }

        // Member name (with Quake `^x` color codes when enabled).
        let name_color = if style & FT_STATUS_COLOR_NAME != 0 {
            status
        } else {
            theme::TEXT_PARCHMENT
        };
        sync_quake_text_slot(
            &mut commands,
            ent.name,
            &formatted.name,
            name_color,
            text_px,
            &mut cache.name_keys[idx],
            &mut ui.texts,
            &ui.children,
        );

        // Numeric health (`FT_HEALTH_TEXT`).
        let show_hp_text = style & FT_HEALTH_TEXT != 0;
        if let Ok(mut node) = ui.nodes.get_mut(ent.health_text) {
            set_display(&mut node, show_hp_text);
        }
        if show_hp_text && let Ok((mut txt, mut font, mut col)) = ui.texts.get_mut(ent.health_text)
        {
            if txt.0 != formatted.health {
                txt.0.clone_from(&formatted.health);
            }
            font.font_size = FontSize::Px(text_px);
            col.0 = status;
        }

        // Mini health bar (`FT_MINI_HEALTH_BAR`).
        let show_hp_bar = style & FT_MINI_HEALTH_BAR != 0;
        if let Ok(mut node) = ui.nodes.get_mut(ent.health_bar) {
            set_display(&mut node, show_hp_bar);
            let w = Val::Px(28.0 * ts * inv);
            let h = Val::Px(6.0 * ts * inv);
            if node.width != w || node.height != h {
                node.width = w;
                node.height = h;
            }
        }
        if show_hp_bar {
            let frac = (row.health.max(0) as f32 / 100.0).clamp(0.0, 1.0);
            if let Ok(mut node) = ui.nodes.get_mut(ent.health_bar_fill) {
                let pct = Val::Percent(frac * 100.0);
                if node.width != pct {
                    node.width = pct;
                }
            }
            if let Ok(mut bg) = ui.bgs.get_mut(ent.health_bar_fill) {
                bg.0 = status;
            }
        }

        // Location / spawn text (with Quake `^x` color codes when present).
        sync_quake_text_slot(
            &mut commands,
            ent.location,
            &formatted.location,
            theme::TEXT_MUTED,
            text_px,
            &mut cache.loc_keys[idx],
            &mut ui.texts,
            &ui.children,
        );
    }
    for ent in entities.rows.iter().skip(active_count) {
        if let Ok(mut node) = ui.nodes.get_mut(ent.row) {
            set_display(&mut node, false);
        }
    }

    // Territory squad-rally status row (#167).
    let rally_row = (params.frame.active && state.territory.is_active())
        .then(|| {
            let viewer_team = state.local_player().map_or(CgTeam::Spectator, |p| p.team);
            let team_has_rally = matches!(viewer_team, CgTeam::Axis | CgTeam::Allies)
                && state
                    .territory
                    .regions()
                    .iter()
                    .any(|r| r.owner == viewer_team && !r.cut_off && r.has_rally_point);
            format_rally_status_bevy(state.territory.rally_status(), team_has_rally)
        })
        .flatten();
    if let Some((rally_text, rally_color)) = rally_row {
        if let Ok(mut node) = ui.nodes.get_mut(entities.rally) {
            set_display(&mut node, true);
        }
        if let Ok((mut txt, mut font, mut col)) = ui.texts.get_mut(entities.rally) {
            if txt.0 != rally_text {
                txt.0 = rally_text;
            }
            font.font_size = FontSize::Px(9.5 * ts * inv);
            col.0 = rally_color;
        }
    } else if let Ok(mut node) = ui.nodes.get_mut(entities.rally) {
        set_display(&mut node, false);
    }
}

/// Projects fireteam teammates' overhead sprites into native `bevy_ui` nodes after camera and
/// transform propagation (zero `bevy_egui` work during gameplay).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub(super) fn update_fireteam_sprites_system(
    windows: Query<&Window, With<PrimaryWindow>>,
    ui_scale: Option<Res<UiScale>>,
    screen: Res<State<UiScreen>>,
    frame: Res<LiveFrame>,
    session: Res<ClientGameSession>,
    cvars: Res<CvarStore>,
    hud: Option<Res<HudViewModel>>,
    map: Res<CommandMapData>,
    (table, ui_state, art, entities): (
        Res<FireteamTable>,
        Res<FireteamUiState>,
        Option<Res<FireteamProceduralArt>>,
        Option<Res<FireteamSpriteEntities>>,
    ),
    cameras: Query<
        (&Camera, &GlobalTransform),
        (
            With<Camera3d>,
            Without<crate::render::SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut slot_q: Query<(&mut Node, &mut ImageNode, &mut Visibility), Without<FireteamSpritesRoot>>,
    mut root_vis_q: Query<&mut Visibility, With<FireteamSpritesRoot>>,
    mut cached_colors: Local<Option<(u64, Color, Color)>>,
) {
    let Some(entities) = entities.as_deref() else {
        return;
    };
    let state = &session.cgame.state;
    let fireteams = table.fireteams(state);
    let ft = fireteam_of(&fireteams, state.local_client_num);
    let draw_sprites = *screen.get() == UiScreen::InGame
        && frame.active
        && cvars.0.get_i32("cg_fireteamSprites").unwrap_or(1) != 0
        && ft.is_some_and(|f| f.members.len() > 1);

    if !draw_sprites {
        if let Ok(mut vis) = root_vis_q.get_mut(entities.root) {
            vis.set_if_neq(Visibility::Hidden);
        }
        return;
    }

    let Some((camera, cam_tf)) = cameras
        .iter()
        .filter(|(c, _)| c.is_active)
        .min_by_key(|(c, _)| c.order)
    else {
        if let Ok(mut vis) = root_vis_q.get_mut(entities.root) {
            vis.set_if_neq(Visibility::Hidden);
        }
        return;
    };

    if let Ok(mut vis) = root_vis_q.get_mut(entities.root) {
        vis.set_if_neq(Visibility::Visible);
    }

    let generation = cvars.0.generation();
    let (normal, picked) = match *cached_colors {
        Some((g, n, p)) if g == generation => (n, p),
        _ => {
            let n = cvars
                .0
                .get_str("cg_fireteamSpritesColor")
                .and_then(parse_color)
                .unwrap_or([0, 255, 0, 255]);
            let p = cvars
                .0
                .get_str("cg_fireteamSpritesColorSelected")
                .and_then(parse_color)
                .unwrap_or([255, 0, 0, 255]);
            let nc = Color::srgba_u8(n[0], n[1], n[2], n[3]);
            let pc = Color::srgba_u8(p[0], p[1], p[2], p[3]);
            *cached_colors = Some((generation, nc, pc));
            (nc, pc)
        }
    };

    let (win_w, win_h) = windows
        .single()
        .map_or((1920.0, 1080.0), |w| (w.width(), w.height()));
    let inv = 1.0 / ui_scale.as_deref().map_or(1.0, |s| s.0).max(0.01);
    let hud_scale = fireteam_hud_scale(&cvars.0, hud.as_deref());
    let vs = VirtualScreen::new(win_w, win_h, hud_scale);
    let ts = (vs.scale / 2.0).clamp(0.6, 2.0);
    let size = 14.0 * ts * inv;

    let sprite_handle = map
        .icons
        .get("sprites/fireteam")
        .map(|img| img.handle.clone())
        .or_else(|| art.as_deref().map(|a| a.diamond.clone()))
        .unwrap_or(TRANSPARENT_IMAGE_HANDLE);

    let members = ft.map_or(&[][..], |f| f.members.as_slice());
    let viewed_client = session.cgame.prediction.predicted_player_state().client_num;
    let mut used = 0_usize;

    for e in session.cgame.interpolated_entities() {
        if used >= MAX_FIRETEAM_MEMBERS {
            break;
        }
        if e.e_type != ET_PLAYER
            || e.number != e.client_num
            || e.client_num == state.local_client_num
            || e.client_num == viewed_client
            || !members.contains(&e.client_num)
        {
            continue;
        }
        let z_offset = fireteam_sprite_z_offset(e.e_flags, e.state.anim_movetype);
        let world = crate::render::coords::et_to_bevy_pos(e.origin + Vec3::new(0.0, 0.0, z_offset));
        let Ok(p) = camera.world_to_viewport(cam_tf, world) else {
            continue;
        };
        let color = if ui_state.selected.contains(&e.client_num) {
            picked
        } else {
            normal
        };
        let slot = entities.slots[used];
        used += 1;
        if let Ok((mut node, mut img, mut vis)) = slot_q.get_mut(slot) {
            let l = Val::Px(p.x * inv - size * 0.5);
            let t = Val::Px(p.y * inv - size * 0.5);
            let sz = Val::Px(size);
            if node.display != Display::Flex
                || node.left != l
                || node.top != t
                || node.width != sz
                || node.height != sz
            {
                node.display = Display::Flex;
                node.left = l;
                node.top = t;
                node.width = sz;
                node.height = sz;
            }
            if img.image != sprite_handle {
                img.image = sprite_handle.clone();
            }
            if img.color != color {
                img.color = color;
            }
            vis.set_if_neq(Visibility::Inherited);
        }
    }

    for &slot in entities.slots.iter().skip(used) {
        if let Ok((mut node, _, mut vis)) = slot_q.get_mut(slot) {
            if node.display != Display::None {
                node.display = Display::None;
            }
            vis.set_if_neq(Visibility::Hidden);
        }
    }
}
