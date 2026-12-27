use bevy_egui::egui;

use super::super::{IngameMenuState, IngamePage};
use super::maps::load_map_lists;
use super::server_info::LiveServer;
use crate::bridge::ClientGameSession;
use crate::i18n::{tr, tr_noop};
use crate::ui::browser::GAMETYPES;
use crate::ui::theme::{egui_colors, et_button, et_subwindow, label_quake_colored};
use crate::ui::vote_menu::{
    self, MAP_VOTES, PLAYER_REF_ACTIONS, PLAYER_VOTES, callvote_command, clean_player_name,
    ref_command, vote_button,
};

/// Renders the `Vote` category selector subpage (`MAP` / `PLAYERS` / `MISC`).
pub(super) fn render_vote_category_page(ui: &mut egui::Ui, menu: &mut IngameMenuState) {
    et_subwindow(ui, &tr("VOTE CATEGORY"), |ui| {
        let btn = egui::vec2(240.0, 26.0);
        ui.vertical_centered(|ui| {
            if et_button(ui, &tr("MAP"), btn).clicked() {
                menu.page = IngamePage::VoteMap;
            }
            ui.add_space(4.0);
            if et_button(ui, &tr("PLAYERS"), btn).clicked() {
                menu.page = IngamePage::VotePlayers;
            }
            ui.add_space(4.0);
            if et_button(ui, &tr("MISC"), btn).clicked() {
                menu.page = IngamePage::VoteMisc;
            }
        });
    });
}

/// Renders the `VoteMap` subpage (maps, campaigns, and gametype votes).
pub(super) fn render_vote_map_page(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    menu: &mut IngameMenuState,
    session: &ClientGameSession,
    live: &LiveServer,
    send: &mut Vec<String>,
    close: &mut bool,
) {
    if !menu.lists_loaded {
        load_map_lists(menu, session, true);
    }
    let disabled = live.disabled_votes;
    let map_ok = vote_menu::vote_allowed(disabled, vote_menu::CV_SVF_MAP);

    et_subwindow(ui, &tr("MAPS & CAMPAIGNS"), |ui| {
        let max_w = (ctx.content_rect().width() - 48.0).clamp(360.0, 520.0);
        ui.set_min_width(max_w);
        ui.horizontal(|ui| {
            ui.label(tr("Filter / Map:"));
            ui.add(
                egui::TextEdit::singleline(&mut menu.map_filter)
                    .desired_width(180.0)
                    .hint_text(tr("filter or type map name")),
            );
        });
        ui.add_space(4.0);
        ui.columns(2, |cols| {
            vote_menu::heading(&mut cols[0], &tr("MAPS"));
            let needle = menu.map_filter.trim().to_ascii_lowercase();
            egui::ScrollArea::vertical()
                .id_salt("vote_maps")
                .max_height(220.0)
                .show(&mut cols[0], |ui| {
                    let matching: Vec<&String> = menu
                        .maps
                        .iter()
                        .filter(|m| needle.is_empty() || m.contains(&needle))
                        .collect();
                    if menu.maps.is_empty() {
                        ui.label(
                            egui::RichText::new(tr("No maps found in the game data."))
                                .color(egui_colors::TEXT_MUTED),
                        );
                    } else if matching.is_empty() {
                        ui.label(
                            egui::RichText::new(tr("No maps match the filter."))
                                .color(egui_colors::TEXT_MUTED),
                        );
                    }
                    for map in matching {
                        let sel = menu.selected_map.as_deref() == Some(map.as_str());
                        if ui
                            .selectable_label(sel, crate::ui::map_label(map))
                            .clicked()
                        {
                            menu.selected_map = Some(map.clone());
                        }
                    }
                });
            vote_menu::heading(&mut cols[1], &tr("CAMPAIGNS"));
            egui::ScrollArea::vertical()
                .id_salt("vote_campaigns")
                .max_height(220.0)
                .show(&mut cols[1], |ui| {
                    for c in &menu.campaigns {
                        let sel = menu.selected_campaign.as_deref() == Some(c.as_str());
                        if ui.selectable_label(sel, c).clicked() {
                            menu.selected_campaign = Some(c.clone());
                        }
                    }
                });
        });
    });

    ui.add_space(6.0);
    et_subwindow(ui, &tr("MAP VOTES & GAMETYPE"), |ui| {
        ui.horizontal_wrapped(|ui| {
            let map = menu
                .selected_map
                .clone()
                .or_else(|| vote_menu::sanitize_vote_map_name(&menu.map_filter));
            if vote_button(ui, tr_noop("Vote Map"), map_ok && map.is_some())
                && let Some(map) = map
            {
                send.push(callvote_command("map", Some(map.as_str())));
                *close = true;
            }
            let campaign = menu.selected_campaign.clone();
            if vote_button(
                ui,
                tr_noop("Vote Campaign"),
                vote_menu::campaign_vote_allowed(disabled, campaign.is_some(), live.is_native),
            ) && let Some(c) = campaign
            {
                send.push(callvote_command("campaign", Some(c.as_str())));
                *close = true;
            }
            for o in MAP_VOTES.iter().filter(|o| o.visible(live.toggles)) {
                if vote_button(ui, o.label, o.allowed(disabled)) {
                    send.push(callvote_command(o.args, None));
                    *close = true;
                }
            }
        });
        ui.add_space(4.0);
        if menu.gametype < 2 {
            menu.gametype = 2;
        }
        ui.horizontal(|ui| {
            ui.label(tr("Gametype:"));
            let current = usize::try_from(menu.gametype)
                .ok()
                .and_then(|g| GAMETYPES.get(g))
                .map_or("?", |(n, _)| *n);
            egui::ComboBox::from_id_salt("vote_gametype")
                .selected_text(current)
                .show_ui(ui, |ui| {
                    for (i, (name, _)) in GAMETYPES.iter().enumerate().skip(2) {
                        ui.selectable_value(
                            &mut menu.gametype,
                            i32::try_from(i).unwrap_or(0),
                            *name,
                        );
                    }
                });
            if vote_button(
                ui,
                tr_noop("Vote Gametype"),
                vote_menu::vote_allowed(disabled, vote_menu::CV_SVF_GAMETYPE),
            ) {
                send.push(callvote_command(
                    "gametype",
                    Some(menu.gametype.to_string().as_str()),
                ));
                *close = true;
            }
        });
    });
}

