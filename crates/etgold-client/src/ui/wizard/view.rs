//! First-launch wizard window and its steps (welcome, EULA, download, HD textures, profile &
//! controls).

use super::*;

/// Renders the polished, multi-step first-run onboarding wizard when [`UiScreen::FirstLaunchWizard`]
/// is active.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn render_first_launch_wizard_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    mut next_screen: ResMut<NextState<UiScreen>>,
    mut wizard: ResMut<WizardState>,
    mut hd_textures: ResMut<HdTextures>,
    mut cvars: ResMut<CvarStore>,
    mut confirmed_writer: MessageWriter<EtDataPathConfirmedEvent>,
    mut app_exit: MessageWriter<AppExit>,
    mut confirm_quit: Local<bool>,
    mut emblem_tex: Local<Option<egui::TextureHandle>>,
) {
    if *screen.get() != UiScreen::FirstLaunchWizard {
        return;
    }

    // Advance background download state every frame.
    wizard.poll_download();

    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    if wizard.downloader.is_some() {
        ctx.request_repaint_after(std::time::Duration::from_millis(80));
    }

    if wizard.identity.is_none() {
        wizard.identity = Some(WizardIdentity::from_cvars(&cvars.0));
    }
    let home_path = cvars
        .0
        .get_str("fs_homepath")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(default_etgold_home_path);
    let fs_game = cvars
        .0
        .get_str("fs_game")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_GAME)
        .to_owned();

    let viewport = ctx.content_rect();
    let win_w = (viewport.width() - 48.0).clamp(560.0, 740.0);
    let win_h = (viewport.height() - 48.0).clamp(440.0, 580.0);

    let mut finish_now = false;
    let mut start_download = false;
    let mut cancel_download = false;
    let mut use_detected: Option<PathBuf> = None;

    let emblem_id = brand::egui_emblem_texture(ctx, &mut emblem_tex).map(|t| t.id());

    // Closing the dialog must not also trigger the current step's Back shortcut.
    if (*confirm_quit || wizard.step == OnboardingStep::Welcome)
        && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
    {
        *confirm_quit = !*confirm_quit;
    }

    egui::Window::new(tr("ETGOLD FIRST-RUN SETUP"))
        .id(egui::Id::new("etgold_setup_wizard"))
        .enabled(!*confirm_quit)
        .title_bar(false)
        .frame(et_ingame_frame())
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .fixed_size([win_w, win_h])
        .show(ctx, |ui| {
            et_titlebar(ui, &tr("ETGOLD — FIRST-RUN SETUP"), |ui| {
                if et_danger_button(ui, &tr("EXIT"), egui::vec2(64.0, 20.0)).clicked() {
                    *confirm_quit = true;
                }
                ui.label(
                    egui::RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
                        .size(11.0)
                        .color(egui_colors::TEXT_MUTED),
                );
            });
            ui.add_space(8.0);

            // Branded header banner
            ui.horizontal(|ui| {
                if let Some(tex_id) = emblem_id {
                    ui.image((tex_id, egui::vec2(40.0, 40.0)));
                }
                brand::wordmark(ui);
            });
            ui.add_space(8.0);

            render_step_strip(ui, wizard.step);
            ui.add_space(10.0);

            match wizard.step {
                OnboardingStep::Welcome => {
                    render_welcome_step(ui, &mut wizard, &mut use_detected);
                }
                OnboardingStep::LicenseAgreement => {
                    render_eula_step(ui, &mut wizard, &mut start_download);
                }
                OnboardingStep::DownloadAssets => {
                    render_download_step(
                        ui,
                        &wizard,
                        &home_path,
                        &mut start_download,
                        &mut cancel_download,
                    );
                }
                OnboardingStep::HdTextures => {
                    render_hd_textures_step(ui, &mut wizard, &mut hd_textures, &home_path);
                }
                OnboardingStep::ProfileSetup => {
                    render_profile_step(ui, &mut wizard, &home_path, &mut finish_now);
                }
            }
        });

    if *confirm_quit {
        if crate::ui::quit::render_quit_confirmation(
            ctx,
            &mut confirm_quit,
            &tr("Any downloads in progress will stop."),
        ) {
            if let Some(downloader) = &wizard.downloader {
                downloader.cancel();
            }
            app_exit.write(AppExit::Success);
        }
        return;
    }

    if let Some(detected_base) = use_detected {
        wizard.resolved_base_path = Some(detected_base);
        wizard.step = OnboardingStep::HdTextures;
    }
    if cancel_download {
        wizard.cancel_download();
    }
    if start_download {
        wizard.begin_official_download(&home_path);
    }
    if finish_now {
        complete_onboarding(
            &wizard,
            &mut cvars.0,
            &home_path,
            &fs_game,
            &mut confirmed_writer,
            &mut next_screen,
        );
    }
}

