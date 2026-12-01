//! Limbo Menu & Interactive Tactical Command Map (`L` key — Issues #32, #94, #115).
//!
//! Styled after ET:Legacy `cg_limbopanel.c`: a full-frame sharp-bordered military dossier split
//! with the interactive Command Map and Objectives/Briefing on the left (~54% width), Team /
//! Class / Weapons / Deployment loadout controls on the right (~46% width), and the classic
//! `CANCEL` / `OK` bottom bar.
//!
//! While connected the command map is the real `levelshots/<map>_cc` image projected with the
//! worldspawn mapcoords ([`crate::ui::command_map`]), with live objectives, teammates and this
//! team's spawn flags; clicking a flag (or a spawn button) runs `setspawnpt N`. Offline (no
//! live cgame) the tactical `A`–`H` / `1`–`8` grid command map from the view-model is shown.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use etgold_cgame::{
    CGameState, PlayerClass as CgClass, Team as CgTeam, TeamRestrictions, WeaponId,
};

use crate::audio::UiAudioCue;
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::input::ConsoleCommandEvent;
use crate::ui::command_map::{
    CommandMapData, LiveMapView, MapIcon, MapPaintScratch, MapTextures, PrimaryObjectiveSummary,
    collect_map_icons_into, limbo_command_map_with_time, primary_objective_summary,
};
use crate::ui::fireteam::{FireteamTable, fireteam_of};
use crate::ui::limbo_preview::{LIMBO_PREVIEW_SIZE, LimboPreview, preview_key};
use crate::ui::state::{
    HudViewModel, LimboActionEvent, LimboViewModel, MapMarkerKind, PlayerClass, ServerGame, Team,
    UiOverlays, UiScreen,
};
use crate::ui::theme::{
    egui_colors, et_button, et_dossier_plate_frame, et_led_lamp, et_limbo_frame,
    et_parchment_frame, et_primary_button, et_split_flap_counter, paint_bevel_and_rivets,
    wire_ui_button_audio,
};
use crate::ui::vfs_assets::{
    UiVfsImages, class_icon_path, egui_texture, stock_weapon_icon_fallback, team_flag_path,
    weapon_icon_path,
};

/// Tactical grid column headers along the top edge of the offline Command Map (`A`–`H`).
const GRID_COL_LABELS: [&str; 8] = ["A", "B", "C", "D", "E", "F", "G", "H"];
/// Tactical grid row headers along the left edge of the offline Command Map (`1`–`8`).
const GRID_ROW_LABELS: [&str; 8] = ["1", "2", "3", "4", "5", "6", "7", "8"];

/// Live command map inputs for one frame.
struct LiveMap<'a> {
    state: &'a CGameState,
    live: &'a LiveMapView,
    data: &'a CommandMapData,
    textures: &'a MapTextures,
    icons: &'a [MapIcon],
}

/// Invalidating key for [`LimboIcons`] cached in [`LimboCache`].
#[derive(Debug, Clone, PartialEq, Eq)]
struct LimboIconsKey {
    has_ui_images: bool,
    server_game: ServerGame,
    selected_team: Team,
    selected_class: PlayerClass,
    selected_weapon: String,
}

/// Reusable per-frame state and cached egui textures for [`render_limbo_menu_system`].
#[derive(Default)]
pub struct LimboCache {
    was_open: bool,
    textures: MapTextures,
    live: LiveMapView,
    icons: Vec<MapIcon>,
    scratch: MapPaintScratch,
    limbo_icons: LimboIcons,
    limbo_icons_key: Option<LimboIconsKey>,
}

/// Pre-registered egui texture handles for Limbo VFS art (flags, class emblems, weapon silhouettes).
#[derive(Default)]
pub(crate) struct LimboIcons {
    axis_flag: Option<(egui::TextureId, egui::Vec2)>,
    allies_flag: Option<(egui::TextureId, egui::Vec2)>,
    classes: [Option<(egui::TextureId, egui::Vec2)>; 5],
    weapons: HashMap<&'static str, (egui::TextureId, egui::Vec2)>,
}

impl LimboIcons {
    /// Registers every Limbo icon needed for the current frame before borrowing `contexts.ctx_mut()`.
    pub(crate) fn register(
        contexts: &mut EguiContexts,
        ui_images: &UiVfsImages,
        limbo: &LimboViewModel,
    ) -> Self {
        let mut out = Self::default();
        if ui_images.is_empty() {
            return out;
        }
        out.axis_flag =
            team_flag_path(Team::Axis).and_then(|p| egui_texture(contexts, ui_images, p));
        out.allies_flag =
            team_flag_path(Team::Allies).and_then(|p| egui_texture(contexts, ui_images, p));
        for (slot, class) in out.classes.iter_mut().zip(PlayerClass::ALL) {
            *slot = egui_texture(contexts, ui_images, class_icon_path(class));
        }
        let mut register_weapon = |name: &str| {
            if let Some(path) = weapon_icon_path(name)
                && let Entry::Vacant(slot) = out.weapons.entry(path)
                && let Some(tex) = egui_texture(contexts, ui_images, path).or_else(|| {
                    stock_weapon_icon_fallback(path)
                        .and_then(|stock| egui_texture(contexts, ui_images, stock))
                })
            {
                slot.insert(tex);
            }
        };
        for &weapon in limbo.primary_weapons() {
            register_weapon(weapon);
        }
        register_weapon(&limbo.selected_weapon);
        if limbo.selected_team != Team::Spectator {
            for (secondary, ..) in crate::bridge::cgame_cmds::secondary_weapons_for(
                cg_team(limbo.selected_team),
                cg_class(limbo.selected_class),
            ) {
                register_weapon(etgold_cgame::weapon_def(secondary).name);
            }
        }
        out
    }

    #[must_use]
    pub(crate) fn team_flag(&self, team: Team) -> Option<(egui::TextureId, egui::Vec2)> {
        match team {
            Team::Axis => self.axis_flag,
            Team::Allies => self.allies_flag,
            Team::Spectator => None,
        }
    }

    #[must_use]
    pub(crate) fn class_icon(&self, class: PlayerClass) -> Option<(egui::TextureId, egui::Vec2)> {
        let idx = match class {
            PlayerClass::Soldier => 0,
            PlayerClass::Medic => 1,
            PlayerClass::Engineer => 2,
            PlayerClass::FieldOps => 3,
            PlayerClass::CovertOps => 4,
        };
        self.classes[idx]
    }

    #[must_use]
    pub(crate) fn weapon_icon(&self, weapon_name: &str) -> Option<(egui::TextureId, egui::Vec2)> {
        let path = weapon_icon_path(weapon_name)?;
        self.weapons.get(path).copied()
    }
}

