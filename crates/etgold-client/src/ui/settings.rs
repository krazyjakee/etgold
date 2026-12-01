//! ET:Legacy-styled Options UI (Issues #34, #89, #121): grouped category navigation
//! (**GAME**, **VIEW / HUD**, **CONTROLS**, **SYSTEM** [Graphics, Display, Audio, Network,
//! Downloads, Screenshots, Console], **IMPORT CONFIG**), live two-way `CvarStore` sync without
//! clobbering unrelated cvars, 5-bus audio mixer with output device & focus-mute controls,
//! `m_pitch` single-source-of-truth Invert-Y, primary/secondary keybind remapper, stock & custom
//! crosshair controls, and `etconfig.cfg` importer.

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use bevy_seedling::platform::cpal::default_host_enumerator;
use etgold_cvar::{ConfigCommand, CvarFlags, CvarRegistry, parse_cfg};

use crate::bridge::ClientGameSession;
use crate::hardware_profile::{
    HardwareProfileState, HardwareRecommendation, apply_recommendation_to_cvars,
    apply_recommendation_to_render_settings,
};
use crate::input::{
    BindKeyInput, ControllerRumbleQueue, GamepadTelemetry, InputKey, InputSettings, KeyBindTable,
    PadKeyInput,
};
use crate::render::image_quality::{
    TEXTURE_VRAM_BUDGET_OPTIONS_MB, sanitize_texture_vram_budget_mb,
};
use crate::render::visual_lab::{
    GraduatedEnhancements, VisualLabDiagnostics, VisualLabShadowFilter,
};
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
    egui_colors, et_button, et_cancel_button, et_ingame_frame, et_primary_button, et_subwindow,
    et_subwindow_with_header, et_tab_button, et_titlebar, label_quake_colored,
};
use crate::ui::video::{
    self, VideoSettings, VideoState, mode_label, parse_window_location, snapshot_video_cvars,
};

mod visual_lab;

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