pub(super) fn render_step_strip(ui: &mut egui::Ui, active: OnboardingStep) {
    const LABELS: [&str; 5] = [
        tr_noop("1. WELCOME"),
        tr_noop("2. LICENSE"),
        tr_noop("3. GAME ASSETS"),
        tr_noop("4. HD TEXTURES"),
        tr_noop("5. PROFILE & KEYS"),
    ];
    let cur = active.index();
    et_box_frame(
        egui_colors::ET_SUBWINDOW_BG,
        egui_colors::ET_BORDER,
        egui::Margin::symmetric(8, 4),
    )
    .show(ui, |ui| {
        ui.columns(LABELS.len(), |cols| {
            for (i, label) in LABELS.iter().enumerate() {
                let (prefix, fg, strong) = if i == cur {
                    ("▶ ", egui_colors::ACCENT_GOLD, true)
                } else if i < cur {
                    ("✔ ", egui_colors::ACCENT_COMPATIBLE, true)
                } else {
                    ("", egui_colors::TEXT_MUTED, false)
                };
                let mut text = egui::RichText::new(format!("{prefix}{}", tr(label)))
                    .size(11.0)
                    .color(fg);
                if strong {
                    text = text.strong();
                }
                cols[i].vertical_centered(|ui| {
                    ui.label(text);
                });
            }
        });
    });
}

pub(super) fn render_welcome_step(
    ui: &mut egui::Ui,
    wizard: &mut WizardState,
    use_detected: &mut Option<PathBuf>,
) {
    if let Some(valid) = wizard.first_valid_detected().cloned() {
        et_subwindow(ui, &tr("EXISTING INSTALLATION DETECTED"), |ui| {
            ui.label(
                egui::RichText::new(tr(
                    "ETGold uses the free official Wolfenstein: Enemy Territory 2.60b base game files (pak0.pk3, pak1.pk3, pak2.pk3).",
                ))
                .size(12.5)
                .color(egui_colors::TEXT_PARCHMENT),
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(tr("✔ VERIFIED"))
                        .strong()
                        .monospace()
                        .color(egui_colors::ACCENT_COMPATIBLE),
                );
                ui.label(
                    egui::RichText::new(valid.base_path.display().to_string())
                        .monospace()
                        .color(egui_colors::TEXT_PARCHMENT),
                );
            });
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(tr(
                    "All three required official archives are already present on this machine.",
                ))
                .size(12.0)
                .color(egui_colors::TEXT_MUTED),
            );
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if et_primary_button(
                    ui,
                    &tr("USE DETECTED INSTALLATION"),
                    egui::vec2(220.0, 28.0),
                )
                .clicked()
                {
                    *use_detected = Some(valid.base_path);
                }
                ui.add_space(8.0);
                if et_button(
                    ui,
                    &tr("DOWNLOAD FRESH COPY INSTEAD"),
                    egui::vec2(220.0, 28.0),
                )
                .clicked()
                {
                    wizard.step = OnboardingStep::LicenseAgreement;
                }
            });
        });
    } else {
        et_subwindow(ui, &tr("AUTOMATIC OFFICIAL ASSET SETUP"), |ui| {
            ui.label(
                egui::RichText::new(tr(
                    "ETGold uses the free official Wolfenstein: Enemy Territory 2.60b base game files (pak0.pk3, pak1.pk3, pak2.pk3).",
                ))
                .size(12.5)
                .color(egui_colors::TEXT_PARCHMENT),
            );
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new(tr(
                    "No existing installation was found on this system. Accept the id Software license agreement on the next step to download and verify (SHA-256) the official archives (~218 MB) into your user data folder.",
                ))
                .size(12.0)
                .color(egui_colors::TEXT_MUTED),
            );
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if et_primary_button(
                    ui,
                    &tr("CONTINUE TO LICENSE AGREEMENT"),
                    egui::vec2(250.0, 30.0),
                )
                .clicked()
                {
                    wizard.step = OnboardingStep::LicenseAgreement;
                }
            });
        });
    }
}

