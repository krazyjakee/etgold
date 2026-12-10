//! Mod-agnostic Classic W:ET / ET:Legacy configstring state decoder for the bot World Observer.
//!
//! Decodes `CS_OID_TRIGGERS`, `CS_OID_DATA`, `CS_MULTI_OBJECTIVE`, `CS_MULTI_INFO`,
//! `CS_MULTI_MAPWINNER`, `CS_WOLFINFO`, `CS_REINFSEEDS`, `CS_MULTI_SPAWNTARGETS`, `CS_MODELS`,
//! `CS_SCRIPT_MOVER_NAMES`, `CS_CONSTRUCTION_NAMES`, and `CS_PLAYERS` without panicking on
//! untrusted, truncated, or malformed strings.

use std::collections::{BTreeMap, HashMap};

use etgold_cvar::{InfoString, strip_colors};
use etgold_physics::{MAX_REINFSEEDS, REINF_BLUEDELT, REINF_REDDELT, reinf_seed_offset};
use glam::Vec3;

use crate::bots::lifecycle::BotClass;
use crate::bots::path::BotTeam;

/// `CS_MULTI_INFO` (`13`): number of objectives & defender team.
pub const CS_MULTI_INFO: u16 = 13;
/// `CS_MULTI_MAPWINNER` (`14`): winning team (`\w\0|1` or `\winner\0|1`).
pub const CS_MULTI_MAPWINNER: u16 = 14;
/// `CS_MULTI_OBJECTIVE` (`15`): per-team limbo objective status (`x1..x8`, `a1..a8`).
pub const CS_MULTI_OBJECTIVE: u16 = 15;
/// `CS_WOLFINFO` (`21`): `gamestate` and `g_currentRound`.
pub const CS_WOLFINFO: u16 = 21;
/// `CS_MAIN_AXIS_OBJECTIVE` (`25`): primary Axis objective index.
pub const CS_MAIN_AXIS_OBJECTIVE: u16 = 25;
/// `CS_MAIN_ALLIES_OBJECTIVE` (`26`): primary Allies objective index.
pub const CS_MAIN_ALLIES_OBJECTIVE: u16 = 26;
/// `CS_SCRIPT_MOVER_NAMES` (`28`): entity number -> mover display name.
pub const CS_SCRIPT_MOVER_NAMES: u16 = 28;
/// `CS_CONSTRUCTION_NAMES` (`29`): entity number -> constructible display name.
pub const CS_CONSTRUCTION_NAMES: u16 = 29;
/// `CS_REINFSEEDS` (`31`): seeded Axis / Allies reinforcement wave offsets.
pub const CS_REINFSEEDS: u16 = 31;
/// `CS_MODELS` (`64..320`): indexed model paths (`*N` inline brushes + `.md3`/`.mdc`).
pub const CS_MODELS: u16 = 64;
/// Maximum networked `CS_MODELS` entries (`MAX_MODELS`).
pub const MAX_CS_MODELS: u16 = 256;
/// `CS_PLAYERS` (`689..753`): Classic 64-slot player info configstrings.
pub const CS_PLAYERS: u16 = 689;
/// Maximum Classic player slots (`MAX_CLIENTS`).
pub const MAX_CS_PLAYERS: u16 = 64;
/// `CS_MULTI_SPAWNTARGETS` (`753..769`): selectable `team_WOLF_objective` spawn targets.
pub const CS_MULTI_SPAWNTARGETS: u16 = 753;
/// Maximum selectable spawn targets (`MAX_MULTI_SPAWNTARGETS`).
pub const MAX_MULTI_SPAWNTARGETS: u16 = 16;
/// `CS_OID_TRIGGERS` (`769..787`): command-map objective display names.
pub const CS_OID_TRIGGERS: u16 = 769;
/// `CS_OID_DATA` (`787..805`): live objective entity, owner, spawnflags, and origin.
pub const CS_OID_DATA: u16 = 787;
/// Maximum objective info triggers (`MAX_OID_TRIGGERS`).
pub const MAX_OID_TRIGGERS: u16 = 18;
/// Maximum limbo objectives tracked in `CS_MULTI_OBJECTIVE` (`MAX_OBJECTIVES`).
pub const MAX_MULTI_OBJECTIVES: usize = 8;

