//! `etconfig.cfg` importer: safe cvar/bind filtering, nested `exec`/`vstr` expansion and the
//! Import Config page.

use super::*;

/// Summary returned by [`import_etconfig_cfg`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EtConfigImportReport {
    /// Number of compatible cvars imported into [`CvarRegistry`].
    pub imported_cvars: usize,
    /// Number of keybinds imported into [`KeyBindTable`].
    pub imported_binds: usize,
    /// Number of unbind operations applied.
    pub unbinds_applied: usize,
    /// Legacy or unsafe cvars intentionally skipped (e.g. OpenGL / PunkBuster).
    pub skipped_cvars: Vec<String>,
    /// Unrecognized key names encountered in `bind` statements.
    pub skipped_keys: Vec<String>,
    /// `exec` includes that were followed and imported.
    pub followed_execs: Vec<String>,
    /// `exec` includes that could not be followed (pasted text, missing file, cycle, depth).
    pub skipped_execs: Vec<String>,
}

/// Deepest chain of `exec` includes followed while importing a config.
pub const MAX_IMPORT_EXEC_DEPTH: usize = 8;

/// Safely imports compatible cvars and keybindings from a Wolfenstein: Enemy Territory
/// `etconfig.cfg` file into [`CvarRegistry`] and [`KeyBindTable`].
///
/// Legacy OpenGL driver, PunkBuster, filesystem / network / password and platform-specific
/// cvars are skipped so importing a 20-year-old config never breaks Bevy rendering or security
/// settings. `exec` includes cannot be resolved without a folder and are listed in
/// [`EtConfigImportReport::skipped_execs`]; see [`import_etconfig_cfg_with`].
pub fn import_etconfig_cfg(
    cfg_text: &str,
    cvars: &mut CvarRegistry,
    binds: &mut KeyBindTable,
) -> EtConfigImportReport {
    import_etconfig_cfg_with(cfg_text, cvars, binds, &mut |_| None)
}

/// [`import_etconfig_cfg`], following `exec <file>` includes in file order through `resolve`
/// (`.cfg` is appended like `exec`). Cycles, includes deeper than [`MAX_IMPORT_EXEC_DEPTH`] and
/// files `resolve` cannot read are reported in [`EtConfigImportReport::skipped_execs`].
///
/// - Registered ETGold cvars import unless `ROM` / `INIT` / `CHEAT` / `TEMP` or denylisted;
///   unregistered ones import when they are known client prefixes or `vstr` scripts that a
///   bind or another script references (`seta fov_toggle "vstr fov1"`).
/// - `set` / `seta` / `sets` / `setu` / `setl` keep their own flag semantics.
pub fn import_etconfig_cfg_with(
    cfg_text: &str,
    cvars: &mut CvarRegistry,
    binds: &mut KeyBindTable,
    resolve: &mut dyn FnMut(&str) -> Option<String>,
) -> EtConfigImportReport {
    let mut report = EtConfigImportReport::default();
    let mut commands = Vec::new();
    expand_import_execs(
        cfg_text,
        &mut Vec::new(),
        resolve,
        &mut commands,
        &mut report,
    );
    let mut scripts = std::collections::BTreeSet::new();
    for cmd in &commands {
        collect_vstr_targets(cmd, 0, &mut scripts);
    }

    for cmd in commands {
        let (name, value, kind) = match cmd {
            ConfigCommand::Set { name, value } => (name, value, None),
            ConfigCommand::SetA { name, value } => (name, value, Some(CvarFlags::ARCHIVE)),
            ConfigCommand::SetS { name, value } => (name, value, Some(CvarFlags::SERVERINFO)),
            ConfigCommand::SetU { name, value } => (name, value, Some(CvarFlags::USERINFO)),
            ConfigCommand::SetL { name, value } => (name, value, Some(CvarFlags::LATCH)),
            ConfigCommand::Bind { key, command } => {
                if binds.bind_name(&key, command) {
                    report.imported_binds += 1;
                } else {
                    report.skipped_keys.push(key);
                }
                continue;
            }
            ConfigCommand::Unbind { key } => {
                if binds.unbind_name(&key).is_some() {
                    report.unbinds_applied += 1;
                }
                continue;
            }
            ConfigCommand::UnbindAll => {
                binds.unbind_all();
                report.unbinds_applied += 1;
                continue;
            }
            // `exec` was expanded above; running scripts or engine commands is not an import.
            ConfigCommand::Vstr { .. }
            | ConfigCommand::Exec { .. }
            | ConfigCommand::Generic { .. } => continue,
        };
        if !is_safe_import_cvar(&name, cvars, &scripts) {
            report.skipped_cvars.push(name);
            continue;
        }
        let result = match kind {
            None => cvars.set(&name, &value).map(|_| ()),
            Some(CvarFlags::LATCH) => cvars.set_latched(&name, &value).map(|_| ()),
            Some(flags) => cvars.set_with_flags(&name, &value, flags).map(|_| ()),
        };
        if result.is_ok() {
            report.imported_cvars += 1;
        } else {
            report.skipped_cvars.push(name);
        }
    }

    report
}

