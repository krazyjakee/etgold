//! Main menu (`ui/main.menu`) and the pre-game Mods dialog.

use super::*;

/// Fallback MOTD line displayed before a master MOTD reply arrives.
pub(super) const DEFAULT_MOTD: &str = "No message of the day.";

/// One installed mod folder (`FS_GetModList`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModEntry {
    /// Game directory (`fs_game` value).
    pub dir: String,
    /// First line of its `description.txt` (48 bytes max), else the directory name.
    pub description: String,
}

/// Main Menu dialogs: the `ui/quit.menu` confirmation and the `ui/mods.menu` switcher.
#[derive(Resource, Debug, Default)]
pub struct PregameMenuState {
    /// Quit confirmation open.
    pub confirm_quit: bool,
    /// Mods window open.
    pub mods_open: bool,
    /// Installed mods (scanned when the window opens).
    pub mods: Vec<ModEntry>,
    /// Highlighted mod directory.
    pub selected_mod: Option<String>,
}

/// `FS_GetModList`: sub-directories of `fs_homepath` and `fs_basepath` (deduplicated, case
/// insensitive) holding at least one `.pk3`, excluding the base game and dot folders. The
/// description is read from `<dir>/description.txt` (home path first, 48 bytes).
#[must_use]
pub fn list_mods(base_path: Option<&Path>, home_path: Option<&Path>) -> Vec<ModEntry> {
    let roots: Vec<&Path> = [home_path, base_path].into_iter().flatten().collect();
    let mut names: Vec<String> = Vec::new();
    for root in &roots {
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        let mut found: Vec<String> = entries
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        found.sort();
        for name in found {
            if !names.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
                names.push(name);
            }
        }
    }
    let has_pk3 = |dir: &Path| {
        let dir_has_pk3 = |d: &Path| {
            std::fs::read_dir(d).is_ok_and(|entries| {
                entries.filter_map(Result::ok).any(|e| {
                    Path::new(&e.file_name())
                        .extension()
                        .is_some_and(|x| x.eq_ignore_ascii_case("pk3"))
                })
            })
        };
        dir_has_pk3(dir) || dir_has_pk3(&dir.join(etgold_vfs::DLCACHE_DIR))
    };
    names
        .into_iter()
        .filter(|n| {
            !n.starts_with('.') && !n.eq_ignore_ascii_case(crate::net_features::sysinfo::BASE_GAME)
        })
        .filter(|n| roots.iter().any(|r| has_pk3(&r.join(n))))
        .map(|dir| {
            let description = roots
                .iter()
                .find_map(|r| std::fs::read(r.join(&dir).join("description.txt")).ok())
                .map(|bytes| {
                    let text = etgold_vfs::decode_et_text(&bytes[..bytes.len().min(48)]);
                    text.lines().next().unwrap_or_default().trim().to_owned()
                })
                .filter(|d| !d.is_empty())
                .unwrap_or_else(|| dir.clone());
            ModEntry { dir, description }
        })
        .collect()
}

/// Returns the active profile label displayed under the Main Menu `WELCOME` header, if any.
///
/// Never displays the synthetic `"default"` fallback profile name: when `cl_profile` is unset
/// (such as while initial profile setup is pending) returns `None`, and if `cl_profile` is the
/// fallback `"default"` returns the active player `name` (default `"ETPlayer"`).
#[must_use]
pub fn main_menu_profile_label(cvars: &etgold_cvar::CvarRegistry) -> Option<String> {
    let active = cvars
        .get_str("cl_profile")
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    if active.eq_ignore_ascii_case(profile::FALLBACK_PROFILE) {
        return cvars
            .get_str("name")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
    }
    Some(active.to_owned())
}

impl PregameMenuState {
    /// Opens the Mods window, rescanning `fs_homepath` / `fs_basepath`.
    pub fn open_mods(&mut self, cvars: &etgold_cvar::CvarRegistry) {
        let path = |name: &str| {
            cvars
                .get_str(name)
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(PathBuf::from)
        };
        self.mods = list_mods(
            path("fs_basepath").as_deref(),
            path("fs_homepath").as_deref(),
        );
        self.selected_mod = None;
        self.mods_open = true;
        self.confirm_quit = false;
    }
}

/// `fs_game` value applied by the Mods window for `dir` (the base game resets to `etmain`).
#[must_use]
pub fn mod_fs_game(dir: Option<&str>) -> &str {
    dir.map(str::trim)
        .filter(|d| !d.is_empty())
        .unwrap_or(crate::net_features::sysinfo::BASE_GAME)
}