/// `CS_MULTI_SPAWNTARGETS` `t` bit marking a disabled spawnpoint (`256`).
pub const SPAWN_DISABLED_FLAG: i32 = 256;
/// `CS_OID_DATA` `s` bit: `AXIS_OBJECTIVE`.
pub const OID_AXIS_OBJECTIVE: i32 = 1;
/// `CS_OID_DATA` `s` bit: `ALLIED_OBJECTIVE`.
pub const OID_ALLIED_OBJECTIVE: i32 = 2;
/// `CS_OID_DATA` `s` bit: `OBJECTIVE_DESTROYED`.
pub const OID_OBJECTIVE_DESTROYED: i32 = 4;
/// `CS_OID_DATA` `s` bit: `TANK` / escort mover objective.
pub const OID_TANK: i32 = 8;
/// `CS_OID_DATA` `s` bit: `IS_OBJECTIVE`.
pub const OID_IS_OBJECTIVE: i32 = 16;
/// `CS_OID_DATA` `s` bit: `IS_HEALTHAMMOCABINET`.
pub const OID_IS_HEALTHAMMOCABINET: i32 = 32;
/// `CS_OID_DATA` `s` bit: `IS_COMMANDPOST`.
pub const OID_IS_COMMANDPOST: i32 = 64;

/// Status of one numbered objective in `CS_MULTI_OBJECTIVE` (`0` = default, `1` = complete,
/// `2` = failed).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ClassicObjectiveStatus {
    #[default]
    Default,
    Complete,
    Failed,
}

impl ClassicObjectiveStatus {
    #[inline]
    #[must_use]
    pub const fn from_i32(v: i32) -> Self {
        match v {
            1 => Self::Complete,
            2 => Self::Failed,
            _ => Self::Default,
        }
    }
}

/// Decoded `CS_OID_DATA + index` entry (`oidInfo_t`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClassicOidData {
    /// Objective slot (`0..18`).
    pub index: u8,
    /// `e`: target entity number.
    pub entity_num: i32,
    /// `o`: objective / constructible flags.
    pub objflags: i32,
    /// `s`: `trigger_objective_info` spawnflags.
    pub spawnflags: i32,
    /// `n`: objective track/display name.
    pub name: String,
    /// `x`, `y`, `z`: Z-up world position.
    pub origin: Vec3,
}

impl ClassicOidData {
    /// Parse a `CS_OID_DATA` infostring safely (`None` when cleared/empty).
    #[must_use]
    pub fn parse(index: u8, value: &str) -> Option<Self> {
        if value.trim().is_empty() {
            return None;
        }
        let info = InfoString::parse(value);
        let int = |key: &str| info.get(key).map_or(0, q_atoi);
        Some(Self {
            index,
            entity_num: int("e"),
            objflags: int("o"),
            spawnflags: int("s"),
            name: info.get("n").unwrap_or("").to_owned(),
            origin: Vec3::new(int("x") as f32, int("y") as f32, int("z") as f32),
        })
    }

    /// Owning team encoded in `spawnflags`, or `None` if neutral / shared.
    #[inline]
    #[must_use]
    pub const fn owner(&self) -> Option<BotTeam> {
        match self.spawnflags & (OID_AXIS_OBJECTIVE | OID_ALLIED_OBJECTIVE) {
            OID_AXIS_OBJECTIVE => Some(BotTeam::Axis),
            OID_ALLIED_OBJECTIVE => Some(BotTeam::Allies),
            _ => None,
        }
    }

    #[inline]
    #[must_use]
    pub const fn is_destroyed(&self) -> bool {
        (self.spawnflags & OID_OBJECTIVE_DESTROYED) != 0
    }

    #[inline]
    #[must_use]
    pub const fn is_tank(&self) -> bool {
        (self.spawnflags & OID_TANK) != 0
    }

    #[inline]
    #[must_use]
    pub const fn is_mission_objective(&self) -> bool {
        (self.spawnflags & OID_IS_OBJECTIVE) != 0
    }

    #[inline]
    #[must_use]
    pub const fn is_cabinet(&self) -> bool {
        (self.spawnflags & OID_IS_HEALTHAMMOCABINET) != 0
    }

    #[inline]
    #[must_use]
    pub const fn is_command_post(&self) -> bool {
        (self.spawnflags & OID_IS_COMMANDPOST) != 0
    }
}

