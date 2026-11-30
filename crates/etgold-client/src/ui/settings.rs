//! ET:Legacy-styled Options UI: grouped category navigation (**GAME**, **VIEW / HUD**,
//! **CONTROLS**, **SYSTEM** [Graphics, Display, Audio, Network, Downloads, Screenshots, Console],
//! **IMPORT CONFIG**), live two-way `CvarStore` sync, 5-bus audio mixer, `m_pitch` Invert-Y,
//! primary/secondary keybind remapper, stock & custom crosshair controls, and `etconfig.cfg`
//! importer.

mod game_hud_tabs;
mod import;
mod keybinds;
mod system_tabs;
#[cfg(test)]
mod tests;
mod visual_lab;

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use bevy_seedling::platform::cpal::default_host_enumerator;
use etgold_cvar::{CvarFlags, CvarRegistry};

use crate::bridge::ClientGameSession;
use crate::input::{ControllerRumbleQueue, GamepadTelemetry, InputSettings, KeyBindTable};
use crate::render::visual_lab::VisualLabDiagnostics;
use crate::render::{
    RenderAntiAliasing, RenderSettings, VisualPreset, write_preset_graphics_cvars,
};
use crate::ui::controller_ui::{self, ControllerUiState};
use crate::ui::crosshair::parse_et_color;
use crate::ui::hd_textures::{self, HdTextures};
use crate::ui::hud_layout::HudLayout;
use crate::ui::state::{
    CvarStore, GraphicsPreset, GraphicsPresetChangedEvent, HudViewModel, UiOverlays, UiScreen,
};
use crate::ui::theme::{
    egui_colors, et_cancel_button, et_ingame_frame, et_subwindow, et_tab_button, et_titlebar,
};
use crate::ui::video::VideoState;

pub use import::{
    EtConfigImportReport, MAX_IMPORT_EXEC_DEPTH, import_etconfig_cfg, import_etconfig_cfg_with,
    import_exec_resolver,
};
pub use keybinds::{
    KEYBIND_CATEGORIES, capture_keybind_remap_system, clear_command, clear_keyboard_command,
    keyboard_keys_for_command, keys_for_command, rebind_slot,
};
pub use system_tabs::{DisplayDraft, DisplayWindowMode, NETWORK_PRESETS, apply_network_preset};

use game_hud_tabs::{render_game_tab, render_hud_tab};
use import::render_import_tab;
use keybinds::render_controls_tab;
use system_tabs::{
    monitor_names, render_audio_tab, render_console_tab, render_display_tab, render_downloads_tab,
    render_graphics_tab, render_network_tab, render_screenshots_tab,
};

/// Top-level grouped Options navigation categories matching W:ET / ET:Legacy `options*.menu`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsCategory {
    /// Player name, movement, weapon autoswitch/autoreload, end-of-round auto actions.
    Game,
    /// HUD scale and stock/custom crosshair configuration.
    ViewHud,
    /// Mouse sensitivity, raw input, Invert-Y (`m_pitch`), and keybind remapper.
    Controls,
    /// Graphics, Display, Audio, Network, Downloads, Screenshots, Console.
    #[default]
    System,
    /// Legacy `etconfig.cfg` importer & summary report.
    ImportConfig,
}

impl SettingsCategory {
    /// Uppercase ET:Legacy sidebar label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Game => "GAME",
            Self::ViewHud => "VIEW / HUD",
            Self::Controls => "CONTROLS",
            Self::System => "SYSTEM",
            Self::ImportConfig => "IMPORT CONFIG",
        }
    }

    /// Default [`SettingsTab`] selected when clicking this category.
    #[must_use]
    pub const fn default_tab(
        self,
        last_system_tab: SettingsTab,
        last_controls_tab: SettingsTab,
    ) -> SettingsTab {
        match self {
            Self::Game => SettingsTab::Game,
            Self::ViewHud => SettingsTab::Hud,
            Self::Controls => last_controls_tab,
            Self::System => last_system_tab,
            Self::ImportConfig => SettingsTab::ConfigImport,
        }
    }
}

/// Active page inside the Options window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    /// Resolution, window mode, monitor, render scale, vsync / FPS cap, gamma.
    Display,
    /// Graphics presets, shadows, SSAO, bloom, AA, water, particles, FOV.
    #[default]
    Graphics,
    /// Opt-in M7 experimental visual enhancements & custom-map diagnostics (`#187`).
    VisualLab,
    /// Five independent audio buses, output device (`s_device`), and focus-mute toggles.
    Audio,
    /// Mouse sensitivity, raw input, Invert-Y, and interactive keybind remapper.
    Controls,
    /// Gamepad / controller options, presets, deadzones, curve & interactive visual controller.
    Controller,
    /// HUD scale and stock/custom crosshair customization.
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

