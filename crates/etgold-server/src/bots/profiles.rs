//! Custom bot rosters & profiles (`BotProfile`, `BotProfileRoster`) loadable from native
//! `bots.toml` or Omni-Bot `et_botnames_ext.gm` scripts.
//!
//! Pure Rust (Bevy-free) with zero external parser dependencies and hard allocation bounds so
//! untrusted server/community config files can never panic or OOM.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use etgold_physics::bg_classes::{
    WP_BAZOOKA, WP_CARBINE, WP_COLT, WP_FG42, WP_FLAMETHROWER, WP_GARAND, WP_GPG40, WP_K43,
    WP_KAR98, WP_LUGER, WP_M7, WP_MOBILE_BROWNING, WP_MOBILE_MG42, WP_MORTAR, WP_MORTAR2, WP_MP34,
    WP_MP40, WP_PANZERFAUST, WP_SILENCED_COLT, WP_SILENCER, WP_STEN, WP_THOMPSON,
};

use super::lifecycle::{BotClass, sanitize_bot_name};
use super::locomotion::{BotDifficulty, BotDifficultyMode, BotMoveSkill};
use super::omnibot_compat::omnibot_cfg_candidates;
use super::path::BotTeam;

/// Hard upper bound on bot profiles loaded from a single file (guards against untrusted OOM).
pub const MAX_BOT_PROFILES: usize = 512;

/// Default chat frequency (`0.0..=1.0`) when omitted from a bot profile.
pub const DEFAULT_CHAT_FREQUENCY: f32 = 0.35;

/// Default vsay/voice-macro frequency (`0.0..=1.0`) when omitted from a bot profile.
pub const DEFAULT_VOICE_FREQUENCY: f32 = 0.50;

/// Per-bot identity, skill range, class/weapon preference, color tag, and chat/voice cadence.
#[derive(Debug, Clone, PartialEq)]
pub struct BotProfile {
    /// Sanitized base display name.
    pub name: String,
    /// Optional ET color prefix/tag (e.g. `"^1"`, `"^3[ETG]^7"`).
    pub color_tag: Option<String>,
    /// Optional team affinity (`Axis` or `Allies`; `None` = either team).
    pub team: Option<BotTeam>,
    /// Optional lower bound for per-bot difficulty when server `bot_difficulty = -1`.
    pub skill_min: Option<BotDifficulty>,
    /// Optional upper bound for per-bot difficulty when server `bot_difficulty = -1`.
    pub skill_max: Option<BotDifficulty>,
    /// Optional per-bot override for independent `bot_moveskill` (`0..=4`).
    pub move_skill: Option<BotMoveSkill>,
    /// Optional preferred W:ET class (honored by `ClassManager` when within caps).
    pub preferred_class: Option<BotClass>,
    /// Optional preferred weapon token (e.g. `"panzerfaust"`, `"k43"`, `"mp40"`).
    pub preferred_weapon: Option<String>,
    /// Normalized text chat frequency (`0.0` = silent, `1.0` = talkative).
    pub chat_frequency: f32,
    /// Normalized voice macro (`vsay_team`) frequency (`0.0` = silent, `1.0` = frequent).
    pub voice_frequency: f32,
}

