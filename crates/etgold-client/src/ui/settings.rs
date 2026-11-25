//! Settings UI (Graphics Presets, 5 Audio Buses, Controls/Keybind Remapper, HUD) and
//! `etconfig.cfg` Importer (Issue #34), plus the Display (`r_mode`, window mode, monitor,
//! `r_scale`, vsync / FPS cap, gamma calibration, keep-settings confirm, `vid_restart`),
//! Network, Game, Downloads, Screenshots and Console tabs and the categorised primary /
//! secondary keybind editor (#89).

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use etgold_cvar::{ConfigCommand, CvarFlags, CvarRegistry, parse_cfg};

use crate::input::{BindKeyInput, InputKey, InputSettings, KeyBindTable, PadKeyInput};
use crate::ui::state::{
    CvarStore, GraphicsPreset, GraphicsPresetChangedEvent, HudViewModel, UiOverlays,
};
use crate::ui::theme::{egui_colors, label_quake_colored};
use crate::ui::video::{
    self, VideoSettings, VideoState, mode_label, parse_window_location, snapshot_video_cvars,
};

/// Active tab inside the Settings modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    /// Resolution, window mode, monitor, render scale, vsync / FPS cap, gamma.
    Display,
    /// Graphics presets, shadows, SSAO, bloom, AA, water, particles, FOV.
    #[default]
    Graphics,
    /// Five independent audio bus sliders (Master, SFX, Music, Voice, UI).
    Audio,
    /// Mouse sensitivity, raw input, and interactive keybind remapper.
    Controls,
    /// HUD scale and crosshair customization.
    Hud,
    /// `rate` / `snaps` / `cl_maxpackets` / `cl_timeNudge` presets.
    Network,
    /// Player name, `cl_run`, weapon autoswitch / autoreload, `cg_autoAction`.
    Game,
    /// `cl_allowDownload` / `cl_wwwDownload`.
    Downloads,
    /// `r_screenshotFormat`, JPEG quality, automatic screenshots.
    Screenshots,
    /// Console look and notify lines.
    Console,
    /// Legacy `etconfig.cfg` importer & report viewer.
    ConfigImport,
}

/// Anti-aliasing quality option exposed in Settings UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AntiAliasingMode {
    /// No post-process AA.
    Off,
    /// Fast Approximate Anti-Aliasing.
    #[default]
    Fxaa,
    /// 4x Multisample Anti-Aliasing.
    Msaa4x,
}

impl AntiAliasingMode {
    /// Display name.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Fxaa => "FXAA",
            Self::Msaa4x => "MSAA 4x",
        }
    }

    /// Canonical cvar value for `r_antialiasing`.
    #[must_use]
    pub const fn cvar_value(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Fxaa => "fxaa",
            Self::Msaa4x => "msaa4x",
        }
    }
}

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
}

/// Live editable Settings state synchronized with [`CvarStore`], [`InputSettings`], and [`HudViewModel`].
#[derive(Resource, Debug, Clone)]
pub struct SettingsDraft {
    /// Active tab in the Settings window.
    pub active_tab: SettingsTab,
    /// Selected graphics preset.
    pub preset: GraphicsPreset,
    /// Shadow quality (`0` = Off, `1` = Low, `2` = High, `3` = Ultra).
    pub shadow_quality: i32,
    /// Screen-space ambient occlusion enabled.
    pub ssao_enabled: bool,
    /// HDR Bloom intensity (`0.0..=1.0`).
    pub bloom_intensity: f32,
    /// Anti-aliasing mode.
    pub anti_aliasing: AntiAliasingMode,
    /// Water shader quality (`0` = Classic, `1` = Reflective, `2` = High).
    pub water_quality: i32,
    /// GPU particle density (`0` = Low, `1` = Medium, `2` = High, `3` = Ultra).
    pub particle_quality: i32,
    /// Field of view in degrees (`75..=120`).
    pub fov_deg: i32,

    /// Audio bus volumes (`0.0..=1.0`).
    pub master_volume: f32,
    /// Combat/world sound effects bus.
    pub sfx_volume: f32,
    /// Music bus.
    pub music_volume: f32,
    /// Announcer & `vsay` voice bus.
    pub voice_volume: f32,
    /// Menu / HUD UI feedback bus.
    pub ui_volume: f32,

    /// Action currently awaiting a key press in the interactive keybind remapper.
    pub listening_for_command: Option<String>,
    /// Which key of that action is being rebound (`0` = primary, `1` = secondary).
    pub listening_slot: usize,
    /// Display tab edits, applied with "Apply" (loaded from the cvars when the tab opens).
    pub display: Option<DisplayDraft>,
    /// File path or pasted text buffer for `etconfig.cfg` import.
    pub import_path: String,
    /// Raw pasted `etconfig.cfg` contents for direct import.
    pub import_text: String,
    /// Most recent import summary report.
    pub last_import_report: Option<EtConfigImportReport>,
    /// Status or error message for `etconfig.cfg` file loading.
    pub import_status: String,
}

impl Default for SettingsDraft {
    fn default() -> Self {
        Self {
            active_tab: SettingsTab::Graphics,
            preset: GraphicsPreset::Enhanced,
            shadow_quality: 2,
            ssao_enabled: true,
            bloom_intensity: 0.35,
            anti_aliasing: AntiAliasingMode::Fxaa,
            water_quality: 2,
            particle_quality: 2,
            fov_deg: 95,
            master_volume: 0.85,
            sfx_volume: 0.9,
            music_volume: 0.45,
            voice_volume: 1.0,
            ui_volume: 0.75,
            listening_for_command: None,
            listening_slot: 0,
            display: None,
            import_path: String::new(),
            import_text: String::new(),
            last_import_report: None,
            import_status: String::new(),
        }
    }
}

impl SettingsDraft {
    /// Applies one of the three canonical visual presets (`Ultra`, `Enhanced`, `CompetitiveClassic`).
    pub fn apply_preset(&mut self, preset: GraphicsPreset, cvars: &mut CvarRegistry) {
        self.preset = preset;
        match preset {
            GraphicsPreset::Ultra => {
                self.shadow_quality = 3;
                self.ssao_enabled = true;
                self.bloom_intensity = 0.45;
                self.anti_aliasing = AntiAliasingMode::Msaa4x;
                self.water_quality = 2;
                self.particle_quality = 3;
            }
            GraphicsPreset::Enhanced => {
                self.shadow_quality = 2;
                self.ssao_enabled = true;
                self.bloom_intensity = 0.35;
                self.anti_aliasing = AntiAliasingMode::Fxaa;
                self.water_quality = 2;
                self.particle_quality = 2;
            }
            GraphicsPreset::CompetitiveClassic => {
                self.shadow_quality = 0;
                self.ssao_enabled = false;
                self.bloom_intensity = 0.0;
                self.anti_aliasing = AntiAliasingMode::Off;
                self.water_quality = 0;
                self.particle_quality = 0;
            }
        }
        self.push_to_cvars(cvars);
    }