/// Renders the Limbo Menu overlay (`L`) with Command Map, Briefing, Team, Class, Weapons, and
/// Deployment summary.
#[allow(clippy::too_many_arguments)]
pub fn render_limbo_menu_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    mut overlays: ResMut<UiOverlays>,
    mut limbo: ResMut<LimboViewModel>,
    mut actions: MessageWriter<LimboActionEvent>,
    session: Res<ClientGameSession>,
    frame: Res<LiveFrame>,
    map: Res<CommandMapData>,
    fireteams: Res<FireteamTable>,
    ui_images: Option<Res<UiVfsImages>>,
    hud: Option<Res<HudViewModel>>,
    mut console_cmds: MessageWriter<ConsoleCommandEvent>,
    mut preview: Option<ResMut<LimboPreview>>,
    time: Option<Res<Time<Real>>>,
    mut cache: Local<LimboCache>,
) {
    let cache = &mut *cache;
    if ui_images.as_ref().is_some_and(|u| u.is_changed()) {
        cache.limbo_icons_key = None;
    }
    if map.is_changed() {
        cache.textures.synced = None;
    }
    if *screen.get() != UiScreen::InGame || !overlays.show_limbo {
        cache.was_open = false;
        if let Some(preview) = preview.as_deref_mut()
            && preview.wanted.is_some()
        {
            preview.wanted = None;
        }
        return;
    }
    if !cache.was_open && frame.active {
        // `CG_LimboPanel_Setup`: start from the server's loadout, dropping cancelled edits.
        sync_limbo_from_server(&mut limbo, &session.cgame.state);
    }
    cache.was_open = true;

    if map.is_changed() || cache.textures.synced.is_none() {
        cache.textures.sync(&mut contexts, &map);
    }

    // Register VFS team flags, class icons, and weapon silhouettes before borrowing `ctx_mut()`,
    // reusing cached handles while `UiVfsImages` and the selected loadout are unchanged.
    let has_ui_images = ui_images.is_some();
    let icons_stale = cache.limbo_icons_key.as_ref().is_none_or(|k| {
        k.has_ui_images != has_ui_images
            || k.server_game != limbo.server_game
            || k.selected_team != limbo.selected_team
            || k.selected_class != limbo.selected_class
            || k.selected_weapon != limbo.selected_weapon
    });
    if icons_stale {
        cache.limbo_icons = ui_images
            .as_deref()
            .map(|imgs| LimboIcons::register(&mut contexts, imgs, &limbo))
            .unwrap_or_default();
        cache.limbo_icons_key = Some(LimboIconsKey {
            has_ui_images,
            server_game: limbo.server_game,
            selected_team: limbo.selected_team,
            selected_class: limbo.selected_class,
            selected_weapon: limbo.selected_weapon.clone(),
        });
    }

    if frame.active {
        let state = &session.cgame.state;
        cache.live.refresh(&session);
        let fireteams_ref = fireteams.fireteams(state);
        let fireteam = fireteam_of(&fireteams_ref, cache.live.local_client)
            .map_or(&[][..], |f| f.members.as_slice());
        collect_map_icons_into(&mut cache.icons, state, &cache.live, fireteam, true, true);
    }

    let LimboCache {
        textures,
        live,
        icons: map_icons,
        scratch,
        limbo_icons,
        ..
    } = cache;
    let textures = &*textures;
    let live = &*live;
    let map_icons = map_icons.as_slice();
    let icons = &*limbo_icons;

    let live_map = frame.active.then(|| LiveMap {
        state: &session.cgame.state,
        live,
        data: &map,
        textures,
        icons: map_icons,
    });

    let offline_levelshot = if live_map.is_none() {
        textures.levelshot
    } else {
        None
    };

    let availability = live_map
        .as_ref()
        .map(|live| LimboAvailability::compute(live.state, &limbo));
    let live_state = live_map.as_ref().map(|live| live.state);
    let skills: &[u8] = live_state
        .and_then(CGameState::local_player)
        .map_or(&[], |p| p.skill_levels.as_slice());

    // 3D character preview (`CG_LimboPanel_RenderHead`): request this frame's selection and
    // register last frame's render target.
    let preview_tex = preview.as_deref_mut().and_then(|preview| {
        let rank = live_state
            .and_then(CGameState::local_player)
            .map_or(0, |p| p.rank);
        let weapon = weapon_number_in_game(&limbo, &limbo.selected_weapon).map(WeaponId::as_i32);
        preview.wanted = preview_key(&limbo, weapon, rank);
        preview
            .texture(&mut contexts)
            .filter(|_| preview.wanted.is_some())
    });

    let now_secs = time.as_deref().map_or(0.0, Time::elapsed_secs_f64);
    let primary_obj = live_map
        .as_ref()
        .and_then(|lm| primary_objective_summary(lm.icons, lm.live.origin.truncate()));

    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let mut spawn_cmd: Option<u32> = None;
    let mut close_limbo = false;

    let effective_map_name = if !limbo.map_name.trim().is_empty() {
        limbo.map_name.as_str()
    } else if !map.map_name.trim().is_empty() {
        map.map_name.as_str()
    } else {
        "UNKNOWN"
    };
    let map_title = effective_map_name.to_ascii_uppercase();
    let spawn_label = active_spawn_label(live_map.as_ref(), &limbo);

    let (mission_time_digits, reinforce_digits, xp_digits) = if let Some(hud) = hud.as_deref() {
        let remaining = hud.round_limit_secs.saturating_sub(hud.round_time_secs);
        let mins = (remaining / 60).min(99);
        let secs = remaining % 60;
        (
            format!("{mins:02} {secs:02}"),
            format!("{:02}", hud.reinforce_secs.min(99)),
            format!("{:04}", hud.xp.clamp(0, 9999)),
        )
    } else {
        ("30 00".to_owned(), "20".to_owned(), "0000".to_owned())
    };
    let auto_spawn = live_map.as_ref().map_or(limbo.selected_spawn_id == 0, |l| {
        l.state.limbo.selected_spawn_point == 0
    });

    let viewport = ctx.content_rect().size();
    let win_w = (viewport.x * 0.92).clamp(540.0, 1000.0);
    let win_h = (viewport.y * 0.90).clamp(420.0, 640.0);

    let limbo_win = egui::Window::new("LIMBO MENU")
        .id(egui::Id::new("etgold_limbo_menu"))
        .title_bar(false)
        .frame(et_limbo_frame())
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .fixed_size(egui::vec2(win_w, win_h))
        .show(ctx, |ui| {
            // Top brushed-steel Limbo header strip (`13_limbo_menu.png`):
            // COMMAND MAP + MISSION TIME / REINFORCEMENTS split-flap counters | PLAYER SETUP + XP.
            let spacing = ui.spacing().item_spacing.x;
            let usable = (win_w - 18.0 - spacing).max(480.0);
            let left_width = (usable * 0.49).floor();
            let right_width = (usable - left_width).max(240.0);

            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(left_width, 22.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.label(
                            egui::RichText::new("COMMAND MAP")
                                .size(14.0)
                                .strong()
                                .color(egui_colors::ET_TEXT_HOVER),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            et_split_flap_counter(ui, "REINFORCEMENTS", &reinforce_digits);
                            ui.add_space(6.0);
                            et_split_flap_counter(ui, "MISSION TIME", &mission_time_digits);
                        });
                    },
                );
                ui.allocate_ui_with_layout(
                    egui::vec2(right_width, 22.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.label(
                            egui::RichText::new("PLAYER SETUP")
                                .size(14.0)
                                .strong()
                                .color(egui_colors::ET_TEXT_HOVER),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            et_split_flap_counter(ui, "XP", &xp_digits);
                            ui.add_space(6.0);
                            ui.label(
                                egui::RichText::new(map_title)
                                    .monospace()
                                    .size(11.0)
                                    .strong()
                                    .color(egui_colors::ET_TEXT_HEADER),
                            );
                        });
                    },
                );
            });
            ui.add_space(5.0);

            // Classic W:ET Limbo split-pane chassis:
            // LEFT PANE (~49%): COMMAND MAP + parchment OBJECTIVES
            // RIGHT PANE (~51%): TEAM + CLASS + WEAPONS + parchment DEPLOYMENT + OK/CANCEL
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.set_min_width(left_width);
                    ui.set_max_width(left_width);
                    et_dossier_plate_frame().show(ui, |ui| {
                        ui.set_width((left_width - 14.0).max(200.0));
                        match &live_map {
                            Some(live) => {
                                spawn_cmd =
                                    render_live_command_map(ui, live, &limbo, now_secs, scratch);
                            }
                            None => {
                                render_offline_command_map(
                                    ui,
                                    offline_levelshot,
                                    &mut limbo,
                                    &mut actions,
                                );
                            }
                        }
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("OBJECTIVES")
                                .size(12.5)
                                .strong()
                                .color(egui_colors::ET_TEXT_HOVER),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                egui::RichText::new(if auto_spawn {
                                    "AUTO SPAWNPOINT".to_owned()
                                } else {
                                    format!("SPAWN: {}", spawn_label.to_ascii_uppercase())
                                })
                                .monospace()
                                .size(10.5)
                                .strong()
                                .color(egui_colors::ET_TEXT_HOVER),
                            );
                            et_led_lamp(
                                ui,
                                if auto_spawn {
                                    egui_colors::ET_LED_RED_ON
                                } else {
                                    egui_colors::ET_LED_GREEN_ON
                                },
                                true,
                            );
                        });
                    });
                    ui.add_space(2.0);
                    et_parchment_frame().show(ui, |ui| {
                        ui.set_width((left_width - 16.0).max(200.0));
                        render_objectives_briefing(ui, &limbo, primary_obj.as_ref());
                    });
                });

                ui.vertical(|ui| {
                    ui.set_min_width(right_width);
                    ui.set_max_width(right_width);
                    let is_spectator = limbo.selected_team == Team::Spectator;
                    et_dossier_plate_frame().show(ui, |ui| {
                        ui.set_width((right_width - 14.0).max(200.0));
                        render_team_selector(
                            ui,
                            &mut limbo,
                            icons,
                            availability.as_ref(),
                            &mut actions,
                        );
                    });
                    ui.add_space(5.0);
                    et_dossier_plate_frame().show(ui, |ui| {
                        ui.set_width((right_width - 14.0).max(200.0));
                        ui.horizontal_top(|ui| {
                            let card_w = if preview_tex.is_some() {
                                PREVIEW_CARD_WIDTH + ui.spacing().item_spacing.x
                            } else {
                                0.0
                            };
                            ui.vertical(|ui| {
                                ui.set_width((ui.available_width() - card_w).max(160.0));
                                ui.add_enabled_ui(!is_spectator, |ui| {
                                    render_class_selector(
                                        ui,
                                        &mut limbo,
                                        icons,
                                        availability.as_ref(),
                                        &mut actions,
                                    );
                                });
                            });
                            if let Some(tex) = preview_tex {
                                render_character_preview(ui, tex, &limbo);
                            }
                        });
                    });
                    ui.add_space(5.0);
                    et_dossier_plate_frame().show(ui, |ui| {
                        ui.set_width((right_width - 14.0).max(200.0));
                        if is_spectator {
                            ui.label(
                                egui::RichText::new(
                                    "SPECTATOR — Join Axis or Allies to select a class and weapon.",
                                )
                                .monospace()
                                .size(11.0)
                                .color(egui_colors::ET_TEXT_BUTTON),
                            );
                        } else {
                            render_weapon_selector(ui, &mut limbo, icons, live_state, &mut actions);
                            ui.add_space(4.0);
                            render_secondary_selector(ui, &mut limbo, skills);
                        }
                    });
                    ui.add_space(5.0);
                    // Aged parchment player / deployment nameplate matching `13_limbo_menu.png`.
                    et_parchment_frame().show(ui, |ui| {
                        ui.set_width((right_width - 16.0).max(200.0));
                        render_deployment_summary(ui, &limbo, icons, &spawn_label);
                    });

                    // Classic W:ET Limbo bottom-right 2-button bar: OK / CANCEL.
                    ui.add_space(6.0);
                    let btn_w = ((right_width - 8.0) * 0.5).clamp(100.0, 220.0);
                    ui.horizontal(|ui| {
                        if et_primary_button(ui, "OK", egui::vec2(btn_w, 26.0)).clicked() {
                            actions.write(LimboActionEvent::ConfirmAndClose);
                            close_limbo = true;
                        }
                        if et_button(ui, "CANCEL", egui::vec2(btn_w, 26.0)).clicked() {
                            close_limbo = true;
                        }
                    });
                });
            });
        });

    if let Some(inner) = limbo_win {
        paint_bevel_and_rivets(
            &ctx.layer_painter(inner.response.layer_id),
            inner.response.rect.shrink(1.0),
            true,
        );
    }

    if let Some(id) = spawn_cmd {
        limbo.selected_spawn_id = id;
        actions.write(LimboActionEvent::SelectSpawn(id));
        console_cmds.write(ConsoleCommandEvent(format!("setspawnpt {id}")));
    }

    if close_limbo {
        overlays.show_limbo = false;
    }
}

