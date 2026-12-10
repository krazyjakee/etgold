//! Shared UI screen state, overlay flags, decoupled ViewModels, and UI action messages.

use std::collections::{HashSet, VecDeque};
use std::net::SocketAddr;

use bevy::prelude::*;
use etgold_cvar::{CvarFlags, CvarRegistry, InfoString, strip_colors};
use etgold_net::{ServerStatus, StatusPlayer};
use etgold_vfs::{DownloadProgress, VfsConfig};

use crate::i18n::tr_noop;

mod browser;
mod devtools;
mod hud;
mod roster;

pub use browser::*;
pub use devtools::*;
pub use hud::*;
pub use roster::*;

/// Top-level client screen state machine.
#[derive(States, Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum UiScreen {
    /// First-launch W:ET data directory setup wizard.
    FirstLaunchWizard,
    /// Tactical main menu.
    #[default]
    MainMenu,
    /// Master server browser and Direct Connect screen.
    ServerBrowser,
    /// Connecting / loading screen (challenge, connect, gamestate, map load) with Esc to abort.
    Connecting,
    /// Active `.pk3` autodownload modal while joining a server.
    Downloading,
    /// Active match / spectator viewport with native HUD and tactical overlays.
    InGame,
}

/// Active overlay visibility flags (independent of the base [`UiScreen`]).
#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UiOverlays {
    /// Limbo team/class/weapon/spawn selection overlay (`L`).
    pub show_limbo: bool,
    /// Guided 4-step match join overlay (Team -> Class -> Weapon -> Deploy).
    pub show_join_flow: bool,
    /// Match scoreboard overlay (`Tab`).
    pub show_scoreboard: bool,
    /// Classic drop-down console (`~`).
    pub show_console: bool,
    /// Settings modal window.
    pub show_settings: bool,
    /// Live lagometer / netgraph overlay.
    pub show_netgraph: bool,
    /// BSP / shader debug switches & entity inspector.
    pub show_dev_tools: bool,
    /// Active in-game chat input prompt (`T`/`Y`/`U`).
    pub show_chat_input: bool,
    /// Target channel for the in-game chat input prompt.
    pub chat_channel: ChatChannel,
}

impl UiOverlays {
    /// Returns `true` if any modal or text-capturing overlay should suppress gameplay input.
    #[must_use]
    pub const fn captures_cursor_or_keys(&self) -> bool {
        self.show_limbo
            || self.show_join_flow
            || self.show_console
            || self.show_settings
            || self.show_dev_tools
            || self.show_chat_input
    }
}

/// Bevy resource hosting the live client [`CvarRegistry`].
#[derive(Resource, Debug, Clone)]
pub struct CvarStore(pub CvarRegistry);