/// Live editable Options state synchronized from [`CvarStore`], [`InputSettings`], and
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
    /// `r_textureStreaming`: distance-based HD texture LOD / mip streaming (`#18`).
    pub texture_streaming: bool,
    /// `r_textureVramBudgetMb`: VRAM budget in MiB (`0` = Auto from hardware tier, `#18`).
    pub texture_vram_budget_mb: u32,
    /// Graduated `ET Gold` rendering enhancements (`#13`).
    pub graduated: GraduatedEnhancements,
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
            ssao_enabled: false,
            bloom_intensity: 0.0,
            anti_aliasing: AntiAliasingMode::Fxaa,
            water_quality: 2,
            particle_quality: 3,
            texture_streaming: true,
            texture_vram_budget_mb: 0,
            graduated: GraduatedEnhancements::et_gold(),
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

    /// Determines whether the preset-controlled graphics options and graduated `ET Gold`
    /// enhancements (`#13`) match `ET Gold`, `Classic`, or a `Custom` combination.
    #[must_use]
    pub fn detected_preset(&self) -> GraphicsPreset {
        if self.shadow_quality == 3
            && !self.ssao_enabled
            && self.bloom_intensity.abs() < 0.005
            && self.anti_aliasing == AntiAliasingMode::Fxaa
            && self.water_quality == 2
            && self.particle_quality == 3
            && self.texture_streaming
            && self.texture_vram_budget_mb == 0
            && self.graduated == GraduatedEnhancements::et_gold()
        {
            GraphicsPreset::EtGold
        } else if self.shadow_quality == 0
            && !self.ssao_enabled
            && self.bloom_intensity.abs() < 0.005
            && self.anti_aliasing == AntiAliasingMode::Off
            && self.water_quality == 0
            && self.particle_quality == 0
            && !self.texture_streaming
            && self.texture_vram_budget_mb == 0
            && self.graduated == GraduatedEnhancements::classic()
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
        if let Some(v) = cvars.get_bool("r_textureStreaming") {
            self.texture_streaming = v;
        }
        if let Some(v) = cvars.get_i32("r_textureVramBudgetMb") {
            self.texture_vram_budget_mb = sanitize_texture_vram_budget_mb(v);
        }
        self.graduated.sync_from_cvars(cvars);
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

    /// Applies a hardware-detected [`HardwareRecommendation`] to `cvars` and refreshes this
    /// draft, returning the resolved [`GraphicsPreset`] (`ET Gold`, `Classic`, or `Custom`).
    pub fn apply_hardware_recommendation(
        &mut self,
        recommendation: &HardwareRecommendation,
        cvars: &mut CvarRegistry,
    ) -> GraphicsPreset {
        apply_recommendation_to_cvars(recommendation, cvars);
        self.sync_from_cvars(cvars);
        self.display = None;
        self.preset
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

    /// Sets `r_textureStreaming` and updates the active preset state (`ET Gold` / `Classic` /
    /// `Custom`, `#18`).
    pub fn set_texture_streaming(&mut self, enabled: bool, cvars: &mut CvarRegistry) {
        self.texture_streaming = enabled;
        let val = if enabled { "1" } else { "0" };
        if cvars.get("r_textureStreaming").is_some() {
            let _ = cvars.set("r_textureStreaming", val);
        } else {
            let _ = cvars.set_with_flags("r_textureStreaming", val, CvarFlags::ARCHIVE);
        }
        self.update_preset_from_options(cvars);
    }

    /// Sets `r_textureVramBudgetMb` (`0` = Auto from hardware tier, or explicit MiB) and updates
    /// the active preset state (`ET Gold` / `Classic` / `Custom`, `#18`).
    pub fn set_texture_vram_budget_mb(&mut self, budget_mb: u32, cvars: &mut CvarRegistry) {
        self.texture_vram_budget_mb = sanitize_texture_vram_budget_mb(budget_mb as i32);
        let val = self.texture_vram_budget_mb.to_string();
        if cvars.get("r_textureVramBudgetMb").is_some() {
            let _ = cvars.set("r_textureVramBudgetMb", &val);
        } else {
            let _ = cvars.set_with_flags("r_textureVramBudgetMb", &val, CvarFlags::ARCHIVE);
        }
        self.update_preset_from_options(cvars);
    }

    /// Sets graduated `r_expIbl` and updates the active preset state (`ET Gold` / `Classic` /
    /// `Custom`).
    pub fn set_graduated_ibl(&mut self, enabled: bool, cvars: &mut CvarRegistry) {
        self.graduated.ibl = enabled;
        let _ = cvars.set_bool("r_expIbl", enabled);
        self.update_preset_from_options(cvars);
    }

    /// Sets graduated `r_expDirLightgrid` and updates the active preset state.
    pub fn set_graduated_dir_lightgrid(&mut self, enabled: bool, cvars: &mut CvarRegistry) {
        self.graduated.dir_lightgrid = enabled;
        let _ = cvars.set_bool("r_expDirLightgrid", enabled);
        self.update_preset_from_options(cvars);
    }

    /// Sets graduated `r_expMultiScaleNormals` and updates the active preset state.
    pub fn set_graduated_multi_scale_normals(&mut self, enabled: bool, cvars: &mut CvarRegistry) {
        self.graduated.multi_scale_normals = enabled;
        let _ = cvars.set_bool("r_expMultiScaleNormals", enabled);
        self.update_preset_from_options(cvars);
    }

    /// Sets graduated `r_expMicroDetail` and updates the active preset state.
    pub fn set_graduated_micro_detail(&mut self, enabled: bool, cvars: &mut CvarRegistry) {
        self.graduated.micro_detail = enabled;
        let _ = cvars.set_bool("r_expMicroDetail", enabled);
        self.update_preset_from_options(cvars);
    }

    /// Sets graduated `r_expWeatherSurfaces` and updates the active preset state.
    pub fn set_graduated_weather_surfaces(&mut self, enabled: bool, cvars: &mut CvarRegistry) {
        self.graduated.weather_surfaces = enabled;
        let _ = cvars.set_bool("r_expWeatherSurfaces", enabled);
        self.update_preset_from_options(cvars);
    }

    /// Sets graduated `r_expFoliage` and updates the active preset state.
    pub fn set_graduated_foliage(&mut self, enabled: bool, cvars: &mut CvarRegistry) {
        self.graduated.foliage = enabled;
        let _ = cvars.set_bool("r_expFoliage", enabled);
        self.update_preset_from_options(cvars);
    }

    /// Sets graduated `r_expAlphaShadows` and updates the active preset state.
    pub fn set_graduated_alpha_shadows(&mut self, enabled: bool, cvars: &mut CvarRegistry) {
        self.graduated.alpha_shadows = enabled;
        let _ = cvars.set_bool("r_expAlphaShadows", enabled);
        self.update_preset_from_options(cvars);
    }

    /// Sets graduated `r_expContactShadows` and updates the active preset state.
    pub fn set_graduated_contact_shadows(&mut self, enabled: bool, cvars: &mut CvarRegistry) {
        self.graduated.contact_shadows = enabled;
        let _ = cvars.set_bool("r_expContactShadows", enabled);
        self.update_preset_from_options(cvars);
    }

    /// Sets graduated `r_expShadowFilter` and updates the active preset state.
    pub fn set_graduated_shadow_filter(
        &mut self,
        mode: VisualLabShadowFilter,
        cvars: &mut CvarRegistry,
    ) {
        self.graduated.shadow_filter = mode;
        let _ = cvars.set("r_expShadowFilter", mode.cvar_value());
        self.update_preset_from_options(cvars);
    }

    /// Sets graduated `r_expPbrSidecars` and updates the active preset state.
    pub fn set_graduated_pbr_sidecars(&mut self, enabled: bool, cvars: &mut CvarRegistry) {
        self.graduated.pbr_sidecars = enabled;
        let _ = cvars.set_bool("r_expPbrSidecars", enabled);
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
fn expand_import_execs(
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
fn collect_vstr_targets(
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

fn is_safe_import_cvar(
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
        "rconpassword",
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
    ];
    if BLOCKED_PREFIXES.iter().any(|p| lower.starts_with(p)) {
        return false;
    }

    if let Some(cvar) = cvars.get(name)
        && !cvar.flags().contains(CvarFlags::USER_CREATED)
    {
        // A live ETGold cvar: import unless it is not the player's to set.
        return !cvar
            .flags()
            .intersects(CvarFlags::ROM | CvarFlags::INIT | CvarFlags::CHEAT | CvarFlags::TEMP);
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

/// Captures the next pressed bindable key, mouse button, wheel direction (`MWHEELUP` /
/// `MWHEELDOWN`), or `PAD0_*` gamepad button while the user is remapping a keybind or controller
/// action. Keys come from [`BindKeyInput`], so the captured
/// key honours the `in_physicalKeys` layout mode exactly like the live bind dispatcher.
pub fn capture_keybind_remap_system(
    bind_keys: Res<BindKeyInput>,
    pad_keys: Res<PadKeyInput>,
    mouse: Res<ButtonInput<MouseButton>>,
    scroll: Option<Res<bevy::input::mouse::AccumulatedMouseScroll>>,
    mut draft: ResMut<SettingsDraft>,
    mut binds: ResMut<KeyBindTable>,
) {
    if draft.remap_cancelled_by_escape {
        draft.remap_cancelled_by_escape = false;
    }
    if bind_keys.keys.just_pressed(KeyCode::Escape) {
        if draft.is_listening_for_remap() {
            draft.listening_for_command = None;
            draft.controller.cancel_listening();
            draft.remap_cancelled_by_escape = true;
        }
        return;
    }

    if let Some(target_cmd) = draft.controller.listening_pad_command.clone() {
        if let Some(&pad) = pad_keys.0.get_just_pressed().next() {
            controller_ui::rebind_pad_command(&mut binds, &target_cmd, pad);
            draft.controller.selected_pad_key = Some(pad);
            draft.controller.cancel_listening();
        }
        return;
    }

    let Some(target_cmd) = draft.listening_for_command.clone() else {
        return;
    };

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
            // `MWHEELUP` / `MWHEELDOWN`: any scroll this frame picks the direction.
            let dy = scroll.as_deref().map_or(0.0, |s| s.delta.y);
            if dy > 0.0 {
                Some(InputKey::WheelUp)
            } else if dy < 0.0 {
                Some(InputKey::WheelDown)
            } else {
                None
            }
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
            render_display_tab(ui, draft, cvars, video, now, &monitor_names);
        }
        SettingsTab::Network => render_network_tab(ui, cvars),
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

fn render_graphics_tab(
    ui: &mut egui::Ui,
    draft: &mut SettingsDraft,
    cvars: &mut CvarRegistry,
    preset_writer: &mut MessageWriter<GraphicsPresetChangedEvent>,
    hardware_profile: Option<&HardwareProfileState>,
    mut render_settings: Option<&mut ResMut<'_, RenderSettings>>,
) {
    et_subwindow(ui, "GRAPHICS PRESETS", |ui| {
        ui.horizontal_wrapped(|ui| {
            let size = egui::vec2(148.0, 24.0);
            for preset in [GraphicsPreset::EtGold, GraphicsPreset::Classic] {
                let selected = draft.preset == preset;
                let resp = if selected {
                    et_primary_button(ui, preset.label(), size)
                } else {
                    et_button(ui, preset.label(), size)
                };
                if resp.clicked() {
                    draft.apply_preset(preset, cvars);
                    preset_writer.write(GraphicsPresetChangedEvent(preset));
                }
            }
            if draft.preset == GraphicsPreset::Custom {
                let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                ui.painter().rect_filled(
                    rect,
                    egui::CornerRadius::ZERO,
                    egui_colors::ET_BUTTON_PRIMARY,
                );
                ui.painter().rect_stroke(
                    rect,
                    egui::CornerRadius::ZERO,
                    egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD),
                    egui::StrokeKind::Inside,
                );
                ui.painter().text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    GraphicsPreset::Custom.label(),
                    egui::FontId::monospace(12.0),
                    egui_colors::ET_TEXT_HOVER,
                );
            }
        });
    });

    ui.add_space(6.0);

    let mut auto_detect_clicked = false;
    et_subwindow_with_header(
        ui,
        "HARDWARE PROFILE",
        |ui| {
            let probed = hardware_profile.is_some_and(|hp| hp.snapshot.gpu.probed);
            let resp = ui
                .add_enabled_ui(probed, |ui| {
                    et_primary_button(ui, "AUTO-DETECT RECOMMENDED", egui::vec2(188.0, 16.0))
                })
                .inner
                .on_disabled_hover_text("GPU hardware probe is unavailable in this session.");
            if resp.clicked() {
                auto_detect_clicked = true;
            }
        },
        |ui| {
            if let Some(hp) = hardware_profile
                && hp.snapshot.gpu.probed
            {
                let rec = &hp.recommendation;
                let adapter = hp.snapshot.gpu.adapter_summary();
                let device_kind = hp.snapshot.gpu.device_type.label();
                let display = &hp.snapshot.display;
                let mut host_parts = vec![format!("{} threads", hp.snapshot.host.cpu_threads)];
                if let Some(ram_mib) = hp.snapshot.host.system_memory_mib {
                    let ram_gib = (ram_mib as f64 / 1024.0).round() as u64;
                    host_parts.push(format!("{ram_gib} GiB RAM"));
                }
                let display_text = format!(
                    "{}x{} ({:.2}x scale) · {}",
                    display.physical_width,
                    display.physical_height,
                    display.scale_factor,
                    host_parts.join(", "),
                );
                egui::Grid::new("settings_hardware_profile_grid")
                    .num_columns(2)
                    .spacing([16.0, 4.0])
                    .show(ui, |ui| {
                        ui.label(
                            egui::RichText::new("Detected Adapter")
                                .size(11.5)
                                .color(egui_colors::TEXT_MUTED),
                        );
                        ui.label(
                            egui::RichText::new(format!("{adapter} [{device_kind}]"))
                                .monospace()
                                .size(11.5),
                        );
                        ui.end_row();

                        ui.label(
                            egui::RichText::new("Display & Host")
                                .size(11.5)
                                .color(egui_colors::TEXT_MUTED),
                        );
                        ui.label(egui::RichText::new(display_text).monospace().size(11.5));
                        ui.end_row();

                        ui.label(
                            egui::RichText::new("Recommendation")
                                .size(11.5)
                                .color(egui_colors::TEXT_MUTED),
                        );
                        ui.label(
                            egui::RichText::new(format!(
                                "{} Tier — {}",
                                rec.tier.label(),
                                rec.summary
                            ))
                            .strong()
                            .size(11.5)
                            .color(egui_colors::ACCENT_GOLD),
                        );
                        ui.end_row();
                    });
                ui.add_space(2.0);
                ui.label(
                    egui::RichText::new(&rec.reason)
                        .size(11.0)
                        .color(egui_colors::TEXT_MUTED),
                );
            } else {
                ui.label(
                    egui::RichText::new(
                        "Hardware profile pending or unavailable (headless session).",
                    )
                    .size(11.5)
                    .color(egui_colors::TEXT_MUTED),
                );
            }
        },
    );
    if auto_detect_clicked && let Some(hp) = hardware_profile {
        let applied = draft.apply_hardware_recommendation(&hp.recommendation, cvars);
        if let Some(rs) = render_settings.as_deref_mut() {
            apply_recommendation_to_render_settings(&hp.recommendation, rs);
        }
        if matches!(applied, GraphicsPreset::EtGold | GraphicsPreset::Classic) {
            preset_writer.write(GraphicsPresetChangedEvent(applied));
        }
    }

    ui.add_space(6.0);

    let mut open_visual_lab = false;
    et_subwindow_with_header(
        ui,
        "QUALITY & POST-PROCESSING",
        |ui| {
            if et_primary_button(ui, "VISUAL LAB (EXPERIMENTAL) →", egui::vec2(196.0, 16.0))
                .clicked()
            {
                open_visual_lab = true;
            }
        },
        |ui| {
            egui::Grid::new("settings_gfx_grid")
                .num_columns(2)
                .spacing([20.0, 8.0])
                .show(ui, |ui| {
                    ui.label("Field of View (cg_fov)");
                    let mut fov = draft.fov_deg;
                    if ui
                        .add(egui::Slider::new(&mut fov, 75..=120).suffix("°"))
                        .changed()
                    {
                        draft.set_fov(fov, cvars);
                    }
                    ui.end_row();

                    ui.label("Dynamic Shadows (r_shadowQuality)");
                    let mut shadow = draft.shadow_quality;
                    if ui
                        .add(egui::Slider::new(&mut shadow, 0..=3).text("0=Off .. 3=Ultra"))
                        .changed()
                    {
                        draft.set_shadow_quality(shadow, cvars);
                    }
                    ui.end_row();

                    ui.label("Ambient Occlusion (r_ssao)");
                    let mut ssao = draft.ssao_enabled;
                    if ui.checkbox(&mut ssao, "Enabled").changed() {
                        draft.set_ssao(ssao, cvars);
                    }
                    ui.end_row();

                    ui.label("HDR Bloom Intensity (r_bloomIntensity)");
                    let mut bloom = draft.bloom_intensity;
                    if ui.add(egui::Slider::new(&mut bloom, 0.0..=1.0)).changed() {
                        draft.set_bloom_intensity(bloom, cvars);
                    }
                    ui.end_row();

                    ui.label("Anti-Aliasing (r_antialiasing)");
                    let mut aa = draft.anti_aliasing;
                    egui::ComboBox::from_id_salt("settings_aa_combo")
                        .selected_text(aa.label())
                        .show_ui(ui, |ui| {
                            for mode in [
                                AntiAliasingMode::Off,
                                AntiAliasingMode::Fxaa,
                                AntiAliasingMode::Msaa4x,
                            ] {
                                if ui.selectable_value(&mut aa, mode, mode.label()).changed() {
                                    draft.set_anti_aliasing(aa, cvars);
                                }
                            }
                        });
                    ui.end_row();

                    ui.label("Water Shader Quality (r_waterQuality)");
                    let mut water = draft.water_quality;
                    if ui
                        .add(egui::Slider::new(&mut water, 0..=2).text("0=Classic .. 2=High"))
                        .changed()
                    {
                        draft.set_water_quality(water, cvars);
                    }
                    ui.end_row();

                    ui.label("GPU Particle Quality (r_particleQuality)");
                    let mut particle = draft.particle_quality;
                    if ui
                        .add(egui::Slider::new(&mut particle, 0..=3).text("0=Low .. 3=Ultra"))
                        .changed()
                    {
                        draft.set_particle_quality(particle, cvars);
                    }
                    ui.end_row();
                });
        },
    );

    ui.add_space(6.0);

    let classic_active = render_settings
        .as_deref()
        .map_or(draft.preset == GraphicsPreset::Classic, |rs| {
            rs.preset == VisualPreset::Classic
        });
    et_subwindow(ui, "ET GOLD ENHANCEMENTS", |ui| {
        if classic_active {
            ui.label(
                egui::RichText::new(
                    "Classic preset keeps pure SDR stock parity — switch to ET Gold to customize enhancements.",
                )
                .size(11.0)
                .color(egui_colors::ACCENT_GOLD),
            );
            ui.add_space(4.0);
        }
        ui.add_enabled_ui(!classic_active, |ui| {
            egui::Grid::new("settings_gfx_graduated_grid")
                .num_columns(2)
                .spacing([20.0, 6.0])
                .show(ui, |ui| {
                    ui.label("Sky IBL Reflections")
                        .on_hover_text("HDR sky cubemap & interior bounce (r_expIbl)");
                    let mut ibl = draft.graduated.ibl;
                    if ui
                        .checkbox(&mut ibl, "HDR sky reflections & interior bounce")
                        .changed()
                    {
                        draft.set_graduated_ibl(ibl, cvars);
                    }
                    ui.end_row();

                    ui.label("Directional Model Lighting")
                        .on_hover_text("Directional BSP lightgrid shading (r_expDirLightgrid)");
                    let mut dir_lg = draft.graduated.dir_lightgrid;
                    if ui
                        .checkbox(&mut dir_lg, "BSP lightgrid shading on characters & props")
                        .changed()
                    {
                        draft.set_graduated_dir_lightgrid(dir_lg, cvars);
                    }
                    ui.end_row();

                    ui.label("Surface Micro-Detail")
                        .on_hover_text("Close-range triplanar micro-detail (r_expMicroDetail)");
                    let mut micro = draft.graduated.micro_detail;
                    if ui
                        .checkbox(&mut micro, "Close-range triplanar micro-detail")
                        .changed()
                    {
                        draft.set_graduated_micro_detail(micro, cvars);
                    }
                    ui.end_row();

                    ui.label("Rain Wetness & Puddles").on_hover_text(
                        "SkyCeilingMap rain sheen & ripples on rain maps (r_expWeatherSurfaces)",
                    );
                    let mut weather = draft.graduated.weather_surfaces;
                    if ui
                        .checkbox(&mut weather, "Rain wetness & ripples on rain maps")
                        .changed()
                    {
                        draft.set_graduated_weather_surfaces(weather, cvars);
                    }
                    ui.end_row();

                    ui.label("Foliage Sway").on_hover_text(
                        "Wind sway & sun backlight on plants and banners (r_expFoliage)",
                    );
                    let mut foliage = draft.graduated.foliage;
                    if ui
                        .checkbox(&mut foliage, "Wind sway on plants & banners")
                        .changed()
                    {
                        draft.set_graduated_foliage(foliage, cvars);
                    }
                    ui.end_row();

                    ui.label("Alpha-Cutout Sun Shadows").on_hover_text(
                        "Alpha-cutout foliage & fence sun shadows (r_expAlphaShadows)",
                    );
                    let mut alpha = draft.graduated.alpha_shadows;
                    if ui
                        .checkbox(&mut alpha, "Alpha-cutout foliage & fence sun shadows")
                        .changed()
                    {
                        draft.set_graduated_alpha_shadows(alpha, cvars);
                    }
                    ui.end_row();

                    ui.label("Shadow Filtering")
                        .on_hover_text("Directional shadow softness filter (r_expShadowFilter)");
                    let mut sf = draft.graduated.shadow_filter;
                    egui::ComboBox::from_id_salt("settings_gfx_shadow_filter_combo")
                        .selected_text(sf.label())
                        .show_ui(ui, |ui| {
                            for mode in VisualLabShadowFilter::ALL {
                                if ui.selectable_value(&mut sf, mode, mode.label()).changed() {
                                    draft.set_graduated_shadow_filter(sf, cvars);
                                }
                            }
                        });
                    ui.end_row();

                    ui.label("Cosmetic PBR Sidecars").on_hover_text(
                        "Auto-load installed *_n/*_r/*_m/*_h/*_ao/*_orm packs outside sv_pure \
                         (r_expPbrSidecars, map reload)",
                    );
                    let mut sidecars = draft.graduated.pbr_sidecars;
                    if ui
                        .checkbox(&mut sidecars, "Auto-load installed PBR sidecars (reload)")
                        .changed()
                    {
                        draft.set_graduated_pbr_sidecars(sidecars, cvars);
                    }
                    ui.end_row();

                    ui.label("HD Texture Streaming").on_hover_text(
                        "Stream distant HD textures at lower mips within a VRAM budget \
                         (r_textureStreaming, r_textureVramBudgetMb)",
                    );
                    let auto_mb = hardware_profile.map_or(1024, |hp| {
                        hp.recommendation.tier.auto_texture_vram_budget_mb()
                    });
                    let budget_label = |mb: u32| -> String {
                        if mb == 0 {
                            format!("Auto ({auto_mb} MiB)")
                        } else {
                            format!("{mb} MiB")
                        }
                    };
                    ui.horizontal_wrapped(|ui| {
                        let mut streaming = draft.texture_streaming;
                        if ui
                            .checkbox(&mut streaming, "Distance mip streaming")
                            .changed()
                        {
                            draft.set_texture_streaming(streaming, cvars);
                        }
                        ui.add_enabled_ui(draft.texture_streaming, |ui| {
                            let mut budget = draft.texture_vram_budget_mb;
                            egui::ComboBox::from_id_salt("settings_gfx_vram_budget_combo")
                                .selected_text(budget_label(budget))
                                .show_ui(ui, |ui| {
                                    for &opt in TEXTURE_VRAM_BUDGET_OPTIONS_MB {
                                        if ui
                                            .selectable_value(&mut budget, opt, budget_label(opt))
                                            .changed()
                                        {
                                            draft.set_texture_vram_budget_mb(budget, cvars);
                                        }
                                    }
                                });
                        });
                    });
                    ui.end_row();
                });
        });
    });

    if open_visual_lab {
        switch_tab(draft, SettingsTab::VisualLab, cvars);
    }
}

fn render_audio_tab(ui: &mut egui::Ui, draft: &mut SettingsDraft, cvars: &mut CvarRegistry) {
    et_subwindow(ui, "5-BUS SPATIAL AUDIO MIXER", |ui| {
        egui::Grid::new("settings_audio_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label("1. Master Volume (s_volume)");
                let mut master = draft.master_volume;
                if ui.add(egui::Slider::new(&mut master, 0.0..=1.0)).changed() {
                    draft.set_master_volume(master, cvars);
                }
                ui.end_row();

                ui.label("2. Combat & World SFX (s_sfxVolume)");
                if ui
                    .add(egui::Slider::new(&mut draft.sfx_volume, 0.0..=1.0))
                    .changed()
                {
                    let _ = cvars.set("s_sfxVolume", &format!("{:.2}", draft.sfx_volume));
                }
                ui.end_row();

                ui.label("3. Music (s_musicVolume)");
                if ui
                    .add(egui::Slider::new(&mut draft.music_volume, 0.0..=1.0))
                    .changed()
                {
                    let _ = cvars.set("s_musicVolume", &format!("{:.2}", draft.music_volume));
                }
                ui.end_row();

                ui.label("4. Voice & Announcer (s_voiceVolume)");
                if ui
                    .add(egui::Slider::new(&mut draft.voice_volume, 0.0..=1.0))
                    .changed()
                {
                    let _ = cvars.set("s_voiceVolume", &format!("{:.2}", draft.voice_volume));
                }
                ui.end_row();

                ui.label("5. UI & Menu Feedback (s_uiVolume)");
                if ui
                    .add(egui::Slider::new(&mut draft.ui_volume, 0.0..=1.0))
                    .changed()
                {
                    let _ = cvars.set("s_uiVolume", &format!("{:.2}", draft.ui_volume));
                }
                ui.end_row();
            });
    });

    ui.add_space(6.0);

    let mut refresh_devices = false;
    et_subwindow_with_header(
        ui,
        "OUTPUT DEVICE & FOCUS MUTE",
        |ui| {
            if et_button(ui, "REFRESH", egui::vec2(68.0, 16.0)).clicked() {
                refresh_devices = true;
            }
        },
        |ui| {
            egui::Grid::new("settings_audio_device_grid")
                .num_columns(2)
                .spacing([20.0, 8.0])
                .show(ui, |ui| {
                    ui.label("Output Device (s_device)");
                    let selected_label = draft
                        .available_audio_devices
                        .iter()
                        .find(|(val, _)| val.eq_ignore_ascii_case(&draft.audio_device))
                        .map(|(_, label)| label.clone())
                        .unwrap_or_else(|| {
                            if draft.audio_device.is_empty() {
                                "System Default".to_owned()
                            } else {
                                draft.audio_device.clone()
                            }
                        });
                    egui::ComboBox::from_id_salt("settings_s_device_combo")
                        .selected_text(selected_label)
                        .width(ui.available_width().clamp(140.0, 260.0))
                        .show_ui(ui, |ui| {
                            for (val, label) in &draft.available_audio_devices {
                                let selected = val.eq_ignore_ascii_case(&draft.audio_device);
                                if ui.selectable_label(selected, label).clicked() {
                                    draft.audio_device = val.clone();
                                    // `s_device` is `CVAR_LATCH`: the menu applies it like
                                    // `snd_restart`, and the output stream restarts on the
                                    // new device (`apply_output_device`).
                                    let _ = cvars.set("s_device", val);
                                    cvars.apply_latched_cvar("s_device");
                                }
                            }
                        });
                    ui.end_row();

                    ui.label("Mute When Unfocused (s_muteWhenUnfocused)");
                    if ui
                        .checkbox(&mut draft.mute_when_unfocused, "Enabled")
                        .changed()
                    {
                        let _ = cvars.set_bool("s_muteWhenUnfocused", draft.mute_when_unfocused);
                    }
                    ui.end_row();

                    ui.label("Mute When Minimized (s_muteWhenMinimized)");
                    if ui
                        .checkbox(&mut draft.mute_when_minimized, "Enabled")
                        .changed()
                    {
                        let _ = cvars.set_bool("s_muteWhenMinimized", draft.mute_when_minimized);
                    }
                    ui.end_row();
                });
        },
    );
    if refresh_devices {
        draft.refresh_audio_devices();
    }

    ui.add_space(6.0);
    render_gameplay_audio(ui, cvars);
}

/// Gameplay audio cues: hit sounds, announcer, voice chats and reinforcement warning.
fn render_gameplay_audio(ui: &mut egui::Ui, cvars: &mut CvarRegistry) {
    use crate::ui::damage::{
        HITSOUNDS_NOBODYSHOT, HITSOUNDS_NOHEADSHOT, HITSOUNDS_NOTEAMSHOT, HITSOUNDS_ON,
    };
    et_subwindow(ui, "GAMEPLAY AUDIO", |ui| {
        egui::Grid::new("settings_audio_gameplay_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label("Hit Sounds (cg_hitSounds)");
                ui.horizontal_wrapped(|ui| {
                    let flags = cvars.get_i32("cg_hitSounds").unwrap_or(HITSOUNDS_ON);
                    let mut on = flags & HITSOUNDS_ON != 0;
                    if ui.checkbox(&mut on, "Enabled").changed() {
                        let next = if on {
                            flags | HITSOUNDS_ON
                        } else {
                            flags & !HITSOUNDS_ON
                        };
                        let _ = cvars.set_i32("cg_hitSounds", next);
                    }
                    ui.add_enabled_ui(on, |ui| {
                        cvar_bit_inverted(ui, cvars, "cg_hitSounds", HITSOUNDS_NOBODYSHOT, "Body");
                        cvar_bit_inverted(ui, cvars, "cg_hitSounds", HITSOUNDS_NOHEADSHOT, "Head");
                        cvar_bit_inverted(ui, cvars, "cg_hitSounds", HITSOUNDS_NOTEAMSHOT, "Team");
                    });
                });
                ui.end_row();

                ui.label("Announcer (cg_announcer)");
                cvar_checkbox(ui, cvars, "cg_announcer", "Enabled");
                ui.end_row();

                ui.label("Voice Chats (cg_voiceChats)");
                cvar_checkbox(ui, cvars, "cg_voiceChats", "Play voice chats");
                ui.end_row();

                ui.label("Voice Chat Text (cg_voiceText)");
                cvar_checkbox(ui, cvars, "cg_voiceText", "Show text");
                ui.end_row();

                ui.label("Team Voice Only (cg_teamVoiceChatsOnly)");
                cvar_checkbox(ui, cvars, "cg_teamVoiceChatsOnly", "Team only");
                ui.end_row();

                ui.label("Positional Voice (cg_voiceChatsPositional)");
                cvar_checkbox(
                    ui,
                    cvars,
                    "cg_voiceChatsPositional",
                    "Nearby players speak from their position",
                );
                ui.end_row();

                ui.label("Reinforcement Warning (cg_reinforceWarningAudio)");
                cvar_checkbox(ui, cvars, "cg_reinforceWarningAudio", "Beep");
                ui.end_row();

                ui.label("Warning Time (cg_reinforceWarningTime)");
                ui.horizontal(|ui| {
                    cvar_slider_i32(ui, cvars, "cg_reinforceWarningTime", 0..=30);
                    ui.label(
                        egui::RichText::new("s before respawn (0 = off)")
                            .size(11.0)
                            .color(egui_colors::TEXT_MUTED),
                    );
                });
                ui.end_row();
            });
    });
}

fn render_controls_tab(
    ui: &mut egui::Ui,
    draft: &mut SettingsDraft,
    input: &mut InputSettings,
    binds: &mut KeyBindTable,
    cvars: &mut CvarRegistry,
) {
    let mut open_controller_tab = false;
    et_subwindow_with_header(
        ui,
        "MOUSE & RAW INPUT",
        |ui| {
            if et_primary_button(ui, "CONTROLLER & VISUAL LAYOUT →", egui::vec2(204.0, 16.0))
                .clicked()
            {
                open_controller_tab = true;
            }
        },
        |ui| {
            egui::Grid::new("settings_mouse_grid")
                .num_columns(2)
                .spacing([20.0, 6.0])
                .show(ui, |ui| {
                    ui.label("Mouse Sensitivity (sensitivity)");
                    ui.horizontal(|ui| {
                        let resp = ui.add(
                            egui::Slider::new(&mut input.sensitivity, 0.05..=10.0)
                                .logarithmic(true)
                                .fixed_decimals(2)
                                .step_by(0.01)
                                .clamping(egui::SliderClamping::Never),
                        );
                        if resp.changed() {
                            input.sensitivity = input.sensitivity.clamp(0.01, 50.0);
                            let _ = cvars.set_f32("sensitivity", input.sensitivity);
                        }
                        let deg_per_count = input.sensitivity * input.m_yaw.abs();
                        ui.label(
                            egui::RichText::new(format!("{deg_per_count:.4}°/count"))
                                .monospace()
                                .size(11.0)
                                .color(egui_colors::TEXT_MUTED),
                        )
                        .on_hover_text(
                            "Matches W:ET / ET:Legacy m_yaw (0.022°/count at sensitivity 1.0). \
                             Click the number to type values outside 0.05–10.0.",
                        );
                    });
                    ui.end_row();

                    ui.label("Mouse Acceleration (cl_mouseAccel)");
                    if ui
                        .add(egui::Slider::new(&mut input.cl_mouse_accel, 0.0..=5.0))
                        .changed()
                    {
                        let _ = cvars.set_f32("cl_mouseAccel", input.cl_mouse_accel);
                    }
                    ui.end_row();

                    ui.label("Raw Unfiltered Mouse Input (in_raw)");
                    if ui
                        .checkbox(&mut input.raw_input, "Enabled (Recommended)")
                        .changed()
                    {
                        let _ = cvars.set_bool("in_raw", input.raw_input);
                    }
                    ui.end_row();

                    ui.label("Invert Vertical Pitch (m_pitch)");
                    let mut invert_y = input.invert_y;
                    if ui.checkbox(&mut invert_y, "Inverted").changed() {
                        input.set_invert_y(invert_y);
                        let _ = cvars.set_f32("m_pitch", input.m_pitch);
                    }
                    ui.end_row();
                });
        },
    );
    if open_controller_tab {
        switch_tab(draft, SettingsTab::Controller, cvars);
        return;
    }

    ui.add_space(6.0);

    let mut reset_defaults = false;
    et_subwindow_with_header(
        ui,
        "KEYBIND REMAPPER",
        |ui| {
            if et_button(ui, "RESET W:ET DEFAULTS", egui::vec2(142.0, 16.0)).clicked() {
                reset_defaults = true;
            }
        },
        |ui| {
            if let Some(cmd) = &draft.listening_for_command {
                let slot_label = if draft.listening_slot == 0 {
                    "primary"
                } else {
                    "secondary"
                };
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!("Listening for '{cmd}' ({slot_label})"))
                            .strong()
                            .color(egui_colors::ACCENT_GOLD),
                    );
                    ui.separator();
                    crate::ui::input_hints::render_input_hint(ui, "ESCAPE", "Cancel", 11.5);
                });
                ui.add_space(4.0);
            }

            for (category, actions) in KEYBIND_CATEGORIES {
                egui::CollapsingHeader::new(*category)
                    .default_open(*category == "Move")
                    .show(ui, |ui| {
                        egui::Grid::new(format!("keybind_grid_{category}"))
                            .num_columns(4)
                            .striped(true)
                            .spacing([14.0, 4.0])
                            .show(ui, |ui| {
                                for &(label, command) in *actions {
                                    ui.label(label);
                                    let keys = keyboard_keys_for_command(binds, command);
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
                                        let resp = et_button(ui, &text, egui::vec2(92.0, 20.0))
                                            .on_hover_text(if slot == 0 {
                                                "Primary key: click, then press a key"
                                            } else {
                                                "Secondary key: click, then press a key"
                                            });
                                        if resp.clicked() {
                                            draft.listening_for_command = Some(command.to_owned());
                                            draft.listening_slot = slot;
                                        }
                                    }
                                    ui.add_enabled_ui(!keys.is_empty(), |ui| {
                                        if et_cancel_button(ui, "CLEAR", egui::vec2(54.0, 20.0))
                                            .clicked()
                                        {
                                            clear_keyboard_command(binds, command);
                                        }
                                    });
                                    ui.end_row();
                                }
                            });
                    });
            }
        },
    );
    if reset_defaults {
        *binds = KeyBindTable::default_et();
        draft.listening_for_command = None;
    }
}