    /// Writes current graphics and audio settings into [`CvarRegistry`].
    pub fn push_to_cvars(&self, cvars: &mut CvarRegistry) {
        let _ = cvars.set("r_visualPreset", self.preset.cvar_value());
        let _ = cvars.set_i32("r_shadowQuality", self.shadow_quality);
        let _ = cvars.set_bool("r_ssao", self.ssao_enabled);
        let _ = cvars.set_f32("r_bloomIntensity", self.bloom_intensity);
        let _ = cvars.set("r_antialiasing", self.anti_aliasing.cvar_value());
        let _ = cvars.set_i32("r_waterQuality", self.water_quality);
        let _ = cvars.set_i32("r_particleQuality", self.particle_quality);
        let _ = cvars.set_i32("cg_fov", self.fov_deg);

        let _ = cvars.set_f32("s_masterVolume", self.master_volume);
        let _ = cvars.set_f32("s_sfxVolume", self.sfx_volume);
        let _ = cvars.set_f32("s_musicVolume", self.music_volume);
        let _ = cvars.set_f32("s_voiceVolume", self.voice_volume);
        let _ = cvars.set_f32("s_uiVolume", self.ui_volume);
    }
}

/// Safely imports compatible cvars and keybindings from a Wolfenstein: Enemy Territory
/// `etconfig.cfg` file into [`CvarRegistry`] and [`KeyBindTable`].
///
/// Legacy OpenGL driver, PunkBuster, and platform-specific video mode cvars are skipped so
/// importing a 20-year-old config never breaks Bevy rendering or security settings.
pub fn import_etconfig_cfg(
    cfg_text: &str,
    cvars: &mut CvarRegistry,
    binds: &mut KeyBindTable,
) -> EtConfigImportReport {
    let mut report = EtConfigImportReport::default();

    for cmd in parse_cfg(cfg_text) {
        match cmd {
            ConfigCommand::Set { name, value }
            | ConfigCommand::SetA { name, value }
            | ConfigCommand::SetS { name, value }
            | ConfigCommand::SetU { name, value } => {
                if !is_safe_import_cvar(&name) {
                    report.skipped_cvars.push(name);
                    continue;
                }
                if cvars
                    .set_with_flags(&name, &value, CvarFlags::ARCHIVE)
                    .is_ok()
                {
                    report.imported_cvars += 1;
                } else {
                    report.skipped_cvars.push(name);
                }
            }
            ConfigCommand::Bind { key, command } => {
                if binds.bind_name(&key, command) {
                    report.imported_binds += 1;
                } else {
                    report.skipped_keys.push(key);
                }
            }
            ConfigCommand::Unbind { key } => {
                if binds.unbind_name(&key).is_some() {
                    report.unbinds_applied += 1;
                }
            }
            ConfigCommand::UnbindAll => {
                binds.unbind_all();
                report.unbinds_applied += 1;
            }
            ConfigCommand::Vstr { .. }
            | ConfigCommand::Exec { .. }
            | ConfigCommand::Generic { .. } => {}
        }
    }

    report
}

fn is_safe_import_cvar(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();

    // Explicitly block obsolete OpenGL, PunkBuster, OS driver, and init-only cvars.
    const BLOCKED_PREFIXES: &[&str] = &[
        "pb_",
        "cl_punkbuster",
        "r_gl",
        "r_ext_",
        "r_nv_",
        "r_ati_",
        "vid_",
        "in_dgamouse",
        "in_mouse",
        "fs_basepath",
        "fs_homepath",
        "fs_cdpath",
        "fs_game",
        "com_hunkmegs",
        "com_soundmegs",
        "com_zonemegs",
    ];
    if BLOCKED_PREFIXES.iter().any(|p| lower.starts_with(p)) {
        return false;
    }

    // Allow classic gameplay, player identity, mouse, HUD, audio, network, and ETGold cvars.
    const ALLOWED_PREFIXES: &[&str] = &[
        "cg_",
        "cl_",
        "m_",
        "s_",
        "sensitivity",
        "name",
        "rate",
        "snaps",
        "in_raw",
        "b_",
        "pmove_",
        "r_visualpreset",
        "r_shadowquality",
        "r_ssao",
        "r_bloom",
        "r_antialiasing",
        "r_waterquality",
        "r_particlequality",
        // Display (#89): r_mode / r_customwidth / r_customheight & window mode.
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
        "com_maxfps",
    ];
    ALLOWED_PREFIXES.iter().any(|p| lower.starts_with(p))
}

/// Captures the next pressed bindable key, mouse button, or `PAD0_*` gamepad button while the user
/// is remapping a keybind. Keys come from [`BindKeyInput`], so the captured key honours the
/// `in_physicalKeys` layout mode exactly like the live bind dispatcher.
pub fn capture_keybind_remap_system(
    bind_keys: Res<BindKeyInput>,
    pad_keys: Res<PadKeyInput>,
    mouse: Res<ButtonInput<MouseButton>>,
    mut draft: ResMut<SettingsDraft>,
    mut binds: ResMut<KeyBindTable>,
) {
    let Some(target_cmd) = draft.listening_for_command.clone() else {
        return;
    };

    if bind_keys.keys.just_pressed(KeyCode::Escape) {
        draft.listening_for_command = None;
        return;
    }

    let captured = bind_keys
        .keys
        .get_just_pressed()
        .next()
        .map(|&code| InputKey::Key(code))
        .or_else(|| {
            mouse
                .get_just_pressed()
                .next()
                .map(|&btn| InputKey::Mouse(btn))
        })
        .or_else(|| {
            pad_keys
                .0
                .get_just_pressed()
                .next()
                .map(|&pad| InputKey::Pad(pad))
        });

    if let Some(key) = captured {
        rebind_slot(&mut binds, &target_cmd, draft.listening_slot, key);
        draft.listening_for_command = None;
    }
}

/// Renders the tabbed Settings modal window (`Graphics`, `Audio`, `Controls`, `HUD`, `Import`).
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
    mut video: Option<ResMut<VideoState>>,
    time: Res<Time>,
    monitors: Query<(
        Entity,
        &bevy::window::Monitor,
        Has<bevy::window::PrimaryMonitor>,
    )>,
) {
    if !overlays.show_settings {
        return;
    }
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };

    let mut open = overlays.show_settings;
    egui::Window::new("SETTINGS — ETGOLD CONFIGURATION")
        .open(&mut open)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(true)
        .default_size([760.0, 560.0])
        .show(ctx, |ui| {
            // Tab strip
            ui.horizontal_wrapped(|ui| {
                for (tab, label) in [
                    (SettingsTab::Display, "Display"),
                    (SettingsTab::Graphics, "Graphics"),
                    (SettingsTab::Audio, "Audio (5 Buses)"),
                    (SettingsTab::Controls, "Mouse & Keybinds"),
                    (SettingsTab::Hud, "HUD & Crosshair"),
                    (SettingsTab::Game, "Game"),
                    (SettingsTab::Network, "Network"),
                    (SettingsTab::Downloads, "Downloads"),
                    (SettingsTab::Screenshots, "Screenshots"),
                    (SettingsTab::Console, "Console"),
                    (SettingsTab::ConfigImport, "Import etconfig.cfg"),
                ] {
                    if ui
                        .selectable_label(draft.active_tab == tab, label)
                        .clicked()
                    {
                        draft.active_tab = tab;
                        if tab == SettingsTab::Display {
                            draft.display = None;
                        }
                    }
                }
            });
            ui.separator();

            match draft.active_tab {
                SettingsTab::Display => {
                    let monitor_names = monitor_names(&monitors);
                    render_display_tab(
                        ui,
                        &mut draft,
                        &mut cvars.0,
                        video.as_deref_mut(),
                        time.elapsed_secs_f64(),
                        &monitor_names,
                    );
                }
                SettingsTab::Network => render_network_tab(ui, &mut cvars.0),
                SettingsTab::Game => render_game_tab(ui, &mut cvars.0),
                SettingsTab::Downloads => render_downloads_tab(ui, &mut cvars.0),
                SettingsTab::Screenshots => render_screenshots_tab(ui, &mut cvars.0),
                SettingsTab::Console => render_console_tab(ui, &mut cvars.0),
                SettingsTab::Graphics => {
                    render_graphics_tab(ui, &mut draft, &mut cvars.0, &mut preset_writer);
                }
                SettingsTab::Audio => {
                    render_audio_tab(ui, &mut draft, &mut cvars.0);
                }
                SettingsTab::Controls => {
                    render_controls_tab(
                        ui,
                        &mut draft,
                        &mut input_settings,
                        &mut binds,
                        &mut cvars.0,
                    );
                }
                SettingsTab::Hud => {
                    render_hud_tab(ui, &mut hud, &mut cvars.0);
                }
                SettingsTab::ConfigImport => {
                    render_import_tab(
                        ui,
                        &mut draft,
                        &mut cvars.0,
                        &mut binds,
                        &mut input_settings,
                    );
                }
            }
        });

    overlays.show_settings = open;
}

