//! Stateless configstring decoding ([`ConfigstringDecoder`]) and extended objective config state.

use std::collections::BTreeMap;

use etgold_cvar::{InfoString, c_atoi};
use glam::Vec3;
use serde::{Deserialize, Serialize};

use super::{
    CS_ALLIED_MAPS_XP, CS_AXIS_MAPS_XP, CS_CHARGETIMES, CS_CONFIGNAME, CS_CONSTRUCTION_NAMES,
    CS_CUSTMOTD, CS_DLIGHTS, CS_FILTERCAMS, CS_FIRETEAMS, CS_GAME_VERSION, CS_INTERMISSION,
    CS_INTERMISSION_START_TIME, CS_LEVEL_START_TIME, CS_MAIN_ALLIES_OBJECTIVE,
    CS_MAIN_AXIS_OBJECTIVE, CS_MESSAGE, CS_MODELS, CS_MULTI_INFO, CS_MULTI_MAPWINNER,
    CS_MULTI_OBJECTIVE, CS_MULTI_SPAWNTARGETS, CS_OID_DATA, CS_OID_TRIGGERS, CS_PLAYERS,
    CS_ROUNDSCORES1, CS_ROUNDSCORES2, CS_SCREENFADE, CS_SCRIPT_MOVER_NAMES, CS_SERVERINFO,
    CS_SHADERS, CS_SHADERSTATE, CS_SOUNDS, CS_SYSTEMINFO, CS_TAGCONNECTS, CS_TARGETEFFECT,
    CS_TEAMRESTRICTIONS, CS_UPGRADERANGE, CS_VERSIONINFO, CS_VOTE_NO, CS_VOTE_STRING, CS_VOTE_TIME,
    CS_VOTE_YES, CS_WARMUP, CS_WOLFINFO, CampaignMapsXp, DlightStyle, FireteamInfo, GameStateKind,
    MAX_CLIENTS, MAX_CS_SHADERS, MAX_DLIGHT_CONFIGSTRINGS, MAX_FIRETEAMS, MAX_MAPS_PER_CAMPAIGN,
    MAX_MODELS, MAX_MOTDLINES, MAX_MULTI_SPAWNTARGETS, MAX_OID_TRIGGERS, MAX_SOUNDS,
    MAX_TAGCONNECTS, MultiObjectiveStatus, OID_ALLIED_OBJECTIVE, OID_AXIS_OBJECTIVE,
    OID_OBJECTIVE_DESTROYED, ObjectiveState, OidInfo, PlayerInfo, SPAWN_DISABLED_FLAG, ScreenFade,
    SkillLevelTable, SpawnPointInfo, TeamRestrictions, parse_charge_times, parse_entity_names,
    parse_tag_connect, parse_team_maps_xp, parse_upgrade_range,
};
use crate::classes::{ClassChargeConfig, SK_NUM_SKILLS, Team};

