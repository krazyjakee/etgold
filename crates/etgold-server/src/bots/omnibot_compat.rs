//! Omni-Bot configuration (`omni-bot.cfg`) compatibility layer for ETGold Native bots.
//!
//! Allows existing ET:Legacy server configs (`omnibot_enable`, `omnibot_path`, and
//! `<omnibot_path>/et/user/omni-bot.cfg`) to drive ETGold's native [`crate::bots::BotRuntime`]
//! seamlessly when switching between Classic `.bsp` maps and Native `.egw` / vehicle maps,
//! without requiring separate per-mode bot configuration.

use std::fs;
use std::path::{Path, PathBuf};

use etgold_net::EtGoldServerMode;

use super::lifecycle::{BotClass, MAX_BOT_SLOTS};
use super::locomotion::{BotDifficulty, BotMoveSkill};

/// Bot backend selection controlled by the archived `bot_engine` cvar (`auto` | `native` |
/// `omnibot`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum BotEngine {
    /// Automatic selection: ETGold's built-in Rust runtime on Native (`.egw` / vehicle / >64p)
    /// maps, and `qagame`'s external Omni-Bot on Classic `.bsp` maps until parity milestones land.
    #[default]
    Auto,
    /// Run ETGold's built-in Rust [`crate::bots::BotRuntime`] on both Classic (`qagame`) and
    /// Native maps, masking `omnibot_enable 0` on the `qagame` side so C++ Omni-Bot never loads.
    Native,
    /// Delegate Classic `.bsp` maps to `qagame`'s external C++ Omni-Bot (Native maps always use
    /// the built-in Rust runtime since `qagame` is not loaded on Native maps).
    Omnibot,
}

impl BotEngine {
    /// Parse `bot_engine` string values (`"auto"`, `"native"`, `"omnibot"` / `"omni-bot"`).
    /// Unknown values fall back to [`Self::Auto`].
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "native" => Self::Native,
            "omnibot" | "omni-bot" => Self::Omnibot,
            _ => Self::Auto,
        }
    }

    /// Canonical string representation for the `bot_engine` cvar.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Native => "native",
            Self::Omnibot => "omnibot",
        }
    }

    /// Returns `true` when ETGold's built-in Rust [`crate::bots::BotRuntime`] should own bot
    /// simulation for `mode`.
    #[inline]
    #[must_use]
    pub const fn uses_native_runtime(self, mode: EtGoldServerMode) -> bool {
        match mode {
            EtGoldServerMode::Native => true,
            EtGoldServerMode::Classic => matches!(self, Self::Native),
        }
    }
}

/// Parsed `[CombatMovement]` section from an Omni-Bot `omni-bot.cfg`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OmniBotCombatMovementConfig {
    /// `Moveskill` (`0..=4`).
    pub moveskill: Option<i32>,
    /// `CombatMovement` / `Enabled` master toggle.
    pub enabled: Option<bool>,
    /// `CrouchDodge` toggle.
    pub crouch_dodge: Option<bool>,
    /// `JumpDodge` / `SprintJump` toggle.
    pub jump_dodge: Option<bool>,
}

impl OmniBotCombatMovementConfig {
    /// Resolve `moveskill` (`0..=4`) into a [`BotMoveSkill`], returning `Some(BotMoveSkill::None)`
    /// when combat movement is explicitly disabled.
    #[must_use]
    pub const fn resolved_move_skill(&self) -> Option<BotMoveSkill> {
        if let Some(false) = self.enabled {
            return Some(BotMoveSkill::None);
        }
        match self.moveskill {
            Some(raw) => Some(BotMoveSkill::from_i32(raw)),
            None => None,
        }
    }
}

