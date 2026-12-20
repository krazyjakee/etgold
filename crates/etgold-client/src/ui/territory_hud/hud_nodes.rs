//! Native `bevy_ui` top-of-HUD Territory / Frontline / Conquest status strip, dominance hold
//! countdown bar, and active capture-zone progress bar (zero `bevy_egui` work during gameplay).

use std::fmt::Write as _;

use bevy::ecs::system::SystemParam;
use bevy::image::TRANSPARENT_IMAGE_HANDLE;
use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use bevy_egui::egui;
use etgold_cgame::territory::DOMINANCE_FINAL_WARNING_MS;
use etgold_cgame::{ActiveCaptureZoneHud, GameStateKind, Team as CgTeam, TerritoryPreset};

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::ui::command_map::guidance::{local_capture, local_viewer, territory_capture};
use crate::ui::command_map::objective_breathe_alpha;
use crate::ui::compass::active_capture_zone_bar_rect_stacked;
use crate::ui::fill_abs;
use crate::ui::hud_layout::HudLayout;
use crate::ui::state::{CvarStore, HudViewModel, UiOverlays, UiScreen};
use crate::ui::theme;
use crate::ui::vfs_assets::UiVfsImages;
use crate::ui::virtual_screen::VirtualScreen;

use super::{
    SectorPipView, TERRITORY_STATUS_COMPONENT, TERRITORY_STATUS_RECT, TerritoryStatusCounts,
    build_territory_status_with_order, dominance_hold_bar_rect, frontline_chain_order,
    frontline_topology_signature, mode_header_label, should_draw_territory_status,
    territory_status_occupied_rect, territory_status_strip_rect,
};

/// Maximum number of pre-spawned sector pips in the territory status strip.
const MAX_TERRITORY_PIPS: usize = 16;

const STRIP_BG: Color = Color::srgba_u8(28, 35, 30, 198);
const ET_BORDER_COL: Color = Color::srgba_u8(136, 136, 136, 136);
const ET_BUTTON_BORDER_COL: Color = Color::srgba_u8(26, 26, 26, 148);
const ET_FLAP_BG_COL: Color = Color::srgb_u8(0x12, 0x15, 0x13);
const ET_TEXT_HEADER_COL: Color = Color::srgb_u8(0xb6, 0xba, 0xb4);
const ET_WINDOW_INGAME_BG_COL: Color = Color::srgba_u8(6, 8, 7, 224);
const NEUTRAL_PIP_COL: Color = Color::srgb_u8(0x52, 0x58, 0x54);
const CAP_BAR_BG: Color = Color::srgba_u8(12, 16, 12, 220);
const CAP_TRACK_BG: Color = Color::srgba_u8(6, 8, 6, 235);
const BORDER_GUNMETAL_COL: Color = Color::srgb_u8(0x34, 0x3d, 0x30);

/// Marker on the native `bevy_ui` territory status strip root container.
#[derive(Component)]
pub struct TerritoryStatusRoot;

/// Marker on the native `bevy_ui` active capture-zone progress bar root container.
#[derive(Component)]
pub struct ActiveCaptureBarRoot;

#[derive(Clone, Copy)]
struct SectorPipEntities {
    pip: Entity,
    slash: Entity,
    front_frame: Entity,
}

#[derive(Resource)]
pub(super) struct TerritoryHudEntities {
    strip_root: Entity,
    strip_panel: Entity,
    axis_flag_box: Entity,
    axis_flag_img: Entity,
    axis_flag_text: Entity,
    axis_tile: Entity,
    axis_tile_text: Entity,
    center_col: Entity,
    mode_label: Entity,
    pips_row: Entity,
    pips: [SectorPipEntities; MAX_TERRITORY_PIPS],
    allies_tile: Entity,
    allies_tile_text: Entity,
    allies_flag_box: Entity,
    allies_flag_img: Entity,
    allies_flag_text: Entity,
    dom_bar: Entity,
    dom_fill: Entity,
    dom_urgent_frame: Entity,
    dom_text: Entity,
    cap_root: Entity,
    cap_panel: Entity,
    cap_title: Entity,
    cap_status: Entity,
    cap_track: Entity,
    cap_fill: Entity,
}

/// Cached per-frame state for the native `bevy_ui` Territory HUD updater.
#[derive(Default)]
pub struct TerritoryHudCache {
    cvar_gen: Option<u64>,
    draw_2d: bool,
    hud_scale: Option<f32>,
    flags_synced: bool,
    axis_flag: Option<Handle<Image>>,
    allies_flag: Option<Handle<Image>>,
    pips: Vec<SectorPipView>,
    frontline_topo_sig: Option<u64>,
    frontline_order: Vec<usize>,
    scratch_a: String,
    scratch_b: String,
}

impl TerritoryHudCache {
    fn refresh_cvars(&mut self, reg: &etgold_cvar::CvarRegistry) {
        let generation = reg.generation();
        if self.cvar_gen == Some(generation) {
            return;
        }
        self.cvar_gen = Some(generation);
        self.draw_2d = reg.get_i32("cg_draw2D").unwrap_or(1) != 0;
        self.hud_scale = reg
            .get_f32("cg_hudScale")
            .filter(|s| s.is_finite() && *s > 0.0);
    }