impl BotProfile {
    /// Construct a default profile for `name`.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: sanitize_bot_name(&name.into()),
            color_tag: None,
            team: None,
            skill_min: None,
            skill_max: None,
            move_skill: None,
            preferred_class: None,
            preferred_weapon: None,
            chat_frequency: DEFAULT_CHAT_FREQUENCY,
            voice_frequency: DEFAULT_VOICE_FREQUENCY,
        }
    }

    /// Return this profile's normalized `(min, max)` skill range, if any skill bound is set.
    #[must_use]
    pub const fn skill_range(&self) -> Option<(BotDifficulty, BotDifficulty)> {
        match (self.skill_min, self.skill_max) {
            (Some(lo), Some(hi)) => {
                if lo.as_i32() <= hi.as_i32() {
                    Some((lo, hi))
                } else {
                    Some((hi, lo))
                }
            }
            (Some(only), None) | (None, Some(only)) => Some((only, only)),
            (None, None) => None,
        }
    }

    /// Resolve a concrete [`BotDifficulty`] for this profile under `server_mode` using
    /// deterministic `seed`.
    #[must_use]
    pub const fn resolve_difficulty(
        &self,
        server_mode: BotDifficultyMode,
        seed: u64,
    ) -> BotDifficulty {
        server_mode.resolve_for_bot(seed, self.skill_range())
    }

    /// Resolve this bot's [`BotMoveSkill`], falling back to `server_default` when unspecified.
    #[inline]
    #[must_use]
    pub const fn resolve_move_skill(&self, server_default: BotMoveSkill) -> BotMoveSkill {
        match self.move_skill {
            Some(ms) => ms,
            None => server_default,
        }
    }

    /// Resolve `preferred_weapon` into a canonical ETGold/ET:Legacy weapon ID for `team`.
    #[must_use]
    pub fn preferred_weapon_id(&self, team: BotTeam) -> Option<u8> {
        self.preferred_weapon
            .as_deref()
            .and_then(|w| canonical_weapon_name_to_et_id(w, team))
    }

    /// Format the bot's display name applying an optional team/roster prefix and `color_tag`,
    /// sanitized safely for Protocol 84 `InfoString`s.
    #[must_use]
    pub fn formatted_name(&self, roster_prefix: Option<&str>) -> String {
        let mut combined = String::new();
        if let Some(prefix) = roster_prefix.map(sanitize_bot_name)
            && !prefix.is_empty()
            && !self.name.starts_with(&prefix)
        {
            combined.push_str(&prefix);
        }
        if let Some(tag) = self.color_tag.as_deref().map(sanitize_bot_name)
            && !tag.is_empty()
            && !self.name.starts_with(&tag)
            && !combined.ends_with(&tag)
        {
            combined.push_str(&tag);
        }
        combined.push_str(&self.name);
        sanitize_bot_name(&combined)
    }
}

/// Collection of custom [`BotProfile`]s and optional team prefixes loaded from `bots.toml` or
/// `et_botnames_ext.gm`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BotProfileRoster {
    pub profiles: Vec<BotProfile>,
    pub bot_prefix: Option<String>,
    pub axis_prefix: Option<String>,
    pub allies_prefix: Option<String>,
}

impl BotProfileRoster {
    /// Create an empty roster.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Return the configured prefix for `team` (team-specific prefix overrides generic
    /// `bot_prefix`).
    #[must_use]
    pub fn prefix_for_team(&self, team: BotTeam) -> Option<&str> {
        match team {
            BotTeam::Axis => self.axis_prefix.as_deref().or(self.bot_prefix.as_deref()),
            BotTeam::Allies => self.allies_prefix.as_deref().or(self.bot_prefix.as_deref()),
            BotTeam::Spectator => self.bot_prefix.as_deref(),
        }
    }

    /// Pick the next unused [`BotProfile`] compatible with `team`, avoiding names in `in_use`.
    #[must_use]
    pub fn pick_profile(
        &self,
        team: BotTeam,
        in_use: &HashSet<String>,
        cursor: &mut usize,
    ) -> Option<&BotProfile> {
        let len = self.profiles.len();
        if len == 0 {
            return None;
        }
        // Prefer team-matched profiles first, then neutral profiles.
        for require_exact_team in [true, false] {
            for attempt in 0..len {
                let idx = (*cursor + attempt) % len;
                let prof = &self.profiles[idx];
                let team_ok = if require_exact_team {
                    prof.team == Some(team)
                } else {
                    prof.team.is_none_or(|t| t == team)
                };
                if !team_ok {
                    continue;
                }
                let display = prof.formatted_name(self.prefix_for_team(team));
                if !prof.name.is_empty()
                    && !in_use.contains(&prof.name)
                    && !in_use.contains(&display)
                {
                    *cursor = (idx + 1) % len;
                    return Some(prof);
                }
            }
        }
        None
    }