/// Parsed `[HeavyWeapons]` section from an Omni-Bot `omni-bot.cfg`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OmniBotHeavyWeaponsConfig {
    /// `MinPlayersForHeavy`: minimum active players before bots equip heavy weapons.
    pub min_players_for_heavy: Option<i32>,
    /// `MaxPanzers` per team (`-1` = unlimited, `0` = disabled).
    pub max_panzers: Option<i32>,
    /// `MaxMortars` per team (`-1` = unlimited, `0` = disabled).
    pub max_mortars: Option<i32>,
    /// `MaxFlamers` per team (`-1` = unlimited, `0` = disabled).
    pub max_flamers: Option<i32>,
    /// `MaxMg42s` per team (`-1` = unlimited, `0` = disabled).
    pub max_mg42s: Option<i32>,
    /// `MaxRifleNades` / `MaxRifleGrenades` per team (`-1` = unlimited, `0` = disabled).
    pub max_riflegrenades: Option<i32>,
    /// `MaxSnipers` per team (`-1` = unlimited, `0` = disabled).
    pub max_snipers: Option<i32>,
    /// `MaxLandmines` per team (`-1` = unlimited, `0` = disabled).
    pub max_landmines: Option<i32>,
    /// `HeavyWeaponPercent` / `MaxHeavyPercent` (`0..=100`).
    pub heavy_weapon_percent: Option<i32>,
}

/// Parsed `[XP]` section from an Omni-Bot `omni-bot.cfg`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OmniBotXpConfig {
    /// `Reset` (`-1` = never, `0` = every map, `> 0` = reset threshold).
    pub reset: Option<i32>,
    /// `Max` XP cap before automatic reset.
    pub max: Option<i32>,
    /// `Persist` / `SaveXP` across rounds.
    pub persist: Option<bool>,
    /// `StartXP` granted to freshly spawned bots.
    pub start_xp: Option<i32>,
}

/// Parsed bot-management fields from an Omni-Bot `omni-bot.cfg` INI file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OmniBotFileConfig {
    /// `[ServerManager] MinBots` (`-1` or `0` = no minimum floor; `> 0` = minimum bot count).
    pub min_bots: Option<i32>,
    /// `[ServerManager] MaxBots` (`-1` or `0` = disabled; `> 0` = target total players including
    /// humans, matching ETGold `BotFillMode::MinPlayers`).
    pub max_bots: Option<i32>,
    /// `[ServerManager] MaxBotsPerTeam` (`-1` or `0` = unlimited; `> 0` = per-team bot cap).
    pub max_bots_per_team: Option<i32>,
    /// `[ServerManager] MinBotsPerTeam` (`-1` or `0` = no per-team floor).
    pub min_bots_per_team: Option<i32>,
    /// `[ServerManager] BalanceTeams` (`0` = off, non-zero = on).
    pub balance_teams: Option<bool>,
    /// `[ServerManager] TeamBalanceMode` (Omni-Bot team balance policy index).
    pub team_balance_mode: Option<i32>,
    /// `[ServerManager] SleepBots` (`0` = keep bots active when empty, non-zero = sleep when
    /// zero humans are connected).
    pub sleep_bots: Option<bool>,
    /// `[ServerManager] CountSpectators` (`true` counts spectators toward `MaxBots`).
    pub count_spectators: Option<bool>,
    /// `[ServerManager] SaveConfigImprovements`.
    pub save_config_improvements: Option<bool>,
    /// `[ServerManager] InitialDelayTime` converted from seconds to milliseconds.
    pub initial_delay_time_ms: Option<u32>,
    /// `[ServerManager] BotPrefix` custom display prefix.
    pub bot_prefix: Option<String>,
    /// `[ServerManager] AxisBotPrefix` custom Axis display prefix.
    pub axis_bot_prefix: Option<String>,
    /// `[ServerManager] AlliesBotPrefix` custom Allies display prefix.
    pub allies_bot_prefix: Option<String>,
    /// `[Difficulty] CurrentDifficulty` (`-1` = per-bot random/profile, `0..=6` = fixed tier).
    pub current_difficulty: Option<i32>,
    /// `[Difficulty] AdjustAim` dynamic aim scaling toggle.
    pub adjust_aim: Option<bool>,
    /// `[Difficulty] DefaultDifficulty` fallback tier (`0..=6`).
    pub default_difficulty: Option<i32>,
    /// `[Difficulty] DifficultyRangeMin` lower bound for random `-1` bots (`0..=6`).
    pub difficulty_range_min: Option<i32>,
    /// `[Difficulty] DifficultyRangeMax` upper bound for random `-1` bots (`0..=6`).
    pub difficulty_range_max: Option<i32>,
    /// `[CombatMovement]` section (`Moveskill`, crouch/jump dodge toggles).
    pub combat_movement: OmniBotCombatMovementConfig,
    /// `[HeavyWeapons]` section (heavy weapon quotas and minimum player gate).
    pub heavy_weapons: OmniBotHeavyWeaponsConfig,
    /// `[XP]` section (XP reset/persistence settings).
    pub xp: OmniBotXpConfig,
}

