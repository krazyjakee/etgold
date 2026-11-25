//! First-Launch W:ET Game Data Discovery & Setup Wizard (Issue #34).

use std::path::{Path, PathBuf};

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use etgold_vfs::VfsConfig;

use crate::ui::state::{CvarStore, EtDataPathConfirmedEvent, UiScreen};
use crate::ui::theme::egui_colors;

/// Official Wolfenstein: Enemy Territory base game archives required inside `etmain/`.
pub const REQUIRED_ET_PAKS: [&str; 3] = ["pak0.pk3", "pak1.pk3", "pak2.pk3"];

/// Result of validating a candidate W:ET / ET:Legacy base installation directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EtDataValidation {
    /// Resolved base installation directory (parent of `etmain/`).
    pub base_path: PathBuf,
    /// Resolved `etmain/` subdirectory inspected for required `.pk3` files.
    pub etmain_dir: PathBuf,
    /// Required `.pk3` files found (canonical lowercase names).
    pub found_paks: Vec<String>,
    /// Required `.pk3` files missing (canonical lowercase names).
    pub missing_paks: Vec<String>,
}

impl EtDataValidation {
    /// Returns `true` when all three core official archives (`pak0.pk3`, `pak1.pk3`, `pak2.pk3`)
    /// are present in `etmain/`.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.missing_paks.is_empty() && self.found_paks.len() == REQUIRED_ET_PAKS.len()
    }
}

/// Validates a candidate directory for `etmain/{pak0.pk3, pak1.pk3, pak2.pk3}`.
///
/// Accepts either the base installation folder (containing `etmain/`) or the `etmain/` folder
/// itself, and matches archive filenames ASCII case-insensitively.
#[must_use]
pub fn validate_et_data_dir(input_dir: &Path) -> EtDataValidation {
    let (base_path, etmain_dir) = resolve_base_and_etmain(input_dir);

    let mut found_paks = Vec::new();
    let mut missing_paks = Vec::new();

    let present_lower: Vec<String> = std::fs::read_dir(&etmain_dir)
        .ok()
        .into_iter()
        .flat_map(|rd| rd.filter_map(Result::ok))
        .filter(|entry| entry.path().is_file())
        .filter_map(|entry| entry.file_name().to_str().map(str::to_ascii_lowercase))
        .collect();

    for &required in &REQUIRED_ET_PAKS {
        if present_lower.iter().any(|name| name == required) {
            found_paks.push(required.to_owned());
        } else {
            missing_paks.push(required.to_owned());
        }
    }

    EtDataValidation {
        base_path,
        etmain_dir,
        found_paks,
        missing_paks,
    }
}

fn resolve_base_and_etmain(dir: &Path) -> (PathBuf, PathBuf) {
    let direct_etmain = dir.join("etmain");
    if direct_etmain.is_dir() {
        return (dir.to_path_buf(), direct_etmain);
    }

    // Also allow the user to select `.../etmain` directly.
    if dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("etmain"))
        && let Some(parent) = dir.parent()
    {
        return (parent.to_path_buf(), dir.to_path_buf());
    }

    (dir.to_path_buf(), direct_etmain)
}

/// Returns standard Linux, Windows, and macOS Wolfenstein: Enemy Territory / ET:Legacy install
/// paths to probe during first-launch auto-detection.
#[must_use]
pub fn candidate_et_data_dirs(home_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut paths = Vec::new();

    if let Some(home) = home_dir {
        // Linux & Unix standard paths
        paths.push(home.join("etlegacy"));
        paths.push(home.join(".etlegacy"));
        paths.push(home.join(".etwolf"));
        paths.push(home.join(".local/share/etlegacy"));
        // macOS standard paths
        paths.push(home.join("Library/Application Support/etlegacy"));
        paths.push(home.join("Library/Application Support/Wolfenstein ET"));
        // Windows user profile paths
        paths.push(home.join("Documents").join("ETLegacy"));
    }

    // System-wide Linux paths
    paths.push(PathBuf::from("/usr/share/games/et"));
    paths.push(PathBuf::from("/usr/share/games/etlegacy"));
    paths.push(PathBuf::from("/usr/local/games/enemy-territory"));
    paths.push(PathBuf::from("/opt/enemy-territory"));

    // System-wide Windows paths
    paths.push(PathBuf::from(
        r"C:\Program Files (x86)\Wolfenstein - Enemy Territory",
    ));
    paths.push(PathBuf::from(r"C:\Program Files\ETLegacy"));
    paths.push(PathBuf::from(r"C:\Program Files (x86)\ETLegacy"));

    // System-wide macOS paths
    paths.push(PathBuf::from(
        "/Applications/ETLegacy/ETLegacy.app/Contents/Resources",
    ));
    paths.push(PathBuf::from("/Applications/Wolfenstein ET"));

    paths
}