/// Decoded `CS_MULTI_SPAWNTARGETS + slot` entry.
#[derive(Debug, Clone, PartialEq)]
pub struct ClassicSpawnTargetCs {
    /// 1-based spawn target index (`1..=16`) matching W:ET `setspawnpt <N>`.
    pub spawn_index: u8,
    /// Display description (`s` in ET:Legacy, `spawn_targ` in vanilla `etmain`).
    pub name: String,
    /// Owning team (`t & 0xF`).
    pub team: BotTeam,
    /// `true` when spawn target is enabled (`t & 256 == 0`).
    pub active: bool,
    /// Optional world origin (`x`, `y`, `z`) when published by the mod.
    pub origin: Option<Vec3>,
}

impl ClassicSpawnTargetCs {
    /// Parse a `CS_MULTI_SPAWNTARGETS` infostring safely (`None` when cleared/empty).
    #[must_use]
    pub fn parse(slot: u8, value: &str) -> Option<Self> {
        if value.trim().is_empty() {
            return None;
        }
        let info = InfoString::parse(value);
        let name = info
            .get("s")
            .or_else(|| info.get("spawn_targ"))
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let raw_t = info.get("t").map_or(0, q_atoi);
        let team = BotTeam::from_et_team(raw_t & 0xF);
        let active = (raw_t & SPAWN_DISABLED_FLAG) == 0;
        let origin = parse_optional_origin(&info);
        Some(Self {
            spawn_index: slot.saturating_add(1),
            name: name.to_owned(),
            team,
            active,
            origin,
        })
    }
}

/// Decoded `CS_PLAYERS + slot` player metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassicPlayerCs {
    pub client_num: usize,
    pub name: String,
    pub clean_name: String,
    pub team: BotTeam,
    pub class: BotClass,
    pub latched_class: BotClass,
    pub weapon: i32,
    pub disguised: bool,
    pub carrying_objective: bool,
}

impl ClassicPlayerCs {
    /// Parse a `CS_PLAYERS` infostring safely (`None` when slot is empty/disconnected).
    #[must_use]
    pub fn parse(client_num: usize, value: &str) -> Option<Self> {
        if value.trim().is_empty() {
            return None;
        }
        let info = InfoString::parse(value);
        let name = info.get("n").unwrap_or("").to_owned();
        if name.is_empty() {
            return None;
        }
        let clean_name = strip_colors(&name);
        let team = BotTeam::from_et_team(info.get("t").map_or(3, q_atoi));
        let class = BotClass::from_et_class(info.get("c").map_or(0, q_atoi));
        let latched_class = info
            .get("lc")
            .map_or(class, |v| BotClass::from_et_class(q_atoi(v)));
        let weapon = info.get("w").map_or(0, q_atoi);
        let disguised = info
            .get("dn")
            .is_some_and(|dn| !dn.trim().is_empty())
            || info.get("dr").is_some_and(|dr| q_atoi(dr) > 0);
        Some(Self {
            client_num,
            name,
            clean_name,
            team,
            class,
            latched_class,
            weapon,
            disguised,
            carrying_objective: false,
        })
    }
}

/// Complete decoded Classic configstring state tracked by [`super::ClassicWorldObserver`].
#[derive(Debug, Clone)]
pub struct ClassicConfigstringState {
    pub defender: BotTeam,
    pub num_objectives: u8,
    pub winner: Option<BotTeam>,
    pub gamestate: i32,
    pub current_round: i32,
    pub axis_reinforce_offset_ms: Option<i32>,
    pub allies_reinforce_offset_ms: Option<i32>,
    pub main_axis_objective: u8,
    pub main_allies_objective: u8,
    pub axis_objectives: [ClassicObjectiveStatus; MAX_MULTI_OBJECTIVES],
    pub allies_objectives: [ClassicObjectiveStatus; MAX_MULTI_OBJECTIVES],
    pub oid_triggers: Vec<String>,
    pub oid_data: Vec<Option<ClassicOidData>>,
    pub spawn_targets: Vec<Option<ClassicSpawnTargetCs>>,
    pub players: Vec<Option<ClassicPlayerCs>>,
    pub models: HashMap<i32, String>,
    pub script_mover_names: HashMap<i32, String>,
    pub construction_names: HashMap<i32, String>,
}

impl Default for ClassicConfigstringState {
    fn default() -> Self {
        Self::new()
    }
}