/// Tracks which `bot_*` cvars were explicitly set by the server operator (via CLI `+set`,
/// `exec *.cfg`, console, or RCON) so explicit native overrides always take precedence over
/// `omni-bot.cfg` fallbacks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BotCvarOverrides {
    pub enable: bool,
    pub min_players: bool,
    pub difficulty: bool,
    pub move_skill: bool,
    pub adjust_aim: bool,
    pub max_bots: bool,
    pub fill_mode: bool,
    pub sleep_when_empty: bool,
}

impl BotCvarOverrides {
    /// Mark the override flag matching `cvar_name`, if it is a tracked `bot_*` cvar.
    pub fn mark(&mut self, cvar_name: &str) {
        if cvar_name.eq_ignore_ascii_case("bot_enable") {
            self.enable = true;
        } else if cvar_name.eq_ignore_ascii_case("bot_minplayers") {
            self.min_players = true;
        } else if cvar_name.eq_ignore_ascii_case("bot_difficulty")
            || cvar_name.eq_ignore_ascii_case("bot_skill")
        {
            self.difficulty = true;
        } else if cvar_name.eq_ignore_ascii_case("bot_moveskill") {
            self.move_skill = true;
        } else if cvar_name.eq_ignore_ascii_case("bot_adjust_aim") {
            self.adjust_aim = true;
        } else if cvar_name.eq_ignore_ascii_case("bot_maxbots") {
            self.max_bots = true;
        } else if cvar_name.eq_ignore_ascii_case("bot_fill_mode") {
            self.fill_mode = true;
        } else if cvar_name.eq_ignore_ascii_case("bot_sleep_when_empty") {
            self.sleep_when_empty = true;
        }
    }

    /// Clear the override flag matching `cvar_name` (e.g. after console `reset <cvar>`).
    pub fn clear(&mut self, cvar_name: &str) {
        if cvar_name.eq_ignore_ascii_case("bot_enable") {
            self.enable = false;
        } else if cvar_name.eq_ignore_ascii_case("bot_minplayers") {
            self.min_players = false;
        } else if cvar_name.eq_ignore_ascii_case("bot_difficulty")
            || cvar_name.eq_ignore_ascii_case("bot_skill")
        {
            self.difficulty = false;
        } else if cvar_name.eq_ignore_ascii_case("bot_moveskill") {
            self.move_skill = false;
        } else if cvar_name.eq_ignore_ascii_case("bot_adjust_aim") {
            self.adjust_aim = false;
        } else if cvar_name.eq_ignore_ascii_case("bot_maxbots") {
            self.max_bots = false;
        } else if cvar_name.eq_ignore_ascii_case("bot_fill_mode") {
            self.fill_mode = false;
        } else if cvar_name.eq_ignore_ascii_case("bot_sleep_when_empty") {
            self.sleep_when_empty = false;
        }
    }
}

