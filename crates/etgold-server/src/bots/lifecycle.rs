//! Bot slot lifecycle, server cvars & console commands, quota/team balancing up to 256 clients,
//! human-join slot yielding, and the W:ET Wounded / Limbo / Reinforce-Wave state machine.

use std::collections::HashSet;

use etgold_cvar::{CvarFlags, CvarRegistry, InfoString};
use etgold_physics::bg_classes::{PC_COVERTOPS, PC_ENGINEER, PC_FIELDOPS, PC_MEDIC};

use super::locomotion::{BotDifficulty, BotDifficultyMode, BotMoveSkill};
use super::path::BotTeam;
use crate::client::DEFAULT_CLIENT_RATE_BPS;

/// Hard upper bound on supported client/bot slots (supports up to 256 clients cleanly without
/// Classic `MAX_CLIENTS = 64` or C++ Omni-Bot ABI limits).
pub const MAX_BOT_SLOTS: usize = 256;

/// Ping reported for server-hosted bots in scoreboard and OOB `statusResponse` (`0` = bot).
pub const BOT_STATUS_PING_MS: i32 = 0;

/// Userinfo key identifying a native server-hosted bot slot (`\etgold_bot\1`).
pub const BOT_USERINFO_FLAG_KEY: &str = "etgold_bot";

/// Default `bot_minplayers` cvar value (`0` = disabled until configured).
pub const DEFAULT_BOT_MINPLAYERS: usize = 0;

/// Default `bot_maxbots` cvar value.
pub const DEFAULT_BOT_MAXBOTS: usize = 64;

/// Default `bot_difficulty` cvar value (`3 = Hard`, matching Omni-Bot's `CurrentDifficulty = 3`).
pub const DEFAULT_BOT_DIFFICULTY: i32 = 3;

/// Default `bot_moveskill` cvar value (`3 = Agile`, matching Omni-Bot's `Moveskill = 3`).
pub const DEFAULT_BOT_MOVESKILL: i32 = 3;

/// Post-revive stand-up grace window (ms) during which revived W:ET players are momentarily
/// immobile and stuck detection must stay paused.
pub const POST_REVIVE_GRACE_MS: u32 = 1_500;

/// Lead window (ms) before the team reinforcement wave during which a wounded bot with no nearby
/// friendly Medic taps out (`limbo`) so it does not miss the spawn wave.
pub const TAPOUT_REINFORCE_WINDOW_MS: u32 = 1_000;

/// Maximum distance (Quake units) to a friendly Medic within which a wounded bot holds for revive
/// instead of tapping out.
pub const MEDIC_APPROACH_RADIUS: f32 = 512.0;

/// Built-in bot display name pool (cycled with unique numeric suffixes past 32 bots up to 256).
pub const DEFAULT_BOT_NAMES: &[&str] = &[
    "Adler",
    "Bauer",
    "Berger",
    "Brandt",
    "Dietrich",
    "Falk",
    "Fischer",
    "Franke",
    "Gruber",
    "Hartmann",
    "Hoffmann",
    "Jaeger",
    "Keller",
    "Koch",
    "Krause",
    "Krueger",
    "Lehmann",
    "Maier",
    "Meyer",
    "Mueller",
    "Neumann",
    "Richter",
    "Schaefer",
    "Schmidt",
    "Schneider",
    "Schulz",
    "Schwarz",
    "Seidel",
    "Vogel",
    "Wagner",
    "Weber",
    "Wolf",
];

/// W:ET player class for bot loadout & objective selection (`PC_*`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BotClass {
    #[default]
    Soldier,
    Medic,
    Engineer,
    FieldOps,
    CovertOps,
}

impl BotClass {
    /// All five W:ET player classes in canonical `PC_*` order.
    pub const ALL: [Self; 5] = [
        Self::Soldier,
        Self::Medic,
        Self::Engineer,
        Self::FieldOps,
        Self::CovertOps,
    ];

