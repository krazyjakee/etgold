//! HUD view-model and the feedback events it queues (popups, hits, XP gains, chat, votes).

use super::*;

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
/// filled by the bridge. Queues are drained by the UI modules.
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
    /// `gamestate == GS_WAITING_FOR_PLAYERS`.
    pub waiting_for_players: bool,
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
    /// Cached `(snap.server_time, supply)` scanned from `ET_GAMEMANAGER` while holding landmines,
    /// shared between `bridge/viewmodels` and `hud_extras`.
    pub landmine_supply: Option<(i32, Option<etgold_cgame::TeamLandmineSupply>)>,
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
    /// Timers, crosshair target, popups and hit / damage feedback.
    pub feedback: HudFeedback,
}

impl Default for HudViewModel {
    /// Neutral HUD before the first snapshot; live values come from the bridge.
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
