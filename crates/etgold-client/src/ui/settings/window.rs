//! Options window shell: category sidebar, tab switching and page dispatch.

use super::*;
use crate::input::pacing::FramePacer;

/// Whether this frame's Esc press closes Options: never while a remap is listening, nor on the
/// frame in which [`capture_keybind_remap_system`] (earlier, in `Update`) used that Esc to cancel
/// a remap. Consumes the cancel latch.
pub(super) fn escape_closes_options(draft: &mut SettingsDraft, escape_pressed: bool) -> bool {
    let consumed_by_remap = std::mem::take(&mut draft.remap_cancelled_by_escape);
    escape_pressed && !consumed_by_remap && !draft.is_listening_for_remap()
}

/// Renders the ET:Legacy-styled Options modal window (`GAME`, `VIEW / HUD`, `CONTROLS`, `SYSTEM`,
/// `IMPORT CONFIG`).
#[allow(clippy::too_many_arguments)]
pub fn render_settings_window_system(
    mut contexts: EguiContexts,
    mut overlays: ResMut<UiOverlays>,
    mut draft: ResMut<SettingsDraft>,
    mut cvars: ResMut<CvarStore>,
    mut input_settings: ResMut<InputSettings>,
    mut binds: ResMut<KeyBindTable>,
    mut hud: ResMut<HudViewModel>,
    mut preset_writer: MessageWriter<GraphicsPresetChangedEvent>,
    (mut video, pacer): (Option<ResMut<VideoState>>, Option<Res<FramePacer>>),
    telemetry: Option<Res<GamepadTelemetry>>,
    mut rumble_queue: Option<ResMut<ControllerRumbleQueue>>,
    visual_lab_diag: Option<Res<VisualLabDiagnostics>>,
    mut render_settings: Option<ResMut<RenderSettings>>,
    (time, screen, mut hud_layout, session, mut hd_textures, hardware_profile): (
        Res<Time>,
        Option<Res<State<UiScreen>>>,
        Option<ResMut<HudLayout>>,
        Option<Res<ClientGameSession>>,
        ResMut<HdTextures>,
        Option<Res<HardwareProfileState>>,
    ),
    monitors: Query<(
        Entity,
        &bevy::window::Monitor,
        Has<bevy::window::PrimaryMonitor>,
    )>,
    mut was_open: Local<bool>,
) {
    if !overlays.show_settings {
        *was_open = false;
        return;
    }

    // Sync every Options control from live CvarStore whenever Options opens (and on external
    // console/config changes) so stale defaults never overwrite saved cvars.
    if !*was_open {
        draft.sync_from_cvars(&cvars.0);
        input_settings.sync_from_cvars(&cvars.0);
        sync_hud_from_cvars(&mut hud, &cvars.0);
        draft.display = None;
        draft.refresh_audio_devices();
        draft.languages =
            crate::i18n::available_languages(session.as_deref().and_then(|s| s.vfs.as_deref()));
        *was_open = true;
    } else if cvars.is_changed() {
        draft.sync_from_cvars(&cvars.0);
        input_settings.sync_from_cvars(&cvars.0);
        sync_hud_from_cvars(&mut hud, &cvars.0);
    }

    draft.hud_editor_available = hud_layout.is_some()
        && screen
            .as_deref()
            .is_some_and(|s| *s.get() == UiScreen::InGame);
    if let Some(layout) = hud_layout.as_deref() {
        refresh_hud_profiles(&mut draft.hud_profiles, layout);
    }

    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };

    let viewport = ctx.content_rect().size();
    let win_w = (viewport.x - 24.0).min((viewport.x * 0.90).clamp(680.0, 920.0));
    let win_h = (viewport.y - 96.0).clamp(440.0, 640.0);
    let esc_pressed = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let mut close_requested = escape_closes_options(&mut draft, esc_pressed);

    et_modal_scrim(ctx, "etgold_options_scrim");

    // Always use a dark, high-contrast tactical panel backdrop so text never washes out
    // over the bright main-menu Wolfenstein emblem.
    let options_frame =
        et_ingame_frame().fill(egui::Color32::from_rgba_premultiplied(12, 15, 13, 242));

    egui::Window::new(tr("OPTIONS"))
        .id(egui::Id::new("etgold_options_window"))
        .title_bar(false)
        .frame(options_frame)
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .fixed_size(egui::vec2(win_w, win_h))
        .show(ctx, |ui| {
            let inner_w = ui.available_width().max(400.0);
            ui.set_min_width(inner_w);
            ui.set_max_width(inner_w);

            let active_section = OptionsSection::from_tab(draft.active_tab);
            let breadcrumb = if active_section.tabs().len() > 1 {
                format!(
                    "{}  >  {}",
                    tr(active_section.label()),
                    tr(draft.active_tab.label()).to_uppercase()
                )
            } else {
                tr(active_section.label())
            };
            et_titlebar(ui, &tr("OPTIONS"), |ui| {
                if et_close_x_button(ui).clicked() {
                    close_requested = true;
                }
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(&breadcrumb)
                        .monospace()
                        .size(11.0)
                        .strong()
                        .color(egui_colors::ET_TEXT_HOVER),
                );
            });
            ui.add_space(6.0);

            let footer_h = 34.0;
            let body_h = (ui.available_height() - footer_h).max(200.0);
            let sidebar_w = 200.0;
            let col_gap = 8.0;
            let content_w = (inner_w - sidebar_w - col_gap).max(260.0);
            let default_spacing_x = ui.spacing().item_spacing.x;

            ui.allocate_ui_with_layout(
                egui::vec2(inner_w, body_h),
                egui::Layout::left_to_right(egui::Align::Min),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    // Left 6-section sidebar with live search.
                    ui.allocate_ui_with_layout(
                        egui::vec2(sidebar_w, body_h),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.spacing_mut().item_spacing.x = default_spacing_x;
                            ui.set_min_width(sidebar_w);
                            ui.set_max_width(sidebar_w);
                            render_category_sidebar(ui, &mut draft, &cvars.0);
                        },
                    );
                    ui.add_space(col_gap);

                    // Right content area: optional inline section sub-tabs + scrollable page.
                    ui.allocate_ui_with_layout(
                        egui::vec2(content_w, body_h),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.spacing_mut().item_spacing.x = default_spacing_x;
                            ui.set_min_width(content_w);
                            ui.set_max_width(content_w);

                            let sub_tabs = OptionsSection::from_tab(draft.active_tab).tabs();
                            if sub_tabs.len() > 1 {
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    for &tab in sub_tabs {
                                        let active = draft.active_tab == tab;
                                        let resp = et_tab_button(
                                            ui,
                                            &tr(tab.label()).to_uppercase(),
                                            active,
                                            egui::vec2(106.0, 24.0),
                                        );
                                        if active {
                                            let r = resp.rect;
                                            ui.painter().line_segment(
                                                [
                                                    egui::pos2(r.left() + 1.0, r.bottom() - 1.5),
                                                    egui::pos2(r.right() - 1.0, r.bottom() - 1.5),
                                                ],
                                                egui::Stroke::new(2.0, egui_colors::ET_TEXT_HOVER),
                                            );
                                        }
                                        if resp.clicked() && !active {
                                            switch_tab(&mut draft, tab, &cvars.0);
                                        }
                                    }
                                });
                                ui.add_space(6.0);
                            }

                            egui::ScrollArea::vertical()
                                .id_salt("etgold_options_content_scroll")
                                .max_width(content_w)
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    let page_w = ui.available_width().min(content_w).max(200.0);
                                    ui.set_min_width(page_w);
                                    ui.set_max_width(page_w);
                                    let default_telemetry = GamepadTelemetry::default();
                                    let telemetry_ref =
                                        telemetry.as_deref().unwrap_or(&default_telemetry);
                                    let default_diag = VisualLabDiagnostics::default();
                                    let diag_ref =
                                        visual_lab_diag.as_deref().unwrap_or(&default_diag);
                                    let active_preset = render_settings
                                        .as_deref()
                                        .map_or(VisualPreset::EtGold, |s| s.preset);
                                    let cvar_gen_before = cvars.0.generation();
                                    render_active_settings_page(
                                        ui,
                                        &mut draft,
                                        &mut cvars.bypass_change_detection().0,
                                        &mut input_settings,
                                        &mut binds,
                                        &mut hud,
                                        &mut preset_writer,
                                        video.as_deref_mut(),
                                        pacer.as_ref().and_then(|p| p.refresh_millihertz),
                                        telemetry_ref,
                                        rumble_queue.as_deref_mut(),
                                        diag_ref,
                                        active_preset,
                                        hardware_profile.as_deref(),
                                        render_settings.as_mut(),
                                        time.elapsed_secs_f64(),
                                        &monitors,
                                    );
                                    if cvars.0.generation() != cvar_gen_before {
                                        cvars.set_changed();
                                    }
                                    if draft.active_tab == SettingsTab::Graphics {
                                        ui.add_space(6.0);
                                        let session = session.as_deref();
                                        let vfs = session.and_then(|s| s.vfs.as_deref());
                                        let home = vfs
                                            .map(|vfs| vfs.config().home_path.as_path())
                                            .filter(|path| !path.as_os_str().is_empty());
                                        let can_manage = screen.as_deref().is_some_and(|screen| {
                                            hd_textures::can_manage(*screen.get(), session)
                                        });
                                        hd_textures::render_options(
                                            ui,
                                            &mut hd_textures,
                                            home,
                                            vfs,
                                            can_manage,
                                        );
                                    }
                                });
                        },
                    );
                },
            );

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if et_cancel_button(ui, &tr("BACK"), egui::vec2(104.0, 24.0)).clicked() {
                    close_requested = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let close_hint = tr("Close");
                    crate::ui::input_hints::render_input_hint_row(
                        ui,
                        &[("ESCAPE", close_hint.as_str())],
                        10.5,
                    );
                    ui.add_space(10.0);
                    let footer_note = if draft.active_tab == SettingsTab::Display {
                        tr("Click APPLY for window/resolution changes")
                    } else {
                        tr("Changes save automatically")
                    };
                    ui.label(
                        egui::RichText::new(footer_note)
                            .size(11.0)
                            .color(egui_colors::TEXT_MUTED),
                    );
                });
            });
        });

    if std::mem::take(&mut draft.open_hud_editor)
        && draft.hud_editor_available
        && let Some(layout) = hud_layout.as_deref_mut()
    {
        // Same effect as the `edithud` console command; Options closes so the editor is usable.
        layout.editing = true;
        close_requested = true;
    }

    if close_requested {
        overlays.show_settings = false;
        draft.listening_for_command = None;
        draft.controller.cancel_listening();
        draft.search_query.clear();
        *was_open = false;
    }
}