/// Scans `candidates` for existing directories and returns their [`EtDataValidation`] summaries,
/// sorted with valid complete installations first.
#[must_use]
pub fn detect_et_data_dirs(candidates: &[PathBuf]) -> Vec<EtDataValidation> {
    let mut results: Vec<EtDataValidation> = candidates
        .iter()
        .filter(|path| path.is_dir())
        .map(|path| validate_et_data_dir(path))
        .collect();

    results.sort_by_key(|v| (!v.is_valid(), v.missing_paks.len()));
    results
}

/// Resolves the current user's home directory from standard environment variables (`HOME` / `USERPROFILE`).
#[must_use]
pub fn current_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

/// State backing the first-launch W:ET data directory wizard.
#[derive(Resource, Debug, Clone, Default)]
pub struct WizardState {
    /// Detected candidate installations on the host machine.
    pub detected: Vec<EtDataValidation>,
    /// Manual path input box.
    pub manual_path: String,
    /// Live validation result for [`Self::manual_path`].
    pub manual_validation: Option<EtDataValidation>,
    /// Optional status feedback message.
    pub status_message: String,
}

impl WizardState {
    /// Re-scans all standard OS install locations.
    pub fn rescan(&mut self) {
        let candidates = candidate_et_data_dirs(current_home_dir().as_deref());
        self.detected = detect_et_data_dirs(&candidates);
        if let Some(first_valid) = self.detected.iter().find(|v| v.is_valid()) {
            self.manual_path = first_valid.base_path.display().to_string();
            self.manual_validation = Some(first_valid.clone());
            self.status_message = format!(
                "Found valid W:ET data at {}",
                first_valid.base_path.display()
            );
        } else {
            self.status_message =
                "No complete W:ET installation found automatically. Enter a folder containing etmain/pak0.pk3, pak1.pk3, and pak2.pk3."
                    .to_owned();
        }
    }
}

/// Data directory supplied on the command line (`--et-dir`) or via
/// `ETGOLD_ET_DIR`. When present, the startup wizard scan neither auto-detects
/// nor re-confirms a data path, because the launcher mounts it directly.
#[derive(Resource, Debug, Clone)]
pub struct LaunchDataDirOverride(pub PathBuf);

/// Runs at startup to scan standard OS paths and enter [`UiScreen::FirstLaunchWizard`] if no valid
/// W:ET installation is configured yet.
pub fn init_wizard_scan_system(
    mut wizard: ResMut<WizardState>,
    mut cvars: ResMut<CvarStore>,
    mut next_screen: ResMut<NextState<UiScreen>>,
    mut confirmed_writer: MessageWriter<EtDataPathConfirmedEvent>,
    launch_override: Option<Res<LaunchDataDirOverride>>,
) {
    if let Some(dir) = launch_override {
        // The launcher already mounts this directory; only record it.
        let _ = cvars.0.set("fs_basepath", &dir.0.display().to_string());
        let _ = cvars
            .0
            .set("fs_homepath", &default_etgold_home_path().display().to_string());
        next_screen.set(UiScreen::MainMenu);
        return;
    }

    wizard.rescan();

    if let Some(valid) = wizard.detected.iter().find(|v| v.is_valid()).cloned() {
        let base_str = valid.base_path.display().to_string();
        let home_path = default_etgold_home_path();
        let _ = cvars.0.set("fs_basepath", &base_str);
        let _ = cvars.0.set("fs_homepath", &home_path.display().to_string());
        confirmed_writer.write(EtDataPathConfirmedEvent(VfsConfig::new(
            valid.base_path,
            home_path,
            "etmain",
        )));
        next_screen.set(UiScreen::MainMenu);
    } else {
        next_screen.set(UiScreen::FirstLaunchWizard);
    }
}

