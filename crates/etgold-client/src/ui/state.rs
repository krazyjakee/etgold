//! Shared UI screen state, overlay flags, decoupled ViewModels, and UI action messages.

use std::collections::{HashSet, VecDeque};
use std::net::SocketAddr;

use bevy::prelude::*;
use etgold_cvar::{CvarFlags, CvarRegistry, InfoString, strip_colors};
use etgold_net::{ServerStatus, StatusPlayer};
use etgold_vfs::{DownloadProgress, VfsConfig};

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
#[derive(Resource, Debug, Clone, Default)]
pub struct UiOverlays {
    /// Limbo team/class/weapon/spawn selection overlay (`L`).
    pub show_limbo: bool,
    /// Guided 4-step match join overlay (Team -> Class -> Weapon -> Deploy, #377).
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
        let _ = reg.register_bool("r_ssao", true, CvarFlags::ARCHIVE);
        let _ = reg.register_f32("r_bloomIntensity", 0.18, CvarFlags::ARCHIVE);
        let _ = reg.register("r_antialiasing", "fxaa", CvarFlags::ARCHIVE);
        let _ = reg.register_i32("r_waterQuality", 2, CvarFlags::ARCHIVE);
        let _ = reg.register_i32("r_particleQuality", 3, CvarFlags::ARCHIVE);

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

        // Filesystem paths & startup intro cinematic
        let _ = reg.register("fs_basepath", "", CvarFlags::ARCHIVE | CvarFlags::PROTECTED);
        let _ = reg.register("fs_homepath", "", CvarFlags::ARCHIVE | CvarFlags::PROTECTED);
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
        // `cl_mirrorFallback` / `cl_mirrorURLs`: community `.pk3` mirror fallback (#221).
        crate::bridge::download::register_mirror_cvars(&mut reg);
        let _ = reg.register_i32("rate", 25000, CvarFlags::ARCHIVE | CvarFlags::USERINFO);
        let _ = reg.register_i32("snaps", 20, CvarFlags::ARCHIVE | CvarFlags::USERINFO);

        Self(reg)
    }
}

/// W:ET match team.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Team {
    /// Axis team.
    Axis,
    /// Allied team.
    Allies,
    /// Unassigned / Spectator.
    #[default]
    Spectator,
}

impl Team {
    /// Display name of the team.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Axis => "Axis",
            Self::Allies => "Allies",
            Self::Spectator => "Spectator",
        }
    }
}

/// The five classic Wolfenstein: Enemy Territory playable classes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PlayerClass {
    /// Heavy weapons specialist.
    #[default]
    Soldier,
    /// Combat healer & reviver.
    Medic,
    /// Demolition, construction & landmines.
    Engineer,
    /// Ammo resupply, artillery & airstrikes.
    FieldOps,
    /// Recon, disguise, satchel & silenced rifles.
    CovertOps,
}

impl PlayerClass {
    /// All five playable classes in canonical Limbo order.
    pub const ALL: [Self; 5] = [
        Self::Soldier,
        Self::Medic,
        Self::Engineer,
        Self::FieldOps,
        Self::CovertOps,
    ];

    /// Display name.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Soldier => "Soldier",
            Self::Medic => "Medic",
            Self::Engineer => "Engineer",
            Self::FieldOps => "Field Ops",
            Self::CovertOps => "Covert Ops",
        }
    }

    /// Compact 3-letter HUD / scoreboard / fireteam badge code.
    #[must_use]
    pub const fn short_code(self) -> &'static str {
        match self {
            Self::Soldier => "SOL",
            Self::Medic => "MED",
            Self::Engineer => "ENG",
            Self::FieldOps => "FOP",
            Self::CovertOps => "COV",
        }
    }

    /// Tactical role summary shown in Limbo.
    #[must_use]
    pub const fn role_summary(self) -> &'static str {
        match self {
            Self::Soldier => "Heavy weapons: MG42, Panzerfaust, Mortar, Flamethrower.",
            Self::Medic => "Revive fallen teammates with syringe and drop health packs.",
            Self::Engineer => "Construct objectives, plant/defuse dynamite, arm landmines.",
            Self::FieldOps => "Distribute ammo packs and call artillery or airstrikes.",
            Self::CovertOps => "Steal uniforms, plant satchels, snipe & deploy smoke.",
        }
    }

    /// Available primary weapons for this class and team in vanilla `etmain`.
    #[must_use]
    pub fn primary_weapons(self, team: Team) -> &'static [&'static str] {
        self.primary_weapons_in(team, ServerGame::Etmain)
    }

    /// Available primary weapons for this class and team in `game`'s `bg_classes.c` tables
    /// (`classPrimaryWeapons`). Both tables list the same slots in the same order.
    #[must_use]
    pub fn primary_weapons_in(self, team: Team, game: ServerGame) -> &'static [&'static str] {
        match (game, self, team) {
            // ET:Legacy `legacy`: WP_MORTAR2, WP_MOBILE_BROWNING, WP_BAZOOKA and WP_MP34.
            (ServerGame::Legacy, Self::Soldier, Team::Axis) => &[
                "MP40",
                "Mobile MG42",
                "Flamethrower",
                "Panzerfaust",
                "Granatwerfer",
            ],
            (ServerGame::Legacy, Self::Soldier, _) => &[
                "Thompson",
                "Mobile Browning",
                "Flamethrower",
                "Bazooka",
                "Mortar",
            ],
            (ServerGame::Legacy, Self::CovertOps, Team::Axis) => &["MP 34", "FG42", "K43 Scoped"],
            (_, class, team) => class.vanilla_primary_weapons(team),
        }
    }

    /// Vanilla `etmain` primary weapon labels.
    const fn vanilla_primary_weapons(self, team: Team) -> &'static [&'static str] {
        match (self, team) {
            (Self::Soldier, Team::Axis) => &[
                "MP40",
                "Mobile MG42",
                "Flamethrower",
                "Panzerfaust",
                "Mortar",
            ],
            (Self::Soldier, _) => &[
                "Thompson",
                "Mobile MG42",
                "Flamethrower",
                "Panzerfaust",
                "Mortar",
            ],
            (Self::Medic, Team::Axis) => &["MP40"],
            (Self::Medic, _) => &["Thompson"],
            (Self::Engineer, Team::Axis) => &["MP40", "K43 Rifle Grenade"],
            (Self::Engineer, _) => &["Thompson", "M1 Garand Rifle Grenade"],
            (Self::FieldOps, Team::Axis) => &["MP40"],
            (Self::FieldOps, _) => &["Thompson"],
            (Self::CovertOps, Team::Axis) => &["Sten", "FG42", "K43 Scoped"],
            (Self::CovertOps, _) => &["Sten", "FG42", "M1 Garand Scoped"],
        }
    }
}