    fn refresh_frontline_order(
        &mut self,
        overlay: etgold_cgame::territory::TerritoryMapOverlayRef<'_>,
    ) {
        if overlay.mode != TerritoryPreset::Frontline || overlay.links.is_empty() {
            return;
        }
        let sig = frontline_topology_signature(overlay);
        if self.frontline_topo_sig != Some(sig) {
            self.frontline_order = frontline_chain_order(overlay);
            self.frontline_topo_sig = Some(sig);
        }
    }

    fn sync_flags(&mut self, ui_images: Option<&UiVfsImages>) {
        self.flags_synced = true;
        self.axis_flag = ui_images.and_then(|imgs| {
            imgs.get("gfx/limbo/flag_axis")
                .or_else(|| imgs.get("gfx/limbo/cm_flagaxis"))
                .map(|i| i.handle.clone())
        });
        self.allies_flag = ui_images.and_then(|imgs| {
            imgs.get("gfx/limbo/flag_allied")
                .or_else(|| imgs.get("gfx/limbo/cm_flagallied"))
                .map(|i| i.handle.clone())
        });
    }
}

#[derive(SystemParam)]
pub(super) struct TerritoryReadParams<'w, 's> {
    windows: Query<'w, 's, &'static Window, With<PrimaryWindow>>,
    ui_scale: Option<Res<'w, UiScale>>,
    screen: Res<'w, State<UiScreen>>,
    overlays: Res<'w, UiOverlays>,
    frame: Res<'w, LiveFrame>,
    session: Res<'w, ClientGameSession>,
    cvars: Res<'w, CvarStore>,
    hud: Option<Res<'w, HudViewModel>>,
    ui_images: Option<Res<'w, UiVfsImages>>,
    layout: Res<'w, HudLayout>,
    time: Option<Res<'w, Time<Real>>>,
}

#[derive(SystemParam)]
pub(super) struct TerritoryUiQueries<'w, 's> {
    nodes: Query<'w, 's, &'static mut Node>,
    vis: Query<'w, 's, &'static mut Visibility>,
    bgs: Query<'w, 's, &'static mut BackgroundColor>,
    borders: Query<'w, 's, &'static mut BorderColor>,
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
}

const fn bevy_owner_color(owner: CgTeam) -> Color {
    match owner {
        CgTeam::Axis => theme::ACCENT_CRIMSON,
        CgTeam::Allies => theme::ACCENT_ALLIES,
        CgTeam::Free | CgTeam::Spectator => theme::TEXT_MUTED,
    }
}

fn set_box_rect(node: &mut Mut<'_, Node>, rect: egui::Rect, inv: f32) {
    let l = Val::Px(rect.left() * inv);
    let t = Val::Px(rect.top() * inv);
    let w = Val::Px(rect.width() * inv);
    let h = Val::Px(rect.height() * inv);
    let cur: &Node = node;
    if cur.left != l || cur.top != t || cur.width != w || cur.height != h {
        node.left = l;
        node.top = t;
        node.width = w;
        node.height = h;
    }
}

fn set_size(node: &mut Mut<'_, Node>, w: f32, h: f32) {
    let vw = Val::Px(w);
    let vh = Val::Px(h);
    let cur: &Node = node;
    if cur.width != vw || cur.height != vh {
        node.width = vw;
        node.height = vh;
    }
}

fn set_display(node: &mut Mut<'_, Node>, visible: bool) {
    let target = if visible {
        Display::Flex
    } else {
        Display::None
    };
    if (**node).display != target {
        node.display = target;
    }
}

fn spawn_flag_box(
    commands: &mut Commands,
    fallback_fill: Color,
    mark: &str,
) -> (Entity, Entity, Entity) {
    let img = commands
        .spawn((
            fill_abs(),
            ImageNode {
                image: TRANSPARENT_IMAGE_HANDLE,
                color: Color::WHITE,
                image_mode: NodeImageMode::Stretch,
                ..default()
            },
            Visibility::Hidden,
        ))
        .id();
    let text = commands
        .spawn((
            Text::new(mark),
            TextFont::from_font_size(FontSize::Px(9.0)),
            TextColor(theme::TEXT_PARCHMENT),
            TextLayout::no_wrap().with_justify(Justify::Center),
        ))
        .id();
    let container = commands
        .spawn((
            Node {
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                flex_shrink: 0.0,
                border: UiRect::all(Val::Px(1.0)),
                ..default()
            },
            BackgroundColor(fallback_fill),
            BorderColor::all(ET_BUTTON_BORDER_COL),
        ))
        .add_children(&[img, text])
        .id();
    (container, img, text)
}

fn spawn_counter_tile(commands: &mut Commands, team_accent: Color) -> (Entity, Entity) {
    let accent_strip = commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                left: Val::Px(0.0),
                right: Val::Px(0.0),
                bottom: Val::Px(0.0),
                height: Val::Px(2.0),
                ..default()
            },
            BackgroundColor(team_accent),
        ))
        .id();
    let text = commands
        .spawn((
            Text::new("0"),
            TextFont::from_font_size(FontSize::Px(11.0)),
            TextColor(theme::TEXT_PARCHMENT),
            TextLayout::no_wrap().with_justify(Justify::Center),
        ))
        .id();
    let tile = commands
        .spawn((
            Node {
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                flex_shrink: 0.0,
                border: UiRect::all(Val::Px(1.0)),
                ..default()
            },
            BackgroundColor(ET_FLAP_BG_COL),
            BorderColor::all(ET_BORDER_COL),
        ))
        .add_children(&[accent_strip, text])
        .id();
    (tile, text)
}