pub(super) fn render_eula_step(
    ui: &mut egui::Ui,
    wizard: &mut WizardState,
    start_download: &mut bool,
) {
    et_subwindow(
        ui,
        &tr("WOLFENSTEIN: ENEMY TERRITORY — LICENSE AGREEMENT (EULA)"),
        |ui| {
            ui.label(
                egui::RichText::new(tr(
                    "Please review and accept the official id Software Limited Use Software License Agreement before ETGold downloads the official game archives.",
                ))
                .size(12.0)
                .color(egui_colors::TEXT_MUTED),
            );
            ui.add_space(6.0);

            et_box_frame(
                egui_colors::BG_DARK,
                egui_colors::BORDER_GUNMETAL,
                egui::Margin::same(10),
            )
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("etgold_eula_scroll")
                    .max_height(210.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(OFFICIAL_WET_EULA_TEXT)
                                    .size(11.5)
                                    .color(egui_colors::TEXT_PARCHMENT),
                            )
                            .wrap(),
                        );
                    });
            });

            ui.add_space(10.0);
            ui.checkbox(
                &mut wizard.eula_checked,
                egui::RichText::new(tr(
                    "I have read and agree to the Wolfenstein: Enemy Territory End User License Agreement.",
                ))
                .size(12.5)
                .strong()
                .color(egui_colors::TEXT_PARCHMENT),
            );
        },
    );

    ui.add_space(10.0);
    ui.horizontal(|ui| {
        if et_cancel_button(ui, &tr("BACK"), egui::vec2(100.0, 28.0)).clicked()
            || ui.input(|i| i.key_pressed(egui::Key::Escape))
        {
            wizard.step = OnboardingStep::Welcome;
        }
        ui.add_space(10.0);
        if ui
            .add_enabled_ui(wizard.eula_checked, |ui| {
                et_primary_button(
                    ui,
                    &tr("ACCEPT & DOWNLOAD OFFICIAL FILES (~218 MB)"),
                    egui::vec2(330.0, 28.0),
                )
            })
            .inner
            .clicked()
        {
            *start_download = true;
        }
    });
}

