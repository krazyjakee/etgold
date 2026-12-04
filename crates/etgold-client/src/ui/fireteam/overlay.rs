//! Fireteam overlay (`cg_fireteamoverlay.c`), prompt text, menu chrome and overhead sprites.

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use etgold_cgame::territory::FireteamRallyStatus;
use etgold_cgame::{CGameModule, CGameState, FireteamInfo, PlayerClass as CgClass, Team as CgTeam};
use glam::Vec3;

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::viewmodels::ui_class;
use crate::cmd::ForwardToServerCommand;
use crate::input::{InputKey, KeyBindTable};
use crate::render::characters::EF_DEAD;
use crate::ui::command_map::CommandMapData;
use crate::ui::hud::layout;
use crate::ui::hud_layout::HudLayout;
use crate::ui::state::{CvarStore, FireteamViewModel, HudViewModel, UiOverlays, UiScreen};
use crate::ui::theme::{
    egui_colors, et_cancel_button, et_ingame_frame, et_titlebar, quake_colored_layout_job,
};
use crate::ui::vfs_assets::{
    UiVfsImages, class_icon_path, egui_texture, fireteam_icon_path, register_egui_image,
};
use crate::ui::virtual_screen::VirtualScreen;

use super::commands::{FireteamUiState, prompt_text};
use super::menus::fireteam_menu;
use super::{
    ET_PLAYER, FIRETEAM_RECT, FT_COLORLESS_NAME, FT_HEALTH_TEXT, FT_LATCHED_CLASS,
    FT_MINI_HEALTH_BAR, FT_NO_HEADER, FT_SPAWN_POINT, FT_SPAWN_POINT_LOC, FT_STATUS_COLOR_NAME,
    FT_STATUS_COLOR_ROW, FireteamRow, FireteamTable, MAX_FIRETEAMS, STAT_HEALTH, align_name,
    build_rows, fireteam_of, parse_color, status_color, truncate_visible,
};

fn icon(ui: &mut egui::Ui, tex: egui::TextureId, size: f32) {
    ui.add(egui::Image::new(egui::load::SizedTexture::new(
        tex,
        egui::vec2(size, size),
    )));
}

/// Resolves the active HUD scale (`cg_hudScale` cvar / [`HudViewModel::hud_scale`]) so the
/// fireteam overlay aligns with `hud_editor` when `cg_hudScale != 1.0`.
#[must_use]
pub fn fireteam_hud_scale(cvars: &etgold_cvar::CvarRegistry, hud: Option<&HudViewModel>) -> f32 {
    let cvar = cvars
        .get_f32("cg_hudScale")
        .filter(|s| s.is_finite() && *s > 0.0);
    let vm = hud
        .map(|h| h.hud_scale)
        .filter(|s| s.is_finite() && *s > 0.0);
    match (cvar, vm) {
        (Some(c), _) if (c - 1.0).abs() > f32::EPSILON => c,
        (_, Some(v)) if (v - 1.0).abs() > f32::EPSILON => v,
        (Some(c), _) => c,
        (None, Some(v)) => v,
        (None, None) => 1.0,
    }
}

/// `gfx/hud/fireteam/fireteam{id + 1}` without a per-frame `format!`.
const FIRETEAM_ICON_PATHS: [&str; MAX_FIRETEAMS as usize] = [
    "gfx/hud/fireteam/fireteam1",
    "gfx/hud/fireteam/fireteam2",
    "gfx/hud/fireteam/fireteam3",
    "gfx/hud/fireteam/fireteam4",
    "gfx/hud/fireteam/fireteam5",
    "gfx/hud/fireteam/fireteam6",
    "gfx/hud/fireteam/fireteam7",
    "gfx/hud/fireteam/fireteam8",
    "gfx/hud/fireteam/fireteam9",
    "gfx/hud/fireteam/fireteam10",
    "gfx/hud/fireteam/fireteam11",
    "gfx/hud/fireteam/fireteam12",
];