impl Default for CvarStore {
    fn default() -> Self {
        let mut reg = CvarRegistry::new();
        // Player identity & input
        let _ = reg.register("name", "ETPlayer", CvarFlags::ARCHIVE | CvarFlags::USERINFO);
        let _ = reg.register_f32(
            "sensitivity",
            crate::input::DEFAULT_SENSITIVITY,
            CvarFlags::ARCHIVE,
        );
        let _ = reg.register_f32("m_pitch", 0.022, CvarFlags::ARCHIVE);
        let _ = reg.register_f32("m_yaw", 0.022, CvarFlags::ARCHIVE);
        let _ = reg.register_f32("cl_mouseAccel", 0.0, CvarFlags::ARCHIVE);
        let _ = reg.register_bool("in_raw", true, CvarFlags::ARCHIVE);
        // ET:Legacy / vanilla default (matches CGAME_CVARS).
        let _ = reg.register_i32("cg_fov", 90, CvarFlags::ARCHIVE);

        // HUD, Menu UI Scale (`0` = automatic resolution scaling) & Crosshair
        let _ = reg.register_f32("ui_scale", 0.0, CvarFlags::ARCHIVE | CvarFlags::PROTECTED);
        let _ = reg.register_f32("cg_hudScale", 1.0, CvarFlags::ARCHIVE);
        let _ = reg.register_i32("cg_drawCrosshair", 1, CvarFlags::ARCHIVE);
        let _ = reg.register_f32("cg_crosshairSize", 48.0, CvarFlags::ARCHIVE);
        let _ = reg.register("cg_crosshairColor", "White", CvarFlags::ARCHIVE);
        let _ = reg.register_bool("cg_crosshairPulse", true, CvarFlags::ARCHIVE);

        // Graphics & Visual Presets (defaults match VisualPreset::EtGold)
        let _ = reg.register("r_visualPreset", "etgold", CvarFlags::ARCHIVE);
        let _ = reg.register_i32("r_shadowQuality", 3, CvarFlags::ARCHIVE);
        let _ = reg.register_bool("r_ssao", false, CvarFlags::ARCHIVE);
        let _ = reg.register_f32("r_bloomIntensity", 0.0, CvarFlags::ARCHIVE);
        let _ = reg.register("r_antialiasing", "fxaa", CvarFlags::ARCHIVE);
        let _ = reg.register_i32("r_waterQuality", 2, CvarFlags::ARCHIVE);
        let _ = reg.register_i32("r_particleQuality", 3, CvarFlags::ARCHIVE);
        // #36 optional etgold-only `.glb` overrides beside `.md3`/`.mdc` static props.
        let _ = reg.register("cl_modelOverrides", "1", CvarFlags::ARCHIVE);

        // Audio buses
        let _ = reg.register_f32("s_masterVolume", 0.85, CvarFlags::ARCHIVE);
        let _ = reg.register_f32("s_sfxVolume", 0.9, CvarFlags::ARCHIVE);
        let _ = reg.register_f32("s_musicVolume", 0.45, CvarFlags::ARCHIVE);
        let _ = reg.register_f32("s_voiceVolume", 1.0, CvarFlags::ARCHIVE);
        let _ = reg.register_f32(
            "s_uiVolume",
            0.75,
            CvarFlags::ARCHIVE | CvarFlags::PROTECTED,
        );

        // Filesystem paths & startup intro cinematic (`INIT` so console/configs cannot redirect
        // filesystem writes or desktop openers at runtime).
        let _ = reg.register(
            "fs_basepath",
            "",
            CvarFlags::ARCHIVE | CvarFlags::INIT | CvarFlags::PROTECTED,
        );
        let _ = reg.register(
            "fs_homepath",
            "",
            CvarFlags::ARCHIVE | CvarFlags::INIT | CvarFlags::PROTECTED,
        );
        // `SYSTEMINFO`: a server's `fs_game` switches the game folder (`CL_SystemInfoChanged`).
        let _ = reg.register("fs_game", "etmain", CvarFlags::INIT | CvarFlags::SYSTEMINFO);
        let _ = reg.register(
            "com_introplayed",
            "0",
            CvarFlags::ARCHIVE | CvarFlags::PROTECTED,
        );

        // Renderer & BSP dev debug cvars
        let _ = reg.register_bool("r_wireframe", false, CvarFlags::CHEAT);
        let _ = reg.register_bool("r_showtris", false, CvarFlags::CHEAT);
        let _ = reg.register_bool("r_showbboxes", false, CvarFlags::CHEAT);
        let _ = reg.register_bool("r_lockpvs", false, CvarFlags::CHEAT);
        let _ = reg.register_bool("r_lightmap", false, CvarFlags::CHEAT);
        let _ = reg.register_bool("cg_lagometer", false, CvarFlags::ARCHIVE);
        // Client prediction (`CG_PredictPlayerState`) and weapon auto-reload.
        let _ = reg.register_i32("cg_optimizePrediction", 1, CvarFlags::ARCHIVE);
        let _ = reg.register_i32("cg_nopredict", 0, CvarFlags::CHEAT);
        let _ = reg.register_i32("cg_showmiss", 0, CvarFlags::empty());
        let _ = reg.register_i32("cg_autoReload", 1, CvarFlags::ARCHIVE);

        // Network (`cl_timeout`, `cl_timeNudge`, `cl_packetdup`, `rconPassword`, `net_qport`, ...)
        let _ = etgold_net::register_net_cvars(&mut reg);
        let _ = reg.register_i32("cl_maxpackets", 125, CvarFlags::ARCHIVE);
        // Server browser (`sv_master1..5`, `com_masterServer`, `cl_maxPing`, `net_enabled`).
        let _ = etgold_net::register_browser_cvars(&mut reg);
        // `cl_allowDownload` / `cl_wwwDownload` (ET:Legacy defaults 1): fetch missing `.pk3`s.
        let _ = reg.register_i32(
            "cl_allowDownload",
            1,
            CvarFlags::ARCHIVE | CvarFlags::PROTECTED,
        );
        let _ = reg.register(
            "cl_wwwDownload",
            "1",
            CvarFlags::ARCHIVE | CvarFlags::USERINFO | CvarFlags::PROTECTED,
        );
        // `cl_mirrorFallback` / `cl_mirrorURLs`: community `.pk3` mirror fallback.
        crate::bridge::download::register_mirror_cvars(&mut reg);
        let _ = reg.register_i32("rate", 90000, CvarFlags::ARCHIVE | CvarFlags::USERINFO);
        let _ = reg.register_i32("snaps", 40, CvarFlags::ARCHIVE | CvarFlags::USERINFO);

        Self(reg)
    }
}