impl SettingsTab {
    /// Sub-pages grouped under [`SettingsCategory::Controls`].
    pub const CONTROLS_TABS: [Self; 2] = [Self::Controls, Self::Controller];

    /// Sub-pages grouped under [`SettingsCategory::System`].
    pub const SYSTEM_TABS: [Self; 8] = [
        Self::Graphics,
        Self::VisualLab,
        Self::Display,
        Self::Audio,
        Self::Network,
        Self::Downloads,
        Self::Screenshots,
        Self::Console,
    ];

    /// Owning top-level [`SettingsCategory`].
    #[must_use]
    pub const fn category(self) -> SettingsCategory {
        match self {
            Self::Game => SettingsCategory::Game,
            Self::Hud => SettingsCategory::ViewHud,
            Self::Controls | Self::Controller => SettingsCategory::Controls,
            Self::ConfigImport => SettingsCategory::ImportConfig,
            Self::Graphics
            | Self::VisualLab
            | Self::Display
            | Self::Audio
            | Self::Network
            | Self::Downloads
            | Self::Screenshots
            | Self::Console => SettingsCategory::System,
        }
    }

    /// Short display label for the sidebar / breadcrumb.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Graphics => "Graphics",
            Self::VisualLab => "Visual Lab",
            Self::Display => "Display",
            Self::Audio => "Audio",
            Self::Controls => "Mouse & Keys",
            Self::Controller => "Controller",
            Self::Hud => "View / HUD",
            Self::Game => "Game",
            Self::Network => "Network",
            Self::Downloads => "Downloads",
            Self::Screenshots => "Screenshots",
            Self::Console => "Console",
            Self::ConfigImport => "Import Config",
        }
    }

    /// Breadcrumb string shown in the Options titlebar.
    #[must_use]
    pub const fn breadcrumb(self) -> &'static str {
        match self {
            Self::Game => "GAME",
            Self::Hud => "VIEW / HUD",
            Self::Controls => "CONTROLS  >  MOUSE & KEYS",
            Self::Controller => "CONTROLS  >  CONTROLLER",
            Self::Graphics => "SYSTEM  >  GRAPHICS",
            Self::VisualLab => "SYSTEM  >  VISUAL LAB (EXPERIMENTAL)",
            Self::Display => "SYSTEM  >  DISPLAY",
            Self::Audio => "SYSTEM  >  AUDIO",
            Self::Network => "SYSTEM  >  NETWORK",
            Self::Downloads => "SYSTEM  >  DOWNLOADS",
            Self::Screenshots => "SYSTEM  >  SCREENSHOTS",
            Self::Console => "SYSTEM  >  CONSOLE",
            Self::ConfigImport => "IMPORT CONFIG",
        }
    }

    /// Parses a CLI tab name (`--options-tab visual_lab`): the sidebar label or variant name,
    /// case-insensitive, ignoring spaces, `-`, `_` and `/`.
    #[must_use]
    pub fn from_arg(raw: &str) -> Option<Self> {
        let key: String = raw
            .chars()
            .filter(|c| !matches!(c, ' ' | '-' | '_' | '/'))
            .collect::<String>()
            .to_ascii_lowercase();
        let all = [
            Self::Display,
            Self::Graphics,
            Self::VisualLab,
            Self::Audio,
            Self::Controls,
            Self::Controller,
            Self::Hud,
            Self::Network,
            Self::Game,
            Self::Downloads,
            Self::Screenshots,
            Self::Console,
            Self::ConfigImport,
        ];
        all.into_iter().find(|tab| {
            let label: String = tab
                .label()
                .chars()
                .filter(|c| !matches!(c, ' ' | '-' | '_' | '/' | '&'))
                .collect::<String>()
                .to_ascii_lowercase();
            label == key || format!("{tab:?}").to_ascii_lowercase() == key
        })
    }

    /// Opens this tab in `draft` (remembering it as the last System / Controls sub-page).
    pub fn open_in(self, draft: &mut SettingsDraft) {
        draft.active_tab = self;
        match self.category() {
            SettingsCategory::System => draft.last_system_tab = self,
            SettingsCategory::Controls => draft.last_controls_tab = self,
            _ => {}
        }
    }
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

    /// Parses an `r_antialiasing` cvar string (`off`/`0`, `fxaa`/`1`, `msaa4x`/`2`).
    #[must_use]
    pub fn from_cvar_str(value: &str) -> Option<Self> {
        match RenderAntiAliasing::parse_cvar(value)? {
            RenderAntiAliasing::Off => Some(Self::Off),
            RenderAntiAliasing::Fxaa => Some(Self::Fxaa),
            RenderAntiAliasing::Msaa4x => Some(Self::Msaa4x),
        }
    }
}