/// Signature of every [`build_rows`] input, so the live rows (location lookups, name clones)
/// are rebuilt only when something they show changes.
#[must_use]
pub fn rows_signature(
    state: &CGameState,
    fireteams: &BTreeMap<u8, FireteamInfo>,
    loc_flags: i32,
    loc_max_chars: usize,
    selected: &BTreeSet<i32>,
    local_health: Option<i32>,
) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let local = state.local_client_num;
    local.hash(&mut h);
    loc_flags.hash(&mut h);
    loc_max_chars.hash(&mut h);
    local_health.hash(&mut h);
    selected.hash(&mut h);
    if let Some(ft) = fireteam_of(fireteams, local) {
        ft.leader_client_num.hash(&mut h);
        ft.members.hash(&mut h);
        for cid in &ft.members {
            if let Some(p) = state.players.get(cid) {
                p.name.hash(&mut h);
                (p.class as u8).hash(&mut h);
                (p.latched_class as u8).hash(&mut h);
            }
            if let Some(t) = state.team_info.get(cid) {
                t.health.hash(&mut h);
                t.location.to_array().map(f32::to_bits).hash(&mut h);
            }
        }
    } else {
        u64::MAX.hash(&mut h);
    }
    h.finish()
}

/// Precomputed display strings for one fireteam overlay row.
#[derive(Default)]
struct FormattedFireteamRow {
    name: String,
    health: String,
    location: String,
}

/// Invalidating key for [`FireteamRenderCache::formatted_rows`].
#[derive(PartialEq, Eq)]
struct RowFormatKey {
    rows_key: u64,
    fmt_style: i32,
    name_max: usize,
    name_align: i32,
    selected_spawn_point: u8,
    spawn_name: String,
}

fn format_fireteam_rows(
    out: &mut Vec<FormattedFireteamRow>,
    rows: &[FireteamRow],
    style: i32,
    name_max: usize,
    name_align: i32,
    spawn_name: &str,
) {
    out.resize_with(rows.len(), FormattedFireteamRow::default);
    let strip_name = style & (FT_COLORLESS_NAME | FT_STATUS_COLOR_NAME) != 0;
    let show_spawn = style & (FT_SPAWN_POINT | FT_SPAWN_POINT_LOC) != 0;
    let spawn_only = style & FT_SPAWN_POINT_LOC != 0;
    for (slot, row) in out.iter_mut().zip(rows) {
        let mut name = align_name(&truncate_visible(&row.name, name_max), name_max, name_align);
        if strip_name {
            name = etgold_cvar::strip_colors(&name);
        }
        slot.name = name;
        slot.health.clear();
        let _ =
            std::fmt::Write::write_fmt(&mut slot.health, format_args!("{:>3}", row.health.max(0)));
        slot.location.clear();
        if show_spawn && row.is_local {
            if spawn_only {
                slot.location.push_str(spawn_name);
            } else {
                let _ = std::fmt::Write::write_fmt(
                    &mut slot.location,
                    format_args!("{} [{spawn_name}]", row.location),
                );
            }
        } else {
            slot.location.push_str(&row.location);
        }
    }
}

/// Cached overlay rows, formatted row strings, egui textures and sprite colours for
/// [`render_fireteam_system`].
#[derive(Default)]
pub struct FireteamRenderCache {
    rows_key: Option<u64>,
    rows: Vec<FireteamRow>,
    formatted_rows: Vec<FormattedFireteamRow>,
    row_fmt_key: Option<RowFormatKey>,
    header_source: String,
    header_text: String,
    class_tex_synced: bool,
    class_tex: [Option<egui::TextureId>; 5],
    ft_tex_key: Option<(Option<u8>, String)>,
    ft_tex: Option<egui::TextureId>,
    sprite_tex: Option<Option<egui::TextureId>>,
    sprite_colors: Option<(u64, [u8; 4], [u8; 4])>,
}

