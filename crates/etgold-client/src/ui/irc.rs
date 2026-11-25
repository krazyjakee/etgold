//! IRC chat pane (#107), after ET:Legacy `options_system_irc_client.menu`: server / channel /
//! nickname fields, connect / disconnect, the channel log and a message line. Toggled by
//! `irc_chat` or the main-menu extras bar; state lives in [`crate::irc::IrcClient`].

use bevy::prelude::*;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};

use crate::i18n::tr;
use crate::input::ConsoleCommandEvent;
use crate::irc::IrcClient;
use crate::ui::CvarStore;
use crate::ui::theme::{
    egui_colors, et_button, et_cancel_button, et_ingame_frame, et_primary_button, et_subwindow,
    et_titlebar, label_quake_colored,
};

/// Draws the IRC chat pane.
pub struct IrcUiPlugin;

impl Plugin for IrcUiPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(EguiPrimaryContextPass, render_irc_pane_system);
    }
}

/// Quotes a console argument.
fn quoted(value: &str) -> String {
    format!("\"{}\"", value.replace('"', "'"))
}

fn render_irc_pane_system(
    mut contexts: EguiContexts,
    irc: Option<ResMut<IrcClient>>,
    mut cvars: ResMut<CvarStore>,
    mut commands: MessageWriter<ConsoleCommandEvent>,
) {
    let Some(mut irc) = irc else {
        return;
    };
    if !irc.show_pane {
        return;
    }
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let connected = irc.is_connected();
    let mut open = !ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let mut send: Option<String> = None;
    let mut action: Option<&'static str> = None;
    let viewport = ctx.content_rect().size();
    let win_w = (viewport.x - 24.0).clamp(380.0, 560.0);
    let win_h = (viewport.y - 80.0).clamp(300.0, 400.0);
    egui::Window::new(tr("IRC CHAT"))
        .id(egui::Id::new("etgold_irc_pane"))
        .title_bar(false)
        .frame(et_ingame_frame())
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .default_size([win_w, win_h])
        .max_size([win_w, win_h])
        .show(ctx, |ui| {
            et_titlebar(ui, &tr("IRC CHAT"), |ui| {
                if et_cancel_button(ui, "X", egui::vec2(22.0, 18.0)).clicked() {
                    open = false;
                }
            });
            ui.add_space(6.0);
            et_subwindow(ui, &tr("CONNECTION"), |ui| {
                ui.horizontal_wrapped(|ui| {
                    for (label, cvar, width) in [
                        ("Server", "irc_server", 136.0),
                        ("Channel", "irc_channel", 86.0),
                        ("Nickname", "irc_nick", 96.0),
                    ] {
                        ui.label(tr(label));
                        let mut value = cvars.0.get_str(cvar).unwrap_or_default().to_owned();
                        let edit = ui.add_enabled(
                            !connected,
                            egui::TextEdit::singleline(&mut value).desired_width(width),
                        );
                        if edit.changed() {
                            let _ = cvars.0.set(cvar, &value);
                        }
                    }
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if connected {
                        if et_cancel_button(ui, &tr("DISCONNECT"), egui::vec2(104.0, 22.0))
                            .clicked()
                        {
                            action = Some("irc_quit");
                        }
                        let status = irc.channel.clone().unwrap_or_else(|| "...".to_owned());
                        ui.label(egui::RichText::new(status).color(egui_colors::ACCENT_COMPATIBLE));
                    } else {
                        if et_primary_button(ui, &tr("CONNECT"), egui::vec2(96.0, 22.0)).clicked() {
                            action = Some("irc_connect");
                        }
                        ui.label(
                            egui::RichText::new(tr("Not connected."))
                                .color(egui_colors::TEXT_MUTED),
                        );
                    }
                });
            });
            ui.add_space(6.0);
            let input_height = 38.0;
            et_subwindow(ui, &tr("CHANNEL LOG"), |ui| {
                egui::ScrollArea::vertical()
                    .max_height((ui.available_height() - input_height).max(96.0))
                    .stick_to_bottom(true)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if irc.lines.is_empty() {
                            ui.label(
                                egui::RichText::new(tr("Connect to a server to join IRC chat."))
                                    .size(11.5)
                                    .color(egui_colors::TEXT_MUTED),
                            );
                        }
                        for line in &irc.lines {
                            label_quake_colored(ui, line);
                        }
                    });
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let input_w = (ui.available_width() - 84.0).max(120.0);
                let response = ui.add_enabled(
                    irc.channel.is_some(),
                    egui::TextEdit::singleline(&mut irc.input).desired_width(input_w),
                );
                let enter = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let clicked = ui
                    .add_enabled_ui(irc.channel.is_some(), |ui| {
                        et_button(ui, &tr("SEND"), egui::vec2(76.0, 22.0))
                    })
                    .inner
                    .clicked();
                if (enter || clicked) && !irc.input.trim().is_empty() {
                    send = Some(std::mem::take(&mut irc.input));
                    response.request_focus();
                }
            });
        });
    irc.show_pane = open;
    if open {
        irc.unread = 0;
    }
    if let Some(cmd) = action {
        commands.write(ConsoleCommandEvent(cmd.to_owned()));
    }
    if let Some(text) = send {
        commands.write(ConsoleCommandEvent(format!("irc_say {}", quoted(&text))));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn say_text_is_quoted_for_the_console() {
        assert_eq!(quoted("hi; quit"), "\"hi; quit\"");
        assert_eq!(quoted("say \"x\""), "\"say 'x'\"");
    }
}