/// Map an Omni-Bot `CurrentDifficulty` (`0..=6`, `-1` = per-bot random/profile) one-to-one onto
/// ETGold's full 7-tier [`BotDifficulty`] (`0..=6`). Returns `None` for negative values (`-1`).
#[must_use]
pub const fn omnibot_difficulty_to_native(raw: i32) -> Option<BotDifficulty> {
    if raw < 0 {
        return None;
    }
    Some(BotDifficulty::from_i32(raw))
}

/// Parse an Omni-Bot `bot addbot` class token.
///
/// Supports class names/abbreviations (`soldier`, `medic`, `engineer`, `fieldops`, `covertops`),
/// plus Omni-Bot's 1-based numeric class IDs (`1` = Soldier, `2` = Medic, `3` = Engineer,
/// `4` = FieldOps, `5` = CovertOps, with `0` accepted as Soldier).
#[must_use]
pub fn parse_omnibot_class_token(token: &str) -> Option<BotClass> {
    match token.trim() {
        "1" => Some(BotClass::Soldier),
        "2" => Some(BotClass::Medic),
        "3" => Some(BotClass::Engineer),
        "4" => Some(BotClass::FieldOps),
        "5" => Some(BotClass::CovertOps),
        other => BotClass::parse(other),
    }
}

/// Convert a [`BotClass`] to Omni-Bot's 1-based numeric class ID (`1..=5`) for forwarding
/// `addbot` to Classic `qagame` (`bot addbot`).
#[inline]
#[must_use]
pub const fn bot_class_to_omnibot_id(class: BotClass) -> u8 {
    match class {
        BotClass::Soldier => 1,
        BotClass::Medic => 2,
        BotClass::Engineer => 3,
        BotClass::FieldOps => 4,
        BotClass::CovertOps => 5,
    }
}