/// Draws the fireteam overlay, prompts, the admin / message menu and overhead sprites.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn render_fireteam_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    overlays: Res<UiOverlays>,
    debriefing: Option<Res<crate::ui::debriefing::DebriefingState>>,
    frame: Res<LiveFrame>,
    session: Res<ClientGameSession>,
    cvars: Res<CvarStore>,
    hud: Option<Res<HudViewModel>>,
    layout: Option<Res<HudLayout>>,
    map: Res<CommandMapData>,
    images: Res<UiVfsImages>,
    fallback: Res<FireteamViewModel>,
    // Paired to stay within Bevy's 16 system-parameter limit.
    (table, mut cache): (Res<FireteamTable>, Local<FireteamRenderCache>),
    (mut ui_state, binds): (ResMut<FireteamUiState>, Option<Res<KeyBindTable>>),
    mut forward: MessageWriter<ForwardToServerCommand>,
    cameras: Query<
        (&Camera, &GlobalTransform),
        (
            With<Camera3d>,
            Without<crate::render::SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
) {
    let cache = &mut *cache;
    if images.is_changed() {
        cache.class_tex_synced = false;
        cache.ft_tex_key = None;
    }
    if map.is_changed() {
        cache.rows_key = None;
        cache.row_fmt_key = None;
        cache.sprite_tex = None;
    }
    if *screen.get() != UiScreen::InGame {
        return;
    }
    let state = &session.cgame.state;
    let cv_i = |n: &str, d: i32| cvars.0.get_i32(n).unwrap_or(d);
    let fireteams = table.fireteams(state);
    let ft = fireteam_of(&fireteams, state.local_client_num);
    let debrief_open = debriefing.as_deref().is_some_and(|d| d.show);
    let ft_placement = layout
        .as_ref()
        .map_or(Some(crate::ui::hud::HudAnchor::auto(FIRETEAM_RECT)), |l| {
            l.place("fireteam", FIRETEAM_RECT)
        });
    let has_rows = if frame.active {
        ft.is_some_and(|f| !f.members.is_empty())
    } else {
        !fallback.members.is_empty()
    };
    let draw_overlay = has_rows
        && !overlays.show_limbo
        && !overlays.show_scoreboard
        && !debrief_open
        && ft_placement.is_some();
    let draw_prompt = ui_state.prompt.is_some();
    let draw_status = ui_state.status.is_some();
    let draw_menu = ui_state.show_menu;
    let draw_sprites = frame.active
        && cv_i("cg_fireteamSprites", 1) != 0
        && ft.is_some_and(|f| f.members.len() > 1);
    if !draw_overlay && !draw_prompt && !draw_status && !draw_menu && !draw_sprites {
        return;
    }

    let style = cv_i("cg_fireteamOverlayStyle", FT_HEALTH_TEXT);
    let ft_name: &str = ft.map_or(fallback.fireteam_name.as_str(), |f| f.name.as_str());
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
    let use_live_rows = draw_overlay && frame.active;
    if use_live_rows {
        let ps = session.cgame.prediction.predicted_player_state();
        let local_health = Some(ps.stats.get(STAT_HEALTH).copied().map_or(0, i32::from));
        let loc_flags = cv_i("cg_locations", 3);
        let loc_max = cv_i("cg_locationMaxChars", 0).max(0) as usize;
        let key = rows_signature(
            state,
            &fireteams,
            loc_flags,
            loc_max,
            &ui_state.selected,
            local_health,
        );
        // Location table reloads (new map / VFS) also invalidate the cached area names.
        let rows_rebuilt = if cache.rows_key != Some(key) {
            cache.rows = build_rows(
                state,
                &fireteams,
                &map.locations,
                loc_flags,
                loc_max,
                &ui_state.selected,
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
    } else if draw_overlay {
        fallback_rows = fallback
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

    let overlay_has_rows = if use_live_rows {
        !cache.rows.is_empty()
    } else if draw_overlay {
        !fallback_rows.is_empty()
    } else {
        false
    };

    // Cached egui textures (invalidated on `images.is_changed()` / fireteam change).
    if draw_overlay && overlay_has_rows {
        if cache.header_text.is_empty() || cache.header_source != ft_name {
            cache.header_source.clear();
            cache.header_source.push_str(ft_name);
            cache.header_text.clear();
            cache.header_text.push_str("FIRETEAM: ");
            for ch in ft_name.chars() {
                cache.header_text.push(ch.to_ascii_uppercase());
            }
        }
        if !cache.class_tex_synced {
            for (slot, class) in cache.class_tex.iter_mut().zip([
                CgClass::Soldier,
                CgClass::Medic,
                CgClass::Engineer,
                CgClass::FieldOps,
                CgClass::CovertOps,
            ]) {
                *slot = egui_texture(&mut contexts, &images, class_icon_path(ui_class(class)))
                    .map(|(tex, _)| tex);
            }
            cache.class_tex_synced = true;
        }
        let ft_id = ft.map(|f| f.id);
        let ft_tex_stale = cache
            .ft_tex_key
            .as_ref()
            .is_none_or(|(id, name)| *id != ft_id || (ft_id.is_none() && name != ft_name));
        if ft_tex_stale {
            cache.ft_tex = match ft.and_then(|f| FIRETEAM_ICON_PATHS.get(usize::from(f.id))) {
                Some(path) => egui_texture(&mut contexts, &images, path),
                None => ft
                    .map(|f| format!("gfx/hud/fireteam/fireteam{}", u32::from(f.id) + 1))
                    .or_else(|| fireteam_icon_path(ft_name))
                    .and_then(|p| egui_texture(&mut contexts, &images, &p)),
            }
            .map(|(t, _)| t);
            cache.ft_tex_key = Some((
                ft_id,
                if ft_id.is_none() {
                    ft_name.to_owned()
                } else {
                    String::new()
                },
            ));
        }
    }
    let sprite_tex = if draw_sprites {
        *cache.sprite_tex.get_or_insert_with(|| {
            map.icons
                .get("sprites/fireteam")
                .map(|img| register_egui_image(&mut contexts, &img.egui_handle))
        })
    } else {
        None
    };

    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let content = ctx.content_rect();
    let hud_scale = fireteam_hud_scale(&cvars.0, hud.as_deref());
    let vs = VirtualScreen::new(content.width(), content.height(), hud_scale);
    let ts = (vs.scale / 2.0).clamp(0.6, 2.0);

    // Overlay (honors `HudLayout` edits from `edithud` for `"fireteam"` and `cg_hudScale`).
    if draw_overlay
        && overlay_has_rows
        && let Some(anchor) = ft_placement
    {
        let r = vs.to_screen(anchor.rect, anchor.h, anchor.v);
        let (rows, formatted_rows): (&[FireteamRow], &[FormattedFireteamRow]) = if use_live_rows {
            (&cache.rows, &cache.formatted_rows)
        } else {
            (&fallback_rows, &fallback_formatted)
        };
        let header_text = cache.header_text.as_str();
        let class_tex = &cache.class_tex;
        let ft_tex = cache.ft_tex;
        let rally_row = (frame.active && state.territory.is_active()).then(|| {
            let viewer_team = state.local_player().map_or(CgTeam::Spectator, |p| p.team);
            let team_has_rally = matches!(viewer_team, CgTeam::Axis | CgTeam::Allies)
                && state
                    .territory
                    .regions()
                    .iter()
                    .any(|r| r.owner == viewer_team && !r.cut_off && r.has_rally_point);
            format_rally_status_row(state.territory.rally_status(), team_has_rally)
        });
        let rally_row = rally_row.flatten();
        egui::Area::new(egui::Id::new("etgold_fireteam_overlay"))
            .fixed_pos(egui::pos2(content.min.x + r.x, content.min.y + r.y))
            .order(egui::Order::Middle)
            .interactable(false)
            .show(ctx, |ui| {
                let max_w = r.w.max(120.0);
                ui.set_max_width(max_w);
                egui::Frame::new()
                    .fill(egui::Color32::from_rgba_unmultiplied(0x29, 0x33, 0x2b, 128))
                    .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
                    .corner_radius(egui::CornerRadius::ZERO)
                    .inner_margin(egui::Margin::symmetric(5, 3))
                    .show(ui, |ui| {
                        ui.set_max_width((max_w - 10.0).max(110.0));
                        ui.spacing_mut().item_spacing.y = 1.5;
                        if style & FT_NO_HEADER == 0 {
                            ui.horizontal(|ui| {
                                if let Some(tex) = ft_tex {
                                    icon(ui, tex, 12.0 * ts);
                                }
                                ui.label(
                                    egui::RichText::new(header_text)
                                        .strong()
                                        .size(10.5 * ts)
                                        .color(egui_colors::ACCENT_GOLD),
                                );
                                if ft.is_some_and(|f| f.private) {
                                    ui.label(
                                        egui::RichText::new("(private)")
                                            .size(9.5 * ts)
                                            .color(egui_colors::TEXT_MUTED),
                                    );
                                }
                            });
                        }
                        for (row, formatted) in rows.iter().zip(formatted_rows) {
                            fireteam_row(ui, row, formatted, style, ts, class_tex);
                        }
                        if let Some((ref rally_text, rally_color)) = rally_row {
                            ui.add_space(1.0);
                            ui.label(
                                egui::RichText::new(rally_text)
                                    .monospace()
                                    .size(9.5 * ts)
                                    .strong()
                                    .color(rally_color),
                            );
                        }
                    });
            });
    }

    // Prompt / status (vote text area). Keyboard-only like `CG_DrawVote`: answered with the
    // vote keys while mouse look stays captured, so no unclickable buttons are drawn.
    if let Some((kind, _)) = ui_state.prompt {
        let key_for = |command: &str, fallback: &'static str| {
            binds
                .as_deref()
                .and_then(|b| b.key_for_command(command))
                .map_or(fallback, InputKey::to_quake_name)
        };
        let prompt_keys = (key_for("vote yes", "F1"), key_for("vote no", "F2"));
        let r = vs.to_screen_auto(layout::VOTE);
        egui::Area::new(egui::Id::new("etgold_fireteam_prompt"))
            .fixed_pos(egui::pos2(content.min.x + r.x, content.min.y + r.y))
            .order(egui::Order::Foreground)
            .interactable(false)
            .show(ctx, |ui| {
                et_ingame_frame().show(ui, |ui| {
                    ui.label(quake_colored_layout_job(
                        &prompt_text(kind, state),
                        egui::FontId::proportional(12.0 * ts),
                        egui_colors::ACCENT_GOLD,
                    ));
                    ui.add_space(3.0);
                    crate::ui::input_hints::render_input_hint_row(
                        ui,
                        &[(prompt_keys.0, "Yes"), (prompt_keys.1, "No")],
                        10.5 * ts,
                    );
                });
            });
    } else if let Some((line, _)) = &ui_state.status {
        let r = vs.to_screen_auto(layout::VOTE);
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("etgold_ft_status"),
        ));
        let font = egui::FontId::proportional(12.0 * ts);
        let galley = painter.layout_no_wrap(line.clone(), font, egui_colors::ACCENT_GOLD);
        let pos = egui::pos2(content.min.x + r.x, content.min.y + r.y);
        let bg_rect = egui::Rect::from_min_size(
            pos - egui::vec2(6.0, 3.0),
            galley.size() + egui::vec2(12.0, 6.0),
        );
        painter.rect_filled(
            bg_rect,
            egui::CornerRadius::ZERO,
            egui_colors::ET_WINDOW_INGAME_BG,
        );
        painter.rect_stroke(
            bg_rect,
            egui::CornerRadius::ZERO,
            egui::Stroke::new(1.0, egui_colors::ET_BORDER),
            egui::StrokeKind::Inside,
        );
        painter.galley(pos, galley, egui_colors::ACCENT_GOLD);
    }

    // Admin / message menu (ET:Legacy sharp-bordered olive-slate chrome).
    if ui_state.show_menu {
        let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut sends: Vec<String> = Vec::new();
        let max_h = (content.height() - 80.0).clamp(240.0, 520.0);
        egui::Window::new("FIRETEAM")
            .id(egui::Id::new("etgold_fireteam_menu"))
            .title_bar(false)
            .frame(et_ingame_frame())
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::LEFT_CENTER, egui::vec2(16.0, 0.0))
            .default_width(300.0)
            .max_height(max_h)
            .show(ctx, |ui| {
                et_titlebar(ui, "FIRETEAM", |ui| {
                    if et_cancel_button(ui, "X", egui::vec2(22.0, 18.0)).clicked() {
                        close = true;
                    }
                });
                ui.add_space(6.0);
                egui::ScrollArea::vertical()
                    .id_salt("etgold_fireteam_menu_scroll")
                    .max_height((max_h - 46.0).max(160.0))
                    .show(ui, |ui| {
                        fireteam_menu(ui, state, &fireteams, &ui_state.selected, &mut sends);
                    });
            });
        if close {
            ui_state.show_menu = false;
        }
        for s in sends {
            forward.write(ForwardToServerCommand(s));
        }
    }

    // Overhead sprites over fireteam mates.
    if frame.active && cv_i("cg_fireteamSprites", 1) != 0 && ft.is_some_and(|f| f.members.len() > 1)
    {
        let Some((camera, cam_tf)) = cameras
            .iter()
            .filter(|(c, _)| c.is_active)
            .min_by_key(|(c, _)| c.order)
        else {
            return;
        };
        let generation = cvars.0.generation();
        let (normal, picked) = match cache.sprite_colors {
            Some((g, normal, picked)) if g == generation => (normal, picked),
            _ => {
                let normal = cvars
                    .0
                    .get_str("cg_fireteamSpritesColor")
                    .and_then(parse_color)
                    .unwrap_or([0, 255, 0, 255]);
                let picked = cvars
                    .0
                    .get_str("cg_fireteamSpritesColorSelected")
                    .and_then(parse_color)
                    .unwrap_or([255, 0, 0, 255]);
                cache.sprite_colors = Some((generation, normal, picked));
                (normal, picked)
            }
        };
        let members = ft.map_or(&[][..], |f| f.members.as_slice());
        let viewed_client = session.cgame.prediction.predicted_player_state().client_num;
        let target_scale = camera.target_scaling_factor().unwrap_or(1.0);
        let pixels_per_point = ctx.pixels_per_point();
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Background,
            egui::Id::new("etgold_ft_sprites"),
        ));
        for e in session.cgame.interpolated_entities() {
            if e.e_type != ET_PLAYER
                || e.number != e.client_num
                || e.client_num == state.local_client_num
                || e.client_num == viewed_client
                || !members.contains(&e.client_num)
            {
                continue;
            }
            let z_offset = fireteam_sprite_z_offset(e.e_flags, e.state.anim_movetype);
            let world =
                crate::render::coords::et_to_bevy_pos(e.origin + Vec3::new(0.0, 0.0, z_offset));
            let Ok(p) = camera.world_to_viewport(cam_tf, world) else {
                continue;
            };
            let c = if ui_state.selected.contains(&e.client_num) {
                picked
            } else {
                normal
            };
            let color = egui::Color32::from_rgba_unmultiplied(c[0], c[1], c[2], c[3]);
            let center = viewport_to_egui_pos(p, target_scale, pixels_per_point);
            let size = 14.0 * ts;
            if let Some(tex) = sprite_tex {
                painter.image(
                    tex,
                    egui::Rect::from_center_size(center, egui::vec2(size, size)),
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    color,
                );
            } else {
                let h = size * 0.5;
                painter.add(egui::Shape::convex_polygon(
                    vec![
                        center + egui::vec2(0.0, -h),
                        center + egui::vec2(h, 0.0),
                        center + egui::vec2(0.0, h),
                        center + egui::vec2(-h, 0.0),
                    ],
                    color,
                    egui::Stroke::new(1.0, egui::Color32::BLACK),
                ));
            }
        }
    }
}