/// Classic W:ET sprite crosshairs (`cg_drawCrosshair` `0..=9` -> `gfx/2d/crosshair[a-j]`).
const STOCK_CROSSHAIR_CHOICES: &[(&str, i32)] = &[
    ("Sprite A", 0),
    ("Sprite B", 1),
    ("Sprite C", 2),
    ("Sprite D", 3),
    ("Sprite E", 4),
    ("Sprite F", 5),
    ("Sprite G", 6),
    ("Sprite H", 7),
    ("Sprite I", 8),
    ("Sprite J", 9),
];

/// Modern procedural crosshair shapes (`cg_customCrosshair` `1..=4`).
const CUSTOM_CROSSHAIR_CHOICES: &[(&str, i32)] = &[
    ("Cross", 3),
    ("Cross + Dot", 1),
    ("Dot", 2),
    ("Full Cross", 4),
];

/// Crosshair colour swatches (sRGB).
const CROSSHAIR_SWATCHES: &[(&str, [u8; 3])] = &[
    ("White", [0xFF, 0xFF, 0xFF]),
    ("Green", [0x4E, 0xF0, 0x4E]),
    ("Cyan", [0x3F, 0xF4, 0xFF]),
    ("Yellow", [0xFF, 0xE8, 0x3A]),
    ("Gold", [0xF2, 0xC1, 0x4E]),
    ("Magenta", [0xFF, 0x4F, 0xD8]),
    ("Red", [0xFF, 0x3B, 0x30]),
];

/// Preview scale: one 640x480 crosshair unit in preview points (1080p).
const CROSSHAIR_PREVIEW_UNIT: f32 = 2.25;