/// Game module a server runs, which selects its class weapon tables (`bg_classes.c`).
///
/// The same [`etgold_cgame::GameProfile`] the cgame detects from the server's `gamename`
/// (`CS_SERVERINFO`, set by the game module itself), falling back to `fs_game`, and uses for
/// weapon numbering, stats layout, weapon tables and pmove rules.
pub use etgold_cgame::GameProfile as ServerGame;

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
            Self::Global => "ALL",
            Self::Team => "TEAM",
            Self::Fireteam => "FIRETEAM",
        }
    }
}

/// Customizable crosshair settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CrosshairConfig {
    /// Whether the crosshair is visible.
    pub visible: bool,
    /// Arm length in logical pixels.
    pub size: f32,
    /// Arm line thickness in logical pixels.
    pub thickness: f32,
    /// Base center gap in logical pixels.
    pub gap: f32,
    /// Show a center pixel dot.
    pub center_dot: bool,
    /// Expand dynamically with weapon spread (`cg_crosshairPulse`).
    pub dynamic_spread: bool,
    /// Crosshair RGBA color.
    pub color: Color,
    /// Hitmarker flash alpha (`0.0..=1.0`, decays over time).
    pub hitmarker_alpha: f32,
}

impl Default for CrosshairConfig {
    fn default() -> Self {
        Self {
            visible: true,
            size: 10.0,
            thickness: 2.0,
            gap: 5.0,
            center_dot: true,
            dynamic_spread: true,
            color: Color::srgba_u8(0xd8, 0xae, 0x48, 235),
            hitmarker_alpha: 0.0,
        }
    }
}

/// Single entry in the top-right combat kill feed.
#[derive(Debug, Clone, PartialEq)]
pub struct KillFeedEntry {
    /// Attacker name (may contain Quake `^0`–`^z` color codes).
    pub attacker: String,
    /// Victim name (may contain Quake `^0`–`^z` color codes).
    pub victim: String,
    /// Weapon / cause label (e.g. `"MP40"`, `"Headshot"`, `"Artillery"`).
    pub weapon: String,
    /// Remaining display lifetime in seconds.
    pub ttl_secs: f32,
}

/// Single entry in the in-game chat log.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatEntry {
    /// Channel on which this message arrived.
    pub channel: ChatChannel,
    /// Sender name (may contain Quake color codes).
    pub sender: String,
    /// Message text (may contain Quake color codes).
    pub message: String,
    /// Remaining display lifetime in seconds.
    pub ttl_secs: f32,
}

/// Active server callvote banner (`F1` Yes / `F2` No).
#[derive(Debug, Clone, PartialEq)]
pub struct ActiveVote {
    /// Human-readable vote text (e.g. `"Change map to goldrush?"`).
    pub description: String,
    /// Current Yes count.
    pub yes_votes: u32,
    /// Current No count.
    pub no_votes: u32,
    /// Remaining vote duration in seconds.
    pub time_left_secs: f32,
    /// Whether the local player already voted (`Some(true)` = Yes, `Some(false)` = No).
    pub local_voted: Option<bool>,
}

/// `EV_PLAYER_HIT` hit type (`HIT_TEAMSHOT` / `HIT_HEADSHOT` / `HIT_BODYSHOT`, `bg_public.h`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitKind {
    /// `HIT_TEAMSHOT = 1`.
    Team,
    /// `HIT_HEADSHOT = 2`.
    Head,
    /// `HIT_BODYSHOT = 3`.
    Body,
}

impl HitKind {
    /// Decodes the `EV_PLAYER_HIT` `eventParm` (`HIT_NONE` and unknown values = `None`).
    #[must_use]
    pub const fn from_event_parm(parm: i32) -> Option<Self> {
        match parm {
            1 => Some(Self::Team),
            2 => Some(Self::Head),
            3 => Some(Self::Body),
            _ => None,
        }
    }
}

impl From<etgold_cgame::HitEventKind> for HitKind {
    fn from(kind: etgold_cgame::HitEventKind) -> Self {
        match kind {
            etgold_cgame::HitEventKind::Team => Self::Team,
            etgold_cgame::HitEventKind::Head => Self::Head,
            etgold_cgame::HitEventKind::Body => Self::Body,
        }
    }
}

/// Damage taken this frame (`CG_DamageFeedback`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DamageHit {
    /// `cg.v_dmg_angle` in degrees (`0` = front, `90` = right, `270` = left); `None` when the
    /// damage has no direction (falling etc., all screen borders flash).
    pub angle_deg: Option<f32>,
    /// View kick (`5..=10`), scales the indicator.
    pub kick: f32,
}

/// Target under the crosshair (`CG_ScanForCrosshairEntity` -> `CG_DrawCrosshairNames` /
/// `CG_DrawCrosshairHealthBar`): a player (teammate or disguised Covert Ops) or a named map
/// interactive (`ET_MOVER` script mover / `ET_CONSTRUCTIBLE_MARKER`).
#[derive(Debug, Clone, PartialEq)]
pub struct CrosshairTarget {
    /// Client slot (`0..63`) for players, or entity number for map interactives.
    pub client_num: i32,
    /// Name (Quake colour codes allowed).
    pub name: String,
    /// Health (`identifyClientHealth` / `tinfo` for players, `dl_intensity` for tanks).
    pub health: i32,
    /// Maximum health for the bar (`0` hides the bar, e.g. constructible markers).
    pub max_health: i32,
    /// Class (bar icon for players).
    pub class: PlayerClass,
    /// Rank (bar insignia for players).
    pub rank: u8,
    /// Team.
    pub team: Team,
    /// `true` for players (draws class/rank insignia); `false` for map interactives.
    pub is_player: bool,
}

/// Popup message filter group (`popupMessageType_t` -> `CG_CheckPMItemFilter`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupKind {
    /// `PM_CONNECT` / `PM_DISCONNECT`.
    Connect,
    /// `PM_TEAM`.
    TeamJoin,
    /// `PM_DYNAMITE` / `PM_CONSTRUCTION` / `PM_MINES` / `PM_OBJECTIVE` / `PM_DESTRUCTION`.
    Mission,
    /// `PM_*PICKUP`.
    Pickup,
    /// `PM_DEATH` / `PM_DEATH_HEADSHOT`.
    Death,
    /// `PM_MESSAGE` (`cpm`).
    Message,
    /// `PM_ANNOUNCE`.
    Announce,
}

/// Obituary for the popup stack (`CG_Obituary`).
#[derive(Debug, Clone, PartialEq)]
pub struct ObituaryInfo {
    /// Means of death.
    pub means_of_death: etgold_cgame::MeansOfDeath,
    /// Victim client slot.
    pub victim_client: i32,
    /// Victim name.
    pub victim: String,
    /// Victim team.
    pub victim_team: Team,
    /// Attacker `(client slot, name, team)`; `None` for world deaths.
    pub attacker: Option<(i32, String, Team)>,
    /// `PM_DEATH_HEADSHOT` (`entityState.loopSound`).
    pub headshot: bool,
    /// Local (or followed) client slot (`cg.snap->ps.clientNum`, obituary filters).
    pub local_client: i32,
    /// Local team (`cg.snap->ps.teamNum`, obituary filters / colours).
    pub local_team: Team,
}