/// Formats the compact monospace squad-rally status row appended inside the fireteam overlay
/// box on Territory / Frontline / Conquest maps (#167):
/// - Active & clear: `"RALLY: 9/12 · 1:24"` (compatible green)
/// - Enemy-blocked: `"RALLY BLOCKED"` (amber gold)
/// - Cooldown: `"RALLY CD 0:32"` (muted olive-grey)
/// - Fallback when a friendly supplied region advertises `has_rally_point` without `rl=` detail:
///   `"RALLY: ACTIVE"` (compatible green)
#[must_use]
pub fn format_rally_status_row(
    status: Option<FireteamRallyStatus>,
    team_has_rally_region: bool,
) -> Option<(String, egui::Color32)> {
    if let Some(s) = status {
        if s.active && s.enemy_blocked {
            return Some(("RALLY BLOCKED".to_owned(), egui_colors::ACCENT_GOLD));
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
            return Some((text, egui_colors::ACCENT_COMPATIBLE));
        }
        if s.cooldown_secs > 0 {
            let mins = s.cooldown_secs / 60;
            let secs = s.cooldown_secs % 60;
            return Some((
                format!("RALLY CD {mins}:{secs:02}"),
                egui_colors::TEXT_MUTED,
            ));
        }
        return None;
    }
    if team_has_rally_region {
        return Some(("RALLY: ACTIVE".to_owned(), egui_colors::ACCENT_COMPATIBLE));
    }
    None
}

