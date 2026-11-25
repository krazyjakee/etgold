//! Main Menu, Server Browser, and `.pk3` Autodownload Progress Modal (Issue #18).

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};

use crate::ui::state::{
    DownloadOverlayState, ModCompatibility, ServerBrowserActionEvent, ServerBrowserState,
    ServerSortColumn, UiOverlays, UiScreen,
};
use crate::ui::theme::{egui_colors, label_quake_colored};

/// Renders the Main Menu, Server Browser, and Download Progress modal according to [`UiScreen`].
#[allow(clippy::too_many_arguments)]
pub fn render_main_menu_and_browser_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    mut next_screen: ResMut<NextState<UiScreen>>,
    mut overlays: ResMut<UiOverlays>,
    mut browser: ResMut<ServerBrowserState>,
    mut download: ResMut<DownloadOverlayState>,
    mut browser_actions: MessageWriter<ServerBrowserActionEvent>,
    mut app_exit: MessageWriter<AppExit>,
) {
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };

    match *screen.get() {
        UiScreen::MainMenu => {
            render_main_menu(ctx, &mut next_screen, &mut overlays, &mut app_exit);
        }
        UiScreen::ServerBrowser => {
            render_server_browser(
                ctx,
                &mut next_screen,
                &mut browser,
                &mut browser_actions,
            );
        }
        UiScreen::Downloading => {
            render_download_modal(
                ctx,
                &mut next_screen,
                &mut download,
                &mut browser_actions,
            );
        }
        UiScreen::FirstLaunchWizard | UiScreen::InGame => {
            if download.active {
                render_download_modal(
                    ctx,
                    &mut next_screen,
                    &mut download,
                    &mut browser_actions,
                );
            }
        }
    }
}

fn render_main_menu(
    ctx: &egui::Context,
    next_screen: &mut NextState<UiScreen>,
    overlays: &mut UiOverlays,
    app_exit: &mut MessageWriter<AppExit>,
) {
    egui::Window::new("ETGOLD — WOLFENSTEIN: ENEMY TERRITORY")
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .title_bar(false)
        .default_size([440.0, 390.0])
        .show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new("ETGOLD")
                        .size(32.0)
                        .strong()
                        .color(egui_colors::ACCENT_GOLD),
                );
                ui.label(
                    egui::RichText::new("WOLFENSTEIN: ENEMY TERRITORY — PROTOCOL 84 CLIENT")
                        .size(11.5)
                        .color(egui_colors::TEXT_MUTED),
                );
                ui.add_space(16.0);

                let btn_size = egui::vec2(300.0, 36.0);
                if ui
                    .add(
                        egui::Button::new(
                            egui::RichText::new("PLAY ONLINE — SERVER BROWSER")
                                .strong()
                                .color(egui_colors::BG_DARK),
                        )
                        .fill(egui_colors::ACCENT_GOLD)
                        .min_size(btn_size),
                    )
                    .clicked()
                {
                    next_screen.set(UiScreen::ServerBrowser);
                }

                ui.add_space(6.0);
                if ui
                    .add(egui::Button::new("LOCAL MAP EXPLORER (IN-GAME)").min_size(btn_size))
                    .clicked()
                {
                    next_screen.set(UiScreen::InGame);
                }

                ui.add_space(6.0);
                if ui
                    .add(egui::Button::new("SETTINGS & ETCONFIG.CFG IMPORT").min_size(btn_size))
                    .clicked()
                {
                    overlays.show_settings = true;
                }

                ui.add_space(6.0);
                if ui
                    .add(egui::Button::new("GAME DATA FOLDER WIZARD").min_size(btn_size))
                    .clicked()
                {
                    next_screen.set(UiScreen::FirstLaunchWizard);
                }

                ui.add_space(6.0);
                if ui
                    .add(egui::Button::new("DROP-DOWN CONSOLE (~)").min_size(btn_size))
                    .clicked()
                {
                    overlays.show_console = !overlays.show_console;
                }

                ui.add_space(12.0);
                if ui
                    .add(
                        egui::Button::new(
                            egui::RichText::new("QUIT TO DESKTOP")
                                .color(egui_colors::TEXT_PARCHMENT),
                        )
                        .fill(egui_colors::ACCENT_CRIMSON)
                        .min_size(btn_size),
                    )
                    .clicked()
                {
                    app_exit.write(AppExit::Success);
                }
            });
        });
}

