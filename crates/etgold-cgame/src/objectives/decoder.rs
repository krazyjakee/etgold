//! [`ConfigstringDecoder`]: typed decoding of individual configstrings
//! (`CG_ConfigStringModified` / `CG_ParseServerinfo` / `CG_ParseWolfinfo`).

use super::*;

/// Semantic update emitted by [`ConfigstringDecoder::decode`].
#[derive(Debug, Clone, PartialEq)]
pub enum DecodedConfigstring {
    /// `CS_SERVERINFO` (`0`) parsed.
    ServerInfo(InfoString),
    /// `CS_SYSTEMINFO` (`1`) parsed.
    SystemInfo(InfoString),
    /// `CS_MESSAGE` (`3`).
    MapMessage(String),
    /// `CS_WARMUP` (`5`).
    WarmupEndTime(i32),
    /// `CS_VOTE_TIME` (`6`).
    VoteTime(i32),
    /// `CS_VOTE_STRING` (`7`).
    VoteString(String),
    /// `CS_VOTE_YES` (`8`).
    VoteYes(i32),
    /// `CS_VOTE_NO` (`9`).
    VoteNo(i32),
    /// `CS_GAME_VERSION` (`10`).
    GameVersion(String),
    /// `CS_LEVEL_START_TIME` (`11`).
    LevelStartTime(i32),
    /// `CS_INTERMISSION` (`12`).
    Intermission(bool),
    /// `CS_MULTI_INFO` (`13`).
    MultiInfo {
        /// Defending team.
        defender: Team,
        /// Number of map objectives.
        num_objectives: u8,
    },
    /// `CS_MULTI_MAPWINNER` (`14`).
    MapWinner(Option<Team>),
    /// `CS_WOLFINFO` (`21`).
    WolfInfo {
        /// Match game state.
        game_state: GameStateKind,
        /// Axis reinforcement offset in ms (if present).
        axis_offset_ms: Option<i32>,
        /// Allies reinforcement offset in ms (if present).
        allies_offset_ms: Option<i32>,
    },
    /// `CS_MAIN_AXIS_OBJECTIVE` (`25`).
    MainAxisObjective(u8),
    /// `CS_MAIN_ALLIES_OBJECTIVE` (`26`).
    MainAlliesObjective(u8),
    /// `CS_MODELS + offset`.
    Model {
        /// Zero-based model index (`0..255`).
        index: usize,
        /// VFS model path.
        path: String,
    },
    /// `CS_SOUNDS + offset`.
    Sound {
        /// Zero-based sound index (`0..255`).
        index: usize,
        /// VFS sound path.
        path: String,
    },
    /// `CS_PLAYERS + client_num` (`0..63`) or `CS_PLAYERS_EXT + (client_num - 64)` (`64..127`).
    Player {
        /// Client slot (`0..127`).
        client_num: i32,
        /// Decoded player metadata (`None` if disconnected / cleared).
        info: Option<PlayerInfo>,
    },
    /// `CS_MULTI_SPAWNTARGETS + offset`.
    SpawnTarget {
        /// Zero-based spawn slot (`0..15`).
        index: u8,
        /// Decoded spawnpoint (`None` if cleared).
        spawn: Option<SpawnPointInfo>,
    },
    /// `CS_OID_TRIGGERS + offset`.
    OidTrigger {
        /// Objective index (`0..17`).
        index: u8,
        /// Objective display name (`""` if cleared).
        name: String,
    },
    /// `CS_OID_DATA + offset`.
    OidData {
        /// Objective index (`0..17`).
        index: u8,
        /// Controlling team.
        owner: Team,
        /// World origin (Z-up).
        origin: Vec3,
        /// Objective state.
        state: ObjectiveState,
        /// Constructible stage.
        stage: u8,
    },
    /// `CS_SHADERS + offset`: game shader name table used by `CS_SHADERSTATE`.
    Shader {
        /// Zero-based shader index (`0..31`).
        index: usize,
        /// Shader name.
        name: String,
    },
    /// `CS_SHADERSTATE` raw remap list (see [`parse_shader_state`]).
    ShaderState(String),
    /// `CS_TEAMRESTRICTIONS`.
    TeamRestrictions(TeamRestrictions),
    /// `CS_UPGRADERANGE`.
    UpgradeRange(SkillLevelTable),
    /// ETPro `CS_ETPRO_FORCECVAR` (`49`): forced client cvar rules.
    EtproForceCvar(String),
    /// ETPro `CS_ETPRO_CLASSLIMITS` (`54`): per-class team limits.
    EtproClassLimits(String),
    /// `CS_CONFIGNAME` (server config / competition settings name).
    ConfigName(String),
    /// `CS_VERSIONINFO` (server version string for demo compatibility).
    VersionInfo(String),
    /// `CS_CHARGETIMES` (`CG_ChargeTimesChanged`): per-team class charge times, `[Axis, Allies]`
    /// (`x0..x4` / `a0..a4`).
    ChargeTimes([ClassChargeConfig; 2]),
    /// `CS_TAGCONNECTS + offset` (`CG_ParseTagConnect`): `entity_num` is attached to
    /// `tag_name` of `tag_parent` (map script `attachtotag`, a player on a tank).
    TagConnect {
        /// Attached entity.
        entity_num: i32,
        /// Parent entity (`cg_entities[entNum].tagParent`).
        tag_parent: i32,
        /// Parent model tag (`cg_entities[entNum].tagName`, e.g. `tag_turret`).
        tag_name: String,
    },
    /// `CS_SCREENFADE` (`CG_ParseScreenFade`): fade the screen to `alpha` black.
    ScreenFade(ScreenFade),
    /// `CS_TARGETEFFECT`: shader (`textures/<name>`) for `EV_EFFECT` rubble; empty for none.
    TargetEffect(String),
    /// `CS_DLIGHTS + slot` (`CG_SetupDlightstyles`): a scripted dlight's light style (`None`
    /// when the slot is empty).
    Dlight {
        /// Slot (`0..MAX_DLIGHT_CONFIGSTRINGS`; the reference reads `1..` up to the first empty).
        slot: u16,
        /// Decoded style.
        style: Option<DlightStyle>,
    },
    /// `CS_FIRETEAMS + offset` (Classic `0..12`) or `CS_FIRETEAMS_EXT + offset` (Native `12..32`).
    Fireteam {
        /// Fireteam slot (`0..31`; Classic uses `0..11`, Native expands up to `31`).
        id: u8,
        /// Decoded fireteam (`None` if disbanded).
        fireteam: Option<FireteamInfo>,
    },
    /// Unhandled or informational configstring index.
    Other {
        /// Raw configstring index.
        index: u16,
        /// Raw string value.
        value: String,
    },
}