/// Converts a Bevy logical viewport coordinate (`Camera::world_to_viewport`) into `egui` points,
/// accounting for OS DPI scaling (`target_scale_factor`) and `egui` zoom (`ctx.pixels_per_point`).
#[must_use]
pub fn viewport_to_egui_pos(
    viewport_pos: Vec2,
    target_scale_factor: f32,
    pixels_per_point: f32,
) -> egui::Pos2 {
    let to_points = if pixels_per_point.is_finite()
        && pixels_per_point > 0.0
        && target_scale_factor.is_finite()
        && target_scale_factor > 0.0
    {
        target_scale_factor / pixels_per_point
    } else {
        1.0
    };
    egui::pos2(viewport_pos.x * to_points, viewport_pos.y * to_points)
}

/// Vertical offset above a player's ET origin for the overhead fireteam sprite.
#[must_use]
pub const fn fireteam_sprite_z_offset(e_flags: i32, anim_movetype: i32) -> f32 {
    if e_flags & EF_DEAD != 0 {
        16.0
    } else if anim_movetype != 0 {
        38.0
    } else {
        56.0
    }
}

#[inline]
pub(super) const fn cg_class_slot(class: CgClass) -> usize {
    match class {
        CgClass::Soldier => 0,
        CgClass::Medic => 1,
        CgClass::Engineer => 2,
        CgClass::FieldOps => 3,
        CgClass::CovertOps => 4,
    }
}