impl ClassicConfigstringState {
    /// Create a fresh empty configstring state sized to standard W:ET protocol limits.
    #[must_use]
    pub fn new() -> Self {
        Self {
            defender: BotTeam::Axis,
            num_objectives: 0,
            winner: None,
            gamestate: 0,
            current_round: 0,
            axis_reinforce_offset_ms: None,
            allies_reinforce_offset_ms: None,
            main_axis_objective: 0,
            main_allies_objective: 0,
            axis_objectives: [ClassicObjectiveStatus::Default; MAX_MULTI_OBJECTIVES],
            allies_objectives: [ClassicObjectiveStatus::Default; MAX_MULTI_OBJECTIVES],
            oid_triggers: vec![String::new(); usize::from(MAX_OID_TRIGGERS)],
            oid_data: vec![None; usize::from(MAX_OID_TRIGGERS)],
            spawn_targets: vec![None; usize::from(MAX_MULTI_SPAWNTARGETS)],
            players: vec![None; usize::from(MAX_CS_PLAYERS)],
            models: HashMap::new(),
            script_mover_names: HashMap::new(),
            construction_names: HashMap::new(),
        }
    }

    /// Clear all decoded configstrings (e.g. on map change or `map_restart`).
    pub fn clear(&mut self) {
        *self = Self::new();
    }

    /// Apply every entry from a full server configstring table.
    pub fn apply_all(&mut self, table: &BTreeMap<u16, String>) {
        for (&index, value) in table {
            self.apply(index, value);
        }
    }

    /// Decode and apply a single configstring `(index, value)`.
    ///
    /// Returns `true` if `index` was a recognized gameplay configstring.
    pub fn apply(&mut self, index: u16, value: &str) -> bool {
        match index {
            CS_MULTI_INFO => {
                let info = InfoString::parse(value);
                let defender_raw = info
                    .get("d")
                    .or_else(|| info.get("defender"))
                    .map_or(0, q_atoi);
                self.defender = if defender_raw == 1 {
                    BotTeam::Allies
                } else {
                    BotTeam::Axis
                };
                self.num_objectives = info
                    .get("numobjectives")
                    .or_else(|| info.get("o"))
                    .map_or(0, q_atoi)
                    .clamp(0, u8::MAX as i32) as u8;
                true
            }
            CS_MULTI_MAPWINNER => {
                let info = InfoString::parse(value);
                self.winner = match info.get("w").or_else(|| info.get("winner")).map(q_atoi) {
                    Some(0) => Some(BotTeam::Axis),
                    Some(1) => Some(BotTeam::Allies),
                    _ => None,
                };
                true
            }
            CS_MULTI_OBJECTIVE => {
                let info = InfoString::parse(value);
                for i in 0..MAX_MULTI_OBJECTIVES {
                    let axis_key = format!("x{}", i + 1);
                    let allies_key = format!("a{}", i + 1);
                    self.axis_objectives[i] =
                        ClassicObjectiveStatus::from_i32(info.get(&axis_key).map_or(0, q_atoi));
                    self.allies_objectives[i] =
                        ClassicObjectiveStatus::from_i32(info.get(&allies_key).map_or(0, q_atoi));
                }
                true
            }
            CS_WOLFINFO => {
                let info = InfoString::parse(value);
                if let Some(gs) = info.get("gamestate") {
                    self.gamestate = q_atoi(gs);
                }
                if let Some(round) = info.get("g_currentRound") {
                    self.current_round = q_atoi(round);
                }
                true
            }
            CS_MAIN_AXIS_OBJECTIVE => {
                self.main_axis_objective = q_atoi(value).clamp(0, u8::MAX as i32) as u8;
                true
            }
            CS_MAIN_ALLIES_OBJECTIVE => {
                self.main_allies_objective = q_atoi(value).clamp(0, u8::MAX as i32) as u8;
                true
            }
            CS_SCRIPT_MOVER_NAMES => {
                self.script_mover_names = parse_entity_name_map(value);
                true
            }
            CS_CONSTRUCTION_NAMES => {
                self.construction_names = parse_entity_name_map(value);
                true
            }
            CS_REINFSEEDS => {
                let [axis, allies] = parse_reinf_seeds(value);
                if axis.is_some() {
                    self.axis_reinforce_offset_ms = axis;
                }
                if allies.is_some() {
                    self.allies_reinforce_offset_ms = allies;
                }
                true
            }
            i if (CS_MODELS..(CS_MODELS + MAX_CS_MODELS)).contains(&i) => {
                let model_idx = i32::from(i - CS_MODELS);
                if value.trim().is_empty() {
                    self.models.remove(&model_idx);
                } else {
                    self.models.insert(model_idx, value.to_owned());
                }
                true
            }
            i if (CS_PLAYERS..(CS_PLAYERS + MAX_CS_PLAYERS)).contains(&i) => {
                let slot = usize::from(i - CS_PLAYERS);
                if let Some(entry) = self.players.get_mut(slot) {
                    let prev_carry = entry.as_ref().is_some_and(|p| p.carrying_objective);
                    let mut parsed = ClassicPlayerCs::parse(slot, value);
                    if let Some(ref mut p) = parsed {
                        p.carrying_objective = prev_carry;
                    }
                    *entry = parsed;
                }
                true
            }
            i if (CS_MULTI_SPAWNTARGETS..(CS_MULTI_SPAWNTARGETS + MAX_MULTI_SPAWNTARGETS))
                .contains(&i) =>
            {
                let slot = (i - CS_MULTI_SPAWNTARGETS) as u8;
                if let Some(entry) = self.spawn_targets.get_mut(usize::from(slot)) {
                    *entry = ClassicSpawnTargetCs::parse(slot, value);
                }
                true
            }
            i if (CS_OID_TRIGGERS..(CS_OID_TRIGGERS + MAX_OID_TRIGGERS)).contains(&i) => {
                let slot = usize::from(i - CS_OID_TRIGGERS);
                if let Some(entry) = self.oid_triggers.get_mut(slot) {
                    *entry = value.to_owned();
                }
                true
            }
            i if (CS_OID_DATA..(CS_OID_DATA + MAX_OID_TRIGGERS)).contains(&i) => {
                let slot = (i - CS_OID_DATA) as u8;
                if let Some(entry) = self.oid_data.get_mut(usize::from(slot)) {
                    *entry = ClassicOidData::parse(slot, value);
                }
                true
            }
            _ => false,
        }
    }