fn render_graphics_tab(
    ui: &mut egui::Ui,
    draft: &mut SettingsDraft,
    cvars: &mut CvarRegistry,
    preset_writer: &mut MessageWriter<GraphicsPresetChangedEvent>,
) {
    ui.label(
        egui::RichText::new("VISUAL PRESETS (INSTANT LIVE SWITCH)")
            .strong()
            .color(egui_colors::ACCENT_GOLD),
    );
    ui.horizontal(|ui| {
        for preset in [
            GraphicsPreset::Ultra,
            GraphicsPreset::Enhanced,
            GraphicsPreset::CompetitiveClassic,
        ] {
            let selected = draft.preset == preset;
            let btn = egui::Button::new(egui::RichText::new(preset.label()).strong().color(
                if selected {
                    egui_colors::BG_DARK
                } else {
                    egui_colors::TEXT_PARCHMENT
                },
            ))
            .fill(if selected {
                egui_colors::ACCENT_GOLD
            } else {
                egui_colors::BG_ELEVATED
            });
            if ui.add(btn).clicked() {
                draft.apply_preset(preset, cvars);
                preset_writer.write(GraphicsPresetChangedEvent(preset));
            }
        }
    });

    ui.add_space(10.0);
    ui.separator();

    let mut changed = false;
    egui::Grid::new("settings_gfx_grid")
        .num_columns(2)
        .spacing([20.0, 8.0])
        .show(ui, |ui| {
            ui.label("Field of View (cg_fov)");
            changed |= ui
                .add(egui::Slider::new(&mut draft.fov_deg, 75..=120).suffix("°"))
                .changed();
            ui.end_row();

            ui.label("Dynamic Shadows");
            changed |= ui
                .add(egui::Slider::new(&mut draft.shadow_quality, 0..=3).text("0=Off .. 3=Ultra"))
                .changed();
            ui.end_row();

            ui.label("Ambient Occlusion (SSAO)");
            changed |= ui.checkbox(&mut draft.ssao_enabled, "Enabled").changed();
            ui.end_row();

            ui.label("HDR Bloom Intensity");
            changed |= ui
                .add(egui::Slider::new(&mut draft.bloom_intensity, 0.0..=1.0))
                .changed();
            ui.end_row();

            ui.label("Anti-Aliasing");
            egui::ComboBox::from_id_salt("settings_aa_combo")
                .selected_text(draft.anti_aliasing.label())
                .show_ui(ui, |ui| {
                    for mode in [
                        AntiAliasingMode::Off,
                        AntiAliasingMode::Fxaa,
                        AntiAliasingMode::Msaa4x,
                    ] {
                        if ui
                            .selectable_value(&mut draft.anti_aliasing, mode, mode.label())
                            .changed()
                        {
                            changed = true;
                        }
                    }
                });
            ui.end_row();

            ui.label("Water Shader Quality");
            changed |= ui
                .add(egui::Slider::new(&mut draft.water_quality, 0..=2).text("0=Classic .. 2=High"))
                .changed();
            ui.end_row();

            ui.label("GPU Particle Quality");
            changed |= ui
                .add(egui::Slider::new(&mut draft.particle_quality, 0..=3).text("0=Low .. 3=Ultra"))
                .changed();
            ui.end_row();
        });

    if changed {
        draft.push_to_cvars(cvars);
    }
}

fn render_audio_tab(ui: &mut egui::Ui, draft: &mut SettingsDraft, cvars: &mut CvarRegistry) {
    ui.label(
        egui::RichText::new("5-BUS SPATIAL AUDIO MIXER")
            .strong()
            .color(egui_colors::ACCENT_GOLD),
    );
    ui.add_space(6.0);

    let mut changed = false;
    egui::Grid::new("settings_audio_grid")
        .num_columns(2)
        .spacing([20.0, 10.0])
        .show(ui, |ui| {
            ui.label("1. Master Volume");
            changed |= ui
                .add(egui::Slider::new(&mut draft.master_volume, 0.0..=1.0))
                .changed();
            ui.end_row();

            ui.label("2. Combat & World SFX");
            changed |= ui
                .add(egui::Slider::new(&mut draft.sfx_volume, 0.0..=1.0))
                .changed();
            ui.end_row();

            ui.label("3. Music");
            changed |= ui
                .add(egui::Slider::new(&mut draft.music_volume, 0.0..=1.0))
                .changed();
            ui.end_row();

            ui.label("4. Voice & Announcer (vsay)");
            changed |= ui
                .add(egui::Slider::new(&mut draft.voice_volume, 0.0..=1.0))
                .changed();
            ui.end_row();

            ui.label("5. UI & Menu Feedback");
            changed |= ui
                .add(egui::Slider::new(&mut draft.ui_volume, 0.0..=1.0))
                .changed();
            ui.end_row();
        });

    if changed {
        draft.push_to_cvars(cvars);
    }
}