/// `CG_ChargeTimesChanged`: `[Axis, Allies]` charge times (soldier, medic, engineer, field ops,
/// covert ops; `Q_atoi("")` is `0`). ET:Legacy sends `x0..x4` / `a0..a4`; vanilla `etmain`
/// (`g_main.c`) sends `axs_sld`, `axs_mdc`, `axs_eng`, `axs_lnt`, `axs_cvo` and the `ald_*`
/// equivalents. The key sets are disjoint, so the dialect is detected from the string.
#[must_use]
pub fn parse_charge_times(value: &str) -> [ClassChargeConfig; 2] {
    let info = InfoString::parse(value);
    let ms = |key: &str| atoi(info.get(key).unwrap_or(""));
    if info.get("axs_sld").is_some() || info.get("ald_sld").is_some() {
        return ["axs", "ald"].map(|team| ClassChargeConfig {
            soldier_ms: ms(&format!("{team}_sld")),
            medic_ms: ms(&format!("{team}_mdc")),
            engineer_ms: ms(&format!("{team}_eng")),
            fieldops_ms: ms(&format!("{team}_lnt")),
            covertops_ms: ms(&format!("{team}_cvo")),
        });
    }
    ['x', 'a'].map(|team| ClassChargeConfig {
        soldier_ms: ms(&format!("{team}0")),
        medic_ms: ms(&format!("{team}1")),
        engineer_ms: ms(&format!("{team}2")),
        fieldops_ms: ms(&format!("{team}3")),
        covertops_ms: ms(&format!("{team}4")),
    })
}

use etgold_physics::bg_rules::reinf_seed_offset;
pub use etgold_physics::bg_rules::{MAX_REINFSEEDS, REINF_BLUEDELT, REINF_REDDELT};

/// `CG_ParseReinforcementTimes`: decode `CS_REINFSEEDS`
/// (`"<allies idx << 3 | junk> <axis idx << 2 | junk> <8 seeded values>"`, `G_loadMatchGame`)
/// into the `[Axis, Allies]` wave offsets in ms (`cgs.aReinfOffset[team]`). A team stays `None`
/// when the string ends before its value (the reference then keeps the previous offset).
#[must_use]
pub fn parse_reinforcement_seeds(value: &str) -> [Option<i32>; 2] {
    let tokens: Vec<&str> = value.split(' ').collect();
    let allies_index = atoi(tokens[0]) >> REINF_BLUEDELT;
    let Some(axis_token) = tokens.get(1) else {
        return [None, None];
    };
    let axis_index = atoi(axis_token) / (1 << REINF_REDDELT);
    let offset = |index: i32| {
        let j = usize::try_from(index)
            .ok()
            .filter(|&j| j < MAX_REINFSEEDS)?;
        let raw = tokens.get(2 + j)?;
        reinf_seed_offset(atoi(raw), j)
    };
    // Axis is decoded first; a truncated string aborts before Allies.
    match offset(axis_index) {
        None if tokens.len() < 2 + MAX_REINFSEEDS => [None, None],
        axis => [axis, offset(allies_index)],
    }
}

