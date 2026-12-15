//! Configstring-derived objective state: OID triggers, multi-objective status, screen fade,
//! dlight styles and campaign tables ([`ObjectiveConfigState`]).

use super::*;

/// `CS_MULTI_SPAWNTARGETS` `t` bit marking a disabled spawn point (`team_WOLF_objective`).
pub const SPAWN_DISABLED_FLAG: i32 = 256;
/// `trigger_objective_info` spawnflag `AXIS_OBJECTIVE` (`CS_OID_DATA` `s`).
pub const OID_AXIS_OBJECTIVE: i32 = 1;
/// `trigger_objective_info` spawnflag `ALLIED_OBJECTIVE` (`CS_OID_DATA` `s`).
pub const OID_ALLIED_OBJECTIVE: i32 = 2;
/// `OBJECTIVE_DESTROYED` spawnflag set when the objective is blown (`CS_OID_DATA` `s`).
pub const OID_OBJECTIVE_DESTROYED: i32 = 4;
/// `trigger_objective_info` spawnflag `TANK` (`CS_OID_DATA` `s`).
pub const OID_TANK: i32 = 8;
/// `trigger_objective_info` spawnflag `IS_OBJECTIVE` (`CS_OID_DATA` `s`).
pub const OID_IS_OBJECTIVE: i32 = 16;
/// `trigger_objective_info` spawnflag `IS_HEALTHAMMOCABINET` (`CS_OID_DATA` `s`).
pub const OID_IS_HEALTHAMMOCABINET: i32 = 32;
/// `trigger_objective_info` spawnflag `IS_COMMANDPOST` (`CS_OID_DATA` `s`).
pub const OID_IS_COMMANDPOST: i32 = 64;

/// `CS_SCREENFADE`: `"alpha startTime duration"` (`cgs.fadeAlpha`, `cgs.fadeStartTime`,
/// `cgs.fadeDuration`); the fade colour is always black.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct ScreenFade {
    /// Target alpha `0.0..=1.0` (`Q_atof`).
    pub alpha: f32,
    /// Server time the fade starts (ms).
    pub start_time: i32,
    /// Fade duration (ms).
    pub duration: i32,
}

impl ScreenFade {
    /// `CG_ParseScreenFade` (`COM_Parse` tokens; missing tokens read as `0`).
    #[must_use]
    pub fn parse(value: &str) -> Self {
        let mut tokens = value.split_whitespace();
        let alpha = atof(tokens.next().unwrap_or_default());
        let mut int = || {
            tokens
                .next()
                .and_then(|t| t.parse::<i32>().ok())
                .unwrap_or(0)
        };
        let start_time = int();
        let duration = int();
        Self {
            alpha,
            start_time,
            duration,
        }
    }
}

/// One `CS_DLIGHTS` light style: `"entNum styleString offset soundId attenuation"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DlightStyle {
    /// Entity carrying the light (`cg_entities[entnum].dl_stylestring`).
    pub entity_num: i32,
    /// Style characters (`'a'` dark .. `'z'` bright, one per 100 ms), already shifted by the
    /// attenuation and clamped to `a..=z`.
    pub style: String,
    /// Starting frame in the style string (`dl_frame`).
    pub offset: i32,
    /// `CS_SOUNDS` index played as the style wraps (`dl_sound`, `0` = none).
    pub sound: i32,
    /// Attenuation / amplification added to every style character (`dl_atten`).
    pub atten: i32,
}