/// Semantic update emitted by [`ConfigstringDecoder::decode`].
#[derive(Debug, Clone, PartialEq)]
pub enum DecodedConfigstring {
    /// `CS_SERVERINFO` (`0`) parsed.
    ServerInfo(InfoString),
    /// `CS_SYSTEMINFO` (`1`) parsed.
    SystemInfo(InfoString),
    MapMessage(String),
    WarmupEndTime(i32),
    VoteTime(i32),
    VoteString(String),
    VoteYes(i32),
    VoteNo(i32),
    GameVersion(String),
    LevelStartTime(i32),
    Intermission(bool),
    MultiInfo {
        /// Defending team.
        defender: Team,
        /// Number of map objectives.
        num_objectives: u8,
    },
    MapWinner(Option<Team>),
    WolfInfo {
        /// Match game state.
        game_state: GameStateKind,
        /// Axis reinforcement offset in ms (if present).
        axis_offset_ms: Option<i32>,
        /// Allies reinforcement offset in ms (if present).
        allies_offset_ms: Option<i32>,
    },
    MainAxisObjective(u8),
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
    /// `CS_PLAYERS + client_num`.
    Player {
        /// Client slot (`0..63`).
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
    TeamRestrictions(TeamRestrictions),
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

/// Configstrings that [`ConfigstringDecoder::decode`] still reports as
/// [`DecodedConfigstring::Other`] (or, for `CS_OID_DATA`, only partially), decoded in full by
/// [`ConfigstringDecoder::decode_extended`].
#[derive(Debug, Clone, PartialEq)]
pub enum ExtendedConfigstring {
    MultiObjective(MultiObjectiveStatus),
    /// `CS_ROUNDSCORES1` (Axis) / `CS_ROUNDSCORES2` (Allies): bitmask of campaign maps won
    /// (`g_axiswins` / `g_alliedwins`, bit `i` = map `i`; `cg.teamWonRounds`).
    RoundScores {
        /// Team the mask belongs to.
        team: Team,
        /// Won-maps bitmask.
        won_maps: i32,
    },
    /// `CS_SCRIPT_MOVER_NAMES` (`28`): `script_mover` `description` by entity number.
    ScriptMoverNames(BTreeMap<i32, String>),
    /// `CS_CONSTRUCTION_NAMES` (`29`): constructible marker `description` by entity number.
    ConstructionNames(BTreeMap<i32, String>),
    /// `CS_AXIS_MAPS_XP` / `CS_ALLIED_MAPS_XP` (`34` / `35`).
    TeamMapsXp {
        /// Team the table belongs to.
        team: Team,
        /// `[map][skill]` XP.
        xp: Box<CampaignMapsXp>,
    },
    /// `CS_INTERMISSION_START_TIME` (`36`): server time intermission began
    /// (`cgs.intermissionStartTime`).
    IntermissionStartTime(i32),
    /// `CS_FILTERCAMS` (`39`): `g_filtercams` (`cg.filtercams`).
    FilterCams(bool),
    /// `CS_CUSTMOTD + line` (`905..911`): `server_motd0..5`.
    CustomMotd {
        /// Line (`0..MAX_MOTDLINES`).
        line: u8,
        /// Line text (empty when unset).
        text: String,
    },
    /// `CS_OID_DATA + index`: full `oidInfo_t` (`None` when cleared).
    OidData {
        /// Objective index (`0..MAX_OID_TRIGGERS`).
        index: u8,
        /// Decoded entry.
        info: Option<OidInfo>,
    },
}

/// Objective / campaign / name-table configstring state kept beside
/// [`crate::state::CGameState`] (applied via [`Self::apply_configstring`] for every
/// configstring).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ObjectiveConfigState {
    pub multi_objective: MultiObjectiveStatus,
    /// `[Axis, Allies]` won-campaign-maps bitmasks (`CS_ROUNDSCORES1` / `2`).
    pub won_maps: [i32; 2],
    pub script_mover_names: BTreeMap<i32, String>,
    pub construction_names: BTreeMap<i32, String>,
    pub axis_maps_xp: CampaignMapsXp,
    pub allied_maps_xp: CampaignMapsXp,
    /// `CS_INTERMISSION_START_TIME` (`0` when unset).
    pub intermission_start_time_ms: i32,
    pub filter_cams: bool,
    /// `CS_CUSTMOTD + 0..6`.
    pub custom_motd: [String; MAX_MOTDLINES as usize],
    /// Full `CS_OID_DATA` entries by objective index.
    pub oid_info: BTreeMap<u8, OidInfo>,
}

impl ObjectiveConfigState {
    /// Decode and apply `(index, value)`; returns `true` when the index is one of
    /// [`ExtendedConfigstring`]'s.
    pub fn apply_configstring(&mut self, index: u16, value: &str) -> bool {
        let Some(decoded) = ConfigstringDecoder::decode_extended(index, value) else {
            return false;
        };
        match decoded {
            ExtendedConfigstring::MultiObjective(status) => self.multi_objective = status,
            ExtendedConfigstring::RoundScores { team, won_maps } => {
                self.won_maps[usize::from(team == Team::Allies)] = won_maps;
            }
            ExtendedConfigstring::ScriptMoverNames(names) => self.script_mover_names = names,
            ExtendedConfigstring::ConstructionNames(names) => self.construction_names = names,
            ExtendedConfigstring::TeamMapsXp { team, xp } => match team {
                Team::Allies => self.allied_maps_xp = *xp,
                _ => self.axis_maps_xp = *xp,
            },
            ExtendedConfigstring::IntermissionStartTime(t) => self.intermission_start_time_ms = t,
            ExtendedConfigstring::FilterCams(on) => self.filter_cams = on,
            ExtendedConfigstring::CustomMotd { line, text } => {
                if let Some(slot) = self.custom_motd.get_mut(usize::from(line)) {
                    *slot = text;
                }
            }
            ExtendedConfigstring::OidData { index, info } => match info {
                Some(info) => {
                    self.oid_info.insert(index, info);
                }
                None => {
                    self.oid_info.remove(&index);
                }
            },
        }
        true
    }