/// Request for the popup message stack.
#[derive(Debug, Clone, PartialEq)]
pub enum PopupRequest {
    /// Plain popup line (`cpm`, objective notices).
    Message {
        /// Filter group.
        kind: PopupKind,
        /// Text (Quake colour codes allowed).
        text: String,
    },
    /// Obituary (sentence or weapon icon form, `cg_popupFilter`).
    Obituary(ObituaryInfo),
}

/// Big popup lane entry (`CG_AddPMItemBig`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BigPopupKind {
    /// `PM_RANK` (plays `sound/misc/rank_up.wav`).
    Rank,
    /// `PM_SKILL` (plays `sound/misc/skill_up.wav`).
    Skill,
}

/// Rank / skill level-up popup request.
#[derive(Debug, Clone, PartialEq)]
pub struct BigPopupRequest {
    /// Kind (sound + filter).
    pub kind: BigPopupKind,
    /// Text (`"Promoted to rank %s!"`, `"Increased %s skill to level %i!"`).
    pub text: String,
    /// Extension-less VFS icon path.
    pub icon: String,
}

/// XP gain popup request (`xpgain`, `CG_AddPMItemXP`).
#[derive(Debug, Clone, PartialEq)]
pub struct XpGainRequest {
    /// Skill index (`SK_*`).
    pub skill: i32,
    /// XP delta.
    pub points: f32,
    /// Reason text.
    pub reason: String,
}

/// Live gameplay feedback for the HUD timers, crosshair, popups and hit / damage feedback,
/// filled by the bridge (#90, #92, #93, #75). Queues are drained by the UI modules.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HudFeedback {
    /// Free-fly spectating (spectator team without `PMF_FOLLOW`): own vitals are hidden.
    pub free_spectating: bool,
    /// `ps.aimSpreadScale / 255`.
    pub aim_spread: f32,
    /// `ps.groundEntityNum == ENTITYNUM_NONE` (custom crosshair OTG spread).
    pub airborne: bool,
    /// Crosshair suppressed by stance or weapon reticle (`EF_PRONE_MOVING` crawling, or aiming a
    /// deployed mortar `WP_MORTAR_SET` / `WP_MORTAR2_SET`).
    pub crosshair_suppressed: bool,
    /// Target looked at (names / health bar), `None` when not looking at a player or named
    /// interactive.
    pub crosshair_target: Option<CrosshairTarget>,
    /// Predicted velocity length in units/s.
    pub speed_ups: f32,
    /// Estimated ping in ms.
    pub ping_ms: Option<u32>,
    /// Latest snapshot server time.
    pub snapshot_time_ms: i32,
    /// `cg.time - cg.latestSnapshotTime` (lagometer frame line), `None` without snapshots.
    pub lag_frame_offset_ms: Option<i32>,
    /// `gamestate == GS_PLAYING`.
    pub playing: bool,
    /// Warmup (`GS_WARMUP` / `GS_WAITING_FOR_PLAYERS`) or countdown (`GS_WARMUP_COUNTDOWN`).
    pub warmup: bool,
    /// Seconds left in the warmup countdown (`CS_WARMUP`), if running.
    pub warmup_countdown_secs: Option<u32>,
    /// `cg.time - cgs.levelStartTime` in ms.
    pub level_elapsed_ms: i32,
    /// `timelimit` in ms (`0` = none).
    pub time_limit_ms: i32,
    /// Seconds until the enemy reinforcement wave.
    pub enemy_reinforce_secs: u32,
    /// Enemy reinforcement period in seconds (`g_redlimbotime` / `g_bluelimbotime`).
    pub enemy_limbo_secs: u32,
    /// Own reinforcement period in seconds.
    pub own_limbo_secs: u32,
    /// Lives left (`None` = unlimited).
    pub lives_left: Option<i32>,
    /// Pending popup lines.
    pub popups: Vec<PopupRequest>,
    /// Pending rank / skill popups.
    pub big_popups: Vec<BigPopupRequest>,
    /// Pending XP gains.
    pub xp_gains: Vec<XpGainRequest>,
    /// Pending `EV_PLAYER_HIT` feedback for the local player.
    pub hits: Vec<HitKind>,
    /// Pending damage taken.
    pub damage: Vec<DamageHit>,
}

/// Decoupled in-game HUD view-model populated by `etgold-cgame` / `etgold-net`.
#[derive(Resource, Debug, Clone)]
pub struct HudViewModel {
    /// Current health points.
    pub health: i32,
    /// Maximum health points (typically `100`–`156` depending on Medic bonuses).
    pub max_health: i32,
    /// Sprint stamina fraction (`0.0..=1.0`).
    pub stamina: f32,
    /// Rounds remaining in the active magazine/clip (`-1` when hidden).
    pub ammo_clip: i32,
    /// Reserve ammunition pool (`-1` for single-count or hidden weapons).
    pub ammo_reserve: i32,
    /// Rounds remaining in the sidearm magazine for akimbo pairs (`-1` when not akimbo).
    pub ammo_akimbo: i32,
    /// Display name of the currently equipped weapon.
    pub weapon_name: String,
    /// Overheat fraction (`0.0..=1.0`) for MG42 / Sten / mounted guns.
    pub weapon_heat: f32,
    /// Class ability charge bar fraction (`0.0..=1.0`).
    pub charge_fraction: f32,
    /// Total campaign / match XP.
    pub xp: i32,
    /// Current military rank index (`0..=10`).
    pub rank: u8,
    /// Rank title (e.g. `"Private"`, `"Sergeant"`, `"General"`).
    pub rank_name: String,
    /// Player's active team.
    pub team: Team,
    /// Player's active class.
    pub player_class: PlayerClass,
    /// Player compass yaw in degrees (`0..360`).
    pub yaw_deg: f32,
    /// Seconds until next team reinforcement wave.
    pub reinforce_secs: u32,
    /// Elapsed match time in seconds.
    pub round_time_secs: u32,
    /// Match time limit in seconds.
    pub round_limit_secs: u32,
    /// Short active objective line shown beneath compass.
    pub objective_summary: String,
    /// Crosshair style and dynamic spread state.
    pub crosshair: CrosshairConfig,
    /// Additional dynamic spread offset in pixels.
    pub spread_px: f32,
    /// Recent kill feed entries (newest last).
    pub kill_feed: Vec<KillFeedEntry>,
    /// Center-print announcement banner text.
    pub center_print: Option<String>,
    /// Remaining duration for the center-print banner.
    pub center_print_ttl: f32,
    /// Recent chat entries.
    pub chat_log: Vec<ChatEntry>,
    /// Draft text in the chat input bar.
    pub chat_draft: String,
    /// Cursor in [`Self::chat_draft`] (character index).
    pub chat_cursor: usize,
    /// Currently active callvote, if any.
    pub active_vote: Option<ActiveVote>,
    /// Global HUD scale multiplier (`0.5..=2.0`).
    pub hud_scale: f32,
    /// Timers, crosshair target, popups and hit / damage feedback (#90, #92, #93, #75).
    pub feedback: HudFeedback,
}