/// Live command map (`CG_DrawMap` interactive) + compact spawnpoint selector buttons.
fn render_live_command_map(
    ui: &mut egui::Ui,
    map: &LiveMap<'_>,
    limbo: &LimboViewModel,
    now_secs: f64,
    scratch: &mut MapPaintScratch,
) -> Option<u32> {
    let side = ui.available_width().clamp(220.0, 352.0);
    let coords = map.data.effective_coords(map.state);
    let mut picked = None;

    ui.vertical_centered(|ui| {
        picked = limbo_command_map_with_time(
            ui,
            egui::vec2(side, side),
            coords.as_ref(),
            map.textures,
            map.icons,
            now_secs,
            scratch,
        )
        .map(u32::from);
    });

    ui.add_space(5.0);
    let selected = u32::from(map.state.limbo.selected_spawn_point);
    let spectator = matches!(map.live.team, CgTeam::Spectator | CgTeam::Free);
    ui.horizontal_wrapped(|ui| {
        if spawn_chip_button(ui, "Auto (0)", selected == 0) {
            picked = Some(0);
        }
        for s in map.state.spawn_points.values() {
            if !s.active || (!spectator && s.team != map.live.team) {
                continue;
            }
            let id = u32::from(s.index);
            let label = format!("#{id} {}", etgold_cvar::strip_colors(&s.name));
            let is_sel = selected == id || (limbo.selected_spawn_id == id && selected == 0);
            if spawn_chip_button(ui, &label, is_sel) {
                picked = Some(id);
            }
        }
    });
    picked
}

/// Offline tactical Command Map with `A`–`H` / `1`–`8` grid coordinates and clickable spawn pins.
fn render_offline_command_map(
    ui: &mut egui::Ui,
    levelshot: Option<egui::TextureId>,
    limbo: &mut LimboViewModel,
    actions: &mut MessageWriter<LimboActionEvent>,
) {
    let side = ui.available_width().clamp(220.0, 340.0);
    let mut clicked_spawn: Option<u32> = None;

    ui.vertical_centered(|ui| {
        let (outer, response) =
            ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::click());
        let painter = ui.painter_at(outer);

        // Reserve 16px top/left strips for A-H and 1-8 tactical grid labels.
        let axis_pad = 16.0;
        let map_rect = egui::Rect::from_min_max(
            egui::pos2(outer.left() + axis_pad, outer.top() + axis_pad),
            outer.max,
        );

        // Backdrop and grid header bars.
        painter.rect_filled(outer, egui::CornerRadius::ZERO, egui_colors::ET_TAB_BG);
        painter.rect_filled(
            map_rect,
            egui::CornerRadius::ZERO,
            egui::Color32::from_rgb(0x16, 0x1d, 0x14),
        );
        if let Some(tex) = levelshot {
            painter.image(
                tex,
                map_rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        }

        let cols = GRID_COL_LABELS.len();
        let rows = GRID_ROW_LABELS.len();
        let col_w = map_rect.width() / cols as f32;
        let row_h = map_rect.height() / rows as f32;
        let grid_stroke = egui::Stroke::new(1.0, egui::Color32::from_rgb(0x25, 0x30, 0x22));

        for col in 0..cols {
            let x = map_rect.left() + col as f32 * col_w;
            if col > 0 {
                painter.line_segment(
                    [
                        egui::pos2(x, map_rect.top()),
                        egui::pos2(x, map_rect.bottom()),
                    ],
                    grid_stroke,
                );
            }
            if let Some(label) = grid_col_label(col) {
                painter.text(
                    egui::pos2(x + col_w * 0.5, outer.top() + axis_pad * 0.5),
                    egui::Align2::CENTER_CENTER,
                    label,
                    egui::FontId::monospace(9.5),
                    egui_colors::ET_TEXT_HEADER,
                );
            }
        }

        for row in 0..rows {
            let y = map_rect.top() + row as f32 * row_h;
            if row > 0 {
                painter.line_segment(
                    [
                        egui::pos2(map_rect.left(), y),
                        egui::pos2(map_rect.right(), y),
                    ],
                    grid_stroke,
                );
            }
            if let Some(label) = grid_row_label(row) {
                painter.text(
                    egui::pos2(outer.left() + axis_pad * 0.5, y + row_h * 0.5),
                    egui::Align2::CENTER_CENTER,
                    label,
                    egui::FontId::monospace(9.5),
                    egui_colors::ET_TEXT_HEADER,
                );
            }
        }

        painter.rect_stroke(
            map_rect,
            egui::CornerRadius::ZERO,
            egui::Stroke::new(1.0, egui_colors::ET_BORDER),
            egui::StrokeKind::Inside,
        );
        painter.rect_stroke(
            outer,
            egui::CornerRadius::ZERO,
            egui::Stroke::new(1.0, egui_colors::ET_BORDER),
            egui::StrokeKind::Inside,
        );

        // Helper to draw a legible tactical tag pill behind map labels, clamped inside `map_rect`.
        let paint_map_tag =
            |pos: egui::Pos2, text: String, font: egui::FontId, fg: egui::Color32| {
                let galley = painter.layout_no_wrap(text, font, fg);
                let pad = egui::vec2(4.0, 1.5);
                let sz = galley.size() + pad * 2.0;
                let cx = pos.x.clamp(
                    map_rect.left() + sz.x * 0.5 + 2.0,
                    map_rect.right() - sz.x * 0.5 - 2.0,
                );
                let cy = pos.y.clamp(
                    map_rect.top() + sz.y * 0.5 + 2.0,
                    map_rect.bottom() - sz.y * 0.5 - 2.0,
                );
                let pill = egui::Rect::from_center_size(egui::pos2(cx, cy), sz);
                painter.rect_filled(
                    pill,
                    egui::CornerRadius::ZERO,
                    egui::Color32::from_rgba_unmultiplied(10, 14, 10, 195),
                );
                painter.galley(pill.min + pad, galley, fg);
            };

        // Objective, hazard, and teammate markers.
        for marker in &limbo.markers {
            let pos = map_norm_to_screen(map_rect, marker.norm_pos);
            let (color, glyph, radius) = match marker.kind {
                MapMarkerKind::Objective => (egui_colors::ACCENT_GOLD, "OBJ", 7.5),
                MapMarkerKind::Teammate => (team_egui_color(marker.team), "•", 4.5),
                MapMarkerKind::LocalPlayer => (egui_colors::ACCENT_COMPATIBLE, "YOU", 6.0),
                MapMarkerKind::Hazard => (egui_colors::ACCENT_CRIMSON, "!", 7.0),
            };
            painter.circle_filled(pos, radius, color);
            painter.circle_stroke(
                pos,
                radius + 1.0,
                egui::Stroke::new(1.0, egui::Color32::from_black_alpha(180)),
            );
            // Offset label above marker, shifting further up if a spawn pin sits right above it.
            let near_spawn_above = limbo.spawn_points.iter().any(|p| {
                let sp = map_norm_to_screen(map_rect, p.norm_pos);
                (sp.x - pos.x).abs() < 64.0 && sp.y <= pos.y && (pos.y - sp.y) < 34.0
            });
            let label_y = if near_spawn_above {
                pos.y + radius + 11.0
            } else {
                pos.y - radius - 10.5
            };
            paint_map_tag(
                egui::pos2(pos.x, label_y),
                format!("{glyph}: {}", marker.label),
                egui::FontId::proportional(10.0),
                egui_colors::TEXT_PARCHMENT,
            );
        }

        // Clickable spawnpoint pins.
        let click_pos = response
            .clicked()
            .then(|| response.interact_pointer_pos())
            .flatten();

        for pin in &limbo.spawn_points {
            let pos = map_norm_to_screen(map_rect, pin.norm_pos);
            let is_selected = limbo.selected_spawn_id == pin.id;
            let pin_color = team_egui_color(pin.team);
            let radius = if is_selected { 10.5 } else { 8.0 };

            painter.circle_filled(pos, radius, pin_color);
            painter.circle_stroke(
                pos,
                radius + 2.0,
                egui::Stroke::new(
                    if is_selected { 2.0 } else { 1.0 },
                    if is_selected {
                        egui_colors::ACCENT_GOLD
                    } else {
                        egui_colors::TEXT_PARCHMENT
                    },
                ),
            );
            painter.text(
                pos,
                egui::Align2::CENTER_CENTER,
                format!("{}", pin.id),
                egui::FontId::monospace(10.0),
                egui_colors::TEXT_PARCHMENT,
            );
            paint_map_tag(
                pos + egui::vec2(0.0, radius + 11.0),
                pin.name.clone(),
                egui::FontId::proportional(10.0),
                if is_selected {
                    egui_colors::ACCENT_GOLD
                } else {
                    egui_colors::TEXT_PARCHMENT
                },
            );

            if let Some(cp) = click_pos
                && cp.distance(pos) <= 18.0
            {
                clicked_spawn = Some(pin.id);
            }
        }
    });

    if let Some(spawn_id) = clicked_spawn {
        limbo.selected_spawn_id = spawn_id;
        actions.write(LimboActionEvent::SelectSpawn(spawn_id));
    }

    ui.add_space(5.0);
    // Compact spawnpoint selector buttons right below the Command Map.
    ui.horizontal_wrapped(|ui| {
        if spawn_chip_button(ui, "Auto (0)", limbo.selected_spawn_id == 0) {
            limbo.selected_spawn_id = 0;
            actions.write(LimboActionEvent::SelectSpawn(0));
        }
        let pins: Vec<(u32, String)> = limbo
            .spawn_points
            .iter()
            .map(|p| (p.id, p.name.clone()))
            .collect();
        for (id, name) in pins {
            let label = format!("#{id} {name}");
            if spawn_chip_button(ui, &label, limbo.selected_spawn_id == id) {
                limbo.selected_spawn_id = id;
                actions.write(LimboActionEvent::SelectSpawn(id));
            }
        }
    });
}