fn spawn_pip(commands: &mut Commands, parent: Entity) -> SectorPipEntities {
    let slash = commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                width: Val::Percent(120.0),
                height: Val::Px(1.1),
                ..default()
            },
            UiTransform::from_rotation(Rot2::radians(-0.6)),
            BackgroundColor(theme::ACCENT_URGENT),
            Visibility::Hidden,
        ))
        .id();
    let front_frame = commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                left: Val::Px(-2.5),
                right: Val::Px(-2.5),
                top: Val::Px(-2.5),
                bottom: Val::Px(-2.5),
                border: UiRect::all(Val::Px(1.3)),
                ..default()
            },
            BackgroundColor(Color::NONE),
            BorderColor::all(theme::ACCENT_GOLD),
            Visibility::Hidden,
        ))
        .id();
    let pip = commands
        .spawn((
            Node {
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                flex_shrink: 0.0,
                border: UiRect::all(Val::Px(1.0)),
                display: Display::None,
                ..default()
            },
            BackgroundColor(NEUTRAL_PIP_COL),
            BorderColor::all(ET_BUTTON_BORDER_COL),
        ))
        .add_children(&[slash, front_frame])
        .id();
    commands.entity(parent).add_child(pip);
    SectorPipEntities {
        pip,
        slash,
        front_frame,
    }
}

