//! Limbo panels: briefing, team / class / weapon selectors, preview and deployment summary.

use bevy::prelude::*;
use bevy_egui::egui;
use etgold_cgame::{CGameState, WeaponId};

use crate::audio::UiAudioCue;
use crate::ui::command_map::PrimaryObjectiveSummary;
use crate::ui::limbo_preview::LIMBO_PREVIEW_SIZE;
use crate::ui::state::{LimboActionEvent, LimboViewModel, MapMarkerKind, PlayerClass, Team};
use crate::ui::theme::{egui_colors, et_led_lamp, wire_ui_button_audio};

use super::selection::{
    LimboAvailability, cg_class, cg_team, class_fallback_badge, class_index, fit_image_size,
    limit_badge, select_class, select_team, selected_team_fill, weapon_limit,
    weapon_number_in_game,
};
use super::{LimboIcons, LiveMap};

pub(super) fn spawn_chip_button(ui: &mut egui::Ui, label: &str, selected: bool) -> bool {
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
pub(super) fn render_objectives_briefing(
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
pub(super) fn render_team_selector(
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
pub(super) fn render_class_selector(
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
pub(super) fn render_weapon_selector(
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
pub(super) fn render_secondary_selector(
    ui: &mut egui::Ui,
    limbo: &mut LimboViewModel,
    skills: &[u8],
) {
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
pub(super) const PREVIEW_CARD_WIDTH: f32 = 132.0;

/// `CG_LimboPanel_RenderHead`: the selected team / class body holding the selected weapon,
/// rendered by [`crate::ui::limbo_preview`], in a dark bordered card.
pub(super) fn render_character_preview(
    ui: &mut egui::Ui,
    tex: egui::TextureId,
    limbo: &LimboViewModel,
) {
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
pub(super) fn render_deployment_summary(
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
pub(super) fn active_spawn_label(live_map: Option<&LiveMap<'_>>, limbo: &LimboViewModel) -> String {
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
