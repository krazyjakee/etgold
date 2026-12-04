//! Limbo panels: briefing, team / class / weapon selectors, preview and deployment summary.

use bevy::prelude::*;
use bevy_egui::egui;
use etgold_cgame::territory::TerritoryMapOverlayRef;
use etgold_cgame::{CGameState, Team as CgTeam, WeaponId};
use glam::Vec2;

use crate::audio::UiAudioCue;
use crate::ui::command_map::{
    MapIconPriority, PrimaryObjectiveSummary, resolve_territory_objective,
};
use crate::ui::limbo_preview::LIMBO_PREVIEW_SIZE;
use crate::ui::state::{LimboActionEvent, LimboViewModel, MapMarkerKind, PlayerClass, Team};
use crate::ui::theme::{egui_colors, et_led_lamp, wire_ui_button_audio};

use super::map::{TERRITORY_FORWARD_SPAWN_ID_BASE, TERRITORY_RALLY_SPAWN_ID_BASE};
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

/// Crimson typewriter ink for urgent dossier lines on aged parchment (`#b2a492`).
const PARCHMENT_URGENT_INK: egui::Color32 = egui::Color32::from_rgb(0x6b, 0x20, 0x16);

/// One formatted line inside the Limbo parchment territory sitrep (#165).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TerritorySitrepLine {
    pub text: String,
    pub urgent: bool,
}

/// Concise territory intelligence sitrep rendered on the Limbo aged-parchment dossier (#165).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct TerritoryDossierSitrep {
    pub directive: Option<TerritorySitrepLine>,
    pub cutoff_warnings: Vec<String>,
    pub sector_lines: Vec<TerritorySitrepLine>,
}

const fn territory_owner_word(team: CgTeam) -> &'static str {
    match team {
        CgTeam::Axis => "Axis",
        CgTeam::Allies => "Allies",
        CgTeam::Free | CgTeam::Spectator => "Neutral",
    }
}

/// Builds a concise typewriter-ink territory sitrep for the Limbo aged-parchment dossier (#165).
#[must_use]
pub(super) fn build_territory_dossier_sitrep(
    overlay: TerritoryMapOverlayRef<'_>,
    viewer_team: CgTeam,
    viewer_pos: Vec2,
) -> TerritoryDossierSitrep {
    let active_team = matches!(viewer_team, CgTeam::Axis | CgTeam::Allies);
    let directive = resolve_territory_objective(overlay, viewer_team, viewer_pos).map(|target| {
        TerritorySitrepLine {
            text: format!(
                "NEXT OBJECTIVE [{}]: {}",
                target.directive.dossier_verb(),
                target.label
            ),
            urgent: target.priority == MapIconPriority::Urgent,
        }
    });

    let mut cutoff_warnings = Vec::new();
    let mut sector_lines = Vec::new();
    for r in overlay.regions {
        if r.is_hq_team.is_some() {
            continue;
        }
        if r.inactive {
            sector_lines.push(TerritorySitrepLine {
                text: format!(
                    "{} — (inactive this round — low player count)",
                    r.name.trim()
                ),
                urgent: false,
            });
            continue;
        }
        let is_friendly = active_team && r.owner == viewer_team;
        if r.cut_off && (is_friendly || (!active_team && r.owner != CgTeam::Free)) {
            cutoff_warnings.push(format!(
                "SUPPLY CUT OFF: {} (spawns & resupply disabled)",
                r.name.trim()
            ));
        }

        let attackable = match viewer_team {
            CgTeam::Axis => r.owner != CgTeam::Axis && r.attackable_by_axis,
            CgTeam::Allies => r.owner != CgTeam::Allies && r.attackable_by_allies,
            CgTeam::Spectator | CgTeam::Free => r.attackable_by_axis || r.attackable_by_allies,
        };
        if !r.contested && !attackable {
            continue;
        }
        if r.points_total > 1 {
            let mut split_parts = Vec::new();
            for pt in overlay
                .capture_points
                .iter()
                .filter(|pt| pt.region_index == r.index)
            {
                split_parts.push(format!(
                    "{}: {}",
                    pt.name.trim(),
                    territory_owner_word(pt.owner)
                ));
            }
            let detail = if !split_parts.is_empty() {
                split_parts.join(", ")
            } else {
                format!(
                    "Axis {}/Allies {} of {}",
                    r.points_axis, r.points_allies, r.points_total
                )
            };
            let suffix = if r.contested { " [CONTESTED]" } else { "" };
            sector_lines.push(TerritorySitrepLine {
                text: format!("{} — {detail}{suffix}", r.name.trim()),
                urgent: r.contested && (is_friendly || !active_team),
            });
        } else if r.contested {
            sector_lines.push(TerritorySitrepLine {
                text: format!(
                    "{} — CONTESTED ({}%)",
                    r.name.trim(),
                    r.progress_pct.min(100)
                ),
                urgent: is_friendly || !active_team,
            });
        } else {
            sector_lines.push(TerritorySitrepLine {
                text: format!(
                    "{} — {} (attackable)",
                    r.name.trim(),
                    territory_owner_word(r.owner)
                ),
                urgent: false,
            });
        }
    }

    TerritoryDossierSitrep {
        directive,
        cutoff_warnings,
        sector_lines,
    }
}