    /// Parse native `bots.toml` text into a [`BotProfileRoster`].
    ///
    /// Supports top-level `bot_prefix`/`axis_prefix`/`allies_prefix` keys and `[[bot]]` /
    /// `[[bots]]` / `[[profile]]` array-of-table entries. Unknown keys are ignored safely.
    pub fn parse_bots_toml(text: &str) -> Result<Self, String> {
        let mut roster = Self::default();
        let mut current: Option<BotProfile> = None;

        let flush_current = |cur: &mut Option<BotProfile>, roster: &mut Self| {
            if let Some(prof) = cur.take()
                && !prof.name.is_empty()
                && roster.profiles.len() < MAX_BOT_PROFILES
            {
                roster.profiles.push(prof);
            }
        };

        for (line_idx, raw_line) in text.lines().enumerate() {
            let line = strip_toml_comment(raw_line).trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with("[[") && line.ends_with("]]") {
                let header = line[2..line.len() - 2].trim().to_ascii_lowercase();
                if matches!(header.as_str(), "bot" | "bots" | "profile" | "profiles") {
                    flush_current(&mut current, &mut roster);
                    current = Some(BotProfile::new(""));
                    continue;
                }
                return Err(format!(
                    "bots.toml line {}: unsupported table header '[[{header}]]'",
                    line_idx + 1
                ));
            }
            if line.starts_with('[') && line.ends_with(']') {
                flush_current(&mut current, &mut roster);
                continue;
            }
            let Some((raw_key, raw_val)) = line.split_once('=') else {
                continue;
            };
            let key = raw_key.trim().to_ascii_lowercase();
            let val_raw = raw_val.trim();

            if let Some(prof) = current.as_mut() {
                match key.as_str() {
                    "name" => {
                        prof.name = sanitize_bot_name(&unquote_value(val_raw));
                    }
                    "color_tag" | "color" | "tag" => {
                        let tag = sanitize_bot_name(&unquote_value(val_raw));
                        prof.color_tag = (!tag.is_empty()).then_some(tag);
                    }
                    "team" => {
                        prof.team = match BotTeam::parse(&unquote_value(val_raw)) {
                            Some(BotTeam::Axis) => Some(BotTeam::Axis),
                            Some(BotTeam::Allies) => Some(BotTeam::Allies),
                            _ => None,
                        };
                    }
                    "skill" | "difficulty" => {
                        if let Ok(n) = val_raw.parse::<i32>() {
                            let d = BotDifficulty::from_i32(n);
                            prof.skill_min = Some(d);
                            prof.skill_max = Some(d);
                        }
                    }
                    "skill_min" | "min_skill" | "difficulty_min" => {
                        if let Ok(n) = val_raw.parse::<i32>() {
                            prof.skill_min = Some(BotDifficulty::from_i32(n));
                        }
                    }
                    "skill_max" | "max_skill" | "difficulty_max" => {
                        if let Ok(n) = val_raw.parse::<i32>() {
                            prof.skill_max = Some(BotDifficulty::from_i32(n));
                        }
                    }
                    "move_skill" | "moveskill" => {
                        if let Ok(n) = val_raw.parse::<i32>() {
                            prof.move_skill = Some(BotMoveSkill::from_i32(n));
                        }
                    }
                    "preferred_class" | "class" => {
                        prof.preferred_class = parse_profile_class(&unquote_value(val_raw));
                    }
                    "preferred_weapon" | "weapon" => {
                        let w = unquote_value(val_raw).trim().to_owned();
                        prof.preferred_weapon = (!w.is_empty()).then_some(w);
                    }
                    "chat_frequency" | "chat_freq" | "chat" => {
                        if let Ok(f) = val_raw.parse::<f32>()
                            && f.is_finite()
                        {
                            prof.chat_frequency = f.clamp(0.0, 1.0);
                        }
                    }
                    "voice_frequency" | "voice_freq" | "voice" => {
                        if let Ok(f) = val_raw.parse::<f32>()
                            && f.is_finite()
                        {
                            prof.voice_frequency = f.clamp(0.0, 1.0);
                        }
                    }
                    _ => {}
                }
            } else {
                let s = sanitize_bot_name(&unquote_value(val_raw));
                let opt = (!s.is_empty()).then_some(s);
                match key.as_str() {
                    "bot_prefix" | "prefix" => roster.bot_prefix = opt,
                    "axis_prefix" | "axis_bot_prefix" => roster.axis_prefix = opt,
                    "allies_prefix" | "allies_bot_prefix" => roster.allies_prefix = opt,
                    _ => {}
                }
            }
        }
        flush_current(&mut current, &mut roster);
        Ok(roster)
    }