fn render_controls_tab(
    ui: &mut egui::Ui,
    draft: &mut SettingsDraft,
    input: &mut InputSettings,
    binds: &mut KeyBindTable,
    cvars: &mut CvarRegistry,
) {
    ui.label(
        egui::RichText::new("MOUSE & RAW INPUT")
            .strong()
            .color(egui_colors::ACCENT_GOLD),
    );

    let mut mouse_changed = false;
    egui::Grid::new("settings_mouse_grid")
        .num_columns(2)
        .spacing([20.0, 6.0])
        .show(ui, |ui| {
            ui.label("Mouse Sensitivity");
            mouse_changed |= ui
                .add(egui::Slider::new(&mut input.sensitivity, 0.1..=15.0))
                .changed();
            ui.end_row();

            ui.label("Mouse Acceleration (cl_mouseAccel)");
            mouse_changed |= ui
                .add(egui::Slider::new(&mut input.cl_mouse_accel, 0.0..=5.0))
                .changed();
            ui.end_row();

            ui.label("Raw Unfiltered Mouse Input");
            mouse_changed |= ui
                .checkbox(&mut input.raw_input, "Enabled (Recommended)")
                .changed();
            ui.end_row();

            ui.label("Invert Vertical Pitch");
            mouse_changed |= ui.checkbox(&mut input.invert_y, "Inverted").changed();
            ui.end_row();
        });

    if mouse_changed {
        let _ = cvars.set_f32("sensitivity", input.sensitivity);
        let _ = cvars.set_f32("cl_mouseAccel", input.cl_mouse_accel);
        let _ = cvars.set_bool("in_raw", input.raw_input);
    }

    ui.separator();
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new("KEYBIND REMAPPER")
                .strong()
                .color(egui_colors::ACCENT_GOLD),
        );
        if ui.small_button("Reset W:ET Defaults").clicked() {
            *binds = KeyBindTable::default_et();
            draft.listening_for_command = None;
        }
    });

    if let Some(cmd) = &draft.listening_for_command {
        ui.label(
            egui::RichText::new(format!(
                "Press any key or mouse button to bind '{cmd}' ({}) — Esc to cancel...",
                if draft.listening_slot == 0 {
                    "primary"
                } else {
                    "secondary"
                }
            ))
            .strong()
            .color(egui_colors::ACCENT_GOLD),
        );
    }

    egui::ScrollArea::vertical()
        .id_salt("keybind_categories")
        .max_height(260.0)
        .show(ui, |ui| {
            for (category, actions) in KEYBIND_CATEGORIES {
                egui::CollapsingHeader::new(*category)
                    .default_open(*category == "Move")
                    .show(ui, |ui| {
                        egui::Grid::new(format!("keybind_grid_{category}"))
                            .num_columns(4)
                            .striped(true)
                            .spacing([16.0, 4.0])
                            .show(ui, |ui| {
                                for &(label, command) in *actions {
                                    ui.label(label);
                                    let keys = keys_for_command(binds, command);
                                    for slot in 0..2 {
                                        let listening = draft.listening_for_command.as_deref()
                                            == Some(command)
                                            && draft.listening_slot == slot;
                                        let text = if listening {
                                            "...".to_owned()
                                        } else {
                                            keys.get(slot)
                                                .map_or("---", |k| k.to_quake_name())
                                                .to_owned()
                                        };
                                        if ui
                                            .add(
                                                egui::Button::new(
                                                    egui::RichText::new(text)
                                                        .monospace()
                                                        .color(egui_colors::ACCENT_GOLD),
                                                )
                                                .min_size(egui::vec2(90.0, 0.0)),
                                            )
                                            .on_hover_text(if slot == 0 {
                                                "Primary key: click, then press a key"
                                            } else {
                                                "Secondary key: click, then press a key"
                                            })
                                            .clicked()
                                        {
                                            draft.listening_for_command = Some(command.to_owned());
                                            draft.listening_slot = slot;
                                        }
                                    }
                                    if ui
                                        .add_enabled(!keys.is_empty(), egui::Button::new("Clear"))
                                        .clicked()
                                    {
                                        clear_command(binds, command);
                                    }
                                    ui.end_row();
                                }
                            });
                    });
            }
        });
}

fn render_hud_tab(ui: &mut egui::Ui, hud: &mut HudViewModel, cvars: &mut CvarRegistry) {
    ui.label(
        egui::RichText::new("HUD SCALE & CROSSHAIR")
            .strong()
            .color(egui_colors::ACCENT_GOLD),
    );
    egui::Grid::new("settings_hud_grid")
        .num_columns(2)
        .spacing([20.0, 8.0])
        .show(ui, |ui| {
            ui.label("HUD Scale");
            if ui
                .add(egui::Slider::new(&mut hud.hud_scale, 0.75..=1.5))
                .changed()
            {
                let _ = cvars.set_f32("cg_hudScale", hud.hud_scale);
            }
            ui.end_row();

            ui.label("Show Crosshair");
            ui.checkbox(&mut hud.crosshair.visible, "Enabled");
            ui.end_row();

            ui.label("Crosshair Arm Size");
            if ui
                .add(egui::Slider::new(&mut hud.crosshair.size, 3.0..=30.0).suffix(" px"))
                .changed()
            {
                let _ = cvars.set_f32("cg_crosshairSize", hud.crosshair.size);
            }
            ui.end_row();

            ui.label("Crosshair Thickness");
            ui.add(egui::Slider::new(&mut hud.crosshair.thickness, 1.0..=6.0).suffix(" px"));
            ui.end_row();

            ui.label("Center Gap");
            ui.add(egui::Slider::new(&mut hud.crosshair.gap, 0.0..=20.0).suffix(" px"));
            ui.end_row();

            ui.label("Center Dot");
            ui.checkbox(&mut hud.crosshair.center_dot, "Show Dot");
            ui.end_row();

            ui.label("Dynamic Weapon Spread");
            ui.checkbox(&mut hud.crosshair.dynamic_spread, "Pulse on Fire/Move");
            ui.end_row();

            ui.label("Crosshair Color Preset");
            ui.horizontal(|ui| {
                for (name, color) in [
                    ("Gold", Color::srgba_u8(0xd8, 0xae, 0x48, 235)),
                    ("Green", Color::srgba_u8(0x4e, 0xe0, 0x4e, 235)),
                    ("Cyan", Color::srgba_u8(0x40, 0xe8, 0xf0, 235)),
                    ("Red", Color::srgba_u8(0xe8, 0x38, 0x30, 235)),
                    ("White", Color::srgba_u8(0xf4, 0xf2, 0xe8, 235)),
                ] {
                    if ui.button(name).clicked() {
                        hud.crosshair.color = color;
                        let _ = cvars.set("cg_crosshairColor", &name.to_ascii_lowercase());
                    }
                }
            });
            ui.end_row();
        });
}

fn render_import_tab(
    ui: &mut egui::Ui,
    draft: &mut SettingsDraft,
    cvars: &mut CvarRegistry,
    binds: &mut KeyBindTable,
    input: &mut InputSettings,
) {
    ui.label(
        egui::RichText::new("IMPORT CLASSIC ETCONFIG.CFG")
            .strong()
            .color(egui_colors::ACCENT_GOLD),
    );
    ui.label(
        egui::RichText::new(
            "Safely imports compatible W:ET / ET:Legacy keybinds, player name, mouse sensitivity, FOV, and audio cvars while ignoring legacy OpenGL & PunkBuster settings.",
        )
        .size(12.0)
        .color(egui_colors::TEXT_MUTED),
    );
    ui.add_space(6.0);

    ui.horizontal(|ui| {
        ui.label("Config File Path:");
        ui.add(
            egui::TextEdit::singleline(&mut draft.import_path)
                .desired_width(360.0)
                .hint_text("~/.etlegacy/etmain/profiles/<name>/etconfig.cfg"),
        );
        if ui.button("Load & Import File").clicked() {
            match std::fs::read_to_string(draft.import_path.trim()) {
                Ok(contents) => {
                    let report = import_etconfig_cfg(&contents, cvars, binds);
                    input.sync_from_cvars(cvars);
                    draft.import_status =
                        "Successfully loaded and imported etconfig.cfg.".to_owned();
                    draft.last_import_report = Some(report);
                }
                Err(err) => {
                    draft.import_status = format!("Could not read file: {err}");
                }
            }
        }
    });

    ui.add_space(8.0);
    ui.label("Or paste `etconfig.cfg` snippet below:");
    egui::ScrollArea::vertical()
        .max_height(150.0)
        .show(ui, |ui| {
            ui.add(
                egui::TextEdit::multiline(&mut draft.import_text)
                    .font(egui::TextStyle::Monospace)
                    .desired_width(f32::INFINITY)
                    .desired_rows(6),
            );
        });

    if ui
        .add(
            egui::Button::new(
                egui::RichText::new("Import Pasted Config")
                    .strong()
                    .color(egui_colors::BG_DARK),
            )
            .fill(egui_colors::ACCENT_GOLD),
        )
        .clicked()
    {
        let report = import_etconfig_cfg(&draft.import_text, cvars, binds);
        input.sync_from_cvars(cvars);
        draft.import_status = "Imported pasted etconfig.cfg.".to_owned();
        draft.last_import_report = Some(report);
    }

    if !draft.import_status.is_empty() {
        ui.add_space(4.0);
        ui.label(egui::RichText::new(&draft.import_status).color(egui_colors::ACCENT_COMPATIBLE));
    }

    if let Some(report) = &draft.last_import_report {
        ui.separator();
        ui.label(
            egui::RichText::new(format!(
                "Imported {} cvars, {} binds ({} unbinds). Skipped {} legacy cvars, {} unknown keys.",
                report.imported_cvars,
                report.imported_binds,
                report.unbinds_applied,
                report.skipped_cvars.len(),
                report.skipped_keys.len()
            ))
            .monospace()
            .size(12.0),
        );
    }
}