fn spawn_chip_button(ui: &mut egui::Ui, label: &str, selected: bool) -> bool {
    let palette = if selected {
        crate::ui::theme::EtButtonPalette::PRIMARY
    } else {
        crate::ui::theme::EtButtonPalette::STANDARD
    };
    let resp =
        crate::ui::theme::et_styled_button(ui, label, 11.0, egui::vec2(0.0, 20.0), palette, None);
    wire_ui_button_audio(ui, &resp, UiAudioCue::Select);
    resp.clicked()
}

/// Scrollable mission briefing and objective summary on aged dossier parchment (`#b2a492`).
fn render_objectives_briefing(
    ui: &mut egui::Ui,
    limbo: &LimboViewModel,
    primary_obj: Option<&PrimaryObjectiveSummary>,
) {
    egui::ScrollArea::vertical()
        .id_salt("limbo_briefing_scroll")
        .min_scrolled_height(78.0)
        .max_height(92.0)
        .show(ui, |ui| {
            if let Some(obj) = primary_obj {
                ui.label(
                    egui::RichText::new(format!("NEXT OBJECTIVE [{}]: {}", obj.tag, obj.name))
                        .monospace()
                        .size(11.0)
                        .strong()
                        .color(egui::Color32::from_rgb(0x6b, 0x20, 0x16)),
                );
                ui.add_space(3.0);
            }
            if limbo.map_briefing.trim().is_empty() {
                ui.label(
                    egui::RichText::new("No mission briefing available for this operation.")
                        .monospace()
                        .size(11.0)
                        .color(egui_colors::ET_PARCHMENT_MUTED),
                );
            } else {
                ui.label(
                    egui::RichText::new(&limbo.map_briefing)
                        .monospace()
                        .size(11.0)
                        .color(egui_colors::ET_PARCHMENT_TEXT),
                );
            }

            let objectives: Vec<&str> = limbo
                .markers
                .iter()
                .filter(|m| m.kind == MapMarkerKind::Objective)
                .map(|m| m.label.as_str())
                .collect();
            if !objectives.is_empty() {
                ui.add_space(4.0);
                for obj in objectives {
                    ui.label(
                        egui::RichText::new(format!("• {obj}"))
                            .monospace()
                            .size(10.5)
                            .strong()
                            .color(egui_colors::ET_PARCHMENT_TEXT),
                    );
                }
            }
        });
}

/// Axis / Allies / Spectator metallic plates with stock `gfx/limbo/flag_*` icons, glowing LED
/// lamps, and split-flap team counts (`13_limbo_menu.png`).
fn render_team_selector(
    ui: &mut egui::Ui,
    limbo: &mut LimboViewModel,
    icons: &LimboIcons,
    availability: Option<&LimboAvailability>,
    actions: &mut MessageWriter<LimboActionEvent>,
) {
    let spacing = ui.spacing().item_spacing.x;
    let btn_width = ((ui.available_width() - 2.0 * spacing) / 3.0).max(80.0);

    ui.horizontal(|ui| {
        for (team, accent) in [
            (Team::Axis, egui::Color32::from_rgb(0x9e, 0x45, 0x42)),
            (Team::Allies, egui::Color32::from_rgb(0x4c, 0x76, 0xa8)),
            (Team::Spectator, egui::Color32::from_rgb(0x5b, 0x7c, 0x5f)),
        ] {
            let selected = limbo.selected_team == team;
            let slot = match team {
                Team::Axis => 0,
                Team::Allies => 1,
                Team::Spectator => 2,
            };
            let full =
                availability.is_some_and(|a| a.team_full.get(slot).copied().unwrap_or(false));
            let count = availability.map(|a| a.team_counts[slot]);
            let fill = if selected {
                selected_team_fill(team)
            } else {
                egui_colors::ET_BUTTON_BG
            };
            let stroke = if selected {
                egui::Stroke::new(1.5, egui_colors::ET_BORDER_HOVER)
            } else {
                egui::Stroke::new(1.0, egui_colors::ET_LIMBO_BEVEL_DARK)
            };

            let frame = egui::Frame::new()
                .fill(fill)
                .stroke(stroke)
                .corner_radius(egui::CornerRadius::ZERO)
                .inner_margin(egui::Margin::symmetric(6, 4));

            let resp = frame
                .show(ui, |ui| {
                    ui.set_width((btn_width - 14.0).max(60.0));
                    ui.set_min_height(24.0);
                    ui.horizontal(|ui| {
                        et_led_lamp(ui, egui_colors::ET_LED_RED_ON, selected);
                        if let Some((tex, nat)) = icons.team_flag(team) {
                            let sz = fit_image_size(nat, egui::vec2(26.0, 18.0));
                            ui.add(egui::Image::new(egui::load::SizedTexture::new(tex, sz)));
                        }
                        let label = match (count, full) {
                            (Some(_), true) => {
                                format!("{} FULL", team.label().to_ascii_uppercase())
                            }
                            (Some(n), false) => {
                                format!("{} {:02}", team.label().to_ascii_uppercase(), n)
                            }
                            (None, _) => team.label().to_ascii_uppercase(),
                        };
                        ui.label(
                            egui::RichText::new(label)
                                .monospace()
                                .size(11.0)
                                .strong()
                                .color(if full {
                                    egui_colors::TEXT_MUTED
                                } else if selected {
                                    egui_colors::ET_TEXT_HOVER
                                } else {
                                    egui_colors::ET_TEXT_BUTTON
                                }),
                        );
                    });
                })
                .response
                .interact(if full {
                    egui::Sense::hover()
                } else {
                    egui::Sense::click()
                });
            if !selected && resp.hovered() {
                ui.painter().rect_stroke(
                    resp.rect,
                    egui::CornerRadius::ZERO,
                    egui::Stroke::new(1.0, accent),
                    egui::StrokeKind::Inside,
                );
            }
            wire_ui_button_audio(ui, &resp, UiAudioCue::Select);

            if resp.clicked() && select_team(limbo, team) {
                actions.write(LimboActionEvent::JoinTeam(team));
            }
        }
    });
}

