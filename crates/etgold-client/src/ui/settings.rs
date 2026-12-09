//! ET:Legacy-styled Options UI: grouped category navigation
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
    BindKeyInput, ControlScheme, ControllerRumbleQueue, GamepadTelemetry, InputKey, InputSettings,
    KeyBindTable, PadKeyInput,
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
    egui_colors, et_box_frame, et_button, et_cancel_button, et_close_x_button, et_ingame_frame,
    et_modal_scrim, et_primary_button, et_segmented_control, et_subwindow,
    et_subwindow_with_header, et_tab_button, et_titlebar, label_quake_colored,
};
use crate::ui::video::{
    self, VideoSettings, VideoState, mode_label, parse_window_location, snapshot_video_cvars,
};

mod audio_tab;
mod controls_tab;
mod crosshair_tab;
mod graphics_tab;
mod hud_tab;
mod import;
mod system_tabs;
mod visual_lab;
mod widgets;
mod window;

pub use controls_tab::{KEYBIND_CATEGORIES, capture_keybind_remap_system};
use import::EtConfigImportReport;
pub use import::import_etconfig_cfg;
pub use window::render_settings_window_system;

use audio_tab::*;
use controls_tab::*;
use crosshair_tab::*;
use graphics_tab::*;
use hud_tab::*;
use import::*;
use system_tabs::*;
use widgets::*;
use window::*;

/// Simplified 6-section Options sidebar grouping that maps cleanly onto [`SettingsTab`] while
/// preserving [`SettingsCategory`] and CLI `--options-tab` compatibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptionsSection {
    /// Graphics presets, quality, HD textures, display resolution & frame pacing.
    Video,
    /// 5-bus audio mixer, output device, and focus mute.
    Audio,
    /// Mouse & keyboard bindings plus controller layout.
    Controls,
    /// Player identity, gameplay preferences, HUD scale, crosshair, and language.
    Gameplay,
    /// Bandwidth presets, server autodownloads, and client updates.
    Network,
    /// Console, screenshots, legacy `etconfig.cfg` import, and experimental Visual Lab.
    Advanced,
}

impl OptionsSection {
    /// Ordered sidebar sections.
    pub const ALL: [Self; 6] = [
        Self::Video,
        Self::Audio,
        Self::Controls,
        Self::Gameplay,
        Self::Network,
        Self::Advanced,
    ];