    /// Look up the display name for `CS_OID_*` slot `index` (preferring `CS_OID_DATA.n`, falling
    /// back to `CS_OID_TRIGGERS[index]`).
    #[must_use]
    pub fn oid_display_name(&self, index: usize) -> &str {
        if let Some(Some(data)) = self.oid_data.get(index)
            && !data.name.is_empty()
        {
            return &data.name;
        }
        self.oid_triggers.get(index).map_or("", String::as_str)
    }
}

/// Fault-tolerant C `atoi` parser matching Quake 3 / W:ET `Q_atoi` (never panics on bad input).
#[must_use]
pub(super) fn q_atoi(s: &str) -> i32 {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return 0;
    }
    let bytes = trimmed.as_bytes();
    let (neg, start) = match bytes[0] {
        b'-' => (true, 1),
        b'+' => (false, 1),
        _ => (false, 0),
    };
    let mut acc: i64 = 0;
    for &b in &bytes[start..] {
        if !b.is_ascii_digit() {
            break;
        }
        acc = acc.saturating_mul(10).saturating_add(i64::from(b - b'0'));
        if acc > i64::from(i32::MAX) + 1 {
            break;
        }
    }
    let signed = if neg { -acc } else { acc };
    signed.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

fn parse_optional_origin(info: &InfoString) -> Option<Vec3> {
    let x = info.get("x").and_then(|v| v.trim().parse::<f32>().ok())?;
    let y = info.get("y").and_then(|v| v.trim().parse::<f32>().ok())?;
    let z = info
        .get("z")
        .and_then(|v| v.trim().parse::<f32>().ok())
        .unwrap_or(0.0);
    (x.is_finite() && y.is_finite() && z.is_finite()).then_some(Vec3::new(x, y, z))
}

fn parse_entity_name_map(value: &str) -> HashMap<i32, String> {
    InfoString::parse(value)
        .iter()
        .filter_map(|(k, v)| Some((k.trim().parse::<i32>().ok()?, v.to_owned())))
        .collect()
}