    /// Convert from W:ET `STAT_PLAYER_CLASS` integer (`PC_SOLDIER..=PC_COVERTOPS`).
    #[inline]
    #[must_use]
    pub const fn from_et_class(class: i32) -> Self {
        match class {
            PC_MEDIC => Self::Medic,
            PC_ENGINEER => Self::Engineer,
            PC_FIELDOPS => Self::FieldOps,
            PC_COVERTOPS => Self::CovertOps,
            _ => Self::Soldier,
        }
    }

    /// Parse a console/admin class token (supports full names, abbreviations, and `0..=4`).
    #[must_use]
    pub fn parse(token: &str) -> Option<Self> {
        match token.trim().to_ascii_lowercase().as_str() {
            "soldier" | "sold" | "s" | "0" => Some(Self::Soldier),
            "medic" | "med" | "m" | "1" => Some(Self::Medic),
            "engineer" | "eng" | "engi" | "e" | "2" => Some(Self::Engineer),
            "fieldops" | "fops" | "fo" | "f" | "3" => Some(Self::FieldOps),
            "covertops" | "covert" | "cov" | "covops" | "c" | "4" => Some(Self::CovertOps),
            _ => None,
        }
    }

    /// W:ET `class` client command token (`"s"`, `"m"`, `"e"`, `"f"`, `"c"`).
    #[inline]
    #[must_use]
    pub const fn et_class_cmd_arg(self) -> &'static str {
        match self {
            Self::Soldier => "s",
            Self::Medic => "m",
            Self::Engineer => "e",
            Self::FieldOps => "f",
            Self::CovertOps => "c",
        }
    }
}

/// High-level match phase used to gate warmup auto-ready and stuck detection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum BotMatchPhase {
    /// Pre-match warmup: bots issue `"ready"` automatically and pause stuck recovery.
    Warmup,
    /// Live round: full locomotion, combat, and stuck recovery enabled.
    #[default]
    Active,
    /// End-of-round intermission / map vote: bots stay idle and pause stuck recovery.
    Intermission,
}

/// Server-side bot configuration synchronized with `bot_*` cvars.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotConfig {
    /// Master toggle (`bot_enable`).
    pub enable: bool,
    /// Target minimum active players across Axis + Allies (`bot_minplayers`, `0..=256`).
    pub min_players: usize,
    /// Active fixed/fallback bot skill tier (`bot_difficulty`, `0..=6`).
    pub difficulty: BotDifficulty,
    /// Full Omni-Bot difficulty mode supporting `-1` (per-bot random/profile) and `0..=6`.
    pub difficulty_mode: BotDifficultyMode,
    /// Independent combat movement & evasion skill (`bot_moveskill`, `0..=4`).
    pub move_skill: BotMoveSkill,
    /// Dynamic Omni-Bot `AdjustAim` scaling (`bot_adjust_aim`).
    pub adjust_aim: bool,
    /// Hard cap on simultaneous bots (`bot_maxbots`, `0..=256`).
    pub max_bots: usize,
    /// Allow Tier-3 `/kill` fallback on prolonged unrecoverable stuck (`bot_kill_stuck`).
    pub allow_kill_stuck_fallback: bool,
    /// Configurable bot display name pool (falls back to [`DEFAULT_BOT_NAMES`] when empty).
    pub name_pool: Vec<String>,
}

impl Default for BotConfig {
    fn default() -> Self {
        let difficulty = BotDifficulty::from_i32(DEFAULT_BOT_DIFFICULTY);
        Self {
            enable: true,
            min_players: DEFAULT_BOT_MINPLAYERS,
            difficulty,
            difficulty_mode: BotDifficultyMode::Fixed(difficulty),
            move_skill: BotMoveSkill::from_i32(DEFAULT_BOT_MOVESKILL),
            adjust_aim: false,
            max_bots: DEFAULT_BOT_MAXBOTS,
            allow_kill_stuck_fallback: true,
            name_pool: DEFAULT_BOT_NAMES.iter().map(|&s| s.to_owned()).collect(),
        }
    }
}