impl MatchInfo {
    /// Apply a `CS_REINFSEEDS` string ([`parse_reinforcement_seeds`]) to the per-team wave
    /// offsets used by [`Self::axis_respawn_remaining_ms`] / [`Self::allies_respawn_remaining_ms`].
    pub fn apply_reinforcement_seeds(&mut self, value: &str) {
        let [axis, allies] = parse_reinforcement_seeds(value);
        if let Some(ms) = axis {
            self.axis_reinforce_offset_ms = ms;
        }
        if let Some(ms) = allies {
            self.allies_reinforce_offset_ms = ms;
        }
    }
}

/// `CG_ParseTagConnect`: `"entNum tagParent tagName"` → `(entNum, tagParent, tagName)`;
/// empty or out-of-range strings are ignored (the reference errors out), a missing tag name
/// reads as empty (`trap_R_LerpTag` then finds no tag and uses the parent's origin).
#[must_use]
pub fn parse_tag_connect(value: &str) -> Option<(i32, i32, String)> {
    let mut tokens = value.split_whitespace();
    let entity_num = tokens.next()?.parse::<i32>().ok()?;
    let tag_parent = tokens.next()?.parse::<i32>().ok()?;
    let tag_name = tokens.next().unwrap_or_default();
    let valid = |n: i32| (0..MAX_GENTITIES).contains(&n);
    if valid(entity_num) && valid(tag_parent) {
        Some((entity_num, tag_parent, tag_name.to_owned()))
    } else {
        None
    }
}

/// `MAX_GENTITIES`.
pub(super) const MAX_GENTITIES: i32 = 1024;

/// Per-team campaign XP table `[map][skill]` (`cgs.tdbAxisMapsXP` / `tdbAlliedMapsXP`).
pub type CampaignMapsXp = [[i32; SK_NUM_SKILLS]; MAX_MAPS_PER_CAMPAIGN];

/// `CG_ParseTeamXPs`: whitespace tokens, map-major (`SK_NUM_SKILLS` values per map), stopping at
/// the first missing token.
#[must_use]
pub fn parse_team_maps_xp(value: &str) -> CampaignMapsXp {
    let mut table = [[0; SK_NUM_SKILLS]; MAX_MAPS_PER_CAMPAIGN];
    let mut tokens = value.split_ascii_whitespace();
    for map in &mut table {
        for skill in map.iter_mut() {
            let Some(token) = tokens.next() else {
                return table;
            };
            *skill = atoi(token);
        }
    }
    table
}

/// `"<entnum>\<description>"` info strings (`CS_SCRIPT_MOVER_NAMES` / `CS_CONSTRUCTION_NAMES`)
/// keyed by entity number.
#[must_use]
pub fn parse_entity_names(value: &str) -> BTreeMap<i32, String> {
    InfoString::parse(value)
        .iter()
        .filter_map(|(k, v)| Some((k.trim().parse::<i32>().ok()?, v.to_owned())))
        .collect()
}

/// Decode a `\c\` fireteam member bitmask into sorted client slot numbers.
///
/// Supports both:
/// - Stock Classic Protocol 84 16-hex-digit 64-bit masks (`32..64 | 0..32`), and
/// - ETGold Native 32-hex-digit 128-bit masks (`96..128 | 64..96 | 32..64 | 0..32`,
///   client slots `0..128`).
///
/// Malformed, truncated, or non-ASCII payloads degrade safely without panicking.
#[must_use]
pub fn decode_fireteam_member_mask(mask: &str) -> Vec<i32> {
    let trimmed = mask.trim();
    let trimmed = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    if trimmed.is_empty() || !trimmed.is_ascii() {
        return Vec::new();
    }
    let parse_word = |slice: Option<&str>| -> u32 {
        slice
            .and_then(|h| u32::from_str_radix(h, 16).ok())
            .unwrap_or(0)
    };
    let (w3, w2, w1, w0) = if trimmed.len() >= 32 {
        (
            parse_word(trimmed.get(0..8)),
            parse_word(trimmed.get(8..16)),
            parse_word(trimmed.get(16..24)),
            parse_word(trimmed.get(24..32)),
        )
    } else {
        (
            0,
            0,
            parse_word(trimmed.get(0..8.min(trimmed.len()))),
            parse_word(trimmed.get(8..16.min(trimmed.len()))),
        )
    };
    let bits =
        (u128::from(w3) << 96) | (u128::from(w2) << 64) | (u128::from(w1) << 32) | u128::from(w0);
    (0..i32::from(MAX_CLIENTS_NATIVE))
        .filter(|&j| (bits & (1u128 << j)) != 0)
        .collect()
}