impl Default for HudViewModel {
    /// Neutral HUD before the first snapshot; live values come from the bridge (#56).
    fn default() -> Self {
        Self {
            health: 0,
            max_health: 100,
            stamina: 1.0,
            ammo_clip: 0,
            ammo_reserve: 0,
            ammo_akimbo: -1,
            weapon_name: String::new(),
            weapon_heat: 0.0,
            charge_fraction: 1.0,
            xp: 0,
            rank: 0,
            rank_name: String::new(),
            team: Team::Spectator,
            player_class: PlayerClass::Soldier,
            yaw_deg: 0.0,
            reinforce_secs: 0,
            round_time_secs: 0,
            round_limit_secs: 0,
            objective_summary: String::new(),
            crosshair: CrosshairConfig::default(),
            spread_px: 0.0,
            kill_feed: Vec::new(),
            center_print: None,
            center_print_ttl: 0.0,
            chat_log: Vec::new(),
            chat_draft: String::new(),
            chat_cursor: 0,
            active_vote: None,
            hud_scale: 1.0,
            feedback: HudFeedback::default(),
        }
    }
}

/// Interactive spawn point pin rendered on the Limbo Command Map.
#[derive(Debug, Clone, PartialEq)]
pub struct SpawnPointPin {
    /// Server spawn point ID (`setspawnpt <id>`).
    pub id: u32,
    /// Display name (e.g. `"Allied Old City"`, `"Axis Garrison"`).
    pub name: String,
    /// Normalized map coordinate `(0.0..=1.0, 0.0..=1.0)`.
    pub norm_pos: [f32; 2],
    /// Owning team of this spawn point.
    pub team: Team,
}

/// Kind of tactical marker drawn on the Command Map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapMarkerKind {
    /// Primary or secondary map objective.
    Objective,
    /// Teammate position.
    Teammate,
    /// Local player position.
    LocalPlayer,
    /// Active dynamite / satchel / artillery alert.
    Hazard,
}

/// Tactical marker overlaid on the Limbo Command Map.
#[derive(Debug, Clone, PartialEq)]
pub struct MapMarker {
    /// Marker display label / tooltip.
    pub label: String,
    /// Normalized map coordinate `(0.0..=1.0, 0.0..=1.0)`.
    pub norm_pos: [f32; 2],
    /// Marker category.
    pub kind: MapMarkerKind,
    /// Optional owning team.
    pub team: Team,
}

/// Decoupled Limbo menu & Command Map view-model.
#[derive(Resource, Debug, Clone)]
pub struct LimboViewModel {
    /// Currently selected team in Limbo.
    pub selected_team: Team,
    /// Currently selected class in Limbo.
    pub selected_class: PlayerClass,
    /// Currently selected primary weapon name.
    pub selected_weapon: String,
    /// Selected secondary weapon (`cgs.ccSelectedSecondaryWeapon`, internal numbering);
    /// [`etgold_cgame::WeaponId::None`] picks the best one the skills allow.
    pub selected_secondary: etgold_cgame::WeaponId,
    /// The secondary was picked by hand (`cgs.ccManuallySetSecondaryWeapon`).
    pub secondary_manually_set: bool,
    /// Server game whose class weapon tables the menu offers.
    pub server_game: ServerGame,
    /// Selected spawn point ID (`0` = default auto-spawn).
    pub selected_spawn_id: u32,
    /// Active map display name (e.g. `"goldrush"`, `"oasis"`).
    pub map_name: String,
    /// Mission briefing text shown in Limbo.
    pub map_briefing: String,
    /// Clickable spawn point pins on the Command Map.
    pub spawn_points: Vec<SpawnPointPin>,
    /// Live objectives and teammate markers on the Command Map.
    pub markers: Vec<MapMarker>,
}

impl Default for LimboViewModel {
    /// Empty command map; map name, briefing, spawns, and markers come from the live cgame.
    fn default() -> Self {
        Self {
            selected_team: Team::Allies,
            selected_class: PlayerClass::Soldier,
            selected_weapon: "Thompson".to_owned(),
            selected_secondary: etgold_cgame::WeaponId::None,
            secondary_manually_set: false,
            server_game: ServerGame::Etmain,
            selected_spawn_id: 0,
            map_name: String::new(),
            map_briefing: String::new(),
            spawn_points: Vec::new(),
            markers: Vec::new(),
        }
    }
}

impl LimboViewModel {
    /// Primary weapons offered for the selected team and class on [`Self::server_game`].
    #[must_use]
    pub fn primary_weapons(&self) -> &'static [&'static str] {
        self.selected_class
            .primary_weapons_in(self.selected_team, self.server_game)
    }

    /// Switches the weapon tables, keeping the selected slot (`Panzerfaust` -> `Bazooka`).
    pub fn set_server_game(&mut self, game: ServerGame) {
        if self.server_game == game {
            return;
        }
        let slot = self
            .primary_weapons()
            .iter()
            .position(|&w| w == self.selected_weapon);
        self.server_game = game;
        let weapons = self.primary_weapons();
        let pick = slot.and_then(|i| weapons.get(i)).or(weapons.first());
        if let Some(&weapon) = pick {
            self.selected_weapon = weapon.to_owned();
        }
    }
}

/// Player row in the match scoreboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScoreboardPlayer {
    /// Player name (may contain Quake `^0`–`^z` color codes).
    pub name: String,
    /// Active player class.
    pub class: PlayerClass,
    /// Match / campaign XP.
    pub xp: i32,
    /// Round-trip latency in milliseconds.
    pub ping_ms: u32,
    /// Ready status (warmup / tournament mode).
    pub ready: bool,
    /// Whether this entry is a server bot.
    pub is_bot: bool,
}

/// End-of-round commendation / award banner entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoundAward {
    /// Award title (e.g. `"Highest Fragger"`, `"Best Medic"`).
    pub title: String,
    /// Winner name (Quake color codes supported).
    pub winner: String,
    /// Stat summary (e.g. `"42 kills"`, `"18 revives"`).
    pub detail: String,
}