fn unit_to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// `#RRGGBBAA` for the `cg_customCrosshair*Color` cvars.
fn crosshair_color_hex(c: [u8; 4]) -> String {
    format!("#{:02X}{:02X}{:02X}{:02X}", c[0], c[1], c[2], c[3])
}

/// Reads an ET colour cvar as sRGB bytes.
fn cvar_color_u8(reg: &CvarRegistry, name: &str, default: [f32; 4]) -> [u8; 4] {
    reg.get_str(name)
        .and_then(parse_et_color)
        .unwrap_or(default)
        .map(unit_to_u8)
}

fn color32(c: [f32; 4]) -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(
        unit_to_u8(c[0]),
        unit_to_u8(c[1]),
        unit_to_u8(c[2]),
        unit_to_u8(c[3]),
    )
}

/// Slider bound to an `f32` cvar with a fixed step (writes only when dragged).
fn cvar_slider_step(
    ui: &mut egui::Ui,
    reg: &mut CvarRegistry,
    name: &str,
    range: std::ops::RangeInclusive<f32>,
    step: f64,
) {
    let mut v = reg
        .get_f32(name)
        .filter(|v| v.is_finite())
        .unwrap_or(*range.start())
        .clamp(*range.start(), *range.end());
    if ui
        .add(
            egui::Slider::new(&mut v, range)
                .step_by(step)
                .fixed_decimals(2),
        )
        .changed()
    {
        let _ = reg.set(name, &format!("{v:.2}"));
    }
}

/// Small clickable colour square; `selected` draws a gold ring.
fn color_swatch(ui: &mut egui::Ui, rgb: [u8; 3], selected: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(20.0, 20.0), egui::Sense::click());
    let painter = ui.painter();
    painter.rect_filled(rect, 2.0, egui::Color32::from_rgb(rgb[0], rgb[1], rgb[2]));
    let stroke = if selected {
        egui::Stroke::new(2.0, egui_colors::ACCENT_GOLD)
    } else if resp.hovered() {
        egui::Stroke::new(1.0, egui_colors::TEXT_PARCHMENT)
    } else {
        egui::Stroke::new(1.0, egui_colors::BORDER_GUNMETAL)
    };
    painter.rect_stroke(rect, 2.0, stroke, egui::StrokeKind::Outside);
    resp
}

/// Swatches + picker for an RGBA colour; returns the new colour when the user changes it
/// (alpha is preserved by the swatches).
fn crosshair_color_row(ui: &mut egui::Ui, current: [u8; 4]) -> Option<[u8; 4]> {
    let mut out = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        for &(name, rgb) in CROSSHAIR_SWATCHES {
            let selected = current[..3] == rgb;
            if color_swatch(ui, rgb, selected)
                .on_hover_text(name)
                .clicked()
            {
                out = Some([rgb[0], rgb[1], rgb[2], current[3]]);
            }
        }
        let mut picked = current;
        if ui
            .color_edit_button_srgba_unmultiplied(&mut picked)
            .on_hover_text("Custom colour")
            .changed()
        {
            out = Some(picked);
        }
    });
    out
}

/// Paints a resolved procedural crosshair (mirrors `crosshair.wgsl`) at `center`.
fn paint_custom_crosshair(
    painter: &egui::Painter,
    center: egui::Pos2,
    style: &crate::ui::crosshair::CustomCrosshairStyle,
    unit: f32,
) {
    use crate::ui::crosshair::CustomCrosshair;
    let center = center + egui::vec2(style.offset.x, style.offset.y) * unit;
    if style.kind.has_cross() && style.cross_width > 0.0 && style.cross_length > 0.0 {
        let w = style.cross_width * unit;
        let len = style.cross_length * unit;
        let o = style.cross_outline_width.max(0.0) * unit;
        let rects: Vec<egui::Rect> = if style.kind == CustomCrosshair::FullCross {
            let span = 2.0 * (w * 0.5 + len);
            vec![
                egui::Rect::from_center_size(center, egui::vec2(span, w)),
                egui::Rect::from_center_size(center, egui::vec2(w, span)),
            ]
        } else {
            let gap = w * 0.5 + style.cross_gap.max(0.0) * unit;
            let (cx, cy, hw) = (center.x, center.y, w * 0.5);
            vec![
                egui::Rect::from_min_max(
                    egui::pos2(cx + gap, cy - hw),
                    egui::pos2(cx + gap + len, cy + hw),
                ),
                egui::Rect::from_min_max(
                    egui::pos2(cx - gap - len, cy - hw),
                    egui::pos2(cx - gap, cy + hw),
                ),
                egui::Rect::from_min_max(
                    egui::pos2(cx - hw, cy + gap),
                    egui::pos2(cx + hw, cy + gap + len),
                ),
                egui::Rect::from_min_max(
                    egui::pos2(cx - hw, cy - gap - len),
                    egui::pos2(cx + hw, cy - gap),
                ),
            ]
        };
        if o > 0.0 {
            let radius = if style.cross_rounded { o } else { 0.0 };
            for r in &rects {
                painter.rect_filled(r.expand(o), radius, color32(style.cross_outline_color));
            }
        }
        for r in &rects {
            painter.rect_filled(*r, 0.0, color32(style.cross_color));
        }
    }
    if style.kind.has_dot() && style.dot_width > 0.0 {
        let r = style.dot_width * unit * 0.5;
        let o = style.dot_outline_width.max(0.0) * unit;
        if style.dot_rounded {
            if o > 0.0 {
                painter.circle_filled(center, r + o, color32(style.dot_outline_color));
            }
            painter.circle_filled(center, r, color32(style.dot_color));
        } else {
            if o > 0.0 {
                painter.rect_filled(
                    egui::Rect::from_center_size(center, egui::Vec2::splat(2.0 * (r + o))),
                    0.0,
                    color32(style.dot_outline_color),
                );
            }
            painter.rect_filled(
                egui::Rect::from_center_size(center, egui::Vec2::splat(2.0 * r)),
                0.0,
                color32(style.dot_color),
            );
        }
    }
}

/// Live crosshair preview over a bright-sky / dark-interior split, with a local (non-cvar)
/// spread slider to show how the crosshair blooms while firing.
fn crosshair_preview(ui: &mut egui::Ui, cvars: &CvarRegistry) {
    use crate::ui::crosshair::CustomCrosshairCvars;
    ui.vertical(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(176.0, 176.0), egui::Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, egui::Color32::from_rgb(0x2B, 0x2A, 0x24));
        painter.add(egui::Shape::convex_polygon(
            vec![rect.left_top(), rect.right_top(), rect.left_bottom()],
            egui::Color32::from_rgb(0xA9, 0xBC, 0xCB),
            egui::Stroke::NONE,
        ));
        painter.rect_stroke(
            rect,
            0.0,
            egui::Stroke::new(1.0, egui_colors::BORDER_GUNMETAL),
            egui::StrokeKind::Inside,
        );

        let spread_id = ui.id().with("crosshair_preview_spread");
        let mut spread: f32 = ui.data(|d| d.get_temp(spread_id)).unwrap_or(0.0);
        let hidden = cvars.get_i32("cg_drawCrosshair").unwrap_or(1) < 0;
        let custom = CustomCrosshairCvars::from_cvars(cvars);
        let muted = |text: &str| {
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                text,
                egui::FontId::proportional(12.0),
                egui_colors::TEXT_PARCHMENT,
            );
        };
        if hidden {
            muted("Crosshair hidden");
        } else if let Some(parsed) = custom {
            let style = parsed.resolve(100, spread, false);
            paint_custom_crosshair(&painter, rect.center(), &style, CROSSHAIR_PREVIEW_UNIT);
        } else {
            muted("Classic sprite\n(previewed in game)");
        }

        ui.add_enabled_ui(custom.is_some() && !hidden, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().slider_width = 110.0;
                ui.label("Spread");
                if ui
                    .add(egui::Slider::new(&mut spread, 0.0..=1.0).show_value(false))
                    .on_hover_text("Preview only: simulates weapon spread while firing.")
                    .changed()
                {
                    ui.data_mut(|d| d.insert_temp(spread_id, spread));
                }
            });
        });
    });
}

/// Options > HUD > Crosshair: presets, live preview, and modern / classic style controls.
fn render_crosshair_settings(ui: &mut egui::Ui, hud: &mut HudViewModel, cvars: &mut CvarRegistry) {
    use crate::ui::crosshair::{
        CROSSHAIR_PRESETS, apply_crosshair_preset, crosshair_preset_active,
    };
    et_subwindow(ui, "CROSSHAIR", |ui| {
        let draw = cvars.get_i32("cg_drawCrosshair").unwrap_or(1);
        let custom_mode = cvars.get_i32("cg_customCrosshair").unwrap_or(0);
        let modern = (1..=4).contains(&custom_mode);

        ui.horizontal_top(|ui| {
            crosshair_preview(ui, cvars);
            ui.add_space(12.0);
            ui.vertical(|ui| {
                ui.label(egui::RichText::new("PRESETS").color(egui_colors::TEXT_MUTED));
                ui.horizontal_wrapped(|ui| {
                    for preset in CROSSHAIR_PRESETS {
                        let size = egui::vec2(84.0, 22.0);
                        let resp = if crosshair_preset_active(cvars, preset) {
                            et_primary_button(ui, preset.name, size)
                        } else {
                            et_button(ui, preset.name, size)
                        };
                        if resp.on_hover_text(preset.hint).clicked() {
                            apply_crosshair_preset(cvars, preset);
                            hud.crosshair.visible = true;
                        }
                    }
                });
                ui.add_space(8.0);
                egui::Grid::new("settings_crosshair_style_grid")
                    .num_columns(2)
                    .spacing([16.0, 8.0])
                    .show(ui, |ui| {
                        ui.label("Show Crosshair");
                        let mut visible = draw >= 0;
                        if ui.checkbox(&mut visible, "Enabled").changed() {
                            let _ = cvars.set_i32("cg_drawCrosshair", if visible { 1 } else { -1 });
                            hud.crosshair.visible = visible;
                        }
                        ui.end_row();

                        ui.label("Style");
                        ui.horizontal(|ui| {
                            if ui
                                .selectable_label(modern, "Modern")
                                .on_hover_text("Crisp procedural crosshair (cg_customCrosshair).")
                                .clicked()
                                && !modern
                            {
                                let _ = cvars.set_i32("cg_customCrosshair", 3);
                            }
                            if ui
                                .selectable_label(!modern, "Classic Sprite")
                                .on_hover_text(
                                    "Original W:ET sprite crosshairs (cg_drawCrosshair).",
                                )
                                .clicked()
                                && modern
                            {
                                let _ = cvars.set_i32("cg_customCrosshair", 0);
                            }
                        });
                        ui.end_row();

                        if modern {
                            ui.label("Shape");
                            cvar_choice(ui, cvars, "cg_customCrosshair", CUSTOM_CROSSHAIR_CHOICES);
                        } else {
                            ui.label("Sprite");
                            cvar_choice(ui, cvars, "cg_drawCrosshair", STOCK_CROSSHAIR_CHOICES);
                        }
                        ui.end_row();
                    });
            });
        });

        ui.add_space(8.0);
        egui::Grid::new("settings_crosshair_detail_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                if modern {
                    render_modern_crosshair_rows(ui, cvars, custom_mode);
                } else {
                    render_classic_crosshair_rows(ui, cvars);
                }

                ui.label("Position Offset");
                ui.horizontal(|ui| {
                    ui.spacing_mut().slider_width = 90.0;
                    ui.label("X");
                    cvar_slider_step(ui, cvars, "cg_crosshairX", -40.0..=40.0, 1.0);
                    ui.label("Y");
                    cvar_slider_step(ui, cvars, "cg_crosshairY", -40.0..=40.0, 1.0);
                });
                ui.end_row();
            });

        ui.add_space(6.0);
        ui.separator();
        egui::Grid::new("settings_crosshair_target_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label("Target Names (cg_drawCrosshairNames)");
                cvar_checkbox(ui, cvars, "cg_drawCrosshairNames", "Enabled");
                ui.end_row();

                ui.label("Target Info (cg_drawCrosshairInfo)");
                cvar_bits(
                    ui,
                    cvars,
                    "cg_drawCrosshairInfo",
                    7,
                    &[(1, "Health bar"), (2, "Class"), (4, "Rank")],
                );
                ui.end_row();

                ui.label("Weapon Stability (cg_drawSpreadScale)");
                cvar_choice(
                    ui,
                    cvars,
                    "cg_drawSpreadScale",
                    &[("Off", 0), ("Scoped weapons", 1), ("Always", 2)],
                );
                ui.end_row();
            });
    });
}

