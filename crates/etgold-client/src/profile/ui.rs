//! Profile egui windows: the crash safe-mode prompt and the `profiles` manager.

use std::path::PathBuf;

use bevy_egui::{EguiContexts, egui};

use super::*;
use crate::cmd::{CommandBuffer, LocalCommandEvent};
use crate::config::ConfigState;
use crate::i18n::{tr, tr_fmt};
use crate::input::KeyBindTable;
use crate::ui::CvarStore;
use crate::ui::theme::{
    egui_colors, et_box_frame, et_button, et_cancel_button, et_close_x_button, et_danger_button,
    et_ingame_frame, et_modal_scrim, et_primary_button, et_titlebar,
};

pub(super) fn open_profile_manager_system(
    mut local: MessageReader<LocalCommandEvent>,
    mut state: ResMut<ProfileManagerState>,
) {
    for ev in local.read() {
        if ev.name() == "profiles" {
            state.open = !state.open;
            state.status = None;
        }
    }
}

/// The ET:Legacy "crashed last time" dialog, shown before the configs run.
pub(super) fn render_crash_prompt_system(
    mut contexts: EguiContexts,
    mut config: ResMut<ConfigState>,
    mut crash_log: Local<Option<Option<PathBuf>>>,
) {
    let Some(profile) = config.crash_prompt().map(str::to_owned) else {
        return;
    };
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let crash_log = crash_log
        .get_or_insert_with(|| {
            config
                .profile()
                .and_then(|p| game_dir_of_profile(&p.dir))
                .and_then(crate::crash::latest_crash_log)
        })
        .clone();
    let mut answer = None;
    et_modal_scrim(ctx, "etgold_crash_prompt_scrim");
    egui::Window::new(tr("ETGOLD CRASHED LAST TIME"))
        .id(egui::Id::new("etgold_crash_prompt"))
        .title_bar(false)
        .frame(et_ingame_frame())
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .order(egui::Order::Foreground)
        .default_width(480.0)
        .show(ctx, |ui| {
            et_titlebar(ui, &tr("ETGOLD CRASHED LAST TIME"), |_| {});
            ui.add_space(8.0);
            ui.label(tr_fmt(
                "ETGold did not exit cleanly last time (profile \"%s\").\n\
                 Do you want to start with safe settings? Unsafe settings such as the video \
                 mode keep their default values and are written back to the profile.",
                &[profile.as_str()],
            ));
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(tr(
                    "If you run several clients at once, give each its own fs_homepath.",
                ))
                .size(12.0)
                .color(egui_colors::TEXT_MUTED),
            );
            if let Some(log) = &crash_log {
                ui.add_space(6.0);
                ui.label(tr("A crash report was saved to:"));
                ui.horizontal_wrapped(|ui| {
                    ui.monospace(log.display().to_string());
                    if let Some(dir) = log.parent()
                        && et_button(ui, &tr("OPEN FOLDER"), egui::vec2(100.0, 22.0)).clicked()
                        && let Err(err) = crate::diagnostics::open_external(&dir.to_string_lossy())
                    {
                        tracing::warn!("couldn't open {}: {err}", dir.display());
                    }
                });
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if et_primary_button(ui, &tr("USE SAFE SETTINGS"), egui::vec2(160.0, 24.0))
                    .clicked()
                {
                    answer = Some(true);
                }
                if et_cancel_button(ui, &tr("KEEP MY SETTINGS"), egui::vec2(150.0, 24.0)).clicked()
                {
                    answer = Some(false);
                }
            });
        });
    if let Some(safe) = answer {
        config.answer_crash_prompt(safe);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_profile_manager_system(
    mut contexts: EguiContexts,
    mut state: ResMut<ProfileManagerState>,
    mut cvars: ResMut<CvarStore>,
    mut config: Option<ResMut<ConfigState>>,
    mut binds: Option<ResMut<KeyBindTable>>,
    mut buffer: Option<ResMut<CommandBuffer>>,
) {
    if !state.open {
        return;
    }
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let Some(game_dir) = home_game_dir(&cvars.0) else {
        state.open = false;
        return;
    };
    let active = active_profile(&cvars.0);
    let default = read_default_profile(&game_dir);
    let profiles = list_profiles(&game_dir);
    let mut open = state.open && !ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let mut action: Option<&'static str> = None;
    let viewport = ctx.content_rect().size();
    let win_w = (viewport.x - 24.0).clamp(360.0, 460.0);
    let win_h = (viewport.y - 80.0).clamp(280.0, 360.0);

    et_modal_scrim(ctx, "etgold_profile_manager_scrim");
    egui::Window::new(tr("PROFILES"))
        .id(egui::Id::new("etgold_profile_manager"))
        .title_bar(false)
        .frame(et_ingame_frame())
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .default_size([win_w, win_h])
        .max_size([win_w, win_h])
        .show(ctx, |ui| {
            et_titlebar(ui, &tr("PROFILES"), |ui| {
                if et_close_x_button(ui).clicked() {
                    open = false;
                }
            });
            ui.add_space(6.0);
            egui::ScrollArea::vertical()
                .max_height((win_h - 178.0).max(110.0))
                .show(ui, |ui| {
                    if profiles.is_empty() {
                        ui.label(
                            egui::RichText::new(tr(
                                "No profiles found. Enter a name below and click CREATE.",
                            ))
                            .size(11.5)
                            .color(egui_colors::TEXT_MUTED),
                        );
                    }
                    for name in &profiles {
                        let is_active = active
                            .as_deref()
                            .is_some_and(|a| a.eq_ignore_ascii_case(name));
                        let mut label = name.clone();
                        if is_active {
                            label.push_str("  ");
                            label.push_str(&tr("(active)"));
                        }
                        if default
                            .as_deref()
                            .is_some_and(|d| d.eq_ignore_ascii_case(name))
                        {
                            label.push_str("  ");
                            label.push_str(&tr("(default)"));
                        }
                        let selected = state.selected.as_deref() == Some(name.as_str());
                        let resp = ui.selectable_label(selected, label);
                        if resp.clicked() {
                            state.selected = Some(name.clone());
                            state.name_input.clone_from(name);
                            state.confirm_delete = None;
                        }
                        if resp.double_clicked() && !is_active {
                            state.selected = Some(name.clone());
                            state.name_input.clone_from(name);
                            state.confirm_delete = None;
                            action = Some("load");
                        }
                    }
                });
            ui.separator();
            ui.horizontal(|ui| {
                ui.label(tr("Name:"));
                ui.add(
                    egui::TextEdit::singleline(&mut state.name_input)
                        .desired_width(ui.available_width().max(180.0)),
                );
            });
            ui.add_space(6.0);
            let has_sel = state.selected.is_some();
            let sel_is_active = state
                .selected
                .as_deref()
                .zip(active.as_deref())
                .is_some_and(|(s, a)| s.eq_ignore_ascii_case(a));
            let can_delete = has_sel && !(sel_is_active && profiles.len() <= 1);
            let gap = 4.0;
            let bw = ((ui.available_width() - 4.0 * gap) / 5.0).max(66.0);
            let btn = egui::vec2(bw, 24.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                let can_load = has_sel && !sel_is_active;
                if ui
                    .add_enabled_ui(can_load, |ui| et_primary_button(ui, &tr("LOAD"), btn))
                    .inner
                    .clicked()
                {
                    state.confirm_delete = None;
                    action = Some("load");
                }
                if et_button(ui, &tr("CREATE"), btn).clicked() {
                    state.confirm_delete = None;
                    action = Some("create");
                }
                if ui
                    .add_enabled_ui(has_sel, |ui| et_button(ui, &tr("RENAME"), btn))
                    .inner
                    .clicked()
                {
                    state.confirm_delete = None;
                    action = Some("rename");
                }
                let del_resp = ui
                    .add_enabled_ui(can_delete, |ui| et_danger_button(ui, &tr("DELETE"), btn))
                    .inner;
                if !can_delete && sel_is_active && profiles.len() <= 1 {
                    let _ = del_resp.on_disabled_hover_text(tr("Cannot delete the only profile."));
                } else if del_resp.clicked() {
                    let selected = state.selected.clone();
                    state.confirm_delete = selected;
                }
                if ui
                    .add_enabled_ui(has_sel, |ui| et_button(ui, &tr("DEFAULT"), btn))
                    .inner
                    .clicked()
                {
                    state.confirm_delete = None;
                    action = Some("default");
                }
            });
            if let Some(pending) = state.confirm_delete.clone() {
                ui.add_space(6.0);
                et_box_frame(
                    egui_colors::ET_BUTTON_DANGER,
                    egui_colors::ET_BORDER_DANGER,
                    egui::Margin::symmetric(8, 5),
                )
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(tr_fmt(
                                "Delete \"%s\" permanently?",
                                &[pending.as_str()],
                            ))
                            .size(11.5)
                            .color(egui_colors::ET_TEXT_HOVER),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if et_danger_button(ui, &tr("YES"), egui::vec2(54.0, 22.0)).clicked() {
                                state.selected = Some(pending.clone());
                                state.confirm_delete = None;
                                action = Some("delete");
                            }
                            if et_cancel_button(ui, &tr("NO"), egui::vec2(54.0, 22.0)).clicked() {
                                state.confirm_delete = None;
                            }
                        });
                    });
                });
            }
            if let Some((text, error)) = &state.status {
                ui.add_space(6.0);
                let color = if *error {
                    egui_colors::ACCENT_CRIMSON
                } else {
                    egui_colors::TEXT_MUTED
                };
                ui.label(egui::RichText::new(text).color(color));
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if et_cancel_button(ui, &tr("CLOSE"), egui::vec2(96.0, 24.0)).clicked() {
                    open = false;
                }
            });
        });
    if !open {
        state.confirm_delete = None;
    }
    state.open = open;

    let Some(action) = action else {
        return;
    };
    let selected = state.selected.clone().unwrap_or_default();
    let input = state.name_input.clone();
    let result = match action {
        "load" => {
            if let Some(cfg) = config.as_deref_mut() {
                let mut fallback_binds;
                let binds_ref = match binds.as_deref_mut() {
                    Some(b) => b,
                    None => {
                        fallback_binds = KeyBindTable::default_et();
                        &mut fallback_binds
                    }
                };
                let mut fallback_buffer;
                let buffer_ref = match buffer.as_deref_mut() {
                    Some(b) => b,
                    None => {
                        fallback_buffer = CommandBuffer::new();
                        &mut fallback_buffer
                    }
                };
                cfg.switch_profile(&selected, &mut cvars.0, binds_ref, buffer_ref)
                    .map(|n| tr_fmt("Switched to profile \"%s\".", &[n.as_str()]))
                    .map_err(|err| err.to_string())
            } else {
                Err(ProfileError::NotFound(selected).to_string())
            }
        }
        "create" => create_profile(&game_dir, &input)
            .map(|n| {
                state.selected = Some(n.clone());
                state.name_input.clone_from(&n);
                tr_fmt(
                    "Created profile \"%s\". Click LOAD to switch to it.",
                    &[n.as_str()],
                )
            })
            .map_err(|err| err.to_string()),
        "rename" => {
            let res = if let Some(cfg) = config.as_deref_mut() {
                let fallback_binds;
                let binds_ref = match binds.as_deref() {
                    Some(b) => b,
                    None => {
                        fallback_binds = KeyBindTable::default_et();
                        &fallback_binds
                    }
                };
                cfg.rename_profile(&selected, &input, &mut cvars.0, binds_ref)
            } else {
                rename_profile(&game_dir, &selected, &input, active.as_deref())
            };
            res.map(|n| {
                state.selected = Some(n.clone());
                state.name_input.clone_from(&n);
                tr_fmt(
                    "Renamed \"%s\" to \"%s\".",
                    &[selected.as_str(), n.as_str()],
                )
            })
            .map_err(|err| err.to_string())
        }
        "delete" => {
            if let Some(cfg) = config.as_deref_mut() {
                let mut fallback_binds;
                let binds_ref = match binds.as_deref_mut() {
                    Some(b) => b,
                    None => {
                        fallback_binds = KeyBindTable::default_et();
                        &mut fallback_binds
                    }
                };
                let mut fallback_buffer;
                let buffer_ref = match buffer.as_deref_mut() {
                    Some(b) => b,
                    None => {
                        fallback_buffer = CommandBuffer::new();
                        &mut fallback_buffer
                    }
                };
                cfg.delete_profile(&selected, &mut cvars.0, binds_ref, buffer_ref)
                    .map(|(deleted, switched)| match switched {
                        Some(next) => {
                            state.selected = Some(next.clone());
                            state.name_input.clone_from(&next);
                            tr_fmt(
                                "Deleted \"%s\" and switched to \"%s\".",
                                &[deleted.as_str(), next.as_str()],
                            )
                        }
                        None => {
                            state.selected = None;
                            tr_fmt("Deleted profile \"%s\".", &[deleted.as_str()])
                        }
                    })
                    .map_err(|err| match err {
                        ProfileError::Active { name, .. } => tr_fmt(
                            "Create another profile before deleting the last active profile \
                             \"%s\".",
                            &[name.as_str()],
                        ),
                        other => other.to_string(),
                    })
            } else {
                delete_profile(&game_dir, &selected, active.as_deref())
                    .map(|n| {
                        state.selected = None;
                        tr_fmt("Deleted profile \"%s\".", &[n.as_str()])
                    })
                    .map_err(|err| err.to_string())
            }
        }
        _ => write_default_profile(&game_dir, &selected)
            .map_err(|err| ProfileError::from(err).to_string())
            .map(|()| {
                let _ = cvars.0.force_set("cl_defaultProfile", &selected);
                tr_fmt("\"%s\" set as default profile.", &[selected.as_str()])
            }),
    };
    state.status = Some(match result {
        Ok(text) => (text, false),
        Err(err) => (err, true),
    });
}