impl DlightStyle {
    /// Parse one `CS_DLIGHTS` string (`CG_SetupDlightstyles`); `None` when empty or the entity
    /// number is out of range.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        let mut tokens = value.split_whitespace();
        let entity_num = tokens.next()?.parse::<i32>().ok()?;
        if !(0..MAX_GENTITIES).contains(&entity_num) {
            return None;
        }
        let raw = tokens.next().unwrap_or_default();
        let mut int = || {
            tokens
                .next()
                .and_then(|t| t.parse::<i32>().ok())
                .unwrap_or(0)
        };
        let offset = int();
        let sound = int();
        let atten = int();
        let style = raw
            .bytes()
            .map(|c| (i32::from(c) + atten).clamp(i32::from(b'a'), i32::from(b'z')) as u8)
            .map(char::from)
            .collect();
        Some(Self {
            entity_num,
            style,
            offset,
            sound,
            atten,
        })
    }
}

/// `MAX_MAPS_PER_CAMPAIGN` (`bg_public.h`).
pub const MAX_MAPS_PER_CAMPAIGN: usize = 10;
/// `MAX_OBJECTIVES` (`bg_public.h`): `CS_MULTI_OBJECTIVE` keys `x1..x8` / `a1..a8`.
pub const MAX_OBJECTIVES: usize = 8;

/// One `CS_MULTI_OBJECTIVE` entry (`G_ScriptAction_ObjectiveStatus`: `0` default, `1`
/// complete, `2` failed).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ObjectiveStatus {
    /// Not yet resolved (`0`, or the key is absent).
    #[default]
    Default,
    /// Objective accomplished (`1`).
    Complete,
    /// Objective failed (`2`).
    Failed,
}

impl ObjectiveStatus {
    /// `Q_atoi(Info_ValueForKey(cs, "x<N>"))` → status.
    #[must_use]
    pub fn from_i32(v: i32) -> Self {
        match v {
            1 => Self::Complete,
            2 => Self::Failed,
            _ => Self::Default,
        }
    }
}

/// `CS_MULTI_OBJECTIVE` (`15`): per-team limbo objective status (`x<N>` Axis, `a<N>` Allies,
/// `N = 1..=MAX_OBJECTIVES`; `cg_limbopanel.c` / `cg_info.c`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MultiObjectiveStatus {
    /// Axis objective status, objective `N` at index `N - 1`.
    pub axis: [ObjectiveStatus; MAX_OBJECTIVES],
    /// Allied objective status.
    pub allies: [ObjectiveStatus; MAX_OBJECTIVES],
}

impl MultiObjectiveStatus {
    /// Decode the `CS_MULTI_OBJECTIVE` info string.
    #[must_use]
    pub fn parse(value: &str) -> Self {
        let info = InfoString::parse(value);
        let read = |prefix: char| {
            std::array::from_fn(|i| {
                ObjectiveStatus::from_i32(atoi(
                    info.get(&format!("{prefix}{}", i + 1)).unwrap_or(""),
                ))
            })
        };
        Self {
            axis: read('x'),
            allies: read('a'),
        }
    }

    /// Status of 0-based objective `index` for `team` (`Default` for spectators / out of range).
    #[must_use]
    pub fn status(&self, team: Team, index: usize) -> ObjectiveStatus {
        let table = match team {
            Team::Axis => &self.axis,
            Team::Allies => &self.allies,
            Team::Spectator | Team::Free => return ObjectiveStatus::Default,
        };
        table.get(index).copied().unwrap_or_default()
    }
}

/// Optional ETGold objective guidance carried in the existing OID info string.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum ObjectiveHint {
    /// Locked, completed or currently carried.
    Inactive,
    /// Construction site.
    Build,
    /// Intact demolition target.
    Destroy,
    /// Completed construction that can still be destroyed by the opposing team.
    Built,
    /// Dropped carryable that defenders can return.
    Dropped,
    /// Collect a carryable.
    Pickup,
    /// Delivery point.
    Deliver,
    /// Instant capture on touch, with a spherical radius in map units.
    Flag(f32),
}