/// Resolve the phonetic fireteam callsign for `team` and `ident`.
///
/// Classic fireteams (`native == false` and `ident < 6`) use the stock ET:Legacy callsigns
/// (`Able..Fox` / `Anton..Fritz`). Expanded Native fireteams (`native == true` or `ident >= 6`)
/// use [`NATIVE_FIRETEAM_NAMES_ALLIES`] / [`NATIVE_FIRETEAM_NAMES_AXIS`] (16 per team = 32 total),
/// mapping both per-team indices `0..16` and global Native IDs `16..32` cleanly into `0..16`.
#[must_use]
pub fn fireteam_callsign(team: Team, ident: usize, native: bool) -> &'static str {
    if !native && ident < FIRETEAM_NAMES_ALLIES.len() {
        let classic = if team == Team::Axis {
            &FIRETEAM_NAMES_AXIS
        } else {
            &FIRETEAM_NAMES_ALLIES
        };
        return classic[ident];
    }
    if ident < usize::from(MAX_NATIVE_FIRETEAMS) {
        let offset = ident % MAX_NATIVE_FIRETEAMS_PER_TEAM;
        let expanded = if team == Team::Axis {
            &NATIVE_FIRETEAM_NAMES_AXIS
        } else {
            &NATIVE_FIRETEAM_NAMES_ALLIES
        };
        return expanded[offset];
    }
    "Fireteam"
}

/// Returns `true` when `raw` looks like a serialized fireteam infostring (`\id\-1`, or `\id\<n>`
/// paired with `\l\` and `\c\` / `\m\`), used to distinguish Native extended fireteam slots in
/// [`CS_FIRETEAMS_EXT`] from plain stock `CS_STRINGS` popup texts.
#[must_use]
pub fn looks_like_fireteam_configstring(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let info = InfoString::parse(trimmed);
    let Some(id_raw) = info.get("id") else {
        return false;
    };
    let Ok(ident) = id_raw.trim().parse::<i32>() else {
        return false;
    };
    if ident < 0 {
        return true;
    }
    info.get("l").is_some() && (info.get("c").is_some() || info.get("m").is_some())
}

/// Parse a `CS_FIRETEAMS` or `CS_FIRETEAMS_EXT` infostring, supporting both stock Classic
/// 16-hex-digit 64-bit masks (`0..64`, 6 per team) and expanded Native 32-hex-digit 128-bit
/// masks (`0..128`, up to 16 per team = 32 total).
#[must_use]
pub fn parse_fireteam_configstring_for(
    slot_id: u8,
    raw: &str,
    team_of: impl Fn(i32) -> Option<Team>,
) -> Option<FireteamInfo> {
    if raw.trim().is_empty() {
        return None;
    }
    let info = InfoString::parse(raw);
    if let Some(mask) = info.get("c") {
        let id_str = info.get("id")?;
        let ident = atoi(id_str);
        if ident < 0 {
            return None;
        }
        let leader = atoi(info.get("l")?);
        let mask_trimmed = mask.trim();
        let mask_hex = mask_trimmed
            .strip_prefix("0x")
            .or_else(|| mask_trimmed.strip_prefix("0X"))
            .unwrap_or(mask_trimmed);
        let is_native_mask = mask_hex.len() >= 32;
        let members = decode_fireteam_member_mask(mask);
        let team = team_of(leader)
            .or_else(|| {
                info.get("t")
                    .and_then(|v| v.parse::<i32>().ok())
                    .map(Team::from_i32)
            })
            .unwrap_or(Team::Allies);
        let id = u8::try_from(ident).unwrap_or(u8::MAX);
        let is_native = is_native_mask
            || usize::from(slot_id) >= usize::from(MAX_FIRETEAMS)
            || usize::from(id) >= FIRETEAM_NAMES_ALLIES.len()
            || leader >= i32::from(MAX_CLIENTS);
        let name = info
            .get("n")
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| fireteam_callsign(team, usize::from(id), is_native).to_owned());
        return Some(FireteamInfo {
            id,
            name,
            team,
            leader_client_num: leader,
            members,
            private: atoi(info.get("p").unwrap_or("")) != 0,
        });
    }
    if info.get("id").is_some_and(|v| atoi(v) < 0) {
        return None;
    }
    let leader = info.get("l").and_then(|v| v.parse::<i32>().ok())?;
    let id = info
        .get("id")
        .and_then(|v| v.parse::<u8>().ok())
        .unwrap_or(slot_id);
    let team = info
        .get("t")
        .and_then(|v| v.parse::<i32>().ok())
        .map(Team::from_i32)
        .or_else(|| team_of(leader))
        .unwrap_or(Team::Allies);
    let private = info
        .get("p")
        .and_then(|v| v.parse::<i32>().ok())
        .is_some_and(|v| v != 0);
    let name = info
        .get("n")
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| fireteam_callsign(team, usize::from(id), true).to_owned());

    let mut members = Vec::new();
    if let Some(m_list) = info.get("m") {
        for tok in m_list.split([',', ' ']).filter(|t| !t.is_empty()) {
            if let Ok(cid) = tok.parse::<i32>()
                && (0..i32::from(MAX_CLIENTS_NATIVE)).contains(&cid)
                && !members.contains(&cid)
            {
                members.push(cid);
            }
        }
    }
    if (0..i32::from(MAX_CLIENTS_NATIVE)).contains(&leader) && !members.contains(&leader) {
        members.insert(0, leader);
    }

    Some(FireteamInfo {
        id,
        name,
        team,
        leader_client_num: leader,
        members,
        private,
    })
}