/// Parses `text`, inlining `exec` includes (`Cbuf_InsertText` order) through `resolve`.
pub(super) fn expand_import_execs(
    text: &str,
    stack: &mut Vec<String>,
    resolve: &mut dyn FnMut(&str) -> Option<String>,
    out: &mut Vec<ConfigCommand>,
    report: &mut EtConfigImportReport,
) {
    for cmd in parse_cfg(text) {
        let ConfigCommand::Exec { filename } = cmd else {
            out.push(cmd);
            continue;
        };
        let file = crate::cmd::default_extension(&filename, ".cfg");
        let cyclic = stack.iter().any(|f| f.eq_ignore_ascii_case(&file));
        let included = (!cyclic && stack.len() < MAX_IMPORT_EXEC_DEPTH)
            .then(|| resolve(&file))
            .flatten();
        let Some(included) = included else {
            report.skipped_execs.push(file);
            continue;
        };
        report.followed_execs.push(file.clone());
        stack.push(file);
        expand_import_execs(&included, stack, resolve, out, report);
        stack.pop();
    }
}

/// Lowercased cvar names run as scripts by `cmd`: `vstr x`, `+vstr down up`, recursively
/// through bind commands and cvar values (bounded by [`etgold_cvar::MAX_VSTR_DEPTH`]).
pub(super) fn collect_vstr_targets(
    cmd: &ConfigCommand,
    depth: usize,
    out: &mut std::collections::BTreeSet<String>,
) {
    if depth > etgold_cvar::MAX_VSTR_DEPTH {
        return;
    }
    let script = match cmd {
        ConfigCommand::Vstr { name } => {
            out.insert(name.to_ascii_lowercase());
            return;
        }
        ConfigCommand::Generic { name, args } if name.eq_ignore_ascii_case("+vstr") => {
            out.extend(args.iter().take(2).map(|a| a.to_ascii_lowercase()));
            return;
        }
        ConfigCommand::Set { value, .. }
        | ConfigCommand::SetA { value, .. }
        | ConfigCommand::SetS { value, .. }
        | ConfigCommand::SetU { value, .. }
        | ConfigCommand::SetL { value, .. } => value,
        ConfigCommand::Bind { command, .. } => command,
        _ => return,
    };
    for nested in parse_cfg(script) {
        collect_vstr_targets(&nested, depth + 1, out);
    }
}

/// Reads `exec` includes of the config at `cfg_path`: its own folder first, then the game
/// folder when it lives in `<fs_game>/profiles/<name>/` (`exec` paths are game-relative).
pub fn import_exec_resolver(cfg_path: &std::path::Path) -> impl FnMut(&str) -> Option<String> {
    let mut dirs = Vec::new();
    if let Some(dir) = cfg_path.parent() {
        dirs.push(dir.to_path_buf());
        if let Some(profiles) = dir.parent()
            && profiles
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("profiles"))
            && let Some(game) = profiles.parent()
        {
            dirs.push(game.to_path_buf());
        }
    }
    move |file: &str| {
        etgold_vfs::normalize_vfs_path(file).ok()?;
        let rel = file.replace('\\', "/");
        dirs.iter().find_map(|dir| {
            std::fs::read(dir.join(&rel))
                .ok()
                .map(etgold_vfs::decode_et_text_owned)
        })
    }
}