    /// Parse Omni-Bot `et_botnames_ext.gm`-style GameMonkey bot name & profile tables into a
    /// [`BotProfileRoster`].
    ///
    /// Supports `BotPrefix`, `AxisBotPrefix`, `AlliesBotPrefix`, `"Name" = { class=CLASS.X,
    /// weapon=WEAPON.Y }`, `AxisBots["Name"] = { ... }`, `AlliesBots["Name"] = { ... }`, and
    /// plain string arrays (`ExtraBotNames = { "Alpha", "Bravo" }`). Never panics on comments or
    /// arbitrary GameMonkey code.
    #[must_use]
    pub fn parse_omnibot_botnames_gm(text: &str) -> Self {
        let stripped = strip_gm_comments(text);
        let mut roster = Self::default();
        let mut active_table_team: Option<BotTeam> = None;
        let mut in_plain_list = false;
        let mut brace_depth: i32 = 0;

        for raw_line in stripped.lines() {
            let line = raw_line.trim();
            if line.is_empty() {
                continue;
            }
            let lower = line.to_ascii_lowercase();

            // Detect top-level prefix assignments (`global BotPrefix = "^o[BOT]^7";`).
            if let Some(val) = extract_gm_string_assignment(line, "botprefix") {
                roster.bot_prefix = (!val.is_empty()).then_some(val);
            } else if let Some(val) = extract_gm_string_assignment(line, "axisbotprefix") {
                roster.axis_prefix = (!val.is_empty()).then_some(val);
            } else if let Some(val) = extract_gm_string_assignment(line, "alliesbotprefix") {
                roster.allies_prefix = (!val.is_empty()).then_some(val);
            }

            // Track table scope for `_AxisBots` / `_AlliesBots` / `ExtraBotNames`.
            if brace_depth == 0 {
                if lower.contains("axisbots") && !line.contains('[') {
                    active_table_team = Some(BotTeam::Axis);
                    in_plain_list = false;
                } else if lower.contains("alliesbots") && !line.contains('[') {
                    active_table_team = Some(BotTeam::Allies);
                    in_plain_list = false;
                } else if lower.contains("extrabotnames") {
                    active_table_team = None;
                    in_plain_list = true;
                } else if lower.contains("_botnames") || lower.contains("botnames") {
                    active_table_team = None;
                    in_plain_list = false;
                }
            }

            // Form 1: `AxisBots["Hans"] = { class=CLASS.ENGINEER, weapon=WEAPON.KAR98 };`
            if let Some((team, name, body)) = parse_gm_indexed_entry(line) {
                push_gm_profile(&mut roster, name, Some(team), body);
            }
            // Form 2: `"Walter" = { class=CLASS.SOLDIER, weapon=WEAPON.PANZERFAUST },`
            else if let Some((name, body)) = parse_gm_quoted_table_entry(line) {
                push_gm_profile(&mut roster, name, active_table_team, body);
            }
            // Form 3: plain quoted names inside `ExtraBotNames = { "BotA", "BotB" };`
            else if in_plain_list || (brace_depth > 0 && !line.contains('=')) {
                for raw_name in extract_quoted_strings(line) {
                    let clean = sanitize_bot_name(&raw_name);
                    if !clean.is_empty() && roster.profiles.len() < MAX_BOT_PROFILES {
                        let mut prof = BotProfile::new(clean);
                        prof.team = active_table_team;
                        roster.profiles.push(prof);
                    }
                }
            }

            brace_depth += count_unquoted_char(line, '{') as i32;
            brace_depth -= count_unquoted_char(line, '}') as i32;
            if brace_depth <= 0 {
                brace_depth = 0;
                if line.contains('}') {
                    active_table_team = None;
                    in_plain_list = false;
                }
            }
        }

        roster
    }
}