/// Decoupled Scoreboard view-model.
#[derive(Resource, Debug, Clone, Default)]
pub struct ScoreboardViewModel {
    /// Server hostname (Quake color codes supported).
    pub server_name: String,
    /// Current map name.
    pub map_name: String,
    /// Campaign name & stage (e.g. `"North Africa (Map 1/3)"`).
    pub campaign_name: String,
    /// Gametype label (e.g. `"Campaign"`, `"Stopwatch"`, `"Objective"`).
    pub gametype: String,
    /// Axis team score / wins.
    pub axis_score: i32,
    /// Allies team score / wins.
    pub allies_score: i32,
    /// Axis roster.
    pub axis_players: Vec<ScoreboardPlayer>,
    /// Allies roster.
    pub allies_players: Vec<ScoreboardPlayer>,
    /// Spectator names (Quake color codes supported).
    pub spectators: Vec<String>,
    /// Whether to display the end-of-round awards summary.
    pub show_end_round_awards: bool,
    /// End-of-round awards list.
    pub awards: Vec<RoundAward>,
}

/// Single squadmate row in the Fireteam HUD overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FireteamMember {
    /// Player name (Quake color codes supported).
    pub name: String,
    /// Player class.
    pub class: PlayerClass,
    /// Current health points (`<= 0` indicates downed/dead).
    pub health: i32,
    /// Maximum health points.
    pub max_health: i32,
    /// Named map callout / sector (e.g. `"Old City"`, `"Oasis Pump"`).
    pub location: String,
    /// Whether this member is the fireteam leader.
    pub is_leader: bool,
}

/// Decoupled Fireteam squad view-model.
#[derive(Resource, Debug, Clone, Default)]
pub struct FireteamViewModel {
    /// Whether the local player currently belongs to a fireteam.
    pub in_fireteam: bool,
    /// Fireteam callsign (e.g. `"Alpha"`, `"Bravo"`).
    pub fireteam_name: String,
    /// Live squadmates in the fireteam.
    pub members: Vec<FireteamMember>,
}

/// Mod compatibility classification for a discovered server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModCompatibility {
    /// Supported `etmain` or `legacy` server.
    Compatible,
    /// Unsupported binary mod (e.g. `etpro`, `jaymod`, `silent`, `nitmod`).
    Unsupported {
        /// Server's reported `fs_game` / mod name.
        mod_name: String,
        /// Plain-English explanation shown in tooltips and connection error dialogs.
        reason: String,
    },
}

impl ModCompatibility {
    /// Returns `true` if ETGold can join and play on this server mod.
    #[must_use]
    pub const fn is_compatible(&self) -> bool {
        matches!(self, Self::Compatible)
    }

    /// Classifies a server's `fs_game` / `gamename` string into [`ModCompatibility`].
    #[must_use]
    pub fn classify(fs_game: &str) -> Self {
        let normalized = fs_game.trim().to_ascii_lowercase();
        if normalized.is_empty() || normalized == "etmain" || normalized == "legacy" {
            Self::Compatible
        } else {
            Self::Unsupported {
                mod_name: fs_game.trim().to_owned(),
                reason: format!(
                    "This server runs the '{}' mod, which is not yet supported by ETGold. Filter by 'Compatible' in the server browser to see playable etmain/legacy servers.",
                    fs_game.trim()
                ),
            }
        }
    }
}

/// Active sort column in the Server Browser.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ServerSortColumn {
    /// Sort by round-trip ping in milliseconds.
    #[default]
    Ping,
    /// Sort by active human player count.
    Players,
    /// Sort alphabetically by stripped server hostname.
    Name,
    /// Sort alphabetically by map name.
    Map,
    /// Sort by `g_gametype` (needs the `getinfo` reply, see `browser::sort_rows`).
    GameType,
    /// Sort alphabetically by mod directory (`fs_game`).
    Mod,
}

/// Single server row in [`ServerBrowserState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerEntry {
    /// Server UDP address.
    pub address: SocketAddr,
    /// Raw server hostname (may contain Quake color codes).
    pub hostname: String,
    /// Current map name.
    pub map_name: String,
    /// Mod directory (`etmain`, `legacy`, `etpro`, `jaymod`, etc.).
    pub fs_game: String,
    /// Human player count.
    pub human_players: u32,
    /// Bot player count.
    pub bot_players: u32,
    /// Maximum client slots.
    pub max_players: u32,
    /// Measured ping in milliseconds.
    pub ping_ms: u32,
    /// Whether `sv_pure` is enabled.
    pub pure: bool,
    /// Whether the server requires a password.
    pub needs_password: bool,
    /// Computed compatibility classification.
    pub compatibility: ModCompatibility,
}

impl ServerEntry {
    /// Builds a [`ServerEntry`] from a live [`etgold_net::ServerStatus`] OOB response.
    #[must_use]
    pub fn from_server_status(status: &ServerStatus) -> Self {
        let hostname = status
            .info
            .get("sv_hostname")
            .or_else(|| status.info.get("hostname"))
            .unwrap_or("Unnamed ET Server")
            .to_owned();
        let map_name = status.info.get("mapname").unwrap_or("unknown").to_owned();
        let fs_game = status
            .info
            .get("fs_game")
            .or_else(|| status.info.get("gamename"))
            .unwrap_or("etmain")
            .to_owned();
        let max_players = status
            .info
            .get("sv_maxclients")
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(24);
        let pure = status.info.get("sv_pure").is_some_and(|v| v.trim() != "0");
        let needs_password = status
            .info
            .get("g_needpass")
            .is_some_and(|v| v.trim() != "0");

        let mut humans = 0u32;
        let mut bots = 0u32;
        for player in &status.players {
            if player.ping == 0 {
                bots += 1;
            } else {
                humans += 1;
            }
        }

        let compatibility = ModCompatibility::classify(&fs_game);
        Self {
            address: status.address,
            hostname,
            map_name,
            fs_game,
            human_players: humans,
            bot_players: bots,
            max_players,
            ping_ms: status.ping_ms,
            pure,
            needs_password,
            compatibility,
        }
    }

    /// Builds a [`ServerEntry`] from a browser `infoResponse` (`hostname`, `mapname`, `clients`,
    /// `humans`, `sv_maxclients`, `game`/`gamename`, `needpass`, `pure`).
    #[must_use]
    pub fn from_info(address: SocketAddr, info: &InfoString, ping_ms: u32) -> Self {
        let num = |key: &str| info.get(key).and_then(|v| v.trim().parse::<u32>().ok());
        let flag = |key: &str| {
            info.get(key)
                .is_some_and(|v| v.trim() != "0" && !v.trim().is_empty())
        };
        let fs_game = info
            .get("game")
            .or_else(|| info.get("fs_game"))
            .filter(|g| !g.trim().is_empty())
            .unwrap_or("etmain")
            .to_owned();
        let clients = num("clients").unwrap_or(0);
        let humans = num("humans").unwrap_or(clients).min(clients);
        let compatibility = ModCompatibility::classify(&fs_game);
        Self {
            address,
            hostname: info
                .get("hostname")
                .or_else(|| info.get("sv_hostname"))
                .unwrap_or("Unnamed ET Server")
                .to_owned(),
            map_name: info.get("mapname").unwrap_or("unknown").to_owned(),
            fs_game,
            human_players: humans,
            bot_players: clients - humans,
            max_players: num("sv_maxclients").unwrap_or(0),
            ping_ms,
            pure: flag("pure"),
            needs_password: flag("needpass") || flag("g_needpass"),
            compatibility,
        }
    }