/// Full `CS_OID_DATA` entry (`oidInfo_t`, `CG_ParseOIDInfo`). Absent keys keep the reference's
/// memset defaults (`0`, empty name, no custom image).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OidInfo {
    /// Authored native objective ID. A slot may be reused for a later stage's flag.
    #[serde(default)]
    pub native_id: Option<String>,
    /// An engineer has made partial progress on this native objective.
    #[serde(default)]
    pub under_construction: bool,
    /// Absent for classic maps and servers without native objective guidance.
    #[serde(default)]
    pub hint: Option<ObjectiveHint>,
    /// Native objective alert (planting team, server deadline in ms, position).
    #[serde(default)]
    pub armed: Option<(Team, i32, Vec3)>,
    /// Clients currently carrying an item accepted at this destination.
    #[serde(default)]
    pub couriers: Vec<i32>,
    /// Optional compact label, explicit compass priority and badge suppression.
    #[serde(default)]
    pub hud_label: Option<String>,
    /// None inherits the viewer-specific objective priority.
    #[serde(default)]
    pub hud_primary: Option<bool>,
    /// Hide the projected marker while keeping map and capture feedback.
    #[serde(default)]
    pub hide_marker: bool,
    /// `e`: entity number of the objective's target (`entityNum`).
    pub entity_num: i32,
    /// `o`: objective flags (`objflags`, e.g. `CONSTRUCTIBLE_*` / `OBJECTIVE_*` bits).
    pub objflags: i32,
    /// `s`: `trigger_objective_info` spawnflags.
    pub spawnflags: i32,
    /// `cix`: `CS_SHADERS` index of the Axis custom command-map icon.
    pub custom_image_axis: Option<i32>,
    /// `cia`: `CS_SHADERS` index of the Allied custom command-map icon.
    pub custom_image_allies: Option<i32>,
    /// `n`: display name (`track`).
    pub name: String,
    /// `x` / `y` / `z` origin (integer `Q_atoi` units, Z-up).
    pub origin: Vec3,
}