/// Resolve and load a custom [`BotProfileRoster`] from `bots.toml` (preferred) or Omni-Bot's
/// `et_botnames_ext.gm` across server search paths.
#[must_use]
pub fn load_bot_profiles(
    omnibot_path: Option<&str>,
    fs_basepath: &Path,
    fs_homepath: &Path,
    fs_game: &str,
) -> Option<(PathBuf, BotProfileRoster)> {
    let mod_dir = fs_game.trim();
    let mut toml_candidates = Vec::new();
    for root in [fs_homepath, fs_basepath] {
        if root.as_os_str().is_empty() {
            continue;
        }
        if !mod_dir.is_empty() {
            toml_candidates.push(root.join(mod_dir).join("bots.toml"));
        }
        toml_candidates.push(root.join("etmain").join("bots.toml"));
    }
    for path in toml_candidates {
        if path.is_file()
            && let Ok(bytes) = fs::read(&path)
        {
            let text = etgold_vfs::decode_et_text(&bytes);
            if let Ok(roster) = BotProfileRoster::parse_bots_toml(&text)
                && !roster.profiles.is_empty()
            {
                return Some((path, roster));
            }
        }
    }

    // Fallback: look for `et_botnames_ext.gm` alongside `omni-bot.cfg` search roots.
    for cfg_path in omnibot_cfg_candidates(omnibot_path, fs_basepath, fs_homepath, fs_game) {
        if let Some(parent) = cfg_path.parent() {
            for gm_path in [
                parent.join("et_botnames_ext.gm"),
                parent
                    .parent()
                    .map(|p| p.join("scripts").join("et_botnames_ext.gm"))
                    .unwrap_or_default(),
            ] {
                if !gm_path.as_os_str().is_empty()
                    && gm_path.is_file()
                    && let Ok(bytes) = fs::read(&gm_path)
                {
                    let text = etgold_vfs::decode_et_text(&bytes);
                    let roster = BotProfileRoster::parse_omnibot_botnames_gm(&text);
                    if !roster.profiles.is_empty() {
                        return Some((gm_path, roster));
                    }
                }
            }
        }
    }
    None
}

/// Map a profile or Omni-Bot weapon token (e.g. `"panzerfaust"`, `"WEAPON.MOBILE_MG42"`, `"k43"`,
/// `"kar98"`, `"mp40"`) to its canonical ETGold/ET:Legacy weapon ID (`WP_*`) for `team`.
#[must_use]
pub fn canonical_weapon_name_to_et_id(raw: &str, team: BotTeam) -> Option<u8> {
    let trimmed = raw.trim().to_ascii_lowercase();
    let token = trimmed.strip_prefix("weapon.").unwrap_or(&trimmed);
    let is_axis = team == BotTeam::Axis;
    let wp = match token {
        "mp40" => WP_MP40,
        "thompson" => WP_THOMPSON,
        "smg" => {
            if is_axis {
                WP_MP40
            } else {
                WP_THOMPSON
            }
        }
        "panzerfaust" | "panzer" => WP_PANZERFAUST,
        "bazooka" => WP_BAZOOKA,
        "rocket" => {
            if is_axis {
                WP_PANZERFAUST
            } else {
                WP_BAZOOKA
            }
        }
        "mobile_mg42" | "mg42" => WP_MOBILE_MG42,
        "mobile_browning" | "browning" => WP_MOBILE_BROWNING,
        "flamethrower" | "flamer" => WP_FLAMETHROWER,
        "mortar" => WP_MORTAR,
        "mortar2" => WP_MORTAR2,
        "kar98" | "k98" => WP_KAR98,
        "carbine" | "m1_garand_eng" => WP_CARBINE,
        "gpg40" => WP_GPG40,
        "m7" => WP_M7,
        "riflegrenade" | "riflenade" => {
            if is_axis {
                WP_GPG40
            } else {
                WP_M7
            }
        }
        "k43" | "k43_scope" => WP_K43,
        "garand" | "garand_scope" => WP_GARAND,
        "sniper" => {
            if is_axis {
                WP_K43
            } else {
                WP_GARAND
            }
        }
        "sten" => WP_STEN,
        "mp34" => WP_MP34,
        "fg42" | "fg42_scope" => WP_FG42,
        "luger" => WP_LUGER,
        "colt" => WP_COLT,
        "silencer" | "silenced_luger" => WP_SILENCER,
        "silenced_colt" => WP_SILENCED_COLT,
        _ => return None,
    };
    Some(wp as u8)
}

fn parse_profile_class(raw: &str) -> Option<BotClass> {
    let trimmed = raw.trim().to_ascii_lowercase();
    let token = trimmed.strip_prefix("class.").unwrap_or(&trimmed);
    BotClass::parse(token)
}