/// Parse a `CS_FIRETEAMS` or `CS_FIRETEAMS_EXT` infostring without player team lookup
/// (defaults to Allies when `\t\` is absent).
#[must_use]
pub fn parse_fireteam_configstring(slot_id: u8, raw: &str) -> Option<FireteamInfo> {
    parse_fireteam_configstring_for(slot_id, raw, |_| None)
}

/// Stateless decoder translating raw Protocol 84 `(index, value)` configstrings into typed
/// [`DecodedConfigstring`] updates.
pub struct ConfigstringDecoder;

impl ConfigstringDecoder {
    /// Decode the objective / campaign / name-table configstrings of [`ExtendedConfigstring`]
    /// (`None` for every other index).
    #[must_use]
    pub fn decode_extended(index: u16, value: &str) -> Option<ExtendedConfigstring> {
        Some(match index {
            CS_MULTI_OBJECTIVE => {
                ExtendedConfigstring::MultiObjective(MultiObjectiveStatus::parse(value))
            }
            CS_ROUNDSCORES1 | CS_ROUNDSCORES2 => ExtendedConfigstring::RoundScores {
                team: if index == CS_ROUNDSCORES1 {
                    Team::Axis
                } else {
                    Team::Allies
                },
                won_maps: atoi(value),
            },
            CS_SCRIPT_MOVER_NAMES => {
                ExtendedConfigstring::ScriptMoverNames(parse_entity_names(value))
            }
            CS_CONSTRUCTION_NAMES => {
                ExtendedConfigstring::ConstructionNames(parse_entity_names(value))
            }
            CS_AXIS_MAPS_XP | CS_ALLIED_MAPS_XP => ExtendedConfigstring::TeamMapsXp {
                team: if index == CS_AXIS_MAPS_XP {
                    Team::Axis
                } else {
                    Team::Allies
                },
                xp: Box::new(parse_team_maps_xp(value)),
            },
            CS_INTERMISSION_START_TIME => ExtendedConfigstring::IntermissionStartTime(atoi(value)),
            CS_FILTERCAMS => ExtendedConfigstring::FilterCams(atoi(value) != 0),
            i if (CS_CUSTMOTD..(CS_CUSTMOTD + MAX_MOTDLINES)).contains(&i) => {
                ExtendedConfigstring::CustomMotd {
                    line: (i - CS_CUSTMOTD) as u8,
                    text: value.to_owned(),
                }
            }
            i if (CS_OID_DATA..(CS_OID_DATA + MAX_OID_TRIGGERS)).contains(&i) => {
                ExtendedConfigstring::OidData {
                    index: (i - CS_OID_DATA) as u8,
                    info: OidInfo::parse(value),
                }
            }
            _ => return None,
        })
    }