/// Parse an Omni-Bot `omni-bot.cfg` INI text into [`OmniBotFileConfig`].
///
/// Tolerates `;`, `#`, and `//` comments, Windows CRLF line endings, case-insensitive section
/// and key names, and unknown sections/keys.
#[must_use]
pub fn parse_omnibot_cfg(text: &str) -> OmniBotFileConfig {
    let mut cfg = OmniBotFileConfig::default();
    let mut section = String::new();

    for raw_line in text.lines() {
        let line = strip_ini_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_ascii_lowercase();
            continue;
        }
        let Some((raw_key, raw_val)) = line.split_once('=') else {
            continue;
        };
        let key = raw_key.trim().to_ascii_lowercase();
        let val = raw_val.trim().trim_matches('"').trim();
        if val.is_empty() {
            continue;
        }
        match section.as_str() {
            "servermanager" => match key.as_str() {
                "minbots" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.min_bots = Some(n);
                    }
                }
                "maxbots" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.max_bots = Some(n);
                    }
                }
                "maxbotsperteam" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.max_bots_per_team = Some(n);
                    }
                }
                "minbotsperteam" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.min_bots_per_team = Some(n);
                    }
                }
                "balanceteams" => {
                    if let Some(b) = parse_ini_bool(val) {
                        cfg.balance_teams = Some(b);
                    }
                }
                "teambalancemode" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.team_balance_mode = Some(n);
                    }
                }
                "sleepbots" => {
                    if let Some(b) = parse_ini_bool(val) {
                        cfg.sleep_bots = Some(b);
                    }
                }
                "countspectators" => {
                    if let Some(b) = parse_ini_bool(val) {
                        cfg.count_spectators = Some(b);
                    }
                }
                "saveconfigimprovements" => {
                    if let Some(b) = parse_ini_bool(val) {
                        cfg.save_config_improvements = Some(b);
                    }
                }
                "initialdelaytime" => {
                    if let Ok(secs) = val.parse::<f32>()
                        && secs.is_finite()
                        && secs >= 0.0
                    {
                        cfg.initial_delay_time_ms =
                            Some((secs * 1_000.0).round().clamp(0.0, 600_000.0) as u32);
                    }
                }
                "botprefix" => cfg.bot_prefix = Some(val.to_owned()),
                "axisbotprefix" => cfg.axis_bot_prefix = Some(val.to_owned()),
                "alliesbotprefix" => cfg.allies_bot_prefix = Some(val.to_owned()),
                _ => {}
            },
            "difficulty" => match key.as_str() {
                "currentdifficulty" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.current_difficulty = Some(n);
                    }
                }
                "adjustaim" => {
                    if let Some(b) = parse_ini_bool(val) {
                        cfg.adjust_aim = Some(b);
                    }
                }
                "defaultdifficulty" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.default_difficulty = Some(n);
                    }
                }
                "difficultyrangemin" | "mindifficulty" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.difficulty_range_min = Some(n);
                    }
                }
                "difficultyrangemax" | "maxdifficulty" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.difficulty_range_max = Some(n);
                    }
                }
                _ => {}
            },
            "combatmovement" => match key.as_str() {
                "moveskill" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.combat_movement.moveskill = Some(n);
                    }
                }
                "combatmovement" | "enabled" => {
                    if let Some(b) = parse_ini_bool(val) {
                        cfg.combat_movement.enabled = Some(b);
                    }
                }
                "crouchdodge" => {
                    if let Some(b) = parse_ini_bool(val) {
                        cfg.combat_movement.crouch_dodge = Some(b);
                    }
                }
                "jumpdodge" | "sprintjump" => {
                    if let Some(b) = parse_ini_bool(val) {
                        cfg.combat_movement.jump_dodge = Some(b);
                    }
                }
                _ => {}
            },
            "heavyweapons" => match key.as_str() {
                "minplayersforheavy" | "minplayers" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.heavy_weapons.min_players_for_heavy = Some(n);
                    }
                }
                "maxpanzers" | "maxpanzer" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.heavy_weapons.max_panzers = Some(n);
                    }
                }
                "maxmortars" | "maxmortar" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.heavy_weapons.max_mortars = Some(n);
                    }
                }
                "maxflamers" | "maxflamer" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.heavy_weapons.max_flamers = Some(n);
                    }
                }
                "maxmg42s" | "maxmg42" | "maxmobilemg42s" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.heavy_weapons.max_mg42s = Some(n);
                    }
                }
                "maxriflenades" | "maxriflegrenades" | "maxriflegrenade" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.heavy_weapons.max_riflegrenades = Some(n);
                    }
                }
                "maxsnipers" | "maxsniper" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.heavy_weapons.max_snipers = Some(n);
                    }
                }
                "maxlandmines" | "maxmines" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.heavy_weapons.max_landmines = Some(n);
                    }
                }
                "heavyweaponpercent" | "maxheavypercent" | "heavyweaponpercentage" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.heavy_weapons.heavy_weapon_percent = Some(n);
                    }
                }
                _ => {}
            },
            "xp" => match key.as_str() {
                "reset" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.xp.reset = Some(n);
                    }
                }
                "max" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.xp.max = Some(n);
                    }
                }
                "persist" | "savexp" => {
                    if let Some(b) = parse_ini_bool(val) {
                        cfg.xp.persist = Some(b);
                    }
                }
                "startxp" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.xp.start_xp = Some(n);
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    cfg
}

