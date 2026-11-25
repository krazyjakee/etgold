//! Settings UI (Graphics Presets, 5 Audio Buses, Controls/Keybind Remapper, HUD) and
//! `etconfig.cfg` Importer (Issue #34).

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use etgold_cvar::{ConfigCommand, CvarFlags, CvarRegistry, parse_cfg};

use crate::input::{BindKeyInput, InputKey, InputSettings, KeyBindTable, PadKeyInput};
use crate::ui::state::{
    CvarStore, GraphicsPreset, GraphicsPresetChangedEvent, HudViewModel, UiOverlays,
};
use crate::ui::theme::egui_colors;

/// Active tab inside the Settings modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    /// Graphics presets, shadows, SSAO, bloom, AA, water, particles, FOV.
    #[default]
    Graphics,
    /// Five independent audio bus sliders (Master, SFX, Music, Voice, UI).
    Audio,
    /// Mouse sensitivity, raw input, and interactive keybind remapper.
    Controls,
    /// HUD scale and crosshair customization.
    Hud,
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
        "r_custom",
        "r_mode",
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
        .or_else(|| pad_keys.0.get_just_pressed().next().map(|&pad| InputKey::Pad(pad)));

    if let Some(key) = captured {
        binds.bind(key, target_cmd);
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
        .default_size([720.0, 520.0])
        .show(ctx, |ui| {
            // Tab strip
            ui.horizontal(|ui| {
                for (tab, label) in [
                    (SettingsTab::Graphics, "Graphics"),
                    (SettingsTab::Audio, "Audio (5 Buses)"),
                    (SettingsTab::Controls, "Mouse & Keybinds"),
                    (SettingsTab::Hud, "HUD & Crosshair"),
                    (SettingsTab::ConfigImport, "Import etconfig.cfg"),
                ] {
                    if ui
                        .selectable_label(draft.active_tab == tab, label)
                        .clicked()
                    {
                        draft.active_tab = tab;
                    }
                }
            });
            ui.separator();

            match draft.active_tab {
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
                "Press any key or mouse button to bind '{cmd}' (Esc to cancel)..."
            ))
            .strong()
            .color(egui_colors::ACCENT_GOLD),
        );
    }

    const CORE_ACTIONS: &[(&str, &str)] = &[
        ("Move Forward", "+forward"),
        ("Move Backward", "+back"),
        ("Strafe Left", "+moveleft"),
        ("Strafe Right", "+moveright"),
        ("Jump", "+moveup"),
        ("Crouch", "+movedown"),
        ("Prone", "+prone"),
        ("Sprint", "+sprint"),
        ("Lean Left", "+leanleft"),
        ("Lean Right", "+leanright"),
        ("Primary Fire", "+attack"),
        ("Alt Fire / WeapAlt", "weapalt"),
        ("Reload", "+reload"),
        ("Activate / Use", "+activate"),
        ("Limbo Menu", "OpenLimboMenu"),
        ("Scoreboard", "+scores"),
        ("Quick Voice (vsay)", "mp_quickmessage"),
        ("Vote Yes", "vote yes"),
        ("Vote No", "vote no"),
    ];

    egui::ScrollArea::vertical()
        .max_height(220.0)
        .show(ui, |ui| {
            egui::Grid::new("keybind_remapper_grid")
                .num_columns(3)
                .striped(true)
                .spacing([16.0, 4.0])
                .show(ui, |ui| {
                    for &(label, command) in CORE_ACTIONS {
                        ui.label(label);
                        let key_label = binds
                            .key_for_command(command)
                            .map_or("---", InputKey::to_quake_name);
                        ui.label(
                            egui::RichText::new(key_label)
                                .monospace()
                                .color(egui_colors::ACCENT_GOLD),
                        );
                        let is_listening = draft.listening_for_command.as_deref() == Some(command);
                        if ui
                            .button(if is_listening {
                                "Listening..."
                            } else {
                                "Rebind"
                            })
                            .clicked()
                        {
                            draft.listening_for_command = Some(command.to_owned());
                        }
                        ui.end_row();
                    }
                });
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
}