    /// Total occupied slots (humans + bots).
    #[must_use]
    pub const fn total_players(&self) -> u32 {
        self.human_players + self.bot_players
    }
}

/// Decoupled Server Browser filter, sort, favorites, and server list state.
#[derive(Resource, Debug, Clone)]
pub struct ServerBrowserState {
    /// Discovered servers.
    pub servers: Vec<ServerEntry>,
    /// Show only compatible (`etmain` / `legacy`) servers.
    pub filter_compatible_only: bool,
    /// Hide empty servers (0 total players).
    pub filter_non_empty: bool,
    /// Hide completely full servers.
    pub filter_not_full: bool,
    /// Show only favorited servers.
    pub filter_favorites_only: bool,
    /// Maximum acceptable ping in milliseconds (`0` = unlimited).
    pub max_ping_ms: u32,
    /// Free-text search filter across server name, map, and mod.
    pub search_text: String,
    /// Current sort column.
    pub sort_by: ServerSortColumn,
    /// Sort direction (`true` = ascending, `false` = descending).
    pub sort_ascending: bool,
    /// Currently highlighted server row.
    pub selected: Option<SocketAddr>,
    /// User-bookmarked favorite server addresses.
    pub favorites: HashSet<SocketAddr>,
    /// Direct Connect `host:port` input string.
    pub direct_connect_addr: String,
    /// Optional Direct Connect password (sent as `et://host:port/password`).
    pub direct_connect_password: String,
    /// `getstatus` player list (`name`, `score`, `ping`) of the selected server, if received.
    pub selected_players: Vec<StatusPlayer>,
    /// Whether the LAN tab is active (Refresh runs LAN discovery instead of the masters).
    pub lan_mode: bool,
    /// Optional status banner (e.g. `"Querying master.etlegacy.com..."`).
    pub status_message: String,
}

impl Default for ServerBrowserState {
    fn default() -> Self {
        Self {
            servers: Vec::new(),
            filter_compatible_only: true,
            filter_non_empty: false,
            filter_not_full: false,
            filter_favorites_only: false,
            max_ping_ms: 250,
            search_text: String::new(),
            sort_by: ServerSortColumn::Ping,
            sort_ascending: true,
            selected: None,
            favorites: HashSet::new(),
            direct_connect_addr: "127.0.0.1:27960".to_owned(),
            direct_connect_password: String::new(),
            selected_players: Vec::new(),
            lan_mode: false,
            status_message: "Click Refresh to query Protocol 84 / ET:Legacy master servers."
                .to_owned(),
        }
    }
}

impl ServerBrowserState {
    /// Toggles favorite status for `address` and returns the new favorite state.
    pub fn toggle_favorite(&mut self, address: SocketAddr) -> bool {
        if self.favorites.remove(&address) {
            false
        } else {
            self.favorites.insert(address);
            true
        }
    }

    /// Returns `true` if `address` is marked as a favorite.
    #[must_use]
    pub fn is_favorite(&self, address: SocketAddr) -> bool {
        self.favorites.contains(&address)
    }

    /// Cycles or switches the active sort column.
    pub fn set_sort(&mut self, column: ServerSortColumn) {
        if self.sort_by == column {
            self.sort_ascending = !self.sort_ascending;
        } else {
            self.sort_by = column;
            self.sort_ascending = !matches!(column, ServerSortColumn::Players);
        }
    }

    /// Returns references to servers passing all active filters, ordered by the active sort rule.
    #[must_use]
    pub fn filtered_and_sorted(&self) -> Vec<&ServerEntry> {
        let needle = self.search_text.trim().to_ascii_lowercase();
        let mut list: Vec<&ServerEntry> = self
            .servers
            .iter()
            .filter(|srv| {
                if self.filter_compatible_only && !srv.compatibility.is_compatible() {
                    return false;
                }
                if self.filter_non_empty && srv.total_players() == 0 {
                    return false;
                }
                if self.filter_not_full && srv.total_players() >= srv.max_players {
                    return false;
                }
                if self.filter_favorites_only && !self.favorites.contains(&srv.address) {
                    return false;
                }
                if self.max_ping_ms > 0 && srv.ping_ms > self.max_ping_ms {
                    return false;
                }
                if !needle.is_empty() {
                    let clean_name = strip_colors(&srv.hostname).to_ascii_lowercase();
                    let map = srv.map_name.to_ascii_lowercase();
                    let fs_game = srv.fs_game.to_ascii_lowercase();
                    if !clean_name.contains(&needle)
                        && !map.contains(&needle)
                        && !fs_game.contains(&needle)
                    {
                        return false;
                    }
                }
                true
            })
            .collect();

        match self.sort_by {
            ServerSortColumn::Ping => list.sort_by(|a, b| {
                let ord = a.ping_ms.cmp(&b.ping_ms);
                if self.sort_ascending {
                    ord
                } else {
                    ord.reverse()
                }
            }),
            ServerSortColumn::Players => list.sort_by(|a, b| {
                let ord = a
                    .human_players
                    .cmp(&b.human_players)
                    .then_with(|| a.total_players().cmp(&b.total_players()));
                if self.sort_ascending {
                    ord
                } else {
                    ord.reverse()
                }
            }),
            ServerSortColumn::Name => {
                list.sort_by_cached_key(|s| strip_colors(&s.hostname).to_ascii_lowercase());
                if !self.sort_ascending {
                    list.reverse();
                }
            }
            ServerSortColumn::Map => {
                list.sort_by_cached_key(|s| s.map_name.to_ascii_lowercase());
                if !self.sort_ascending {
                    list.reverse();
                }
            }
            ServerSortColumn::Mod => {
                list.sort_by_cached_key(|s| s.fs_game.to_ascii_lowercase());
                if !self.sort_ascending {
                    list.reverse();
                }
            }
            // The gametype lives in the per-server `getinfo` reply held by the browser extras.
            ServerSortColumn::GameType => {}
        }
        list
    }
}

/// Decoupled `.pk3` autodownload progress modal state.
#[derive(Resource, Debug, Clone)]
pub struct DownloadOverlayState {
    /// Whether a download is currently active.
    pub active: bool,
    /// Target `.pk3` relative path (e.g. `"etmain/supplydepot2.pk3"`).
    pub file_name: String,
    /// Bytes received so far.
    pub bytes_received: u64,
    /// Total expected bytes, if reported by HTTP `Content-Length`.
    pub total_bytes: Option<u64>,
    /// Current transfer throughput in bytes per second.
    pub speed_bytes_per_sec: f64,
    /// Transport protocol label (`"HTTP"` or `"UDP"`).
    pub transport_label: String,
    /// Optional error message if the download failed.
    pub error_message: Option<String>,
    /// Set to `true` when the user clicks Cancel.
    pub cancel_requested: bool,
}