fn push_gm_profile(roster: &mut BotProfileRoster, name: &str, team: Option<BotTeam>, body: &str) {
    if roster.profiles.len() >= MAX_BOT_PROFILES {
        return;
    }
    let clean_name = sanitize_bot_name(name);
    if clean_name.is_empty() {
        return;
    }
    let mut prof = BotProfile::new(clean_name);
    prof.team = team;
    // Extract ET color prefix if the name begins with `^<char>` so color tags are tracked cleanly.
    if prof.name.starts_with('^') && prof.name.len() >= 2 {
        prof.color_tag = Some(prof.name[..2].to_owned());
    }
    for entry in body.split(',') {
        let Some((k, v)) = entry.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = unquote_value(v.trim());
        match key.as_str() {
            "class" => {
                prof.preferred_class = parse_profile_class(&val);
            }
            "weapon" => {
                let w = val.trim();
                if !w.is_empty() && w != "0" && !w.eq_ignore_ascii_case("false") {
                    prof.preferred_weapon = Some(w.to_owned());
                }
            }
            "skill" | "difficulty" => {
                if let Ok(n) = val.parse::<i32>() {
                    let d = BotDifficulty::from_i32(n);
                    prof.skill_min = Some(d);
                    prof.skill_max = Some(d);
                }
            }
            "minskill" | "skill_min" => {
                if let Ok(n) = val.parse::<i32>() {
                    prof.skill_min = Some(BotDifficulty::from_i32(n));
                }
            }
            "maxskill" | "skill_max" => {
                if let Ok(n) = val.parse::<i32>() {
                    prof.skill_max = Some(BotDifficulty::from_i32(n));
                }
            }
            "moveskill" | "move_skill" => {
                if let Ok(n) = val.parse::<i32>() {
                    prof.move_skill = Some(BotMoveSkill::from_i32(n));
                }
            }
            "chat" | "chat_frequency" => {
                if let Ok(f) = val.parse::<f32>()
                    && f.is_finite()
                {
                    prof.chat_frequency = f.clamp(0.0, 1.0);
                }
            }
            "voice" | "voice_frequency" => {
                if let Ok(f) = val.parse::<f32>()
                    && f.is_finite()
                {
                    prof.voice_frequency = f.clamp(0.0, 1.0);
                }
            }
            _ => {}
        }
    }
    roster.profiles.push(prof);
}

fn strip_toml_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (i, &b) in bytes.iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        match b {
            b'\\' if in_double => escaped = true,
            b'"' if !in_single => in_double = !in_double,
            b'\'' if !in_double => in_single = !in_single,
            b'#' if !in_double && !in_single => return &line[..i],
            _ => {}
        }
    }
    line
}

fn unquote_value(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches(';').trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        let inner = &trimmed[1..trimmed.len() - 1];
        if trimmed.starts_with('"') {
            return inner.replace("\\\"", "\"").replace("\\\\", "\\");
        }
        return inner.to_owned();
    }
    trimmed.to_owned()
}