fn fireteam_row(
    ui: &mut egui::Ui,
    row: &FireteamRow,
    formatted: &FormattedFireteamRow,
    style: i32,
    ts: f32,
    class_tex: &[Option<egui::TextureId>; 5],
) {
    let status = status_color(row.health);
    let frame = if style & FT_STATUS_COLOR_ROW != 0 && row.health < 80 {
        egui::Frame::default().fill(status.gamma_multiply(0.25))
    } else if row.selected {
        egui::Frame::default().fill(egui::Color32::from_rgba_unmultiplied(0xd8, 0xae, 0x48, 40))
    } else {
        egui::Frame::default()
    };
    frame.show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new(if row.leader {
                    "*"
                } else if row.selected {
                    ">"
                } else {
                    " "
                })
                .monospace()
                .size(11.0 * ts)
                .color(egui_colors::ACCENT_GOLD),
            );
            let class_icon =
                |ui: &mut egui::Ui, class: CgClass| match class_tex[cg_class_slot(class)] {
                    Some(tex) => icon(ui, tex, 14.0 * ts),
                    None => {
                        ui.label(
                            egui::RichText::new(ui_class(class).short_code())
                                .monospace()
                                .size(11.0 * ts)
                                .color(egui_colors::ACCENT_GOLD),
                        );
                    }
                };
            class_icon(ui, row.class);
            if style & FT_LATCHED_CLASS != 0 && row.latched_class != row.class {
                ui.label(
                    egui::RichText::new("->")
                        .size(10.0 * ts)
                        .color(egui_colors::TEXT_MUTED),
                );
                class_icon(ui, row.latched_class);
            }
            let name_color = if style & FT_STATUS_COLOR_NAME != 0 {
                status
            } else {
                egui_colors::TEXT_PARCHMENT
            };
            ui.label(quake_colored_layout_job(
                &formatted.name,
                egui::FontId::monospace(11.0 * ts),
                name_color,
            ));
            if style & FT_HEALTH_TEXT != 0 {
                ui.label(
                    egui::RichText::new(formatted.health.as_str())
                        .monospace()
                        .size(11.0 * ts)
                        .color(status),
                );
            }
            if style & FT_MINI_HEALTH_BAR != 0 {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(28.0 * ts, 6.0 * ts), egui::Sense::hover());
                ui.painter()
                    .rect_filled(rect, 0.0, egui::Color32::from_black_alpha(160));
                let frac = (row.health.max(0) as f32 / 100.0).clamp(0.0, 1.0);
                let mut fill = rect;
                fill.set_width(rect.width() * frac);
                ui.painter().rect_filled(fill, 0.0, status);
            }
            ui.label(quake_colored_layout_job(
                &formatted.location,
                egui::FontId::proportional(11.0 * ts),
                egui_colors::TEXT_MUTED,
            ));
        });
    });
}