pub(super) fn is_safe_import_cvar(
    name: &str,
    cvars: &CvarRegistry,
    scripts: &std::collections::BTreeSet<String>,
) -> bool {
    let lower = name.to_ascii_lowercase();

    // Explicitly block obsolete OpenGL, PunkBuster, OS driver, filesystem, network, secret and
    // session-only cvars.
    const BLOCKED_PREFIXES: &[&str] = &[
        "pb_",
        "cl_punkbuster",
        "r_gl",
        "r_ext_",
        "r_nv_",
        "r_ati_",
        "r_autoconfig",
        "vid_",
        "in_dgamouse",
        "in_mouse",
        "fs_",
        "net_",
        "sv_",
        "password",
        "rcon",
        "g_password",
        "cl_guid",
        "cl_profile",
        "cl_defaultprofile",
        "auth_",
        "com_hunkmegs",
        "com_soundmegs",
        "com_zonemegs",
        "com_crashed",
        "com_ignorecrash",
        "com_pid",
        "com_update",
        "cl_avi",
        "cl_mirror",
    ];
    if BLOCKED_PREFIXES.iter().any(|p| lower.starts_with(p)) {
        return false;
    }

    if let Some(cvar) = cvars.get(name)
        && !cvar.flags().contains(CvarFlags::USER_CREATED)
    {
        // A live ETGold cvar: import unless it is not the player's to set. `PROTECTED` cvars
        // (update feed, ffmpeg pipe options, mirror URLs) steer code paths that must never be
        // taken over by an imported config.
        return !cvar.flags().intersects(
            CvarFlags::ROM
                | CvarFlags::INIT
                | CvarFlags::CHEAT
                | CvarFlags::TEMP
                | CvarFlags::PROTECTED,
        );
    }
    // User `vstr` scripts the imported binds / scripts call.
    if scripts.contains(&lower) {
        return true;
    }

    // Allow classic gameplay, player identity, mouse, HUD, audio, network, and ETGold cvars.
    const ALLOWED_PREFIXES: &[&str] = &[
        "cg_",
        "cl_",
        "con_",
        "ui_",
        "m_",
        "s_",
        "sensitivity",
        "name",
        "rate",
        "snaps",
        "in_raw",
        "in_joy",
        "in_physicalkeys",
        "j_",
        "b_",
        "pmove_",
        "com_maxfps",
        "r_maxfps",
        "com_motd",
        "demo_",
        "r_visualpreset",
        "r_shadowquality",
        "r_ssao",
        "r_bloom",
        "r_antialiasing",
        "r_waterquality",
        "r_particlequality",
        "r_mode",
        "r_customwidth",
        "r_customheight",
        "r_fullscreen",
        "r_noborder",
        "r_centerwindow",
        "r_windowlocation",
        "r_scale",
        "r_swapinterval",
        "r_gamma",
        "r_intensity",
        "r_exp",
        "r_screenshot",
        "r_picmip",
        "r_mapoverbrightbits",
        "r_overbrightbits",
        "r_textureanisotropy",
        "r_flares",
        "r_dynamiclight",
    ];
    ALLOWED_PREFIXES.iter().any(|p| lower.starts_with(p))
}