/// [`HudViewModel`].
#[derive(Resource, Debug, Clone)]
pub struct SettingsDraft {
    /// Active page in the Options window.
    pub active_tab: SettingsTab,
    /// Most recently viewed sub-page under [`SettingsCategory::Controls`].
    pub last_controls_tab: SettingsTab,
    /// Most recently viewed sub-page under [`SettingsCategory::System`].
    pub last_system_tab: SettingsTab,
    /// Transient visual controller interaction / remap state.
    pub controller: ControllerUiState,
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
    /// `s_muteWhenUnfocused`: mute audio while the window loses focus.
    pub mute_when_unfocused: bool,
    /// `s_muteWhenMinimized`: mute audio while the window is minimized/occluded.
    pub mute_when_minimized: bool,
    /// `s_device`: selected audio output device (`""` = system default).
    pub audio_device: String,
    /// Cached enumerated audio output devices `(cvar_value, display_label)`.
    pub available_audio_devices: Vec<(String, String)>,

    /// Action currently awaiting a key press in the interactive keybind remapper.
    pub listening_for_command: Option<String>,
    /// Which key of that action is being rebound (`0` = primary, `1` = secondary).
    pub listening_slot: usize,
    /// Set for the frame in which Esc cancelled a pending remap, so the same Esc press does not
    /// also close the Options window once listening has already been cleared.
    pub remap_cancelled_by_escape: bool,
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
    /// Whether [`Self::import_status`] represents an error (rendered in crimson red).
    pub import_error: bool,
    /// `HudLayout` profile names in `cg_altHud` index order (`0` = stock), refreshed each frame.
    pub hud_profiles: Vec<String>,
    /// Whether the in-game HUD editor (`edithud`) can be opened right now.
    pub hud_editor_available: bool,
    /// Set by the View & HUD page to open the HUD editor (`edithud`) and close Options.
    pub open_hud_editor: bool,
    /// `cl_lang` codes offered by the Game page language selector (refreshed on open).
    pub languages: Vec<String>,
}

impl Default for SettingsDraft {
    fn default() -> Self {
        Self {
            active_tab: SettingsTab::Graphics,
            last_controls_tab: SettingsTab::Controls,
            last_system_tab: SettingsTab::Graphics,
            controller: ControllerUiState::default(),
            preset: GraphicsPreset::EtGold,
            shadow_quality: 3,
            ssao_enabled: true,
            bloom_intensity: 0.18,
            anti_aliasing: AntiAliasingMode::Fxaa,
            water_quality: 2,
            particle_quality: 3,
            fov_deg: 95,
            master_volume: 0.85,
            sfx_volume: 0.9,
            music_volume: 0.45,
            voice_volume: 1.0,
            ui_volume: 0.75,
            mute_when_unfocused: false,
            mute_when_minimized: true,
            audio_device: String::new(),
            available_audio_devices: Vec::new(),
            listening_for_command: None,
            listening_slot: 0,
            remap_cancelled_by_escape: false,
            display: None,
            import_path: String::new(),
            import_text: String::new(),
            last_import_report: None,
            import_status: String::new(),
            import_error: false,
            hud_profiles: Vec::new(),
            hud_editor_available: false,
            open_hud_editor: false,
            languages: Vec::new(),
        }
    }
}

/// Resolves the effective master volume from `s_volume` (ET:Legacy / `etconfig.cfg`) and
/// `s_masterVolume`, preferring whichever was explicitly modified most recently.
#[must_use]
pub fn effective_master_volume(cvars: &CvarRegistry) -> f32 {
    let s_vol = cvars.get("s_volume");
    let s_master = cvars.get("s_masterVolume");
    let val = match (s_vol, s_master) {
        (Some(v), Some(m)) => {
            let v_changed = v.value() != v.reset_value();
            let m_changed = m.value() != m.reset_value();
            if v.modification_count() > m.modification_count() || (v_changed && !m_changed) {
                v.as_f32()
            } else {
                m.as_f32()
            }
        }
        (Some(v), None) => v.as_f32(),
        (None, Some(m)) => m.as_f32(),
        (None, None) => 0.85,
    };
    if val.is_finite() {
        val.clamp(0.0, 1.0)
    } else {
        0.85
    }
}