    /// Decode a single configstring entry `(index, value)`.
    #[must_use]
    pub fn decode(index: u16, value: &str) -> DecodedConfigstring {
        match index {
            CS_SERVERINFO => DecodedConfigstring::ServerInfo(InfoString::parse(value)),
            CS_SYSTEMINFO => DecodedConfigstring::SystemInfo(InfoString::parse(value)),
            CS_MESSAGE => DecodedConfigstring::MapMessage(value.to_owned()),
            CS_WARMUP => DecodedConfigstring::WarmupEndTime(value.trim().parse().unwrap_or(0)),
            CS_VOTE_TIME => DecodedConfigstring::VoteTime(value.trim().parse().unwrap_or(0)),
            CS_VOTE_STRING => DecodedConfigstring::VoteString(value.to_owned()),
            CS_VOTE_YES => DecodedConfigstring::VoteYes(value.trim().parse().unwrap_or(0)),
            CS_VOTE_NO => DecodedConfigstring::VoteNo(value.trim().parse().unwrap_or(0)),
            CS_GAME_VERSION => DecodedConfigstring::GameVersion(value.to_owned()),
            CS_LEVEL_START_TIME => {
                DecodedConfigstring::LevelStartTime(value.trim().parse().unwrap_or(0))
            }
            CS_INTERMISSION => {
                DecodedConfigstring::Intermission(value.trim().parse::<i32>().is_ok_and(|v| v != 0))
            }
            CS_MULTI_INFO => {
                let info = InfoString::parse(value);
                // 0 = Axis, 1 = Allies: ET:Legacy sends `d`, vanilla `etmain` `defender`.
                let defender = match info
                    .get("d")
                    .or_else(|| info.get("defender"))
                    .and_then(|v| v.parse::<i32>().ok())
                {
                    Some(1) => Team::Allies,
                    _ => Team::Axis,
                };
                let num_objectives = info
                    .get("numobjectives")
                    .or_else(|| info.get("o"))
                    .and_then(|v| v.parse::<u8>().ok())
                    .unwrap_or(0);
                DecodedConfigstring::MultiInfo {
                    defender,
                    num_objectives,
                }
            }
            CS_MULTI_MAPWINNER => {
                let info = InfoString::parse(value);
                // ET:Legacy sends `w`, vanilla `etmain` `winner` (`-1` = none yet).
                let winner = match info
                    .get("w")
                    .or_else(|| info.get("winner"))
                    .and_then(|v| v.parse::<i32>().ok())
                {
                    Some(0) => Some(Team::Axis),
                    Some(1) => Some(Team::Allies),
                    _ => None,
                };
                DecodedConfigstring::MapWinner(winner)
            }
            CS_WOLFINFO => {
                let info = InfoString::parse(value);
                let gs = info
                    .get("gamestate")
                    .and_then(|v| v.parse::<i32>().ok())
                    .map(GameStateKind::from_i32)
                    .unwrap_or(GameStateKind::Playing);
                // Neither server puts the wave offsets here; they come from `CS_REINFSEEDS`
                // ([`parse_reinforcement_seeds`]).
                DecodedConfigstring::WolfInfo {
                    game_state: gs,
                    axis_offset_ms: None,
                    allies_offset_ms: None,
                }
            }
            CS_MAIN_AXIS_OBJECTIVE => {
                DecodedConfigstring::MainAxisObjective(value.trim().parse().unwrap_or(0))
            }
            CS_SHADERSTATE => DecodedConfigstring::ShaderState(value.to_owned()),
            CS_TEAMRESTRICTIONS => {
                DecodedConfigstring::TeamRestrictions(TeamRestrictions::parse(value))
            }
            CS_UPGRADERANGE => DecodedConfigstring::UpgradeRange(parse_upgrade_range(value)),
            CS_ETPRO_FORCECVAR => DecodedConfigstring::EtproForceCvar(value.to_owned()),
            CS_ETPRO_CLASSLIMITS => DecodedConfigstring::EtproClassLimits(value.to_owned()),
            CS_CONFIGNAME => DecodedConfigstring::ConfigName(value.to_owned()),
            CS_VERSIONINFO => DecodedConfigstring::VersionInfo(value.to_owned()),
            CS_CHARGETIMES => DecodedConfigstring::ChargeTimes(parse_charge_times(value)),
            i if (CS_TAGCONNECTS..(CS_TAGCONNECTS + MAX_TAGCONNECTS)).contains(&i) => {
                match parse_tag_connect(value) {
                    Some((entity_num, tag_parent, tag_name)) => DecodedConfigstring::TagConnect {
                        entity_num,
                        tag_parent,
                        tag_name,
                    },
                    None => DecodedConfigstring::Other {
                        index: i,
                        value: value.to_owned(),
                    },
                }
            }
            CS_SCREENFADE => DecodedConfigstring::ScreenFade(ScreenFade::parse(value)),
            CS_TARGETEFFECT => DecodedConfigstring::TargetEffect(value.trim().to_owned()),
            i if (CS_DLIGHTS..(CS_DLIGHTS + MAX_DLIGHT_CONFIGSTRINGS)).contains(&i) => {
                DecodedConfigstring::Dlight {
                    slot: i - CS_DLIGHTS,
                    style: DlightStyle::parse(value),
                }
            }
            i if (CS_SHADERS..(CS_SHADERS + MAX_CS_SHADERS)).contains(&i) => {
                DecodedConfigstring::Shader {
                    index: usize::from(i - CS_SHADERS),
                    name: value.to_owned(),
                }
            }
            CS_MAIN_ALLIES_OBJECTIVE => {
                DecodedConfigstring::MainAlliesObjective(value.trim().parse().unwrap_or(0))
            }
            i if (CS_MODELS..(CS_MODELS + MAX_MODELS)).contains(&i) => DecodedConfigstring::Model {
                index: usize::from(i - CS_MODELS),
                path: value.to_owned(),
            },
            i if (CS_SOUNDS..(CS_SOUNDS + MAX_SOUNDS)).contains(&i) => DecodedConfigstring::Sound {
                index: usize::from(i - CS_SOUNDS),
                path: value.to_owned(),
            },
            i if (CS_PLAYERS..(CS_PLAYERS + MAX_CLIENTS)).contains(&i) => {
                let client_num = i32::from(i - CS_PLAYERS);
                DecodedConfigstring::Player {
                    client_num,
                    info: PlayerInfo::parse_configstring(client_num, value),
                }
            }
            i if (CS_PLAYERS_EXT..(CS_PLAYERS_EXT + 64)).contains(&i) => {
                let client_num = 64 + i32::from(i - CS_PLAYERS_EXT);
                DecodedConfigstring::Player {
                    client_num,
                    info: PlayerInfo::parse_configstring(client_num, value),
                }
            }
            i if (CS_MULTI_SPAWNTARGETS..(CS_MULTI_SPAWNTARGETS + MAX_MULTI_SPAWNTARGETS))
                .contains(&i) =>
            {
                let slot = (i - CS_MULTI_SPAWNTARGETS) as u8;
                // `CG_ParseSpawns`: the name is `s` (ET:Legacy) / `spawn_targ` (vanilla); `t` is
                // the team with bit `256` flagging a disabled spawn (`cg_commandmap.c`).
                let info = InfoString::parse(value);
                let spawn = info
                    .get("s")
                    .or_else(|| info.get("spawn_targ"))
                    .filter(|name| !name.is_empty())
                    .map(|name| {
                        let t = atoi(info.get("t").unwrap_or(""));
                        SpawnPointInfo {
                            index: slot + 1,
                            name: name.to_owned(),
                            team: Team::from_i32(t & 0xF),
                            active: t & SPAWN_DISABLED_FLAG == 0,
                            origin: parse_origin_fields(&info),
                        }
                    });
                DecodedConfigstring::SpawnTarget { index: slot, spawn }
            }
            i if (CS_OID_TRIGGERS..(CS_OID_TRIGGERS + MAX_OID_TRIGGERS)).contains(&i) => {
                DecodedConfigstring::OidTrigger {
                    index: (i - CS_OID_TRIGGERS) as u8,
                    name: value.to_owned(),
                }
            }
            i if (CS_OID_DATA..(CS_OID_DATA + MAX_OID_TRIGGERS)).contains(&i) => {
                // `CG_ParseOIDInfo`: `e`, `o`, `cix` / `cia`, `n`, `x` / `y` / `z` and the
                // `trigger_objective_info` spawnflags `s` (`AXIS_OBJECTIVE`, `ALLIED_OBJECTIVE`,
                // `OBJECTIVE_DESTROYED`); there is no stage key.
                let info = InfoString::parse(value);
                let spawnflags = atoi(info.get("s").unwrap_or(""));
                let owner = match spawnflags & (OID_AXIS_OBJECTIVE | OID_ALLIED_OBJECTIVE) {
                    OID_AXIS_OBJECTIVE => Team::Axis,
                    OID_ALLIED_OBJECTIVE => Team::Allies,
                    _ => Team::Free,
                };
                let state = if spawnflags & OID_OBJECTIVE_DESTROYED != 0 {
                    ObjectiveState::Destroyed
                } else {
                    ObjectiveState::Active
                };
                DecodedConfigstring::OidData {
                    index: (i - CS_OID_DATA) as u8,
                    owner,
                    origin: parse_origin_fields(&info).unwrap_or(Vec3::ZERO),
                    state,
                    stage: 0,
                }
            }
            i if (CS_FIRETEAMS..(CS_FIRETEAMS + MAX_FIRETEAMS)).contains(&i) => {
                let id = (i - CS_FIRETEAMS) as u8;
                DecodedConfigstring::Fireteam {
                    id,
                    fireteam: parse_fireteam_configstring(id, value),
                }
            }
            i if (CS_FIRETEAMS_EXT..(CS_FIRETEAMS_EXT + MAX_FIRETEAMS_EXT)).contains(&i)
                && looks_like_fireteam_configstring(value) =>
            {
                let id = (MAX_FIRETEAMS + (i - CS_FIRETEAMS_EXT)) as u8;
                DecodedConfigstring::Fireteam {
                    id,
                    fireteam: parse_fireteam_configstring(id, value),
                }
            }
            _ => DecodedConfigstring::Other {
                index,
                value: value.to_owned(),
            },
        }
    }
}

