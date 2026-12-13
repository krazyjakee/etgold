//! Limbo Menu & Interactive Tactical Command Map (`L` key).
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
use etgold_cgame::{CGameState, WeaponId};

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::i18n::{tr, tr_fmt};
use crate::input::ConsoleCommandEvent;
use crate::ui::command_map::{
    CommandMapData, LiveMapView, MapIcon, MapPaintScratch, MapTextures, SPAWN_BANNER_SECS,
    collect_map_icons_into, primary_objective_summary,
};
use crate::ui::fireteam::{FireteamTable, fireteam_of};
use crate::ui::limbo_preview::{LimboPreview, preview_key};
use crate::ui::state::{
    HudViewModel, LimboActionEvent, LimboViewModel, PlayerClass, ServerGame, Team, UiOverlays,
    UiScreen,
};
use crate::ui::theme::{
    egui_colors, et_button, et_dossier_plate_frame, et_led_lamp, et_limbo_frame,
    et_parchment_frame, et_primary_button, et_split_flap_counter, paint_bevel_and_rivets,
};
use crate::ui::vfs_assets::{
    UiVfsImages, class_icon_path, egui_texture, stock_weapon_icon_fallback, team_flag_path,
    weapon_icon_path,
};

mod map;
mod panels;
mod selection;

