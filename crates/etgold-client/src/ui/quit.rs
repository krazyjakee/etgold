//! Exit confirmation shared by first-run setup and the main menu.

use bevy_egui::egui;

use super::theme::{
    egui_colors, et_cancel_button, et_close_x_button, et_danger_button, et_ingame_frame,
    et_modal_scrim, et_titlebar,
};
use crate::i18n::tr;

/// Returns true only when the player explicitly confirms the exit.
pub(super) fn render_quit_confirmation(ctx: &egui::Context, open: &mut bool, hint: &str) -> bool {
    let mut confirmed = false;
    et_modal_scrim(ctx, "etgold_quit_confirm_scrim");
    let modal_w = 340.0;
    let modal_frame =
        et_ingame_frame().fill(egui::Color32::from_rgba_premultiplied(12, 15, 13, 246));
    egui::Window::new("etgold_quit_confirm")
        .id(egui::Id::new("etgold_quit_confirm"))
        .title_bar(false)
        .frame(modal_frame)
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .default_width(modal_w)
        .min_width(modal_w)
        .max_width(modal_w)
        .show(ctx, |ui| {
            ui.set_width(modal_w - 14.0);
            et_titlebar(ui, &tr("EXIT"), |ui| {
                if et_close_x_button(ui).clicked() {
                    *open = false;
                }
            });
            ui.add_space(10.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    egui::RichText::new(tr("Exit Wolfenstein: Enemy Territory?"))
                        .size(13.0)
                        .color(egui_colors::ET_TEXT_HOVER),
                );
                ui.add_space(3.0);
                ui.label(
                    egui::RichText::new(hint)
                        .size(11.0)
                        .color(egui_colors::TEXT_MUTED),
                );
            });
            ui.add_space(12.0);
            let btn_w = ((ui.available_width() - 8.0) * 0.5).clamp(100.0, 156.0);
            ui.horizontal(|ui| {
                if et_cancel_button(ui, &tr("CANCEL"), egui::vec2(btn_w, 26.0)).clicked() {
                    *open = false;
                }
                if et_danger_button(ui, &tr("EXIT"), egui::vec2(btn_w, 26.0)).clicked() {
                    confirmed = true;
                    *open = false;
                }
            });
        });
    confirmed
}