/// Enumerates host CPAL audio output devices as `(s_device_value, display_label)` entries.
#[must_use]
pub fn enumerate_audio_output_devices() -> Vec<(String, String)> {
    let mut out = vec![(String::new(), "System Default".to_owned())];
    for dev in default_host_enumerator().output_devices() {
        let id = dev.id.to_string();
        let value = dev.name.clone().unwrap_or_else(|| id.clone());
        let label = match (&dev.name, dev.is_default) {
            (Some(name), true) => format!("{name} (Default)"),
            (Some(name), false) => name.clone(),
            (None, true) => format!("{id} (Default)"),
            (None, false) => id,
        };
        if !out.iter().any(|(v, _)| v.eq_ignore_ascii_case(&value)) {
            out.push((value, label));
        }
    }
    out
}

impl SettingsDraft {
    /// Returns `true` when either the keyboard/mouse remapper or visual controller remapper is
    /// awaiting the next physical key/button press.
    #[must_use]
    pub const fn is_listening_for_remap(&self) -> bool {
        self.listening_for_command.is_some() || self.controller.is_listening()
    }

    /// Determines whether the 6 preset-controlled graphics options match `ET Gold`,
    /// `Classic`, or a `Custom` combination.
    #[must_use]
    pub fn detected_preset(&self) -> GraphicsPreset {
        if self.shadow_quality == 3
            && self.ssao_enabled
            && (self.bloom_intensity - 0.18).abs() < 0.005
            && self.anti_aliasing == AntiAliasingMode::Fxaa
            && self.water_quality == 2
            && self.particle_quality == 3
        {
            GraphicsPreset::EtGold
        } else if self.shadow_quality == 0
            && !self.ssao_enabled
            && self.bloom_intensity.abs() < 0.005
            && self.anti_aliasing == AntiAliasingMode::Off
            && self.water_quality == 0
            && self.particle_quality == 0
        {
            GraphicsPreset::Classic
        } else {
            GraphicsPreset::Custom
        }
    }

    fn update_preset_from_options(&mut self, cvars: &mut CvarRegistry) {
        self.preset = self.detected_preset();
        let _ = cvars.set("r_visualPreset", self.preset.cvar_value());
    }

    /// Synchronizes every editable field in [`SettingsDraft`] from the live [`CvarRegistry`].
    ///
    /// Called on startup/open and after `etconfig.cfg` import so the UI always mirrors live
    /// engine cvars and never holds stale hardcoded defaults.
    pub fn sync_from_cvars(&mut self, cvars: &CvarRegistry) {
        if let Some(v) = cvars.get_i32("r_shadowQuality") {
            self.shadow_quality = v.clamp(0, 3);
        }
        if let Some(v) = cvars.get_bool("r_ssao") {
            self.ssao_enabled = v;
        }
        if let Some(v) = cvars.get_f32("r_bloomIntensity").filter(|v| v.is_finite()) {
            self.bloom_intensity = v.clamp(0.0, 1.0);
        }
        if let Some(mode) = cvars
            .get_str("r_antialiasing")
            .and_then(AntiAliasingMode::from_cvar_str)
        {
            self.anti_aliasing = mode;
        }
        if let Some(v) = cvars.get_i32("r_waterQuality") {
            self.water_quality = v.clamp(0, 2);
        }
        if let Some(v) = cvars.get_i32("r_particleQuality") {
            self.particle_quality = v.clamp(0, 3);
        }
        self.preset = self.detected_preset();
        if let Some(v) = cvars.get_i32("cg_fov") {
            self.fov_deg = v.clamp(75, 120);
        }

        self.master_volume = effective_master_volume(cvars);
        if let Some(v) = cvars.get_f32("s_sfxVolume").filter(|v| v.is_finite()) {
            self.sfx_volume = v.clamp(0.0, 1.0);
        }
        if let Some(v) = cvars.get_f32("s_musicVolume").filter(|v| v.is_finite()) {
            self.music_volume = v.clamp(0.0, 1.0);
        }
        if let Some(v) = cvars.get_f32("s_voiceVolume").filter(|v| v.is_finite()) {
            self.voice_volume = v.clamp(0.0, 1.0);
        }
        if let Some(v) = cvars.get_f32("s_uiVolume").filter(|v| v.is_finite()) {
            self.ui_volume = v.clamp(0.0, 1.0);
        }
        if let Some(v) = cvars.get_bool("s_muteWhenUnfocused") {
            self.mute_when_unfocused = v;
        }
        if let Some(v) = cvars.get_bool("s_muteWhenMinimized") {
            self.mute_when_minimized = v;
        }
        if let Some(dev) = cvars.get_str("s_device") {
            self.audio_device = dev.trim().to_owned();
        }
    }