pub(super) fn render_download_step(
    ui: &mut egui::Ui,
    wizard: &WizardState,
    home_path: &Path,
    start_download: &mut bool,
    cancel_download: &mut bool,
) {
    let specs = official_wet_pak_specs();
    et_subwindow(
        ui,
        &tr("DOWNLOADING & VERIFYING OFFICIAL GAME ARCHIVES"),
        |ui| {
            let dest_str = home_path.join("etmain").display().to_string();
            ui.label(
                egui::RichText::new(tr_fmt("Destination: %s", &[&dest_str]))
                    .size(11.5)
                    .monospace()
                    .color(egui_colors::TEXT_MUTED),
            );
            ui.add_space(8.0);

            if let Some(progress) = &wizard.download_progress {
                let stage_label = match progress.stage {
                    DownloadStage::Downloading => tr("Downloading"),
                    DownloadStage::Verifying => tr("Verifying SHA-256"),
                    DownloadStage::Installing => tr("Installing"),
                };
                let pct = (progress.overall_fraction() * 100.0).clamp(0.0, 100.0);
                ui.label(
                    egui::RichText::new(format!(
                        "{stage_label} {} ({}/{}) — {:.1}%",
                        progress.current_file,
                        progress.file_index + 1,
                        progress.file_count,
                        pct
                    ))
                    .size(13.0)
                    .strong()
                    .color(egui_colors::ACCENT_GOLD),
                );
                ui.add_space(6.0);

                et_progress_bar(
                    ui,
                    progress.overall_fraction(),
                    20.0,
                    format!(
                        "{} / {}",
                        format_bytes(progress.overall_bytes),
                        format_bytes(progress.overall_total)
                    ),
                );
                ui.add_space(6.0);

                let speed_txt = if progress.bytes_per_sec > 1.0 {
                    format!("{}/s", format_bytes(progress.bytes_per_sec as u64))
                } else {
                    "—".to_owned()
                };
                let eta_txt = progress
                    .eta_secs()
                    .map(format_eta)
                    .unwrap_or_else(|| tr("calculating…"));
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(tr_fmt("Speed: %s", &[&speed_txt]))
                            .size(12.0)
                            .monospace()
                            .color(egui_colors::TEXT_PARCHMENT),
                    );
                    ui.separator();
                    ui.label(
                        egui::RichText::new(tr_fmt("ETA: %s", &[&eta_txt]))
                            .size(12.0)
                            .monospace()
                            .color(egui_colors::TEXT_PARCHMENT),
                    );
                    ui.separator();
                    ui.label(
                        egui::RichText::new(tr("SHA-256 Verified"))
                            .size(11.5)
                            .color(egui_colors::ACCENT_COMPATIBLE),
                    );
                });
            } else if wizard.downloader.is_some() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        egui::RichText::new(tr(
                            "Connecting to official Wolfenstein: Enemy Territory mirror…",
                        ))
                        .size(13.0)
                        .color(egui_colors::TEXT_PARCHMENT),
                    );
                });
            }

            ui.add_space(10.0);

            // Per-file integrity checklist
            for spec in &specs {
                let done = wizard
                    .download_progress
                    .as_ref()
                    .is_some_and(|p| p.completed_files.iter().any(|f| f == &spec.filename));
                let active = wizard
                    .download_progress
                    .as_ref()
                    .is_some_and(|p| p.current_file == spec.filename && !done);
                let (icon, col) = if done {
                    ("✔", egui_colors::ACCENT_COMPATIBLE)
                } else if active {
                    ("▶", egui_colors::ACCENT_GOLD)
                } else {
                    ("○", egui_colors::TEXT_MUTED)
                };
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(icon).monospace().strong().color(col));
                    ui.label(
                        egui::RichText::new(format!(
                            "{}  ({})",
                            spec.filename,
                            format_bytes(spec.expected_bytes)
                        ))
                        .monospace()
                        .size(12.0)
                        .color(col),
                    );
                });
            }

            if let Some(err) = &wizard.download_error {
                ui.add_space(10.0);
                et_box_frame(
                    egui::Color32::from_rgba_unmultiplied(0xb8, 0x22, 0x1e, 38),
                    egui_colors::ACCENT_CRIMSON,
                    egui::Margin::same(8),
                )
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(err)
                            .size(12.0)
                            .color(egui_colors::TEXT_PARCHMENT),
                    );
                });
            }
        },
    );

    ui.add_space(10.0);
    ui.horizontal(|ui| {
        if wizard.downloader.is_some() {
            if et_cancel_button(ui, &tr("CANCEL DOWNLOAD"), egui::vec2(160.0, 28.0)).clicked() {
                *cancel_download = true;
            }
        } else {
            if et_cancel_button(ui, &tr("BACK"), egui::vec2(100.0, 28.0)).clicked()
                || ui.input(|i| i.key_pressed(egui::Key::Escape))
            {
                *cancel_download = true;
            }
            ui.add_space(8.0);
            if et_primary_button(ui, &tr("RETRY DOWNLOAD"), egui::vec2(180.0, 28.0)).clicked() {
                *start_download = true;
            }
        }
    });
}