/// Resolve and load `omni-bot.cfg` from `omnibot_path` and standard ET:Legacy search paths.
///
/// Search order mirrors ET:Legacy's path precedence:
/// 1. Explicit `omnibot_path` (if non-empty): absolute, or relative to `fs_homepath`,
///    `fs_basepath`, `fs_homepath/<fs_game>`, `fs_basepath/<fs_game>`, and current directory.
/// 2. Standard mod fallbacks under `<fs_homepath>/<fs_game>/omni-bot`,
///    `<fs_basepath>/<fs_game>/omni-bot`, `<fs_homepath>/etmain/omni-bot`, and
///    `<fs_basepath>/etmain/omni-bot`.
///
/// For each root directory candidate, checks `et/user/omni-bot.cfg` first, then `omni-bot.cfg`.
#[must_use]
pub fn load_omnibot_cfg(
    omnibot_path: Option<&str>,
    fs_basepath: &Path,
    fs_homepath: &Path,
    fs_game: &str,
) -> Option<(PathBuf, OmniBotFileConfig)> {
    let candidates = omnibot_cfg_candidates(omnibot_path, fs_basepath, fs_homepath, fs_game);
    for path in candidates {
        if path.is_file()
            && let Ok(bytes) = fs::read(&path)
        {
            let text = etgold_vfs::decode_et_text(&bytes);
            return Some((path, parse_omnibot_cfg(&text)));
        }
    }
    None
}

/// Build the ordered list of candidate filesystem paths for `omni-bot.cfg`.
#[must_use]
pub fn omnibot_cfg_candidates(
    omnibot_path: Option<&str>,
    fs_basepath: &Path,
    fs_homepath: &Path,
    fs_game: &str,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push_dir = |dir: PathBuf| {
        if !dir.as_os_str().is_empty() && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    };

    let mod_dir = fs_game.trim();
    if let Some(raw) = omnibot_path.map(str::trim).filter(|s| !s.is_empty()) {
        let p = Path::new(raw);
        if p.is_absolute() {
            push_dir(p.to_path_buf());
        } else {
            let stripped = p.strip_prefix(".").unwrap_or(p);
            if !fs_homepath.as_os_str().is_empty() {
                push_dir(fs_homepath.join(stripped));
                if !mod_dir.is_empty() {
                    push_dir(fs_homepath.join(mod_dir).join(stripped));
                }
            }
            if !fs_basepath.as_os_str().is_empty() {
                push_dir(fs_basepath.join(stripped));
                if !mod_dir.is_empty() {
                    push_dir(fs_basepath.join(mod_dir).join(stripped));
                }
            }
            push_dir(p.to_path_buf());
        }
    }

    if !mod_dir.is_empty() {
        if !fs_homepath.as_os_str().is_empty() {
            push_dir(fs_homepath.join(mod_dir).join("omni-bot"));
        }
        if !fs_basepath.as_os_str().is_empty() {
            push_dir(fs_basepath.join(mod_dir).join("omni-bot"));
        }
    }
    if !fs_homepath.as_os_str().is_empty() {
        push_dir(fs_homepath.join("etmain").join("omni-bot"));
    }
    if !fs_basepath.as_os_str().is_empty() {
        push_dir(fs_basepath.join("etmain").join("omni-bot"));
    }

    let mut files = Vec::with_capacity(dirs.len() * 2);
    for dir in dirs {
        if dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("omni-bot.cfg"))
        {
            files.push(dir);
        } else {
            files.push(dir.join("et").join("user").join("omni-bot.cfg"));
            files.push(dir.join("omni-bot.cfg"));
        }
    }
    files
}

/// Convert Omni-Bot `MaxBotsPerTeam` into a total-server `max_bots` cap (`Some(2 * n)` clamped to
/// [`MAX_BOT_SLOTS`]), or `None` when unlimited (`<= 0`).
#[inline]
#[must_use]
pub fn omnibot_max_bots_per_team_cap(max_per_team: i32) -> Option<usize> {
    if max_per_team <= 0 {
        return None;
    }
    Some((max_per_team as usize).saturating_mul(2).min(MAX_BOT_SLOTS))
}

fn strip_ini_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_quotes = false;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => in_quotes = !in_quotes,
            b';' | b'#' if !in_quotes => return &line[..i],
            b'/' if !in_quotes && i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                return &line[..i];
            }
            _ => {}
        }
        i += 1;
    }
    line
}