    /// Primary uppercase sidebar heading.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Video => "VIDEO & GRAPHICS",
            Self::Audio => "AUDIO",
            Self::Controls => "CONTROLS",
            Self::Gameplay => "GAMEPLAY & HUD",
            Self::Network => "NETWORK & UPDATES",
            Self::Advanced => "ADVANCED",
        }
    }

    /// Compact descriptor shown under the sidebar heading.
    #[must_use]
    pub const fn subtitle(self) -> &'static str {
        match self {
            Self::Video => "Display, Presets, Quality, HD",
            Self::Audio => "5-Bus Mixer, Output Device",
            Self::Controls => "Mouse, Keybinds, Controller",
            Self::Gameplay => "Name, FOV, Crosshair, Chat",
            Self::Network => "Bandwidth, Downloads, Updates",
            Self::Advanced => "Console, Shots, Import, Lab",
        }
    }

    /// Sub-tabs hosted inside this section (rendered as an inline segmented bar when `len() > 1`).
    #[must_use]
    pub const fn tabs(self) -> &'static [SettingsTab] {
        match self {
            Self::Video => &[SettingsTab::Graphics, SettingsTab::Display],
            Self::Audio => &[SettingsTab::Audio],
            Self::Controls => &[SettingsTab::Controls, SettingsTab::Controller],
            Self::Gameplay => &[SettingsTab::Game, SettingsTab::Hud],
            Self::Network => &[SettingsTab::Network, SettingsTab::Downloads],
            Self::Advanced => &[
                SettingsTab::Console,
                SettingsTab::Screenshots,
                SettingsTab::ConfigImport,
                SettingsTab::VisualLab,
            ],
        }
    }

    /// Maps any [`SettingsTab`] to its owning consolidated [`OptionsSection`].
    #[must_use]
    pub const fn from_tab(tab: SettingsTab) -> Self {
        match tab {
            SettingsTab::Graphics | SettingsTab::Display => Self::Video,
            SettingsTab::Audio => Self::Audio,
            SettingsTab::Controls | SettingsTab::Controller => Self::Controls,
            SettingsTab::Game | SettingsTab::Hud => Self::Gameplay,
            SettingsTab::Network | SettingsTab::Downloads => Self::Network,
            SettingsTab::Console
            | SettingsTab::Screenshots
            | SettingsTab::ConfigImport
            | SettingsTab::VisualLab => Self::Advanced,
        }
    }
}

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
    /// Opt-in M7 experimental visual enhancements & custom-map diagnostics.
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

    /// All selectable tabs in display order (used for live settings search).
    pub const ALL: [Self; 13] = [
        Self::Graphics,
        Self::Display,
        Self::Audio,
        Self::Controls,
        Self::Controller,
        Self::Game,
        Self::Hud,
        Self::Network,
        Self::Downloads,
        Self::Console,
        Self::Screenshots,
        Self::ConfigImport,
        Self::VisualLab,
    ];

    /// Search keywords matched by the Options sidebar filter.
    #[must_use]
    pub const fn search_keywords(self) -> &'static str {
        match self {
            Self::Graphics => {
                "graphics preset etgold classic custom shadows ssao bloom anti-aliasing fxaa msaa water particles fov hd textures streaming vram ibl foliage pbr r_shadowquality r_ssao cg_fov"
            }
            Self::Display => {
                "display resolution monitor fullscreen borderless windowed vsync fps cap maxfps gamma intensity ui scale render scale vid_restart r_mode r_scale ui_scale com_maxfps r_maxfps"
            }
            Self::Audio => {
                "audio sound volume master sfx music voice ui announcer vsay output device mute unfocused minimized reinforce warning s_volume s_device"
            }
            Self::Controls => {
                "controls mouse sensitivity raw input invert y pitch keybinds keys remap bind movement combat weapon m_pitch"
            }
            Self::Controller => {
                "controller gamepad stick deadzone aim assist rumble vibration layout preset"
            }
            Self::Game => {
                "game player name color always run autoswitch autoreload autoaction chat quick message language cl_lang cg_autoswitch"
            }
            Self::Hud => {
                "view hud scale profile edit crosshair scope reticle optics fps speed timer lagometer gun muzzle flash cg_hudscale cg_althud"
            }
            Self::Network => {
                "network connection rate snaps maxpackets timenudge packetdup bandwidth fiber lan"
            }
            Self::Downloads => {
                "downloads autodownload http mirror pk3 updates check version cl_allowdownload cl_wwwdownload com_updatecheck"
            }
            Self::Screenshots => {
                "screenshots demos format png jpeg tga quality autofolders r_screenshotformat"
            }
            Self::Console => {
                "console dropdown text scale height speed notify lines autoclear autochat con_scale"
            }
            Self::ConfigImport => "import config etconfig.cfg migrate legacy binds cvars",
            Self::VisualLab => {
                "visual lab experimental renderer diagnostics crt mood lighting shadows r_expenabled"
            }
        }
    }

    /// Returns `true` when this tab matches the user's Options search query.
    #[must_use]
    pub fn matches_search(self, query: &str) -> bool {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return true;
        }
        let haystack = self.search_keywords();
        q.split_whitespace().all(|token| {
            haystack.contains(token)
                || self.label().to_ascii_lowercase().contains(token)
                || OptionsSection::from_tab(self)
                    .label()
                    .to_ascii_lowercase()
                    .contains(token)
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
    pub anti_aliasing: RenderAntiAliasing,
    /// Water shader quality (`0` = Classic, `1` = Reflective, `2` = High).
    pub water_quality: i32,
    /// GPU particle density (`0` = Low, `1` = Medium, `2` = High, `3` = Ultra).
    pub particle_quality: i32,
    /// `r_textureStreaming`: distance-based HD texture LOD / mip streaming.
    pub texture_streaming: bool,
    /// `r_textureVramBudgetMb`: VRAM budget in MiB (`0` = Auto from hardware tier).
    pub texture_vram_budget_mb: u32,
    /// Graduated `ET Gold` rendering enhancements.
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
    /// Live search query typed in the Options sidebar.
    pub search_query: String,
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
            anti_aliasing: RenderAntiAliasing::Fxaa,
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
            search_query: String::new(),
        }
    }
}

impl SettingsDraft {
    /// Returns `true` when either the keyboard/mouse remapper or visual controller remapper is
    /// awaiting the next physical key/button press.
    #[must_use]
    pub const fn is_listening_for_remap(&self) -> bool {
        self.listening_for_command.is_some() || self.controller.is_listening()
    }

    /// Determines whether the preset-controlled graphics options and graduated `ET Gold`
    /// enhancements match `ET Gold`, `Classic`, or a `Custom` combination.
    #[must_use]
    pub fn detected_preset(&self) -> GraphicsPreset {
        if self.shadow_quality == 3
            && !self.ssao_enabled
            && self.bloom_intensity.abs() < 0.005
            && self.anti_aliasing == RenderAntiAliasing::Fxaa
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
            && self.anti_aliasing == RenderAntiAliasing::Off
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
            .and_then(RenderAntiAliasing::parse_cvar)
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
    pub fn set_anti_aliasing(&mut self, mode: RenderAntiAliasing, cvars: &mut CvarRegistry) {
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
    /// `Custom`).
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
    /// the active preset state (`ET Gold` / `Classic` / `Custom`).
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
    #[cfg(test)]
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
        // `cg_drawGun` and muzzle-flash cvars (ET:Legacy `cg_cvars.c`).
        ("cg_drawGun", "1", CvarFlags::ARCHIVE),
        ("cg_muzzleFlash", "1", CvarFlags::ARCHIVE),
        ("cg_muzzleFlashDlight", "0", CvarFlags::ARCHIVE),
        ("cg_muzzleFlashOld", "0", CvarFlags::ARCHIVE),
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

#[cfg(test)]
mod tests;