/// Modern procedural crosshair rows (`cg_customCrosshair*`).
fn render_modern_crosshair_rows(ui: &mut egui::Ui, cvars: &mut CvarRegistry, mode: i32) {
    let has_cross = mode != 2;
    let has_dot = matches!(mode, 1 | 2 | 4);
    let white = [1.0, 1.0, 1.0, 0.95];
    let black = [0.0, 0.0, 0.0, 0.6];
    let fill = cvar_color_u8(cvars, "cg_customCrosshairCrossColor", white);
    let outline = cvar_color_u8(cvars, "cg_customCrosshairCrossOutlineColor", black);
    let set_fill = |cvars: &mut CvarRegistry, c: [u8; 4]| {
        let hex = crosshair_color_hex(c);
        let _ = cvars.set("cg_customCrosshairCrossColor", &hex);
        let _ = cvars.set("cg_customCrosshairDotColor", &hex);
    };
    let set_outline = |cvars: &mut CvarRegistry, c: [u8; 4]| {
        let hex = crosshair_color_hex(c);
        let _ = cvars.set("cg_customCrosshairCrossOutlineColor", &hex);
        let _ = cvars.set("cg_customCrosshairDotOutlineColor", &hex);
    };

    ui.label("Colour");
    if let Some(c) = crosshair_color_row(ui, fill) {
        set_fill(cvars, c);
    }
    ui.end_row();

    ui.label("Opacity");
    let mut alpha = f32::from(fill[3]) / 255.0;
    if ui
        .add(egui::Slider::new(&mut alpha, 0.1..=1.0).fixed_decimals(2))
        .changed()
    {
        set_fill(cvars, [fill[0], fill[1], fill[2], unit_to_u8(alpha)]);
    }
    ui.end_row();

    if has_cross {
        ui.label("Thickness");
        cvar_slider_step(ui, cvars, "cg_customCrosshairCrossWidth", 0.25..=4.0, 0.25);
        ui.end_row();

        ui.label("Length");
        cvar_slider_step(ui, cvars, "cg_customCrosshairCrossLength", 1.0..=16.0, 0.25);
        ui.end_row();

        if mode != 4 {
            ui.label("Center Gap");
            cvar_slider_step(ui, cvars, "cg_customCrosshairCrossGap", 0.0..=10.0, 0.25);
            ui.end_row();
        }
    }

    if has_dot {
        ui.label("Dot Size");
        cvar_slider_step(ui, cvars, "cg_customCrosshairDotWidth", 0.5..=6.0, 0.25);
        ui.end_row();
    }

    ui.label("Outline");
    ui.horizontal(|ui| {
        ui.spacing_mut().slider_width = 90.0;
        let mut width = cvars
            .get_f32("cg_customCrosshairCrossOutlineWidth")
            .filter(|v| v.is_finite())
            .unwrap_or(0.5)
            .clamp(0.0, 2.0);
        if ui
            .add(
                egui::Slider::new(&mut width, 0.0..=2.0)
                    .step_by(0.25)
                    .fixed_decimals(2),
            )
            .on_hover_text("Outline width (0 = none)")
            .changed()
        {
            let v = format!("{width:.2}");
            let _ = cvars.set("cg_customCrosshairCrossOutlineWidth", &v);
            let _ = cvars.set("cg_customCrosshairDotOutlineWidth", &v);
        }
        let mut out_alpha = f32::from(outline[3]) / 255.0;
        ui.label("Opacity");
        if ui
            .add(egui::Slider::new(&mut out_alpha, 0.0..=1.0).fixed_decimals(2))
            .changed()
        {
            set_outline(
                cvars,
                [outline[0], outline[1], outline[2], unit_to_u8(out_alpha)],
            );
        }
        let mut rounded = cvars
            .get_i32("cg_customCrosshairCrossOutlineRounded")
            .unwrap_or(1)
            != 0;
        if ui.checkbox(&mut rounded, "Rounded").changed() {
            let v = i32::from(rounded);
            let _ = cvars.set_i32("cg_customCrosshairCrossOutlineRounded", v);
            let _ = cvars.set_i32("cg_customCrosshairDotOutlineRounded", v);
        }
    });
    ui.end_row();

    if has_cross {
        ui.label("Spread Expansion");
        cvar_slider_step(
            ui,
            cvars,
            "cg_customCrosshairCrossSpreadDistance",
            0.0..=30.0,
            0.5,
        );
        ui.end_row();

        ui.label("Airborne Multiplier");
        cvar_slider_step(
            ui,
            cvars,
            "cg_customCrosshairCrossSpreadOTGCoef",
            1.0..=3.0,
            0.1,
        );
        ui.end_row();
    }

    ui.label("Health Tint");
    cvar_checkbox(ui, cvars, "cg_customCrosshairHealth", "Colour by health");
    ui.end_row();
}

/// Classic sprite crosshair rows (`cg_crosshairSize`, `cg_crosshairColor`, ...).
fn render_classic_crosshair_rows(ui: &mut egui::Ui, cvars: &mut CvarRegistry) {
    ui.label("Size");
    cvar_slider_step(ui, cvars, "cg_crosshairSize", 16.0..=96.0, 1.0);
    ui.end_row();

    ui.label("Colour");
    let current = cvar_color_u8(cvars, "cg_crosshairColor", [1.0; 4]);
    if let Some(c) = crosshair_color_row(ui, [current[0], current[1], current[2], 255]) {
        let _ = cvars.set(
            "cg_crosshairColor",
            &format!("#{:02X}{:02X}{:02X}", c[0], c[1], c[2]),
        );
    }
    ui.end_row();

    ui.label("Opacity");
    cvar_slider_step(ui, cvars, "cg_crosshairAlpha", 0.1..=1.0, 0.05);
    ui.end_row();

    ui.label("Weapon Spread");
    cvar_checkbox(ui, cvars, "cg_crosshairPulse", "Expand with spread");
    ui.end_row();

    ui.label("Health Tint");
    cvar_checkbox(ui, cvars, "cg_crosshairHealth", "Colour by health");
    ui.end_row();
}

fn render_hud_tab(
    ui: &mut egui::Ui,
    draft: &mut SettingsDraft,
    hud: &mut HudViewModel,
    cvars: &mut CvarRegistry,
) {
    et_subwindow(ui, "HUD LAYOUT", |ui| {
        egui::Grid::new("settings_hud_scale_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label("HUD Scale (cg_hudScale)");
                if ui
                    .add(egui::Slider::new(&mut hud.hud_scale, 0.5..=2.0))
                    .changed()
                {
                    let _ = cvars.set("cg_hudScale", &format!("{:.2}", hud.hud_scale));
                }
                ui.end_row();

                ui.label("HUD Profile (cg_altHud)");
                ui.horizontal(|ui| {
                    let current = cvars.get_str("cg_altHud").unwrap_or("0").to_owned();
                    let active = hud_profile_index(&draft.hud_profiles, &current);
                    let label = active
                        .and_then(|i| draft.hud_profiles.get(i))
                        .cloned()
                        .unwrap_or_else(|| current.clone());
                    egui::ComboBox::from_id_salt("settings_cg_altHud")
                        .selected_text(label)
                        .show_ui(ui, |ui| {
                            for (i, name) in draft.hud_profiles.iter().enumerate() {
                                if ui.selectable_label(active == Some(i), name).clicked() {
                                    let _ = cvars.set("cg_altHud", &hud_profile_value(i, name));
                                }
                            }
                        });
                    let edit = ui
                        .add_enabled_ui(draft.hud_editor_available, |ui| {
                            et_button(ui, "EDIT HUD", egui::vec2(76.0, 20.0))
                        })
                        .inner
                        .on_disabled_hover_text("The HUD editor (edithud) is available in game.");
                    if edit.clicked() {
                        draft.open_hud_editor = true;
                    }
                });
                ui.end_row();

                ui.label("Draw 2D HUD (cg_draw2D)");
                cvar_checkbox(ui, cvars, "cg_draw2D", "Enabled");
                ui.end_row();
            });
    });

    ui.add_space(6.0);
    render_view_settings(ui, cvars);

    ui.add_space(6.0);

    render_crosshair_settings(ui, hud, cvars);

    ui.add_space(8.0);

    et_subwindow(ui, "SNIPER SCOPE & OPTICS", |ui| {
        egui::Grid::new("settings_scope_grid")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                ui.label("Scope Optics (cg_scopeOptics)");
                cvar_choice(
                    ui,
                    cvars,
                    "cg_scopeOptics",
                    &[("Enhanced (GPU)", 1), ("Classic (Stock VFS)", 0)],
                );
                ui.end_row();

                ui.label("Reticle Style (cg_scopeReticleStyle)");
                cvar_choice(
                    ui,
                    cvars,
                    "cg_scopeReticleStyle",
                    &[
                        ("Auto (Per Weapon)", 0),
                        ("Cross (FG42)", 1),
                        ("Post (K43 / Garand)", 2),
                        ("Dot Only", 3),
                    ],
                );
                ui.end_row();

                ui.label("Reticle Line Thickness");
                cvar_slider_f32(ui, cvars, "cg_scopeReticleLineThickness", 1.0..=5.0);
                ui.end_row();

                ui.label("Center Dot Thickness");
                cvar_slider_f32(ui, cvars, "cg_scopeReticleDotThickness", 1.0..=5.0);
                ui.end_row();

                ui.label("Reticle Color");
                let active_ret = cvars
                    .get_str("cg_scopeReticleColor")
                    .unwrap_or("#000000FF")
                    .trim()
                    .to_ascii_uppercase();
                ui.horizontal_wrapped(|ui| {
                    for (name, hex) in [
                        ("Black", "#000000FF"),
                        ("Red", "#E83830FF"),
                        ("Green", "#4EE04EFF"),
                        ("Gold", "#D8AE48FF"),
                        ("White", "#F4F2E8FF"),
                    ] {
                        let selected = active_ret == hex || active_ret.eq_ignore_ascii_case(name);
                        let resp = if selected {
                            et_primary_button(ui, name, egui::vec2(54.0, 20.0))
                        } else {
                            et_button(ui, name, egui::vec2(54.0, 20.0))
                        };
                        if resp.clicked() {
                            let _ = cvars.set("cg_scopeReticleColor", hex);
                        }
                    }
                });
                ui.end_row();

                ui.label("Center Dot Color");
                let active_dot = cvars
                    .get_str("cg_scopeReticleDotColor")
                    .unwrap_or("#000000FF")
                    .trim()
                    .to_ascii_uppercase();
                ui.horizontal_wrapped(|ui| {
                    for (name, hex) in [
                        ("Black", "#000000FF"),
                        ("Red", "#E83830FF"),
                        ("Green", "#4EE04EFF"),
                        ("Gold", "#D8AE48FF"),
                        ("Cyan", "#40E8F0FF"),
                    ] {
                        let selected = active_dot == hex || active_dot.eq_ignore_ascii_case(name);
                        let resp = if selected {
                            et_primary_button(ui, name, egui::vec2(54.0, 20.0))
                        } else {
                            et_button(ui, name, egui::vec2(54.0, 20.0))
                        };
                        if resp.clicked() {
                            let _ = cvars.set("cg_scopeReticleDotColor", hex);
                        }
                    }
                });
                ui.end_row();

                ui.label("Default Sniper Zoom FOV");
                cvar_slider_f32(ui, cvars, "cg_zoomDefaultSniper", 4.0..=32.0);
                ui.end_row();

                ui.label("Scoped Sensitivity Scale");
                cvar_slider_f32(ui, cvars, "cg_scopedSensitivityScaler", 0.1..=1.5);
                ui.end_row();
            });
    });
}

fn render_import_tab(
    ui: &mut egui::Ui,
    draft: &mut SettingsDraft,
    cvars: &mut CvarRegistry,
    binds: &mut KeyBindTable,
    input: &mut InputSettings,
    hud: &mut HudViewModel,
) {
    et_subwindow(ui, "IMPORT CLASSIC ETCONFIG.CFG", |ui| {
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
            let path_w = (ui.available_width() - 126.0).max(140.0);
            ui.add(
                egui::TextEdit::singleline(&mut draft.import_path)
                    .desired_width(path_w)
                    .hint_text("~/.etlegacy/etmain/profiles/<name>/etconfig.cfg"),
            );
            if et_button(ui, "LOAD & IMPORT", egui::vec2(116.0, 22.0)).clicked() {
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
                            "Successfully loaded and imported etconfig.cfg.".to_owned();
                        draft.last_import_report = Some(report);
                    }
                    Err(err) => {
                        draft.import_error = true;
                        draft.import_status = format!("Could not read file: {err}");
                    }
                }
            }
        });

        ui.add_space(8.0);
        ui.label("Or paste `etconfig.cfg` snippet below:");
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
        if et_primary_button(ui, "IMPORT PASTED CONFIG", egui::vec2(180.0, 24.0)).clicked() {
            let report = import_etconfig_cfg(&draft.import_text, cvars, binds);
            draft.sync_from_cvars(cvars);
            input.sync_from_cvars(cvars);
            sync_hud_from_cvars(hud, cvars);
            draft.display = None;
            draft.import_error = false;
            draft.import_status = "Imported pasted etconfig.cfg.".to_owned();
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
            if !report.followed_execs.is_empty() {
                ui.label(
                    egui::RichText::new(format!("Included: {}", report.followed_execs.join(", ")))
                        .monospace()
                        .size(12.0),
                );
            }
            if !report.skipped_execs.is_empty() {
                ui.label(
                    egui::RichText::new(format!(
                        "Not imported (exec includes; load the file by path or import them too): {}",
                        report.skipped_execs.join(", ")
                    ))
                    .monospace()
                    .size(12.0)
                    .color(egui_colors::TEXT_MUTED),
                );
            }
        }
    });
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
            ("Center View", "centerview"),
        ],
    ),
    (
        "Weapons",
        &[
            ("Attack", "+attack"),
            ("Switch to Alternate", "weapalt"),
            ("Reload Weapon", "+reload"),
            ("Binoculars Zoom", "+zoom"),
            ("Weapon Zoom", "+weapzoom"),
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
            ("Slot 9", "weaponbank 9"),
            ("Slot 10", "weaponbank 10"),
            ("Zoom In", "zoomin"),
            ("Zoom Out", "zoomout"),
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
            ("Call Vote Menu", "callvotemenu"),
            ("Pause / In-Game Menu", "togglemenu"),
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
            ("Record Replay", "autoRecord"),
            ("Enemy Spawntimer Reset", "timerReset"),
            ("Console", "toggleconsole"),
        ],
    ),
];

