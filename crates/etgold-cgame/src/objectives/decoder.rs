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
    /// `CS_FIRETEAMS + offset`.
    Fireteam {
        /// Fireteam slot (`0..11`).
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

/// `MAX_REINFSEEDS`.
pub const MAX_REINFSEEDS: usize = 8;
/// `REINF_BLUEDELT`: Allies seed-index shift in the first `CS_REINFSEEDS` token.
pub const REINF_BLUEDELT: u32 = 3;
/// `REINF_REDDELT`: Axis seed-index shift in the second `CS_REINFSEEDS` token.
pub const REINF_REDDELT: u32 = 2;
/// `aReinfSeeds` (`bg_misc.c`, identical in vanilla and ET:Legacy).
pub const REINF_SEEDS: [i32; MAX_REINFSEEDS] = [11, 3, 13, 7, 2, 5, 1, 17];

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
        Some(atoi(raw) / REINF_SEEDS[j] * 1000)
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
                    fireteam: FireteamInfo::parse_configstring(id, value),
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
}