    /// Refreshes [`Self::available_audio_devices`] from the host audio subsystem.
    pub fn refresh_audio_devices(&mut self) {
        self.available_audio_devices = enumerate_audio_output_devices();
    }

    /// Applies one of the two graphics presets (`EtGold` or `Classic`), writing ONLY
    /// `r_visualPreset` and the 6 granular graphics cvars without touching `cg_fov` or any audio
    /// cvars. Passing `Custom` updates `r_visualPreset` without overwriting individual options.
    pub fn apply_preset(&mut self, preset: GraphicsPreset, cvars: &mut CvarRegistry) {
        self.preset = preset;
        let visual = match preset {
            GraphicsPreset::EtGold => VisualPreset::EtGold,
            GraphicsPreset::Classic => VisualPreset::Classic,
            GraphicsPreset::Custom => {
                let _ = cvars.set("r_visualPreset", preset.cvar_value());
                return;
            }
        };
        let _ = cvars.set("r_visualPreset", preset.cvar_value());
        write_preset_graphics_cvars(cvars, visual);
        self.sync_from_cvars(cvars);
    }

    /// Sets `cg_fov` without modifying any other cvar.
    pub fn set_fov(&mut self, fov_deg: i32, cvars: &mut CvarRegistry) {
        self.fov_deg = fov_deg.clamp(75, 120);
        let _ = cvars.set_i32("cg_fov", self.fov_deg);
    }

    /// Sets `r_shadowQuality` and updates the active preset state (`ET Gold` / `Classic` /
    /// `Custom`).
    pub fn set_shadow_quality(&mut self, quality: i32, cvars: &mut CvarRegistry) {
        self.shadow_quality = quality.clamp(0, 3);
        let _ = cvars.set_i32("r_shadowQuality", self.shadow_quality);
        self.update_preset_from_options(cvars);
    }

    /// Sets `r_ssao` and updates the active preset state (`ET Gold` / `Classic` / `Custom`).
    pub fn set_ssao(&mut self, enabled: bool, cvars: &mut CvarRegistry) {
        self.ssao_enabled = enabled;
        let _ = cvars.set_bool("r_ssao", enabled);
        self.update_preset_from_options(cvars);
    }

    /// Sets `r_bloomIntensity` and updates the active preset state (`ET Gold` / `Classic` /
    /// `Custom`).
    pub fn set_bloom_intensity(&mut self, intensity: f32, cvars: &mut CvarRegistry) {
        self.bloom_intensity = intensity.clamp(0.0, 1.0);
        let _ = cvars.set("r_bloomIntensity", &format!("{:.2}", self.bloom_intensity));
        self.update_preset_from_options(cvars);
    }

    /// Sets `r_antialiasing` and updates the active preset state (`ET Gold` / `Classic` /
    /// `Custom`).
    pub fn set_anti_aliasing(&mut self, mode: AntiAliasingMode, cvars: &mut CvarRegistry) {
        self.anti_aliasing = mode;
        let _ = cvars.set("r_antialiasing", mode.cvar_value());
        self.update_preset_from_options(cvars);
    }

    /// Sets `r_waterQuality` and updates the active preset state (`ET Gold` / `Classic` /
    /// `Custom`).
    pub fn set_water_quality(&mut self, quality: i32, cvars: &mut CvarRegistry) {
        self.water_quality = quality.clamp(0, 2);
        let _ = cvars.set_i32("r_waterQuality", self.water_quality);
        self.update_preset_from_options(cvars);
    }

    /// Sets `r_particleQuality` and updates the active preset state (`ET Gold` / `Classic` /
    /// `Custom`).
    pub fn set_particle_quality(&mut self, quality: i32, cvars: &mut CvarRegistry) {
        self.particle_quality = quality.clamp(0, 3);
        let _ = cvars.set_i32("r_particleQuality", self.particle_quality);
        self.update_preset_from_options(cvars);
    }

    /// Sets master volume (`s_masterVolume` + ET:Legacy alias `s_volume`) without touching any
    /// other cvar.
    pub fn set_master_volume(&mut self, volume: f32, cvars: &mut CvarRegistry) {
        self.master_volume = volume.clamp(0.0, 1.0);
        let formatted = format!("{:.2}", self.master_volume);
        let _ = cvars.set("s_masterVolume", &formatted);
        let _ = cvars.set("s_volume", &formatted);
    }
}