/// 5-class selector cards with stock `gfx/limbo/ic_*` icons (24x24) or `[S]`..`[C]` fallback.
fn render_class_selector(
    ui: &mut egui::Ui,
    limbo: &mut LimboViewModel,
    icons: &LimboIcons,
    availability: Option<&LimboAvailability>,
    actions: &mut MessageWriter<LimboActionEvent>,
) {
    for (idx, class) in PlayerClass::ALL.into_iter().enumerate() {
        let selected = limbo.selected_class == class;
        let limit = availability.map(|a| a.classes[class_index(class)]);
        let disabled = !selected && limit.is_some_and(|l| l.disabled);
        let fill = if selected {
            egui_colors::ET_HEADER_OLIVE
        } else {
            egui_colors::ET_BUTTON_BG
        };
        let stroke = if selected {
            egui::Stroke::new(1.5, egui_colors::ET_BORDER_HOVER)
        } else {
            egui::Stroke::new(1.0, egui_colors::ET_LIMBO_BEVEL_DARK)
        };

        let frame = egui::Frame::new()
            .fill(fill)
            .stroke(stroke)
            .corner_radius(egui::CornerRadius::ZERO)
            .inner_margin(egui::Margin::symmetric(6, 4));

        let resp = frame
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    if let Some((tex, _)) = icons.class_icon(class) {
                        ui.add(egui::Image::new(egui::load::SizedTexture::new(
                            tex,
                            egui::vec2(24.0, 24.0),
                        )));
                    } else {
                        ui.label(
                            egui::RichText::new(class_fallback_badge(class))
                                .monospace()
                                .size(12.0)
                                .strong()
                                .color(egui_colors::ET_TEXT_HOVER),
                        );
                    }
                    ui.vertical(|ui| {
                        let badge = limit.as_ref().map(limit_badge).unwrap_or_default();
                        let title = if badge.is_empty() {
                            class.label().to_ascii_uppercase()
                        } else {
                            format!("{}  {badge}", class.label().to_ascii_uppercase())
                        };
                        ui.label(
                            egui::RichText::new(title)
                                .monospace()
                                .size(11.5)
                                .strong()
                                .color(if disabled {
                                    egui_colors::TEXT_MUTED
                                } else if selected {
                                    egui_colors::ET_TEXT_HOVER
                                } else {
                                    egui_colors::ET_TEXT_BUTTON
                                }),
                        );
                        ui.label(
                            egui::RichText::new(class.role_summary())
                                .size(10.0)
                                .color(egui_colors::TEXT_MUTED),
                        );
                    });
                });
            })
            .response
            .interact(if disabled {
                egui::Sense::hover()
            } else {
                egui::Sense::click()
            });
        if !selected && resp.hovered() && ui.is_enabled() && !disabled {
            ui.painter().rect_stroke(
                resp.rect,
                egui::CornerRadius::ZERO,
                egui::Stroke::new(1.0, egui_colors::ET_BORDER_HOVER),
                egui::StrokeKind::Inside,
            );
        }
        wire_ui_button_audio(ui, &resp, UiAudioCue::Select);

        if resp.clicked() && select_class(limbo, class) {
            actions.write(LimboActionEvent::SelectClass(class));
        }
        if idx + 1 < PlayerClass::ALL.len() {
            ui.add_space(3.0);
        }
    }
}

/// Primary weapon selector buttons displaying stock `icons/iconw_*_1_select` silhouettes.
fn render_weapon_selector(
    ui: &mut egui::Ui,
    limbo: &mut LimboViewModel,
    icons: &LimboIcons,
    state: Option<&CGameState>,
    actions: &mut MessageWriter<LimboActionEvent>,
) {
    let weapons = limbo.primary_weapons();
    ui.horizontal_wrapped(|ui| {
        for &weapon in weapons {
            let selected = limbo.selected_weapon == weapon;
            let limit = state.and_then(|s| weapon_limit(s, limbo, weapon));
            let disabled = !selected && limit.is_some_and(|l| l.disabled);
            let badge = limit.as_ref().map(limit_badge).unwrap_or_default();
            let fill = if selected {
                egui_colors::ET_HEADER_OLIVE
            } else {
                egui_colors::ET_BUTTON_BG
            };
            let stroke = if selected {
                egui::Stroke::new(1.5, egui_colors::ET_BORDER_HOVER)
            } else {
                egui::Stroke::new(1.0, egui_colors::ET_LIMBO_BEVEL_DARK)
            };

            let frame = egui::Frame::new()
                .fill(fill)
                .stroke(stroke)
                .corner_radius(egui::CornerRadius::ZERO)
                .inner_margin(egui::Margin::symmetric(6, 4));

            let resp = frame
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if let Some((tex, nat)) = icons.weapon_icon(weapon) {
                            let sz = fit_image_size(nat, egui::vec2(44.0, 18.0));
                            ui.add(egui::Image::new(egui::load::SizedTexture::new(tex, sz)));
                        }
                        let text = if badge.is_empty() {
                            weapon.to_owned()
                        } else {
                            format!("{weapon} {badge}")
                        };
                        ui.label(
                            egui::RichText::new(text)
                                .monospace()
                                .size(11.0)
                                .strong()
                                .color(if disabled {
                                    egui_colors::TEXT_MUTED
                                } else if selected {
                                    egui_colors::ET_TEXT_HOVER
                                } else {
                                    egui_colors::ET_TEXT_BUTTON
                                }),
                        );
                    });
                })
                .response
                .interact(if disabled {
                    egui::Sense::hover()
                } else {
                    egui::Sense::click()
                });
            if !selected && !disabled && resp.hovered() {
                ui.painter().rect_stroke(
                    resp.rect,
                    egui::CornerRadius::ZERO,
                    egui::Stroke::new(1.0, egui_colors::ET_BORDER_HOVER),
                    egui::StrokeKind::Inside,
                );
            }
            wire_ui_button_audio(ui, &resp, UiAudioCue::Select);

            if resp.clicked() {
                limbo.selected_weapon = weapon.to_owned();
                actions.write(LimboActionEvent::SelectWeapon(weapon.to_owned()));
            }
        }
    });
}

/// Secondary weapon row (`cgs.ccSelectedSecondaryWeapon`): the class pistol, akimbo pistols at
/// Light Weapons 4 and, for soldiers, the team SMG at Heavy Weapons 4 (`classSecondaryWeapons`).
fn render_secondary_selector(ui: &mut egui::Ui, limbo: &mut LimboViewModel, skills: &[u8]) {
    use crate::bridge::cgame_cmds::{secondary_unlocked, secondary_weapons_for};
    let team = cg_team(limbo.selected_team);
    let class = cg_class(limbo.selected_class);
    let primary = weapon_number_in_game(limbo, &limbo.selected_weapon).unwrap_or(WeaponId::None);
    let current = crate::bridge::limbo_secondary(limbo, team, class, primary, skills);
    ui.horizontal_wrapped(|ui| {
        ui.label(
            egui::RichText::new("SECONDARY")
                .monospace()
                .size(10.5)
                .color(egui_colors::TEXT_MUTED),
        );
        for entry in secondary_weapons_for(team, class) {
            let weapon = entry.0;
            let unlocked = secondary_unlocked(&entry, skills) && weapon != primary;
            let selected = weapon == current;
            let mut text = etgold_cgame::weapon_def(weapon).name.to_owned();
            if !secondary_unlocked(&entry, skills) {
                text.push_str(&format!(" (Lv{})", entry.2));
            }
            let resp = ui.add_enabled(
                unlocked,
                egui::Button::new(egui::RichText::new(text).monospace().size(10.5).color(
                    if selected {
                        egui_colors::ET_TEXT_HOVER
                    } else {
                        egui_colors::ET_TEXT_BUTTON
                    },
                ))
                .selected(selected)
                .corner_radius(egui::CornerRadius::ZERO),
            );
            wire_ui_button_audio(ui, &resp, UiAudioCue::Select);
            if resp.clicked() {
                limbo.selected_secondary = weapon;
                limbo.secondary_manually_set = true;
            }
        }
    });
}

/// Width of the 3D character preview card beside the class list.
const PREVIEW_CARD_WIDTH: f32 = 132.0;

/// `CG_LimboPanel_RenderHead`: the selected team / class body holding the selected weapon,
/// rendered by [`crate::ui::limbo_preview`], in a dark bordered card.
fn render_character_preview(ui: &mut egui::Ui, tex: egui::TextureId, limbo: &LimboViewModel) {
    let aspect = LIMBO_PREVIEW_SIZE.y as f32 / LIMBO_PREVIEW_SIZE.x as f32;
    let size = egui::vec2(PREVIEW_CARD_WIDTH, PREVIEW_CARD_WIDTH * aspect);
    ui.vertical(|ui| {
        ui.set_width(PREVIEW_CARD_WIDTH);
        let response = ui.add(egui::Image::new(egui::load::SizedTexture::new(tex, size)));
        ui.painter().rect_stroke(
            response.rect,
            egui::CornerRadius::ZERO,
            egui::Stroke::new(1.0, egui_colors::ET_LIMBO_BEVEL_DARK),
            egui::StrokeKind::Outside,
        );
        ui.vertical_centered(|ui| {
            ui.label(
                egui::RichText::new(&limbo.selected_weapon)
                    .monospace()
                    .size(10.5)
                    .color(egui_colors::ET_TEXT_HOVER),
            );
        });
    });
}