impl BotConfig {
    /// Register standard `bot_*` cvars in `cvars`.
    pub fn register_cvars(&self, cvars: &mut CvarRegistry) {
        let flags = CvarFlags::ARCHIVE | CvarFlags::SERVERINFO;
        let _ = cvars.register_bool("bot_enable", self.enable, flags);
        let _ = cvars.register_i32("bot_minplayers", self.min_players as i32, flags);
        let _ = cvars.register_i32("bot_difficulty", self.difficulty_mode.as_i32(), flags);
        let _ = cvars.register_i32(
            "bot_moveskill",
            self.move_skill.as_i32(),
            CvarFlags::ARCHIVE,
        );
        let _ = cvars.register_bool("bot_adjust_aim", self.adjust_aim, CvarFlags::ARCHIVE);
        let _ = cvars.register_i32("bot_maxbots", self.max_bots as i32, CvarFlags::ARCHIVE);
        let _ = cvars.register_bool(
            "bot_kill_stuck",
            self.allow_kill_stuck_fallback,
            CvarFlags::ARCHIVE,
        );
    }

    /// Refresh configuration fields from `cvars`, clamping values safely to `0..=MAX_BOT_SLOTS`.
    pub fn sync_from_cvars(&mut self, cvars: &CvarRegistry) {
        if let Some(enable) = cvars.get_bool("bot_enable") {
            self.enable = enable;
        }
        if let Some(min_p) = cvars.get_i32("bot_minplayers") {
            self.min_players = (min_p.max(0) as usize).min(MAX_BOT_SLOTS);
        }
        if let Some(diff) = cvars.get_i32("bot_difficulty") {
            let mode = BotDifficultyMode::from_i32(diff);
            self.difficulty_mode = mode;
            if let BotDifficultyMode::Fixed(fixed) = mode {
                self.difficulty = fixed;
            }
        }
        if let Some(ms) = cvars.get_i32("bot_moveskill") {
            self.move_skill = BotMoveSkill::from_i32(ms);
        }
        if let Some(adj) = cvars.get_bool("bot_adjust_aim") {
            self.adjust_aim = adj;
        }
        if let Some(max_b) = cvars.get_i32("bot_maxbots") {
            self.max_bots = (max_b.max(0) as usize).min(MAX_BOT_SLOTS);
        }
        if let Some(kill_stuck) = cvars.get_bool("bot_kill_stuck") {
            self.allow_kill_stuck_fallback = kill_stuck;
        }
    }
}

/// Parsed server/RCON bot console command (`addbot` / `kickbots`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotCommand {
    /// `addbot [team] [class] [name...]`
    AddBot {
        team: Option<BotTeam>,
        class: Option<BotClass>,
        name: Option<String>,
    },
    /// `kickbots [team]` (`None` kicks all bots).
    KickBots { team: Option<BotTeam> },
}

/// Parse an admin/RCON command string for `addbot` or `kickbots`.
///
/// Supported forms:
/// - `addbot` (auto-balanced team & rotating class)
/// - `addbot <team> [class] [name...]`
/// - `kickbots` / `kickbots <team>`
pub fn parse_bot_command(cmd_line: &str) -> Result<BotCommand, String> {
    let tokens: Vec<&str> = cmd_line.split_whitespace().collect();
    let Some(&cmd) = tokens.first() else {
        return Err("empty bot command".to_owned());
    };
    match cmd.to_ascii_lowercase().as_str() {
        "addbot" => {
            let team = match tokens.get(1) {
                Some(&tok) => match BotTeam::parse(tok) {
                    Some(BotTeam::Spectator) => {
                        return Err("cannot add a bot to spectator team".to_owned());
                    }
                    Some(t) => Some(t),
                    None => {
                        return Err(format!(
                            "unknown team '{tok}' (expected axis/r or allies/b)"
                        ));
                    }
                },
                None => None,
            };
            let class = match tokens.get(2) {
                Some(&tok) => match BotClass::parse(tok) {
                    Some(c) => Some(c),
                    None => {
                        return Err(format!(
                            "unknown class '{tok}' (expected \
                             soldier/medic/engineer/fieldops/covertops)"
                        ));
                    }
                },
                None => None,
            };
            let name = if tokens.len() > 3 {
                let joined = sanitize_bot_name(&tokens[3..].join(" "));
                (!joined.is_empty()).then_some(joined)
            } else {
                None
            };
            Ok(BotCommand::AddBot { team, class, name })
        }
        "kickbots" => {
            let team = match tokens.get(1) {
                Some(&tok) => match BotTeam::parse(tok) {
                    Some(t) => Some(t),
                    None => {
                        return Err(format!(
                            "unknown team '{tok}' (expected axis/r or allies/b)"
                        ));
                    }
                },
                None => None,
            };
            Ok(BotCommand::KickBots { team })
        }
        other => Err(format!("unknown bot command '{other}'")),
    }
}