fn parse_origin_fields(info: &InfoString) -> Option<Vec3> {
    let x = info.get("x").and_then(|v| v.parse::<f32>().ok())?;
    let y = info.get("y").and_then(|v| v.parse::<f32>().ok())?;
    let z = info
        .get("z")
        .and_then(|v| v.parse::<f32>().ok())
        .unwrap_or(0.0);
    Some(Vec3::new(x, y, z))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_extended_native_player_slots_without_colliding_with_spawns() {
        let cs = r"\n\^2NativeSlot\t\2\c\2\r\3";
        match ConfigstringDecoder::decode(CS_PLAYERS_EXT, cs) {
            DecodedConfigstring::Player {
                client_num,
                info: Some(p),
            } => {
                assert_eq!(client_num, 64);
                assert_eq!(p.clean_name, "NativeSlot");
                assert_eq!(p.team, Team::Allies);
                assert_eq!(p.class, PlayerClass::Engineer);
            }
            other => panic!("unexpected decode for CS_PLAYERS_EXT: {other:?}"),
        }

        match ConfigstringDecoder::decode(CS_PLAYERS_EXT + 63, r"\n\Slot127\t\1\c\0") {
            DecodedConfigstring::Player {
                client_num,
                info: Some(p),
            } => {
                assert_eq!(client_num, 127);
                assert_eq!(p.clean_name, "Slot127");
                assert_eq!(p.team, Team::Axis);
            }
            other => panic!("unexpected decode for CS_PLAYERS_EXT + 63: {other:?}"),
        }

        match ConfigstringDecoder::decode(CS_PLAYERS_EXT + 5, "") {
            DecodedConfigstring::Player { client_num, info } => {
                assert_eq!(client_num, 69);
                assert!(info.is_none());
            }
            other => panic!("unexpected clear decode for CS_PLAYERS_EXT + 5: {other:?}"),
        }

        // Index 753 (`CS_PLAYERS + 64`) remains `CS_MULTI_SPAWNTARGETS`, never a player slot.
        assert!(matches!(
            ConfigstringDecoder::decode(CS_MULTI_SPAWNTARGETS, r"\s\Depot\t\1"),
            DecodedConfigstring::SpawnTarget { index: 0, .. }
        ));
    }

    #[test]
    fn decodes_128_bit_and_16_per_team_native_fireteams_preserving_classic_compat() {
        // Stock Classic 16-hex-digit 64-bit mask keeps classic callsigns ("Able" / "Dog" / "Dora").
        let classic_raw = r"\id\3\l\32\p\1\c\0000000100000004";
        let classic_axis =
            parse_fireteam_configstring_for(0, classic_raw, |c| (c == 32).then_some(Team::Axis))
                .expect("classic axis fireteam");
        assert_eq!(classic_axis.name, "Dora");
        assert_eq!(classic_axis.members, vec![2, 32]);
        assert!(classic_axis.private);

        let classic_allies = parse_fireteam_configstring(0, classic_raw).expect("classic allies");
        assert_eq!(classic_allies.name, "Dog");
        assert_eq!(classic_allies.members, vec![2, 32]);

        // Native 32-hex-digit 128-bit mask covers client slots `0..128` (bits 2, 32, 64, 127).
        let native_mask = "80000000000000010000000100000004";
        assert_eq!(
            decode_fireteam_member_mask(native_mask),
            vec![2, 32, 64, 127]
        );

        // Expanded Native fireteam slot 31 (16th Allies fireteam = "Papa", leader slot 127).
        let native_raw = format!(r"\id\31\l\127\p\0\c\{native_mask}");
        match ConfigstringDecoder::decode(CS_FIRETEAMS_EXT + 19, &native_raw) {
            DecodedConfigstring::Fireteam {
                id,
                fireteam: Some(ft),
            } => {
                assert_eq!(id, 31);
                assert_eq!(ft.id, 31);
                assert_eq!(ft.name, "Papa");
                assert_eq!(ft.leader_client_num, 127);
                assert_eq!(ft.members, vec![2, 32, 64, 127]);
            }
            other => panic!("unexpected Native fireteam decode: {other:?}"),
        }

        // Expanded Native Axis fireteam 15 ("Paula") resolves properly via leader team lookup.
        let axis_raw = format!(r"\id\15\l\100\p\1\c\{native_mask}");
        let axis_16th =
            parse_fireteam_configstring_for(15, &axis_raw, |c| (c == 100).then_some(Team::Axis))
                .expect("16th Axis fireteam");
        assert_eq!(axis_16th.name, "Paula");
        assert_eq!(axis_16th.team, Team::Axis);
        assert!(axis_16th.private);

        // Disbanded extended slot decodes to `Fireteam { fireteam: None }`.
        assert!(matches!(
            ConfigstringDecoder::decode(CS_FIRETEAMS_EXT, r"\id\-1"),
            DecodedConfigstring::Fireteam {
                id: 12,
                fireteam: None,
            }
        ));

        // Plain `CS_STRINGS` popup text in the shared upper range stays `Other`.
        assert!(matches!(
            ConfigstringDecoder::decode(CS_FIRETEAMS_EXT + 2, "the Radar Parts"),
            DecodedConfigstring::Other { .. }
        ));

        // Untrusted non-ASCII / truncated masks never panic.
        assert!(decode_fireteam_member_mask("🔥🔥🔥").is_empty());
        assert!(decode_fireteam_member_mask("").is_empty());
    }
}