/// Compact deployment summary card rendered on aged dossier parchment (`#b2a492`) showing
/// selected team, class, weapon, and active spawnpoint.
fn render_deployment_summary(
    ui: &mut egui::Ui,
    limbo: &LimboViewModel,
    icons: &LimboIcons,
    spawn_label: &str,
) {
    if limbo.selected_team == Team::Spectator {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                egui::RichText::new("SPECTATOR")
                    .monospace()
                    .size(11.5)
                    .strong()
                    .color(egui_colors::ET_PARCHMENT_TEXT),
            );
            ui.label(
                egui::RichText::new("|")
                    .monospace()
                    .color(egui_colors::ET_PARCHMENT_MUTED),
            );
            ui.label(
                egui::RichText::new("Free / follow camera observer")
                    .monospace()
                    .size(10.5)
                    .color(egui_colors::ET_PARCHMENT_MUTED),
            );
        });
        return;
    }
    ui.horizontal_wrapped(|ui| {
        if let Some((tex, nat)) = icons.team_flag(limbo.selected_team) {
            let sz = fit_image_size(nat, egui::vec2(24.0, 16.0));
            ui.add(egui::Image::new(egui::load::SizedTexture::new(tex, sz)));
        }
        ui.label(
            egui::RichText::new(limbo.selected_team.label().to_ascii_uppercase())
                .monospace()
                .size(11.0)
                .strong()
                .color(egui_colors::ET_PARCHMENT_TEXT),
        );
        ui.label(
            egui::RichText::new("|")
                .monospace()
                .color(egui_colors::ET_PARCHMENT_MUTED),
        );

        if let Some((tex, _)) = icons.class_icon(limbo.selected_class) {
            ui.add(egui::Image::new(egui::load::SizedTexture::new(
                tex,
                egui::vec2(18.0, 18.0),
            )));
        } else {
            ui.label(
                egui::RichText::new(class_fallback_badge(limbo.selected_class))
                    .monospace()
                    .size(11.0)
                    .strong()
                    .color(egui_colors::ET_PARCHMENT_TEXT),
            );
        }
        ui.label(
            egui::RichText::new(limbo.selected_class.label().to_ascii_uppercase())
                .monospace()
                .size(11.0)
                .strong()
                .color(egui_colors::ET_PARCHMENT_TEXT),
        );
        ui.label(
            egui::RichText::new("|")
                .monospace()
                .color(egui_colors::ET_PARCHMENT_MUTED),
        );

        if let Some((tex, nat)) = icons.weapon_icon(&limbo.selected_weapon) {
            let sz = fit_image_size(nat, egui::vec2(38.0, 15.0));
            ui.add(egui::Image::new(egui::load::SizedTexture::new(tex, sz)));
        }
        ui.label(
            egui::RichText::new(&limbo.selected_weapon)
                .monospace()
                .size(11.0)
                .strong()
                .color(egui_colors::ET_PARCHMENT_TEXT),
        );
    });
    ui.add_space(2.0);
    ui.label(
        egui::RichText::new(format!("Spawn Point: {spawn_label}"))
            .monospace()
            .size(10.5)
            .color(egui_colors::ET_PARCHMENT_MUTED),
    );
}

#[must_use]
fn active_spawn_label(live_map: Option<&LiveMap<'_>>, limbo: &LimboViewModel) -> String {
    if let Some(live) = live_map {
        let id = u32::from(live.state.limbo.selected_spawn_point);
        if id == 0 {
            return "Auto (0)".to_owned();
        }
        if let Some(s) = live
            .state
            .spawn_points
            .values()
            .find(|s| u32::from(s.index) == id)
        {
            return format!("#{id} {}", etgold_cvar::strip_colors(&s.name));
        }
        return format!("#{id}");
    }
    if limbo.selected_spawn_id == 0 {
        return "Auto (0)".to_owned();
    }
    if let Some(pin) = limbo
        .spawn_points
        .iter()
        .find(|p| p.id == limbo.selected_spawn_id)
    {
        format!("#{} {}", pin.id, pin.name)
    } else {
        format!("#{}", limbo.selected_spawn_id)
    }
}

/// Applies a team selection change to `limbo`, ensuring the primary weapon remains valid.
/// Returns `true` when the team changed.
pub(crate) fn select_team(limbo: &mut LimboViewModel, team: Team) -> bool {
    if limbo.selected_team == team {
        return false;
    }
    limbo.selected_team = team;
    ensure_valid_weapon(limbo);
    true
}

/// Applies a class selection change to `limbo`, ensuring the primary weapon remains valid.
/// Returns `true` when the class changed.
pub(crate) fn select_class(limbo: &mut LimboViewModel, class: PlayerClass) -> bool {
    if limbo.selected_class == class {
        return false;
    }
    limbo.selected_class = class;
    // `CG_LimboPanel_SetDefaultWeapon(SECONDARY_SLOT)` on a class change.
    limbo.secondary_manually_set = false;
    ensure_valid_weapon(limbo);
    true
}

pub(crate) fn ensure_valid_weapon(limbo: &mut LimboViewModel) {
    let valid = limbo.primary_weapons();
    if !valid.iter().any(|&w| w == limbo.selected_weapon)
        && let Some(&first) = valid.first()
    {
        limbo.selected_weapon = first.to_owned();
    }
}

/// UI team -> cgame team.
pub(crate) const fn cg_team(team: Team) -> CgTeam {
    match team {
        Team::Axis => CgTeam::Axis,
        Team::Allies => CgTeam::Allies,
        Team::Spectator => CgTeam::Spectator,
    }
}

/// UI class -> cgame class.
pub(crate) const fn cg_class(class: PlayerClass) -> CgClass {
    match class {
        PlayerClass::Soldier => CgClass::Soldier,
        PlayerClass::Medic => CgClass::Medic,
        PlayerClass::Engineer => CgClass::Engineer,
        PlayerClass::FieldOps => CgClass::FieldOps,
        PlayerClass::CovertOps => CgClass::CovertOps,
    }
}

pub(crate) const fn class_index(class: PlayerClass) -> usize {
    match class {
        PlayerClass::Soldier => 0,
        PlayerClass::Medic => 1,
        PlayerClass::Engineer => 2,
        PlayerClass::FieldOps => 3,
        PlayerClass::CovertOps => 4,
    }
}

/// `CG_LimboPanel_SelectLoadout` on opening: the menu starts from the team, (latched) class
/// and primary weapon the server has for the local player (`CS_PLAYERS` `t` / `lc` / `lw`)
/// and its spawn point, so edits that were cancelled are discarded and OK without changes
/// never switches loadout. The secondary stays when it is still valid for that loadout.
pub fn sync_limbo_from_server(limbo: &mut LimboViewModel, state: &CGameState) {
    let Some(local) = state.local_player() else {
        return;
    };
    let team = crate::bridge::viewmodels::ui_team(local.team);
    let changed_loadout = limbo.selected_team != team;
    limbo.selected_team = team;
    if team != Team::Spectator {
        let class = crate::bridge::viewmodels::ui_class(local.latched_class);
        let class_changed = limbo.selected_class != class;
        limbo.selected_class = class;
        // `CS_PLAYERS` weapons are the server's `weapon_t`.
        let wire = local.latched_weapon.as_i32();
        let weapon = WeaponId::from_i32(limbo.server_game.weapon_from_wire(wire));
        if weapon.is_some()
            && let Some(&label) = limbo
                .primary_weapons()
                .iter()
                .find(|&&w| weapon_number_in_game(limbo, w) == weapon)
        {
            label.clone_into(&mut limbo.selected_weapon);
        }
        if changed_loadout || class_changed {
            limbo.secondary_manually_set = false;
            limbo.selected_secondary = WeaponId::None;
        }
    }
    ensure_valid_weapon(limbo);
    limbo.selected_spawn_id = u32::from(state.limbo.selected_spawn_point);
}

/// The selected label's weapon on the menu's server game (`Panzerfaust` is the Bazooka on
/// ET:Legacy Allies).
pub(crate) fn weapon_number_in_game(limbo: &LimboViewModel, label: &str) -> Option<WeaponId> {
    crate::bridge::weapon_number(label).map(|w| {
        crate::bridge::cgame_cmds::game_primary_weapon(
            limbo.server_game,
            cg_team(limbo.selected_team),
            w,
        )
    })
}