pub(super) fn render_category_sidebar(
    ui: &mut egui::Ui,
    draft: &mut SettingsDraft,
    cvars: &CvarRegistry,
) {
    let active_section = OptionsSection::from_tab(draft.active_tab);
    et_box_frame(
        egui_colors::ET_SUBWINDOW_BG,
        egui_colors::ET_BORDER,
        egui::Margin::same(6),
    )
    .show(ui, |ui| {
        let full_w = ui.available_width().max(150.0);
        ui.add(
            egui::TextEdit::singleline(&mut draft.search_query)
                .desired_width(full_w)
                .hint_text(tr("Search settings...")),
        );
        ui.add_space(6.0);

        let searching = !draft.search_query.trim().is_empty();
        if searching {
            let query = draft.search_query.clone();
            let mut matched = 0usize;
            for tab in SettingsTab::ALL {
                if !tab.matches_search(&query) {
                    continue;
                }
                matched += 1;
                let active = draft.active_tab == tab;
                let resp = render_sidebar_item(
                    ui,
                    full_w,
                    &tr(tab.label()).to_uppercase(),
                    &tr(OptionsSection::from_tab(tab).label()),
                    active,
                );
                if resp.clicked() {
                    switch_tab(draft, tab, cvars);
                }
                ui.add_space(3.0);
            }
            if matched == 0 {
                ui.label(
                    egui::RichText::new(tr("No matching settings."))
                        .size(11.0)
                        .color(egui_colors::TEXT_MUTED),
                );
            }
        } else {
            for section in OptionsSection::ALL {
                let active = active_section == section;
                let resp = render_sidebar_item(
                    ui,
                    full_w,
                    &tr(section.label()),
                    &tr(section.subtitle()),
                    active,
                );
                if resp.clicked() && !active {
                    let target = section.tabs()[0];
                    switch_tab(draft, target, cvars);
                }
                ui.add_space(4.0);
            }
        }
    });
}