/// Keys bound to `command` (ASCII case-insensitive), ordered by key name.
#[must_use]
pub fn keys_for_command(binds: &KeyBindTable, command: &str) -> Vec<InputKey> {
    let mut keys: Vec<InputKey> = binds
        .iter()
        .filter(|(_, cmd)| cmd.trim().eq_ignore_ascii_case(command))
        .map(|(key, _)| key)
        .collect();
    keys.sort_unstable_by_key(|k| k.to_quake_name());
    keys
}

/// Non-gamepad (keyboard & mouse) keys bound to `command`, ordered by key name.
#[must_use]
pub fn keyboard_keys_for_command(binds: &KeyBindTable, command: &str) -> Vec<InputKey> {
    let mut keys: Vec<InputKey> = binds
        .iter()
        .filter(|(k, cmd)| {
            !matches!(k, InputKey::Pad(_)) && cmd.trim().eq_ignore_ascii_case(command)
        })
        .map(|(key, _)| key)
        .collect();
    keys.sort_unstable_by_key(|k| k.to_quake_name());
    keys
}

/// Binds `key` as the `slot`-th key of `command`, replacing the key currently in that slot.
pub fn rebind_slot(binds: &mut KeyBindTable, command: &str, slot: usize, key: InputKey) {
    let keys = if matches!(key, InputKey::Pad(_)) {
        keys_for_command(binds, command)
    } else {
        keyboard_keys_for_command(binds, command)
    };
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

/// Unbinds every keyboard/mouse key bound to `command`, preserving gamepad bindings.
pub fn clear_keyboard_command(binds: &mut KeyBindTable, command: &str) {
    for key in keyboard_keys_for_command(binds, command) {
        binds.unbind(key);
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
            scale: v.scale,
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

/// View & HUD page: weapon model, compass, readouts, damage feedback and hints
/// (`options_customise_hud.menu` / ET:Legacy `cg_cvars.c`).
fn render_view_settings(ui: &mut egui::Ui, cvars: &mut CvarRegistry) {
    et_subwindow(ui, "VIEW & COMPASS", |ui| {
        egui::Grid::new("settings_view_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label("Weapon Model (cg_drawGun)");
                cvar_choice(
                    ui,
                    cvars,
                    "cg_drawGun",
                    &[("Hidden", 0), ("Shown", 1), ("Melee & grenades only", 2)],
                );
                ui.end_row();

                ui.label("Compass (cg_drawCompass)");
                cvar_checkbox(ui, cvars, "cg_drawCompass", "Enabled");
                ui.end_row();

                ui.label("Compass Style (cg_compassStyle)");
                cvar_bits(
                    ui,
                    cvars,
                    "cg_compassStyle",
                    crate::ui::compass::COMPASS_DECOR | crate::ui::compass::COMPASS_CARDINAL_POINTS,
                    &[
                        (crate::ui::compass::COMPASS_SQUARE, "Square"),
                        (crate::ui::compass::COMPASS_DECOR, "Decor"),
                        (crate::ui::compass::COMPASS_CARDINAL_POINTS, "Cardinals"),
                        (crate::ui::compass::COMPASS_POINT_TOWARD_NORTH, "North up"),
                    ],
                );
                ui.end_row();

                ui.label("Cursor Hints (cg_cursorHints)");
                cvar_checkbox(ui, cvars, "cg_cursorHints", "Enabled");
                ui.end_row();
            });
    });

    ui.add_space(6.0);

    et_subwindow(ui, "READOUTS", |ui| {
        egui::Grid::new("settings_readouts_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                for (name, label) in [
                    ("cg_drawFPS", "Frame Rate (cg_drawFPS)"),
                    ("cg_drawSpeed", "Speed (cg_drawSpeed)"),
                    ("cg_drawTime", "Clock (cg_drawTime)"),
                    ("cg_drawPing", "Ping (cg_drawPing)"),
                    ("cg_drawSnapshot", "Snapshot Info (cg_drawSnapshot)"),
                    ("cg_lagometer", "Lagometer (cg_lagometer)"),
                    (
                        "cg_drawReinforcementTime",
                        "Reinforcement Timer (cg_drawReinforcementTime)",
                    ),
                ] {
                    ui.label(label);
                    cvar_checkbox(ui, cvars, name, "Show");
                    ui.end_row();
                }
            });
    });

    ui.add_space(6.0);

    et_subwindow(ui, "DAMAGE FEEDBACK", |ui| {
        egui::Grid::new("settings_damage_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label("Blood Flash (cg_bloodFlash)");
                cvar_slider_f32(ui, cvars, "cg_bloodFlash", 0.0..=1.0);
                ui.end_row();

                ui.label("Damage Blend (cg_bloodDamageBlend)");
                cvar_slider_f32(ui, cvars, "cg_bloodDamageBlend", 0.0..=1.0);
                ui.end_row();
            });
    });

    ui.add_space(6.0);

    et_subwindow(ui, "WEATHER", |ui| {
        egui::Grid::new("settings_weather_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                // `CG_AddAtmosphericEffects`: 0 off, below 1 scales the drops (#289).
                ui.label("Rain / Snow (cg_atmosphericEffects)");
                cvar_slider_f32(ui, cvars, "cg_atmosphericEffects", 0.0..=1.0);
                ui.end_row();
            });
    });

    ui.add_space(6.0);

    et_subwindow(ui, "SEASONAL", |ui| {
        egui::Grid::new("settings_seasonal_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                // `vfx::seasonal`: auto = 15 December – 6 January.
                ui.label("Christmas Mode (cg_seasonal)");
                cvar_choice(
                    ui,
                    cvars,
                    crate::vfx::seasonal::SEASONAL_CVAR,
                    &[("Off", 0), ("Auto (15 Dec - 6 Jan)", 1), ("Always", 2)],
                );
                ui.end_row();
            });
    });

    ui.add_space(6.0);
}

#[allow(clippy::too_many_lines)]
fn render_display_tab(
    ui: &mut egui::Ui,
    draft: &mut SettingsDraft,
    cvars: &mut CvarRegistry,
    mut video: Option<&mut VideoState>,
    now: f64,
    monitors: &[String],
) {
    let display = draft
        .display
        .get_or_insert_with(|| DisplayDraft::from_cvars(cvars));

    et_subwindow(ui, "RESOLUTION & WINDOW", |ui| {
        egui::Grid::new("settings_display_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                let is_borderless = display.window_mode == DisplayWindowMode::Borderless;
                let borderless_tip = "Borderless Fullscreen always fills the selected monitor.";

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
                        "Borderless Fullscreen",
                    );
                    ui.radio_value(
                        &mut display.window_mode,
                        DisplayWindowMode::Fullscreen,
                        "Fullscreen",
                    );
                });
                ui.end_row();

                ui.label("Resolution (r_mode)");
                ui.add_enabled_ui(!is_borderless, |ui| {
                    egui::ComboBox::from_id_salt("settings_r_mode")
                        .selected_text(if is_borderless {
                            mode_label(-2)
                        } else {
                            mode_label(display.mode)
                        })
                        .width(220.0)
                        .show_ui(ui, |ui| {
                            for mode in -2..=20 {
                                ui.selectable_value(&mut display.mode, mode, mode_label(mode));
                            }
                        });
                })
                .response
                .on_disabled_hover_text(borderless_tip);
                ui.end_row();

                if !is_borderless && display.mode == -1 {
                    ui.label("Custom size");
                    ui.horizontal(|ui| {
                        ui.add(egui::DragValue::new(&mut display.custom_width).range(320..=7680));
                        ui.label("x");
                        ui.add(egui::DragValue::new(&mut display.custom_height).range(240..=4320));
                    });
                    ui.end_row();
                }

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
                ui.add_enabled_ui(display.window_mode == DisplayWindowMode::Windowed, |ui| {
                    ui.checkbox(&mut display.center, "");
                })
                .response
                .on_disabled_hover_text("Only applies in Windowed mode.");
                ui.end_row();

                ui.label("Render scale (r_scale)");
                ui.add(egui::Slider::new(&mut display.scale, 0.2..=4.0))
                    .on_hover_text("Scales display/render resolution factor (HiDPI / scaling).");
                ui.end_row();
            });

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let changed = *display != DisplayDraft::from_cvars(cvars);
            ui.add_enabled_ui(changed, |ui| {
                if et_primary_button(ui, "APPLY", egui::vec2(92.0, 24.0)).clicked() {
                    let previous = snapshot_video_cvars(cvars);
                    display.write_cvars(cvars);
                    if let Some(video) = video.as_deref_mut() {
                        video.begin_change(cvars, previous, now);
                    }
                }
            });
            if et_button(ui, "VID_RESTART", egui::vec2(110.0, 24.0)).clicked()
                && let Some(video) = video
            {
                video.request_vid_restart(cvars);
            }
            if et_cancel_button(ui, "RESET", egui::vec2(82.0, 24.0)).clicked() {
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
    });

    ui.add_space(6.0);

    et_subwindow(ui, "INTERFACE SCALING (LIVE)", |ui| {
        egui::Grid::new("settings_ui_scale_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                let raw_scale = cvars.get_f32("ui_scale").unwrap_or(0.0);
                let mut auto = !(raw_scale.is_finite() && raw_scale > 0.0);
                let current_zoom = ui.ctx().zoom_factor();

                ui.label("Menu / UI Scale (ui_scale)");
                ui.horizontal(|ui| {
                    if ui
                        .checkbox(&mut auto, "Auto")
                        .on_hover_text(
                            "Automatically scales menus for 1440p, ultrawide, and 4K displays.",
                        )
                        .changed()
                    {
                        if auto {
                            let _ = cvars.set_f32("ui_scale", 0.0);
                        } else {
                            let snapped = ((current_zoom * 20.0).round() / 20.0)
                                .clamp(crate::ui::UI_SCALE_MIN, crate::ui::UI_SCALE_MAX);
                            let _ = cvars.set("ui_scale", &format!("{snapped:.2}"));
                        }
                    }
                    let mut manual = if auto { current_zoom } else { raw_scale }
                        .clamp(crate::ui::UI_SCALE_MIN, crate::ui::UI_SCALE_MAX);
                    let slider = ui.add(
                        egui::Slider::new(
                            &mut manual,
                            crate::ui::UI_SCALE_MIN..=crate::ui::UI_SCALE_MAX,
                        )
                        .step_by(0.05)
                        .fixed_decimals(2)
                        .suffix("x"),
                    );
                    if slider.changed() {
                        let _ = cvars.set("ui_scale", &format!("{manual:.2}"));
                    }
                    let pct = (current_zoom * 100.0).round() as i32;
                    let note = if auto {
                        format!("{pct}% (Auto)")
                    } else {
                        format!("{pct}%")
                    };
                    ui.label(
                        egui::RichText::new(note)
                            .monospace()
                            .size(11.0)
                            .color(egui_colors::TEXT_MUTED),
                    );
                });
                ui.end_row();
            });
    });

    ui.add_space(6.0);

    et_subwindow(ui, "FRAME PACING", |ui| {
        egui::Grid::new("settings_pacing_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label("Vertical sync (r_swapInterval)");
                cvar_checkbox(ui, cvars, "r_swapInterval", "Enabled");
                ui.end_row();
                ui.label("Render FPS cap (r_maxfps)");
                ui.horizontal(|ui| {
                    cvar_choice(
                        ui,
                        cvars,
                        "r_maxfps",
                        &[
                            ("60", 60),
                            ("120", 120),
                            ("144", 144),
                            ("240", 240),
                            ("360", 360),
                            ("Unlimited", 0),
                        ],
                    );
                    cvar_slider_i32(ui, cvars, "r_maxfps", 0..=1000);
                });
                ui.end_row();
                ui.label("Physics / Tick rate (com_maxfps)");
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
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new(
                "Decoupled: rendering interpolates smoothly up to Render FPS while physics and server usercmds stay locked to com_maxfps.",
            )
            .size(11.0)
            .color(egui_colors::TEXT_MUTED),
        );
    });

    ui.add_space(6.0);

    et_subwindow(ui, "GAMMA CALIBRATION", |ui| {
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
            egui::RichText::new(
                "Raise gamma until the left square is barely visible and the right one is not washed out.",
            )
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
    });
}

fn render_network_tab(ui: &mut egui::Ui, cvars: &mut CvarRegistry) {
    et_subwindow(ui, "CONNECTION PRESETS", |ui| {
        ui.horizontal_wrapped(|ui| {
            for (i, (label, ..)) in NETWORK_PRESETS.iter().enumerate() {
                if et_button(ui, label, egui::vec2(106.0, 22.0)).clicked() {
                    apply_network_preset(cvars, i);
                }
            }
        });
    });
    ui.add_space(6.0);
    et_subwindow(ui, "NETWORK TUNING", |ui| {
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
    });
}