/// In-game chat channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ChatChannel {
    /// All players (`say`).
    #[default]
    Global,
    /// Team-only (`say_team`).
    Team,
    /// Fireteam-only (`say_buddy`).
    Fireteam,
}

impl ChatChannel {
    /// Prompt prefix label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Global => tr_noop("ALL"),
            Self::Team => tr_noop("TEAM"),
            Self::Fireteam => tr_noop("FIRETEAM"),
        }
    }
}

/// High-level graphics presets selectable in Options -> Graphics.
///
/// `EtGold` and `Classic` apply their full set of graphics options; modifying any
/// preset-controlled option away from both presets switches the active state to `Custom`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GraphicsPreset {
    /// Full dynamic shadows, SSAO, HDR bloom, high water & GPU particles (default).
    #[default]
    EtGold,
    /// Faithful classic Wolfenstein: Enemy Territory visual defaults.
    Classic,
    /// User-customized combination of graphics options.
    Custom,
}

impl GraphicsPreset {
    /// Display label shown in Options -> Graphics.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::EtGold => tr_noop("ET Gold"),
            Self::Classic => tr_noop("Classic"),
            Self::Custom => tr_noop("Custom"),
        }
    }

    /// Canonical cvar value for `r_visualPreset`.
    #[must_use]
    pub const fn cvar_value(self) -> &'static str {
        match self {
            Self::EtGold => "etgold",
            Self::Classic => "classic",
            Self::Custom => "custom",
        }
    }
}

/// Buffered Limbo Menu selection events consumed by `etgold-net` / `etgold-cgame`.
#[derive(Message, Debug, Clone, PartialEq, Eq)]
pub enum LimboActionEvent {
    /// Switch to Axis, Allies, or Spectator (`team r|b|s`).
    JoinTeam(Team),
    /// Select player class (`class s|m|e|f|c`).
    SelectClass(PlayerClass),
    /// Select primary weapon name.
    SelectWeapon(String),
    /// Select spawn point ID on the Command Map (`setspawnpt <id>`).
    SelectSpawn(u32),
    /// Confirm loadout and close Limbo.
    ConfirmAndClose,
}

/// Buffered Server Browser & download control events.
#[derive(Message, Debug, Clone, PartialEq, Eq)]
pub enum ServerBrowserActionEvent {
    /// Request a fresh master server query (`getservers 84`).
    RefreshMasterList,
    /// LAN discovery (`localservers`: broadcast `getinfo` to ports 27960-27963).
    RefreshLan,
    /// Request the `getstatus` player list of a server row.
    RequestStatus(SocketAddr),
    /// Connect to the specified `host:port` server address.
    ConnectTo(String),
    /// Cancel an active `.pk3` autodownload.
    CancelDownload,
}

/// Local player callvote decision (`F1` / `F2`).
#[derive(Message, Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoteActionEvent {
    /// `vote yes` (`F1`).
    Yes,
    /// `vote no` (`F2`).
    No,
}

/// Submitted in-game chat message.
#[derive(Message, Debug, Clone, PartialEq, Eq)]
pub struct ChatSubmitEvent {
    /// Target chat channel.
    pub channel: ChatChannel,
    /// Raw message text.
    pub text: String,
}

/// Emitted when the player switches graphics presets in Settings.
#[derive(Message, Debug, Clone, Copy, PartialEq, Eq)]
pub struct GraphicsPresetChangedEvent(pub GraphicsPreset);

/// Emitted when the first-launch wizard validates and confirms a W:ET data installation.
#[derive(Message, Debug, Clone, PartialEq, Eq)]
pub struct EtDataPathConfirmedEvent(pub VfsConfig);

#[cfg(test)]
mod tests;