fn render_server_browser(
    ctx: &egui::Context,
    next_screen: &mut NextState<UiScreen>,
    browser: &mut ServerBrowserState,
    actions: &mut MessageWriter<ServerBrowserActionEvent>,
) {
    let mut toggle_fav: Option<std::net::SocketAddr> = None;
    let mut connect_target: Option<String> = None;

    egui::Window::new("SERVER BROWSER — PROTOCOL 84 / ET:LEGACY")
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(true)
        .default_size([960.0, 600.0])
        .show(ctx, |ui| {
            // Top bar: navigation, Refresh, and Direct Connect
            ui.horizontal(|ui| {
                if ui.button("← Main Menu").clicked() {
                    next_screen.set(UiScreen::MainMenu);
                }
                if ui
                    .add(
                        egui::Button::new(
                            egui::RichText::new("Refresh Master List")
                                .strong()
                                .color(egui_colors::BG_DARK),
                        )
                        .fill(egui_colors::ACCENT_GOLD),
                    )
                    .clicked()
                {
                    browser.status_message = "Querying Protocol 84 master servers...".to_owned();
                    actions.write(ServerBrowserActionEvent::RefreshMasterList);
                }

                ui.separator();
                ui.label("Direct Connect:");
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut browser.direct_connect_addr)
                        .desired_width(180.0)
                        .hint_text("ip:port"),
                );
                let enter_pressed =
                    resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if (ui.button("Connect").clicked() || enter_pressed)
                    && !browser.direct_connect_addr.trim().is_empty()
                {
                    connect_target = Some(browser.direct_connect_addr.trim().to_owned());
                }
            });

            ui.separator();

            // Filter controls row
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(
                    &mut browser.filter_compatible_only,
                    "Compatible (etmain / legacy) only",
                );
                ui.checkbox(&mut browser.filter_non_empty, "Non-empty");
                ui.checkbox(&mut browser.filter_not_full, "Not full");
                ui.checkbox(&mut browser.filter_favorites_only, "Favorites ★");
                ui.separator();
                ui.label("Max Ping:");
                ui.add(egui::Slider::new(&mut browser.max_ping_ms, 0..=500).suffix(" ms"));
                ui.separator();
                ui.label("Search:");
                ui.add(
                    egui::TextEdit::singleline(&mut browser.search_text)
                        .desired_width(150.0)
                        .hint_text("name / map / mod"),
                );
            });

            ui.separator();

            // Sort header buttons
            ui.horizontal(|ui| {
                let sort_arrow = |col: ServerSortColumn| -> &'static str {
                    if browser.sort_by == col {
                        if browser.sort_ascending { " ▲" } else { " ▼" }
                    } else {
                        ""
                    }
                };
                if ui
                    .button(format!("Server Name{}", sort_arrow(ServerSortColumn::Name)))
                    .clicked()
                {
                    browser.set_sort(ServerSortColumn::Name);
                }
                if ui
                    .button(format!("Map{}", sort_arrow(ServerSortColumn::Map)))
                    .clicked()
                {
                    browser.set_sort(ServerSortColumn::Map);
                }
                if ui
                    .button(format!("Players{}", sort_arrow(ServerSortColumn::Players)))
                    .clicked()
                {
                    browser.set_sort(ServerSortColumn::Players);
                }
                if ui
                    .button(format!("Ping{}", sort_arrow(ServerSortColumn::Ping)))
                    .clicked()
                {
                    browser.set_sort(ServerSortColumn::Ping);
                }
            });

            ui.add_space(4.0);

            // Filtered & sorted server list table
            let rows: Vec<_> = browser.filtered_and_sorted().into_iter().cloned().collect();
            egui::ScrollArea::vertical()
                .max_height(380.0)
                .show(ui, |ui| {
                    if rows.is_empty() {
                        ui.add_space(16.0);
                        ui.label(
                            egui::RichText::new(
                                "No servers match the active filters. Try disabling filters or clicking Refresh.",
                            )
                            .color(egui_colors::TEXT_MUTED),
                        );
                        return;
                    }

                    egui::Grid::new("server_browser_grid")
                        .num_columns(7)
                        .striped(true)
                        .spacing([12.0, 6.0])
                        .show(ui, |ui| {
                            ui.label(egui::RichText::new("★").strong().color(egui_colors::ACCENT_GOLD));
                            ui.label(egui::RichText::new("SERVER").strong().color(egui_colors::TEXT_MUTED));
                            ui.label(egui::RichText::new("MAP").strong().color(egui_colors::TEXT_MUTED));
                            ui.label(egui::RichText::new("PLAYERS").strong().color(egui_colors::TEXT_MUTED));
                            ui.label(egui::RichText::new("PING").strong().color(egui_colors::TEXT_MUTED));
                            ui.label(egui::RichText::new("COMPATIBILITY").strong().color(egui_colors::TEXT_MUTED));
                            ui.label(egui::RichText::new("ACTION").strong().color(egui_colors::TEXT_MUTED));
                            ui.end_row();

                            for srv in &rows {
                                let is_fav = browser.is_favorite(srv.address);
                                if ui
                                    .button(egui::RichText::new(if is_fav { "★" } else { "☆" }).color(
                                        if is_fav {
                                            egui_colors::ACCENT_GOLD
                                        } else {
                                            egui_colors::TEXT_MUTED
                                        },
                                    ))
                                    .clicked()
                                {
                                    toggle_fav = Some(srv.address);
                                }

                                let name_resp = label_quake_colored(ui, &srv.hostname);
                                if name_resp.clicked() {
                                    browser.selected = Some(srv.address);
                                }

                                ui.label(egui::RichText::new(&srv.map_name).monospace());

                                let players_text = if srv.bot_players > 0 {
                                    format!(
                                        "{} (+{}b) / {}",
                                        srv.human_players, srv.bot_players, srv.max_players
                                    )
                                } else {
                                    format!("{} / {}", srv.human_players, srv.max_players)
                                };
                                ui.label(egui::RichText::new(players_text).monospace());

                                let ping_color = if srv.ping_ms < 60 {
                                    egui_colors::ACCENT_COMPATIBLE
                                } else if srv.ping_ms < 130 {
                                    egui_colors::ACCENT_GOLD
                                } else {
                                    egui_colors::ACCENT_CRIMSON
                                };
                                ui.label(
                                    egui::RichText::new(format!("{} ms", srv.ping_ms))
                                        .monospace()
                                        .color(ping_color),
                                );

                                match &srv.compatibility {
                                    ModCompatibility::Compatible => {
                                        ui.label(
                                            egui::RichText::new(format!("● Compatible ({})", srv.fs_game))
                                                .strong()
                                                .color(egui_colors::ACCENT_COMPATIBLE),
                                        )
                                        .on_hover_text(
                                            "Supported etmain / ET:Legacy Protocol 84 server.",
                                        );
                                    }
                                    ModCompatibility::Unsupported { mod_name, reason } => {
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "✖ Unsupported Mod ({mod_name})"
                                            ))
                                            .strong()
                                            .color(egui_colors::ACCENT_CRIMSON),
                                        )
                                        .on_hover_text(reason);
                                    }
                                }

                                let can_join = srv.compatibility.is_compatible();
                                let join_btn = ui.add_enabled(
                                    can_join,
                                    egui::Button::new("Join"),
                                );
                                if join_btn.clicked() {
                                    browser.selected = Some(srv.address);
                                    connect_target = Some(srv.address.to_string());
                                }
                                ui.end_row();
                            }
                        });
                });

            ui.separator();
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!(
                        "{} shown / {} total  •  {}",
                        rows.len(),
                        browser.servers.len(),
                        browser.status_message
                    ))
                    .size(12.0)
                    .color(egui_colors::TEXT_MUTED),
                );
            });
        });

    if let Some(addr) = toggle_fav {
        browser.toggle_favorite(addr);
    }
    if let Some(addr_str) = connect_target {
        browser.status_message = format!("Connecting to {addr_str}...");
        actions.write(ServerBrowserActionEvent::ConnectTo(addr_str));
    }
}