fn strip_gm_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0usize;
    let mut in_quotes = false;
    let mut in_block = false;

    while i < bytes.len() {
        if in_block {
            if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                in_block = false;
                i += 2;
            } else {
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            continue;
        }
        if !in_quotes && bytes[i] == b'/' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'/' {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if bytes[i + 1] == b'*' {
                in_block = true;
                i += 2;
                continue;
            }
        }
        if bytes[i] == b'"' && (i == 0 || bytes[i - 1] != b'\\') {
            in_quotes = !in_quotes;
        }
        let ch = input[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn extract_gm_string_assignment(line: &str, ident_lower: &str) -> Option<String> {
    let (lhs, rhs) = line.split_once('=')?;
    let lhs_ident = lhs
        .split_whitespace()
        .next_back()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if lhs_ident != ident_lower {
        return None;
    }
    let trimmed_rhs = rhs.trim().trim_end_matches(';').trim();
    if trimmed_rhs.starts_with('"') && trimmed_rhs.ends_with('"') {
        Some(sanitize_bot_name(&unquote_value(trimmed_rhs)))
    } else {
        None
    }
}

fn parse_gm_indexed_entry(line: &str) -> Option<(BotTeam, &str, &str)> {
    let (lhs, rhs) = line.split_once('=')?;
    let lhs_lower = lhs.to_ascii_lowercase();
    let team = if lhs_lower.contains("axisbots") {
        BotTeam::Axis
    } else if lhs_lower.contains("alliesbots") {
        BotTeam::Allies
    } else {
        return None;
    };
    let open_b = lhs.find('[')?;
    let close_b = lhs[open_b + 1..].find(']')? + open_b + 1;
    let key_part = lhs[open_b + 1..close_b].trim();
    let name = key_part.strip_prefix('"')?.strip_suffix('"')?;
    let open_c = rhs.find('{')?;
    let close_c = rhs.rfind('}')?;
    if close_c <= open_c {
        return None;
    }
    Some((team, name, &rhs[open_c + 1..close_c]))
}

fn parse_gm_quoted_table_entry(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim();
    if !trimmed.starts_with('"') {
        return None;
    }
    let rest = &trimmed[1..];
    let end_q = rest.find('"')?;
    let name = &rest[..end_q];
    let after = rest[end_q + 1..].trim();
    let rhs = after.strip_prefix('=')?.trim();
    let open_c = rhs.find('{')?;
    let close_c = rhs.rfind('}')?;
    if close_c <= open_c {
        return None;
    }
    Some((name, &rhs[open_c + 1..close_c]))
}

fn extract_quoted_strings(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = line.char_indices();
    while let Some((start, ch)) = chars.next() {
        if ch != '"' {
            continue;
        }
        let content_start = start + 1;
        let mut end = None;
        for (idx, c) in chars.by_ref() {
            if c == '"' {
                end = Some(idx);
                break;
            }
        }
        if let Some(content_end) = end {
            out.push(line[content_start..content_end].to_owned());
        }
    }
    out
}

fn count_unquoted_char(line: &str, needle: char) -> usize {
    let mut in_quotes = false;
    let mut count = 0usize;
    for ch in line.chars() {
        if ch == '"' {
            in_quotes = !in_quotes;
        } else if !in_quotes && ch == needle {
            count += 1;
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bots_toml_profiles_color_tags_skill_ranges_and_cadence() {
        let toml = r#"
# Native ETGold bot roster
bot_prefix = "^7[BOT]"
axis_prefix = "^1[AX]"
allies_prefix = "^4[AL]"

[[bot]]
name = "Hans"
color_tag = "^1"
team = "axis"
skill_min = 3
skill_max = 5
move_skill = 4
preferred_class = "engineer"
preferred_weapon = "kar98"
chat_frequency = 0.20
voice_frequency = 0.85

[[bots]]
name = "Miller"
team = "allies"
skill = 4
class = "soldier"
weapon = "bazooka"
chat_frequency = 1.5
voice_frequency = -0.2
"#;
        let roster = BotProfileRoster::parse_bots_toml(toml).expect("valid bots.toml");
        assert_eq!(roster.bot_prefix.as_deref(), Some("^7[BOT]"));
        assert_eq!(roster.axis_prefix.as_deref(), Some("^1[AX]"));
        assert_eq!(roster.allies_prefix.as_deref(), Some("^4[AL]"));
        assert_eq!(roster.profiles.len(), 2);

        let hans = &roster.profiles[0];
        assert_eq!(hans.name, "Hans");
        assert_eq!(hans.team, Some(BotTeam::Axis));
        assert_eq!(
            hans.skill_range(),
            Some((BotDifficulty::Hard, BotDifficulty::Master))
        );
        assert_eq!(hans.move_skill, Some(BotMoveSkill::Evasive));
        assert_eq!(hans.preferred_class, Some(BotClass::Engineer));
        assert_eq!(
            hans.preferred_weapon_id(BotTeam::Axis),
            Some(WP_KAR98 as u8)
        );
        assert!((hans.chat_frequency - 0.20).abs() < 1e-4);
        assert!((hans.voice_frequency - 0.85).abs() < 1e-4);
        assert_eq!(
            hans.formatted_name(roster.prefix_for_team(BotTeam::Axis)),
            "^1[AX]^1Hans"
        );

        // Under `-1` random mode, Hans resolves strictly within [Hard..=Master].
        for seed in 0..16u64 {
            let d = hans.resolve_difficulty(BotDifficultyMode::PerBotRandom, seed);
            assert!((BotDifficulty::Hard..=BotDifficulty::Master).contains(&d));
        }

        let miller = &roster.profiles[1];
        assert_eq!(
            miller.skill_range(),
            Some((BotDifficulty::Expert, BotDifficulty::Expert))
        );
        assert_eq!(
            miller.preferred_weapon_id(BotTeam::Allies),
            Some(WP_BAZOOKA as u8)
        );
        // Frequencies clamp cleanly into [0.0, 1.0].
        assert!((miller.chat_frequency - 1.0).abs() < 1e-6);
        assert!(miller.voice_frequency.abs() < 1e-6);
    }

    #[test]
    fn parses_omnibot_et_botnames_ext_gm_tables_prefixes_and_extra_names() {
        let gm = r#"
// Omni-Bot et_botnames_ext.gm
/* Block comment with "FakeBot" = { class=CLASS.MEDIC } */
global BotPrefix = "^o[BOT]^7";
global AxisBotPrefix = "^1[AXIS]";
global AlliesBotPrefix = "^4[ALLIES]";

global _BotNames =
{
    "Walter" = { class=CLASS.SOLDIER, weapon=WEAPON.PANZERFAUST, skill=5 },
    "^3Fred" = { class=CLASS.MEDIC, weapon=0, moveskill=2 },
};

AxisBots["Otto"] = { class=CLASS.ENGINEER, weapon=WEAPON.KAR98 };
AlliesBots["Jack"] = { class=CLASS.COVERTOPS, weapon=WEAPON.GARAND };

global ExtraBotNames =
{
    "Alpha", "Bravo"
};
"#;
        let roster = BotProfileRoster::parse_omnibot_botnames_gm(gm);
        assert_eq!(roster.bot_prefix.as_deref(), Some("^o[BOT]^7"));
        assert_eq!(roster.axis_prefix.as_deref(), Some("^1[AXIS]"));
        assert_eq!(roster.allies_prefix.as_deref(), Some("^4[ALLIES]"));
        assert_eq!(roster.profiles.len(), 6);

        let walter = &roster.profiles[0];
        assert_eq!(walter.name, "Walter");
        assert_eq!(walter.preferred_class, Some(BotClass::Soldier));
        assert_eq!(
            walter.preferred_weapon_id(BotTeam::Axis),
            Some(WP_PANZERFAUST as u8)
        );
        assert_eq!(
            walter.skill_range(),
            Some((BotDifficulty::Master, BotDifficulty::Master))
        );

        let fred = &roster.profiles[1];
        assert_eq!(fred.name, "^3Fred");
        assert_eq!(fred.color_tag.as_deref(), Some("^3"));
        assert_eq!(fred.preferred_class, Some(BotClass::Medic));
        assert_eq!(fred.preferred_weapon, None);
        assert_eq!(fred.move_skill, Some(BotMoveSkill::Tactical));

        let otto = &roster.profiles[2];
        assert_eq!(otto.team, Some(BotTeam::Axis));
        assert_eq!(otto.preferred_class, Some(BotClass::Engineer));

        let jack = &roster.profiles[3];
        assert_eq!(jack.team, Some(BotTeam::Allies));
        assert_eq!(jack.preferred_class, Some(BotClass::CovertOps));
        assert_eq!(
            jack.preferred_weapon_id(BotTeam::Allies),
            Some(WP_GARAND as u8)
        );

        assert_eq!(roster.profiles[4].name, "Alpha");
        assert_eq!(roster.profiles[5].name, "Bravo");

        // Team-aware profile selection avoids duplicates.
        let mut cursor = 0usize;
        let mut in_use = HashSet::new();
        let pick1 = roster
            .pick_profile(BotTeam::Axis, &in_use, &mut cursor)
            .expect("picks Axis profile");
        assert_eq!(pick1.name, "Otto");
        in_use.insert(pick1.name.clone());
        let pick2 = roster
            .pick_profile(BotTeam::Axis, &in_use, &mut cursor)
            .expect("falls back to neutral profile");
        assert_ne!(pick2.name, "Otto");
    }

    #[test]
    fn malformed_profiles_never_panic() {
        let garbage = "[[bot]]\nname = \"\"\"\n=== {{{ \"unterminated\n/* unclosed";
        let _ = BotProfileRoster::parse_bots_toml(garbage);
        let gm = BotProfileRoster::parse_omnibot_botnames_gm(garbage);
        assert!(gm.profiles.is_empty());
    }
}