/// Sanitize a custom bot name so it is always valid inside Protocol 84 `InfoString`s.
#[must_use]
pub fn sanitize_bot_name(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|&c| c.is_ascii() && c >= ' ' && c != '\\' && c != '"' && c != ';')
        .take(31)
        .collect();
    cleaned.trim().to_owned()
}

/// Allocate the next unique display name from `name_pool` (falling back to [`DEFAULT_BOT_NAMES`]),
/// guaranteeing uniqueness across up to [`MAX_BOT_SLOTS`] active bots.
#[must_use]
pub fn allocate_bot_name(
    name_pool: &[String],
    in_use: &HashSet<String>,
    cursor: &mut usize,
) -> String {
    let fallback_len = DEFAULT_BOT_NAMES.len();
    let pool_len = if name_pool.is_empty() {
        fallback_len
    } else {
        name_pool.len()
    };

    for attempt in 0..pool_len {
        let idx = (*cursor + attempt) % pool_len;
        let candidate = if name_pool.is_empty() {
            DEFAULT_BOT_NAMES[idx].to_owned()
        } else {
            let sanitized = sanitize_bot_name(&name_pool[idx]);
            if sanitized.is_empty() {
                DEFAULT_BOT_NAMES[idx % fallback_len].to_owned()
            } else {
                sanitized
            }
        };
        if !in_use.contains(&candidate) {
            *cursor = (idx + 1) % pool_len;
            return candidate;
        }
    }

    let base_idx = *cursor % pool_len;
    *cursor = (base_idx + 1) % pool_len;
    let base = if name_pool.is_empty() {
        DEFAULT_BOT_NAMES[base_idx].to_owned()
    } else {
        let s = sanitize_bot_name(&name_pool[base_idx]);
        if s.is_empty() {
            DEFAULT_BOT_NAMES[base_idx % fallback_len].to_owned()
        } else {
            s
        }
    };

    for suffix in 2..=(MAX_BOT_SLOTS + 2) {
        let candidate = format!("{base}_{suffix}");
        if !in_use.contains(&candidate) {
            return candidate;
        }
    }
    format!("Bot_{}", in_use.len() + 1)
}

/// Scoreboard/chat tag prepended to every native bot's in-game name.
pub const BOT_NAME_TAG: &str = "[BOT]";

/// Wire-visible bot name: the sanitized display name prefixed with [`BOT_NAME_TAG`], kept within
/// ET's 35-character `MAX_NETNAME` budget so the tag is never truncated away.
#[must_use]
pub fn tagged_bot_display_name(name: &str) -> String {
    let clean = sanitize_bot_name(name);
    let base = clean.strip_prefix(BOT_NAME_TAG).unwrap_or(&clean).trim();
    let base = if base.is_empty() { "ETGoldBot" } else { base };
    let budget = 35 - BOT_NAME_TAG.len();
    let base: String = base.chars().take(budget).collect();
    format!("{BOT_NAME_TAG}{base}")
}

