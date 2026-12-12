//! Shared fireteam overlay row formatting (`cg_fireteamoverlay.c`) and on-demand egui prompt /
//! status / admin menu windows.
//!
//! The always-on compact fireteam HUD box and overhead teammate sprites live in
//! [`super::hud_nodes`] as native `bevy_ui` nodes so normal gameplay executes zero `bevy_egui`
//! work.

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use etgold_cgame::territory::FireteamRallyStatus;
use etgold_cgame::{CGameState, FireteamInfo, PlayerClass as CgClass};

use crate::bridge::ClientGameSession;
use crate::cmd::ForwardToServerCommand;
use crate::i18n::{tr, tr_fmt, tr_shared};
use crate::input::{InputKey, KeyBindTable};
use crate::render::characters::EF_DEAD;
use crate::ui::hud::layout;
use crate::ui::state::{CvarStore, HudViewModel, UiScreen};
use crate::ui::theme::{
    egui_colors, et_close_x_button, et_ingame_frame, et_titlebar, quake_colored_layout_job,
};
use crate::ui::virtual_screen::VirtualScreen;

use super::commands::{FireteamUiState, prompt_text};
use super::menus::fireteam_menu;
use super::{
    FT_COLORLESS_NAME, FT_SPAWN_POINT, FT_SPAWN_POINT_LOC, FT_STATUS_COLOR_NAME, FireteamRow,
    FireteamTable, MAX_FIRETEAMS, align_name, fireteam_of, truncate_visible,
};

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
pub(super) const FIRETEAM_ICON_PATHS: [&str; MAX_FIRETEAMS as usize] = [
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

/// Signature of every [`super::build_rows`] input, so the live rows (location lookups, name
/// clones) are rebuilt only when something they show changes.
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
pub(super) struct FormattedFireteamRow {
    pub(super) name: String,
    pub(super) health: String,
    pub(super) location: String,
}

/// Invalidating key for cached formatted fireteam rows.
#[derive(PartialEq, Eq)]
pub(super) struct RowFormatKey {
    pub(super) rows_key: u64,
    pub(super) fmt_style: i32,
    pub(super) name_max: usize,
    pub(super) name_align: i32,
    pub(super) selected_spawn_point: u8,
    pub(super) spawn_name: String,
}

pub(super) fn format_fireteam_rows(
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

/// Draws on-demand fireteam prompts (`invitation`/`application`/`proposition`), status replies,
/// and the mouse-driven admin / message window (`mp_fireteamwindow`). Never runs during pure
/// gameplay (gated by `any_egui_overlay_visible`).
#[allow(clippy::too_many_arguments)]
pub fn render_fireteam_system(
    mut contexts: EguiContexts,
    hints: crate::ui::controller_nav::PadHints,
    screen: Res<State<UiScreen>>,
    session: Res<ClientGameSession>,
    cvars: Res<CvarStore>,
    hud: Option<Res<HudViewModel>>,
    table: Res<FireteamTable>,
    mut ui_state: ResMut<FireteamUiState>,
    binds: Option<Res<KeyBindTable>>,
    mut forward: MessageWriter<ForwardToServerCommand>,
) {
    if *screen.get() != UiScreen::InGame {
        return;
    }
    let draw_prompt = ui_state.prompt.is_some();
    let draw_status = ui_state.status.is_some();
    let draw_menu = ui_state.show_menu;
    if !draw_prompt && !draw_status && !draw_menu {
        return;
    }

    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let state = &session.cgame.state;
    let content = ctx.content_rect();
    let hud_scale = fireteam_hud_scale(&cvars.0, hud.as_deref());
    let vs = VirtualScreen::new(content.width(), content.height(), hud_scale);
    let ts = (vs.scale / 2.0).clamp(0.6, 2.0);

    // Prompt / status (vote text area). Like `CG_DrawVote`: answered with the
    // pause menu or vote keys while mouse look stays captured, so no unclickable buttons are drawn.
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
                    if let Some(style) = hints.style() {
                        crate::ui::input_hints::render_input_hint(
                            ui,
                            style.short_label(crate::input::PadKey::Start),
                            &tr("VOTE"),
                            10.5 * ts,
                        );
                        return;
                    }
                    let yes_label = tr_shared("Yes");
                    let no_label = tr_shared("No");
                    crate::ui::input_hints::render_input_hint_row(
                        ui,
                        &[
                            (prompt_keys.0, yes_label.as_ref()),
                            (prompt_keys.1, no_label.as_ref()),
                        ],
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
        let fireteams = table.fireteams(state);
        let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut sends: Vec<String> = Vec::new();
        let max_h = (content.height() - 80.0).clamp(240.0, 520.0);
        let ft_title = tr("FIRETEAM");
        egui::Window::new(ft_title.as_str())
            .id(egui::Id::new("etgold_fireteam_menu"))
            .title_bar(false)
            .frame(et_ingame_frame())
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::LEFT_CENTER, egui::vec2(16.0, 0.0))
            .default_width(300.0)
            .max_height(max_h)
            .show(ctx, |ui| {
                et_titlebar(ui, &ft_title, |ui| {
                    if et_close_x_button(ui).clicked() {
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
            return Some((tr("RALLY BLOCKED"), egui_colors::ACCENT_GOLD));
        }
        if s.active {
            let mins = s.time_left_secs / 60;
            let secs = s.time_left_secs % 60;
            let clock = format!("{mins}:{secs:02}");
            let rem = s.remaining_spawns.to_string();
            let text = if s.max_spawns > 0 {
                let max = s.max_spawns.to_string();
                tr_fmt("RALLY: %s/%s · %s", &[&rem, &max, &clock])
            } else {
                tr_fmt("RALLY: %s · %s", &[&rem, &clock])
            };
            return Some((text, egui_colors::ACCENT_COMPATIBLE));
        }
        if s.cooldown_secs > 0 {
            let mins = s.cooldown_secs / 60;
            let secs = s.cooldown_secs % 60;
            let clock = format!("{mins}:{secs:02}");
            return Some((tr_fmt("RALLY CD %s", &[&clock]), egui_colors::TEXT_MUTED));
        }
        return None;
    }
    if team_has_rally_region {
        return Some((tr("RALLY: ACTIVE"), egui_colors::ACCENT_COMPATIBLE));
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