/// Synchronizes [`HudViewModel`] HUD scale and crosshair controls from live [`CvarRegistry`].
pub fn sync_hud_from_cvars(hud: &mut HudViewModel, cvars: &CvarRegistry) {
    if let Some(scale) = cvars.get_f32("cg_hudScale").filter(|v| v.is_finite()) {
        hud.hud_scale = scale.clamp(0.5, 2.0);
    }
    let draw_crosshair = cvars.get_i32("cg_drawCrosshair").unwrap_or(1);
    hud.crosshair.visible = draw_crosshair >= 0;

    if let Some(size) = cvars.get_f32("cg_crosshairSize").filter(|v| v.is_finite()) {
        hud.crosshair.size = size.clamp(4.0, 96.0);
    }
    if let Some(width) = cvars
        .get_f32("cg_customCrosshairCrossWidth")
        .filter(|v| v.is_finite())
    {
        hud.crosshair.thickness = width.clamp(1.0, 8.0);
    }
    if let Some(gap) = cvars
        .get_f32("cg_customCrosshairCrossGap")
        .filter(|v| v.is_finite())
    {
        hud.crosshair.gap = gap.clamp(0.0, 20.0);
    }
    let custom_mode = cvars.get_i32("cg_customCrosshair").unwrap_or(0);
    let dot_width = cvars
        .get_f32("cg_customCrosshairDotWidth")
        .filter(|v| v.is_finite())
        .unwrap_or(2.0);
    hud.crosshair.center_dot = if custom_mode == 3 {
        false
    } else {
        dot_width > 0.0
    };
    if let Some(pulse) = cvars.get_bool("cg_crosshairPulse") {
        hud.crosshair.dynamic_spread = pulse;
    }
    if let Some(col) = cvars.get_str("cg_crosshairColor").and_then(parse_et_color) {
        hud.crosshair.color = Color::srgba(col[0], col[1], col[2], col[3]);
    }
}