fn render_game_tab(ui: &mut egui::Ui, draft: &SettingsDraft, cvars: &mut CvarRegistry) {
    et_subwindow(ui, "PLAYER IDENTITY", |ui| {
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
    });
    ui.add_space(6.0);
    et_subwindow(ui, "GAMEPLAY & WEAPONS", |ui| {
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
    });
    ui.add_space(6.0);
    et_subwindow(ui, "CHAT & QUICK MESSAGES", |ui| {
        egui::Grid::new("settings_game_chat_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label("Quick Chat Keys (cg_quickMessageAlt)");
                cvar_choice(
                    ui,
                    cvars,
                    "cg_quickMessageAlt",
                    &[("Letters", 0), ("Numbers", 1)],
                );
                ui.end_row();
                ui.label("Team Chats Only (cg_teamChatsOnly)");
                cvar_checkbox(ui, cvars, "cg_teamChatsOnly", "Hide global chat");
                ui.end_row();
                ui.label("Name Mentions (cg_teamChatMention)");
                cvar_checkbox(ui, cvars, "cg_teamChatMention", "Highlight & beep");
                ui.end_row();
                ui.label("Chat Line Time (cg_teamChatTime)");
                ui.horizontal(|ui| {
                    cvar_slider_i32(ui, cvars, "cg_teamChatTime", 1000..=30000);
                    ui.label(egui::RichText::new("ms").size(11.0));
                });
                ui.end_row();
            });
    });
    ui.add_space(6.0);
    et_subwindow(ui, "LANGUAGE", |ui| {
        ui.horizontal(|ui| {
            ui.label("UI Language (cl_lang)");
            let current = cvars
                .get_str("cl_lang")
                .unwrap_or(crate::i18n::DEFAULT_LANGUAGE)
                .to_owned();
            egui::ComboBox::from_id_salt("settings_cl_lang")
                .selected_text(crate::i18n::language_name(&current))
                .show_ui(ui, |ui| {
                    for code in &draft.languages {
                        let selected = code.eq_ignore_ascii_case(&current);
                        if ui
                            .selectable_label(selected, crate::i18n::language_name(code))
                            .clicked()
                            && !selected
                        {
                            // Applied next frame by `i18n::apply_language_system`.
                            let _ = cvars.set("cl_lang", code);
                        }
                    }
                });
        });
    });
}

fn render_downloads_tab(ui: &mut egui::Ui, cvars: &mut CvarRegistry) {
    et_subwindow(ui, "SERVER AUTODOWNLOADS", |ui| {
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
        cvar_checkbox(
            ui,
            cvars,
            "cl_mirrorFallback",
            "Fall back to community mirrors (cl_mirrorFallback)",
        );
    });
    ui.add_space(6.0);
    crate::ui::update::render_options_update_section(ui, cvars);
}

fn render_screenshots_tab(ui: &mut egui::Ui, cvars: &mut CvarRegistry) {
    et_subwindow(ui, "SCREENSHOTS & DEMOS", |ui| {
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
    });
}