/// A limbo count against a `CS_TEAMRESTRICTIONS` limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LimboLimit {
    /// Other players already using it (`CG_LimboPanel_ClassCount` / `TeamCount(weap)`).
    pub count: usize,
    /// Limit for the team's size (`CG_LimboPanel_MaxCount`), `None` when unlimited.
    pub max: Option<i32>,
    /// The selection is unavailable (`CG_LimboPanel_*IsDisabled`).
    pub disabled: bool,
}

/// Live team counts and `CS_TEAMRESTRICTIONS` limits for the limbo selection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LimboAvailability {
    /// Players on Axis / Allies / Spectator, the local player included.
    pub team_counts: [usize; 3],
    /// Axis / Allies is full for the local player (`CG_LimboPanel_TeamIsFull`).
    pub team_full: [bool; 2],
    /// Per class (Soldier .. Covert Ops) on the selected team.
    pub classes: [LimboLimit; 5],
}

impl LimboAvailability {
    /// `CG_LimboPanel_TeamCount` / `ClassIsDisabled` / `TeamIsFull` for `limbo`'s team.
    #[must_use]
    pub fn compute(state: &CGameState, limbo: &LimboViewModel) -> Self {
        let local = state.local_client_num;
        let local_team = state.local_player().map(|p| p.team);
        let others = || {
            state
                .players
                .values()
                .filter(move |p| p.client_num != local)
        };
        let mut out = Self::default();
        for p in state.players.values() {
            let slot = match p.team {
                CgTeam::Axis => 0,
                CgTeam::Allies => 1,
                CgTeam::Spectator | CgTeam::Free => 2,
            };
            out.team_counts[slot] += 1;
        }
        let limits = &state.team_restrictions;
        for (slot, team) in [CgTeam::Axis, CgTeam::Allies].into_iter().enumerate() {
            let on_team = others().filter(|p| p.team == team).count();
            out.team_full[slot] = limits.max_players > 0
                && usize::try_from(limits.max_players).is_ok_and(|m| m <= on_team)
                && local_team != Some(team);
        }
        let team = cg_team(limbo.selected_team);
        if team == CgTeam::Spectator {
            for c in &mut out.classes {
                c.disabled = true;
            }
            return out;
        }
        let team_size = i32::try_from(1 + others().filter(|p| p.team == team).count()).unwrap_or(0);
        for class in PlayerClass::ALL {
            let cg = cg_class(class);
            let count = others()
                .filter(|p| p.team == team && (p.class == cg || p.latched_class == cg))
                .count();
            let max =
                TeamRestrictions::max_count(&limits.max_classes[class_index(class)], team_size);
            let own = state
                .local_player()
                .is_some_and(|p| p.team == team && p.class == cg);
            out.classes[class_index(class)] = LimboLimit {
                count,
                max: (max < UNLIMITED).then_some(max),
                disabled: !own && i32::try_from(count).unwrap_or(i32::MAX) >= max,
            };
        }
        out
    }
}

/// `MAX_CLIENTS`: the `-1` (unlimited) restriction value.
const UNLIMITED: i32 = 64;

/// `CG_LimboPanel_RealWeaponIsDisabled`: other players on `limbo`'s team carrying a heavy or
/// rifle-grenade `label` weapon against its `CS_TEAMRESTRICTIONS` `w0..w4` limit; `None` for
/// weapons that are never restricted.
#[must_use]
pub fn weapon_limit(state: &CGameState, limbo: &LimboViewModel, label: &str) -> Option<LimboLimit> {
    let weapon = weapon_number_in_game(limbo, label)?;
    let limits = &state.team_restrictions;
    let (limit, alt) = match weapon {
        WeaponId::Panzerfaust | WeaponId::Bazooka => (&limits.max_rockets, None),
        WeaponId::Mortar | WeaponId::Mortar2 => (&limits.max_mortars, None),
        WeaponId::MobileMg42 | WeaponId::MobileBrowning => (&limits.max_machineguns, None),
        WeaponId::Flamethrower => (&limits.max_flamers, None),
        WeaponId::Kar98 => (&limits.max_rifle_grenades, Some(WeaponId::Gpg40)),
        WeaponId::Carbine => (&limits.max_rifle_grenades, Some(WeaponId::M7)),
        _ => return None,
    };
    let team = cg_team(limbo.selected_team);
    if team == CgTeam::Spectator {
        return Some(LimboLimit {
            disabled: true,
            ..LimboLimit::default()
        });
    }
    let game = limbo.server_game;
    let local = state.local_client_num;
    let others: Vec<_> = state
        .players
        .values()
        .filter(|p| p.client_num != local && p.team == team)
        .collect();
    let internal = |w: WeaponId| WeaponId::from_i32(game.weapon_from_wire(w.as_i32()));
    let count = others
        .iter()
        .filter(|p| {
            [internal(p.weapon), internal(p.latched_weapon)]
                .into_iter()
                .flatten()
                .any(|w| w == weapon || Some(w) == alt)
        })
        .count();
    let team_size = i32::try_from(1 + others.len()).unwrap_or(0);
    let max = TeamRestrictions::max_count(limit, team_size);
    Some(LimboLimit {
        count,
        max: (max < UNLIMITED).then_some(max),
        disabled: i32::try_from(count).unwrap_or(i32::MAX) >= max,
    })
}

/// `count/max` badge for a restricted selection (empty when unlimited).
#[must_use]
pub fn limit_badge(limit: &LimboLimit) -> String {
    limit
        .max
        .map_or_else(String::new, |max| format!("{}/{max}", limit.count))
}

/// Column label (`A`–`H`) for the tactical command map grid.
#[must_use]
pub fn grid_col_label(index: usize) -> Option<&'static str> {
    GRID_COL_LABELS.get(index).copied()
}

/// Row label (`1`–`8`) for the tactical command map grid.
#[must_use]
pub fn grid_row_label(index: usize) -> Option<&'static str> {
    GRID_ROW_LABELS.get(index).copied()
}

/// Combined grid coordinate label (e.g. `"A1"`..`"H8"`).
#[must_use]
pub fn grid_coord_label(col: usize, row: usize) -> Option<String> {
    Some(format!("{}{}", grid_col_label(col)?, grid_row_label(row)?))
}

/// Compact `[S]`/`[M]`/`[E]`/`[F]`/`[C]` fallback emblem when stock `gfx/limbo/ic_*` art is absent.
#[must_use]
pub(crate) const fn class_fallback_badge(class: PlayerClass) -> &'static str {
    match class {
        PlayerClass::Soldier => "[S]",
        PlayerClass::Medic => "[M]",
        PlayerClass::Engineer => "[E]",
        PlayerClass::FieldOps => "[F]",
        PlayerClass::CovertOps => "[C]",
    }
}

#[must_use]
pub(crate) fn fit_image_size(natural: egui::Vec2, max_size: egui::Vec2) -> egui::Vec2 {
    if natural.x <= 0.0 || natural.y <= 0.0 {
        return max_size;
    }
    let scale = (max_size.x / natural.x).min(max_size.y / natural.y);
    egui::vec2((natural.x * scale).max(1.0), (natural.y * scale).max(1.0))
}

#[must_use]
fn map_norm_to_screen(rect: egui::Rect, norm_pos: [f32; 2]) -> egui::Pos2 {
    egui::pos2(
        rect.left() + norm_pos[0].clamp(0.05, 0.95) * rect.width(),
        rect.top() + norm_pos[1].clamp(0.05, 0.95) * rect.height(),
    )
}

#[must_use]
pub(crate) const fn team_egui_color(team: Team) -> egui::Color32 {
    match team {
        Team::Axis => egui_colors::ACCENT_CRIMSON,
        Team::Allies => egui_colors::ACCENT_ALLIES,
        Team::Spectator => egui_colors::TEXT_MUTED,
    }
}