/// Spawns the persistent native `bevy_ui` Territory status strip, dominance hold countdown bar,
/// and active capture-zone bar at startup.
pub(super) fn spawn_territory_hud_system(mut commands: Commands) {
    let strip_root = commands
        .spawn((
            TerritoryStatusRoot,
            fill_abs(),
            Visibility::Hidden,
            GlobalZIndex(11),
        ))
        .id();

    let (axis_flag_box, axis_flag_img, axis_flag_text) =
        spawn_flag_box(&mut commands, theme::ACCENT_CRIMSON, "X");
    let (axis_tile, axis_tile_text) = spawn_counter_tile(&mut commands, theme::ACCENT_CRIMSON);
    let (allies_tile, allies_tile_text) = spawn_counter_tile(&mut commands, theme::ACCENT_ALLIES);
    let (allies_flag_box, allies_flag_img, allies_flag_text) =
        spawn_flag_box(&mut commands, theme::ACCENT_ALLIES, "★");

    let mode_label = commands
        .spawn((
            Text::new("TERRITORY"),
            TextFont::from_font_size(FontSize::Px(8.5)),
            TextColor(ET_TEXT_HEADER_COL),
            TextLayout::no_wrap().with_justify(Justify::Center),
        ))
        .id();
    let pips_row = commands
        .spawn(Node {
            flex_direction: FlexDirection::Row,
            align_items: AlignItems::Center,
            justify_content: JustifyContent::Center,
            column_gap: Val::Px(2.5),
            ..default()
        })
        .id();
    let pips = std::array::from_fn(|_| spawn_pip(&mut commands, pips_row));

    let center_col = commands
        .spawn(Node {
            flex_direction: FlexDirection::Column,
            align_items: AlignItems::Center,
            justify_content: JustifyContent::SpaceBetween,
            flex_grow: 1.0,
            flex_shrink: 1.0,
            height: Val::Percent(100.0),
            ..default()
        })
        .add_children(&[mode_label, pips_row])
        .id();

    let strip_panel = commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::Center,
                column_gap: Val::Px(3.0),
                padding: UiRect::axes(Val::Px(4.0), Val::Px(3.0)),
                border: UiRect::all(Val::Px(1.0)),
                ..default()
            },
            BackgroundColor(STRIP_BG),
            BorderColor::all(ET_BORDER_COL),
        ))
        .add_children(&[
            axis_flag_box,
            axis_tile,
            center_col,
            allies_tile,
            allies_flag_box,
        ])
        .id();

    // Dominance hold countdown strip directly underneath `strip_panel`.
    let dom_fill = commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                left: Val::Px(0.0),
                top: Val::Px(0.0),
                bottom: Val::Px(0.0),
                width: Val::Percent(0.0),
                ..default()
            },
            BackgroundColor(theme::ACCENT_GOLD),
        ))
        .id();
    let dom_urgent_frame = commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                left: Val::Px(-2.0),
                right: Val::Px(-2.0),
                top: Val::Px(-2.0),
                bottom: Val::Px(-2.0),
                border: UiRect::all(Val::Px(2.0)),
                ..default()
            },
            BackgroundColor(Color::NONE),
            BorderColor::all(theme::ACCENT_GOLD),
            Visibility::Hidden,
        ))
        .id();
    let dom_text = commands
        .spawn((
            Text::new(""),
            TextFont::from_font_size(FontSize::Px(10.0)),
            TextColor(theme::TEXT_PARCHMENT),
            TextLayout::no_wrap().with_justify(Justify::Center),
        ))
        .id();
    let dom_bar = commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                border: UiRect::all(Val::Px(1.0)),
                ..default()
            },
            BackgroundColor(ET_WINDOW_INGAME_BG_COL),
            BorderColor::all(theme::ACCENT_GOLD),
            Visibility::Hidden,
        ))
        .add_children(&[dom_fill, dom_urgent_frame, dom_text])
        .id();

    commands
        .entity(strip_root)
        .add_children(&[strip_panel, dom_bar]);

    // Active capture-zone progress bar (separate root so it works outside Territory mode too).
    let cap_root = commands
        .spawn((
            ActiveCaptureBarRoot,
            fill_abs(),
            Visibility::Hidden,
            GlobalZIndex(11),
        ))
        .id();

    let cap_title = commands
        .spawn((
            Text::new(""),
            TextFont::from_font_size(FontSize::Px(10.5)),
            TextColor(theme::TEXT_PARCHMENT),
            TextLayout::no_wrap(),
            Node {
                flex_grow: 1.0,
                flex_shrink: 1.0,
                overflow: Overflow::clip(),
                margin: UiRect::right(Val::Px(4.0)),
                ..default()
            },
        ))
        .id();
    let cap_status = commands
        .spawn((
            Text::new(""),
            TextFont::from_font_size(FontSize::Px(9.5)),
            TextColor(theme::ACCENT_GOLD),
            TextLayout::no_wrap(),
            Node {
                flex_shrink: 0.0,
                ..default()
            },
        ))
        .id();
    let cap_header = commands
        .spawn(Node {
            flex_direction: FlexDirection::Row,
            align_items: AlignItems::Center,
            justify_content: JustifyContent::SpaceBetween,
            width: Val::Percent(100.0),
            ..default()
        })
        .add_children(&[cap_title, cap_status])
        .id();

    let cap_fill = commands
        .spawn((
            Node {
                width: Val::Percent(0.0),
                height: Val::Percent(100.0),
                ..default()
            },
            BackgroundColor(theme::ACCENT_GOLD),
        ))
        .id();
    let cap_track = commands
        .spawn((
            Node {
                width: Val::Percent(100.0),
                height: Val::Px(6.0),
                border: UiRect::all(Val::Px(0.8)),
                ..default()
            },
            BackgroundColor(CAP_TRACK_BG),
            BorderColor::all(BORDER_GUNMETAL_COL),
        ))
        .add_child(cap_fill)
        .id();

    let cap_panel = commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                flex_direction: FlexDirection::Column,
                justify_content: JustifyContent::SpaceBetween,
                padding: UiRect::axes(Val::Px(6.0), Val::Px(3.0)),
                border: UiRect::all(Val::Px(1.2)),
                ..default()
            },
            BackgroundColor(CAP_BAR_BG),
            BorderColor::all(theme::ACCENT_GOLD),
        ))
        .add_children(&[cap_header, cap_track])
        .id();

    commands.entity(cap_root).add_child(cap_panel);

    commands.insert_resource(TerritoryHudEntities {
        strip_root,
        strip_panel,
        axis_flag_box,
        axis_flag_img,
        axis_flag_text,
        axis_tile,
        axis_tile_text,
        center_col,
        mode_label,
        pips_row,
        pips,
        allies_tile,
        allies_tile_text,
        allies_flag_box,
        allies_flag_img,
        allies_flag_text,
        dom_bar,
        dom_fill,
        dom_urgent_frame,
        dom_text,
        cap_root,
        cap_panel,
        cap_title,
        cap_status,
        cap_track,
        cap_fill,
    });
}

fn write_side_counter_into(out: &mut String, counts: TerritoryStatusCounts, team: CgTeam) {
    out.clear();
    match (counts.mode, team) {
        (TerritoryPreset::Conquest, CgTeam::Axis) => {
            if counts.axis_bleeding {
                let _ = write!(out, "{} ▼", counts.axis_tickets);
            } else {
                let _ = write!(out, "{}", counts.axis_tickets);
            }
        }
        (TerritoryPreset::Conquest, CgTeam::Allies) => {
            if counts.allies_bleeding {
                let _ = write!(out, "▼ {}", counts.allies_tickets);
            } else {
                let _ = write!(out, "{}", counts.allies_tickets);
            }
        }
        (_, CgTeam::Axis) => {
            let _ = write!(out, "{}", counts.axis_sectors);
        }
        (_, CgTeam::Allies) => {
            let _ = write!(out, "{}", counts.allies_sectors);
        }
        _ => out.push('0'),
    }
}