/// Renders the `VotePlayers` subpage (player selection, callvote, and referee player actions).
pub(super) fn render_vote_players_page(
    ui: &mut egui::Ui,
    menu: &mut IngameMenuState,
    live: &LiveServer,
    send: &mut Vec<String>,
    close: &mut bool,
) {
    let disabled = live.disabled_votes;
    et_subwindow(ui, &tr("PLAYERS"), |ui| {
        ui.set_min_width(520.0);
        egui::ScrollArea::vertical()
            .id_salt("vote_players")
            .max_height(210.0)
            .show(ui, |ui| {
                if live.players.is_empty() {
                    ui.label(egui::RichText::new(tr("No players.")).color(egui_colors::TEXT_MUTED));
                }
                for (num, name, team) in &live.players {
                    ui.horizontal(|ui| {
                        let sel = menu.selected_player == Some(*num);
                        if ui.selectable_label(sel, format!("{num:>2}")).clicked() {
                            menu.selected_player = Some(*num);
                        }
                        if label_quake_colored(ui, name)
                            .interact(egui::Sense::click())
                            .clicked()
                        {
                            menu.selected_player = Some(*num);
                        }
                        if !team.is_empty() {
                            ui.label(egui::RichText::new(tr(team)).color(egui_colors::TEXT_MUTED));
                        }
                    });
                }
            });
    });

    let target = menu
        .selected_player
        .and_then(|n| live.players.iter().find(|(num, _, _)| *num == n));

    ui.add_space(6.0);
    et_subwindow(ui, &tr("VOTE"), |ui| {
        ui.horizontal_wrapped(|ui| {
            for (label, vote, flag) in PLAYER_VOTES
                .iter()
                .filter(|(_, _, flag)| vote_menu::show_player_vote(*flag, live.is_native))
            {
                let ok = target.is_some() && vote_menu::vote_allowed(disabled, *flag);
                if vote_button(ui, label, ok)
                    && let Some((slot, name, _)) = target
                {
                    send.push(vote_menu::player_vote_command(vote, *slot, name));
                    *close = true;
                }
            }
        });
    });

    if vote_menu::show_referee_ui(live.is_native) {
        let target = target.map(|(_, name, _)| clean_player_name(name));
        ui.add_space(6.0);
        et_subwindow(ui, &tr("REFEREE"), |ui| {
            ui.horizontal_wrapped(|ui| {
                for (label, cmd) in PLAYER_REF_ACTIONS {
                    if vote_button(ui, label, target.is_some())
                        && let Some(t) = &target
                    {
                        send.push(ref_command(cmd, &[t.as_str()]));
                    }
                }
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(tr("Warn reason:"));
                ui.add(egui::TextEdit::singleline(&mut menu.warn_reason).desired_width(200.0));
                if vote_button(ui, tr_noop("Warn"), target.is_some())
                    && let Some(t) = &target
                {
                    send.push(ref_command("warn", &[t.as_str(), menu.warn_reason.trim()]));
                    menu.warn_reason.clear();
                }
            });
        });
    }
}