impl Default for DownloadOverlayState {
    fn default() -> Self {
        Self {
            active: false,
            file_name: String::new(),
            bytes_received: 0,
            total_bytes: None,
            speed_bytes_per_sec: 0.0,
            transport_label: "HTTP".to_owned(),
            error_message: None,
            cancel_requested: false,
        }
    }
}

impl DownloadOverlayState {
    /// Updates modal fields from an [`etgold_vfs::DownloadProgress`] snapshot.
    pub fn update_from_progress(&mut self, progress: &DownloadProgress, speed_bytes_per_sec: f64) {
        self.active = true;
        self.file_name.clone_from(&progress.file);
        self.bytes_received = progress.bytes_received;
        self.total_bytes = progress.total_bytes;
        self.speed_bytes_per_sec = speed_bytes_per_sec.max(0.0);
        self.error_message = None;
    }

    /// Completion fraction in `0.0..=1.0`, or `None` if total size is unknown.
    #[must_use]
    pub fn progress_fraction(&self) -> Option<f32> {
        let total = self.total_bytes?;
        if total == 0 {
            return Some(1.0);
        }
        Some((self.bytes_received as f64 / total as f64).clamp(0.0, 1.0) as f32)
    }

    /// Estimated remaining time in seconds, if total size and speed are known.
    #[must_use]
    pub fn eta_secs(&self) -> Option<f64> {
        let total = self.total_bytes?;
        if self.speed_bytes_per_sec <= 1.0 || self.bytes_received >= total {
            return None;
        }
        Some((total - self.bytes_received) as f64 / self.speed_bytes_per_sec)
    }
}

/// Single telemetry sample for the Lagometer / Netgraph ring buffer.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct NetGraphSample {
    /// Snapshot arrival latency / ping in milliseconds.
    pub snapshot_latency_ms: f32,
    /// Instantaneous packet loss percentage (`0.0..=100.0`).
    pub packet_loss_pct: f32,
    /// Client-side prediction reconciliation error in Quake units.
    pub prediction_error_units: f32,
    /// Render frame time in milliseconds.
    pub frame_time_ms: f32,
}

/// Fixed-capacity ring buffer powering the `bevy_egui` Lagometer / Netgraph.
#[derive(Resource, Debug, Clone)]
pub struct NetGraphHistory {
    capacity: usize,
    samples: VecDeque<NetGraphSample>,
}

impl Default for NetGraphHistory {
    fn default() -> Self {
        Self::with_capacity(120)
    }
}

impl NetGraphHistory {
    /// Creates an empty ring buffer with the specified maximum sample count.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            samples: VecDeque::with_capacity(cap),
        }
    }

    /// Appends a new sample, evicting the oldest sample when full.
    pub fn push(&mut self, sample: NetGraphSample) {
        if self.samples.len() >= self.capacity {
            self.samples.pop_front();
        }
        self.samples.push_back(sample);
    }

    /// Returns the configured maximum sample capacity.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    /// Returns the number of stored samples.
    #[must_use]
    pub fn len(&self) -> usize {
        self.samples.len()
    }

    /// Returns `true` if no samples have been recorded yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// Iterates over samples in chronological order (oldest to newest).
    pub fn iter(&self) -> impl Iterator<Item = &NetGraphSample> {
        self.samples.iter()
    }

    /// Average snapshot latency in milliseconds across stored samples.
    #[must_use]
    pub fn avg_latency_ms(&self) -> f32 {
        if self.samples.is_empty() {
            return 0.0;
        }
        let sum: f32 = self.samples.iter().map(|s| s.snapshot_latency_ms).sum();
        sum / self.samples.len() as f32
    }

    /// Peak snapshot latency in milliseconds across stored samples.
    #[must_use]
    pub fn max_latency_ms(&self) -> f32 {
        self.samples
            .iter()
            .map(|s| s.snapshot_latency_ms)
            .fold(0.0_f32, f32::max)
    }

    /// Average packet loss percentage across stored samples.
    #[must_use]
    pub fn avg_packet_loss_pct(&self) -> f32 {
        if self.samples.is_empty() {
            return 0.0;
        }
        let sum: f32 = self.samples.iter().map(|s| s.packet_loss_pct).sum();
        sum / self.samples.len() as f32
    }

    /// Maximum prediction error in Quake units across stored samples.
    #[must_use]
    pub fn max_prediction_error(&self) -> f32 {
        self.samples
            .iter()
            .map(|s| s.prediction_error_units)
            .fold(0.0_f32, f32::max)
    }
}

/// Snapshot summary of a replicated entity for the `bevy_egui` Entity Inspector.
#[derive(Debug, Clone, PartialEq)]
pub struct InspectedEntity {
    /// Server `entity_num` (`0..1024`).
    pub entity_num: i32,
    /// Human-readable entity type label (e.g. `"ET_PLAYER"`, `"ET_MISSILE"`).
    pub entity_type: String,
    /// Quake world origin `[x, y, z]`.
    pub origin: [f32; 3],
    /// Quake world angles `[pitch, yaw, roll]`.
    pub angles: [f32; 3],
    /// Model index or shader name.
    pub model_info: String,
    /// Active weapon or team detail.
    pub detail: String,
}