/// Build an authentic Protocol 84 userinfo [`InfoString`] for a native server bot slot.
#[must_use]
pub fn build_bot_userinfo(name: &str, team: BotTeam, class: BotClass) -> InfoString {
    let mut info = InfoString::new();
    let _ = info.set("name", &tagged_bot_display_name(name));
    let _ = info.set("rate", &DEFAULT_CLIENT_RATE_BPS.to_string());
    let _ = info.set("snaps", "20");
    let _ = info.set("cg_autoReload", "1");
    let _ = info.set("team", team.et_team_cmd_arg());
    let _ = info.set("class", class.et_class_cmd_arg());
    let _ = info.set(BOT_USERINFO_FLAG_KEY, "1");
    info
}

/// Returns `true` if `userinfo` marks a native server-hosted bot slot.
#[inline]
#[must_use]
pub fn is_bot_userinfo(userinfo: &InfoString) -> bool {
    userinfo
        .get(BOT_USERINFO_FLAG_KEY)
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

/// Exact reconciliation plan produced by [`compute_quota_plan`] to satisfy `bot_minplayers`,
/// `bot_maxbots`, `max_clients`, human-join slot yield, and Axis/Allies team balancing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BotQuotaPlan {
    pub add_axis: usize,
    pub add_allies: usize,
    pub kick_axis: usize,
    pub kick_allies: usize,
    pub move_axis_to_allies: usize,
    pub move_allies_to_axis: usize,
}

impl BotQuotaPlan {
    /// `true` when no bot additions, kicks, or team moves are required.
    #[inline]
    #[must_use]
    pub const fn is_noop(self) -> bool {
        self.add_axis == 0
            && self.add_allies == 0
            && self.kick_axis == 0
            && self.kick_allies == 0
            && self.move_axis_to_allies == 0
            && self.move_allies_to_axis == 0
    }
}

/// Compute exact bot adds, kicks, and team rebalances for the current population counts.
///
/// - Respects `config.enable`, `config.max_bots`, and `max_clients` (clamped to [`MAX_BOT_SLOTS`]).
/// - When `reserve_for_incoming_human` is `true` and all `max_clients` slots are occupied, vacates
///   a bot slot immediately so real players are never blocked by bots.
/// - Balances Axis vs Allies counts automatically when kicking, adding, or shifting bots.
#[must_use]
pub fn compute_quota_plan(
    config: &BotConfig,
    max_clients: usize,
    human_axis: usize,
    human_allies: usize,
    bot_axis: usize,
    bot_allies: usize,
    reserve_for_incoming_human: bool,
) -> BotQuotaPlan {
    let mut plan = BotQuotaPlan::default();
    if !config.enable {
        plan.kick_axis = bot_axis;
        plan.kick_allies = bot_allies;
        return plan;
    }

    let capped_max_clients = max_clients.min(MAX_BOT_SLOTS);
    let total_humans = human_axis.saturating_add(human_allies);
    let effective_capacity = if reserve_for_incoming_human {
        capped_max_clients.saturating_sub(1)
    } else {
        capped_max_clients
    };

    let available_for_bots = effective_capacity
        .saturating_sub(total_humans)
        .min(config.max_bots.min(MAX_BOT_SLOTS));
    let desired_total = config.min_players.min(effective_capacity);
    let desired_bots = desired_total
        .saturating_sub(total_humans)
        .min(available_for_bots);

    let mut cur_bot_axis = bot_axis;
    let mut cur_bot_allies = bot_allies;

    // 1. Kick surplus bots (from the larger team first to preserve balance).
    while cur_bot_axis + cur_bot_allies > desired_bots {
        let axis_total = human_axis + cur_bot_axis;
        let allies_total = human_allies + cur_bot_allies;
        if cur_bot_axis > 0 && (axis_total >= allies_total || cur_bot_allies == 0) {
            cur_bot_axis -= 1;
            plan.kick_axis += 1;
        } else if cur_bot_allies > 0 {
            cur_bot_allies -= 1;
            plan.kick_allies += 1;
        } else {
            break;
        }
    }

    // 2. Add bots up to desired_bots (to the smaller team first).
    while cur_bot_axis + cur_bot_allies < desired_bots {
        let axis_total = human_axis + cur_bot_axis;
        let allies_total = human_allies + cur_bot_allies;
        if axis_total <= allies_total {
            cur_bot_axis += 1;
            plan.add_axis += 1;
        } else {
            cur_bot_allies += 1;
            plan.add_allies += 1;
        }
    }

    // 3. Rebalance remaining bots if one team still outnumbers the other by >= 2.
    loop {
        let axis_total = human_axis + cur_bot_axis;
        let allies_total = human_allies + cur_bot_allies;
        if axis_total >= allies_total + 2 && cur_bot_axis > 0 {
            cur_bot_axis -= 1;
            cur_bot_allies += 1;
            if plan.add_axis > 0 {
                plan.add_axis -= 1;
                plan.add_allies += 1;
            } else {
                plan.move_axis_to_allies += 1;
            }
        } else if allies_total >= axis_total + 2 && cur_bot_allies > 0 {
            cur_bot_allies -= 1;
            cur_bot_axis += 1;
            if plan.add_allies > 0 {
                plan.add_allies -= 1;
                plan.add_axis += 1;
            } else {
                plan.move_allies_to_axis += 1;
            }
        } else {
            break;
        }
    }

    plan
}