// ---------------------------------------------------------------------------------------------
// #89: categorised keybinds, Display / Network / Game / Downloads / Screenshots / Console tabs.
// ---------------------------------------------------------------------------------------------

/// Categorised bindable actions (`etmain/ui/options_controls_*.menu`); covers every command
/// bound by [`KeyBindTable::default_et`].
pub const KEYBIND_CATEGORIES: &[(&str, &[(&str, &str)])] = &[
    (
        "Move",
        &[
            ("Forward", "+forward"),
            ("Back", "+back"),
            ("Move Left", "+moveleft"),
            ("Move Right", "+moveright"),
            ("Lean Left", "+leanleft"),
            ("Lean Right", "+leanright"),
            ("Jump", "+moveup"),
            ("Crouch", "+movedown"),
            ("Prone", "+prone"),
            ("Walk", "+speed"),
            ("Sprint", "+sprint"),
        ],
    ),
    (
        "Weapons",
        &[
            ("Attack", "+attack"),
            ("Zoom", "+weapzoom"),
            ("Switch to Alternate", "weapalt"),
            ("Reload Weapon", "+reload"),
            ("Binoculars Zoom", "+zoom"),
            ("Use (Activate)", "+activate"),
            ("Drop Objective", "dropobj"),
            ("Selfkill", "kill"),
            ("Next Weapon", "weapnext"),
            ("Previous Weapon", "weapprev"),
            ("Slot 1 - Melee", "weaponbank 1"),
            ("Slot 2 - One Handed", "weaponbank 2"),
            ("Slot 3 - Two Handed", "weaponbank 3"),
            ("Slot 4 - Grenade", "weaponbank 4"),
            ("Slot 5 - Special 1", "weaponbank 5"),
            ("Slot 6 - Special 2", "weaponbank 6"),
            ("Slot 7 - Special 3", "weaponbank 7"),
            ("Slot 8 - Binoculars", "weaponbank 8"),
        ],
    ),
    (
        "Chat",
        &[
            ("Chat", "messagemode"),
            ("Team Chat", "messagemode2"),
            ("Fireteam Chat", "messagemode3"),
            ("Quick Chat", "mp_quickmessage"),
            ("Fireteam Quick Chat", "mp_fireteammsg"),
        ],
    ),
    (
        "Fireteam",
        &[
            ("Fire-Team Admin", "mp_fireteamadmin"),
            ("Select All Members", "selectbuddy -2"),
            ("Deselect All Members", "selectbuddy -1"),
            ("Select Member #1", "selectbuddy 0"),
            ("Select Member #2", "selectbuddy 1"),
            ("Select Member #3", "selectbuddy 2"),
            ("Select Member #4", "selectbuddy 3"),
            ("Select Member #5", "selectbuddy 4"),
            ("Select Member #6", "selectbuddy 5"),
        ],
    ),
    (
        "Popups & Menus",
        &[
            ("Show Scores", "+scores"),
            ("Show Limbo Menu", "OpenLimboMenu"),
            ("Show Command Map", "+mapexpand"),
            ("Compass Map Zoom In", "MapZoomIn"),
            ("Compass Map Zoom Out", "MapZoomOut"),
            ("Player Stats", "+stats"),
            ("Top Shots", "+topshots"),
            ("Objectives", "+objectives"),
            ("Team Selection", "teammenu"),
            ("Class Selection", "classmenu"),
            ("Spawn Selection", "spawnmenu"),
            ("Call Vote Menu", "callvotemenu"),
        ],
    ),
    (
        "Miscellaneous",
        &[
            ("Vote Yes", "vote yes"),
            ("Vote No", "vote no"),
            ("Ready", "ready"),
            ("Not Ready", "notready"),
            ("Take Screenshot", "autoScreenshot"),
            ("Record Replay", "toggleRecord"),
            ("Enemy Spawntimer Reset", "timerReset"),
            ("Console", "toggleconsole"),
        ],
    ),
];

/// Keys bound to `command` (ASCII case-insensitive), ordered by key name.
#[must_use]
pub fn keys_for_command(binds: &KeyBindTable, command: &str) -> Vec<InputKey> {
    binds
        .sorted_entries()
        .into_iter()
        .filter(|(_, cmd)| cmd.trim().eq_ignore_ascii_case(command))
        .map(|(key, _)| key)
        .collect()
}

/// Binds `key` as the `slot`-th key of `command`, replacing the key currently in that slot.
pub fn rebind_slot(binds: &mut KeyBindTable, command: &str, slot: usize, key: InputKey) {
    let keys = keys_for_command(binds, command);
    if keys.contains(&key.canonical()) {
        return;
    }
    if let Some(&old) = keys.get(slot) {
        binds.unbind(old);
    }
    binds.bind(key, command);
}

/// Unbinds every key bound to `command`.
pub fn clear_command(binds: &mut KeyBindTable, command: &str) {
    for key in keys_for_command(binds, command) {
        binds.unbind(key);
    }
}

/// Registers settings cvars not owned by another module.
pub fn register_settings_cvars(reg: &mut CvarRegistry) {
    for (name, default, flags) in [
        ("cl_wwwDownload", "1", CvarFlags::ARCHIVE),
        ("cg_autoswitch", "1", CvarFlags::ARCHIVE),
        ("cg_autoFolders", "1", CvarFlags::ARCHIVE),
    ] {
        let _ = reg.register(name, default, flags);
    }
}

/// Window mode choice of the Display tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayWindowMode {
    /// `r_fullscreen 0; r_noborder 0`.
    Windowed,
    /// `r_fullscreen 0; r_noborder 1`.
    Borderless,
    /// `r_fullscreen 1`.
    Fullscreen,
}

/// Unapplied Display tab values.
#[derive(Debug, Clone, PartialEq)]
pub struct DisplayDraft {
    /// `r_mode`.
    pub mode: i32,
    /// `r_customwidth`.
    pub custom_width: u32,
    /// `r_customheight`.
    pub custom_height: u32,
    /// Window mode.
    pub window_mode: DisplayWindowMode,
    /// Monitor index (`r_windowLocation`).
    pub monitor: usize,
    /// `r_centerWindow`.
    pub center: bool,
    /// `r_scale`.
    pub scale: f32,
}