pub(super) fn render_import_tab(
    ui: &mut egui::Ui,
    draft: &mut SettingsDraft,
    cvars: &mut CvarRegistry,
    binds: &mut KeyBindTable,
    input: &mut InputSettings,
    hud: &mut HudViewModel,
) {
    et_subwindow(ui, &tr("IMPORT CLASSIC ETCONFIG.CFG"), |ui| {
        ui.label(
            egui::RichText::new(tr(
                "Safely imports compatible W:ET / ET:Legacy keybinds, player name, mouse sensitivity, FOV, and audio cvars while ignoring legacy OpenGL & PunkBuster settings.",
            ))
            .size(12.0)
            .color(egui_colors::TEXT_MUTED),
        );
        ui.add_space(6.0);

        ui.horizontal(|ui| {
            ui.label(tr("Config File Path:"));
            let path_w = (ui.available_width() - 126.0).max(140.0);
            ui.add(
                egui::TextEdit::singleline(&mut draft.import_path)
                    .desired_width(path_w)
                    .hint_text("~/.etlegacy/etmain/profiles/<name>/etconfig.cfg"),
            );
            if et_button(ui, &tr("LOAD & IMPORT"), egui::vec2(116.0, 22.0)).clicked() {
                let path = std::path::PathBuf::from(draft.import_path.trim());
                match std::fs::read_to_string(&path) {
                    Ok(contents) => {
                        let mut resolve = import_exec_resolver(&path);
                        let report =
                            import_etconfig_cfg_with(&contents, cvars, binds, &mut resolve);
                        draft.sync_from_cvars(cvars);
                        input.sync_from_cvars(cvars);
                        sync_hud_from_cvars(hud, cvars);
                        draft.display = None;
                        draft.import_error = false;
                        draft.import_status =
                            tr("Successfully loaded and imported etconfig.cfg.");
                        draft.last_import_report = Some(report);
                    }
                    Err(err) => {
                        draft.import_error = true;
                        draft.import_status =
                            tr_fmt("Could not read file: %s", &[&err.to_string()]);
                    }
                }
            }
        });

        ui.add_space(8.0);
        ui.label(tr("Or paste `etconfig.cfg` snippet below:"));
        egui::ScrollArea::vertical()
            .id_salt("settings_import_paste_scroll")
            .max_height(150.0)
            .show(ui, |ui| {
                ui.add(
                    egui::TextEdit::multiline(&mut draft.import_text)
                        .font(egui::TextStyle::Monospace)
                        .desired_width(f32::INFINITY)
                        .desired_rows(6),
                );
            });

        ui.add_space(6.0);
        if et_primary_button(ui, &tr("IMPORT PASTED CONFIG"), egui::vec2(180.0, 24.0)).clicked() {
            let report = import_etconfig_cfg(&draft.import_text, cvars, binds);
            draft.sync_from_cvars(cvars);
            input.sync_from_cvars(cvars);
            sync_hud_from_cvars(hud, cvars);
            draft.display = None;
            draft.import_error = false;
            draft.import_status = tr("Imported pasted etconfig.cfg.");
            draft.last_import_report = Some(report);
        }

        if !draft.import_status.is_empty() {
            ui.add_space(4.0);
            let status_color = if draft.import_error {
                egui_colors::ACCENT_CRIMSON
            } else {
                egui_colors::ACCENT_COMPATIBLE
            };
            ui.label(egui::RichText::new(&draft.import_status).color(status_color));
        }

        if let Some(report) = &draft.last_import_report {
            ui.separator();
            ui.label(
                egui::RichText::new(tr_fmt(
                    "Imported %s cvars, %s binds (%s unbinds). \
                     Skipped %s legacy cvars, %s unknown keys.",
                    &[
                        &report.imported_cvars.to_string(),
                        &report.imported_binds.to_string(),
                        &report.unbinds_applied.to_string(),
                        &report.skipped_cvars.len().to_string(),
                        &report.skipped_keys.len().to_string(),
                    ],
                ))
                .monospace()
                .size(12.0),
            );
            if !report.followed_execs.is_empty() {
                ui.label(
                    egui::RichText::new(tr_fmt(
                        "Included: %s",
                        &[&report.followed_execs.join(", ")],
                    ))
                    .monospace()
                    .size(12.0),
                );
            }
            if !report.skipped_execs.is_empty() {
                ui.label(
                    egui::RichText::new(tr_fmt(
                        "Not imported (exec includes; load the file by path or import them too): \
                         %s",
                        &[&report.skipped_execs.join(", ")],
                    ))
                    .monospace()
                    .size(12.0)
                    .color(egui_colors::TEXT_MUTED),
                );
            }
        }
    });
}
