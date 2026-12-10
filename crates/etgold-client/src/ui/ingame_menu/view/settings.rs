use bevy_egui::egui;

use super::super::IngameMenuState;
use super::server_info::LiveServer;
use crate::i18n::{tr, tr_noop};
use crate::ui::theme::{egui_colors, et_button, et_subwindow};
use crate::ui::vote_menu::{
    self, MISC_VOTES, REFEREE_ACTIONS, callvote_command, ref_command, vote_button,
};

/// Renders the `VoteMisc` subpage (`MATCH & SERVER SETTINGS`, timelimit, and poll votes).
pub(super) fn render_vote_misc_page(
    ui: &mut egui::Ui,
    menu: &mut IngameMenuState,
    live: &LiveServer,
    send: &mut Vec<String>,
    close: &mut bool,
) {
    let disabled = live.disabled_votes;
    et_subwindow(ui, &tr("MATCH & SERVER SETTINGS"), |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.set_max_width(560.0);
            for o in MISC_VOTES.iter().filter(|o| o.visible(live.toggles)) {
                if vote_button(
                    ui,
                    o.label,
                    vote_menu::misc_vote_allowed(o, disabled, live.is_native),
                ) {
                    send.push(format!("callvote {}", o.args));
                    *close = true;
                }
            }
        });
    });

    ui.add_space(6.0);
    et_subwindow(ui, &tr("TIMELIMIT & POLL"), |ui| {
        ui.horizontal(|ui| {
            ui.label(tr("Timelimit (min):"));
            ui.add(egui::TextEdit::singleline(&mut menu.timelimit).desired_width(60.0));
            let value = menu
                .timelimit
                .trim()
                .parse::<f32>()
                .ok()
                .filter(|v| *v >= 0.0);
            if vote_button(
                ui,
                tr_noop("Vote Timelimit"),
                value.is_some() && vote_menu::vote_allowed(disabled, vote_menu::CV_SVF_TIMELIMIT),
            ) && let Some(v) = value
            {
                send.push(callvote_command("timelimit", Some(v.to_string().as_str())));
                *close = true;
            }
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(tr("Poll:"));
            ui.add(egui::TextEdit::singleline(&mut menu.poll_text).desired_width(240.0));
            if vote_button(
                ui,
                tr_noop("Start Poll"),
                !menu.poll_text.trim().is_empty()
                    && vote_menu::vote_allowed(disabled, vote_menu::CV_SVF_POLL),
            ) {
                send.push(callvote_command("poll", Some(menu.poll_text.trim())));
                menu.poll_text.clear();
                *close = true;
            }
        });
    });
}

/// Renders the `Referee` subpage (referee login/actions and `rconPassword` / `rcon` console).
pub(super) fn render_referee_page(
    ui: &mut egui::Ui,
    menu: &mut IngameMenuState,
    live: &LiveServer,
    cvars: &mut etgold_cvar::CvarRegistry,
    send: &mut Vec<String>,
    local: &mut Vec<String>,
) {
    if vote_menu::show_referee_ui(live.is_native) {
        et_subwindow(ui, &tr("REFEREE"), |ui| {
            ui.horizontal(|ui| {
                ui.label(tr("Password:"));
                ui.add(
                    egui::TextEdit::singleline(&mut menu.ref_password)
                        .password(true)
                        .desired_width(140.0),
                );
                if et_button(ui, &tr("LOGIN"), egui::vec2(72.0, 22.0)).clicked()
                    && !menu.ref_password.is_empty()
                {
                    send.push(ref_command(&menu.ref_password, &[]));
                    menu.ref_password.clear();
                }
                if et_button(ui, &tr("LOGOUT"), egui::vec2(72.0, 22.0)).clicked() {
                    send.push("ref logout".to_owned());
                }
            });
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.set_max_width(560.0);
                for o in REFEREE_ACTIONS.iter().filter(|o| o.visible(live.toggles)) {
                    if vote_button(ui, o.label, true) {
                        send.push(format!("ref {}", o.args));
                    }
                }
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label("ref");
                let resp =
                    ui.add(egui::TextEdit::singleline(&mut menu.ref_command).desired_width(260.0));
                let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if (et_button(ui, &tr("SEND"), egui::vec2(68.0, 22.0)).clicked() || enter)
                    && !menu.ref_command.trim().is_empty()
                {
                    send.push(format!("ref {}", menu.ref_command.trim()));
                    menu.ref_command.clear();
                }
            });
        });

        ui.add_space(6.0);
    }
    et_subwindow(ui, &tr("RCON"), |ui| {
        ui.horizontal(|ui| {
            ui.label("rconPassword:");
            let mut pw = cvars.get_str("rconPassword").unwrap_or_default().to_owned();
            if ui
                .add(
                    egui::TextEdit::singleline(&mut pw)
                        .password(true)
                        .desired_width(140.0),
                )
                .changed()
            {
                let _ = cvars.set("rconPassword", &pw);
            }
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label("rcon");
            let resp =
                ui.add(egui::TextEdit::singleline(&mut menu.rcon_command).desired_width(260.0));
            let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (et_button(ui, &tr("SEND"), egui::vec2(68.0, 22.0)).clicked() || enter)
                && !menu.rcon_command.trim().is_empty()
            {
                local.push(format!("rcon {}", menu.rcon_command.trim()));
                menu.rcon_command.clear();
            }
        });
        ui.label(
            egui::RichText::new(tr("Replies appear in the console (~)."))
                .size(11.5)
                .color(egui_colors::TEXT_MUTED),
        );
    });
}