impl DisplayDraft {
    /// Reads the current display cvars.
    #[must_use]
    pub fn from_cvars(reg: &CvarRegistry) -> Self {
        let v = VideoSettings::from_cvars(reg);
        Self {
            mode: v.mode,
            custom_width: v.custom.0,
            custom_height: v.custom.1,
            window_mode: if v.fullscreen {
                DisplayWindowMode::Fullscreen
            } else if v.noborder {
                DisplayWindowMode::Borderless
            } else {
                DisplayWindowMode::Windowed
            },
            monitor: v.monitor,
            center: v.center,
            scale: reg.get_f32("r_scale").unwrap_or(1.0),
        }
    }

    /// Writes the draft to the display cvars.
    pub fn write_cvars(&self, reg: &mut CvarRegistry) {
        let _ = reg.set_i32("r_mode", self.mode);
        let _ = reg.set("r_customwidth", &self.custom_width.to_string());
        let _ = reg.set("r_customheight", &self.custom_height.to_string());
        let (fullscreen, noborder) = match self.window_mode {
            DisplayWindowMode::Windowed => (0, 0),
            DisplayWindowMode::Borderless => (0, 1),
            DisplayWindowMode::Fullscreen => (1, 0),
        };
        let _ = reg.set_i32("r_fullscreen", fullscreen);
        let _ = reg.set_i32("r_noborder", noborder);
        let _ = reg.set_i32("r_centerWindow", i32::from(self.center));
        let (monitor, x, y) = parse_window_location(reg.get_str("r_windowLocation").unwrap_or(""));
        let location = if monitor == self.monitor {
            format!("{monitor},{x},{y}")
        } else {
            format!("{},-1,-1", self.monitor)
        };
        let _ = reg.set("r_windowLocation", &location);
        let _ = reg.set("r_scale", &format!("{:.2}", self.scale.clamp(0.2, 4.0)));
    }
}

fn monitor_names(
    monitors: &Query<(
        Entity,
        &bevy::window::Monitor,
        Has<bevy::window::PrimaryMonitor>,
    )>,
) -> Vec<String> {
    let ordered = video::order_monitors(
        monitors
            .iter()
            .map(|(e, m, primary)| (e, m.physical_position, primary))
            .collect(),
    );
    ordered
        .into_iter()
        .enumerate()
        .filter_map(|(i, e)| {
            let (_, m, primary) = monitors.get(e).ok()?;
            Some(format!(
                "{i}: {} ({}x{}){}",
                m.name.as_deref().unwrap_or("Display"),
                m.physical_width,
                m.physical_height,
                if primary { " — primary" } else { "" }
            ))
        })
        .collect()
}

/// Connection presets: `(label, rate, snaps, cl_maxpackets)`.
pub const NETWORK_PRESETS: &[(&str, i32, i32, i32)] = &[
    ("Modem", 5000, 20, 30),
    ("ISDN", 10000, 20, 40),
    ("DSL / Cable", 25000, 20, 60),
    ("Fibre / LAN", 90000, 40, 125),
];

/// Applies a [`NETWORK_PRESETS`] entry.
pub fn apply_network_preset(reg: &mut CvarRegistry, index: usize) {
    if let Some(&(_, rate, snaps, maxpackets)) = NETWORK_PRESETS.get(index) {
        let _ = reg.set_i32("rate", rate);
        let _ = reg.set_i32("snaps", snaps);
        let _ = reg.set_i32("cl_maxpackets", maxpackets);
    }
}

fn section(ui: &mut egui::Ui, text: &str) {
    ui.label(
        egui::RichText::new(text)
            .strong()
            .color(egui_colors::ACCENT_GOLD),
    );
}

fn cvar_checkbox(ui: &mut egui::Ui, reg: &mut CvarRegistry, name: &str, label: &str) {
    let mut on = reg.get_i32(name).unwrap_or(0) != 0;
    if ui.checkbox(&mut on, label).changed() {
        let _ = reg.set_i32(name, i32::from(on));
    }
}

fn cvar_slider_i32(
    ui: &mut egui::Ui,
    reg: &mut CvarRegistry,
    name: &str,
    range: std::ops::RangeInclusive<i32>,
) {
    let mut v = reg.get_i32(name).unwrap_or(*range.start());
    if ui.add(egui::Slider::new(&mut v, range)).changed() {
        let _ = reg.set_i32(name, v);
    }
}

fn cvar_slider_f32(
    ui: &mut egui::Ui,
    reg: &mut CvarRegistry,
    name: &str,
    range: std::ops::RangeInclusive<f32>,
) {
    let mut v = reg.get_f32(name).unwrap_or(*range.start());
    if ui.add(egui::Slider::new(&mut v, range)).changed() {
        let _ = reg.set(name, &format!("{v:.2}"));
    }
}

fn cvar_choice(ui: &mut egui::Ui, reg: &mut CvarRegistry, name: &str, choices: &[(&str, i32)]) {
    let current = reg.get_i32(name).unwrap_or(0);
    let label = choices
        .iter()
        .find(|(_, v)| *v == current)
        .map_or_else(|| current.to_string(), |(l, _)| (*l).to_owned());
    egui::ComboBox::from_id_salt(format!("settings_choice_{name}"))
        .selected_text(label)
        .show_ui(ui, |ui| {
            for &(l, v) in choices {
                if ui.selectable_label(current == v, l).clicked() {
                    let _ = reg.set_i32(name, v);
                }
            }
        });
}