/// Default writable `fs_homepath` for ETGold (`~/.etgold`).
pub fn default_etgold_home_path() -> PathBuf {
    current_home_dir()
        .map(|h| h.join(".etgold"))
        .unwrap_or_else(|| PathBuf::from(".etgold"))
}

/// Renders the First-Launch W:ET Data Setup Wizard when [`UiScreen::FirstLaunchWizard`] is active.
pub fn render_first_launch_wizard_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    mut next_screen: ResMut<NextState<UiScreen>>,
    mut wizard: ResMut<WizardState>,
    mut cvars: ResMut<CvarStore>,
    mut confirmed_writer: MessageWriter<EtDataPathConfirmedEvent>,
) {
    if *screen.get() != UiScreen::FirstLaunchWizard {
        return;
    }

    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };

    let mut chosen_valid: Option<PathBuf> = None;

    egui::Window::new("ETGOLD SETUP WIZARD — GAME DATA FOLDER")
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .default_size([640.0, 440.0])
        .show(ctx, |ui| {
            ui.label(
                egui::RichText::new("LOCATE WOLFENSTEIN: ENEMY TERRITORY DATA FILES")
                    .strong()
                    .size(15.0)
                    .color(egui_colors::ACCENT_GOLD),
            );
            ui.label(
                egui::RichText::new(
                    "ETGold requires the free official W:ET base archives (etmain/pak0.pk3, pak1.pk3, pak2.pk3) from an existing Wolfenstein: Enemy Territory or ET:Legacy installation.",
                )
                .size(12.5)
                .color(egui_colors::TEXT_MUTED),
            );
            ui.add_space(8.0);

            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("DETECTED INSTALLATIONS")
                        .strong()
                        .color(egui_colors::ACCENT_GOLD),
                );
                if ui.small_button("Rescan Standard Paths").clicked() {
                    wizard.rescan();
                }
            });

            if wizard.detected.is_empty() {
                ui.label(
                    egui::RichText::new(
                        "No existing W:ET / ET:Legacy folders found in standard Linux, Windows, or macOS locations.",
                    )
                    .color(egui_colors::TEXT_MUTED),
                );
            } else {
                egui::ScrollArea::vertical()
                    .max_height(130.0)
                    .show(ui, |ui| {
                        let detected = wizard.detected.clone();
                        for entry in &detected {
                            ui.horizontal(|ui| {
                                let (badge, color) = if entry.is_valid() {
                                    ("✓ VALID", egui_colors::ACCENT_COMPATIBLE)
                                } else {
                                    ("✖ INCOMPLETE", egui_colors::ACCENT_CRIMSON)
                                };
                                ui.label(egui::RichText::new(badge).monospace().strong().color(color));
                                ui.label(
                                    egui::RichText::new(entry.base_path.display().to_string())
                                        .monospace(),
                                );
                                if entry.is_valid() && ui.small_button("Select").clicked() {
                                    wizard.manual_path = entry.base_path.display().to_string();
                                    wizard.manual_validation = Some(entry.clone());
                                }
                            });
                        }
                    });
            }

            ui.separator();
            ui.label(
                egui::RichText::new("MANUAL INSTALLATION PATH")
                    .strong()
                    .color(egui_colors::ACCENT_GOLD),
            );
            ui.horizontal(|ui| {
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut wizard.manual_path)
                        .desired_width(460.0)
                        .hint_text("/usr/share/games/et  or  ~/etlegacy"),
                );
                if edit.changed() || ui.button("Validate").clicked() {
                    let path = PathBuf::from(wizard.manual_path.trim());
                    wizard.manual_validation = Some(validate_et_data_dir(&path));
                }
            });

            if let Some(val) = &wizard.manual_validation {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label("Required paks:");
                    for &pak in &REQUIRED_ET_PAKS {
                        let found = val.found_paks.iter().any(|p| p == pak);
                        let (icon, col) = if found {
                            ("✓", egui_colors::ACCENT_COMPATIBLE)
                        } else {
                            ("✖", egui_colors::ACCENT_CRIMSON)
                        };
                        ui.label(
                            egui::RichText::new(format!("{icon} {pak}"))
                                .monospace()
                                .color(col),
                        );
                    }
                });
                if !val.is_valid() {
                    ui.label(
                        egui::RichText::new(format!(
                            "Missing {} in {}",
                            val.missing_paks.join(", "),
                            val.etmain_dir.display()
                        ))
                        .size(12.0)
                        .color(egui_colors::ACCENT_CRIMSON),
                    );
                }
            }

            ui.add_space(12.0);
            ui.separator();
            ui.horizontal(|ui| {
                let can_confirm = wizard
                    .manual_validation
                    .as_ref()
                    .is_some_and(EtDataValidation::is_valid);

                if ui
                    .add_enabled(
                        can_confirm,
                        egui::Button::new(
                            egui::RichText::new("USE SELECTED DATA FOLDER")
                                .strong()
                                .color(egui_colors::BG_DARK),
                        )
                        .fill(egui_colors::ACCENT_GOLD),
                    )
                    .clicked()
                    && let Some(val) = &wizard.manual_validation
                {
                    chosen_valid = Some(val.base_path.clone());
                }

                if ui.button("Skip to Main Menu (Limited)").clicked() {
                    next_screen.set(UiScreen::MainMenu);
                }
            });
        });

    if let Some(base_path) = chosen_valid {
        let home_path = default_etgold_home_path();
        let _ = cvars.0.set("fs_basepath", &base_path.display().to_string());
        let _ = cvars.0.set("fs_homepath", &home_path.display().to_string());
        confirmed_writer.write(EtDataPathConfirmedEvent(VfsConfig::new(
            base_path, home_path, "etmain",
        )));
        next_screen.set(UiScreen::MainMenu);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("etgold_wizard_{label}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn detect_et_data_dirs_validates_complete_and_incomplete_installs() {
        let root = unique_temp_dir("detect");
        let valid_install = root.join("etlegacy_good");
        let valid_etmain = valid_install.join("etmain");
        fs::create_dir_all(&valid_etmain).unwrap();
        fs::write(valid_etmain.join("pak0.pk3"), b"pk0").unwrap();
        fs::write(valid_etmain.join("PAK1.PK3"), b"pk1").unwrap();
        fs::write(valid_etmain.join("pak2.pk3"), b"pk2").unwrap();

        let partial_install = root.join("et_partial");
        let partial_etmain = partial_install.join("etmain");
        fs::create_dir_all(&partial_etmain).unwrap();
        fs::write(partial_etmain.join("pak0.pk3"), b"pk0").unwrap();

        let nonexistent = root.join("does_not_exist");

        // `detect_et_data_dirs` skips nonexistent paths and sorts valid installs first.
        let detected =
            detect_et_data_dirs(&[partial_install.clone(), nonexistent, valid_install.clone()]);
        assert_eq!(detected.len(), 2);
        assert!(detected[0].is_valid());
        assert_eq!(detected[0].base_path, valid_install);
        assert_eq!(detected[0].found_paks.len(), 3);
        assert!(detected[0].missing_paks.is_empty());

        assert!(!detected[1].is_valid());
        assert_eq!(detected[1].base_path, partial_install);
        assert_eq!(detected[1].found_paks, vec!["pak0.pk3".to_owned()]);
        assert_eq!(
            detected[1].missing_paks,
            vec!["pak1.pk3".to_owned(), "pak2.pk3".to_owned()]
        );

        // Selecting `etmain/` directly also resolves parent base_path cleanly.
        let direct_etmain_check = validate_et_data_dir(&valid_etmain);
        assert!(direct_etmain_check.is_valid());
        assert_eq!(direct_etmain_check.base_path, valid_install);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn candidate_paths_include_linux_windows_and_macos_standards() {
        let home = PathBuf::from("/home/tester");
        let candidates = candidate_et_data_dirs(Some(&home));
        assert!(candidates.contains(&home.join("etlegacy")));
        assert!(candidates.contains(&home.join(".etlegacy")));
        assert!(candidates.contains(&PathBuf::from("/usr/share/games/et")));
        assert!(candidates.contains(&home.join("Library/Application Support/etlegacy")));
        assert!(candidates.contains(&PathBuf::from(
            r"C:\Program Files (x86)\Wolfenstein - Enemy Territory"
        )));
    }
}