/// Whether this frame's Esc press closes Options: never while a remap is listening, nor on the
/// frame in which [`capture_keybind_remap_system`] (earlier, in `Update`) used that Esc to cancel
/// a remap. Consumes the cancel latch.
fn escape_closes_options(draft: &mut SettingsDraft, escape_pressed: bool) -> bool {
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
    mut video: Option<ResMut<VideoState>>,
    telemetry: Option<Res<GamepadTelemetry>>,
    mut rumble_queue: Option<ResMut<ControllerRumbleQueue>>,
    visual_lab_diag: Option<Res<VisualLabDiagnostics>>,
    render_settings: Option<Res<RenderSettings>>,
    (time, screen, mut hud_layout, session, mut hd_textures): (
        Res<Time>,
        Option<Res<State<UiScreen>>>,
        Option<ResMut<HudLayout>>,
        Option<Res<ClientGameSession>>,
        ResMut<HdTextures>,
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
    let win_w = (viewport.x - 24.0).min((viewport.x * 0.88).clamp(640.0, 860.0));
    let win_h = (viewport.y - 116.0).clamp(420.0, 600.0);
    let esc_pressed = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let mut close_requested = escape_closes_options(&mut draft, esc_pressed);

    // Always use a dark, high-contrast tactical panel backdrop so text never washes out
    // over the bright main-menu Wolfenstein emblem.
    let options_frame =
        et_ingame_frame().fill(egui::Color32::from_rgba_premultiplied(12, 15, 13, 240));

    egui::Window::new("OPTIONS")
        .id(egui::Id::new("etgold_options_window"))
        .title_bar(false)
        .frame(options_frame)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .fixed_size(egui::vec2(win_w, win_h))
        .show(ctx, |ui| {
            let inner_w = ui.available_width().max(400.0);
            ui.set_min_width(inner_w);
            ui.set_max_width(inner_w);

            let breadcrumb = draft.active_tab.breadcrumb();
            et_titlebar(ui, "OPTIONS", |ui| {
                if et_cancel_button(ui, "X", egui::vec2(24.0, 18.0)).clicked() {
                    close_requested = true;
                }
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(breadcrumb)
                        .monospace()
                        .size(11.0)
                        .strong()
                        .color(egui_colors::ET_TEXT_HOVER),
                );
            });
            ui.add_space(6.0);

            let footer_h = 34.0;
            let body_h = (ui.available_height() - footer_h).max(200.0);
            let sidebar_w = 176.0;
            let col_gap = 6.0;
            let content_w = (inner_w - sidebar_w - col_gap).max(240.0);
            let default_spacing_x = ui.spacing().item_spacing.x;

            ui.allocate_ui_with_layout(
                egui::vec2(inner_w, body_h),
                egui::Layout::left_to_right(egui::Align::Min),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    // Left grouped category navigation sidebar.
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

                    // Right content area (scrollable, strictly bounded to `content_w` so no page
                    // can widen the window past the top titlebar).
                    ui.allocate_ui_with_layout(
                        egui::vec2(content_w, body_h),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.spacing_mut().item_spacing.x = default_spacing_x;
                            ui.set_min_width(content_w);
                            ui.set_max_width(content_w);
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
                                        telemetry_ref,
                                        rumble_queue.as_deref_mut(),
                                        diag_ref,
                                        active_preset,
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
                if et_cancel_button(ui, "BACK", egui::vec2(104.0, 24.0)).clicked() {
                    close_requested = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new("Changes save automatically")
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
        *was_open = false;
    }
}

fn render_category_sidebar(ui: &mut egui::Ui, draft: &mut SettingsDraft, cvars: &CvarRegistry) {
    let active_cat = draft.active_tab.category();
    et_subwindow(ui, "CATEGORIES", |ui| {
        let full_w = ui.available_width().max(120.0);
        let sub_w = (full_w - 14.0).max(100.0);
        for cat in [
            SettingsCategory::Game,
            SettingsCategory::ViewHud,
            SettingsCategory::Controls,
            SettingsCategory::System,
            SettingsCategory::ImportConfig,
        ] {
            let selected = active_cat == cat;
            if et_tab_button(ui, cat.label(), selected, egui::vec2(full_w, 24.0)).clicked() {
                let target = cat.default_tab(draft.last_system_tab, draft.last_controls_tab);
                switch_tab(draft, target, cvars);
            }
            if cat == SettingsCategory::Controls && active_cat == SettingsCategory::Controls {
                ui.add_space(2.0);
                for sub in SettingsTab::CONTROLS_TABS {
                    ui.horizontal(|ui| {
                        ui.add_space(12.0);
                        let sub_active = draft.active_tab == sub;
                        if et_tab_button(ui, sub.label(), sub_active, egui::vec2(sub_w, 20.0))
                            .clicked()
                        {
                            switch_tab(draft, sub, cvars);
                        }
                    });
                }
                ui.add_space(2.0);
            }
            if cat == SettingsCategory::System && active_cat == SettingsCategory::System {
                ui.add_space(2.0);
                for sub in SettingsTab::SYSTEM_TABS {
                    ui.horizontal(|ui| {
                        ui.add_space(12.0);
                        let sub_active = draft.active_tab == sub;
                        if et_tab_button(ui, sub.label(), sub_active, egui::vec2(sub_w, 20.0))
                            .clicked()
                        {
                            switch_tab(draft, sub, cvars);
                        }
                    });
                }
                ui.add_space(2.0);
            }
            ui.add_space(2.0);
        }
    });
}

fn switch_tab(draft: &mut SettingsDraft, tab: SettingsTab, cvars: &CvarRegistry) {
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
fn render_active_settings_page(
    ui: &mut egui::Ui,
    draft: &mut SettingsDraft,
    cvars: &mut CvarRegistry,
    input_settings: &mut InputSettings,
    binds: &mut KeyBindTable,
    hud: &mut HudViewModel,
    preset_writer: &mut MessageWriter<GraphicsPresetChangedEvent>,
    video: Option<&mut VideoState>,
    telemetry: &GamepadTelemetry,
    rumble_queue: Option<&mut ControllerRumbleQueue>,
    visual_lab_diag: &VisualLabDiagnostics,
    active_preset: VisualPreset,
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
            render_display_tab(ui, draft, cvars, video, now, &monitor_names);
        }
        SettingsTab::Network => render_network_tab(ui, cvars),
        SettingsTab::Game => render_game_tab(ui, draft, cvars),
        SettingsTab::Downloads => render_downloads_tab(ui, cvars),
        SettingsTab::Screenshots => render_screenshots_tab(ui, cvars),
        SettingsTab::Console => render_console_tab(ui, cvars),
        SettingsTab::Graphics => render_graphics_tab(ui, draft, cvars, preset_writer),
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

/// Registers settings cvars not owned by another module.
pub fn register_settings_cvars(reg: &mut CvarRegistry) {
    for (name, default, flags) in [
        (
            "cl_wwwDownload",
            "1",
            CvarFlags::ARCHIVE | CvarFlags::USERINFO,
        ),
        ("cg_autoswitch", "1", CvarFlags::ARCHIVE),
        ("cg_autoFolders", "0", CvarFlags::ARCHIVE),
        // `render::characters` / `render::viewmodel` / `bridge::world` readers: torso / head
        // swing speed, vanilla `cg_gun_x/y/z` (ET:Legacy `cg_gunX/Y/Z`) and airstrike planes.
        ("cg_swingSpeed", "0.1", CvarFlags::CHEAT),
        ("cg_gun_x", "0", CvarFlags::CHEAT),
        ("cg_gun_y", "0", CvarFlags::CHEAT),
        ("cg_gun_z", "0", CvarFlags::CHEAT),
        ("cg_gunX", "0", CvarFlags::TEMP),
        ("cg_gunY", "0", CvarFlags::TEMP),
        ("cg_gunZ", "0", CvarFlags::TEMP),
        ("cg_drawAirstrikePlanes", "1", CvarFlags::ARCHIVE),
        // `cg_drawGun` (ET:Legacy `cg_cvars.c`; read by `render::viewmodel`).
        ("cg_drawGun", "1", CvarFlags::ARCHIVE),
        ("cg_customCrosshair", "0", CvarFlags::ARCHIVE),
        ("cg_customCrosshairCrossWidth", "2.0", CvarFlags::ARCHIVE),
        ("cg_customCrosshairCrossGap", "4.0", CvarFlags::ARCHIVE),
        ("cg_customCrosshairDotWidth", "2.0", CvarFlags::ARCHIVE),
        (
            "cg_customCrosshairCrossColor",
            "#00FF00E6",
            CvarFlags::ARCHIVE,
        ),
        (
            "cg_customCrosshairDotColor",
            "#00FF00E6",
            CvarFlags::ARCHIVE,
        ),
    ] {
        let _ = reg.register(name, default, flags);
    }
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

/// One checkbox per bit of a bitmask cvar (`cg_drawCrosshairInfo`, `cg_hitSounds`, ...).
fn cvar_bits(
    ui: &mut egui::Ui,
    reg: &mut CvarRegistry,
    name: &str,
    default: i32,
    bits: &[(i32, &str)],
) {
    ui.horizontal_wrapped(|ui| {
        let mut flags = reg.get_i32(name).unwrap_or(default);
        let mut changed = false;
        for &(bit, label) in bits {
            let mut on = flags & bit != 0;
            if ui.checkbox(&mut on, label).changed() {
                flags = if on { flags | bit } else { flags & !bit };
                changed = true;
            }
        }
        if changed {
            let _ = reg.set_i32(name, flags);
        }
    });
}

/// Like [`cvar_checkbox`] but the checkbox shows the *inverse* of a "disable" bit.
fn cvar_bit_inverted(ui: &mut egui::Ui, reg: &mut CvarRegistry, name: &str, bit: i32, label: &str) {
    let flags = reg.get_i32(name).unwrap_or(0);
    let mut on = flags & bit == 0;
    if ui.checkbox(&mut on, label).changed() {
        let _ = reg.set_i32(name, if on { flags & !bit } else { flags | bit });
    }
}

/// `cg_altHud` value -> index into `HudLayout::huds` names (`hud_layout::select_hud_index`).
#[must_use]
pub fn hud_profile_index(names: &[String], value: &str) -> Option<usize> {
    let value = value.trim();
    if value.is_empty() {
        return Some(0);
    }
    names
        .iter()
        .position(|n| n.eq_ignore_ascii_case(value))
        .or_else(|| value.parse::<usize>().ok().filter(|&i| i < names.len()))
}

/// `cg_altHud` value written when picking HUD `index` (`0` for the stock HUD, else its name).
#[must_use]
pub fn hud_profile_value(index: usize, name: &str) -> String {
    if index == 0 {
        "0".to_owned()
    } else {
        name.to_owned()
    }
}

/// Copies the HUD profile names out of [`HudLayout`] without reallocating when unchanged.
fn refresh_hud_profiles(names: &mut Vec<String>, layout: &HudLayout) {
    let same = names.len() == layout.huds.len()
        && names.iter().zip(&layout.huds).all(|(n, h)| *n == h.name);
    if !same {
        names.clear();
        names.extend(layout.huds.iter().map(|h| h.name.clone()));
    }
}