use map::{
    format_territory_setspawnpt_command, render_live_command_map, render_offline_command_map,
};
use panels::{
    PREVIEW_CARD_WIDTH, active_spawn_label, render_character_preview, render_class_selector,
    render_deployment_summary, render_objectives_briefing, render_secondary_selector,
    render_team_selector, render_weapon_selector,
};
pub use selection::{LimboAvailability, limit_badge, sync_limbo_from_server, weapon_limit};
pub(crate) use selection::{
    cg_class, cg_team, class_fallback_badge, fit_image_size, selected_team_fill, team_egui_color,
    weapon_number_in_game,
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

/// Transient visual confirmation feedback for the most recent spawn selection in Limbo.
#[derive(Debug, Clone)]
pub(super) struct SpawnFeedback {
    /// `Time<Real>` seconds when the click occurred.
    pub triggered_at: f64,
    /// Status banner message displayed on the command map.
    pub message: String,
    /// `true` when the clicked spawn area was unavailable/rejected.
    pub rejected: bool,
    /// Optional world-space XY position (live map) for the expanding confirmation ripple.
    pub world_pos: Option<glam::Vec2>,
    /// Optional normalized `[0..1, 0..1]` position (offline map) for the expanding ripple.
    pub offline_norm_pos: Option<[f32; 2]>,
}

/// Reusable per-frame state and cached egui textures for [`render_limbo_menu_system`].
#[derive(Default)]
pub struct LimboCache {
    was_open: bool,
    last_server_spawn_id: u8,
    spawn_feedback: Option<SpawnFeedback>,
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
        self.classes[class.index()]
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
    debriefing: Option<Res<crate::ui::debriefing::DebriefingState>>,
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
    if *screen.get() != UiScreen::InGame
        || !overlays.show_limbo
        || debriefing.as_deref().is_some_and(|d| d.intermission)
    {
        cache.was_open = false;
        cache.spawn_feedback = None;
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
        cache.last_server_spawn_id = session.cgame.state.limbo.selected_spawn_point;
    } else if frame.active {
        let server_spawn = session.cgame.state.limbo.selected_spawn_point;
        if server_spawn != cache.last_server_spawn_id {
            cache.last_server_spawn_id = server_spawn;
            limbo.selected_spawn_id = u32::from(server_spawn);
        }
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
        if !matches!(
            cache.live.team,
            etgold_cgame::Team::Axis | etgold_cgame::Team::Allies
        ) {
            cache.live.team = selection::cg_team(limbo.selected_team);
        }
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
        spawn_feedback,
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
        let weapon = crate::bridge::limbo_primary_weapon_internal(
            &limbo.selected_weapon,
            limbo.server_game,
            selection::cg_team(limbo.selected_team),
        )
        .or_else(|| weapon_number_in_game(&limbo, &limbo.selected_weapon).map(WeaponId::as_i32));
        preview.wanted = preview_key(&limbo, weapon, rank);
        preview
            .texture(&mut contexts)
            .filter(|_| preview.wanted.is_some())
    });

    let now_secs = time.as_deref().map_or(0.0, Time::elapsed_secs_f64);
    if spawn_feedback
        .as_ref()
        .is_some_and(|fb| (now_secs - fb.triggered_at) > f64::from(SPAWN_BANNER_SECS))
    {
        *spawn_feedback = None;
    }
    let primary_obj = live_map
        .as_ref()
        .and_then(|lm| primary_objective_summary(lm.icons, lm.live.origin.truncate()));
    let territory_sitrep = live_map
        .as_ref()
        .filter(|lm| lm.state.territory.is_active())
        .map(|lm| {
            let viewer_team = match lm.live.team {
                etgold_cgame::Team::Axis | etgold_cgame::Team::Allies => lm.live.team,
                _ => selection::cg_team(limbo.selected_team),
            };
            panels::build_territory_dossier_sitrep(
                lm.state.territory.map_overlay_ref(),
                viewer_team,
                lm.live.origin.truncate(),
            )
        });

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

    let viewport = ctx.content_rect().size();
    let win_w = (viewport.x * 0.92).clamp(540.0, 1000.0);
    let win_h = (viewport.y * 0.90).clamp(420.0, 640.0);

    // Limbo hides the entire combat HUD, including its callvote panel. Keep
    // the live proposal and ballot accessible while choosing a spawn.
    if let Some(hud) = hud.as_deref()
        && let Some(vote) = &hud.active_vote
    {
        egui::Area::new(egui::Id::new("limbo_callvote"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0., 2.))
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(egui_colors::ET_WINDOW_INGAME_BG)
                    .inner_margin(4.)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let plain = etgold_cvar::strip_colors(&vote.description);
                            let line = plain.split_whitespace().collect::<Vec<_>>().join(" ");
                            ui.strong(format!(
                                "{} · {} · {}s",
                                tr("VOTE"),
                                crate::ui::compass::truncate_caption(&line, 42),
                                vote.time_left_secs.ceil() as u32,
                            ));
                            for (yes, label, count) in [
                                (true, tr("YES"), vote.yes_votes),
                                (false, tr("NO"), vote.no_votes),
                            ] {
                                let button = egui::Button::new(format!("{label} {count}"))
                                    .selected(vote.local_voted == Some(yes));
                                let enabled =
                                    hud.team != Team::Spectator && vote.local_voted.is_none();
                                if ui.add_enabled(enabled, button).clicked() {
                                    let cmd = if yes { "vote yes" } else { "vote no" };
                                    console_cmds.write(ConsoleCommandEvent(cmd.to_owned()));
                                }
                            }
                        });
                    });
            });
    }

    let limbo_win = egui::Window::new(tr("LIMBO MENU"))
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
                            egui::RichText::new(tr("COMMAND MAP"))
                                .size(14.0)
                                .strong()
                                .color(egui_colors::ET_TEXT_HOVER),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            et_split_flap_counter(ui, &tr("REINFORCEMENTS"), &reinforce_digits);
                            ui.add_space(6.0);
                            et_split_flap_counter(ui, &tr("MISSION TIME"), &mission_time_digits);
                        });
                    },
                );
                ui.allocate_ui_with_layout(
                    egui::vec2(right_width, 22.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.label(
                            egui::RichText::new(tr("PLAYER SETUP"))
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
            let mut spawn_label = String::new();
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.set_min_width(left_width);
                    ui.set_max_width(left_width);
                    et_dossier_plate_frame().show(ui, |ui| {
                        ui.set_width((left_width - 14.0).max(200.0));
                        match &live_map {
                            Some(live) => {
                                spawn_cmd = render_live_command_map(
                                    ui,
                                    live,
                                    &limbo,
                                    now_secs,
                                    spawn_feedback,
                                    scratch,
                                );
                                if let Some(id) = spawn_cmd {
                                    limbo.selected_spawn_id = id;
                                }
                            }
                            None => {
                                render_offline_command_map(
                                    ui,
                                    offline_levelshot,
                                    &mut limbo,
                                    now_secs,
                                    spawn_feedback,
                                    &mut actions,
                                );
                            }
                        }
                    });
                    spawn_label = active_spawn_label(live_map.as_ref(), &limbo);
                    let auto_spawn = limbo.selected_spawn_id == 0;
                    let spawn_just_confirmed = spawn_feedback
                        .as_ref()
                        .is_some_and(|fb| !fb.rejected && (now_secs - fb.triggered_at) <= 1.2);
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(tr("OBJECTIVES"))
                                .size(12.5)
                                .strong()
                                .color(egui_colors::ET_TEXT_HOVER),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                egui::RichText::new(if auto_spawn {
                                    tr("AUTO SPAWNPOINT")
                                } else {
                                    tr_fmt("SPAWN: %s", &[&spawn_label.to_uppercase()])
                                })
                                .monospace()
                                .size(10.5)
                                .strong()
                                .color(if spawn_just_confirmed {
                                    egui_colors::ACCENT_GOLD
                                } else {
                                    egui_colors::ET_TEXT_HOVER
                                }),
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
                        render_objectives_briefing(
                            ui,
                            &limbo,
                            primary_obj.as_ref(),
                            territory_sitrep.as_ref(),
                        );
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
                                egui::RichText::new(tr(
                                    "SPECTATOR — Join Axis or Allies to select a class and weapon.",
                                ))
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
                        if et_primary_button(ui, &tr("OK"), egui::vec2(btn_w, 26.0)).clicked() {
                            actions.write(LimboActionEvent::ConfirmAndClose);
                            close_limbo = true;
                        }
                        if et_button(ui, &tr("CANCEL"), egui::vec2(btn_w, 26.0)).clicked() {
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
        let cmd = if let Some(state) = live_state
            && state.territory.is_active()
        {
            format_territory_setspawnpt_command(state.territory.regions(), id)
        } else {
            format!("setspawnpt {id}")
        };
        console_cmds.write(ConsoleCommandEvent(cmd));
    }

    if close_limbo {
        overlays.show_limbo = false;
    }
}

#[cfg(test)]
mod tests;