/// Scrollable mission briefing and objective summary on aged dossier parchment (`#b2a492`).
pub(super) fn render_objectives_briefing(
    ui: &mut egui::Ui,
    limbo: &LimboViewModel,
    primary_obj: Option<&PrimaryObjectiveSummary>,
    territory_sitrep: Option<&TerritoryDossierSitrep>,
) {
    egui::ScrollArea::vertical()
        .id_salt("limbo_briefing_scroll")
        .min_scrolled_height(78.0)
        .max_height(92.0)
        .show(ui, |ui| {
            let classic_override =
                primary_obj.filter(|obj| !matches!(obj.tag, "DEFEND" | "CUT OFF" | "CAPTURE"));
            if let Some(obj) = classic_override {
                ui.label(
                    egui::RichText::new(format!("NEXT OBJECTIVE [{}]: {}", obj.tag, obj.name))
                        .monospace()
                        .size(11.0)
                        .strong()
                        .color(PARCHMENT_URGENT_INK),
                );
                ui.add_space(3.0);
            } else if let Some(sitrep) = territory_sitrep
                && let Some(dir) = sitrep.directive.as_ref()
            {
                ui.label(
                    egui::RichText::new(&dir.text)
                        .monospace()
                        .size(11.0)
                        .strong()
                        .color(if dir.urgent {
                            PARCHMENT_URGENT_INK
                        } else {
                            egui_colors::ET_PARCHMENT_TEXT
                        }),
                );
                ui.add_space(2.0);
            } else if let Some(obj) = primary_obj {
                ui.label(
                    egui::RichText::new(format!("NEXT OBJECTIVE [{}]: {}", obj.tag, obj.name))
                        .monospace()
                        .size(11.0)
                        .strong()
                        .color(PARCHMENT_URGENT_INK),
                );
                ui.add_space(3.0);
            }

            if let Some(sitrep) = territory_sitrep {
                for warning in &sitrep.cutoff_warnings {
                    ui.label(
                        egui::RichText::new(warning)
                            .monospace()
                            .size(10.5)
                            .strong()
                            .color(PARCHMENT_URGENT_INK),
                    );
                }
                if !sitrep.sector_lines.is_empty() {
                    ui.add_space(2.0);
                    for line in &sitrep.sector_lines {
                        ui.label(
                            egui::RichText::new(format!("• {}", line.text))
                                .monospace()
                                .size(10.5)
                                .strong()
                                .color(if line.urgent {
                                    PARCHMENT_URGENT_INK
                                } else {
                                    egui_colors::ET_PARCHMENT_TEXT
                                }),
                        );
                    }
                }
                if !limbo.map_briefing.trim().is_empty() {
                    ui.add_space(4.0);
                }
            }

            if !limbo.map_briefing.trim().is_empty() {
                ui.label(
                    egui::RichText::new(&limbo.map_briefing)
                        .monospace()
                        .size(11.0)
                        .color(egui_colors::ET_PARCHMENT_TEXT),
                );
            } else if territory_sitrep.is_none() {
                ui.label(
                    egui::RichText::new("No mission briefing available for this operation.")
                        .monospace()
                        .size(11.0)
                        .color(egui_colors::ET_PARCHMENT_MUTED),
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

/// Maximum primary-weapon cards per row (Soldier's 5 weapons lay out as 2 rows of 3 + 2).
const MAX_WEAPON_COLS: usize = 3;

/// Column count used to size primary-weapon cards so every class fits cleanly within the Limbo
/// right-hand panel without ever expanding it.
pub(super) const fn weapon_grid_columns(count: usize) -> usize {
    match count {
        2 => 2,
        _ => MAX_WEAPON_COLS,
    }
}

/// Primary weapon selector grid (at most 3 columns per row, 2 rows for Soldier) displaying stock
/// `icons/iconw_*_1_select` silhouettes above each label.
pub(super) fn render_weapon_selector(
    ui: &mut egui::Ui,
    limbo: &mut LimboViewModel,
    icons: &LimboIcons,
    state: Option<&CGameState>,
    actions: &mut MessageWriter<LimboActionEvent>,
) {
    let weapons = limbo.primary_weapons();
    let avail_w = ui.available_width();
    let gap_x = 4.0;
    let gap_y = 4.0;
    let cols = weapon_grid_columns(weapons.len());
    let cell_w = ((avail_w - gap_x * (cols.saturating_sub(1) as f32)) / cols as f32)
        .floor()
        .max(64.0);
    // Inner content width inside `Frame` (`inner_margin.x = 5` each side + up to `1.5` stroke).
    let inner_w = (cell_w - 13.0).max(48.0);
    let row_count = weapons.len().div_ceil(MAX_WEAPON_COLS);

    for (row_idx, row) in weapons.chunks(MAX_WEAPON_COLS).enumerate() {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap_x;
            for &weapon in row {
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
                    .inner_margin(egui::Margin::symmetric(5, 4));

                let text = if badge.is_empty() {
                    weapon.to_owned()
                } else {
                    format!("{weapon} {badge}")
                };

                let resp = frame
                    .show(ui, |ui| {
                        ui.set_width(inner_w);
                        ui.set_max_width(inner_w);
                        ui.vertical_centered(|ui| {
                            if let Some((tex, nat)) = icons.weapon_icon(weapon) {
                                let max_sz = egui::vec2((inner_w - 4.0).min(48.0), 18.0);
                                let sz = fit_image_size(nat, max_sz);
                                ui.add(egui::Image::new(egui::load::SizedTexture::new(tex, sz)));
                            }
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(&text)
                                        .monospace()
                                        .size(10.5)
                                        .strong()
                                        .color(if disabled {
                                            egui_colors::TEXT_MUTED
                                        } else if selected {
                                            egui_colors::ET_TEXT_HOVER
                                        } else {
                                            egui_colors::ET_TEXT_BUTTON
                                        }),
                                )
                                .truncate(),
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
                if disabled {
                    resp.on_hover_text(format!("{text} — class weapon limit reached"));
                } else {
                    resp.on_hover_text(&text);
                }
            }
        });
        if row_idx + 1 < row_count {
            ui.add_space(gap_y);
        }
    }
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
            .strong()
            .color(egui_colors::ET_PARCHMENT_TEXT),
    );
}

/// Resolves a territory spawn ID (`1..=64` region, `65..=128` forward spawn, `129..=192` squad
/// rally) against the active territory regions.
pub(super) fn resolve_territory_spawn_label(
    regions: &[etgold_cgame::TerritoryRegionView],
    id: u32,
) -> Option<String> {
    if id == 0 {
        return None;
    }
    let clean = |r: &etgold_cgame::TerritoryRegionView| {
        let s = etgold_cvar::strip_colors(&r.name);
        if s.trim().is_empty() {
            format!("Sector {}", r.index + 1)
        } else {
            s.trim().to_owned()
        }
    };
    if id >= TERRITORY_RALLY_SPAWN_ID_BASE {
        let idx = (id - TERRITORY_RALLY_SPAWN_ID_BASE) as usize;
        return Some(regions.iter().find(|r| r.index == idx).map_or_else(
            || "Squad Rally [RALLY]".to_owned(),
            |r| format!("{} [RALLY]", clean(r)),
        ));
    }
    if id >= TERRITORY_FORWARD_SPAWN_ID_BASE {
        let idx = (id - TERRITORY_FORWARD_SPAWN_ID_BASE) as usize;
        return Some(regions.iter().find(|r| r.index == idx).map_or_else(
            || "Forward Spawn [FWD]".to_owned(),
            |r| format!("{} [FWD]", clean(r)),
        ));
    }
    let idx = (id - 1) as usize;
    regions.iter().find(|r| r.index == idx).map(|r| {
        let name = clean(r);
        if r.is_hq_team.is_some() {
            format!("#{id} {name} [HQ]")
        } else {
            format!("#{id} {name}")
        }
    })
}

#[must_use]
pub(super) fn active_spawn_label(live_map: Option<&LiveMap<'_>>, limbo: &LimboViewModel) -> String {
    let id = limbo.selected_spawn_id;
    if id == 0 {
        return "Auto (0)".to_owned();
    }
    if let Some(live) = live_map {
        if live.state.territory.is_active()
            && let Some(label) = resolve_territory_spawn_label(live.state.territory.regions(), id)
        {
            return label;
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
    if let Some(pin) = limbo.spawn_points.iter().find(|p| p.id == id) {
        format!("#{} {}", pin.id, pin.name)
    } else {
        format!("#{id}")
    }
}

#[cfg(test)]
mod tests {
    use etgold_cgame::{
        CapturePointView, TerritoryMapOverlay, TerritoryPreset, TerritoryRegionView,
    };
    use glam::Vec3;

    use super::*;

    #[test]
    fn limbo_dossier_formats_territory_sitrep_multipoint_split_and_cutoff() {
        let overlay = TerritoryMapOverlay {
            mode: TerritoryPreset::Territory,
            regions: vec![
                TerritoryRegionView {
                    index: 0,
                    id: "hq_axis".to_owned(),
                    name: "Axis HQ".to_owned(),
                    owner: CgTeam::Axis,
                    capturing_team: CgTeam::Axis,
                    progress_pct: 100,
                    is_hq_team: Some(CgTeam::Axis),
                    cut_off: false,
                    contested: false,
                    has_forward_spawn: false,
                    has_rally_point: false,
                    attackable_by_axis: false,
                    attackable_by_allies: false,
                    center: Vec3::new(-3000.0, 0.0, 0.0),
                    half_extents_xy: [500.0, 500.0],
                    points_axis: 1,
                    points_allies: 0,
                    points_total: 1,
                    inactive: false,
                },
                TerritoryRegionView {
                    index: 1,
                    id: "depot".to_owned(),
                    name: "Supply Depot".to_owned(),
                    owner: CgTeam::Axis,
                    capturing_team: CgTeam::Axis,
                    progress_pct: 100,
                    is_hq_team: None,
                    cut_off: true,
                    contested: false,
                    has_forward_spawn: false,
                    has_rally_point: false,
                    attackable_by_axis: false,
                    attackable_by_allies: true,
                    center: Vec3::new(-1000.0, 0.0, 0.0),
                    half_extents_xy: [500.0, 500.0],
                    points_axis: 1,
                    points_allies: 0,
                    points_total: 1,
                    inactive: false,
                },
                TerritoryRegionView {
                    index: 2,
                    id: "millford".to_owned(),
                    name: "Millford Crossing".to_owned(),
                    owner: CgTeam::Free,
                    capturing_team: CgTeam::Axis,
                    progress_pct: 50,
                    is_hq_team: None,
                    cut_off: false,
                    contested: true,
                    has_forward_spawn: false,
                    has_rally_point: false,
                    attackable_by_axis: true,
                    attackable_by_allies: true,
                    center: Vec3::new(0.0, 0.0, 0.0),
                    half_extents_xy: [700.0, 700.0],
                    points_axis: 1,
                    points_allies: 1,
                    points_total: 2,
                    inactive: false,
                },
            ],
            capture_points: vec![
                CapturePointView {
                    region_index: 2,
                    point_index: 0,
                    name: "A".to_owned(),
                    owner: CgTeam::Axis,
                    capturing_team: CgTeam::Axis,
                    base_progress_pct: 100.0,
                    rate_pct_per_sec: 0.0,
                    stamp_ms: 0,
                    origin: Vec3::new(-200.0, 0.0, 0.0),
                    radius: 256.0,
                },
                CapturePointView {
                    region_index: 2,
                    point_index: 1,
                    name: "B".to_owned(),
                    owner: CgTeam::Allies,
                    capturing_team: CgTeam::Allies,
                    base_progress_pct: 100.0,
                    rate_pct_per_sec: 0.0,
                    stamp_ms: 0,
                    origin: Vec3::new(200.0, 0.0, 0.0),
                    radius: 256.0,
                },
            ],
            ..Default::default()
        };

        // Axis sees RECONNECT SUPPLY urgent directive + cut-off warning + Millford A/B split.
        let axis =
            build_territory_dossier_sitrep(overlay.as_overlay_ref(), CgTeam::Axis, Vec2::ZERO);
        let dir = axis.directive.as_ref().expect("axis directive");
        assert!(dir.urgent);
        assert_eq!(dir.text, "NEXT OBJECTIVE [RECONNECT SUPPLY]: Supply Depot");
        assert_eq!(
            axis.cutoff_warnings,
            vec!["SUPPLY CUT OFF: Supply Depot (spawns & resupply disabled)"]
        );
        assert!(
            axis.sector_lines
                .iter()
                .any(|l| l.text == "Millford Crossing — A: Axis, B: Allies [CONTESTED]")
        );

        // Allies has no friendly cut-off warning and targets unowned Millford Crossing [A].
        let allies =
            build_territory_dossier_sitrep(overlay.as_overlay_ref(), CgTeam::Allies, Vec2::ZERO);
        assert!(allies.cutoff_warnings.is_empty());
        assert_eq!(
            allies.directive.as_ref().unwrap().text,
            "NEXT OBJECTIVE [CAPTURE]: Millford Crossing [A]"
        );

        // Spectator sees contested sector + cut-off warning.
        let spec =
            build_territory_dossier_sitrep(overlay.as_overlay_ref(), CgTeam::Spectator, Vec2::ZERO);
        assert_eq!(spec.cutoff_warnings.len(), 1);
        assert!(spec.directive.as_ref().unwrap().urgent);
    }

    #[test]
    fn weapon_grid_wraps_soldier_into_two_rows() {
        let soldier = PlayerClass::Soldier.primary_weapons(Team::Axis);
        assert_eq!(soldier.len(), 5);
        assert_eq!(weapon_grid_columns(soldier.len()), 3);
        let rows: Vec<usize> = soldier.chunks(MAX_WEAPON_COLS).map(<[_]>::len).collect();
        assert_eq!(rows, vec![3, 2]);

        assert_eq!(weapon_grid_columns(1), 3);
        assert_eq!(weapon_grid_columns(2), 2);
        assert_eq!(weapon_grid_columns(3), 3);
    }

    #[test]
    fn resolve_territory_spawn_label_covers_hq_region_forward_and_rally() {
        let regions = vec![
            TerritoryRegionView {
                index: 0,
                id: "axis_hq".to_owned(),
                name: "Axis Headquarters".to_owned(),
                owner: CgTeam::Axis,
                capturing_team: CgTeam::Axis,
                progress_pct: 100,
                is_hq_team: Some(CgTeam::Axis),
                cut_off: false,
                contested: false,
                has_forward_spawn: false,
                has_rally_point: false,
                attackable_by_axis: false,
                attackable_by_allies: false,
                center: Vec3::ZERO,
                half_extents_xy: [500.0, 500.0],
                points_axis: 1,
                points_allies: 0,
                points_total: 1,
                inactive: false,
            },
            TerritoryRegionView {
                index: 1,
                id: "westbrook".to_owned(),
                name: "Westbrook Village".to_owned(),
                owner: CgTeam::Axis,
                capturing_team: CgTeam::Axis,
                progress_pct: 100,
                is_hq_team: None,
                cut_off: false,
                contested: false,
                has_forward_spawn: true,
                has_rally_point: true,
                attackable_by_axis: false,
                attackable_by_allies: true,
                center: Vec3::ZERO,
                half_extents_xy: [500.0, 500.0],
                points_axis: 1,
                points_allies: 0,
                points_total: 1,
                inactive: false,
            },
        ];

        assert_eq!(resolve_territory_spawn_label(&regions, 0), None);
        assert_eq!(
            resolve_territory_spawn_label(&regions, 1).as_deref(),
            Some("#1 Axis Headquarters [HQ]")
        );
        assert_eq!(
            resolve_territory_spawn_label(&regions, 2).as_deref(),
            Some("#2 Westbrook Village")
        );
        assert_eq!(
            resolve_territory_spawn_label(&regions, TERRITORY_FORWARD_SPAWN_ID_BASE + 1).as_deref(),
            Some("Westbrook Village [FWD]")
        );
        assert_eq!(
            resolve_territory_spawn_label(&regions, TERRITORY_RALLY_SPAWN_ID_BASE + 1).as_deref(),
            Some("Westbrook Village [RALLY]")
        );
    }
}
