use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use etgold_cgame::territory::FireteamRallyStatus;
use etgold_cgame::{PlayerClass as CgClass, Team as CgTeam};
use etgold_cvar::{EtColor, parse_color_spans};

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::viewmodels::ui_class;
use crate::ui::command_map::CommandMapData;
use crate::ui::hud::HudAnchor;
use crate::ui::hud_layout::HudLayout;
use crate::ui::state::{CvarStore, FireteamViewModel, HudViewModel, UiOverlays, UiScreen};
use crate::ui::theme;
use crate::ui::vfs_assets::{UiVfsImages, class_icon_path, fireteam_icon_path};
use crate::ui::virtual_screen::VirtualScreen;

use super::super::commands::FireteamUiState;
use super::super::overlay::{
    FIRETEAM_ICON_PATHS, FormattedFireteamRow, RowFormatKey, cg_class_slot, format_fireteam_rows,
    rows_signature,
};
use super::super::{
    FIRETEAM_RECT, FT_COLORLESS_NAME, FT_HEALTH_TEXT, FT_LATCHED_CLASS, FT_MINI_HEALTH_BAR,
    FT_NO_HEADER, FT_SPAWN_POINT, FT_SPAWN_POINT_LOC, FT_STATUS_COLOR_NAME, FT_STATUS_COLOR_ROW,
    FireteamRow, FireteamTable, MAX_FIRETEAM_MEMBERS, STAT_HEALTH, build_rows, fireteam_of,
};
use super::layout::{
    FireteamHudEntities, fireteam_overlay_geometry, format_rally_status_bevy, status_bevy_color,
};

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

#[derive(PartialEq, Eq)]
struct FireteamRenderKey {
    rows_rev: u64,
    assets_rev: u64,
    header_rev: u64,
    style: i32,
    is_private: bool,
    geom_bits: [u32; 5],
    rally_key: Option<(Option<FireteamRallyStatus>, bool)>,
}

/// Cached rows, formatted strings, image handles, and per-row Quake-span invalidation keys for
/// [`update_fireteam_hud_system`].
#[derive(Default)]
pub(in crate::ui::fireteam) struct FireteamNativeCache {
    rows_key: Option<u64>,
    rows: Vec<FireteamRow>,
    formatted_rows: Vec<FormattedFireteamRow>,
    row_fmt_key: Option<RowFormatKey>,
    rows_rev: u64,
    header_source: String,
    header_text: String,
    header_rev: u64,
    class_synced: bool,
    class_handles: [Option<Handle<Image>>; 5],
    ft_key: Option<(Option<u8>, String)>,
    ft_handle: Option<Handle<Image>>,
    assets_rev: u64,
    last_render_key: Option<FireteamRenderKey>,
    name_keys: [QuakeTextKey; MAX_FIRETEAM_MEMBERS],
    loc_keys: [QuakeTextKey; MAX_FIRETEAM_MEMBERS],
}