fn write_dominance_hold_label_into(
    out: &mut String,
    team: CgTeam,
    progress_pct: u8,
    remaining_ms: Option<i32>,
) {
    out.clear();
    for ch in team.display_name().chars() {
        out.push(ch.to_ascii_uppercase());
    }
    match remaining_ms {
        Some(ms) => {
            let secs = (ms.max(0) + 999) / 1000;
            let _ = write!(out, " WIN IN {}:{:02} · DOMINANCE", secs / 60, secs % 60);
        }
        None => {
            let _ = write!(out, " DOMINANCE HOLD · {}%", progress_pct.min(100));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn sync_flag_slot(
    ui: &mut TerritoryUiQueries<'_, '_>,
    box_ent: Entity,
    img_ent: Entity,
    text_ent: Entity,
    flag_w: f32,
    flag_h: f32,
    fallback_fill: Color,
    handle: Option<&Handle<Image>>,
) {
    if let Ok(mut node) = ui.nodes.get_mut(box_ent) {
        set_size(&mut node, flag_w, flag_h);
    }
    if let Some(handle) = handle {
        if let Ok(mut img) = ui.images.get_mut(img_ent)
            && img.image != *handle
        {
            img.image = handle.clone();
        }
        if let Ok(mut vis) = ui.vis.get_mut(img_ent) {
            vis.set_if_neq(Visibility::Inherited);
        }
        if let Ok(mut vis) = ui.vis.get_mut(text_ent) {
            vis.set_if_neq(Visibility::Hidden);
        }
        if let Ok(mut bg) = ui.bgs.get_mut(box_ent) {
            bg.set_if_neq(BackgroundColor(Color::NONE));
        }
    } else {
        if let Ok(mut vis) = ui.vis.get_mut(img_ent) {
            vis.set_if_neq(Visibility::Hidden);
        }
        if let Ok(mut vis) = ui.vis.get_mut(text_ent) {
            vis.set_if_neq(Visibility::Inherited);
        }
        if let Ok(mut bg) = ui.bgs.get_mut(box_ent) {
            bg.set_if_neq(BackgroundColor(fallback_fill));
        }
        if let Ok((_, mut font, _)) = ui.texts.get_mut(text_ent) {
            let sz = FontSize::Px((flag_h * 0.65).clamp(7.0, 11.0));
            if font.font_size != sz {
                font.font_size = sz;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn sync_counter_tile(
    ui: &mut TerritoryUiQueries<'_, '_>,
    tile_ent: Entity,
    text_ent: Entity,
    counter_w: f32,
    counter_h: f32,
    label: &str,
    bleeding: bool,
    anim_secs: f64,
) {
    if let Ok(mut node) = ui.nodes.get_mut(tile_ent) {
        set_size(&mut node, counter_w, counter_h);
    }
    let border_col = if bleeding {
        let a = (0.55 + 0.45 * objective_breathe_alpha(anim_secs, true)).clamp(0.0, 1.0);
        theme::ACCENT_URGENT.with_alpha(a)
    } else {
        ET_BORDER_COL
    };
    if let Ok(mut border) = ui.borders.get_mut(tile_ent) {
        border.set_if_neq(BorderColor::all(border_col));
    }
    let text_col = if bleeding {
        theme::ACCENT_URGENT
    } else {
        theme::TEXT_PARCHMENT
    };
    if let Ok((mut txt, mut font, mut col)) = ui.texts.get_mut(text_ent) {
        if txt.0 != label {
            txt.0.clear();
            txt.0.push_str(label);
        }
        let sz = FontSize::Px((counter_h * 0.62).clamp(8.5, 13.0));
        if font.font_size != sz {
            font.font_size = sz;
        }
        if col.0 != text_col {
            col.0 = text_col;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn sync_capture_bar(
    ui: &mut TerritoryUiQueries<'_, '_>,
    entities: &TerritoryHudEntities,
    zone: &ActiveCaptureZoneHud,
    bar_rect: egui::Rect,
    inv: f32,
    anim_secs: f64,
    title_buf: &mut String,
    status_buf: &mut String,
) {
    let accent = if zone.cut_off {
        theme::ACCENT_URGENT
    } else if zone.contested {
        let a = (0.55 + 0.45 * objective_breathe_alpha(anim_secs, true)).clamp(0.0, 1.0);
        theme::ACCENT_GOLD.with_alpha(a)
    } else {
        match zone.capturing_team {
            CgTeam::Axis | CgTeam::Allies => bevy_owner_color(zone.capturing_team),
            CgTeam::Free | CgTeam::Spectator => bevy_owner_color(zone.owner),
        }
    };

    let pad_x_px = 6.0_f32.min(bar_rect.width() * 0.15);
    let pad_y_px = 3.0_f32.min(bar_rect.height() * 0.15);
    if let Ok(mut node) = ui.nodes.get_mut(entities.cap_panel) {
        set_box_rect(&mut node, bar_rect, inv);
        let pad = UiRect::axes(Val::Px(pad_x_px * inv), Val::Px(pad_y_px * inv));
        if node.padding != pad {
            node.padding = pad;
        }
    }
    if let Ok(mut border) = ui.borders.get_mut(entities.cap_panel) {
        border.set_if_neq(BorderColor::all(accent));
    }

    title_buf.clear();
    let _ = write!(
        title_buf,
        "{} [{}]",
        zone.region_name.trim(),
        zone.point_name.trim()
    );
    status_buf.clear();
    if zone.cut_off {
        status_buf.push_str("CUT OFF");
    } else if zone.contested {
        let _ = write!(status_buf, "CONTESTED {}%", zone.progress_pct.min(100));
    } else if zone.rate_pct_per_sec > 0.1 {
        let _ = write!(status_buf, "{}% >>", zone.progress_pct.min(100));
    } else if zone.rate_pct_per_sec < -0.1 {
        let _ = write!(status_buf, "<< {}%", zone.progress_pct.min(100));
    } else {
        let _ = write!(status_buf, "{}%", zone.progress_pct.min(100));
    }

    if let Ok((mut txt, mut font, _)) = ui.texts.get_mut(entities.cap_title) {
        if txt.0 != *title_buf {
            txt.0.clone_from(title_buf);
        }
        let sz = FontSize::Px(10.5 * inv);
        if font.font_size != sz {
            font.font_size = sz;
        }
    }
    if let Ok((mut txt, mut font, mut col)) = ui.texts.get_mut(entities.cap_status) {
        if txt.0 != *status_buf {
            txt.0.clone_from(status_buf);
        }
        let sz = FontSize::Px(9.5 * inv);
        if font.font_size != sz {
            font.font_size = sz;
        }
        if col.0 != accent {
            col.0 = accent;
        }
    }

    let track_h = 6.0_f32
        .min((bar_rect.height() - pad_y_px * 2.0) * 0.35)
        .max(2.0)
        * inv;
    if let Ok(mut node) = ui.nodes.get_mut(entities.cap_track) {
        let h = Val::Px(track_h);
        if node.height != h {
            node.height = h;
        }
    }
    let fill_frac = if zone.progress.is_finite() {
        zone.progress.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let pct_q = (fill_frac * 200.0).round() * 0.5;
    if let Ok(mut node) = ui.nodes.get_mut(entities.cap_fill) {
        let w = Val::Percent(pct_q);
        if node.width != w {
            node.width = w;
        }
    }
    let fill_col = match zone.capturing_team {
        CgTeam::Axis | CgTeam::Allies => bevy_owner_color(zone.capturing_team),
        CgTeam::Free | CgTeam::Spectator => match zone.owner {
            CgTeam::Axis | CgTeam::Allies => bevy_owner_color(zone.owner),
            CgTeam::Free | CgTeam::Spectator => theme::ACCENT_GOLD,
        },
    };
    if let Ok(mut bg) = ui.bgs.get_mut(entities.cap_fill) {
        bg.set_if_neq(BackgroundColor(fill_col));
    }
}

/// Updates the native `bevy_ui` Territory status strip, dominance hold bar, and active
/// capture-zone progress bar without touching `bevy_egui`.
#[allow(clippy::too_many_lines)]
pub(super) fn update_territory_hud_system(
    params: TerritoryReadParams<'_, '_>,
    entities: Option<Res<TerritoryHudEntities>>,
    mut ui: TerritoryUiQueries<'_, '_>,
    mut cache: Local<TerritoryHudCache>,
) {
    let Some(entities) = entities.as_deref() else {
        return;
    };
    let cache = &mut *cache;
    if params.ui_images.as_ref().is_some_and(|u| u.is_changed()) {
        cache.flags_synced = false;
    }
    let state = &params.session.cgame.state;
    cache.refresh_cvars(&params.cvars.0);

    let in_game_base = *params.screen.get() == UiScreen::InGame
        && params.frame.active
        && !params.overlays.show_limbo
        && state.match_info.game_state != GameStateKind::Intermission;

    let placement = params
        .layout
        .place(TERRITORY_STATUS_COMPONENT, TERRITORY_STATUS_RECT);
    let draw_territory = should_draw_territory_status(
        *params.screen.get() == UiScreen::InGame,
        params.frame.active,
        params.overlays.show_limbo,
        state.match_info.game_state == GameStateKind::Intermission,
        state.territory.is_active(),
        cache.draw_2d,
        placement.is_some(),
    );

    let viewer = (in_game_base && cache.draw_2d)
        .then(|| local_viewer(&params.session))
        .flatten();
    let native_zone = viewer.and_then(|(team, origin)| local_capture(state, team, origin));
    let active_zone = viewer
        .and_then(|(team, _)| territory_capture(state, team))
        .or(native_zone.as_ref());

    if !draw_territory {
        if let Ok(mut vis) = ui.vis.get_mut(entities.strip_root) {
            vis.set_if_neq(Visibility::Hidden);
        }
    }
    if active_zone.is_none() {
        if let Ok(mut vis) = ui.vis.get_mut(entities.cap_root) {
            vis.set_if_neq(Visibility::Hidden);
        }
    }
    if !draw_territory && active_zone.is_none() {
        return;
    }

    let (win_w, win_h) = params
        .windows
        .single()
        .map_or((1920.0, 1080.0), |w| (w.width(), w.height()));
    let inv = 1.0 / params.ui_scale.as_deref().map_or(1.0, |s| s.0).max(0.01);
    let hud_scale = crate::ui::resolve_hud_scale_from_cvar(cache.hud_scale, params.hud.as_deref());
    let content = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(win_w, win_h));
    let vs = VirtualScreen::new(win_w, win_h, hud_scale);
    let now_secs = params.time.as_deref().map_or(0.0, Time::elapsed_secs_f64);
    let anim_secs = (now_secs * 20.0).floor() / 20.0;

    let mut has_dominance_bar = false;

    if draw_territory {
        if !cache.flags_synced {
            cache.sync_flags(params.ui_images.as_deref());
        }
        if let Some(strip_rect) = territory_status_strip_rect(content, &vs, &params.layout) {
            if let Ok(mut vis) = ui.vis.get_mut(entities.strip_root) {
                vis.set_if_neq(Visibility::Visible);
            }
            let overlay = state.territory.map_overlay_ref();
            cache.refresh_frontline_order(overlay);
            let frontline_order = (overlay.mode == TerritoryPreset::Frontline
                && !overlay.links.is_empty())
            .then_some(cache.frontline_order.as_slice());
            let mut counts =
                build_territory_status_with_order(overlay, frontline_order, &mut cache.pips);
            counts.hold_remaining_ms = state.territory.dominance_hold_remaining_ms();
            has_dominance_bar = counts.shows_dominance_bar();

            let pad_x = vs.px(3.5).max(4.0);
            let pad_y = vs.px(2.5).max(3.0);
            let inner = strip_rect.shrink2(egui::vec2(pad_x, pad_y));
            let flag_h_px = (inner.height() * 0.78).clamp(10.0, 18.0);
            let flag_w_px = (flag_h_px * 1.45).clamp(14.0, 26.0);
            let counter_w_px = if counts.mode == TerritoryPreset::Conquest {
                vs.px(32.0).max(36.0)
            } else {
                vs.px(18.0).max(20.0)
            };
            let counter_h_px = (inner.height() * 0.88).clamp(13.0, 20.0);
            let gap_px = vs.px(3.0).max(3.0);
            let flag_h = flag_h_px * inv;
            let flag_w = flag_w_px * inv;
            let counter_w = counter_w_px * inv;
            let counter_h = counter_h_px * inv;
            let gap = gap_px * inv;

            if let Ok(mut node) = ui.nodes.get_mut(entities.strip_panel) {
                set_box_rect(&mut node, strip_rect, inv);
                let pad = UiRect::axes(Val::Px(pad_x * inv), Val::Px(pad_y * inv));
                let g = Val::Px(gap);
                if node.padding != pad || node.column_gap != g {
                    node.padding = pad;
                    node.column_gap = g;
                }
            }

            sync_flag_slot(
                &mut ui,
                entities.axis_flag_box,
                entities.axis_flag_img,
                entities.axis_flag_text,
                flag_w,
                flag_h,
                theme::ACCENT_CRIMSON,
                cache.axis_flag.as_ref(),
            );
            sync_flag_slot(
                &mut ui,
                entities.allies_flag_box,
                entities.allies_flag_img,
                entities.allies_flag_text,
                flag_w,
                flag_h,
                theme::ACCENT_ALLIES,
                cache.allies_flag.as_ref(),
            );

            write_side_counter_into(&mut cache.scratch_a, counts, CgTeam::Axis);
            sync_counter_tile(
                &mut ui,
                entities.axis_tile,
                entities.axis_tile_text,
                counter_w,
                counter_h,
                &cache.scratch_a,
                counts.axis_bleeding,
                anim_secs,
            );
            write_side_counter_into(&mut cache.scratch_a, counts, CgTeam::Allies);
            sync_counter_tile(
                &mut ui,
                entities.allies_tile,
                entities.allies_tile_text,
                counter_w,
                counter_h,
                &cache.scratch_a,
                counts.allies_bleeding,
                anim_secs,
            );

            // Center mode label + sector pips.
            let center_w = (inner.width()
                - 2.0 * (flag_w_px + counter_w_px)
                - 5.0 * gap_px)
                .max(0.0);
            let show_center = center_w > 8.0;
            if let Ok(mut node) = ui.nodes.get_mut(entities.center_col) {
                set_display(&mut node, show_center);
            }
            if show_center {
                let mode_str = mode_header_label(counts.mode);
                let label_px = vs.px(4.5).clamp(7.5, 10.5) * inv;
                if let Ok((mut txt, mut font, _)) = ui.texts.get_mut(entities.mode_label) {
                    if txt.0 != mode_str {
                        txt.0.clear();
                        txt.0.push_str(mode_str);
                    }
                    let sz = FontSize::Px(label_px);
                    if font.font_size != sz {
                        font.font_size = sz;
                    }
                }

                let pip_count = cache.pips.len().min(MAX_TERRITORY_PIPS);
                let pip_gap = vs.px(2.5).clamp(2.0, 5.0);
                if let Ok(mut node) = ui.nodes.get_mut(entities.pips_row) {
                    let g = Val::Px(pip_gap * inv);
                    if node.column_gap != g {
                        node.column_gap = g;
                    }
                }
                if pip_count > 0 {
                    let pip_w = ((center_w - pip_gap * (pip_count.saturating_sub(1) as f32))
                        / pip_count as f32)
                        .clamp(5.0, vs.px(11.0).max(11.0))
                        * inv;
                    let pip_h = (inner.height() * 0.38).clamp(6.0, 10.0) * inv;
                    for (idx, pip) in cache.pips.iter().take(pip_count).enumerate() {
                        let ent = entities.pips[idx];
                        let fill = match pip.owner {
                            CgTeam::Axis => theme::ACCENT_CRIMSON,
                            CgTeam::Allies => theme::ACCENT_ALLIES,
                            CgTeam::Free | CgTeam::Spectator => NEUTRAL_PIP_COL,
                        };
                        let (border_w, border_col) = if pip.cut_off {
                            (1.4, theme::ACCENT_URGENT)
                        } else if pip.contested {
                            let a = (0.55 + 0.45 * objective_breathe_alpha(anim_secs, true))
                                .clamp(0.0, 1.0);
                            (1.4, theme::ACCENT_GOLD.with_alpha(a))
                        } else {
                            (1.0, ET_BUTTON_BORDER_COL)
                        };
                        if let Ok(mut node) = ui.nodes.get_mut(ent.pip) {
                            set_display(&mut node, true);
                            set_size(&mut node, pip_w, pip_h);
                            let b = UiRect::all(Val::Px(border_w * inv));
                            if node.border != b {
                                node.border = b;
                            }
                        }
                        if let Ok(mut bg) = ui.bgs.get_mut(ent.pip) {
                            bg.set_if_neq(BackgroundColor(fill));
                        }
                        if let Ok(mut border) = ui.borders.get_mut(ent.pip) {
                            border.set_if_neq(BorderColor::all(border_col));
                        }
                        if let Ok(mut vis) = ui.vis.get_mut(ent.slash) {
                            vis.set_if_neq(if pip.cut_off {
                                Visibility::Inherited
                            } else {
                                Visibility::Hidden
                            });
                        }
                        if let Ok(mut vis) = ui.vis.get_mut(ent.front_frame) {
                            vis.set_if_neq(if pip.is_active_front {
                                Visibility::Inherited
                            } else {
                                Visibility::Hidden
                            });
                        }
                    }
                }
                for ent in entities.pips.iter().skip(pip_count) {
                    if let Ok(mut node) = ui.nodes.get_mut(ent.pip) {
                        set_display(&mut node, false);
                    }
                }
            }

            // Dominance hold countdown strip directly underneath `strip_panel`.
            if let Some(hold_team) = counts.hold_team.filter(|_| has_dominance_bar) {
                let bar_rect = dominance_hold_bar_rect(strip_rect, &vs);
                if let Ok(mut vis) = ui.vis.get_mut(entities.dom_bar) {
                    vis.set_if_neq(Visibility::Inherited);
                }
                if let Ok(mut node) = ui.nodes.get_mut(entities.dom_bar) {
                    set_box_rect(&mut node, bar_rect, inv);
                }
                let team_tint = bevy_owner_color(hold_team);
                let pct = f32::from(counts.hold_progress_pct.min(100));
                if let Ok(mut node) = ui.nodes.get_mut(entities.dom_fill) {
                    let w = Val::Percent(pct);
                    if node.width != w {
                        node.width = w;
                    }
                }
                if let Ok(mut bg) = ui.bgs.get_mut(entities.dom_fill) {
                    bg.set_if_neq(BackgroundColor(team_tint.with_alpha(165.0 / 255.0)));
                }
                let urgent = counts
                    .hold_remaining_ms
                    .is_some_and(|ms| ms <= DOMINANCE_FINAL_WARNING_MS);
                if let Ok(mut vis) = ui.vis.get_mut(entities.dom_urgent_frame) {
                    vis.set_if_neq(if urgent {
                        Visibility::Inherited
                    } else {
                        Visibility::Hidden
                    });
                }
                if urgent && let Ok(mut border) = ui.borders.get_mut(entities.dom_urgent_frame) {
                    let a = objective_breathe_alpha(anim_secs, true).clamp(0.0, 1.0);
                    border.set_if_neq(BorderColor::all(team_tint.with_alpha(a)));
                }
                write_dominance_hold_label_into(
                    &mut cache.scratch_a,
                    hold_team,
                    counts.hold_progress_pct,
                    counts.hold_remaining_ms,
                );
                if let Ok((mut txt, mut font, _)) = ui.texts.get_mut(entities.dom_text) {
                    if txt.0 != cache.scratch_a {
                        txt.0.clone_from(&cache.scratch_a);
                    }
                    let sz = FontSize::Px((bar_rect.height() * 0.72).clamp(9.0, 12.0) * inv);
                    if font.font_size != sz {
                        font.font_size = sz;
                    }
                }
            } else if let Ok(mut vis) = ui.vis.get_mut(entities.dom_bar) {
                vis.set_if_neq(Visibility::Hidden);
            }
        } else if let Ok(mut vis) = ui.vis.get_mut(entities.strip_root) {
            vis.set_if_neq(Visibility::Hidden);
        }
    }

    // Active capture-zone progress bar stacked cleanly under the territory strip when present.
    if let Some(zone) = active_zone {
        if let Ok(mut vis) = ui.vis.get_mut(entities.cap_root) {
            vis.set_if_neq(Visibility::Visible);
        }
        let status_rect = draw_territory.then(|| {
            territory_status_occupied_rect(content, &vs, &params.layout, has_dominance_bar)
        });
        let bar_rect = active_capture_zone_bar_rect_stacked(content, &vs, status_rect.flatten());
        sync_capture_bar(
            &mut ui,
            entities,
            zone,
            bar_rect,
            inv,
            anim_secs,
            &mut cache.scratch_a,
            &mut cache.scratch_b,
        );
    }
}