fn parse_ini_bool(val: &str) -> Option<bool> {
    if let Ok(n) = val.parse::<i32>() {
        return Some(n != 0);
    }
    match val.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" => Some(true),
        "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_etlegacy_omnibot_cfg() {
        let cfg_text = r#"
[ServerManager]
MinBots = -1
MaxBots = 6
MaxBotsPerTeam = -1
MinBotsPerTeam = 1
BalanceTeams = 1
TeamBalanceMode = 2
SleepBots = 0 // stay awake
CountSpectators = 0
SaveConfigImprovements = 1
InitialDelayTime = 1.5
BotPrefix = "^7[BOT]"
AxisBotPrefix = "^1[AX]"
AlliesBotPrefix = "^4[AL]"

[Difficulty]
CurrentDifficulty = 2
AdjustAim = 1
DefaultDifficulty = 3
DifficultyRangeMin = 1
DifficultyRangeMax = 5

[CombatMovement]
Moveskill = 4
CombatMovement = 1
CrouchDodge = 1
JumpDodge = 1

[HeavyWeapons]
MinPlayersForHeavy = 6
MaxPanzers = 1
MaxMortars = 1
MaxFlamers = 0
MaxMg42s = 2
MaxRifleNades = 2
MaxSnipers = 1
MaxLandmines = 10
HeavyWeaponPercent = 20

[XP]
Reset = -1
Max = 10000
Persist = 1
StartXP = 150
"#;
        let parsed = parse_omnibot_cfg(cfg_text);
        assert_eq!(parsed.min_bots, Some(-1));
        assert_eq!(parsed.max_bots, Some(6));
        assert_eq!(parsed.max_bots_per_team, Some(-1));
        assert_eq!(parsed.min_bots_per_team, Some(1));
        assert_eq!(parsed.balance_teams, Some(true));
        assert_eq!(parsed.team_balance_mode, Some(2));
        assert_eq!(parsed.sleep_bots, Some(false));
        assert_eq!(parsed.count_spectators, Some(false));
        assert_eq!(parsed.save_config_improvements, Some(true));
        assert_eq!(parsed.initial_delay_time_ms, Some(1_500));
        assert_eq!(parsed.bot_prefix.as_deref(), Some("^7[BOT]"));
        assert_eq!(parsed.axis_bot_prefix.as_deref(), Some("^1[AX]"));
        assert_eq!(parsed.allies_bot_prefix.as_deref(), Some("^4[AL]"));

        assert_eq!(parsed.current_difficulty, Some(2));
        assert_eq!(parsed.adjust_aim, Some(true));
        assert_eq!(parsed.default_difficulty, Some(3));
        assert_eq!(parsed.difficulty_range_min, Some(1));
        assert_eq!(parsed.difficulty_range_max, Some(5));

        assert_eq!(parsed.combat_movement.moveskill, Some(4));
        assert_eq!(parsed.combat_movement.enabled, Some(true));
        assert_eq!(parsed.combat_movement.crouch_dodge, Some(true));
        assert_eq!(parsed.combat_movement.jump_dodge, Some(true));
        assert_eq!(
            parsed.combat_movement.resolved_move_skill(),
            Some(BotMoveSkill::Evasive)
        );

        assert_eq!(parsed.heavy_weapons.min_players_for_heavy, Some(6));
        assert_eq!(parsed.heavy_weapons.max_panzers, Some(1));
        assert_eq!(parsed.heavy_weapons.max_mortars, Some(1));
        assert_eq!(parsed.heavy_weapons.max_flamers, Some(0));
        assert_eq!(parsed.heavy_weapons.max_mg42s, Some(2));
        assert_eq!(parsed.heavy_weapons.max_riflegrenades, Some(2));
        assert_eq!(parsed.heavy_weapons.max_snipers, Some(1));
        assert_eq!(parsed.heavy_weapons.max_landmines, Some(10));
        assert_eq!(parsed.heavy_weapons.heavy_weapon_percent, Some(20));

        assert_eq!(parsed.xp.reset, Some(-1));
        assert_eq!(parsed.xp.max, Some(10_000));
        assert_eq!(parsed.xp.persist, Some(true));
        assert_eq!(parsed.xp.start_xp, Some(150));
    }

    #[test]
    fn maps_omnibot_difficulty_and_classes() {
        assert_eq!(omnibot_difficulty_to_native(-1), None);
        assert_eq!(omnibot_difficulty_to_native(0), Some(BotDifficulty::Novice));
        assert_eq!(omnibot_difficulty_to_native(1), Some(BotDifficulty::Easy));
        assert_eq!(omnibot_difficulty_to_native(2), Some(BotDifficulty::Normal));
        assert_eq!(omnibot_difficulty_to_native(3), Some(BotDifficulty::Hard));
        assert_eq!(omnibot_difficulty_to_native(4), Some(BotDifficulty::Expert));
        assert_eq!(omnibot_difficulty_to_native(5), Some(BotDifficulty::Master));
        assert_eq!(omnibot_difficulty_to_native(6), Some(BotDifficulty::Insane));

        assert_eq!(parse_omnibot_class_token("1"), Some(BotClass::Soldier));
        assert_eq!(parse_omnibot_class_token("2"), Some(BotClass::Medic));
        assert_eq!(parse_omnibot_class_token("3"), Some(BotClass::Engineer));
        assert_eq!(parse_omnibot_class_token("4"), Some(BotClass::FieldOps));
        assert_eq!(parse_omnibot_class_token("5"), Some(BotClass::CovertOps));
        assert_eq!(parse_omnibot_class_token("medic"), Some(BotClass::Medic));
        assert_eq!(parse_omnibot_class_token("eng"), Some(BotClass::Engineer));
        assert_eq!(bot_class_to_omnibot_id(BotClass::Engineer), 3);
    }

    #[test]
    fn resolves_relative_omnibot_path_under_basepath() {
        let base = Path::new("/legacy/server");
        let home = Path::new("/legacy/homepath");
        let candidates = omnibot_cfg_candidates(Some("./legacy/omni-bot"), base, home, "legacy");
        assert!(candidates.contains(&PathBuf::from(
            "/legacy/server/legacy/omni-bot/et/user/omni-bot.cfg"
        )));
        assert!(candidates.contains(&PathBuf::from(
            "/legacy/homepath/legacy/omni-bot/et/user/omni-bot.cfg"
        )));
    }

    #[test]
    fn bot_engine_parses_and_arbitrates_classic_and_native_modes() {
        assert_eq!(BotEngine::default(), BotEngine::Auto);
        assert_eq!(BotEngine::parse("auto"), BotEngine::Auto);
        assert_eq!(BotEngine::parse("NATIVE"), BotEngine::Native);
        assert_eq!(BotEngine::parse("  omnibot "), BotEngine::Omnibot);
        assert_eq!(BotEngine::parse("omni-bot"), BotEngine::Omnibot);
        assert_eq!(BotEngine::parse("unknown"), BotEngine::Auto);

        assert_eq!(BotEngine::Auto.as_str(), "auto");
        assert_eq!(BotEngine::Native.as_str(), "native");
        assert_eq!(BotEngine::Omnibot.as_str(), "omnibot");

        assert!(!BotEngine::Auto.uses_native_runtime(EtGoldServerMode::Classic));
        assert!(BotEngine::Auto.uses_native_runtime(EtGoldServerMode::Native));
        assert!(BotEngine::Native.uses_native_runtime(EtGoldServerMode::Classic));
        assert!(BotEngine::Native.uses_native_runtime(EtGoldServerMode::Native));
        assert!(!BotEngine::Omnibot.uses_native_runtime(EtGoldServerMode::Classic));
        assert!(BotEngine::Omnibot.uses_native_runtime(EtGoldServerMode::Native));
    }
}