/// Authentic W:ET vital/incapacitation state machine for a bot (modeling `ET_Client::Incapacitated`
/// & `Limbo` + post-revive stand-up immobility grace).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BotVitalState {
    #[default]
    Alive,
    /// Incapacitated and revivable by a friendly Medic syringe before tapping into Limbo.
    Wounded { wounded_ms: u32 },
    /// Tapped out or gibbed; awaiting the next team reinforcement wave.
    Limbo,
    /// Recently revived by a Medic; momentarily immobile while standing up (suppresses stuck
    /// detection so bots never falsely trigger jump/strafe or repath while rising).
    PostReviveStandUp { remaining_grace_ms: u32 },
}

/// Per-tick vital inputs for [`BotVitalState::step`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct BotVitalInput {
    /// `true` when the player is incapacitated and revivable (`PM_DEAD` before Limbo).
    pub is_wounded: bool,
    /// `true` when the player is in Limbo awaiting spawn (`PM_DEAD` + limbo flag or gibbed).
    pub is_in_limbo: bool,
    /// Distance (Quake units) to the nearest alive friendly Medic, if any.
    pub nearest_friendly_medic_dist: Option<f32>,
    /// `true` when a friendly Medic is actively moving toward this wounded bot.
    pub friendly_medic_approaching: bool,
    /// Milliseconds remaining until this bot's team reinforcement wave spawns.
    pub reinforce_remaining_ms: u32,
    /// Tick delta in milliseconds.
    pub dt_ms: u32,
}

/// Output of one [`BotVitalState::step`] evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BotVitalDecision {
    /// Updated vital state.
    pub state: BotVitalState,
    /// `true` when the bot should issue `"limbo"` to tap out ahead of the reinforcement wave.
    pub tap_out_to_limbo: bool,
    /// `true` while stuck detection must stay paused (wounded, limbo, or post-revive stand-up).
    pub suppress_stuck_detection: bool,
}

impl BotVitalState {
    /// Remaining post-revive stand-up grace window in milliseconds (`0` when not standing up).
    #[inline]
    #[must_use]
    pub const fn post_revive_grace_ms(self) -> u32 {
        match self {
            Self::PostReviveStandUp { remaining_grace_ms } => remaining_grace_ms,
            Self::Alive | Self::Wounded { .. } | Self::Limbo => 0,
        }
    }