/// Developer debug switches and entity inspector state.
#[derive(Resource, Debug, Clone, Default)]
pub struct DevToolsState {
    /// Render BSP surfaces in wireframe (`r_wireframe`).
    pub wireframe: bool,
    /// Show triangle outlines (`r_showtris`).
    pub show_tris: bool,
    /// Draw entity clip bounding boxes (`r_showbboxes`).
    pub show_bboxes: bool,
    /// Lock BSP PVS cluster culling at current camera position (`r_lockpvs`).
    pub lock_pvs: bool,
    /// Display lightmaps without diffuse albedo (`r_lightmap`).
    pub lightmaps_only: bool,
    /// Highlight shader names under crosshair.
    pub show_shader_names: bool,
    /// Filter query for the entity inspector list.
    pub entity_filter: String,
    /// Currently selected `entity_num` in the inspector.
    pub selected_entity_num: Option<i32>,
    /// Populated snapshot entity list for inspection.
    pub inspected_entities: Vec<InspectedEntity>,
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
            Self::EtGold => "ET Gold",
            Self::Classic => "Classic",
            Self::Custom => "Custom",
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
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};

    #[allow(clippy::too_many_arguments)]
    fn sample_server(
        octet: u8,
        hostname: &str,
        map: &str,
        fs_game: &str,
        humans: u32,
        bots: u32,
        max_players: u32,
        ping_ms: u32,
    ) -> ServerEntry {
        ServerEntry {
            address: SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, octet)), 27960),
            hostname: hostname.to_owned(),
            map_name: map.to_owned(),
            fs_game: fs_game.to_owned(),
            human_players: humans,
            bot_players: bots,
            max_players,
            ping_ms,
            pure: true,
            needs_password: false,
            compatibility: ModCompatibility::classify(fs_game),
        }
    }

    #[test]
    fn server_game_prefers_gamename_and_selects_the_legacy_weapon_tables() {
        assert_eq!(
            ServerGame::detect(Some("legacy"), Some("legacy_v2")),
            ServerGame::Legacy
        );
        let legacy_dir = ServerGame::detect(None, Some("Legacy"));
        assert_eq!(legacy_dir, ServerGame::Legacy);
        let empty_name = ServerGame::detect(Some(""), Some("legacy"));
        assert_eq!(empty_name, ServerGame::Legacy);
        assert_eq!(
            ServerGame::detect(Some("etmain"), Some("legacy")),
            ServerGame::Etmain
        );
        assert_eq!(ServerGame::detect(None, None), ServerGame::Etmain);

        let legacy = |class: PlayerClass, team| class.primary_weapons_in(team, ServerGame::Legacy);
        assert_eq!(
            legacy(PlayerClass::Soldier, Team::Allies),
            [
                "Thompson",
                "Mobile Browning",
                "Flamethrower",
                "Bazooka",
                "Mortar"
            ]
        );
        assert_eq!(legacy(PlayerClass::Soldier, Team::Axis)[4], "Granatwerfer");
        assert_eq!(legacy(PlayerClass::CovertOps, Team::Axis)[0], "MP 34");
        assert_eq!(legacy(PlayerClass::CovertOps, Team::Allies)[0], "Sten");
        assert_eq!(
            PlayerClass::Soldier.primary_weapons(Team::Allies),
            [
                "Thompson",
                "Mobile MG42",
                "Flamethrower",
                "Panzerfaust",
                "Mortar"
            ]
        );
        for class in PlayerClass::ALL {
            for team in [Team::Axis, Team::Allies] {
                assert_eq!(
                    legacy(class, team).len(),
                    class.primary_weapons(team).len(),
                    "both tables share slots"
                );
            }
        }
    }

    #[test]
    fn server_browser_filtering_sorting_and_compatibility_badges() {
        let mut browser = ServerBrowserState::default();
        let s1 = sample_server(1, "^2Legacy ^7Oasis", "oasis", "legacy", 12, 4, 24, 35);
        let s2 = sample_server(2, "^1ETPro Comp", "goldrush", "etpro", 10, 0, 12, 20);
        let s3 = sample_server(3, "^4Classic Etmain", "battery", "etmain", 0, 0, 20, 60);
        let s4 = sample_server(4, "^3High Ping EU", "fueldump", "legacy", 18, 0, 24, 320);

        assert!(s1.compatibility.is_compatible());
        assert!(!s2.compatibility.is_compatible());
        assert!(s3.compatibility.is_compatible());
        if let ModCompatibility::Unsupported { mod_name, reason } = &s2.compatibility {
            assert_eq!(mod_name, "etpro");
            assert!(reason.contains("etpro"));
        } else {
            panic!("expected etpro to be marked unsupported");
        }

        let fav_addr = s1.address;
        browser.servers = vec![s1, s2, s3, s4];
        browser.filter_compatible_only = true;
        browser.max_ping_ms = 250;

        // Default: compatible only & ping <= 250 -> s1 (35ms), s3 (60ms) sorted by ping asc.
        let filtered = browser.filtered_and_sorted();
        assert_eq!(filtered.len(), 2);
        assert_eq!(filtered[0].map_name, "oasis");
        assert_eq!(filtered[1].map_name, "battery");

        // Filter non-empty excludes s3.
        browser.filter_non_empty = true;
        let non_empty = browser.filtered_and_sorted();
        assert_eq!(non_empty.len(), 1);
        assert_eq!(non_empty[0].map_name, "oasis");

        // Disable compatible & ping limits and sort by players descending.
        browser.filter_compatible_only = false;
        browser.filter_non_empty = false;
        browser.max_ping_ms = 0;
        browser.set_sort(ServerSortColumn::Players);
        let by_players = browser.filtered_and_sorted();
        assert_eq!(by_players[0].map_name, "fueldump");
        assert_eq!(by_players[1].map_name, "oasis");
        assert_eq!(by_players[2].map_name, "goldrush");
        assert_eq!(by_players[3].map_name, "battery");

        // Favorites toggle filter.
        assert!(browser.toggle_favorite(fav_addr));
        browser.filter_favorites_only = true;
        let favs = browser.filtered_and_sorted();
        assert_eq!(favs.len(), 1);
        assert_eq!(favs[0].address, fav_addr);
        assert!(!browser.toggle_favorite(fav_addr));
        assert!(browser.filtered_and_sorted().is_empty());
    }

    #[test]
    fn netgraph_ring_buffer_evicts_oldest_and_computes_stats() {
        let mut history = NetGraphHistory::with_capacity(4);
        assert!(history.is_empty());
        assert_eq!(history.avg_latency_ms(), 0.0);

        for i in 1..=6 {
            history.push(NetGraphSample {
                snapshot_latency_ms: (i * 10) as f32,
                packet_loss_pct: if i % 2 == 0 { 4.0 } else { 0.0 },
                prediction_error_units: i as f32 * 0.5,
                frame_time_ms: 6.9,
            });
        }

        // Only samples 3, 4, 5, 6 remain in the 4-slot ring buffer.
        assert_eq!(history.len(), 4);
        let latencies: Vec<f32> = history.iter().map(|s| s.snapshot_latency_ms).collect();
        assert_eq!(latencies, vec![30.0, 40.0, 50.0, 60.0]);
        assert!((history.avg_latency_ms() - 45.0).abs() < 1e-4);
        assert!((history.max_latency_ms() - 60.0).abs() < 1e-4);
        assert!((history.avg_packet_loss_pct() - 2.0).abs() < 1e-4);
        assert!((history.max_prediction_error() - 3.0).abs() < 1e-4);
    }

    #[test]
    fn default_name_cvar_is_etplayer() {
        let store = CvarStore::default();
        assert_eq!(store.0.get_str("name"), Some("ETPlayer"));
        let cvar = store.0.get("name").expect("name cvar must be registered");
        assert!(
            cvar.flags()
                .contains(CvarFlags::ARCHIVE | CvarFlags::USERINFO)
        );
    }

    #[test]
    fn com_introplayed_cvar_is_registered_as_archived_zero() {
        let store = CvarStore::default();
        assert_eq!(store.0.get_str("com_introplayed"), Some("0"));
        let cvar = store
            .0
            .get("com_introplayed")
            .expect("com_introplayed cvar must be registered");
        assert!(cvar.flags().contains(CvarFlags::ARCHIVE));
    }
}