/// Read-only gameplay inputs grouped for [`update_fireteam_hud_system`].
#[derive(SystemParam)]
pub(in crate::ui::fireteam) struct FireteamHudReadParams<'w, 's> {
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
pub(in crate::ui::fireteam) struct FireteamHudUiQueries<'w, 's> {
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
            let font_size = FontSize::Px(font_px);
            if font.font_size != font_size {
                font.font_size = font_size;
            }
            if col.0 != default_color {
                col.0 = default_color;
            }
        }
        return;
    }
    if let Ok((mut txt, mut font, mut col)) = texts.get_mut(entity) {
        txt.0.clear();
        let font_size = FontSize::Px(font_px);
        if font.font_size != font_size {
            font.font_size = font_size;
        }
        if col.0 != default_color {
            col.0 = default_color;
        }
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
pub(in crate::ui::fireteam) fn update_fireteam_hud_system(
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
            cache.rows_rev = cache.rows_rev.wrapping_add(1);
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
        cache.header_rev = cache.header_rev.wrapping_add(1);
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
        cache.assets_rev = cache.assets_rev.wrapping_add(1);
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
        cache.assets_rev = cache.assets_rev.wrapping_add(1);
    }

    let (win_w, win_h) = params
        .windows
        .single()
        .map_or((1920.0, 1080.0), |w| (w.width(), w.height()));
    let inv = 1.0 / params.ui_scale.as_deref().map_or(1.0, |s| s.0).max(0.01);
    let hud_scale = crate::ui::resolve_hud_scale(&params.cvars.0, params.hud.as_deref());
    let vs = VirtualScreen::new(win_w, win_h, hud_scale);
    let (px_x, px_y, max_w, ts) = fireteam_overlay_geometry(anchor, &vs);
    let is_private = ft.is_some_and(|f| f.private);
    let rally_key = (params.frame.active && state.territory.is_active()).then(|| {
        let viewer_team = state.local_player().map_or(CgTeam::Spectator, |p| p.team);
        let team_has_rally = matches!(viewer_team, CgTeam::Axis | CgTeam::Allies)
            && state
                .territory
                .regions()
                .iter()
                .any(|r| r.owner == viewer_team && !r.cut_off && r.has_rally_point);
        (state.territory.rally_status(), team_has_rally)
    });
    let render_key = FireteamRenderKey {
        rows_rev: cache.rows_rev,
        assets_rev: cache.assets_rev,
        header_rev: cache.header_rev,
        style,
        is_private,
        geom_bits: [
            px_x.to_bits(),
            px_y.to_bits(),
            max_w.to_bits(),
            ts.to_bits(),
            inv.to_bits(),
        ],
        rally_key,
    };
    if use_live_rows && cache.last_render_key.as_ref() == Some(&render_key) {
        return;
    }
    cache.last_render_key = use_live_rows.then_some(render_key);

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
            let font_size = FontSize::Px(10.5 * ts * inv);
            if font.font_size != font_size {
                font.font_size = font_size;
            }
        }
        if let Ok(mut node) = ui.nodes.get_mut(entities.header_private) {
            set_display(&mut node, is_private);
        }
        if is_private && let Ok((_, mut font, _)) = ui.texts.get_mut(entities.header_private) {
            let font_size = FontSize::Px(9.5 * ts * inv);
            if font.font_size != font_size {
                font.font_size = font_size;
            }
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
            let font_size = FontSize::Px(text_px);
            if font.font_size != font_size {
                font.font_size = font_size;
            }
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
            let font_size = FontSize::Px(text_px);
            if font.font_size != font_size {
                font.font_size = font_size;
            }
        }

        // Latched class (`FT_LATCHED_CLASS`).
        let show_latched = style & FT_LATCHED_CLASS != 0 && row.latched_class != row.class;
        if let Ok(mut node) = ui.nodes.get_mut(ent.latched_arrow) {
            set_display(&mut node, show_latched);
        }
        if show_latched {
            if let Ok((_, mut font, _)) = ui.texts.get_mut(ent.latched_arrow) {
                let font_size = FontSize::Px(10.0 * ts * inv);
                if font.font_size != font_size {
                    font.font_size = font_size;
                }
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
                let font_size = FontSize::Px(text_px);
                if font.font_size != font_size {
                    font.font_size = font_size;
                }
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
            let font_size = FontSize::Px(text_px);
            if font.font_size != font_size {
                font.font_size = font_size;
            }
            if col.0 != status {
                col.0 = status;
            }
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
            if let Ok(mut bg) = ui.bgs.get_mut(ent.health_bar_fill)
                && bg.0 != status
            {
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

    // Territory squad-rally status row.
    let rally_row = rally_key.and_then(|(status, team_has_rally)| {
        format_rally_status_bevy(status, team_has_rally)
    });
    if let Some((rally_text, rally_color)) = rally_row {
        if let Ok(mut node) = ui.nodes.get_mut(entities.rally) {
            set_display(&mut node, true);
        }
        if let Ok((mut txt, mut font, mut col)) = ui.texts.get_mut(entities.rally) {
            if txt.0 != rally_text {
                txt.0 = rally_text;
            }
            let font_size = FontSize::Px(9.5 * ts * inv);
            if font.font_size != font_size {
                font.font_size = font_size;
            }
            if col.0 != rally_color {
                col.0 = rally_color;
            }
        }
    } else if let Ok(mut node) = ui.nodes.get_mut(entities.rally) {
        set_display(&mut node, false);
    }
}
