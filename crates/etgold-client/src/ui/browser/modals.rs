//! Connect-to-IP, Server Info and download-progress modals.

use super::*;

pub(super) fn render_connect_to_ip_modal(
    ctx: &egui::Context,
    browser: &mut ServerBrowserState,
    extras: &mut BrowserExtras,
    connect_to: &mut Option<String>,
) {
    et_modal_scrim(ctx, "etgold_connect_to_ip_scrim");
    let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let modal_w = (ctx.content_rect().width() - 24.0).clamp(300.0, 360.0);
    egui::Window::new("etgold_connect_to_ip")
        .id(egui::Id::new("etgold_connect_to_ip"))
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .title_bar(false)
        .frame(et_ingame_frame())
        .default_width(modal_w)
        .min_width(modal_w)
        .max_width(modal_w)
        .show(ctx, |ui| {
            et_titlebar(ui, &tr("CONNECT TO IP"), |ui| {
                if et_close_x_button(ui).clicked() {
                    close = true;
                }
            });
            ui.add_space(8.0);
            ui.label(
                egui::RichText::new(tr("Server Address (ip:port)"))
                    .size(11.5)
                    .color(egui_colors::ET_TEXT_BUTTON),
            );
            let addr_resp = ui.add(
                egui::TextEdit::singleline(&mut browser.direct_connect_addr)
                    .desired_width(ui.available_width())
                    .hint_text("127.0.0.1:27960"),
            );
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new(tr("Password (optional)"))
                    .size(11.5)
                    .color(egui_colors::ET_TEXT_BUTTON),
            );
            let pw_resp = ui.add(
                egui::TextEdit::singleline(&mut browser.direct_connect_password)
                    .password(true)
                    .desired_width(ui.available_width())
                    .hint_text("password"),
            );
            let enter_pressed = (addr_resp.lost_focus() || pw_resp.lost_focus())
                && ui.input(|i| i.key_pressed(egui::Key::Enter));

            ui.add_space(10.0);
            let btn_w = ((ui.available_width() - 6.0) / 2.0).max(80.0);
            ui.horizontal(|ui| {
                if et_cancel_button(ui, &tr("CANCEL"), egui::vec2(btn_w, 26.0)).clicked() {
                    close = true;
                }
                let can_connect = !browser.direct_connect_addr.trim().is_empty();
                let clicked = ui
                    .add_enabled_ui(can_connect, |ui| {
                        et_primary_button(ui, &tr("CONNECT"), egui::vec2(btn_w, 26.0))
                    })
                    .inner
                    .clicked();
                if (clicked || enter_pressed) && can_connect {
                    *connect_to = Some(connect_target(
                        &browser.direct_connect_addr,
                        Some(browser.direct_connect_password.as_str()),
                    ));
                    close = true;
                }
            });
        });
    if close {
        extras.show_connect_to_ip = false;
    }
}

pub(super) fn render_server_info_modal(
    ctx: &egui::Context,
    browser: &ServerBrowserState,
    extras: &mut BrowserExtras,
    refresh_one: &mut Option<SocketAddr>,
    toggle_fav: &mut Option<SocketAddr>,
) {
    et_modal_scrim(ctx, "etgold_server_info_scrim");
    let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let modal_w = (ctx.content_rect().width() - 24.0).clamp(360.0, 600.0);
    egui::Window::new("etgold_server_info_modal")
        .id(egui::Id::new("etgold_server_info_modal"))
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .title_bar(false)
        .frame(et_ingame_frame())
        .default_width(modal_w)
        .min_width(modal_w)
        .max_width(modal_w)
        .show(ctx, |ui| {
            et_titlebar(ui, &tr("SERVER INFO"), |ui| {
                if et_close_x_button(ui).clicked() {
                    close = true;
                }
            });
            ui.add_space(6.0);
            if let Some(sel) = browser.selected {
                let entry = browser
                    .get_server(sel)
                    .cloned()
                    .unwrap_or_else(|| placeholder_entry(sel, extras.known_name(sel)));
                ui.horizontal(|ui| {
                    label_quake_colored(ui, &entry.hostname);
                    ui.label(
                        egui::RichText::new(format!(
                            "{}  •  {}  •  {}",
                            entry.address,
                            crate::ui::map_label(&entry.map_name),
                            entry.fs_game
                        ))
                        .monospace()
                        .size(11.5)
                        .color(egui_colors::TEXT_MUTED),
                    );
                });
                ui.add_space(4.0);
                let info = extras
                    .status_infos
                    .get(&sel)
                    .or_else(|| extras.infos.get(&sel));
                render_server_details(ui, "browser_details", &browser.selected_players, info);
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if et_button(ui, &tr("REFRESH"), egui::vec2(96.0, 24.0)).clicked() {
                        *refresh_one = Some(sel);
                    }
                    let is_fav = browser.is_favorite(sel);
                    let fav_label = if is_fav {
                        tr("UNFAVORITE")
                    } else {
                        tr("FAVORITE")
                    };
                    if et_button(ui, &fav_label, egui::vec2(110.0, 24.0)).clicked() {
                        *toggle_fav = Some(sel);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if et_cancel_button(ui, &tr("CLOSE"), egui::vec2(96.0, 24.0)).clicked() {
                            close = true;
                        }
                    });
                });
            } else {
                ui.label(
                    egui::RichText::new(tr(
                        "Select a server from the list to inspect its details.",
                    ))
                    .color(egui_colors::TEXT_MUTED),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if et_button(ui, &tr("CLOSE"), egui::vec2(96.0, 24.0)).clicked() {
                            close = true;
                        }
                    });
                });
            }
        });
    if close {
        extras.show_server_info = false;
    }
}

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
                None => tr_fmt("%s downloaded", &[&format_bytes(download.bytes_received)]),
            };
            et_progress_bar(ui, frac, 18.0, bar_text);

            ui.add_space(6.0);
            let speed_str = format!("{}/s", format_bytes(download.speed_bytes_per_sec as u64));
            let eta_str = match download.eta_secs() {
                Some(secs) => format_eta(secs.ceil().max(0.0) as u64),
                None => tr("Estimating..."),
            };
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(tr_fmt("Speed: %s", &[&speed_str]))
                        .monospace()
                        .color(egui_colors::TEXT_MUTED),
                );
                ui.separator();
                ui.label(
                    egui::RichText::new(tr_fmt("ETA: %s", &[&eta_str]))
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
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if et_button(ui, &tr("CANCEL DOWNLOAD"), egui::vec2(148.0, 24.0)).clicked() {
                        cancel = true;
                    }
                });
            });
        });
    if cancel {
        download.cancel_requested = true;
        download.active = false;
        actions.write(ServerBrowserActionEvent::CancelDownload);
        next_screen.set(UiScreen::ServerBrowser);
    }
}

pub(super) fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= MIB {
        format!("{:.2} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}