pub(super) fn render_hd_textures_step(
    ui: &mut egui::Ui,
    wizard: &mut WizardState,
    pack: &mut HdTextures,
    home: &Path,
) {
    let status = hd_textures::pack_status(home);
    let has_download = hd_textures::has_configured_release();
    if !pack.is_busy()
        && let Some(want_enabled) = wizard.hd_textures_pending.take()
        && want_enabled == (status == PackStatus::Enabled)
    {
        wizard.step = OnboardingStep::ProfileSetup;
        return;
    }

    let can_install_or_toggle =
        has_download || matches!(status, PackStatus::Disabled | PackStatus::Enabled);

    et_subwindow(ui, &tr("HD TEXTURES (ENABLED BY DEFAULT)"), |ui| {
        hd_textures::render_pack_info(ui);
        if can_install_or_toggle {
            ui.add_enabled_ui(!pack.is_busy() || pack.is_cancelling(), |ui| {
                ui.checkbox(&mut wizard.skip_hd_textures, tr("Skip HD textures"));
            });
        } else {
            ui.label(tr(
                "Continue setup to finish creating your profile; you can install the pack later \
                 once hosted.",
            ));
        }
        ui.label(tr(
            "You can manage the pack later in Options → System → Graphics.",
        ));
        hd_textures::render_install_status(ui, pack);
    });

    ui.add_space(10.0);
    let can_continue = !pack.is_busy()
        || (pack.is_cancelling() && wizard.skip_hd_textures && status != PackStatus::Enabled);
    let mut go_back = !pack.is_busy() && ui.input(|i| i.key_pressed(egui::Key::Escape));
    let mut go_next = false;
    ui.horizontal(|ui| {
        if ui
            .add_enabled_ui(!pack.is_busy(), |ui| {
                et_cancel_button(ui, &tr("BACK"), egui::vec2(100.0, 28.0))
            })
            .inner
            .clicked()
        {
            go_back = true;
        }
        if can_continue {
            ui.add_space(10.0);
            if et_primary_button(ui, &tr("NEXT"), egui::vec2(120.0, 28.0)).clicked() {
                go_next = true;
            }
        }
    });
    if go_back {
        wizard.hd_textures_pending = None;
        wizard.step = OnboardingStep::Welcome;
        return;
    }
    if go_next {
        if !can_install_or_toggle {
            wizard.hd_textures_pending = None;
            wizard.step = OnboardingStep::ProfileSetup;
            return;
        }
        let want_enabled = !wizard.skip_hd_textures;
        match (want_enabled, status) {
            (true, PackStatus::Missing | PackStatus::Incomplete) => pack.start_install(home),
            (true, PackStatus::Disabled) => pack.request_edit(home, PackEdit::Enable),
            (false, PackStatus::Enabled) => pack.request_edit(home, PackEdit::Disable),
            _ => {
                wizard.hd_textures_pending = None;
                wizard.step = OnboardingStep::ProfileSetup;
                return;
            }
        }
        wizard.hd_textures_pending = Some(want_enabled);
    }
}