fn render_sidebar_item(
    ui: &mut egui::Ui,
    width: f32,
    title: &str,
    subtitle: &str,
    active: bool,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 38.0), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let hovered = resp.hovered();
        let fill = if active {
            if hovered {
                egui_colors::ET_OLIVE_ACTIVE_HOVER
            } else {
                egui_colors::ET_OLIVE_ACTIVE
            }
        } else if hovered {
            egui_colors::ET_TAB_HOVER
        } else {
            egui_colors::ET_TAB_BG
        };
        let stroke = if active || hovered {
            egui_colors::ET_BORDER_HOVER
        } else {
            egui_colors::ET_BUTTON_BORDER
        };
        let painter = ui.painter();
        painter.rect_filled(rect, egui::CornerRadius::ZERO, fill);
        painter.rect_stroke(
            rect,
            egui::CornerRadius::ZERO,
            egui::Stroke::new(1.0, stroke),
            egui::StrokeKind::Inside,
        );
        if active {
            painter.rect_filled(
                egui::Rect::from_min_max(rect.min, egui::pos2(rect.left() + 3.0, rect.bottom())),
                egui::CornerRadius::ZERO,
                egui_colors::ET_TEXT_HOVER,
            );
        }
        let title_col = if active || hovered {
            egui_colors::ET_TEXT_HOVER
        } else {
            egui_colors::ET_TEXT_BUTTON
        };
        painter.text(
            egui::pos2(rect.left() + 9.0, rect.top() + 7.0),
            egui::Align2::LEFT_TOP,
            title,
            egui::FontId::monospace(11.5),
            title_col,
        );
        painter.text(
            egui::pos2(rect.left() + 9.0, rect.top() + 22.0),
            egui::Align2::LEFT_TOP,
            subtitle,
            egui::FontId::proportional(9.5),
            egui_colors::TEXT_MUTED,
        );
    }
    crate::ui::theme::wire_ui_button_audio(ui, &resp, crate::audio::UiAudioCue::Select);
    resp
}