    /// Display name of a `script_mover` / constructible marker under the crosshair
    /// (`CG_DrawCrosshairNames`): movers first, then construction names.
    #[must_use]
    pub fn entity_display_name(&self, entity_num: i32) -> Option<&str> {
        self.script_mover_names
            .get(&entity_num)
            .or_else(|| self.construction_names.get(&entity_num))
            .map(String::as_str)
    }

    /// Winner of campaign map `map` (`cg_debriefing.c`: Axis bit checked first).
    #[must_use]
    pub fn campaign_map_winner(&self, map: usize) -> Option<Team> {
        let bit = 1_i32.checked_shl(u32::try_from(map).ok()?)?;
        if self.won_maps[0] & bit != 0 {
            Some(Team::Axis)
        } else if self.won_maps[1] & bit != 0 {
            Some(Team::Allies)
        } else {
            None
        }
    }

    /// Campaign maps won by `[Axis, Allies]` over the first `map_count` maps.
    #[must_use]
    pub fn campaign_wins(&self, map_count: usize) -> [usize; 2] {
        (0..map_count.min(MAX_MAPS_PER_CAMPAIGN)).fold([0, 0], |mut acc, map| {
            match self.campaign_map_winner(map) {
                Some(Team::Axis) => acc[0] += 1,
                Some(Team::Allies) => acc[1] += 1,
                _ => {}
            }
            acc
        })
    }

    /// Total campaign XP per skill for `team` (summed over maps).
    #[must_use]
    pub fn team_campaign_xp(&self, team: Team) -> [i32; SK_NUM_SKILLS] {
        let table = match team {
            Team::Allies => &self.allied_maps_xp,
            _ => &self.axis_maps_xp,
        };
        let mut total = [0_i32; SK_NUM_SKILLS];
        for map in table {
            for (sum, xp) in total.iter_mut().zip(map) {
                *sum = sum.saturating_add(*xp);
            }
        }
        total
    }

    /// Custom MOTD lines up to the first empty one (`CG_createMOTDWindow`).
    pub fn motd_lines(&self) -> impl Iterator<Item = &str> {
        self.custom_motd
            .iter()
            .map(String::as_str)
            .take_while(|line| !line.is_empty())
    }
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
                won_maps: c_atoi(value),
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
            CS_INTERMISSION_START_TIME => {
                ExtendedConfigstring::IntermissionStartTime(c_atoi(value))
            }
            CS_FILTERCAMS => ExtendedConfigstring::FilterCams(c_atoi(value) != 0),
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
                        let t = c_atoi(info.get("t").unwrap_or(""));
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
                let spawnflags = c_atoi(info.get("s").unwrap_or(""));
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