pub(super) fn render_profile_step(
    ui: &mut egui::Ui,
    wizard: &mut WizardState,
    home_path: &Path,
    finish_now: &mut bool,
) {
    if let Some(base) = &wizard.resolved_base_path {
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new(tr("✔ GAME ASSETS READY"))
                    .monospace()
                    .strong()
                    .color(egui_colors::ACCENT_COMPATIBLE),
            );
            ui.label(
                egui::RichText::new(base.display().to_string())
                    .size(11.5)
                    .monospace()
                    .color(egui_colors::TEXT_MUTED),
            );
        });
        ui.add_space(6.0);
    }

    if !wizard.etkey_candidates.is_empty() {
        et_subwindow(ui, &tr("PLAYER IDENTITY (ETKEY)"), |ui| {
            if wizard.offers_etkey_import_in(home_path) {
                ui.label(
                    egui::RichText::new(tr(
                        "Import your existing etkey to preserve your GUID (XP save, stats, admin levels) on servers.",
                    ))
                    .size(12.0)
                    .color(egui_colors::TEXT_MUTED),
                );
                let candidates = wizard.etkey_candidates.clone();
                for (i, cand) in candidates.iter().enumerate() {
                    let path_str = cand.path.display().to_string();
                    let label = tr_fmt("Import %s  (GUID %s)", &[&path_str, &cand.guid]);
                    ui.radio_value(&mut wizard.etkey_import, Some(i), label);
                }
                ui.radio_value(
                    &mut wizard.etkey_import,
                    None,
                    tr("Generate a new identity"),
                );
            } else {
                ui.label(
                    egui::RichText::new(tr("ETGold already has an etkey; it will be kept."))
                        .size(12.0)
                        .color(egui_colors::TEXT_MUTED),
                );
            }
        });
        ui.add_space(6.0);
    }

    if let Some(identity) = wizard.identity.as_mut() {
        et_subwindow(ui, &tr("PLAYER PROFILE & CONTROLS"), |ui| {
            render_identity_step(ui, identity);
        });
    }

    let valid_profile = wizard
        .identity
        .as_ref()
        .and_then(|id| profile::sanitize_profile_name(&id.profile_name))
        .is_some();

    ui.add_space(10.0);
    ui.horizontal(|ui| {
        if et_cancel_button(ui, &tr("BACK"), egui::vec2(100.0, 28.0)).clicked()
            || ui.input(|i| i.key_pressed(egui::Key::Escape))
        {
            wizard.step = OnboardingStep::HdTextures;
        }
        ui.add_space(10.0);
        if ui
            .add_enabled_ui(valid_profile && wizard.resolved_base_path.is_some(), |ui| {
                et_primary_button(ui, &tr("ENTER ETGOLD"), egui::vec2(220.0, 30.0))
            })
            .inner
            .clicked()
        {
            *finish_now = true;
        }
    });
}

/// The #85 first-launch step: profile, player name (with colour preview), mouse and controls.
pub(super) fn render_identity_step(ui: &mut egui::Ui, identity: &mut WizardIdentity) {
    egui::Grid::new("wizard_identity")
        .num_columns(2)
        .spacing([12.0, 6.0])
        .show(ui, |ui| {
            ui.label(tr("Profile:"));
            ui.add(
                egui::TextEdit::singleline(&mut identity.profile_name)
                    .desired_width(240.0)
                    .hint_text(tr("profile folder name")),
            );
            ui.end_row();
            ui.label(tr("Player name:"));
            ui.add(
                egui::TextEdit::singleline(&mut identity.player_name)
                    .desired_width(240.0)
                    .hint_text(tr("^1E^7T^4Player (Quake colour codes)")),
            );
            ui.end_row();
            ui.label(tr("Preview:"));
            monospace_quake_colored(ui, &identity.player_name, 16.0);
            ui.end_row();
            ui.label(tr("Mouse sensitivity:"));
            ui.add(
                egui::Slider::new(&mut identity.sensitivity, 0.05..=10.0)
                    .logarithmic(true)
                    .fixed_decimals(2)
                    .step_by(0.01)
                    .clamping(egui::SliderClamping::Never),
            );
            ui.end_row();
            ui.label("");
            ui.checkbox(&mut identity.invert_mouse, tr("Invert mouse"));
            ui.end_row();
            ui.label(tr("Controls:"));
            ui.horizontal(|ui| {
                for scheme in ControlScheme::ALL {
                    ui.radio_value(&mut identity.control_scheme, scheme, scheme.label());
                }
            });
            ui.end_row();
            ui.label("");
            ui.label(
                egui::RichText::new(identity.control_scheme.summary())
                    .size(11.5)
                    .color(egui_colors::TEXT_MUTED),
            );
            ui.end_row();
        });
    if profile::sanitize_profile_name(&identity.profile_name).is_none() {
        ui.label(
            egui::RichText::new(tr("Enter a profile name (letters, digits, _ - .)."))
                .size(12.0)
                .color(egui_colors::ACCENT_CRIMSON),
        );
    }
}