#[must_use]
pub(crate) fn selected_team_fill(team: Team) -> egui::Color32 {
    match team {
        // Muted Axis crimson steel plate (`13_limbo_menu.png`: `#694142`).
        Team::Axis => egui::Color32::from_rgb(0x69, 0x41, 0x42),
        // Muted Allies steel-blue plate (`#3b5472`).
        Team::Allies => egui::Color32::from_rgb(0x3b, 0x54, 0x72),
        // Muted Spectator olive-green plate (`13_limbo_menu.png`: `#4a5f4d`).
        Team::Spectator => egui::Color32::from_rgb(0x4a, 0x5f, 0x4d),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state_with(players: &[(i32, &str)], local: i32, restrictions: &str) -> CGameState {
        let mut state = CGameState::default();
        for &(num, info) in players {
            let p = etgold_cgame::PlayerInfo::parse_configstring(num, info).expect("player");
            state.players.insert(num, p);
        }
        state.local_client_num = local;
        state.team_restrictions = TeamRestrictions::parse(restrictions);
        state
    }

    #[test]
    fn opening_limbo_starts_from_the_servers_loadout() {
        // Local: Axis engineer (latched), K43 rifle (wire 23), spawn 3.
        let mut state = state_with(&[(2, "\\n\\me\\t\\1\\c\\0\\lc\\2\\w\\3\\lw\\23")], 2, "");
        state.limbo.selected_spawn_point = 3;
        let mut limbo = LimboViewModel::default();
        assert_eq!(limbo.selected_team, Team::Allies, "stale default");
        limbo.selected_secondary = WeaponId::Colt;
        limbo.secondary_manually_set = true;
        sync_limbo_from_server(&mut limbo, &state);
        assert_eq!(limbo.selected_team, Team::Axis);
        assert_eq!(limbo.selected_class, PlayerClass::Engineer);
        assert_eq!(limbo.selected_weapon, "K43 Rifle Grenade");
        assert_eq!(limbo.selected_spawn_id, 3);
        assert!(
            !limbo.secondary_manually_set,
            "another team's pistol is dropped"
        );

        // A cancelled edit is discarded on the next open.
        assert!(select_class(&mut limbo, PlayerClass::Medic));
        sync_limbo_from_server(&mut limbo, &state);
        assert_eq!(limbo.selected_class, PlayerClass::Engineer);

        // Vanilla wire numbers: the etmain Mortar is 35.
        let state = state_with(&[(0, "\\n\\me\\t\\2\\c\\0\\w\\35")], 0, "");
        sync_limbo_from_server(&mut limbo, &state);
        assert_eq!(
            (limbo.selected_team, limbo.selected_weapon.as_str()),
            (Team::Allies, "Mortar")
        );
    }

    #[test]
    fn limbo_counts_teams_and_applies_cs_teamrestrictions() {
        // Local spectator 0; Axis: 1 soldier w/ panzer (5), 2 latched soldier; 3 Allies medic.
        let state = state_with(
            &[
                (0, "\\n\\me\\t\\3"),
                (1, "\\n\\a\\t\\1\\c\\0\\w\\5"),
                (2, "\\n\\b\\t\\1\\c\\1\\lc\\0\\w\\3"),
                (3, "\\n\\c\\t\\2\\c\\1\\w\\8"),
            ],
            0,
            "\\c0\\2\\c1\\-1\\c2\\-1\\c3\\-1\\c4\\-1\\w0\\-1\\w1\\-1\\w2\\-1\\w3\\1\\w4\\-1\\w5\\-1\\m\\2",
        );
        let limbo = LimboViewModel {
            selected_team: Team::Axis,
            selected_class: PlayerClass::Soldier,
            selected_weapon: "MP40".to_owned(),
            ..LimboViewModel::default()
        };
        let a = LimboAvailability::compute(&state, &limbo);
        assert_eq!(a.team_counts, [2, 1, 1]);
        assert_eq!(
            a.team_full,
            [true, false],
            "m 2: Axis is full for a spectator"
        );
        let soldier = a.classes[0];
        assert_eq!(
            (soldier.count, soldier.max, soldier.disabled),
            (2, Some(2), true)
        );
        assert_eq!(a.classes[1].max, None, "unlimited medics");
        assert_eq!(limit_badge(&soldier), "2/2");

        let panzer = weapon_limit(&state, &limbo, "Panzerfaust").expect("restricted");
        assert_eq!(
            (panzer.count, panzer.max, panzer.disabled),
            (1, Some(1), true)
        );
        assert!(
            weapon_limit(&state, &limbo, "MP40").is_none(),
            "never restricted"
        );
        let allies = LimboViewModel {
            selected_team: Team::Allies,
            ..limbo
        };
        assert!(
            !weapon_limit(&state, &allies, "Panzerfaust")
                .expect("w3")
                .disabled
        );
    }

    #[test]
    fn ensure_valid_weapon_resets_incompatible_weapon() {
        let mut limbo = LimboViewModel {
            selected_team: Team::Allies,
            selected_class: PlayerClass::Soldier,
            selected_weapon: "Thompson".to_owned(),
            ..Default::default()
        };
        // Valid weapon is preserved.
        ensure_valid_weapon(&mut limbo);
        assert_eq!(limbo.selected_weapon, "Thompson");

        // Switching to Axis makes Thompson invalid -> resets to MP40.
        limbo.selected_team = Team::Axis;
        ensure_valid_weapon(&mut limbo);
        assert_eq!(limbo.selected_weapon, "MP40");

        // Switching to Covert Ops makes MP40 invalid -> resets to Sten.
        limbo.selected_class = PlayerClass::CovertOps;
        ensure_valid_weapon(&mut limbo);
        assert_eq!(limbo.selected_weapon, "Sten");
    }

    #[test]
    fn legacy_server_offers_its_class_weapons_and_keeps_the_selected_slot() {
        use crate::ui::state::ServerGame;

        let mut limbo = LimboViewModel {
            selected_team: Team::Allies,
            selected_class: PlayerClass::Soldier,
            selected_weapon: "Panzerfaust".to_owned(),
            ..Default::default()
        };
        limbo.set_server_game(ServerGame::Legacy);
        assert_eq!(limbo.selected_weapon, "Bazooka");
        assert!(limbo.primary_weapons().contains(&"Mobile Browning"));
        assert!(!limbo.primary_weapons().contains(&"Mobile MG42"));

        // Team switches re-validate against the legacy tables.
        assert!(select_team(&mut limbo, Team::Axis));
        assert_eq!(limbo.selected_weapon, "MP40");
        assert!(limbo.primary_weapons().contains(&"Granatwerfer"));
        assert!(select_class(&mut limbo, PlayerClass::CovertOps));
        assert_eq!(limbo.selected_weapon, "MP 34");

        // Back on a vanilla server the same slot maps back.
        limbo.set_server_game(ServerGame::Etmain);
        assert_eq!(limbo.selected_weapon, "Sten");
    }

    #[test]
    fn map_norm_to_screen_projects_and_clamps() {
        let rect = egui::Rect::from_min_size(egui::pos2(100.0, 50.0), egui::vec2(200.0, 200.0));

        let center = map_norm_to_screen(rect, [0.5, 0.5]);
        assert!((center.x - 200.0).abs() < 1e-4);
        assert!((center.y - 150.0).abs() < 1e-4);

        let clamped_min = map_norm_to_screen(rect, [-0.5, 0.0]);
        assert!((clamped_min.x - 110.0).abs() < 1e-4);
        assert!((clamped_min.y - 60.0).abs() < 1e-4);

        let clamped_max = map_norm_to_screen(rect, [1.5, 1.0]);
        assert!((clamped_max.x - 290.0).abs() < 1e-4);
        assert!((clamped_max.y - 240.0).abs() < 1e-4);
    }

    #[test]
    fn grid_label_helpers_cover_a_to_h_and_1_to_8() {
        let cols: Vec<&str> = (0..8).filter_map(grid_col_label).collect();
        assert_eq!(cols, vec!["A", "B", "C", "D", "E", "F", "G", "H"]);
        assert_eq!(grid_col_label(8), None);

        let rows: Vec<&str> = (0..8).filter_map(grid_row_label).collect();
        assert_eq!(rows, vec!["1", "2", "3", "4", "5", "6", "7", "8"]);
        assert_eq!(grid_row_label(8), None);

        assert_eq!(grid_coord_label(0, 0).as_deref(), Some("A1"));
        assert_eq!(grid_coord_label(7, 7).as_deref(), Some("H8"));
        assert_eq!(grid_coord_label(8, 0), None);
        assert_eq!(grid_coord_label(0, 8), None);
    }

    #[test]
    fn team_and_class_selection_state_transitions() {
        let mut limbo = LimboViewModel::default();
        assert_eq!(limbo.selected_team, Team::Allies);
        assert_eq!(limbo.selected_class, PlayerClass::Soldier);

        // Selecting the already-active team/class is a no-op.
        assert!(!select_team(&mut limbo, Team::Allies));
        assert!(!select_class(&mut limbo, PlayerClass::Soldier));

        // Switching to Axis updates team and primary weapon.
        assert!(select_team(&mut limbo, Team::Axis));
        assert_eq!(limbo.selected_team, Team::Axis);
        assert_eq!(limbo.selected_weapon, "MP40");

        // Switching to Engineer keeps MP40 (valid for Axis Engineer).
        assert!(select_class(&mut limbo, PlayerClass::Engineer));
        assert_eq!(limbo.selected_class, PlayerClass::Engineer);
        assert_eq!(limbo.selected_weapon, "MP40");

        // Switching to Covert Ops switches to Sten.
        assert!(select_class(&mut limbo, PlayerClass::CovertOps));
        assert_eq!(limbo.selected_weapon, "Sten");

        // Single-letter class fallback emblems match expected codes.
        let badges: Vec<&str> = PlayerClass::ALL
            .into_iter()
            .map(class_fallback_badge)
            .collect();
        assert_eq!(badges, vec!["[S]", "[M]", "[E]", "[F]", "[C]"]);
    }
}