pub(super) fn mod_entry_layout_job(
    entry: &ModEntry,
    font_id: egui::FontId,
    default_color: egui::Color32,
) -> egui::text::LayoutJob {
    let plain_format = |color| egui::TextFormat {
        font_id: font_id.clone(),
        color,
        ..Default::default()
    };
    let clean_desc = strip_colors(&entry.description);
    let clean_trimmed = clean_desc.trim();
    if entry.description.eq_ignore_ascii_case(&entry.dir) || clean_trimmed.is_empty() {
        let mut job = egui::text::LayoutJob::default();
        job.append(&entry.dir, 0.0, plain_format(default_color));
        return job;
    }

    let mut job = quake_colored_layout_job(&entry.description, font_id.clone(), default_color);
    if !clean_trimmed.eq_ignore_ascii_case(&entry.dir) {
        job.append(
            &format!(" ({})", entry.dir),
            0.0,
            plain_format(default_color),
        );
    }
    job
}

/// Quit confirmation (`ui/quit.menu`) and Mods (`ui/mods.menu`) windows.
pub(super) fn render_pregame_dialogs(
    ctx: &egui::Context,
    pregame: &mut PregameMenuState,
    cvars: &mut etgold_cvar::CvarRegistry,
    app_exit: &mut MessageWriter<AppExit>,
) {
    if !pregame.confirm_quit && !pregame.mods_open {
        return;
    }
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        pregame.confirm_quit = false;
        pregame.mods_open = false;
        return;
    }
    if pregame.confirm_quit {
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
                        pregame.confirm_quit = false;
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
                        egui::RichText::new(tr(
                            "Your profile and settings are saved automatically.",
                        ))
                        .size(11.0)
                        .color(egui_colors::TEXT_MUTED),
                    );
                });
                ui.add_space(12.0);
                let btn_w = ((ui.available_width() - 8.0) * 0.5).clamp(100.0, 156.0);
                ui.horizontal(|ui| {
                    if et_cancel_button(ui, &tr("CANCEL"), egui::vec2(btn_w, 26.0)).clicked() {
                        pregame.confirm_quit = false;
                    }
                    if et_danger_button(ui, &tr("EXIT"), egui::vec2(btn_w, 26.0)).clicked() {
                        app_exit.write(AppExit::Success);
                        pregame.confirm_quit = false;
                    }
                });
            });
        return;
    }

    et_modal_scrim(ctx, "etgold_mods_menu_scrim");
    let current = cvars
        .get_str("fs_game")
        .map(str::trim)
        .filter(|g| !g.is_empty())
        .unwrap_or(crate::net_features::sysinfo::BASE_GAME)
        .to_owned();
    let mut load: Option<String> = None;
    egui::Window::new("etgold_mods_menu")
        .id(egui::Id::new("etgold_mods_menu"))
        .title_bar(false)
        .frame(et_ingame_frame())
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .fixed_size(egui::vec2(380.0, 316.0))
        .show(ctx, |ui| {
            et_titlebar(ui, &tr("MODS"), |ui| {
                if et_close_x_button(ui).clicked() {
                    pregame.mods_open = false;
                }
            });
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new(format!("{} {current}", tr("Current game:")))
                    .size(11.5)
                    .color(egui_colors::TEXT_MUTED),
            );
            ui.add_space(4.0);
            et_subwindow(ui, &tr("INSTALLED MODS"), |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("etgold_mods_list")
                    .max_height(186.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        let font_id = egui::TextStyle::Button.resolve(ui.style());
                        let base = crate::net_features::sysinfo::BASE_GAME;
                        let base_selected = pregame.selected_mod.is_none();
                        let base_color = if base_selected {
                            egui_colors::ET_TEXT_HOVER
                        } else {
                            egui_colors::ET_TEXT_BUTTON
                        };
                        let base_text = format!("Wolfenstein: Enemy Territory ({base})");
                        let base_label = egui::RichText::new(base_text)
                            .font(font_id.clone())
                            .color(base_color);
                        if ui.selectable_label(base_selected, base_label).clicked() {
                            pregame.selected_mod = None;
                        }
                        for m in &pregame.mods {
                            let selected = pregame.selected_mod.as_deref() == Some(m.dir.as_str());
                            let text_color = if selected {
                                egui_colors::ET_TEXT_HOVER
                            } else {
                                egui_colors::ET_TEXT_BUTTON
                            };
                            let label = mod_entry_layout_job(m, font_id.clone(), text_color);
                            if ui.selectable_label(selected, label).clicked() {
                                pregame.selected_mod = Some(m.dir.clone());
                            }
                        }
                        if pregame.mods.is_empty() {
                            ui.label(
                                egui::RichText::new(tr("No mods with .pk3 files found."))
                                    .size(11.0)
                                    .color(egui_colors::TEXT_MUTED),
                            );
                        }
                    });
            });
            ui.add_space(8.0);
            let btn_w = ((ui.available_width() - 8.0) * 0.5).clamp(90.0, 176.0);
            ui.horizontal(|ui| {
                if et_cancel_button(ui, &tr("CANCEL"), egui::vec2(btn_w, 26.0)).clicked() {
                    pregame.mods_open = false;
                }
                let target = mod_fs_game(pregame.selected_mod.as_deref()).to_owned();
                let can_load = !target.eq_ignore_ascii_case(&current);
                let resp = ui.add_enabled_ui(can_load, |ui| {
                    et_primary_button(ui, &tr("LOAD"), egui::vec2(btn_w, 26.0))
                });
                if resp.inner.clicked() {
                    load = Some(target);
                }
            });
        });
    if let Some(game) = load {
        // `fs_game` is `CVAR_INIT`: the config system remounts the VFS and re-executes the
        // game folder's `etconfig.cfg` (`FS_Restart`) when it changes.
        let _ = cvars.force_set("fs_game", &game);
        pregame.mods_open = false;
    }
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(super) fn render_main_menu(
    ctx: &egui::Context,
    cvars: &CvarStore,
    extras: &BrowserExtras,
    mut credits: Option<&mut CreditsUiState>,
    map_explorer: &mut MapExplorerState,
    pregame: &mut PregameMenuState,
    next_screen: &mut NextState<UiScreen>,
    overlays: &mut UiOverlays,
    browser_actions: &mut MessageWriter<ServerBrowserActionEvent>,
    console_cmds: &mut MessageWriter<crate::input::ConsoleCommandEvent>,
) {
    let profile_label = main_menu_profile_label(&cvars.0);
    let player_name = cvars
        .0
        .get_str("name")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("ETPlayer")
        .to_owned();
    let recent_server = extras.recent.first().cloned();

    egui::Window::new("etgold_main_menu")
        .id(egui::Id::new("etgold_main_menu"))
        .anchor(egui::Align2::LEFT_TOP, egui::vec2(20.0, 20.0))
        .collapsible(false)
        .resizable(false)
        .title_bar(false)
        .frame(et_menu_frame())
        .default_width(244.0)
        .min_width(244.0)
        .max_width(244.0)
        .show(ctx, |ui| {
            et_compact_titlebar(ui, &tr("WELCOME"), |_| {});
            ui.add_space(6.0);

            // Clickable player identity card (replaces separate PROFILE button in the stack).
            let card_w = ui.available_width().max(210.0);
            let card_frame = et_box_frame(
                egui::Color32::from_rgba_premultiplied(0, 0, 0, 74),
                egui_colors::ET_BORDER,
                egui::Margin::symmetric(8, 6),
            );
            let card_resp = card_frame
                .show(ui, |ui| {
                    ui.set_width((card_w - 18.0).max(160.0));
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.add(
                                egui::Label::new(quake_colored_layout_job(
                                    &player_name,
                                    egui::FontId::monospace(12.0),
                                    egui_colors::ET_TEXT_HOVER,
                                ))
                                .truncate(),
                            );
                            if let Some(prof) = profile_label.as_deref() {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(format!("Profile: {prof}"))
                                            .size(10.5)
                                            .color(egui_colors::TEXT_MUTED),
                                    )
                                    .truncate(),
                                );
                            }
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                egui::RichText::new(tr("PROFILE >"))
                                    .monospace()
                                    .size(10.0)
                                    .strong()
                                    .color(egui_colors::ET_TEXT_BUTTON),
                            );
                        });
                    });
                })
                .response
                .interact(egui::Sense::click())
                .on_hover_text(tr("Switch or manage player profiles"));
            if card_resp.hovered() {
                ui.painter().rect_stroke(
                    card_resp.rect,
                    egui::CornerRadius::ZERO,
                    egui::Stroke::new(1.0, egui_colors::ET_BORDER_HOVER),
                    egui::StrokeKind::Inside,
                );
            }
            crate::ui::theme::wire_ui_button_audio(
                ui,
                &card_resp,
                crate::audio::UiAudioCue::Select,
            );
            if card_resp.clicked() {
                console_cmds.write(crate::input::ConsoleCommandEvent("profiles".to_owned()));
            }

            // One-click Quick Rejoin strip for the most recently joined server.
            if let Some((addr, hostname)) = recent_server {
                ui.add_space(4.0);
                let display_name = if hostname.trim().is_empty() {
                    addr.to_string()
                } else {
                    hostname
                };
                let rejoin_resp = et_box_frame(
                    egui::Color32::from_rgba_premultiplied(0, 0, 0, 78),
                    egui_colors::ET_BORDER,
                    egui::Margin::symmetric(8, 5),
                )
                .show(ui, |ui| {
                    ui.set_width((card_w - 18.0).max(160.0));
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.label(
                        egui::RichText::new(tr("QUICK REJOIN"))
                            .monospace()
                            .size(9.5)
                            .strong()
                            .color(egui_colors::ACCENT_COMPATIBLE),
                    );
                    ui.add(
                        egui::Label::new(quake_colored_layout_job(
                            &display_name,
                            egui::FontId::monospace(11.0),
                            egui_colors::ET_TEXT_HOVER,
                        ))
                        .truncate(),
                    );
                    ui.label(
                        egui::RichText::new(addr.to_string())
                            .monospace()
                            .size(10.0)
                            .color(egui_colors::TEXT_MUTED),
                    );
                })
                .response
                .interact(egui::Sense::click())
                .on_hover_text(format!("Reconnect to {addr}"));
                let rr = rejoin_resp.rect;
                ui.painter().rect_filled(
                    egui::Rect::from_min_max(rr.min, egui::pos2(rr.left() + 2.5, rr.bottom())),
                    egui::CornerRadius::ZERO,
                    egui_colors::ACCENT_COMPATIBLE,
                );
                if rejoin_resp.hovered() {
                    ui.painter().rect_stroke(
                        rr,
                        egui::CornerRadius::ZERO,
                        egui::Stroke::new(1.0, egui_colors::ET_BORDER_HOVER),
                        egui::StrokeKind::Inside,
                    );
                }
                crate::ui::theme::wire_ui_button_audio(
                    ui,
                    &rejoin_resp,
                    crate::audio::UiAudioCue::Select,
                );
                if rejoin_resp.clicked() {
                    browser_actions.write(ServerBrowserActionEvent::ConnectTo(addr.to_string()));
                }
            }

            et_menu_divider(ui);

            // Primary CTA: PLAY ONLINE (W:ET sage-olive steel with crisp left bar).
            let play_resp = et_primary_button(ui, &tr("PLAY"), egui::vec2(card_w, 34.0));
            let pr = play_resp.rect;
            ui.painter().rect_filled(
                egui::Rect::from_min_max(pr.min, egui::pos2(pr.left() + 3.0, pr.bottom())),
                egui::CornerRadius::ZERO,
                egui_colors::ET_TEXT_HOVER,
            );
            if play_resp.clicked() {
                next_screen.set(UiScreen::ServerBrowser);
            }
            ui.add_space(4.0);

            let btn_size = egui::vec2(card_w, 27.0);
            if et_button(ui, &tr("HOST GAME"), btn_size).clicked() {
                map_explorer.open_host();
            }
            ui.add_space(4.0);
            if et_button(ui, &tr("EXPLORE MAP"), btn_size).clicked() {
                map_explorer.open_modal();
            }
            ui.add_space(4.0);
            if et_button(ui, &tr("REPLAYS"), btn_size).clicked() {
                console_cmds.write(crate::input::ConsoleCommandEvent("demobrowser".to_owned()));
            }
            ui.add_space(4.0);
            if et_button(ui, &tr("OPTIONS"), btn_size).clicked() {
                overlays.show_settings = true;
            }
            ui.add_space(4.0);
            if et_button(ui, &tr("MODS"), btn_size).clicked() {
                pregame.open_mods(&cvars.0);
            }
            ui.add_space(4.0);
            if et_button(ui, &tr("CREDITS"), btn_size).clicked()
                && let Some(credits) = credits.as_mut()
            {
                credits.show_credits = !credits.show_credits;
            }

            et_menu_divider(ui);

            if et_danger_button(ui, &tr("EXIT"), btn_size).clicked() {
                pregame.confirm_quit = true;
                pregame.mods_open = false;
            }
        });

    // Classic W:ET bottom-left crimson version stamp (`^1` look), clickable to view Changelog.
    egui::Area::new(egui::Id::new("etgold_version_label"))
        .anchor(egui::Align2::LEFT_BOTTOM, egui::vec2(16.0, -4.0))
        .interactable(true)
        .show(ctx, |ui| {
            let resp = ui
                .add(
                    egui::Label::new(
                        egui::RichText::new(format!("ETGold {}", env!("CARGO_PKG_VERSION")))
                            .size(12.0)
                            .strong()
                            .color(egui_colors::ACCENT_CRIMSON),
                    )
                    .sense(egui::Sense::click())
                    .extend(),
                )
                .on_hover_text(tr("View Changelog"));
            if resp.clicked()
                && let Some(credits) = credits.as_mut()
            {
                credits.show_changelog = !credits.show_changelog;
            }
        });
}