    /// Advance the W:ET Wounded / Limbo / Post-Revive state machine by `input.dt_ms`.
    #[must_use]
    pub fn step(self, input: BotVitalInput) -> BotVitalDecision {
        if input.is_in_limbo {
            return BotVitalDecision {
                state: Self::Limbo,
                tap_out_to_limbo: false,
                suppress_stuck_detection: true,
            };
        }

        if input.is_wounded {
            let wounded_ms = match self {
                Self::Wounded { wounded_ms } => wounded_ms.saturating_add(input.dt_ms),
                _ => input.dt_ms,
            };
            let medic_near = input
                .nearest_friendly_medic_dist
                .is_some_and(|d| d.is_finite() && d <= MEDIC_APPROACH_RADIUS);
            let tap_out = !medic_near
                && !input.friendly_medic_approaching
                && input.reinforce_remaining_ms < TAPOUT_REINFORCE_WINDOW_MS;
            return BotVitalDecision {
                state: Self::Wounded { wounded_ms },
                tap_out_to_limbo: tap_out,
                suppress_stuck_detection: true,
            };
        }

        // Player is alive: check if we just transitioned out of Wounded (revived by a Medic!).
        match self {
            Self::Wounded { .. } => BotVitalDecision {
                state: Self::PostReviveStandUp {
                    remaining_grace_ms: POST_REVIVE_GRACE_MS,
                },
                tap_out_to_limbo: false,
                suppress_stuck_detection: true,
            },
            Self::PostReviveStandUp { remaining_grace_ms } => {
                let next = remaining_grace_ms.saturating_sub(input.dt_ms);
                if next > 0 {
                    BotVitalDecision {
                        state: Self::PostReviveStandUp {
                            remaining_grace_ms: next,
                        },
                        tap_out_to_limbo: false,
                        suppress_stuck_detection: true,
                    }
                } else {
                    BotVitalDecision {
                        state: Self::Alive,
                        tap_out_to_limbo: false,
                        suppress_stuck_detection: false,
                    }
                }
            }
            Self::Alive | Self::Limbo => BotVitalDecision {
                state: Self::Alive,
                tap_out_to_limbo: false,
                suppress_stuck_detection: false,
            },
        }
    }
}

#[cfg(test)]
mod name_tag_tests {
    use super::*;

    #[test]
    fn bot_names_carry_the_bot_tag_once() {
        assert_eq!(tagged_bot_display_name("Weber"), "[BOT]Weber");
        assert_eq!(tagged_bot_display_name("[BOT]Weber"), "[BOT]Weber");
        assert_eq!(tagged_bot_display_name("  "), "[BOT]ETGoldBot");
        let long = tagged_bot_display_name(&"x".repeat(64));
        assert!(long.starts_with(BOT_NAME_TAG) && long.len() == 35);
        let info = build_bot_userinfo("Hayes", BotTeam::Allies, BotClass::Medic);
        assert_eq!(info.get("name"), Some("[BOT]Hayes"));
    }

    #[test]
    fn bot_config_syncs_full_difficulty_range_negative_one_moveskill_and_adjust_aim() {
        let mut cvars = CvarRegistry::new();
        let mut cfg = BotConfig::default();
        cfg.register_cvars(&mut cvars);
        assert_eq!(cfg.difficulty, BotDifficulty::Hard);
        assert_eq!(cfg.move_skill, BotMoveSkill::Agile);
        assert!(!cfg.adjust_aim);

        cvars.set_i32("bot_difficulty", -1).unwrap();
        cvars.set_i32("bot_moveskill", 4).unwrap();
        cvars.set_bool("bot_adjust_aim", true).unwrap();
        cfg.sync_from_cvars(&cvars);
        assert_eq!(cfg.difficulty_mode, BotDifficultyMode::PerBotRandom);
        assert_eq!(cfg.move_skill, BotMoveSkill::Evasive);
        assert!(cfg.adjust_aim);

        cvars.set_i32("bot_difficulty", 6).unwrap();
        cvars.set_i32("bot_moveskill", 0).unwrap();
        cfg.sync_from_cvars(&cvars);
        assert_eq!(
            cfg.difficulty_mode,
            BotDifficultyMode::Fixed(BotDifficulty::Insane)
        );
        assert_eq!(cfg.difficulty, BotDifficulty::Insane);
        assert_eq!(cfg.move_skill, BotMoveSkill::None);
    }
}