#[allow(clippy::too_many_lines)]
fn render_display_tab(
    ui: &mut egui::Ui,
    draft: &mut SettingsDraft,
    cvars: &mut CvarRegistry,
    video: Option<&mut VideoState>,
    now: f64,
    monitors: &[String],
) {
    let display = draft
        .display
        .get_or_insert_with(|| DisplayDraft::from_cvars(cvars));
    section(ui, "RESOLUTION & WINDOW");
    egui::Grid::new("settings_display_grid")
        .num_columns(2)
        .spacing([20.0, 8.0])
        .show(ui, |ui| {
            ui.label("Resolution (r_mode)");
            egui::ComboBox::from_id_salt("settings_r_mode")
                .selected_text(mode_label(display.mode))
                .width(220.0)
                .show_ui(ui, |ui| {
                    for mode in -2..=20 {
                        ui.selectable_value(&mut display.mode, mode, mode_label(mode));
                    }
                });
            ui.end_row();

            if display.mode == -1 {
                ui.label("Custom size");
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut display.custom_width).range(320..=7680));
                    ui.label("x");
                    ui.add(egui::DragValue::new(&mut display.custom_height).range(240..=4320));
                });
                ui.end_row();
            }

            ui.label("Window mode");
            ui.horizontal(|ui| {
                ui.radio_value(
                    &mut display.window_mode,
                    DisplayWindowMode::Windowed,
                    "Windowed",
                );
                ui.radio_value(
                    &mut display.window_mode,
                    DisplayWindowMode::Borderless,
                    "Borderless",
                );
                ui.radio_value(
                    &mut display.window_mode,
                    DisplayWindowMode::Fullscreen,
                    "Fullscreen",
                );
            });
            ui.end_row();

            ui.label("Monitor");
            let current = monitors
                .get(display.monitor)
                .cloned()
                .unwrap_or_else(|| format!("{}", display.monitor));
            egui::ComboBox::from_id_salt("settings_monitor")
                .selected_text(current)
                .width(220.0)
                .show_ui(ui, |ui| {
                    for (i, name) in monitors.iter().enumerate() {
                        ui.selectable_value(&mut display.monitor, i, name);
                    }
                });
            ui.end_row();

            ui.label("Center window (r_centerWindow)");
            ui.checkbox(&mut display.center, "");
            ui.end_row();

            ui.label("Render scale (r_scale)");
            ui.add(egui::Slider::new(&mut display.scale, 0.2..=4.0))
                .on_hover_text("Scales the 3D render resolution (HiDPI / supersampling).");
            ui.end_row();
        });

    ui.horizontal(|ui| {
        let changed = *display != DisplayDraft::from_cvars(cvars);
        if ui
            .add_enabled(
                changed,
                egui::Button::new(
                    egui::RichText::new("Apply")
                        .strong()
                        .color(egui_colors::BG_DARK),
                )
                .fill(egui_colors::ACCENT_GOLD),
            )
            .clicked()
        {
            let previous = snapshot_video_cvars(cvars);
            display.write_cvars(cvars);
            if let Some(video) = video {
                video.begin_change(cvars, previous, now);
            }
        } else if ui.button("vid_restart").clicked()
            && let Some(video) = video
        {
            video.restart_requested = true;
        }
        if ui.button("Reset").clicked() {
            *display = DisplayDraft::from_cvars(cvars);
        }
    });
    ui.label(
        egui::RichText::new(format!(
            "Changes revert after {} s unless you keep them.",
            video::CONFIRM_SECONDS
        ))
        .size(11.5)
        .color(egui_colors::TEXT_MUTED),
    );

    ui.separator();
    section(ui, "FRAME PACING");
    egui::Grid::new("settings_pacing_grid")
        .num_columns(2)
        .spacing([20.0, 8.0])
        .show(ui, |ui| {
            ui.label("Vertical sync (r_swapInterval)");
            cvar_checkbox(ui, cvars, "r_swapInterval", "Enabled");
            ui.end_row();
            ui.label("FPS cap (com_maxfps)");
            ui.horizontal(|ui| {
                cvar_choice(
                    ui,
                    cvars,
                    "com_maxfps",
                    &[
                        ("43", 43),
                        ("76", 76),
                        ("125", 125),
                        ("250", 250),
                        ("333", 333),
                        ("Unlimited", 0),
                    ],
                );
                cvar_slider_i32(ui, cvars, "com_maxfps", 0..=1000);
            });
            ui.end_row();
        });

    ui.separator();
    section(ui, "GAMMA CALIBRATION");
    egui::Grid::new("settings_gamma_grid")
        .num_columns(2)
        .spacing([20.0, 8.0])
        .show(ui, |ui| {
            ui.label("Gamma (r_gamma)");
            cvar_slider_f32(ui, cvars, "r_gamma", 0.5..=3.0);
            ui.end_row();
            ui.label("Intensity (r_intensity)");
            cvar_slider_f32(ui, cvars, "r_intensity", 1.0..=1.5);
            ui.end_row();
        });
    let gamma = cvars.get_f32("r_gamma").unwrap_or(1.0).clamp(0.5, 3.0);
    ui.label(
        egui::RichText::new("Raise gamma until the left square is barely visible and the right one is not washed out.")
            .size(11.5)
            .color(egui_colors::TEXT_MUTED),
    );
    let (rect, _) = ui.allocate_exact_size(egui::vec2(300.0, 60.0), egui::Sense::hover());
    let shade = |v: f32| {
        let g = (v.powf(1.0 / gamma) * 255.0).round().clamp(0.0, 255.0) as u8;
        egui::Color32::from_gray(g)
    };
    ui.painter().rect_filled(rect, 0.0, egui::Color32::BLACK);
    let w = rect.width() / 2.0;
    for (i, (outer, inner)) in [(0.0, 0.02), (1.0, 0.92)].into_iter().enumerate() {
        let r = egui::Rect::from_min_size(
            rect.min + egui::vec2(w * i as f32, 0.0),
            egui::vec2(w, rect.height()),
        );
        ui.painter().rect_filled(r, 0.0, shade(outer));
        ui.painter().rect_filled(r.shrink(18.0), 0.0, shade(inner));
    }
}

fn render_network_tab(ui: &mut egui::Ui, cvars: &mut CvarRegistry) {
    section(ui, "CONNECTION PRESETS");
    ui.horizontal(|ui| {
        for (i, (label, ..)) in NETWORK_PRESETS.iter().enumerate() {
            if ui.button(*label).clicked() {
                apply_network_preset(cvars, i);
            }
        }
    });
    ui.add_space(6.0);
    egui::Grid::new("settings_net_grid")
        .num_columns(2)
        .spacing([20.0, 8.0])
        .show(ui, |ui| {
            ui.label("Rate (bytes/s)");
            cvar_slider_i32(ui, cvars, "rate", 4000..=90000);
            ui.end_row();
            ui.label("Snapshots (snaps)");
            cvar_slider_i32(ui, cvars, "snaps", 10..=40);
            ui.end_row();
            ui.label("Max packets (cl_maxpackets)");
            cvar_slider_i32(ui, cvars, "cl_maxpackets", 15..=125);
            ui.end_row();
            ui.label("Time nudge (cl_timeNudge)");
            cvar_slider_i32(ui, cvars, "cl_timeNudge", -50..=50);
            ui.end_row();
            ui.label("Packet duplication (cl_packetdup)");
            cvar_choice(
                ui,
                cvars,
                "cl_packetdup",
                &[("No", 0), ("x1", 1), ("x2", 2)],
            );
            ui.end_row();
        });
}

fn render_game_tab(ui: &mut egui::Ui, cvars: &mut CvarRegistry) {
    section(ui, "PLAYER");
    ui.horizontal(|ui| {
        ui.label("Name");
        let mut name = cvars.get_str("name").unwrap_or_default().to_owned();
        if ui
            .add(egui::TextEdit::singleline(&mut name).desired_width(220.0))
            .changed()
        {
            let _ = cvars.set("name", &name);
        }
        ui.label("Preview:");
        label_quake_colored(ui, &name);
    });
    ui.add_space(6.0);
    egui::Grid::new("settings_game_grid")
        .num_columns(2)
        .spacing([20.0, 8.0])
        .show(ui, |ui| {
            ui.label("Always run (cl_run)");
            cvar_checkbox(ui, cvars, "cl_run", "Enabled");
            ui.end_row();
            ui.label("Weapon autoswitch (cg_autoswitch)");
            cvar_choice(
                ui,
                cvars,
                "cg_autoswitch",
                &[
                    ("Off", 0),
                    ("Always", 1),
                    ("If new", 2),
                    ("If better", 3),
                    ("New or better", 4),
                ],
            );
            ui.end_row();
            ui.label("Auto reload (cg_autoReload)");
            cvar_checkbox(ui, cvars, "cg_autoReload", "Enabled");
            ui.end_row();
            ui.label("End of round (cg_autoAction)");
            ui.horizontal(|ui| {
                let mut flags = cvars.get_i32("cg_autoAction").unwrap_or(0);
                let mut changed = false;
                for (bit, label) in [(1, "Record demo"), (2, "Screenshot"), (4, "Save stats")] {
                    let mut on = flags & bit != 0;
                    if ui.checkbox(&mut on, label).changed() {
                        flags = if on { flags | bit } else { flags & !bit };
                        changed = true;
                    }
                }
                if changed {
                    let _ = cvars.set_i32("cg_autoAction", flags);
                }
            });
            ui.end_row();
        });
}

fn render_downloads_tab(ui: &mut egui::Ui, cvars: &mut CvarRegistry) {
    section(ui, "DOWNLOADS");
    cvar_checkbox(
        ui,
        cvars,
        "cl_allowDownload",
        "Download missing server files (cl_allowDownload)",
    );
    cvar_checkbox(
        ui,
        cvars,
        "cl_wwwDownload",
        "Use HTTP downloads when offered (cl_wwwDownload)",
    );
}