fn render_console_tab(ui: &mut egui::Ui, cvars: &mut CvarRegistry) {
    et_subwindow(ui, "DROP-DOWN CONSOLE", |ui| {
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
                ui.label("Draw notify lines (con_drawnotify)");
                cvar_checkbox(ui, cvars, "con_drawnotify", "Enabled");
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
    fn import_keeps_vstr_scripts_supported_cvars_flags_and_requoted_binds() {
        let cfg = r#"
seta fov_toggle "vstr fov1"
seta fov1 "cg_fov 90; set fov_toggle vstr fov2"
seta fov2 "cg_fov 110; set fov_toggle vstr fov1"
seta spawn1 "setspawnpt 1"
seta unused_junk "1"
bind f "vstr fov_toggle"
bind F1 +vstr spawn1 spawn2
bind k echo "hello; world"
seta con_notifytime "5"
seta r_picmip "1"
seta ui_browserShowFull "1"
set cl_note "one shot"
setu cl_wwwDownloadAlias "x"
seta fs_game "legacy"
seta net_enabled "3"
seta rconPassword "secret"
seta cl_guid "ABCDEF"
"#;
        let mut cvars = CvarStore::default().0;
        cvars
            .register("con_notifytime", "3", CvarFlags::ARCHIVE)
            .unwrap();
        cvars.register("r_lockpvs", "0", CvarFlags::CHEAT).unwrap();
        let mut binds = KeyBindTable::default_et();
        let report =
            import_etconfig_cfg(&format!("{cfg}seta r_lockpvs 1\n"), &mut cvars, &mut binds);

        // Script cvars called by binds / scripts survive; unreferenced unknown ones do not.
        assert_eq!(cvars.get_str("fov_toggle"), Some("vstr fov1"));
        assert_eq!(
            cvars.get_str("fov1"),
            Some("cg_fov 90; set fov_toggle vstr fov2")
        );
        assert!(cvars.get("fov2").is_some());
        assert_eq!(cvars.get_str("spawn1"), Some("setspawnpt 1"));
        assert!(cvars.get("unused_junk").is_none());
        assert!(
            cvars
                .get("fov_toggle")
                .unwrap()
                .flags()
                .contains(CvarFlags::ARCHIVE)
        );

        // Supported client cvars outside the old whitelist import.
        assert_eq!(cvars.get_i32("con_notifytime"), Some(5));
        assert_eq!(cvars.get_i32("r_picmip"), Some(1));
        assert_eq!(cvars.get_i32("ui_browserShowFull"), Some(1));

        // `set` / `setu` keep their own flags instead of being forced to ARCHIVE.
        let note = cvars.get("cl_note").unwrap();
        assert_eq!(note.value(), "one shot");
        assert!(!note.flags().contains(CvarFlags::ARCHIVE));
        let alias = cvars.get("cl_wwwDownloadAlias").unwrap();
        assert!(alias.flags().contains(CvarFlags::USERINFO));
        assert!(!alias.flags().contains(CvarFlags::ARCHIVE));

        // System, secret and cheat cvars stay blocked.
        for blocked in [
            "fs_game",
            "net_enabled",
            "rconPassword",
            "cl_guid",
            "r_lockpvs",
        ] {
            assert!(
                report.skipped_cvars.iter().any(|n| n == blocked),
                "{blocked} must be skipped"
            );
        }
        assert_eq!(cvars.get_i32("r_lockpvs"), Some(0));

        // Multi-token binds keep their quoting.
        assert_eq!(binds.get_by_name("k"), Some("echo \"hello; world\""));
        assert_eq!(binds.get_by_name("f"), Some("vstr fov_toggle"));
        assert_eq!(binds.get_by_name("F1"), Some("+vstr spawn1 spawn2"));
        assert!(report.skipped_execs.is_empty());
    }

    #[test]
    fn import_follows_exec_includes_and_reports_unresolved_ones() {
        let root = std::env::temp_dir().join(format!("etgold-import-exec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let profile = root.join("etmain/profiles/player");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(
            profile.join("etconfig.cfg"),
            "exec binds\nexec scripts/loop.cfg\nexec missing.cfg\nseta cg_fov 100\n",
        )
        .unwrap();
        // Game-relative include (next to `profiles/`).
        std::fs::write(root.join("etmain/binds.cfg"), "bind k \"vstr hello\"\n").unwrap();
        std::fs::create_dir_all(root.join("etmain/scripts")).unwrap();
        std::fs::write(
            root.join("etmain/scripts/loop.cfg"),
            "seta hello \"echo hi\"\nexec scripts/loop.cfg\n",
        )
        .unwrap();

        let path = profile.join("etconfig.cfg");
        let text = std::fs::read_to_string(&path).unwrap();
        let mut cvars = CvarStore::default().0;
        let mut binds = KeyBindTable::empty();
        let mut resolve = import_exec_resolver(&path);
        let report = import_etconfig_cfg_with(&text, &mut cvars, &mut binds, &mut resolve);
        assert_eq!(report.followed_execs, vec!["binds.cfg", "scripts/loop.cfg"]);
        // The self-include is a cycle; `missing.cfg` does not exist.
        assert_eq!(
            report.skipped_execs,
            vec!["scripts/loop.cfg", "missing.cfg"]
        );
        assert_eq!(binds.get_by_name("k"), Some("vstr hello"));
        assert_eq!(cvars.get_str("hello"), Some("echo hi"));
        assert_eq!(cvars.get_i32("cg_fov"), Some(100));

        // Pasted text cannot follow includes: they are reported, not silently dropped.
        let pasted = import_etconfig_cfg("exec autoexec.cfg\n", &mut cvars, &mut binds);
        assert_eq!(pasted.skipped_execs, vec!["autoexec.cfg"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn keybind_categories_cover_every_default_bind_and_fix_broken_targets() {
        let table = KeyBindTable::default_et();
        let all_cmds: Vec<&str> = KEYBIND_CATEGORIES
            .iter()
            .flat_map(|(_, actions)| actions.iter().map(|(_, c)| *c))
            .collect();
        for (_, command) in table.sorted_entries() {
            assert!(
                all_cmds.iter().any(|c| c.eq_ignore_ascii_case(command)),
                "default bind {command:?} has no remap row"
            );
        }
        assert!(
            !all_cmds.iter().any(|c| c.eq_ignore_ascii_case("spawnmenu")),
            "broken 'spawnmenu' target must be removed"
        );
        assert!(
            !all_cmds
                .iter()
                .any(|c| c.eq_ignore_ascii_case("toggleRecord")),
            "broken 'toggleRecord' target must be removed"
        );
        assert!(
            all_cmds
                .iter()
                .any(|c| c.eq_ignore_ascii_case("openlimbomenu"))
        );
        assert!(
            all_cmds
                .iter()
                .any(|c| c.eq_ignore_ascii_case("autoRecord"))
        );
    }

    #[test]
    fn keybind_rows_are_unique_and_resolve_to_real_commands() {
        let rows: Vec<&str> = KEYBIND_CATEGORIES
            .iter()
            .flat_map(|(_, actions)| actions.iter().map(|(_, c)| *c))
            .collect();
        for (i, command) in rows.iter().enumerate() {
            assert!(
                !rows[..i].iter().any(|c| c.eq_ignore_ascii_case(command)),
                "duplicate remap row for {command:?}"
            );
            // Every `+action` row is a `kbutton_t` or a held UI command (`+scores`, ...).
            if command.starts_with('+') {
                let ui_held = [
                    "+scores",
                    "+mapexpand",
                    "+stats",
                    "+topshots",
                    "+objectives",
                    // ET:Legacy `+weapzoom`: a cgame command (`CG_WeapzoomDown_f`).
                    "+weapzoom",
                ];
                assert!(
                    command
                        .strip_prefix('+')
                        .is_some_and(|name| crate::input::KBUTTON_NAMES.contains(&name))
                        || ui_held.contains(command),
                    "{command:?} has no +/- handler"
                );
            }
        }
    }

    #[test]
    fn keybind_remapper_captures_mouse_wheel() {
        use bevy::input::mouse::{AccumulatedMouseScroll, MouseScrollUnit};

        let mut app = App::new();
        app.init_resource::<BindKeyInput>()
            .init_resource::<PadKeyInput>()
            .init_resource::<ButtonInput<MouseButton>>()
            .init_resource::<AccumulatedMouseScroll>()
            .init_resource::<SettingsDraft>()
            .insert_resource(KeyBindTable::empty())
            .add_systems(Update, capture_keybind_remap_system);
        for (command, dy, key) in [
            ("weapnext", -1.0, InputKey::WheelDown),
            ("weapprev", 3.5, InputKey::WheelUp),
        ] {
            app.world_mut()
                .resource_mut::<SettingsDraft>()
                .listening_for_command = Some(command.to_owned());
            app.insert_resource(AccumulatedMouseScroll {
                unit: MouseScrollUnit::Pixel,
                delta: Vec2::new(0.0, dy),
            });
            app.update();
            assert_eq!(
                app.world().resource::<KeyBindTable>().get(key),
                Some(command)
            );
            let draft = app.world().resource::<SettingsDraft>();
            assert!(!draft.is_listening_for_remap());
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

    #[test]
    fn two_way_cvar_sync_does_not_clobber_unrelated_cvars() {
        let mut cvars = CvarStore::default().0;
        crate::audio::settings::register_audio_cvars(&mut cvars);
        register_settings_cvars(&mut cvars);

        // Simulate values loaded from etconfig.cfg / console.
        cvars.set("cg_fov", "110").unwrap();
        cvars.set("s_volume", "0.32").unwrap();
        cvars.set("s_musicvolume", "0.15").unwrap();
        cvars.set_bool("s_muteWhenUnfocused", true).unwrap();
        cvars.force_set("s_device", "USB DAC").unwrap();
        cvars.set_i32("r_shadowQuality", 3).unwrap();

        let mut draft = SettingsDraft::default();
        draft.sync_from_cvars(&cvars);
        assert_eq!(draft.fov_deg, 110);
        assert!((draft.master_volume - 0.32).abs() < 1e-4);
        assert!((draft.music_volume - 0.15).abs() < 1e-4);
        assert!(draft.mute_when_unfocused);
        assert_eq!(draft.audio_device, "USB DAC");
        assert_eq!(draft.shadow_quality, 3);

        // Changing ONLY bloom must NEVER overwrite cg_fov, s_volume, s_musicvolume, or shadow,
        // and switches the preset state to Custom.
        draft.set_bloom_intensity(0.75, &mut cvars);
        assert!((cvars.get_f32("r_bloomIntensity").unwrap() - 0.75).abs() < 1e-4);
        assert_eq!(draft.preset, GraphicsPreset::Custom);
        assert_eq!(cvars.get_str("r_visualPreset"), Some("custom"));
        assert_eq!(cvars.get_i32("cg_fov"), Some(110));
        assert!((cvars.get_f32("s_volume").unwrap() - 0.32).abs() < 1e-4);
        assert!((cvars.get_f32("s_musicVolume").unwrap() - 0.15).abs() < 1e-4);
        assert_eq!(cvars.get_i32("r_shadowQuality"), Some(3));

        // Applying a visual preset updates the 6 graphics cvars without clobbering FOV or audio!
        draft.apply_preset(GraphicsPreset::Classic, &mut cvars);
        assert_eq!(draft.preset, GraphicsPreset::Classic);
        assert_eq!(cvars.get_str("r_visualPreset"), Some("classic"));
        assert_eq!(cvars.get_i32("r_shadowQuality"), Some(0));
        assert_eq!(cvars.get_i32("r_particleQuality"), Some(0));
        assert_eq!(cvars.get_i32("cg_fov"), Some(110));
        assert!((cvars.get_f32("s_volume").unwrap() - 0.32).abs() < 1e-4);
        assert!((cvars.get_f32("s_musicVolume").unwrap() - 0.15).abs() < 1e-4);
    }

    #[test]
    fn graphics_presets_detect_et_gold_classic_and_custom() {
        let mut cvars = CvarStore::default().0;
        let mut draft = SettingsDraft::default();
        draft.sync_from_cvars(&cvars);
        assert_eq!(draft.preset, GraphicsPreset::EtGold);
        assert_eq!(GraphicsPreset::EtGold.label(), "ET Gold");
        assert_eq!(GraphicsPreset::Classic.label(), "Classic");
        assert_eq!(GraphicsPreset::Custom.label(), "Custom");

        // Changing FOV leaves the preset untouched.
        draft.set_fov(105, &mut cvars);
        assert_eq!(draft.preset, GraphicsPreset::EtGold);

        // Tweaking any graphics option switches to Custom.
        draft.set_ssao(true, &mut cvars);
        assert_eq!(draft.preset, GraphicsPreset::Custom);
        assert_eq!(cvars.get_str("r_visualPreset"), Some("custom"));

        // Restoring the option brings it back to ET Gold automatically.
        draft.set_ssao(false, &mut cvars);
        assert_eq!(draft.preset, GraphicsPreset::EtGold);
        assert_eq!(cvars.get_str("r_visualPreset"), Some("etgold"));

        // Applying Classic and tweaking an option transitions Classic -> Custom -> Classic.
        draft.apply_preset(GraphicsPreset::Classic, &mut cvars);
        assert_eq!(draft.preset, GraphicsPreset::Classic);
        draft.set_water_quality(1, &mut cvars);
        assert_eq!(draft.preset, GraphicsPreset::Custom);
        assert_eq!(cvars.get_str("r_visualPreset"), Some("custom"));
        draft.set_water_quality(0, &mut cvars);
        assert_eq!(draft.preset, GraphicsPreset::Classic);
        assert_eq!(cvars.get_str("r_visualPreset"), Some("classic"));
        assert_eq!(draft.graduated, GraduatedEnhancements::classic());

        // Returning to ET Gold restores all graduated enhancements; toggling any graduated
        // control transitions ET Gold -> Custom -> ET Gold cleanly without touching FOV (#13).
        draft.apply_preset(GraphicsPreset::EtGold, &mut cvars);
        assert_eq!(draft.preset, GraphicsPreset::EtGold);
        assert_eq!(draft.graduated, GraduatedEnhancements::et_gold());
        assert_eq!(cvars.get_bool("r_expIbl"), Some(true));
        assert_eq!(cvars.get_str("r_expShadowFilter"), Some("gaussian"));
        assert_eq!(cvars.get_bool("r_expContactShadows"), Some(false));

        draft.set_graduated_ibl(false, &mut cvars);
        assert_eq!(draft.preset, GraphicsPreset::Custom);
        assert_eq!(cvars.get_str("r_visualPreset"), Some("custom"));
        assert_eq!(cvars.get_bool("r_expIbl"), Some(false));
        assert_eq!(cvars.get_i32("cg_fov"), Some(105));

        draft.set_graduated_ibl(true, &mut cvars);
        assert_eq!(draft.preset, GraphicsPreset::EtGold);
        assert_eq!(cvars.get_str("r_visualPreset"), Some("etgold"));

        draft.set_graduated_shadow_filter(VisualLabShadowFilter::Hardware2x2, &mut cvars);
        assert_eq!(draft.preset, GraphicsPreset::Custom);
        draft.set_graduated_contact_shadows(false, &mut cvars);
        assert_eq!(draft.preset, GraphicsPreset::Custom);
        draft.apply_preset(GraphicsPreset::EtGold, &mut cvars);
        assert_eq!(draft.preset, GraphicsPreset::EtGold);
        assert_eq!(draft.graduated, GraduatedEnhancements::et_gold());
        assert!(draft.texture_streaming);
        assert_eq!(draft.texture_vram_budget_mb, 0);

        // Tweaking Texture Streaming / VRAM Budget switches ET Gold -> Custom -> ET Gold (#18).
        draft.set_texture_vram_budget_mb(512, &mut cvars);
        assert_eq!(draft.preset, GraphicsPreset::Custom);
        assert_eq!(cvars.get_i32("r_textureVramBudgetMb"), Some(512));
        draft.set_texture_vram_budget_mb(0, &mut cvars);
        assert_eq!(draft.preset, GraphicsPreset::EtGold);
        draft.set_texture_streaming(false, &mut cvars);
        assert_eq!(draft.preset, GraphicsPreset::Custom);
        assert_eq!(cvars.get_bool("r_textureStreaming"), Some(false));
        draft.set_texture_streaming(true, &mut cvars);
        assert_eq!(draft.preset, GraphicsPreset::EtGold);
        assert_eq!(cvars.get_i32("cg_fov"), Some(105));

        // Applying Classic turns streaming off and keeps Classic preset detection intact.
        draft.apply_preset(GraphicsPreset::Classic, &mut cvars);
        assert_eq!(draft.preset, GraphicsPreset::Classic);
        assert!(!draft.texture_streaming);
        assert_eq!(draft.texture_vram_budget_mb, 0);
        assert_eq!(cvars.get_bool("r_textureStreaming"), Some(false));
        assert_eq!(cvars.get_i32("r_textureVramBudgetMb"), Some(0));
    }

    #[test]
    fn hud_and_crosshair_cvars_sync_and_cg_auto_folders_default_is_unified() {
        let mut cvars = CvarStore::default().0;
        register_settings_cvars(&mut cvars);
        assert_eq!(cvars.get_str("cg_autoFolders"), Some("0"));
        assert!(
            cvars
                .get("cl_wwwDownload")
                .unwrap()
                .flags()
                .contains(CvarFlags::USERINFO)
        );

        cvars.set("cg_hudScale", "1.75").unwrap();
        cvars.set_i32("cg_drawCrosshair", 4).unwrap();
        cvars.set("cg_crosshairSize", "64.0").unwrap();
        cvars.set_i32("cg_customCrosshair", 1).unwrap();
        cvars.set("cg_customCrosshairCrossWidth", "3.5").unwrap();
        cvars.set("cg_customCrosshairCrossGap", "6.0").unwrap();
        cvars.set("cg_customCrosshairDotWidth", "0.0").unwrap();
        cvars.set_bool("cg_crosshairPulse", false).unwrap();

        let mut hud = HudViewModel::default();
        sync_hud_from_cvars(&mut hud, &cvars);
        assert!((hud.hud_scale - 1.75).abs() < 1e-4);
        assert!(hud.crosshair.visible);
        assert!((hud.crosshair.size - 64.0).abs() < 1e-4);
        assert!((hud.crosshair.thickness - 3.5).abs() < 1e-4);
        assert!((hud.crosshair.gap - 6.0).abs() < 1e-4);
        assert!(!hud.crosshair.center_dot);
        assert!(!hud.crosshair.dynamic_spread);
    }

    #[test]
    fn grouped_categories_map_all_tabs_cleanly() {
        assert_eq!(SettingsTab::Game.category(), SettingsCategory::Game);
        assert_eq!(SettingsTab::Hud.category(), SettingsCategory::ViewHud);
        assert_eq!(SettingsTab::Controls.category(), SettingsCategory::Controls);
        assert_eq!(
            SettingsTab::Controller.category(),
            SettingsCategory::Controls
        );
        for sub in SettingsTab::CONTROLS_TABS {
            assert_eq!(sub.category(), SettingsCategory::Controls);
        }
        assert_eq!(
            SettingsTab::ConfigImport.category(),
            SettingsCategory::ImportConfig
        );
        for sub in SettingsTab::SYSTEM_TABS {
            assert_eq!(sub.category(), SettingsCategory::System);
        }
    }

    #[test]
    fn escape_cancelling_remap_does_not_close_options() {
        use bevy::input::keyboard::Key;

        let mut app = App::new();
        app.init_resource::<BindKeyInput>()
            .init_resource::<PadKeyInput>()
            .init_resource::<ButtonInput<MouseButton>>()
            .init_resource::<SettingsDraft>()
            .insert_resource(KeyBindTable::default_et())
            .add_systems(Update, capture_keybind_remap_system);
        app.world_mut()
            .resource_mut::<SettingsDraft>()
            .listening_for_command = Some("+forward".to_owned());

        app.world_mut().resource_mut::<BindKeyInput>().apply(
            KeyCode::Escape,
            &Key::Escape,
            true,
            false,
        );
        app.update();
        let mut draft = app.world_mut().resource_mut::<SettingsDraft>();
        assert!(!draft.is_listening_for_remap(), "Esc cancels the remap");
        assert!(draft.remap_cancelled_by_escape);
        // The same Esc press, seen by the Options window later this frame, must not close it.
        assert!(!escape_closes_options(&mut draft, true));
        // A later Esc (remap no longer pending) closes Options as usual.
        assert!(escape_closes_options(&mut draft, true));
        assert!(!escape_closes_options(&mut draft, false));
        // While listening, Esc never closes Options directly.
        draft.listening_for_command = Some("+back".to_owned());
        assert!(!escape_closes_options(&mut draft, true));
    }

    /// Cvars bound by the View & HUD, Audio and Game pages added for #302.
    const ISSUE_302_CVARS: &[&str] = &[
        "cg_altHud",
        "cg_draw2D",
        "cg_drawGun",
        "cg_cursorHints",
        "cg_drawFPS",
        "cg_drawSpeed",
        "cg_drawTime",
        "cg_drawPing",
        "cg_drawSnapshot",
        "cg_lagometer",
        "cg_drawReinforcementTime",
        "cg_crosshairAlpha",
        "cg_crosshairHealth",
        "cg_drawCrosshairNames",
        "cg_drawCrosshairInfo",
        "cg_drawSpreadScale",
        "cg_announcer",
        "cg_voiceChats",
        "cg_voiceText",
        "cg_teamVoiceChatsOnly",
        "cg_voiceChatsPositional",
        "cg_reinforceWarningAudio",
        "cg_reinforceWarningTime",
        "cg_quickMessageAlt",
        "cg_teamChatsOnly",
        "cg_teamChatMention",
        "cg_teamChatTime",
        "cl_lang",
    ];

    fn registry_with_option_cvars() -> CvarStore {
        let mut store = CvarStore::default();
        crate::ui::hud_timers::register_timer_cvars(&mut store);
        crate::ui::chat::register_chat_cvars(&mut store);
        let reg = &mut store.0;
        register_settings_cvars(reg);
        crate::ui::crosshair::register_crosshair_cvars(reg);
        crate::ui::overlays::register_overlay_cvars(reg);
        crate::ui::hud_layout::register_hud_layout_cvars(reg);
        crate::audio::settings::register_audio_cvars(reg);
        crate::i18n::register_i18n_cvars(reg);
        store
    }

    #[test]
    fn options_pages_bind_registered_archived_cvars() {
        let store = registry_with_option_cvars();
        for name in ISSUE_302_CVARS {
            let cvar = store
                .0
                .get(name)
                .unwrap_or_else(|| panic!("{name} is not registered"));
            assert!(
                cvar.flags().contains(CvarFlags::ARCHIVE),
                "{name} must be archived so Options changes persist"
            );
        }
    }

    #[test]
    fn rendering_hud_audio_and_game_pages_never_writes_cvars() {
        let mut store = registry_with_option_cvars();
        let mut draft = SettingsDraft {
            hud_profiles: vec!["0".to_owned(), "1".to_owned(), "custom1".to_owned()],
            languages: vec!["en".to_owned(), "de".to_owned()],
            ..SettingsDraft::default()
        };
        let mut hud = HudViewModel::default();
        let before = store.0.generation();
        let ctx = egui::Context::default();
        for _ in 0..2 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                render_hud_tab(ui, &mut draft, &mut hud, &mut store.0);
                render_audio_tab(ui, &mut draft, &mut store.0);
                render_game_tab(ui, &draft, &mut store.0);
            });
            out.textures_delta.clear();
        }
        assert_eq!(
            store.0.generation(),
            before,
            "idle pages must not touch cvars"
        );
        assert!(!draft.open_hud_editor);
    }

    #[test]
    fn hud_profile_selection_round_trips_cg_alt_hud() {
        let names = vec!["0".to_owned(), "1".to_owned(), "Custom1".to_owned()];
        assert_eq!(hud_profile_index(&names, ""), Some(0));
        assert_eq!(hud_profile_index(&names, "0"), Some(0));
        assert_eq!(hud_profile_index(&names, "custom1"), Some(2));
        assert_eq!(hud_profile_index(&names, "1"), Some(1));
        assert_eq!(hud_profile_index(&names, "missing"), None);
        assert_eq!(hud_profile_value(0, "0"), "0");
        assert_eq!(hud_profile_value(2, "Custom1"), "Custom1");
        for (i, name) in names.iter().enumerate() {
            assert_eq!(
                hud_profile_index(&names, &hud_profile_value(i, name)),
                Some(i)
            );
        }
    }

    #[test]
    fn new_weapon_and_view_binds_have_remap_rows() {
        let all: Vec<&str> = KEYBIND_CATEGORIES
            .iter()
            .flat_map(|(_, actions)| actions.iter().map(|(_, c)| *c))
            .collect();
        for cmd in [
            "weaponbank 9",
            "weaponbank 10",
            "zoomin",
            "zoomout",
            "centerview",
            "MapZoomIn",
            "+stats",
            "+topshots",
        ] {
            assert!(all.contains(&cmd), "{cmd} has no Controls remap row");
        }
    }
}