fn render_download_modal(
    ctx: &egui::Context,
    next_screen: &mut NextState<UiScreen>,
    download: &mut DownloadOverlayState,
    actions: &mut MessageWriter<ServerBrowserActionEvent>,
) {
    egui::Window::new("DOWNLOADING SERVER ASSETS")
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .default_size([480.0, 190.0])
        .show(ctx, |ui| {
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
            ui.add(
                egui::ProgressBar::new(frac)
                    .text(bar_text)
                    .fill(egui_colors::ACCENT_GOLD),
            );

            ui.add_space(6.0);
            let speed_str = format!("{}/s", format_bytes(download.speed_bytes_per_sec as u64));
            let eta_str = match download.eta_secs() {
                Some(secs) => format_eta(secs),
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
                if ui
                    .add(
                        egui::Button::new("Cancel Download")
                            .fill(egui_colors::ACCENT_CRIMSON),
                    )
                    .clicked()
                {
                    download.cancel_requested = true;
                    download.active = false;
                    actions.write(ServerBrowserActionEvent::CancelDownload);
                    next_screen.set(UiScreen::ServerBrowser);
                }
            });
        });
}

fn format_bytes(bytes: u64) -> String {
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

fn format_eta(secs: f64) -> String {
    let total = secs.ceil().max(0.0) as u64;
    let mins = total / 60;
    let rem = total % 60;
    if mins > 0 {
        format!("{mins}m {rem:02}s")
    } else {
        format!("{rem}s")
    }
}