impl OidInfo {
    /// Decode a `CS_OID_DATA + i` string; `None` when cleared (`!info || !*info`).
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        if value.is_empty() {
            return None;
        }
        let info = InfoString::parse(value);
        let int = |key: &str| info.get(key).filter(|v| !v.is_empty()).map(atoi);
        Some(Self {
            native_id: info
                .get("eg_id")
                .filter(|id| {
                    (1..=48).contains(&id.len())
                        && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
                })
                .map(str::to_owned),
            under_construction: info.get("eg_work") == Some("1"),
            hint: match info.get("eg_hud") {
                Some("inactive") => Some(ObjectiveHint::Inactive),
                Some("build") => Some(ObjectiveHint::Build),
                Some("destroy") => Some(ObjectiveHint::Destroy),
                Some("built") => Some(ObjectiveHint::Built),
                Some("dropped") => Some(ObjectiveHint::Dropped),
                Some("pickup") => Some(ObjectiveHint::Pickup),
                Some("deliver") => Some(ObjectiveHint::Deliver),
                Some("flag") => info
                    .get("eg_radius")
                    .and_then(|v| v.parse::<f32>().ok())
                    .filter(|r| (16.0..=1024.0).contains(r))
                    .map(ObjectiveHint::Flag),
                _ => None,
            },
            armed: info.get("eg_armed").and_then(|value| {
                let mut fields = value.split_ascii_whitespace();
                let team = Team::from_i32(fields.next()?.parse().ok()?);
                let end = fields.next()?.parse::<i32>().ok()?;
                let mut coord = || {
                    let v = fields.next()?.parse::<i32>().ok()?;
                    (-40000..=40000).contains(&v).then_some(v as f32)
                };
                let pos = Vec3::new(coord()?, coord()?, coord()?);
                (matches!(team, Team::Axis | Team::Allies) && end > 0).then_some((team, end, pos))
            }),
            couriers: info
                .get("eg_couriers")
                .unwrap_or_default()
                .split_ascii_whitespace()
                .take(128)
                .filter_map(|s| s.parse::<i32>().ok().filter(|i| (0..128).contains(i)))
                .collect(),
            hud_label: info
                .get("eg_label")
                .map(|s| {
                    s.chars()
                        .filter(|c| !c.is_control())
                        .take(24)
                        .collect::<String>()
                })
                .filter(|s| !s.trim().is_empty()),
            hud_primary: match info.get("eg_primary") {
                Some("1") => Some(true),
                Some("0") => Some(false),
                _ => None,
            },
            hide_marker: info.get("eg_marker") == Some("0"),
            entity_num: int("e").unwrap_or(0),
            objflags: int("o").unwrap_or(0),
            spawnflags: int("s").unwrap_or(0),
            custom_image_axis: int("cix"),
            custom_image_allies: int("cia"),
            name: info.get("n").unwrap_or("").to_owned(),
            origin: Vec3::new(
                int("x").unwrap_or(0) as f32,
                int("y").unwrap_or(0) as f32,
                int("z").unwrap_or(0) as f32,
            ),
        })
    }

    /// Returns `true` when this objective has been marked destroyed (`OID_OBJECTIVE_DESTROYED`).
    #[must_use]
    pub const fn is_destroyed(&self) -> bool {
        self.spawnflags & OID_OBJECTIVE_DESTROYED != 0
    }

    /// Returns `true` when this objective tracks a tank or escort vehicle (`OID_TANK`).
    #[must_use]
    pub const fn is_tank(&self) -> bool {
        self.spawnflags & OID_TANK != 0
    }

    /// Returns `true` when flagged as a mission objective (`OID_IS_OBJECTIVE`).
    #[must_use]
    pub const fn is_mission_objective(&self) -> bool {
        self.spawnflags & OID_IS_OBJECTIVE != 0
    }

    /// Returns `true` when this trigger marks a health/ammo cabinet (`OID_IS_HEALTHAMMOCABINET`).
    #[must_use]
    pub const fn is_cabinet(&self) -> bool {
        self.spawnflags & OID_IS_HEALTHAMMOCABINET != 0
    }

    /// Returns `true` when this trigger marks a command post (`OID_IS_COMMANDPOST`).
    #[must_use]
    pub const fn is_command_post(&self) -> bool {
        self.spawnflags & OID_IS_COMMANDPOST != 0
    }

    /// Returns `true` when `objflags` includes the bit for 1-based limbo objective `objective_num`
    /// (`1..=31`).
    #[must_use]
    pub const fn matches_objective_bit(&self, objective_num: u8) -> bool {
        if objective_num == 0 || objective_num > 31 {
            return false;
        }
        (self.objflags & (1_i32 << (objective_num - 1))) != 0
    }
}

/// Configstrings that [`ConfigstringDecoder::decode`] still reports as
/// [`DecodedConfigstring::Other`] (or, for `CS_OID_DATA`, only partially), decoded in full by
/// [`ConfigstringDecoder::decode_extended`].
#[derive(Debug, Clone, PartialEq)]
pub enum ExtendedConfigstring {
    /// `CS_MULTI_OBJECTIVE` (`15`).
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
    /// `CS_MULTI_OBJECTIVE`.
    pub multi_objective: MultiObjectiveStatus,
    /// `[Axis, Allies]` won-campaign-maps bitmasks (`CS_ROUNDSCORES1` / `2`).
    pub won_maps: [i32; 2],
    /// `CS_SCRIPT_MOVER_NAMES`.
    pub script_mover_names: BTreeMap<i32, String>,
    /// `CS_CONSTRUCTION_NAMES`.
    pub construction_names: BTreeMap<i32, String>,
    /// `CS_AXIS_MAPS_XP`.
    pub axis_maps_xp: CampaignMapsXp,
    /// `CS_ALLIED_MAPS_XP`.
    pub allied_maps_xp: CampaignMapsXp,
    /// `CS_INTERMISSION_START_TIME` (`0` when unset).
    pub intermission_start_time_ms: i32,
    /// `CS_FILTERCAMS`.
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