fn parse_reinf_seeds(value: &str) -> [Option<i32>; 2] {
    let tokens: Vec<&str> = value.split(' ').collect();
    let Some(first) = tokens.first() else {
        return [None, None];
    };
    let Some(second) = tokens.get(1) else {
        return [None, None];
    };
    let allies_index = q_atoi(first) >> REINF_BLUEDELT;
    let axis_index = q_atoi(second) / (1 << REINF_REDDELT);
    let decode = |index: i32| -> Option<i32> {
        let j = usize::try_from(index)
            .ok()
            .filter(|&j| j < MAX_REINFSEEDS)?;
        let raw = tokens.get(2 + j)?;
        reinf_seed_offset(q_atoi(raw), j)
    };
    match decode(axis_index) {
        None if tokens.len() < 2 + MAX_REINFSEEDS => [None, None],
        axis => [axis, decode(allies_index)],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_classic_objective_spawn_wolfinfo_and_player_configstrings() {
        let mut cs = ClassicConfigstringState::new();
        assert!(cs.apply(CS_MULTI_INFO, r"\d\0\numobjectives\4"));
        assert_eq!(cs.defender, BotTeam::Axis);
        assert_eq!(cs.num_objectives, 4);

        assert!(cs.apply(CS_MULTI_MAPWINNER, r"\w\1"));
        assert_eq!(cs.winner, Some(BotTeam::Allies));

        assert!(cs.apply(CS_MULTI_OBJECTIVE, r"\x1\2\a1\1\a2\0"));
        assert_eq!(cs.axis_objectives[0], ClassicObjectiveStatus::Failed);
        assert_eq!(cs.allies_objectives[0], ClassicObjectiveStatus::Complete);
        assert_eq!(cs.allies_objectives[1], ClassicObjectiveStatus::Default);

        assert!(cs.apply(CS_WOLFINFO, r"\gamestate\0\g_currentRound\1"));
        assert_eq!(cs.gamestate, 0);
        assert_eq!(cs.current_round, 1);

        assert!(cs.apply(CS_OID_TRIGGERS, "Old City Wall"));
        assert!(cs.apply(
            CS_OID_DATA,
            r"\e\92\o\0\s\21\n\Old City Wall\x\128\y\-256\z\64"
        ));
        let oid = cs.oid_data[0].as_ref().expect("oid 0");
        assert_eq!(oid.entity_num, 92);
        assert_eq!(oid.owner(), Some(BotTeam::Axis));
        assert!(oid.is_destroyed());
        assert!(oid.is_mission_objective());
        assert_eq!(oid.origin, Vec3::new(128.0, -256.0, 64.0));
        assert_eq!(cs.oid_display_name(0), "Old City Wall");

        assert!(cs.apply(CS_MULTI_SPAWNTARGETS + 1, r"\s\Old City\t\2"));
        let sp = cs.spawn_targets[1].as_ref().expect("spawn 1");
        assert_eq!(sp.spawn_index, 2);
        assert_eq!(sp.name, "Old City");
        assert_eq!(sp.team, BotTeam::Allies);
        assert!(sp.active);

        assert!(cs.apply(CS_MULTI_SPAWNTARGETS + 1, r"\s\Old City\t\257"));
        let sp_disabled = cs.spawn_targets[1].as_ref().expect("spawn 1 disabled");
        assert_eq!(sp_disabled.team, BotTeam::Axis);
        assert!(!sp_disabled.active);

        assert!(cs.apply(
            CS_PLAYERS + 3,
            r"\n\^1CovertHans\t\1\c\4\lc\4\w\32\dn\AlliedGuy"
        ));
        let p = cs.players[3].as_ref().expect("player 3");
        assert_eq!(p.clean_name, "CovertHans");
        assert_eq!(p.team, BotTeam::Axis);
        assert_eq!(p.class, BotClass::CovertOps);
        assert_eq!(p.weapon, 32);
        assert!(p.disguised);
    }

    #[test]
    fn malformed_untrusted_configstrings_never_panic() {
        let mut cs = ClassicConfigstringState::new();
        for &idx in &[
            CS_MULTI_INFO,
            CS_MULTI_MAPWINNER,
            CS_MULTI_OBJECTIVE,
            CS_WOLFINFO,
            CS_REINFSEEDS,
            CS_PLAYERS,
            CS_MULTI_SPAWNTARGETS,
            CS_OID_TRIGGERS,
            CS_OID_DATA,
        ] {
            cs.apply(idx, "");
            cs.apply(idx, r"\broken\key\without\value\9999999999999999999999");
            cs.apply(idx, "🔥🔥🔥 -999999999999999999999999 NaN inf");
        }
        assert_eq!(q_atoi("999999999999999999999"), i32::MAX);
        assert_eq!(q_atoi("-999999999999999999999"), i32::MIN);
        assert_eq!(q_atoi("12abc"), 12);
    }
}