fn render_screenshots_tab(ui: &mut egui::Ui, cvars: &mut CvarRegistry) {
    section(ui, "SCREENSHOTS");
    egui::Grid::new("settings_shot_grid")
        .num_columns(2)
        .spacing([20.0, 8.0])
        .show(ui, |ui| {
            ui.label("Format (r_screenshotFormat)");
            cvar_choice(
                ui,
                cvars,
                "r_screenshotFormat",
                &[
                    ("TGA (lossless)", 0),
                    ("JPEG (lossy)", 1),
                    ("PNG (lossless)", 2),
                ],
            );
            ui.end_row();
            ui.label("JPEG quality");
            cvar_slider_i32(ui, cvars, "r_screenshotJpegQuality", 1..=100);
            ui.end_row();
            ui.label("Automatic screenshot at round end");
            let mut flags = cvars.get_i32("cg_autoAction").unwrap_or(0);
            let mut on = flags & 2 != 0;
            if ui.checkbox(&mut on, "cg_autoAction & 2").changed() {
                flags = if on { flags | 2 } else { flags & !2 };
                let _ = cvars.set_i32("cg_autoAction", flags);
            }
            ui.end_row();
            ui.label("Per-map folders (cg_autoFolders)");
            cvar_checkbox(ui, cvars, "cg_autoFolders", "Enabled");
            ui.end_row();
        });
}

fn render_console_tab(ui: &mut egui::Ui, cvars: &mut CvarRegistry) {
    section(ui, "CONSOLE");
    egui::Grid::new("settings_console_grid")
        .num_columns(2)
        .spacing([20.0, 8.0])
        .show(ui, |ui| {
            ui.label("Text scale (con_scale)");
            cvar_slider_f32(ui, cvars, "con_scale", 0.5..=3.0);
            ui.end_row();
            ui.label("Height (con_defaultHeight)");
            cvar_slider_f32(ui, cvars, "con_defaultHeight", 0.1..=1.0);
            ui.end_row();
            ui.label("Open speed (con_openspeed)");
            cvar_slider_f32(ui, cvars, "con_openspeed", 1.0..=10.0);
            ui.end_row();
            ui.label("Notify time (con_notifytime)");
            cvar_slider_f32(ui, cvars, "con_notifytime", 0.0..=15.0);
            ui.end_row();
            ui.label("Notify lines (con_numNotifies)");
            cvar_slider_i32(ui, cvars, "con_numNotifies", 0..=10);
            ui.end_row();
            ui.label("Clear input on close (con_autoclear)");
            cvar_checkbox(ui, cvars, "con_autoclear", "Enabled");
            ui.end_row();
            ui.label("Unknown commands chat (con_autochat)");
            cvar_checkbox(ui, cvars, "con_autochat", "Enabled");
            ui.end_row();
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_etconfig_cfg_imports_safe_cvars_and_binds_and_skips_legacy() {
        let cfg = r#"
// generated by ET, do not modify
unbindall
bind w "+forward"
bind MOUSE1 "+attack"
bind k "kill"
bind UNKNOWN_WEIRD_KEY "say hi"
seta name "^1Veteran^7Player"
seta sensitivity "1.85"
seta cg_fov "105"
seta s_sfxVolume "0.7"
seta r_glDriver "opengl32"
seta cl_punkbuster "1"
seta pb_cl_enable "1"
seta com_hunkmegs "56"
"#;
        let mut cvars = CvarStore::default().0;
        let mut binds = KeyBindTable::default_et();

        let report = import_etconfig_cfg(cfg, &mut cvars, &mut binds);
        assert_eq!(report.imported_cvars, 4);
        assert_eq!(report.imported_binds, 3);
        assert_eq!(report.unbinds_applied, 1);
        assert_eq!(report.skipped_keys, vec!["UNKNOWN_WEIRD_KEY".to_owned()]);
        assert_eq!(report.skipped_cvars.len(), 4);

        assert_eq!(cvars.get_str("name"), Some("^1Veteran^7Player"));
        assert!((cvars.get_f32("sensitivity").unwrap() - 1.85).abs() < 1e-5);
        assert_eq!(cvars.get_i32("cg_fov"), Some(105));
        assert_eq!(cvars.get("r_glDriver"), None);
        assert_eq!(cvars.get("pb_cl_enable"), None);

        assert_eq!(binds.get_by_name("w"), Some("+forward"));
        assert_eq!(binds.get_by_name("MOUSE1"), Some("+attack"));
        assert_eq!(binds.get_by_name("k"), Some("kill"));
        // Previous default binds were cleared by `unbindall`.
        assert_eq!(binds.get_by_name("l"), None);
    }

    #[test]
    fn keybind_categories_cover_every_default_bind() {
        let table = KeyBindTable::default_et();
        for (_, command) in table.sorted_entries() {
            assert!(
                KEYBIND_CATEGORIES
                    .iter()
                    .flat_map(|(_, actions)| actions.iter())
                    .any(|(_, c)| c.eq_ignore_ascii_case(command)),
                "default bind {command:?} has no remap row"
            );
        }
    }

    #[test]
    fn primary_secondary_rebind_and_clear() {
        let mut binds = KeyBindTable::empty();
        let a = InputKey::from_quake_name("a").unwrap();
        let b = InputKey::from_quake_name("b").unwrap();
        let c = InputKey::from_quake_name("c").unwrap();
        rebind_slot(&mut binds, "+zoom", 0, a);
        rebind_slot(&mut binds, "+zoom", 1, b);
        assert_eq!(keys_for_command(&binds, "+zoom"), vec![a, b]);
        rebind_slot(&mut binds, "+zoom", 0, c);
        assert_eq!(keys_for_command(&binds, "+zoom"), vec![b, c]);
        assert_eq!(binds.get(a), None, "old primary unbound");
        clear_command(&mut binds, "+zoom");
        assert!(keys_for_command(&binds, "+zoom").is_empty());
    }

    #[test]
    fn import_keeps_display_cvars_and_presets_apply() {
        let mut cvars = CvarStore::default().0;
        let mut binds = KeyBindTable::default_et();
        let report = import_etconfig_cfg(
            "seta r_mode \"-2\"\nseta r_noborder \"1\"\nseta r_customwidth \"1600\"\n",
            &mut cvars,
            &mut binds,
        );
        assert_eq!(report.imported_cvars, 3);
        assert_eq!(cvars.get_i32("r_mode"), Some(-2));
        assert_eq!(cvars.get_i32("r_noborder"), Some(1));

        apply_network_preset(&mut cvars, 3);
        assert_eq!(
            (
                cvars.get_i32("rate"),
                cvars.get_i32("snaps"),
                cvars.get_i32("cl_maxpackets")
            ),
            (Some(90000), Some(40), Some(125))
        );

        video::register_video_cvars(&mut cvars);
        let draft = DisplayDraft {
            window_mode: DisplayWindowMode::Borderless,
            ..DisplayDraft::from_cvars(&cvars)
        };
        draft.write_cvars(&mut cvars);
        assert_eq!(DisplayDraft::from_cvars(&cvars), draft);
        assert_eq!(
            (cvars.get_i32("r_fullscreen"), cvars.get_i32("r_noborder")),
            (Some(0), Some(1))
        );
    }
}