pub(super) fn switch_tab(draft: &mut SettingsDraft, tab: SettingsTab, cvars: &CvarRegistry) {
    draft.active_tab = tab;
    draft.listening_for_command = None;
    draft.controller.cancel_listening();
    if tab.category() == SettingsCategory::System {
        draft.last_system_tab = tab;
    } else if tab.category() == SettingsCategory::Controls {
        draft.last_controls_tab = tab;
    }
    if tab == SettingsTab::Display {
        draft.display = None;
    } else if tab == SettingsTab::Audio && draft.available_audio_devices.is_empty() {
        draft.refresh_audio_devices();
    }
    draft.sync_from_cvars(cvars);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_active_settings_page(
    ui: &mut egui::Ui,
    draft: &mut SettingsDraft,
    cvars: &mut CvarRegistry,
    input_settings: &mut InputSettings,
    binds: &mut KeyBindTable,
    hud: &mut HudViewModel,
    preset_writer: &mut MessageWriter<GraphicsPresetChangedEvent>,
    video: Option<&mut VideoState>,
    refresh_millihertz: Option<u32>,
    telemetry: &GamepadTelemetry,
    rumble_queue: Option<&mut ControllerRumbleQueue>,
    visual_lab_diag: &VisualLabDiagnostics,
    active_preset: VisualPreset,
    hardware_profile: Option<&HardwareProfileState>,
    render_settings: Option<&mut ResMut<'_, RenderSettings>>,
    now: f64,
    monitors: &Query<(
        Entity,
        &bevy::window::Monitor,
        Has<bevy::window::PrimaryMonitor>,
    )>,
) {
    match draft.active_tab {
        SettingsTab::Display => {
            let monitor_names = monitor_names(monitors);
            render_display_tab(
                ui,
                draft,
                cvars,
                video,
                now,
                &monitor_names,
                refresh_millihertz,
            );
        }
        SettingsTab::Game => render_game_tab(ui, draft, cvars),
        SettingsTab::Downloads => render_downloads_tab(ui, cvars),
        SettingsTab::Screenshots => render_screenshots_tab(ui, cvars),
        SettingsTab::Console => render_console_tab(ui, cvars),
        SettingsTab::Graphics => render_graphics_tab(
            ui,
            draft,
            cvars,
            preset_writer,
            hardware_profile,
            render_settings,
        ),
        SettingsTab::VisualLab => {
            visual_lab::render_visual_lab_tab(ui, cvars, visual_lab_diag, active_preset);
        }
        SettingsTab::Audio => render_audio_tab(ui, draft, cvars),
        SettingsTab::Controls => render_controls_tab(ui, draft, input_settings, binds, cvars),
        SettingsTab::Controller => controller_ui::render_controller_tab(
            ui,
            &mut draft.controller,
            input_settings,
            binds,
            cvars,
            telemetry,
            rumble_queue,
        ),
        SettingsTab::Hud => render_hud_tab(ui, draft, hud, cvars),
        SettingsTab::ConfigImport => {
            render_import_tab(ui, draft, cvars, binds, input_settings, hud);
        }
    }
}
