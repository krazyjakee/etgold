//! In-game / pre-connect `.pk3` autodownload progress modal.

use bevy::prelude::*;
use bevy_egui::egui;

use crate::i18n::tr;
use crate::ui::asset_downloader::{format_bytes, format_eta};
use crate::ui::state::{DownloadOverlayState, ServerBrowserActionEvent, UiScreen};
use crate::ui::theme::{egui_colors, et_button, et_ingame_frame, et_progress_bar, et_titlebar};

pub(super) fn render_download_modal(
    ctx: &egui::Context,
    next_screen: &mut NextState<UiScreen>,
    download: &mut DownloadOverlayState,
    actions: &mut MessageWriter<ServerBrowserActionEvent>,
) {
    let mut cancel = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let modal_w = (ctx.content_rect().width() - 24.0).clamp(320.0, 480.0);
    egui::Window::new("etgold_download_modal")
        .id(egui::Id::new("etgold_download_modal"))
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .title_bar(false)
        .frame(et_ingame_frame())
        .default_width(modal_w)
        .min_width(modal_w)
        .max_width(modal_w)
        .show(ctx, |ui| {
            et_titlebar(ui, &tr("DOWNLOADING SERVER ASSETS"), |_| {});
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!("[{}]", download.transport_label))
                        .monospace()
                        .strong()
                        .color(egui_colors::ACCENT_GOLD),
                );
                ui.label(
                    egui::RichText::new(&download.file_name)
                        .strong()
                        .color(egui_colors::TEXT_PARCHMENT),
                );
            });
            ui.add_space(8.0);

            let frac = download.progress_fraction().unwrap_or(0.0);
            let bar_text = match download.total_bytes {
                Some(total) => format!(
                    "{:.1}%  ({} / {})",
                    frac * 100.0,
                    format_bytes(download.bytes_received),
                    format_bytes(total)
                ),
                None => format!("{} downloaded", format_bytes(download.bytes_received)),
            };
            et_progress_bar(ui, frac, 18.0, bar_text);

            ui.add_space(6.0);
            let speed_str = format!("{}/s", format_bytes(download.speed_bytes_per_sec as u64));
            let eta_str = match download.eta_secs() {
                Some(secs) => format_eta(secs.ceil().max(0.0) as u64),
                None => "Estimating...".to_owned(),
            };
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!("Speed: {speed_str}"))
                        .monospace()
                        .color(egui_colors::TEXT_MUTED),
                );
                ui.separator();
                ui.label(
                    egui::RichText::new(format!("ETA: {eta_str}"))
                        .monospace()
                        .color(egui_colors::TEXT_MUTED),
                );
            });

            if let Some(err) = &download.error_message {
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(err)
                        .strong()
                        .color(egui_colors::ACCENT_CRIMSON),
                );
            }

            ui.add_space(10.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if et_button(ui, &tr("CANCEL DOWNLOAD"), egui::vec2(148.0, 24.0)).clicked() {
                    cancel = true;
                }
            });
        });
    if cancel {
        download.cancel_requested = true;
        download.active = false;
        actions.write(ServerBrowserActionEvent::CancelDownload);
        next_screen.set(UiScreen::ServerBrowser);
    }
}
