//! Unified `CGameState` (scoreboard, fireteams, command map objectives, votes, class HUD state)
//! and [`CGameRuntime`] implementing [`CGameModule`] across interpolation, prediction, weapons,
//! events, and objectives for Issues #18, #23, #26, and #27.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use etgold_cvar::CmdArgs;
use etgold_net::{Gamestate, PlayerState, SNAPFLAG_SERVERCOUNT, Snapshot, TrajectoryType, UserCmd};
use etgold_physics::weapon::{
    WEAPON_TYPE_RIFLE, WEAPON_TYPE_RIFLENADE, WEAPON_TYPE_SCOPED, WEAPON_TYPE_SET,
};
use etgold_physics::{
    ChargeTimes, ClipMap, CompositeWorld, DynamicEntityCollider, EntityFlags, PERS_TEAM,
    PW_ADRENALINE, PmFlags, PmType, PmoveConfig, STAT_HEALTH, weapon_has_type,
};
use glam::Vec3;
use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::classes::{
    ClassChargeConfig, PlayerClass, Team, adrenaline_fov_boost_deg, primary_weapons_for,
};
use crate::engine_api::{
    CGameAudioEvent, CGameChatMessage, CGameError, CGameFrameInput, CGameHudAlert,
    CGameKillFeedEntry, CGameModule, CGameOutput, CGamePrompt, CGameRenderEvent, CGameShaderRemap,
    CGameVoiceChat, CGameXpGain, CHAN_ITEM, CHAN_WEAPON, ClientEngineApi, HudAlertChannel,
    PopupIcon, SOUND_RANGE_DEFAULT, VoiceChatMode,
};
use crate::events::{EntityEvent, EventContext, EventDispatcher, et_events_base, game_sound};
use crate::interp::{
    EF_FAKEBMODEL, EF_TELEPORT_BIT, InterpolatedEntity, SOLID_BMODEL, SnapshotInterpolator,
    carry_point_with_mover,
};
use crate::items::{ItemDef, ItemType, item_by_index_for};
use crate::lightstyles::{DLIGHT_STYLE_RADIUS, LightStyles, ScreenFadeState};
use crate::locations::{LOC_TCHAT, MapLocations};
use crate::objectives::{
    ActiveVote, CS_CHARACTERS, CS_SHADERSTATE, CS_SKINS, CS_STRINGS, ConfigstringDecoder,
    DecodedConfigstring, DlightStyle, FireteamInfo, GT_WOLF_LMS, GameStateKind, MAX_CHARACTERS,
    MAX_CLIENTS, MAX_CS_SKINS, MAX_CSSTRINGS, MapEntityInfo, MatchInfo, ObjectiveConfigState,
    ObjectiveMarker, ObjectiveState, PlayerInfo, ScoreEntry, ScreenFade, SkillLevelTable,
    SpawnPointInfo, TeamInfoEntry, TeamRestrictions, VOTE_DURATION_MS, c_atof, c_atoi,
    chat_localized, parse_map_entities, parse_shader_state, parse_team_chat, parse_team_info,
    parse_voice_chat, strip_localization_markers,
};
use crate::predict::{
    ET_CONSTRUCTIBLE, ET_OID_TRIGGER, MoverPose, PredictionFrame, PredictionState, TriggerVolume,
    can_touch_triggers, net_pm_type_to_physics, trigger_volume_touched,
};
use crate::profile::{GameProfile, normalize_snapshot};
use crate::splines::SplinePaths;
use crate::view::{ViewHeightEvent, ViewInput, ViewState};
use crate::weapons::{
    DEFAULT_NO_AMMO_SOUND, ViewModelState, WeaponAssetTable, WeaponId, WeaponSelectContext,
    WeaponSelection, mortar_crouch_eye_in_water, weap_file_path, weapon_bank_index,
};

/// Maximum retained entries in the rolling HUD kill feed.
pub const MAX_KILL_FEED_ENTRIES: usize = 8;

/// HQ system messages for `vschat <client> <msg>` (`HQMessages` in `bg_misc.c`):
/// `(voice script suffix, chat string)`; the script is prefixed with `axis` / `allies`.
pub const HQ_MESSAGES: [(&str, &str); 11] = [
    ("_hq_need_medic", "^7(HQ): ^3We need a Medic!"),
    ("_hq_need_engineer", "^7(HQ): ^3We need an Engineer!"),
    ("_hq_need_fieldops", "^7(HQ): ^3We need an Field Ops!"),
    ("_hq_need_covertops", "^7(HQ): ^3We need an Covert Ops!"),
    ("_hq_men_down", "^7(HQ): ^3We've lost most of our men!"),
    ("_hq_objective_captured", "^7(HQ): ^3Objective captured!"),
    ("_hq_objective_lost", "^7(HQ): ^3Objective lost!"),
    ("_hq_objective_destroyed", "^7(HQ): ^3Objective destroyed!"),
    ("_hq_const_completed", "^7(HQ): ^3Construction complete!"),
    ("_hq_const_failed", "^7(HQ): ^3Construction failed!"),
    ("_hq_const_destroyed", "^7(HQ): ^3Construction destroyed!"),
];

/// Pending `complaint` prompt / status (`cgs.complaintClient`, `cgs.complaintEndTime`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingComplaint {
    /// Offending client (`>= 0`) or negative status code.
    pub client_num: i32,
    /// Server time when the prompt / status expires.
    pub expires_at_ms: i32,
}

/// `Q_UnescapeUnicode`: replace `\u{N}` (decimal code point) escapes with the character,
/// dropping non-printable (`< 32`) or invalid code points.
#[must_use]
pub fn unescape_unicode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find("\\u{") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 3..];
        let Some(close) = after.find('}') else {
            // Unterminated escape: ET:Legacy drops the remainder.
            return out;
        };
        let number = &after[..close];
        if !number.is_empty()
            && let Some(c) = u32::try_from(c_atoi(number))
                .ok()
                .filter(|&n| n >= 32)
                .and_then(char::from_u32)
        {
            out.push(c);
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

fn clean_chat(text: &str) -> String {
    // `Q_UnescapeUnicodeInPlace` + `CG_RemoveChatEscapeChar`.
    unescape_unicode(text)
        .chars()
        .filter(|&c| c != '\x19')
        .collect()
}

/// Limbo menu selection state (team, class, primary weapon, spawnpoint).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimboState {
    /// Whether the Limbo overlay is open.
    pub open: bool,
    /// Pending selected team.
    pub selected_team: Team,
    /// Pending selected class.
    pub selected_class: PlayerClass,
    /// Pending selected primary weapon.
    pub selected_weapon: WeaponId,
    /// Selected spawnpoint index (`0` = default auto-spawn, `1..=16` = specific spawn).
    pub selected_spawn_point: u8,
}

impl Default for LimboState {
    fn default() -> Self {
        Self {
            open: false,
            selected_team: Team::Allies,
            selected_class: PlayerClass::Soldier,
            selected_weapon: WeaponId::Thompson,
            selected_spawn_point: 0,
        }
    }
}

impl LimboState {
    /// Build reliable `team` / `class` / `setspawnpt` client commands for the current Limbo
    /// selection, validating weapon availability against `(selected_team, selected_class)`.
    #[must_use]
    pub fn build_commit_commands(&self) -> Vec<String> {
        let mut cmds = Vec::new();
        let team_tok = match self.selected_team {
            Team::Axis => "r",
            Team::Allies => "b",
            Team::Spectator | Team::Free => "s",
        };
        if matches!(self.selected_team, Team::Spectator | Team::Free) {
            cmds.push("team s".to_owned());
            return cmds;
        }

        let allowed = primary_weapons_for(self.selected_team, self.selected_class);
        let weapon = if allowed.contains(&self.selected_weapon) {
            self.selected_weapon
        } else {
            allowed.first().copied().unwrap_or(WeaponId::None)
        };
        cmds.push(format!(
            "team {team_tok} {} {}",
            self.selected_class as u8,
            weapon.as_i32()
        ));
        cmds.push(format!("setspawnpt {}", self.selected_spawn_point));
        cmds
    }
}

/// Complete client-side game state backing the HUD, Scoreboard, Command Map, and Limbo menu.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CGameState {
    /// Local client slot (`0..63`), set from `Gamestate` or `Snapshot::player_state`.
    pub local_client_num: i32,
    /// Latest server simulation timestamp in milliseconds.
    pub server_time_ms: i32,
    /// Global match info, timers, and reinforcement waves.
    pub match_info: MatchInfo,
    /// Connected players keyed by `client_num` (`0..63`).
    pub players: BTreeMap<i32, PlayerInfo>,
    /// Active fireteams keyed by fireteam ID (`0..11`).
    pub fireteams: BTreeMap<u8, FireteamInfo>,
    /// Command Map objective markers keyed by objective index (`0..17`).
    pub objectives: BTreeMap<u8, ObjectiveMarker>,
    /// Limbo / Command Map spawnpoints keyed by slot (`0..15`).
    pub spawn_points: BTreeMap<u8, SpawnPointInfo>,
    /// Networked model table (`CS_MODELS`, index `0..255` -> VFS path).
    pub models: Vec<Option<String>>,
    /// Networked sound table (`CS_SOUNDS`, index `0..255` -> VFS path).
    pub sounds: Vec<Option<String>>,
    /// Currently open vote, if any.
    pub active_vote: Option<ActiveVote>,
    /// Rolling killfeed history.
    pub kill_feed: VecDeque<CGameKillFeedEntry>,
    /// Local Limbo menu selection state.
    pub limbo: LimboState,
    /// Latest centerprint message text, if any.
    pub last_center_print: Option<String>,
    /// Team scores `[axis, allies]` from `sc0`.
    pub team_scores: [i32; 2],
    /// Scoreboard rows from `sc0` + `sc1` (`cg.scores`).
    pub scores: Vec<ScoreEntry>,
    /// Teammate health / location / ping from `tinfo`, keyed by client slot.
    pub team_info: BTreeMap<i32, TeamInfoEntry>,
    /// Command map entities from the latest `entnfo`.
    pub map_entities: Vec<MapEntityInfo>,
    /// Map uses command map layers (`cgs.ccLayers`, an extra `z` per `entnfo` entity).
    pub command_map_layers: bool,
    /// Game shader name table (`CS_SHADERS`).
    pub shaders: BTreeMap<usize, String>,
    /// Raw `CS_SHADERSTATE`.
    pub shader_state: String,
    /// Active renderer shader remaps keyed by original shader name (lower case).
    pub shader_remaps: BTreeMap<String, CGameShaderRemap>,
    /// Limbo class / weapon restrictions (`CS_TEAMRESTRICTIONS`).
    pub team_restrictions: TeamRestrictions,
    /// Skill upgrade XP thresholds (`CS_UPGRADERANGE`), if the server sent them.
    pub skill_levels: Option<SkillLevelTable>,
    /// `CS_CONFIGNAME`.
    pub config_name: String,
    /// `CS_VERSIONINFO`.
    pub version_info: String,
    /// Latest banner print (`bp`).
    pub banner_print: Option<String>,
    /// Latest `complaint` prompt / status.
    pub complaint: Option<PendingComplaint>,
    /// `cg_instanttapout`: answer `reqforcespawn` with `forcetapout` without a popup.
    pub instant_tapout: bool,
    /// `spawnserver` received: the server is about to restart (`cg.serverRespawning`).
    pub server_respawning: bool,
    /// Spawn point the server actually resolved (`getspawnpt`, `cgs.ccResolvedSpawnPoint`).
    pub resolved_spawn_point: i32,
    /// Worldspawn map coordinates, location grid and named locations of the loaded map
    /// (kept across gamestates; fed by the host at map load, see [`MapLocations`]).
    pub map_locations: MapLocations,
    /// Raw `CS_FIRETEAMS` strings by slot, re-parsed by [`Self::parse_fireteams`].
    pub fireteam_configstrings: BTreeMap<u8, String>,
    /// Multiview / shoutcaster flags (`CS_MODINFO` `MV`, `CS_PLAYERS` `sc`).
    #[serde(default)]
    pub cast: crate::multiview::CastInfo,
    /// `CS_CHARGETIMES` per-team class charge times `[Axis, Allies]`, once received.
    #[serde(default)]
    pub team_charge_times: Option<[ClassChargeConfig; 2]>,
    /// `CS_TAGCONNECTS`: `tagParent` by attached entity number (`cg_entities[n].tagParent`).
    #[serde(default)]
    pub tag_parents: BTreeMap<i32, i32>,
    /// `CS_TAGCONNECTS`: parent model tag by attached entity number (`cg_entities[n].tagName`).
    #[serde(default)]
    pub tag_names: BTreeMap<i32, String>,
    /// `CS_SCREENFADE`: the scripted screen fade target.
    #[serde(default)]
    pub screen_fade: ScreenFade,
    /// `CS_TARGETEFFECT`: shader name for `EV_EFFECT` rubble (`textures/<name>`; empty = none).
    #[serde(default)]
    pub target_effect: String,
    /// `CS_DLIGHTS` light styles by configstring slot.
    #[serde(default)]
    pub dlight_styles: BTreeMap<u16, DlightStyle>,
    /// Bumped on every `CS_DLIGHTS` change (`CG_SetupDlightstyles` restarts all styles).
    #[serde(default)]
    pub dlight_revision: u32,
    /// Game module the server runs (`CS_SERVERINFO` `gamename`, else `CS_SYSTEMINFO`
    /// `fs_game`); ET:Legacy until either configstring arrives. Selects the weapon numbering,
    /// stats layout, weapon tables and pmove rules ([`crate::profile`]).
    #[serde(default)]
    pub game_profile: GameProfile,
    /// `CS_SERVERINFO` `gamename` (empty when absent), once received.
    #[serde(default)]
    pub server_gamename: Option<String>,
    /// `CS_SYSTEMINFO` `fs_game` (empty for the base game), once received.
    #[serde(default)]
    pub server_fs_game: Option<String>,
    /// Objective / Stopwatch / name-table configstrings (`CS_MULTI_OBJECTIVE`,
    /// `CS_ROUNDSCORES1/2`, `CS_SCRIPT_MOVER_NAMES`, `CS_CONSTRUCTION_NAMES`, campaign XP,
    /// `CS_INTERMISSION_START_TIME`, `CS_FILTERCAMS`, `CS_CUSTMOTD`, full `CS_OID_DATA`).
    #[serde(default)]
    pub objective_cs: ObjectiveConfigState,
    /// `CS_STRINGS` by offset (popup message texts, `CG_GetPMItemText`).
    #[serde(default)]
    pub cs_strings: BTreeMap<i32, String>,
    /// `CS_SKINS` by offset (`cgs.gameModelSkins`: `ET_GAMEMODEL` custom skins).
    #[serde(default)]
    pub model_skins: BTreeMap<u16, String>,
    /// `CS_CHARACTERS` by offset (`cgs.gameCharacters`: custom `.char` files).
    #[serde(default)]
    pub characters: BTreeMap<u16, String>,
    /// Interpolated world origin of the viewed player's active planted `WP_SATCHEL`
    /// (`cg.satchelCharge`, matched via `s1->weapon == WP_SATCHEL && s1->clientNum == ps.clientNum`,
    /// #394).
    #[serde(default)]
    pub satchel_charge_origin: Option<Vec3>,
    /// Server time (ms) when the viewed medic last revived a teammate (`cg.lastReviveTime`,
    /// `EV_PLAYER_REVIVE` with `ent.client_num == ctx.local_client_num`, #395).
    #[serde(default)]
    pub last_revive_time_ms: Option<i32>,
}

impl CGameState {
    /// Create an empty [`CGameState`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Reset all level-scoped state (players, objectives, models, sounds, votes).
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Look up a `CS_MODELS` path by model index in O(1).
    #[must_use]
    pub fn model_path(&self, index: usize) -> Option<&str> {
        self.models.get(index).and_then(Option::as_deref)
    }

    /// Store or clear a `CS_MODELS` entry.
    pub fn set_model_path(&mut self, index: usize, path: Option<String>) {
        set_dense_slot(&mut self.models, index, path);
    }

    /// Store or clear a `CS_SOUNDS` entry.
    pub fn set_sound_path(&mut self, index: usize, path: Option<String>) {
        set_dense_slot(&mut self.sounds, index, path);
    }

    /// `CG_GetGameSound(index)` for this server's dialect ([`game_sound`]): ET:Legacy sound
    /// indices count the `GAMESOUND_MAX` cached sounds first.
    #[must_use]
    pub fn game_sound(&self, index: i32) -> Option<&str> {
        game_sound(&self.sounds, self.game_profile.is_legacy(), index)
    }

    /// Populate all configstrings and `local_client_num` from an initial [`Gamestate`].
    pub fn apply_gamestate(&mut self, gs: &Gamestate) {
        let map_locations = std::mem::take(&mut self.map_locations);
        self.reset();
        self.map_locations = map_locations;
        self.local_client_num = gs.client_num;
        for (&idx, val) in &gs.configstrings {
            self.apply_configstring_inner(idx, val, false);
        }
        if !self.fireteam_configstrings.is_empty() {
            self.parse_fireteams();
        }
        // `CS_SHADERSTATE` indexes `CS_SHADERS`; resolve once the whole table is known.
        self.refresh_shader_state();
    }

    /// Resolve `CS_SHADERSTATE` against `CS_SHADERS` into [`CGameShaderRemap`]s, recording them
    /// in [`Self::shader_remaps`] (`CG_ShaderStateChanged`).
    pub fn refresh_shader_state(&mut self) -> Vec<CGameShaderRemap> {
        let remaps: Vec<CGameShaderRemap> = parse_shader_state(&self.shader_state)
            .into_iter()
            .filter_map(|(o, n, time_offset)| {
                Some(CGameShaderRemap {
                    old_shader: self.shaders.get(&o)?.clone(),
                    new_shader: self.shaders.get(&n)?.clone(),
                    time_offset,
                })
            })
            .collect();
        for r in &remaps {
            self.shader_remaps
                .insert(r.old_shader.to_ascii_lowercase(), r.clone());
        }
        remaps
    }

    /// Re-detect [`Self::game_profile`] from the server's `gamename` / `fs_game`
    /// ([`GameProfile::detect`]) once either is known.
    fn refresh_game_profile(&mut self) {
        if self.server_gamename.is_some() || self.server_fs_game.is_some() {
            self.game_profile = GameProfile::detect(
                self.server_gamename.as_deref(),
                self.server_fs_game.as_deref(),
            );
        }
    }

    /// Decode and apply a single Protocol 84 configstring `(index, value)`.
    pub fn apply_configstring(&mut self, index: u16, value: &str) {
        self.apply_configstring_inner(index, value, true);
    }

    fn apply_configstring_inner(&mut self, index: u16, value: &str, update_fireteams: bool) {
        self.cast.apply_configstring(index, value);
        self.objective_cs.apply_configstring(index, value);
        for (base, len, table) in [
            (CS_SKINS, MAX_CS_SKINS, &mut self.model_skins),
            (CS_CHARACTERS, MAX_CHARACTERS, &mut self.characters),
        ] {
            if (base..base + len).contains(&index) {
                if value.trim().is_empty() {
                    table.remove(&(index - base));
                } else {
                    table.insert(index - base, value.trim().to_owned());
                }
            }
        }
        if (CS_STRINGS..CS_STRINGS + MAX_CSSTRINGS).contains(&index) {
            let slot = i32::from(index - CS_STRINGS);
            if value.is_empty() {
                self.cs_strings.remove(&slot);
            } else {
                self.cs_strings.insert(slot, value.to_owned());
            }
        }
        match ConfigstringDecoder::decode(index, value) {
            DecodedConfigstring::ServerInfo(info) => {
                self.server_gamename = Some(info.get("gamename").unwrap_or_default().to_owned());
                self.refresh_game_profile();
                if let Some(m) = info.get("mapname") {
                    self.match_info.map_name = m.to_owned();
                }
                if let Some(h) = info.get("sv_hostname") {
                    self.match_info.hostname = h.to_owned();
                }
                if let Some(tl) = info.get("timelimit").and_then(|v| v.parse::<f32>().ok()) {
                    self.match_info.time_limit_min = tl;
                }
                if let Some(v) = info
                    .get("g_redlimbotime")
                    .and_then(|s| s.parse::<i32>().ok())
                {
                    self.match_info.axis_reinforce_interval_ms = v;
                }
                if let Some(v) = info
                    .get("g_bluelimbotime")
                    .and_then(|s| s.parse::<i32>().ok())
                {
                    self.match_info.allies_reinforce_interval_ms = v;
                }
                if let Some(v) = info
                    .get("g_soldierChargeTime")
                    .and_then(|s| s.parse::<i32>().ok())
                {
                    self.match_info.charge_config.soldier_ms = v;
                }
                if let Some(v) = info
                    .get("g_medicChargeTime")
                    .and_then(|s| s.parse::<i32>().ok())
                {
                    self.match_info.charge_config.medic_ms = v;
                }
                if let Some(v) = info
                    .get("g_engineerChargeTime")
                    .and_then(|s| s.parse::<i32>().ok())
                {
                    self.match_info.charge_config.engineer_ms = v;
                }
                if let Some(v) = info
                    .get("g_LTChargeTime")
                    .and_then(|s| s.parse::<i32>().ok())
                {
                    self.match_info.charge_config.fieldops_ms = v;
                }
                if let Some(v) = info
                    .get("g_covertopschargeTime")
                    .and_then(|s| s.parse::<i32>().ok())
                {
                    self.match_info.charge_config.covertops_ms = v;
                }
                if let Some(v) = info.get("g_gametype").and_then(|s| s.parse::<i32>().ok()) {
                    self.match_info.gametype = v;
                }
            }
            DecodedConfigstring::SystemInfo(info) => {
                self.server_fs_game = Some(info.get("fs_game").unwrap_or_default().to_owned());
                self.refresh_game_profile();
                if let Some(fps) = info
                    .get("sv_fps")
                    .and_then(|v| v.parse::<i32>().ok())
                    .filter(|&f| f > 0)
                {
                    self.match_info.sv_fps = fps;
                }
                if let Some(pure) = info.get("sv_pure").and_then(|v| v.parse::<i32>().ok()) {
                    self.match_info.sv_pure = pure != 0;
                }
            }
            DecodedConfigstring::MapMessage(msg) => {
                self.match_info.map_message = msg;
            }
            DecodedConfigstring::WarmupEndTime(t) => {
                self.match_info.warmup_end_time_ms = t;
            }
            DecodedConfigstring::VoteTime(start_time_ms) => {
                if start_time_ms <= 0 {
                    self.active_vote = None;
                } else {
                    let vote = self.active_vote.get_or_insert_with(|| ActiveVote {
                        start_time_ms,
                        vote_string: String::new(),
                        yes_votes: 0,
                        no_votes: 0,
                        duration_ms: VOTE_DURATION_MS,
                    });
                    vote.start_time_ms = start_time_ms;
                }
            }
            DecodedConfigstring::VoteString(text) => {
                let vote = self.active_vote.get_or_insert_with(|| ActiveVote {
                    start_time_ms: self.server_time_ms,
                    vote_string: String::new(),
                    yes_votes: 0,
                    no_votes: 0,
                    duration_ms: VOTE_DURATION_MS,
                });
                vote.vote_string = text;
            }
            DecodedConfigstring::VoteYes(yes) => {
                if let Some(vote) = &mut self.active_vote {
                    vote.yes_votes = yes;
                }
            }
            DecodedConfigstring::VoteNo(no) => {
                if let Some(vote) = &mut self.active_vote {
                    vote.no_votes = no;
                }
            }
            DecodedConfigstring::GameVersion(ver) => {
                self.match_info.game_version = ver;
            }
            DecodedConfigstring::LevelStartTime(t) => {
                self.match_info.level_start_time_ms = t;
            }
            DecodedConfigstring::Intermission(active) => {
                if active {
                    self.match_info.game_state = GameStateKind::Intermission;
                }
            }
            DecodedConfigstring::MultiInfo {
                defender,
                num_objectives,
            } => {
                self.match_info.defender_team = defender;
                self.match_info.num_objectives = num_objectives;
            }
            DecodedConfigstring::MapWinner(winner) => {
                self.match_info.winner = winner;
            }
            DecodedConfigstring::WolfInfo {
                game_state,
                axis_offset_ms,
                allies_offset_ms,
            } => {
                self.match_info.game_state = game_state;
                if let Some(v) = axis_offset_ms {
                    self.match_info.axis_reinforce_offset_ms = v;
                }
                if let Some(v) = allies_offset_ms {
                    self.match_info.allies_reinforce_offset_ms = v;
                }
            }
            DecodedConfigstring::MainAxisObjective(idx) => {
                self.match_info.main_axis_objective = idx;
            }
            DecodedConfigstring::MainAlliesObjective(idx) => {
                self.match_info.main_allies_objective = idx;
            }
            DecodedConfigstring::Model { index, path } => {
                self.set_model_path(index, (!path.is_empty()).then_some(path));
            }
            DecodedConfigstring::Sound { index, path } => {
                self.set_sound_path(index, (!path.is_empty()).then_some(path));
            }
            DecodedConfigstring::Player { client_num, info } => {
                let prev_team = self.players.get(&client_num).map(|p| p.team);
                let new_team = info.as_ref().map(|p| p.team);
                if let Some(mut p) = info {
                    if let Some(prev) = self.players.get(&client_num) {
                        p.score = prev.score;
                        p.ping = prev.ping;
                        p.fireteam_id = prev.fireteam_id;
                    }
                    self.players.insert(client_num, p);
                } else {
                    self.players.remove(&client_num);
                }
                // Fireteam names / teams follow the leader's team (`CG_ParseFireteams`).
                if update_fireteams
                    && prev_team != new_team
                    && !self.fireteam_configstrings.is_empty()
                {
                    self.parse_fireteams();
                }
            }
            DecodedConfigstring::SpawnTarget { index, spawn } => {
                if let Some(s) = spawn {
                    self.spawn_points.insert(index, s);
                } else {
                    self.spawn_points.remove(&index);
                }
            }
            DecodedConfigstring::OidTrigger { index, name } => {
                if name.is_empty() {
                    self.objectives.remove(&index);
                } else {
                    let entry = self
                        .objectives
                        .entry(index)
                        .or_insert_with(|| ObjectiveMarker {
                            index,
                            name: String::new(),
                            owner: Team::Free,
                            origin: Vec3::ZERO,
                            state: ObjectiveState::Active,
                            constructible_stage: 0,
                        });
                    entry.name = name;
                }
            }
            DecodedConfigstring::OidData {
                index,
                owner,
                origin,
                state,
                stage,
            } => {
                let entry = self
                    .objectives
                    .entry(index)
                    .or_insert_with(|| ObjectiveMarker {
                        index,
                        name: format!("Objective {}", index + 1),
                        owner,
                        origin,
                        state,
                        constructible_stage: stage,
                    });
                entry.owner = owner;
                entry.origin = origin;
                entry.state = state;
                entry.constructible_stage = stage;
            }
            DecodedConfigstring::Fireteam { id, .. } => {
                if value.is_empty() {
                    self.fireteam_configstrings.remove(&id);
                } else {
                    self.fireteam_configstrings.insert(id, value.to_owned());
                }
                if update_fireteams {
                    self.parse_fireteams();
                }
            }
            DecodedConfigstring::Shader { index, name } => {
                if name.is_empty() {
                    self.shaders.remove(&index);
                } else {
                    self.shaders.insert(index, name);
                }
            }
            DecodedConfigstring::ShaderState(raw) => self.shader_state = raw,
            DecodedConfigstring::TeamRestrictions(r) => self.team_restrictions = r,
            DecodedConfigstring::UpgradeRange(table) => self.skill_levels = Some(table),
            DecodedConfigstring::ConfigName(name) => self.config_name = name,
            DecodedConfigstring::VersionInfo(v) => self.version_info = v,
            DecodedConfigstring::ChargeTimes(times) => self.team_charge_times = Some(times),
            DecodedConfigstring::TagConnect {
                entity_num,
                tag_parent,
                tag_name,
            } => {
                self.tag_parents.insert(entity_num, tag_parent);
                self.tag_names.insert(entity_num, tag_name);
            }
            DecodedConfigstring::ScreenFade(fade) => self.screen_fade = fade,
            DecodedConfigstring::TargetEffect(shader) => self.target_effect = shader,
            DecodedConfigstring::Dlight { slot, style } => {
                match style {
                    Some(style) => self.dlight_styles.insert(slot, style),
                    None => self.dlight_styles.remove(&slot),
                };
                self.dlight_revision = self.dlight_revision.wrapping_add(1);
            }
            DecodedConfigstring::Other { index, .. } => {
                if index == crate::objectives::CS_REINFSEEDS {
                    self.match_info.apply_reinforcement_seeds(value);
                }
            }
        }
    }

    /// `CG_ParseFireteams`: rebuild [`Self::fireteams`] and every player's `fireteam_id` from
    /// the raw `CS_FIRETEAMS` strings, resolving each fireteam's team from its leader.
    pub fn parse_fireteams(&mut self) {
        for p in self.players.values_mut() {
            p.fireteam_id = None;
        }
        self.fireteams.clear();
        for (&slot, raw) in &self.fireteam_configstrings {
            let players = &self.players;
            let team_of = |c: i32| players.get(&c).map(|p| p.team);
            if let Some(ft) = FireteamInfo::parse_configstring_for(slot, raw, team_of) {
                self.fireteams.insert(slot, ft);
            }
        }
        for ft in self.fireteams.values() {
            for member in &ft.members {
                if let Some(player) = self.players.get_mut(member) {
                    player.fireteam_id = Some(ft.id);
                }
            }
        }
    }

    /// Process a reliable `svc_serverCommand` string (`cs`, `scores`, `sc0`/`sc1`, `cp`, `cpm`,
    /// `print`, `bp`, `chat`, `tchat`, `gamechat`, `vchat` family, `tinfo`, `entnfo`,
    /// `remapShader`, `xpgain`, `complaint`, `reqforcespawn`, spawn point commands, `authMsg`),
    /// tokenized with `Cmd_TokenizeString` semantics.
    pub fn apply_server_command(&mut self, command: &str, out: &mut CGameOutput) {
        self.apply_server_args(&CmdArgs::tokenize(command), out);
    }

    /// Process an already tokenized reliable server command (`CG_ServerCommand`).
    pub fn apply_server_args(&mut self, args: &CmdArgs, out: &mut CGameOutput) {
        match args.argv(0) {
            "cs" => {
                // `CL_ConfigstringModified` stores `Cmd_ArgsFrom(2)`.
                if let Ok(idx) = args.argv(1).parse::<u16>() {
                    self.apply_configstring(idx, &args.args_from(2));
                    if idx == CS_SHADERSTATE {
                        out.shader_remaps.extend(self.refresh_shader_state());
                    }
                }
            }
            head @ ("sc0" | "sc1") => self.parse_scores(args, head == "sc0"),
            "tinfo" => self.parse_team_info(args),
            "entnfo" => {
                self.map_entities = parse_map_entities(args.tokens(), self.command_map_layers);
            }
            head @ ("vchat" | "vtchat" | "vbchat") => {
                let mode = match head {
                    "vtchat" => VoiceChatMode::Team,
                    "vbchat" => VoiceChatMode::Fireteam,
                    _ => VoiceChatMode::All,
                };
                // Vanilla picks the variant client-side (`rand()`): derive one from the clock.
                let random = (self.server_time_ms.unsigned_abs() % 997) as f32 / 997.0;
                let mut chat = parse_voice_chat(args, mode, self.game_profile.is_legacy(), random);
                chat.custom_message = clean_chat(&chat.custom_message);
                out.voice_chat.push(chat);
            }
            "vschat" => {
                let client_num = c_atoi(args.argv(1));
                let Some(&(script, chat)) = usize::try_from(c_atoi(args.argv(2)))
                    .ok()
                    .and_then(|i| HQ_MESSAGES.get(i))
                else {
                    return;
                };
                let team = self.players.get(&client_num).map(|p| p.team);
                let prefix = if team == Some(Team::Axis) {
                    "axis"
                } else {
                    "allies"
                };
                out.voice_chat.push(CGameVoiceChat {
                    mode: VoiceChatMode::Hq,
                    client_num,
                    voice_id: format!("{prefix}{script}"),
                    voice_only: false,
                    origin: None,
                    random: 0.0,
                    vsay_num: -1,
                    custom_message: chat.to_owned(),
                });
                push_chat(out, Some(client_num), chat.to_owned(), false, None, None);
            }
            "gamechat" => {
                // `gamechat "<text>" 1`: attributed to the local client.
                let text = clean_chat(args.argv(1));
                push_chat(out, Some(self.local_client_num), text, false, None, None);
            }
            "remapShader" => {
                if args.argc() == 4 {
                    let remap = CGameShaderRemap {
                        old_shader: args.argv(1).to_owned(),
                        new_shader: args.argv(2).to_owned(),
                        time_offset: c_atof(args.argv(3)),
                    };
                    self.shader_remaps
                        .insert(remap.old_shader.to_ascii_lowercase(), remap.clone());
                    out.shader_remaps.push(remap);
                }
            }
            "bp" => {
                let text = args.argv(1).to_owned();
                self.banner_print = Some(text.clone());
                out.alerts.push(CGameHudAlert {
                    channel: HudAlertChannel::Banner,
                    message: text,
                    team: None,
                    duration_ms: 10_000,
                    icon: None,
                });
            }
            "xpgain" => out.xp_gains.push(CGameXpGain {
                skill: c_atoi(args.argv(1)),
                points: c_atof(args.argv(2)),
                reason: args.argv(3).to_owned(),
            }),
            "complaint" => {
                if self.match_info.game_state != GameStateKind::Playing {
                    return;
                }
                let client_num = c_atoi(args.argv(1));
                let expires_at_ms =
                    self.server_time_ms + if client_num < 0 { 10_000 } else { 20_000 };
                self.complaint = Some(PendingComplaint {
                    client_num,
                    expires_at_ms,
                });
                let message = match client_num {
                    n if n >= 0 => {
                        out.prompts.push(CGamePrompt::Complaint {
                            client_num: n,
                            expires_at_ms,
                        });
                        return;
                    }
                    -1 => "Your complaint has been filed",
                    -2 => "Complaint dismissed",
                    -3 => "Server Host cannot be complained against",
                    // `CG_DrawTeamInfo` compares the negative code with the last attacker, so
                    // ET:Legacy always shows "team-bled" here.
                    -4 => "You were team-bled by the Server Host",
                    -5 => "You were team-bled by a bot.",
                    _ => "",
                };
                out.prompts.push(CGamePrompt::ComplaintStatus {
                    code: client_num,
                    message: message.to_owned(),
                });
            }
            "reqforcespawn" => {
                if self.instant_tapout || self.match_info.game_state != GameStateKind::Playing {
                    out.client_commands.push("forcetapout".to_owned());
                } else {
                    out.prompts.push(CGamePrompt::TapOut {
                        last_man_standing: self.match_info.gametype == GT_WOLF_LMS,
                    });
                }
            }
            "spawnserver" => self.server_respawning = true,
            "getspawnpt" => {
                self.limbo.selected_spawn_point = c_atoi(args.argv(1)).clamp(0, 255) as u8;
                self.resolved_spawn_point = c_atoi(args.argv(3));
            }
            "setspawnpt" => {
                self.limbo.selected_spawn_point =
                    c_atoi(args.argv(1)).saturating_add(1).clamp(0, 255) as u8;
            }
            "authMsg" => {
                let text = args.argv(1).to_owned();
                self.last_center_print = Some(text.clone());
                out.alerts.push(CGameHudAlert {
                    channel: HudAlertChannel::CenterPrint,
                    message: text,
                    team: None,
                    duration_ms: 20_000,
                    icon: None,
                });
            }
            "scores" => {
                // W:ET format: `scores <num_players> <team1_score> <team2_score> (<client> <score> <ping> ...)`
                let toks = &args.tokens()[1..];
                if let Some(count) = toks.first().and_then(|s| s.parse::<usize>().ok()) {
                    let mut i = 3usize;
                    for _ in 0..count {
                        if i + 2 >= toks.len() {
                            break;
                        }
                        if let (Ok(cid), Ok(score), Ok(ping)) = (
                            toks[i].parse::<i32>(),
                            toks[i + 1].parse::<i32>(),
                            toks[i + 2].parse::<i32>(),
                        ) && let Some(p) = self.players.get_mut(&cid)
                        {
                            p.score = score;
                            p.ping = ping;
                        }
                        // Standard W:ET `scores` sends 13 tokens per player; fallback to stride 3
                        // for compact synthetic test commands when remaining length is small.
                        if i + 13 <= toks.len() && count * 13 + 3 <= toks.len() {
                            i += 13;
                        } else {
                            i += 3;
                        }
                    }
                }
            }
            "cp" => {
                // `cp <text> [priority] [prefix]`: with 4 args the prefix is prepended.
                let msg = if args.argc() == 4 {
                    format!(
                        "{}{}",
                        args.argv(3),
                        strip_localization_markers(args.argv(1))
                    )
                } else {
                    strip_localization_markers(args.argv(1))
                };
                self.last_center_print = Some(msg.clone());
                out.alerts.push(CGameHudAlert {
                    channel: HudAlertChannel::CenterPrint,
                    message: msg,
                    team: None,
                    duration_ms: 3000,
                    icon: None,
                });
            }
            "cpm" => {
                // `cpm "text" [iconType]` (`popupMessageType_t`, default `PM_MESSAGE`).
                out.alerts.push(CGameHudAlert {
                    channel: HudAlertChannel::Popup,
                    message: strip_localization_markers(args.argv(1)),
                    team: None,
                    duration_ms: 4000,
                    icon: Some(PopupIcon::for_cpm(args.argv(1), args.argv(2))),
                });
            }
            "print" => {
                out.alerts.push(CGameHudAlert {
                    channel: HudAlertChannel::Chat,
                    message: strip_localization_markers(args.argv(1)),
                    team: None,
                    duration_ms: 5000,
                    icon: None,
                });
            }
            "chat" => {
                // `chat <text> [clientNum]`.
                let client_num = (args.argc() >= 3)
                    .then(|| c_atoi(args.argv(2)))
                    .filter(|&n| n >= 0);
                let mut text = clean_chat(args.argv(1));
                if chat_localized(args) {
                    text = strip_localization_markers(&text);
                }
                push_chat(out, client_num, text, false, None, None);
            }
            "tchat" => {
                // `parse_team_chat`: 2.84+ `text client x y z`, 2.83 `text client localize x y
                // z`, vanilla `text client localize` (location already in the text). The
                // location is built from the origin unless the text (after its 2-char colour)
                // starts with `[nol]`.
                let tchat = parse_team_chat(args);
                let client_num = tchat.client_num;
                let mut text = clean_chat(args.argv(1));
                if tchat.localize {
                    text = strip_localization_markers(&text);
                }
                let no_location = text.get(2..).is_some_and(|t| t.starts_with("[nol]"));
                let local = self.local_client_num;
                let local_origin = self
                    .team_info
                    .get(&local)
                    .map_or(Vec3::ZERO, |t| t.location);
                let location = tchat.origin.filter(|_| !no_location).map(|origin| {
                    self.map_locations.build_location_string(
                        client_num,
                        origin,
                        LOC_TCHAT,
                        (local, local_origin),
                    )
                });
                let client_num = Some(client_num).filter(|&n| n >= 0);
                push_chat(out, client_num, text, true, tchat.origin, location);
            }
            _ => {}
        }
    }

    /// `sc0 <axis> <allies> <n> (7 values)*` resets the scoreboard; `sc1 <n> (7 values)*`
    /// appends (`CG_ParseScore`).
    fn parse_scores(&mut self, args: &CmdArgs, first: bool) {
        let offset = if first {
            self.scores.clear();
            self.team_scores = [c_atoi(args.argv(1)), c_atoi(args.argv(2))];
            4
        } else {
            2
        };
        let count = c_atoi(args.argv(offset - 1)).clamp(0, i32::from(MAX_CLIENTS)) as usize;
        for j in 0..count {
            let v = |k: usize| c_atoi(args.argv(offset + k + j * 7));
            let mut client_num = v(0);
            if !(0..i32::from(MAX_CLIENTS)).contains(&client_num) {
                client_num = 0;
            }
            let entry = ScoreEntry {
                client_num,
                score: v(1),
                ping: v(2),
                time_min: v(3),
                powerups: v(4),
                score_flags: v(5),
                respawns_left: v(6),
            };
            if let Some(p) = self.players.get_mut(&client_num) {
                p.score = entry.score;
                p.ping = entry.ping;
            }
            self.scores.push(entry);
        }
    }

    /// `tinfo` (`CG_ParseTeamInfo`, [`parse_team_info`]): 7 fields per player on ET:Legacy, 5
    /// (no z / ping) on vanilla `etmain`.
    fn parse_team_info(&mut self, args: &CmdArgs) {
        let legacy = self.game_profile.is_legacy();
        for entry in parse_team_info(args, legacy) {
            if legacy && let Some(p) = self.players.get_mut(&entry.client_num) {
                p.ping = entry.ping;
            }
            self.team_info.insert(entry.client_num, entry);
        }
    }

    /// Borrow the local player's [`PlayerInfo`], if present in `CS_PLAYERS`.
    #[must_use]
    pub fn local_player(&self) -> Option<&PlayerInfo> {
        self.players.get(&self.local_client_num)
    }

    /// Build a scoreboard view sorted by team (`Axis`, `Allies`, `Spectator`) and descending score.
    #[must_use]
    pub fn scoreboard_sorted(&self) -> Vec<&PlayerInfo> {
        let mut list: Vec<&PlayerInfo> = self.players.values().collect();
        list.sort_by(|a, b| {
            a.team
                .cmp(&b.team)
                .then_with(|| b.score.cmp(&a.score))
                .then_with(|| a.client_num.cmp(&b.client_num))
        });
        list
    }

    /// Build a map of `client_num -> clean_name` for obituary / event dispatch.
    #[must_use]
    pub fn player_name_map(&self) -> BTreeMap<i32, String> {
        self.players
            .iter()
            .map(|(&cid, p)| (cid, p.clean_name.clone()))
            .collect()
    }

    /// Push new killfeed entries into the bounded rolling HUD history.
    pub fn record_kill_feed(&mut self, entries: &[CGameKillFeedEntry]) {
        for entry in entries {
            if self.kill_feed.len() >= MAX_KILL_FEED_ENTRIES {
                self.kill_feed.pop_front();
            }
            self.kill_feed.push_back(entry.clone());
        }
    }
}

/// Store or clear `table[index]`, growing the dense table only on insertion.
fn set_dense_slot<T>(table: &mut Vec<Option<T>>, index: usize, value: Option<T>) {
    match value {
        Some(v) => {
            if index >= table.len() {
                table.resize_with(index + 1, || None);
            }
            table[index] = Some(v);
        }
        None => {
            if let Some(slot) = table.get_mut(index) {
                *slot = None;
            }
        }
    }
}

/// Queue a chat line as both a HUD chat alert and a [`CGameChatMessage`] (`CG_AddToTeamChat`).
fn push_chat(
    out: &mut CGameOutput,
    client_num: Option<i32>,
    text: String,
    team_only: bool,
    origin: Option<Vec3>,
    location: Option<String>,
) {
    out.alerts.push(CGameHudAlert {
        channel: HudAlertChannel::Chat,
        message: text.clone(),
        team: None,
        duration_ms: 5000,
        icon: None,
    });
    out.chat.push(CGameChatMessage {
        client_num,
        text,
        team_only,
        origin,
        location,
    });
}

/// Complete Pure-Rust `cgame` runtime integrating [`CGameState`], [`SnapshotInterpolator`],
/// [`PredictionState`], [`ViewModelState`], and [`EventDispatcher`].
#[derive(Debug, Clone)]
pub struct CGameRuntime {
    /// Decoded match, player, objective, and class HUD state.
    pub state: CGameState,
    /// Snapshot window & entity trajectory interpolator.
    pub interpolator: SnapshotInterpolator,
    /// Client-side movement prediction & `cg_errordecay` smoother.
    pub prediction: PredictionState,
    /// First-person viewmodel dynamics (bob, sway, recoil, overheat, scoped FOV).
    pub viewmodel: ViewModelState,
    /// Deduplicated entity & playerState event dispatcher.
    pub events: EventDispatcher,
    /// Local weapon selection (`cg.weaponSelect`, banks, switchback, no-ammo auto-switch).
    pub weapon_selection: WeaponSelection,
    /// Render view: FOV, zoom, bob, damage kick, shake, third-person camera.
    pub view: ViewState,
    /// Latest interpolated visible entities from the most recent frame.
    latest_entities: Vec<InterpolatedEntity>,
    /// Whether [`CGameModule::init`] has been called.
    initialized: bool,
    /// `cg.time` of the previous frame (for `cg.frametime`).
    last_frame_time: Option<i32>,
    /// `SNAPFLAG_SERVERCOUNT` bit of the previous frame's snapshot.
    last_server_count: Option<u8>,
    /// Last `cg_uinfo` `(client_flags, cl_timenudge, cl_maxpackets)` tuple pushed to the engine.
    last_uinfo: Option<(i32, i32, i32)>,
    /// Last host cvar generation applied via [`Self::update_cvars_if_changed`] / [`Self::sync_cvars`].
    last_cvar_generation: Option<u64>,
    /// `cg.demoPlayback`: the frames come from a demo, not a live server.
    demo_playback: bool,
    /// `cg.identifyClientRequest`: last entity under the crosshair (`usercmd_t.identClient`).
    identify_client_request: i32,
    /// Entity indices that emitted `CGameAudioEvent::Looping` on the previous frame so
    /// entities whose `loop_sound` clears or that leave the snapshot emit `StopEntity`.
    active_looping_entities: Vec<i32>,
    /// Reusable per-frame scratch buffer swapped with [`Self::active_looping_entities`].
    frame_looping: Vec<i32>,
    /// Reusable per-frame scratch buffer for [`SnapshotInterpolator::build_dynamic_colliders_into`].
    dynamic_colliders_scratch: Vec<DynamicEntityCollider>,
    /// `cg_autoswitch` mode: `0` = Off, `1` = Always, `2` = If new, `3` = If better,
    /// `4` = New or better.
    pub auto_switch: i32,
    /// Previous frame's `ps.weapons` bitmask used to detect newly acquired weapons for
    /// `cg_autoswitch` modes 2 and 4.
    prev_weapons: [i32; 2],
    /// `CS_DLIGHTS` light-style animation (`cent->dl_*`).
    light_styles: LightStyles,
    /// [`CGameState::dlight_revision`] the light styles were set up from.
    light_styles_revision: Option<u32>,
    /// `cgs.fadeAlphaCurrent` (`CS_SCREENFADE`).
    screen_fade: ScreenFadeState,
    /// `cg_weapons[]` sound overrides from the mounted `weapons/*.weap` scripts (the host
    /// loads them with [`Self::load_weapon_scripts`]).
    pub weapon_assets: WeaponAssetTable,
    /// `CG_Speaker`: `cent->miscTime` of each auto-triggering `ET_SPEAKER` (dense by entity slot).
    speaker_next_ms: Vec<Option<i32>>,
    /// `crandom()` state for `CG_Speaker`.
    speaker_rng: u32,
    /// Client-side tank engine loop while a tank mover moves ahead of its map script.
    tank_engine: crate::tank_audio::TankEngineAudio,
    /// `CG_UnderwaterSounds` loop playing (the view was underwater last frame).
    underwater_loop: bool,
    /// `cg.grenadeLastTime` (`CG_AddSoundWeapon`): tracks the countdown of `ps.grenadeTimeLeft`
    /// so `gren_timer4..1.wav` pulse once per second while cooking a hand grenade.
    grenade_last_time: i32,
    /// `ET_MISSILE` `WP_LANDMINE` entities already triggered (`effect1Time == 2`), so
    /// `sound/weapons/landmine/mine_on.wav` plays once per step-on activation.
    triggered_mines: Vec<i32>,
    /// Per-frame scratch list swapped with [`Self::triggered_mines`].
    frame_triggered_mines: Vec<i32>,
    /// Sub-tick translational interpolation state for the local predicted player when rendering
    /// faster than `com_maxfps`.
    local_tick_interp: LocalTickInterp,
    /// Pre-viewheight player origin fed into [`ViewState::calc_view`] on the latest frame
    /// (`view_origin`), so the client renderer can anchor `EF_MOUNTEDTANK` cameras to the
    /// rendered tank's `tag_player` while preserving viewheight and camera shake.
    latest_view_base_origin: Vec3,
    /// Cached `CG_PointContents(snap_ps.origin + crouchViewHeight, clientNum) & MASK_WATER != 0`
    /// evaluated against the latest frame's collision world for `weapalt` mortar deployment (#412).
    crouch_eye_in_water: bool,
}

/// Previous/current tick origins of the local predicted player for smooth sub-tick interpolation
/// between fixed `com_maxfps` physics steps (mouse look is applied instantaneously, never lerped).
#[derive(Debug, Default, Clone, Copy)]
struct LocalTickInterp {
    prev_origin: Option<Vec3>,
    curr_origin: Option<Vec3>,
    prev_time_ms: i32,
    curr_time_ms: i32,
    last_eflags: i32,
    last_client_num: i32,
}

impl LocalTickInterp {
    fn reset(&mut self) {
        *self = Self::default();
    }

    /// Cached latest-tick origin shifted into the current prediction chain and mover pose, paired
    /// with its `command_time`, for computing the exact vertical step delta before [`Self::sample`].
    fn pre_step_origin(
        &self,
        ps: &PlayerState,
        correction: Vec3,
        mover_step: Option<(MoverPose, MoverPose)>,
    ) -> Option<(Vec3, i32)> {
        let mut origin = self.curr_origin?;
        if correction != Vec3::ZERO && correction.is_finite() {
            origin -= correction;
        }
        if let Some((old_pose, new_pose)) = mover_step {
            origin = carry_point_with_mover(origin, old_pose, new_pose).0;
        }
        let mounted_tank =
            EntityFlags::from_bits_truncate(ps.e_flags as u32).contains(EntityFlags::MOUNTEDTANK);
        let teleported = ((ps.e_flags ^ self.last_eflags) & EF_TELEPORT_BIT) != 0
            || ps.client_num != self.last_client_num
            || (ps.origin - origin).length_squared() > 128.0 * 128.0
            || ps.command_time < self.curr_time_ms;
        if teleported || mounted_tank {
            return None;
        }
        Some((origin, self.curr_time_ms))
    }

    /// Records the latest predicted state without interpolating (used when `tick_interval_ms <= 1`,
    /// e.g. `com_maxfps 0`, so [`Self::pre_step_origin`] still supplies exact stair step deltas).
    fn record_unsampled(&mut self, ps: &PlayerState) {
        self.prev_origin = Some(ps.origin);
        self.curr_origin = Some(ps.origin);
        self.prev_time_ms = ps.command_time;
        self.curr_time_ms = ps.command_time;
        self.last_eflags = ps.e_flags;
        self.last_client_num = ps.client_num;
    }

    /// `correction` is [`PredictionState::take_frame_correction`]: when this frame's replay moved the
    /// prediction chain (snapshot reconciliation), the cached tick origins came from the old chain
    /// and are shifted onto the new one. Without that, `prev` stays on the old chain while `curr`
    /// and the `cg_errordecay` offset both account for the correction, popping the view by up to
    /// the full error every corrected snapshot while moving.
    ///
    /// `mover_step` is [`PredictionState::take_frame_mover_step`]: applied *after* `correction`
    /// (which is measured in the previous frame's mover pose) so cached tick origins ride along
    /// with the vehicle's continuous rendered motion instead of lagging or beat-aliasing by one
    /// `com_maxfps` tick against the vehicle underneath.
    ///
    /// `step_absorbed` is the vertical stair/slope delta absorbed into [`ViewState::on_step`] this
    /// frame: lifting the cached origins' Z by `step_absorbed` before sub-tick blending prevents
    /// `prev.lerp(curr, alpha)` from holding Z back while `CG_StepOffset` simultaneously subtracts
    /// `step_change` (which otherwise plunges the camera downward on every step).
    #[allow(clippy::too_many_arguments)]
    fn sample(
        &mut self,
        ps: &PlayerState,
        render_time_ms: i32,
        sub_ms: f32,
        tick_interval_ms: i32,
        correction: Vec3,
        mover_step: Option<(MoverPose, MoverPose)>,
        step_absorbed: f32,
    ) -> Vec3 {
        if correction != Vec3::ZERO && correction.is_finite() {
            self.prev_origin = self.prev_origin.map(|o| o - correction);
            self.curr_origin = self.curr_origin.map(|o| o - correction);
        }
        if let Some((old_pose, new_pose)) = mover_step {
            self.prev_origin = self
                .prev_origin
                .map(|o| carry_point_with_mover(o, old_pose, new_pose).0);
            self.curr_origin = self
                .curr_origin
                .map(|o| carry_point_with_mover(o, old_pose, new_pose).0);
        }
        if step_absorbed > 0.0 && step_absorbed.is_finite() {
            self.prev_origin = self
                .prev_origin
                .map(|o| Vec3::new(o.x, o.y, o.z + step_absorbed));
            self.curr_origin = self
                .curr_origin
                .map(|o| Vec3::new(o.x, o.y, o.z + step_absorbed));
        }
        let raw_origin = ps.origin;
        let cmd_time = ps.command_time;
        let mounted_tank =
            EntityFlags::from_bits_truncate(ps.e_flags as u32).contains(EntityFlags::MOUNTEDTANK);
        let teleported = self.curr_origin.is_some()
            && (((ps.e_flags ^ self.last_eflags) & EF_TELEPORT_BIT) != 0
                || ps.client_num != self.last_client_num
                || self
                    .curr_origin
                    .is_some_and(|prev| (raw_origin - prev).length_squared() > 128.0 * 128.0)
                || cmd_time < self.curr_time_ms);
        self.last_eflags = ps.e_flags;
        self.last_client_num = ps.client_num;

        // Mounted tank gunners have zero local pmove translation; their origin is already driven
        // continuously by the tank's rendered pose at `(render_time_ms, sub_ms)`, so bypass the
        // 1-tick (`tick_interval_ms`) pmove blend to keep zero lag against the tank underneath.
        if self.curr_origin.is_none() || teleported || mounted_tank {
            self.prev_origin = Some(raw_origin);
            self.curr_origin = Some(raw_origin);
            self.prev_time_ms = cmd_time;
            self.curr_time_ms = cmd_time;
            return raw_origin;
        }

        if cmd_time > self.curr_time_ms {
            // Always blend across exactly one tick (view = position at `render_time - tick`).
            // A render frame longer than a tick (hitch, 60 Hz VSync) emits several usercmds at
            // once; blending from the stale origin several ticks back made the view lag jump
            // from one tick to 2-3 ticks and back (speed spikes while running). Reconstruct
            // the origin one tick before `cmd_time` on the old->new segment instead.
            let tick = tick_interval_ms.max(1);
            let prev_time = cmd_time - tick;
            let old_time = self.curr_time_ms;
            let old_origin = self.curr_origin.unwrap_or(raw_origin);
            if prev_time > old_time {
                let f = (prev_time - old_time) as f32 / (cmd_time - old_time) as f32;
                self.prev_origin = Some(old_origin.lerp(raw_origin, f));
                self.prev_time_ms = prev_time;
            } else {
                self.prev_origin = Some(old_origin);
                self.prev_time_ms = old_time;
            }
            self.curr_origin = Some(raw_origin);
            self.curr_time_ms = cmd_time;
        } else {
            // Same tick (intermediate render frame or server reconciliation): keep latest origin.
            self.curr_origin = Some(raw_origin);
        }

        let (Some(prev), Some(curr)) = (self.prev_origin, self.curr_origin) else {
            return raw_origin;
        };
        let span = (self.curr_time_ms - self.prev_time_ms).max(tick_interval_ms);
        if span <= 0 || span > 200 {
            return curr;
        }
        let sub = if sub_ms.is_finite() {
            sub_ms.clamp(0.0, 1.0)
        } else {
            0.0
        };
        // Subtract in integer milliseconds first: server times on a long-running server are
        // ~1e9 ms, where `f32` resolution is 64 ms, which collapsed `alpha` to 0 / 1 (the view
        // froze for a frame then jumped a whole tick while moving).
        let since_tick = render_time_ms.saturating_sub(self.curr_time_ms) as f32 + sub;
        let alpha = (since_tick / span as f32).clamp(0.0, 1.0);
        prev.lerp(curr, alpha)
    }
}

/// Computes live render-frame view angles from raw client mouse angles + `ps.delta_angles`,
/// matching `PM_UpdateViewAngles` (`short2angle(angle2short(cmd) + delta)` with `±16000` pitch
/// short clamp) so camera look stays 0 ms responsive between decoupled physics ticks.
fn live_render_view_angles(live_deg: [f32; 3], delta_angles: [i32; 3]) -> Vec3 {
    use etgold_net::{angle2short, short2angle};
    let pitch_short = (i32::from(angle2short(live_deg[0])).wrapping_add(delta_angles[0])) as i16;
    let clamped_pitch = pitch_short.clamp(-16000, 16000);
    let yaw_short = (i32::from(angle2short(live_deg[1])).wrapping_add(delta_angles[1])) as i16;
    let roll_short = (i32::from(angle2short(live_deg[2])).wrapping_add(delta_angles[2])) as i16;
    Vec3::new(
        short2angle(clamped_pitch),
        short2angle(yaw_short),
        short2angle(roll_short),
    )
}

/// Walk `CS_TAGCONNECTS` parents from `client_num` to find the root `ET_MOVER` (tank hull)
/// carrying a mounted tank gunner (`EF_MOUNTEDTANK`), falling back to the direct `tagParent`.
fn resolve_tag_mover(
    state: &CGameState,
    entities: &[etgold_net::EntityState],
    client_num: i32,
) -> Option<i32> {
    let mut cur = state.tag_parents.get(&client_num).copied()?;
    let mut best = cur;
    for _ in 0..8 {
        if entities
            .iter()
            .any(|e| e.number == cur && e.e_type == ET_MOVER)
        {
            best = cur;
        }
        let Some(&next) = state.tag_parents.get(&cur) else {
            break;
        };
        if next == cur {
            break;
        }
        cur = next;
    }
    Some(best)
}

/// `CG_PredictPlayerState` per-frame `cg_pmove` inputs for the snapshot's client `ps`: its
/// skills (`cgs.clientinfo[].skill`), its team's class charge times (only on a playing team;
/// `CS_CHARGETIMES`, or the `CS_SERVERINFO` / default times until it arrives) and the entity it
/// is tagged to (`EF_MOUNTEDTANK`).
fn sync_prediction_inputs(
    state: &CGameState,
    prediction: &mut PredictionState,
    ps: &PlayerState,
    entities: &[etgold_net::EntityState],
) {
    let cfg = &mut prediction.pmove_config;
    cfg.game = state.game_profile;
    cfg.skills = state
        .players
        .get(&ps.client_num)
        .map_or([0; 7], |info| info.skill_levels.map(i32::from));
    let team = match i32::from(ps.persistant[PERS_TEAM]) {
        1 => Some(0),
        2 => Some(1),
        _ => None,
    };
    if let Some(team) = team {
        let times = state
            .team_charge_times
            .map_or(state.match_info.charge_config, |t| t[team]);
        cfg.charge_times = ChargeTimes {
            soldier: times.soldier_ms,
            medic: times.medic_ms,
            engineer: times.engineer_ms,
            fieldops: times.fieldops_ms,
            covertops: times.covertops_ms,
        };
    }
    prediction.local_tag_parent = state.tag_parents.get(&ps.client_num).copied();
    prediction.local_tag_mover = resolve_tag_mover(state, entities, ps.client_num);
}

/// Loop slot of the listener's underwater ambience (`ENTITYNUM_NONE`: no real entity).
const UNDERWATER_LOOP_ENTITY: i32 = 1023;

/// `ET_MISSILE` (`entityType_t`).
const ET_MISSILE: i32 = 3;
/// `ET_MOVER`.
const ET_MOVER: i32 = 4;
/// `ET_SPEAKER` (`entityType_t`).
const ET_SPEAKER: i32 = 7;
/// `ET_FLAMEBARREL` (`entityType_t`).
const ET_FLAMEBARREL: i32 = 21;
/// `ET_RAMJET` (`entityType_t`).
const ET_RAMJET: i32 = 25;

#[inline]
fn push_unique_entity(list: &mut Vec<i32>, entity_num: i32) {
    if !list.contains(&entity_num) {
        list.push(entity_num);
    }
}

/// `CG_AddSoundWeapon` (`cg_weapons.c:3064`): `.weap` `firingSound` while `EF_FIRING`, else
/// `readySound` for a living player holding `weapon_id` (#386).
fn held_weapon_loop_sound(
    weapon_assets: &WeaponAssetTable,
    weapon_id: i32,
    e_flags: i32,
) -> Option<&str> {
    let flags = EntityFlags::from_bits_truncate(e_flags as u32);
    if flags.contains(EntityFlags::DEAD) {
        return None;
    }
    let weapon = WeaponId::from_i32(weapon_id)?;
    if flags.contains(EntityFlags::FIRING)
        && let Some(firing) = weapon_assets.firing_sound(weapon).filter(|s| !s.is_empty())
    {
        return Some(firing);
    }
    weapon_assets.ready_sound(weapon).filter(|s| !s.is_empty())
}

/// `CG_Missile` (`cg_ents.c:1280`): `.weap` `missileSound` for an airborne projectile, applying
/// the rifle-grenade flight-time gate (`effect1Time == 0 && flytime > 300 ms`) (#386).
fn missile_loop_sound<'a>(
    weapon_assets: &'a WeaponAssetTable,
    ent: &InterpolatedEntity,
    time: i32,
) -> Option<(&'a str, f32)> {
    if !matches!(ent.e_type, ET_MISSILE | ET_FLAMEBARREL | ET_RAMJET) {
        return None;
    }
    let weapon = WeaponId::from_i32(ent.weapon)?;
    let sound = weapon_assets
        .missile_sound(weapon)
        .filter(|s| !s.is_empty())?;
    if weapon_has_type(ent.weapon, WEAPON_TYPE_RIFLENADE) {
        if ent.state.effect1_time != 0 {
            return None;
        }
        let flytime = time.wrapping_sub(ent.state.pos.tr_time);
        if flytime <= 300 {
            return None;
        }
        let volume = if flytime > 375 {
            1.0
        } else {
            ((flytime - 300) as f32 / 75.0).clamp(0.05, 1.0)
        };
        Some((sound, volume))
    } else {
        Some((sound, 1.0))
    }
}

/// `CG_EntityEffects` loop sound volume / range: speakers (`trap_S_AddRealLoopingSound` with
/// `dmgFlags` range, else `DEFAULT_SPEAKER_RANGE`), movers and brush models use `onFireStart`
/// as the volume, everything else `DEFAULT_SPEAKER_VOLUME` (255). An unset `onFireStart` plays
/// at full volume.
fn loop_sound_volume_range(ent: &InterpolatedEntity) -> (f32, f32) {
    let es = &ent.state;
    let custom_volume =
        ent.e_type == ET_SPEAKER || ent.e_type == ET_MOVER || es.solid == SOLID_BMODEL;
    let volume = if custom_volume && es.on_fire_start > 0 {
        (es.on_fire_start as f32 / 255.0).min(1.0)
    } else {
        1.0
    };
    let range = if ent.e_type == ET_SPEAKER && es.dmg_flags > 0 {
        es.dmg_flags as f32
    } else {
        crate::engine_api::SOUND_RANGE_DEFAULT
    };
    (volume, range)
}

/// `crandom()`: uniform `-1.0..1.0` (xorshift32).
fn crandom(state: &mut u32) -> f32 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    *state = x;
    (x >> 8) as f32 / (1u32 << 23) as f32 - 1.0
}

/// `GIB_HEALTH`: at or below it the body is gone.
const GIB_HEALTH: i16 = -175;

/// Whether `BG_PlayerStateToEntityState` makes the playerstate client an `ET_PLAYER` (drawn by
/// `CG_AddCEntity(&cg.predictedPlayerEntity)`) rather than `ET_INVISIBLE`: not for
/// intermission, spectators (including limbo without anyone to follow), gibbed bodies, and on
/// ET:Legacy noclip.
fn predicted_entity_visible(ps: &PlayerState, game: GameProfile) -> bool {
    let pm_type = net_pm_type_to_physics(ps.pm_type);
    !(matches!(pm_type, PmType::Intermission | PmType::Spectator)
        || (game.is_legacy() && pm_type == PmType::Noclip)
        || ps.stats[STAT_HEALTH] <= GIB_HEALTH)
}

/// `CG_DrawOIDPrint` fade after the last `CG_ObjectivePrint`.
const OBJECTIVE_PRINT_FADE_MS: i32 = 250;

/// The trigger volume of an `ET_OID_TRIGGER` / `ET_CONSTRUCTIBLE` entity
/// (`CG_TouchTriggerPrediction`): its inline model's bounds, or for etpro fake brush models the
/// box packed into `solid`, around the lerped origin.
fn objective_trigger_volume(ent: &InterpolatedEntity, clipmap: &ClipMap) -> Option<TriggerVolume> {
    if ent.e_type != ET_OID_TRIGGER && ent.e_type != ET_CONSTRUCTIBLE {
        return None;
    }
    let es = &ent.state;
    let model_bounds = || {
        usize::try_from(es.modelindex)
            .ok()
            .filter(|&m| m > 0)
            .and_then(|m| clipmap.model_bounds(m))
    };
    let (mins, maxs) = if es.e_flags & EF_FAKEBMODEL != 0 && es.solid != SOLID_BMODEL {
        let x = (es.solid & 255) as f32;
        let zd = ((es.solid >> 8) & 255) as f32;
        let zu = ((es.solid >> 16) & 255) as f32 - 32.0;
        (Vec3::new(-x, -x, -zd), Vec3::new(x, x, zu))
    } else if es.solid == SOLID_BMODEL {
        model_bounds()?
    } else {
        return None;
    };
    Some(TriggerVolume {
        entity_num: ent.number,
        e_type: ent.e_type,
        mins: ent.origin + mins,
        maxs: ent.origin + maxs,
        constructed: ent.e_type == ET_CONSTRUCTIBLE && es.ai_state != 0,
    })
}

/// "You are near <objective>" for the last objective trigger / constructible the predicted
/// player touches (`CS_OID_TRIGGERS + teamNum`, constructibles `+ otherEntityNum2`).
fn objective_near_print(
    state: &CGameState,
    ps: &PlayerState,
    entities: &[InterpolatedEntity],
    clipmap: &ClipMap,
) -> Option<String> {
    if !can_touch_triggers(ps) {
        return None;
    }
    let pmins = ps.origin + ps.mins;
    let pmaxs = ps.origin + ps.maxs;
    entities.iter().rev().find_map(|ent| {
        let trigger = objective_trigger_volume(ent, clipmap)?;
        if !trigger_volume_touched(pmins, pmaxs, &trigger) {
            return None;
        }
        let index = if ent.e_type == ET_OID_TRIGGER {
            ent.state.team_num
        } else {
            ent.state.other_entity_num2
        };
        let name = &state.objectives.get(&u8::try_from(index).ok()?)?.name;
        (!name.is_empty()).then(|| format!("You are near {name}"))
    })
}

/// `usercmd_t` values owned by the cgame (`trap_SetUserCmdValue`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UserCmdValue {
    /// `cg.weaponSelect` for `usercmd_t.weapon`.
    pub weapon: u8,
    /// `cg.zoomSensitivity`: multiply mouse deltas by this before turning the view.
    pub sensitivity: f32,
    /// `cg.identifyClientRequest` for `usercmd_t.identClient` (the server answers with
    /// `ps.identifyClient` / `identifyClientHealth`).
    pub ident_client: u8,
}

impl Default for CGameRuntime {
    fn default() -> Self {
        Self::new(PmoveConfig::default())
    }
}

impl CGameRuntime {
    /// `CG_RegisterWeapon` / `CG_RegisterWeaponFromWeaponFile`: replace the `.weap` sound
    /// overrides with every `weapons/<name>.weap` `read` returns (the mounted VFS of the
    /// current server / mod). Returns how many scripts parsed.
    pub fn load_weapon_scripts(&mut self, read: impl Fn(&str) -> Option<String>) -> usize {
        self.weapon_assets.clear();
        for &id in WeaponId::ALL {
            let Some(path) = weap_file_path(id) else {
                continue;
            };
            let Some(text) = read(&path) else {
                continue;
            };
            if let Err(err) = self.weapon_assets.load_weap_text(id, &text) {
                debug!(%path, %err, "skipping unparsable weapon script");
            }
        }
        self.weapon_assets.len()
    }

    /// Construct a new [`CGameRuntime`] with the given [`PmoveConfig`].
    #[must_use]
    pub fn new(pmove_config: PmoveConfig) -> Self {
        Self {
            state: CGameState::new(),
            interpolator: SnapshotInterpolator::new(),
            prediction: PredictionState::new(pmove_config),
            viewmodel: ViewModelState::default(),
            events: EventDispatcher::new(),
            weapon_selection: WeaponSelection::default(),
            view: ViewState::default(),
            latest_entities: Vec::new(),
            initialized: false,
            last_frame_time: None,
            last_server_count: None,
            last_uinfo: None,
            last_cvar_generation: None,
            demo_playback: false,
            identify_client_request: 0,
            active_looping_entities: Vec::new(),
            frame_looping: Vec::new(),
            dynamic_colliders_scratch: Vec::new(),
            auto_switch: 1,
            prev_weapons: [0; 2],
            light_styles: LightStyles::default(),
            light_styles_revision: None,
            screen_fade: ScreenFadeState::default(),
            weapon_assets: WeaponAssetTable::new(),
            speaker_next_ms: Vec::new(),
            speaker_rng: 0x9e37_79b9,
            tank_engine: crate::tank_audio::TankEngineAudio::default(),
            underwater_loop: false,
            grenade_last_time: 0,
            triggered_mines: Vec::new(),
            frame_triggered_mines: Vec::new(),
            local_tick_interp: LocalTickInterp::default(),
            latest_view_base_origin: Vec3::ZERO,
            crouch_eye_in_water: false,
        }
    }

    /// Pre-viewheight player origin fed into `ViewState::calc_view` on the latest frame.
    #[must_use]
    pub const fn latest_view_base_origin(&self) -> Vec3 {
        self.latest_view_base_origin
    }

    /// Read the map's spline paths from the BSP entity lump (one key / value iterator per
    /// entity, lump order; `CG_ParseEntitiesFromString` + `BG_BuildSplinePaths`) so
    /// `TR_SPLINE` / `TR_LINEAR_PATH` movers render, collide and carry riders along them. Call
    /// on every map load, like [`MapLocations::load_map_entities`].
    pub fn load_map_splines<'a, E, P>(&mut self, entities: E)
    where
        E: IntoIterator<Item = P>,
        P: IntoIterator<Item = (&'a str, &'a str)>,
    {
        let splines = Arc::new(SplinePaths::from_map_entities(entities));
        self.interpolator.set_splines(Arc::clone(&splines));
        self.prediction.splines = splines;
        self.prediction.invalidate_mover_cache();
    }

    /// Game module of the connected server ([`CGameState::game_profile`]).
    #[must_use]
    pub const fn game_profile(&self) -> GameProfile {
        self.state.game_profile
    }

    /// Hand [`CGameState::game_profile`] to prediction. The event dispatcher keeps decoding the
    /// internal numbering: [`normalize_snapshot`] converts a vanilla server's events.
    fn sync_game_profile(&mut self) {
        self.prediction.pmove_config.game = self.state.game_profile;
    }

    /// `cg.demoPlayback`: set while a demo plays (`CG_DrawActiveFrame(.., demoPlayback)`) so
    /// prediction copies the recorded moves and the view / weapons use the snapshot
    /// playerstate as when following; clear when playback stops.
    pub fn set_demo_playback(&mut self, demo_playback: bool) {
        self.demo_playback = demo_playback;
        self.prediction.config.demo_playback = demo_playback;
    }

    /// Whether a demo is playing ([`Self::set_demo_playback`]).
    #[must_use]
    pub const fn demo_playback(&self) -> bool {
        self.demo_playback
    }

    /// `CG_ScanForCrosshairEntity`: record the entity under the crosshair
    /// (`cg.identifyClientRequest`); it is kept until the next hit and sent as
    /// `usercmd_t.identClient` through [`Self::user_cmd_value`].
    pub fn set_identify_client_request(&mut self, entity_num: i32) {
        self.identify_client_request = entity_num;
    }

    /// `usercmd_t` weapon and mouse sensitivity scale for the next command
    /// (`trap_SetUserCmdValue(cg.weaponSelect, cg.zoomSensitivity, ...)`).
    #[must_use]
    pub fn user_cmd_value(&self) -> UserCmdValue {
        // `cg.weaponSelect` in the server's own `weapon_t` numbering.
        let weapon = self
            .state
            .game_profile
            .weapon_to_wire(self.weapon_selection.weapon_select);
        UserCmdValue {
            weapon: u8::try_from(weapon).unwrap_or(0),
            sensitivity: self.view.zoom_sensitivity,
            // `MSG_WriteDeltaKey(.., identClient, 8)`: the low 8 bits go on the wire.
            ident_client: self.identify_client_request as u8,
        }
    }

    /// Set the render viewport size used for the Hor+ FOV (`cgs.glconfig.vidWidth/Height`);
    /// call on startup and on every window resize.
    pub fn set_viewport(&mut self, width: f32, height: f32) {
        self.view.settings.viewport_width = width.max(1.0);
        self.view.settings.viewport_height = height.max(1.0);
    }

    /// `CG_UpdateCvars`: read the view, weapon-switching and prediction cvars through `get` and
    /// return the new `cg_uinfo` value when it changed (`CG_setClientFlags`); the host must
    /// store it in the `cg_uinfo` userinfo cvar so the server sees it.
    pub fn update_cvars(&mut self, get: &dyn Fn(&str) -> Option<String>) -> Option<String> {
        let f = |name: &str| get(name).and_then(|v| v.trim().parse::<f32>().ok());
        self.update_cvars_f32(&f)
    }

    /// Zero-allocation version of [`Self::update_cvars`] for hosts that can borrow cvar values
    /// directly (e.g. `CvarRegistry::get_str`).
    pub fn update_cvars_borrowed<'a>(
        &mut self,
        get: impl Fn(&str) -> Option<&'a str>,
    ) -> Option<String> {
        let f = |name: &str| get(name).and_then(|v| v.trim().parse::<f32>().ok());
        self.update_cvars_f32(&f)
    }

    /// Generation-gated zero-allocation version of [`Self::update_cvars`]: skips all cvar
    /// lookups and parses in O(1) when `generation` matches the last applied generation.
    pub fn update_cvars_if_changed<'a>(
        &mut self,
        generation: u64,
        get: impl Fn(&str) -> Option<&'a str>,
    ) -> Option<String> {
        if self.last_cvar_generation == Some(generation) {
            return None;
        }
        let uinfo = self.update_cvars_borrowed(get);
        self.last_cvar_generation = Some(generation);
        uinfo
    }

    /// Record the host's cvar generation (for example after writing `cg_uinfo` back to the
    /// registry so the write itself does not trigger an extra refresh on the next frame).
    pub const fn set_cvar_generation(&mut self, generation: u64) {
        self.last_cvar_generation = Some(generation);
    }

    fn update_cvars_f32(&mut self, f: &dyn Fn(&str) -> Option<f32>) -> Option<String> {
        let i = |name: &str| f(name).map(|v| v as i32);
        let b = |name: &str, cur: bool| i(name).map_or(cur, |v| v != 0);
        self.update_prediction_cvars(&i);

        let vs = &mut self.view.settings;
        vs.fov = f("cg_fov").unwrap_or(vs.fov);
        vs.bobbing = f("cg_bobbing").unwrap_or(vs.bobbing);
        vs.third_person = i("cg_thirdPerson").unwrap_or(vs.third_person);
        vs.third_person_range = f("cg_thirdPersonRange").unwrap_or(vs.third_person_range);
        vs.third_person_angle = f("cg_thirdPersonAngle").unwrap_or(vs.third_person_angle);
        vs.zoom_default_sniper = f("cg_zoomDefaultSniper").unwrap_or(vs.zoom_default_sniper);
        vs.zoom_step_sniper = f("cg_zoomStepSniper").unwrap_or(vs.zoom_step_sniper);
        vs.scoped_sensitivity_scaler =
            f("cg_scopedSensitivityScaler").unwrap_or(vs.scoped_sensitivity_scaler);
        vs.developer = b("developer", vs.developer);
        vs.weapzoom_fov = f("cg_weapzoomFov").unwrap_or(vs.weapzoom_fov);
        vs.weapzoom_in_time_ms = i("cg_weapzoomInTimeMs").unwrap_or(vs.weapzoom_in_time_ms);
        vs.weapzoom_out_time_ms = i("cg_weapzoomOutTimeMs").unwrap_or(vs.weapzoom_out_time_ms);
        vs.weapzoom_sensitivity_scale =
            f("cg_weapzoomSensitivityScale").unwrap_or(vs.weapzoom_sensitivity_scale);
        vs.weapzoom_sensitivity_override =
            f("cg_weapzoomSensitivityOverride").unwrap_or(vs.weapzoom_sensitivity_override);
        let locs = &mut self.state.map_locations;
        locs.mode = i("cg_locations").unwrap_or(locs.mode);

        let c = &mut self.weapon_selection.config;
        c.cycle_all_weaps = b("cg_cycleAllWeaps", c.cycle_all_weaps);
        c.weap_bank_collisions = b("cg_weapBankCollisions", c.weap_bank_collisions);
        c.weapalt_reloads = b("cg_weapaltReloads", c.weapalt_reloads);
        c.weapalt_switches = b("cg_weapaltSwitches", c.weapalt_switches);
        c.weapalt_mg_auto_prone = b("cg_weapaltMgAutoProne", c.weapalt_mg_auto_prone);
        c.no_ammo_auto_switch = b("cg_noAmmoAutoSwitch", c.no_ammo_auto_switch);
        c.weapon_cycle_delay_ms = i("cg_weaponCycleDelay").unwrap_or(c.weapon_cycle_delay_ms);
        c.weap_switch_no_ammo_sounds = b("cg_weapSwitchNoAmmoSounds", c.weap_switch_no_ammo_sounds);
        c.use_weaps_for_zoom = i("cg_useWeapsForZoom").unwrap_or(c.use_weaps_for_zoom);
        c.auto_reload = b("cg_autoReload", c.auto_reload);
        c.auto_action = i("cg_autoAction").unwrap_or(c.auto_action);
        c.autoactivate = b("cg_autoactivate", c.autoactivate);
        c.predict_items = b("cg_predictItems", c.predict_items);
        c.activate_lean = b("cg_activateLean", c.activate_lean);
        if let Some(v) = i("cg_autoswitch") {
            self.auto_switch = v.clamp(0, 4);
        }
        self.prediction.pmove_config.auto_reload = c.auto_reload;
        // `cg_pmove.activateLean = cg_activateLean.integer ? qtrue : qfalse`.
        self.prediction.pmove_config.activate_lean = c.activate_lean;

        let timenudge = i("cl_timenudge").unwrap_or(0);
        let maxpackets = i("cl_maxpackets").unwrap_or(125);
        let key = (c.client_flags(), timenudge, maxpackets);
        if self.last_uinfo == Some(key) {
            return None;
        }
        self.last_uinfo = Some(key);
        Some(c.cg_uinfo(timenudge, maxpackets))
    }

    /// Forget the scripted light styles and screen fade (map change / disconnect).
    fn reset_scripted_visuals(&mut self) {
        self.light_styles.reset();
        self.light_styles_revision = None;
        self.screen_fade = ScreenFadeState::default();
    }

    /// Current `CS_SCREENFADE` alpha (`cgs.fadeAlphaCurrent`).
    #[must_use]
    pub const fn screen_fade_alpha(&self) -> f32 {
        self.screen_fade.alpha()
    }

    /// Prediction cvars (`vmCvar_t`s re-read every `CG_UpdateCvars`): `pmove_fixed`,
    /// `pmove_msec` (clamped `8..=33`), `cg_errordecay` (clamped `0..=500`),
    /// `cg_optimizePrediction`, `cg_nopredict` and `cg_showmiss`. Unset cvars keep the
    /// current value.
    fn update_prediction_cvars(&mut self, i: &dyn Fn(&str) -> Option<i32>) {
        let p = &mut self.prediction;
        if let Some(v) = i("pmove_fixed") {
            p.pmove_config.pmove_fixed = v != 0;
        }
        if let Some(v) = i("pmove_msec") {
            p.pmove_config.pmove_msec = v.clamp(8, 33);
        }
        if let Some(v) = i("cg_errordecay") {
            p.error_decay_ms = v.clamp(0, 500);
        }
        if let Some(v) = i("cg_optimizePrediction") {
            p.config.optimize_prediction = v != 0;
        }
        if let Some(v) = i("cg_nopredict") {
            p.config.no_predict = v != 0;
        }
        if let Some(v) = i("cg_showmiss") {
            p.config.show_miss = v;
        }
    }

    /// [`Self::update_cvars`] through a [`ClientEngineApi`], writing `cg_uinfo` back with
    /// [`ClientEngineApi::set_cvar`] when it changed. Skips all cvar lookups in O(1) when
    /// [`ClientEngineApi::cvar_generation`] matches the last applied generation.
    pub fn sync_cvars(&mut self, engine: &mut dyn ClientEngineApi) {
        let generation = engine.cvar_generation();
        if generation.is_some() && self.last_cvar_generation == generation {
            return;
        }
        let uinfo = {
            let engine_ref: &dyn ClientEngineApi = &*engine;
            let f = |name: &str| {
                engine_ref
                    .get_cvar_cow(name)
                    .and_then(|v| v.trim().parse::<f32>().ok())
            };
            self.update_cvars_f32(&f)
        };
        if let Some(uinfo) = uinfo {
            engine.set_cvar("cg_uinfo", &uinfo);
        }
        self.last_cvar_generation = engine.cvar_generation();
    }

    /// Execute a cgame-owned local command (`CG_ConsoleCommand` weapon / zoom subset):
    /// `weaponbank N`, `weapon N`, `weapnext`, `weapprev`, `weapnextinbank`,
    /// `weapprevinbank`, `weaplastused`, `weapalt`, `zoomin`, `zoomout`.
    ///
    /// Returns `None` for commands the cgame does not own. Console commands the reference
    /// issues through `trap_SendConsoleCommand` (`+reload`/`-reload`, `-zoom`, `+prone`,
    /// `followprev`) are returned in [`CGameOutput::console_commands`].
    pub fn weapon_command(&mut self, args: &CmdArgs) -> Option<CGameOutput> {
        const OWNED: [&str; 13] = [
            "weaponbank",
            "weapon",
            "weapnext",
            "weapprev",
            "weapnextinbank",
            "weapprevinbank",
            "weaplastused",
            "weapalt",
            "zoomin",
            "zoomout",
            "+weapzoom",
            "-weapzoom",
            "toggleweapzoom",
        ];
        let name = args.argv(0).to_ascii_lowercase();
        if !OWNED.contains(&name.as_str()) {
            return None;
        }
        let mut out = CGameOutput::new();
        let Some(snap) = self.interpolator.snap() else {
            return Some(out);
        };
        let snap_ps = &snap.player_state;
        let ps = self.prediction.predicted_player_state();
        let ctx = WeaponSelectContext {
            ps,
            snap_ps,
            time: self.state.server_time_ms,
            silenced_side_arm: self.prediction.silenced_side_arm(),
            zoomed_binoc: self.view.zoomed_binoc,
            water_level: self.prediction.predicted_pmove_state().water_level,
            pronedelay: self.prediction.pmove_config.pronedelay,
            crouch_eye_in_water: self.crouch_eye_in_water,
        };
        let sel = &mut self.weapon_selection;
        let console = &mut out.console_commands;
        let zoom_mode = sel.config.use_weaps_for_zoom;
        let follow = PmFlags::from_bits_truncate(snap_ps.pm_flags as u32).contains(PmFlags::FOLLOW);
        let mut failed_no_ammo = None;
        match name.as_str() {
            "weaponbank" | "weapon" => {
                let bank = args.argv(1).trim().parse::<i32>().unwrap_or(0);
                failed_no_ammo = sel.weapon_bank_with_feedback(&ctx, bank, console);
            }
            "weapnext" => {
                if !follow && !self.view.zoom_required(true, zoom_mode, ps.weapon) {
                    sel.next_weapon(&ctx, console);
                }
            }
            "weapprev" => {
                if !follow && !self.view.zoom_required(false, zoom_mode, ps.weapon) {
                    sel.prev_weapon(&ctx, console);
                }
            }
            "weapnextinbank" => {
                if !self.view.zoom_required(true, zoom_mode, ps.weapon) {
                    sel.next_weapon_in_bank(&ctx, console);
                }
            }
            "weapprevinbank" => {
                if !self.view.zoom_required(false, zoom_mode, ps.weapon) {
                    sel.prev_weapon_in_bank(&ctx, console);
                }
            }
            "weaplastused" => sel.last_weapon_used(&ctx, console),
            "weapalt" => {
                failed_no_ammo = sel.alt_weapon_with_feedback(&ctx, console);
            }
            "zoomin" => self.view.zoom_in(ps.weapon),
            "zoomout" => self.view.zoom_out(ps.weapon),
            "+weapzoom" | "-weapzoom" | "toggleweapzoom" => {
                self.view.weapzoom_command(&name, snap_ps);
            }
            _ => {}
        }
        if let Some(failed_weapon) = failed_no_ammo {
            let sound_path = self
                .weapon_assets
                .no_ammo_sound(failed_weapon)
                .unwrap_or(DEFAULT_NO_AMMO_SOUND);
            out.audio.push(CGameAudioEvent::ChannelSound {
                entity_num: snap_ps.client_num,
                channel: CHAN_WEAPON,
                flags: 0,
                sound_path: sound_path.to_owned(),
                origin: None,
                volume: 1.0,
                max_distance: SOUND_RANGE_DEFAULT,
            });
        }
        Some(out)
    }

    /// Handle `map_restart` (`CG_MapRestart` + the engine clearing `cl.cmds`): drop stale
    /// prediction commands, buffered snapshots, event cursors and transient HUD state while
    /// keeping configstring-derived level state.
    pub fn map_restart(&mut self) {
        self.interpolator.reset();
        self.prediction.reset();
        self.events.reset();
        self.viewmodel = ViewModelState::default();
        self.weapon_selection.reset();
        self.view.reset();
        self.latest_entities.clear();
        self.active_looping_entities.clear();
        self.frame_looping.clear();
        self.triggered_mines.clear();
        self.frame_triggered_mines.clear();
        self.local_tick_interp.reset();
        self.latest_view_base_origin = Vec3::ZERO;
        self.crouch_eye_in_water = false;
        self.grenade_last_time = 0;
        self.dynamic_colliders_scratch.clear();
        self.speaker_next_ms.clear();
        self.tank_engine.clear();
        self.prev_weapons = [0; 2];
        self.state.kill_feed.clear();
        self.state.last_center_print = None;
        self.last_server_count = None;
        // `cg.lightstylesInited = qfalse`: restart the light styles.
        self.light_styles_revision = None;
    }

    /// Execute a single `cgame` frame directly against a [`ClipMap`] without needing a trait
    /// object wrapper (ergonomic helper for `etgold-client` ECS systems and tests).
    #[allow(clippy::too_many_lines)]
    pub fn tick_frame(
        &mut self,
        clipmap: &ClipMap,
        input: CGameFrameInput,
    ) -> Result<CGameOutput, CGameError> {
        let mut out = CGameOutput::new();
        let time = input.cg_time_ms;

        self.interpolator.advance_time_sub_ms(time, input.sub_ms);
        let skipped_snaps = self.interpolator.take_skipped_snaps();
        self.state.server_time_ms = time;
        let frametime_ms = self.last_frame_time.map_or(0, |t| (time - t).max(0));
        self.last_frame_time = Some(time);
        self.view.settings.fov = input.base_fov_deg;

        // `CG_ReadNextSnapshot`: a server restart cancels transient view kicks.
        if let Some(snap) = self.interpolator.snap() {
            let count = snap.snap_flags & SNAPFLAG_SERVERCOUNT;
            if self.last_server_count.is_some_and(|c| c != count) {
                self.view.on_server_restart();
            }
            self.last_server_count = Some(count);
        }

        // Learn the local client number before building the solid list so the very first
        // predicted frame never collides with the player's own entity.
        if let Some(snap) = self.interpolator.snap() {
            let auth_ps = &snap.player_state;
            let following =
                PmFlags::from_bits_truncate(auth_ps.pm_flags as u32).contains(PmFlags::FOLLOW);
            if self.state.local_client_num == 0 && auth_ps.client_num != 0 && !following {
                self.state.local_client_num = auth_ps.client_num;
            }
        }

        let mut interpolated = std::mem::take(&mut self.latest_entities);
        self.interpolator
            .interpolate_entities_into(&mut interpolated);
        self.interpolator.build_dynamic_colliders_into(
            &interpolated,
            self.state.local_client_num,
            &mut self.dynamic_colliders_scratch,
        );

        // Predict the local player from `cg.nextSnap` when available and not teleporting
        // (`CG_PredictPlayerState`), cutting an entire snapshot interval (~50 ms) of stale
        // prediction replay debt; following, `cg_nopredict` and intermission interpolate between
        // `cg.snap` and `cg.nextSnap` instead.
        let mut predict_from_next_snap = false;
        if let Some(snap) = self.interpolator.snap() {
            let next_snap = self.interpolator.next_snap();
            let next_teleport = self.interpolator.next_frame_teleport();
            let this_teleport = self.interpolator.this_frame_teleport();
            let snap_ps = &snap.player_state;
            let pm_flags = PmFlags::from_bits_retain(snap_ps.pm_flags as u32);
            let interpolating = pm_flags.contains(PmFlags::FOLLOW)
                || self.prediction.config.demo_playback
                || self.prediction.config.no_predict
                || net_pm_type_to_physics(snap_ps.pm_type) == PmType::Intermission;
            predict_from_next_snap = !interpolating && !next_teleport && !this_teleport;
            let pred_snap = if predict_from_next_snap {
                next_snap.unwrap_or(snap)
            } else {
                snap
            };
            let auth_ps = &pred_snap.player_state;
            let next = if next_teleport {
                None
            } else {
                next_snap.map(|n| (&n.player_state, n.server_time))
            };
            sync_prediction_inputs(
                &self.state,
                &mut self.prediction,
                auth_ps,
                &pred_snap.entities,
            );
            let frame = PredictionFrame {
                physics_time: pred_snap.server_time,
                cg_time: time,
                entities: &pred_snap.entities,
            };
            self.prediction.predict_interpolated_with_rendered(
                auth_ps,
                next,
                &frame,
                &interpolated,
                clipmap,
                &self.dynamic_colliders_scratch,
            );
            // `PmoveSingle`'s `#ifdef CGAMEDLL` blocks: a forced switch (set MG without prone,
            // scoped rifle unscope, empty satchel detonator) moves `cg.weaponSelect` along so
            // the next usercmd stops asking for the old weapon.
            if let Some(forced) = self.prediction.take_forced_weapon_select() {
                self.weapon_selection.weapon_select = forced.weapon;
                if let Some(firing) = forced.during_firing {
                    self.weapon_selection.weapon_select_during_firing =
                        if firing { time } else { 0 };
                }
            }
        }

        // Reconciliation shift and frame-to-frame mover step from this frame's prediction pass
        // (zero / none without one) for the sub-tick view interpolation below.
        let frame_correction = self.prediction.take_frame_correction();
        let frame_mover_step = self.prediction.take_frame_mover_step();
        let predicted_ps = self.prediction.predicted_player_state();

        // `CG_TouchTriggerPrediction`: next to an objective trigger or an unbuilt
        // constructible the predicted player reads "You are near <objective>"
        // (`CG_ObjectivePrint`). Item pickups are not predicted: vanilla `CG_TouchItem` returns
        // at once and ET:Legacy skips `ET_ITEM` there; neither predicts teleporters.
        if !self.demo_playback
            && let Some(message) =
                objective_near_print(&self.state, predicted_ps, &interpolated, clipmap)
        {
            out.alerts.push(CGameHudAlert {
                channel: HudAlertChannel::ObjectivePrint,
                message,
                team: None,
                duration_ms: OBJECTIVE_PRINT_FADE_MS,
                icon: None,
            });
        }

        let snap_ps = self
            .interpolator
            .snap()
            .map_or(predicted_ps, |s| &s.player_state);
        let following = self.demo_playback
            || PmFlags::from_bits_truncate(snap_ps.pm_flags as u32).contains(PmFlags::FOLLOW);

        // Advance viewmodel bob/sway/recoil/overheat/FOV/crosshair spread.
        self.viewmodel.update(
            predicted_ps,
            input.dt_sec,
            input.look_delta_deg,
            input.base_fov_deg,
        );

        // `CG_AddSoundWeapon`: hand-grenade cooking timer clicks (`gren_timer4..1.wav`) on each
        // 1000 ms countdown crossing of `ps.grenadeTimeLeft` (4 s fuse).
        if !following {
            let gren_left = predicted_ps.grenade_time_left;
            if gren_left > 0 {
                if (self.grenade_last_time % 1000) < (gren_left % 1000) {
                    let sound = match gren_left / 1000 {
                        0 => Some("sound/weapons/grenade/gren_timer1.wav"),
                        1 => Some("sound/weapons/grenade/gren_timer2.wav"),
                        2 => Some("sound/weapons/grenade/gren_timer3.wav"),
                        3 if gren_left > 2999 => Some("sound/weapons/grenade/gren_timer4.wav"),
                        _ => None,
                    };
                    if let Some(path) = sound {
                        out.audio.push(CGameAudioEvent::Global {
                            sound_path: path.to_owned(),
                            volume: 1.0,
                        });
                    }
                }
                self.grenade_last_time = gren_left;
            } else {
                self.grenade_last_time = 0;
            }
        } else {
            self.grenade_last_time = 0;
        }

        // Dispatch entity & local player events, and emit entity render sync commands.
        let team_of = |c: i32| {
            self.state
                .players
                .get(&c)
                .map_or(Team::Spectator, |p| p.team)
        };
        let ev_ctx = EventContext {
            sound_table: &self.state.sounds,
            players: &self.state.players,
            server_time_ms: time,
            target_effect: &self.state.target_effect,
            local_client_num: snap_ps.client_num,
            local_team: team_of(snap_ps.client_num),
            own_team: team_of(self.state.local_client_num),
            view_origin: predicted_ps.origin + Vec3::new(0.0, 0.0, predicted_ps.viewheight as f32),
            view_angles: predicted_ps.viewangles,
            view_weapon: snap_ps.weapon,
            view_e_flags: predicted_ps.e_flags,
            view_locked_ent_num: predicted_ps.viewlocked_ent_num,
            view_height: predicted_ps.viewheight as f32,
            tag_parents: &self.state.tag_parents,
            legacy_game_sounds: self.state.game_profile.is_legacy(),
            game_profile: self.state.game_profile,
            weapon_assets: &self.weapon_assets,
            objectives: &self.state.objectives,
            cs_strings: &self.state.cs_strings,
            entities: &interpolated,
            clipmap: Some(clipmap),
        };
        // Dispatch server-only playerstate events from skipped snapshots and the active
        // authoritative snapshot(s) before predicted events so high-rate predicted tools like
        // `WP_PLIERS` (50 ms `EV_FIRE_WEAPON`) cannot evict `EV_GENERAL_SOUND(GAMESOUND_WORLD_BUILD)`
        // or `EV_MG42_FIXED` from the 4-slot ring buffer before dispatch.
        for skipped in &skipped_snaps {
            self.events.dispatch_authoritative_player_events(
                &skipped.player_state,
                &ev_ctx,
                &mut out,
            );
        }
        if let Some(snap) = self.interpolator.snap() {
            self.events
                .dispatch_authoritative_player_events(&snap.player_state, &ev_ctx, &mut out);
        }
        if predict_from_next_snap && let Some(next_snap) = self.interpolator.next_snap() {
            self.events.dispatch_authoritative_player_events(
                &next_snap.player_state,
                &ev_ctx,
                &mut out,
            );
        }
        self.events
            .dispatch_player_events(predicted_ps, &ev_ctx, &mut out);
        // Dispatch events from any intermediate snapshots skipped during a multi-snapshot advance
        // so single-snapshot `freeAfterEvent` entities (e.g. grenade/mine explosions) are never
        // missed across frame hitches.
        for skipped in &skipped_snaps {
            self.events.begin_entity_frame(skipped.server_time);
            for ent in &skipped.entities {
                let origin =
                    if ent.pos.tr_type == TrajectoryType::Stationary && ent.origin != Vec3::ZERO {
                        ent.origin
                    } else {
                        ent.pos.tr_base
                    };
                self.events
                    .dispatch_entity_events(ent, origin, &ev_ctx, &mut out);
            }
            self.events.end_entity_frame();
        }
        let et_events = et_events_base(self.events.profile());
        // Tank hulls named by mounted-MG `script_mover`s (`density & 4` -> `effect3Time`).
        let tank_hulls: Vec<i32> = interpolated
            .iter()
            .filter(|e| e.e_type == ET_MOVER && e.state.density & 4 != 0)
            .map(|e| e.state.effect3_time)
            .filter(|&n| n > 0)
            .collect();
        self.frame_looping.clear();
        self.frame_triggered_mines.clear();
        self.state.satchel_charge_origin = None;
        self.events
            .begin_entity_frame(self.interpolator.snap().map_or(time, |s| s.server_time));
        for ent in &interpolated {
            self.events
                .dispatch_entity_events(&ent.state, ent.origin, &ev_ctx, &mut out);

            // `CG_Missile` (`cg_ents.c:1248-1254`): track the viewed player's planted satchel
            // via `s1->clientNum == cg.snap->ps.clientNum` so the detonator works both locally
            // and while spectating a Covert Ops (#394).
            if ent.e_type == ET_MISSILE
                && ent.weapon == WeaponId::Satchel.as_i32()
                && ent.state.client_num == snap_ps.client_num
            {
                self.state.satchel_charge_origin = Some(ent.origin);
            }

            // `G_LandmineTriggered` / `CG_Missile`: stepping on an armed landmine sets
            // `es.effect1Time = 2` (no `EV_*` event) and triggers `mine_on.wav` once.
            if ent.e_type == ET_MISSILE
                && ent.weapon == WeaponId::Landmine.as_i32()
                && ent.state.effect1_time == 2
            {
                self.frame_triggered_mines.push(ent.number);
                if !self.triggered_mines.contains(&ent.number) {
                    out.audio.push(CGameAudioEvent::ChannelSound {
                        entity_num: ent.number,
                        channel: CHAN_WEAPON,
                        flags: 0,
                        sound_path: "sound/weapons/landmine/mine_on.wav".to_owned(),
                        origin: Some(ent.origin),
                        volume: 1.0,
                        max_distance: crate::engine_api::SOUND_RANGE_DEFAULT,
                    });
                }
            }

            // Emit spatial looping audio for non-temp entities with `loopSound > 0`
            // (temp-event entities reuse `loopSound` as event metadata, e.g. headshot).
            let (volume, range) = loop_sound_volume_range(ent);
            let server_loop = (ent.e_type < et_events && ent.state.loop_sound > 0)
                .then(|| self.state.game_sound(ent.state.loop_sound))
                .flatten();
            // A moving tank plays its engine loop even before the map script starts it.
            let tank_loop = (ent.e_type == ET_MOVER)
                .then(|| {
                    self.tank_engine.observe(
                        ent.number,
                        tank_hulls.contains(&ent.number),
                        ent.origin,
                        server_loop.map(|p| (p, volume)),
                        time,
                    )
                })
                .flatten();
            if let Some((sound_path, volume)) =
                tank_loop.or_else(|| server_loop.map(|p| (p, volume)))
            {
                push_unique_entity(&mut self.frame_looping, ent.number);
                out.audio.push(CGameAudioEvent::Looping {
                    entity_num: ent.number,
                    sound_path: sound_path.to_owned(),
                    origin: ent.origin,
                    volume,
                    range,
                });
            }
            // `CG_AddSoundWeapon` (`cg_weapons.c:3064`): `.weap` `readySound` / `firingSound`
            // loops for third-person player entities (#386).
            if ent.e_type == ET_PLAYER
                && let Some(sound_path) =
                    held_weapon_loop_sound(&self.weapon_assets, ent.weapon, ent.e_flags)
            {
                push_unique_entity(&mut self.frame_looping, ent.number);
                out.audio.push(CGameAudioEvent::Looping {
                    entity_num: ent.number,
                    sound_path: sound_path.to_owned(),
                    origin: ent.origin,
                    volume: 1.0,
                    range: SOUND_RANGE_DEFAULT,
                });
            }
            // `CG_Missile` (`cg_ents.c:1280`): `.weap` `missileSound` for airborne projectiles
            // and armed dynamite `spindownSound` (#386).
            if let Some((sound_path, volume)) = missile_loop_sound(&self.weapon_assets, ent, time) {
                push_unique_entity(&mut self.frame_looping, ent.number);
                out.audio.push(CGameAudioEvent::Looping {
                    entity_num: ent.number,
                    sound_path: sound_path.to_owned(),
                    origin: ent.origin,
                    volume,
                    range: SOUND_RANGE_DEFAULT,
                });
            }
            if ent.e_type == ET_MISSILE
                && ent.weapon == WeaponId::Dynamite.as_i32()
                && ent.state.effect1_time != 0
                && let Some(sound_path) = self
                    .weapon_assets
                    .spindown_sound(WeaponId::Dynamite)
                    .filter(|s| !s.is_empty())
            {
                push_unique_entity(&mut self.frame_looping, ent.number);
                out.audio.push(CGameAudioEvent::Looping {
                    entity_num: ent.number,
                    sound_path: sound_path.to_owned(),
                    origin: ent.origin,
                    volume: 1.0,
                    range: SOUND_RANGE_DEFAULT,
                });
            }
            // `CG_Speaker`: an auto-triggering `ET_SPEAKER` (`clientNum` = random wait) plays
            // its `eventParm` sound on `CHAN_ITEM` every `frame * 100 + clientNum * 100 *
            // crandom()` ms.
            if ent.e_type == ET_SPEAKER && ent.state.client_num != 0 {
                let slot = usize::try_from(ent.number).ok().filter(|&i| i < 1024);
                let due = slot
                    .and_then(|i| self.speaker_next_ms.get(i).copied().flatten())
                    .is_none_or(|next| time >= next);
                if due {
                    if let Some(sound_path) = self.state.game_sound(ent.state.event_parm) {
                        out.audio.push(CGameAudioEvent::ChannelSound {
                            entity_num: ent.number,
                            channel: CHAN_ITEM,
                            flags: 0,
                            sound_path: sound_path.to_owned(),
                            origin: Some(ent.origin),
                            volume: 1.0,
                            max_distance: crate::engine_api::SOUND_RANGE_DEFAULT,
                        });
                    }
                    let crandom = crandom(&mut self.speaker_rng);
                    let next = time as f32
                        + ent.state.frame as f32 * 100.0
                        + ent.state.client_num as f32 * 100.0 * crandom;
                    if let Some(i) = slot {
                        set_dense_slot(&mut self.speaker_next_ms, i, Some(next as i32));
                    }
                }
            }
        }
        self.events.end_entity_frame();
        if let Some(revive_ms) = self.events.take_last_revive_time_ms() {
            self.state.last_revive_time_ms = Some(revive_ms);
        }
        // `CG_AddSoundWeapon` for the local or followed player (`cg.predictedPlayerEntity` is
        // omitted from the snapshot's entity list, #386).
        if predicted_entity_visible(predicted_ps, self.state.game_profile)
            && !interpolated
                .iter()
                .any(|e| e.number == predicted_ps.client_num && e.e_type == ET_PLAYER)
            && let Some(sound_path) = held_weapon_loop_sound(
                &self.weapon_assets,
                predicted_ps.weapon,
                predicted_ps.e_flags,
            )
        {
            push_unique_entity(&mut self.frame_looping, predicted_ps.client_num);
            out.audio.push(CGameAudioEvent::Looping {
                entity_num: predicted_ps.client_num,
                sound_path: sound_path.to_owned(),
                origin: predicted_ps.origin,
                volume: 1.0,
                range: SOUND_RANGE_DEFAULT,
            });
        }
        if !self.active_looping_entities.is_empty() {
            for &stale_entity_num in &self.active_looping_entities {
                if !self.frame_looping.contains(&stale_entity_num) {
                    out.audio.push(CGameAudioEvent::StopEntity {
                        entity_num: stale_entity_num,
                    });
                }
            }
        }
        std::mem::swap(&mut self.active_looping_entities, &mut self.frame_looping);
        std::mem::swap(&mut self.triggered_mines, &mut self.frame_triggered_mines);

        // `CG_Trace` / `CG_PointContents` see the solid entities too (doors, tanks, moving
        // water), not just the static world.
        let view_world = CompositeWorld {
            clipmap,
            entities: &self.dynamic_colliders_scratch,
        };
        self.crouch_eye_in_water = mortar_crouch_eye_in_water(snap_ps, &view_world);

        // Weapon selection bookkeeping and event-driven auto-switching.
        let ctx = WeaponSelectContext {
            ps: predicted_ps,
            snap_ps,
            time,
            silenced_side_arm: self.prediction.silenced_side_arm(),
            zoomed_binoc: self.view.zoomed_binoc,
            water_level: self.prediction.predicted_pmove_state().water_level,
            pronedelay: self.prediction.pmove_config.pronedelay,
            crouch_eye_in_water: self.crouch_eye_in_water,
        };
        self.weapon_selection
            .update(&ctx, &mut out.console_commands);
        // `CG_EntityEvent` for the predicted client: stair step / landing eye smoothing (steps
        // are not smoothed while the playerstate is interpolated).
        let interpolating = following || self.prediction.config.no_predict;
        let legacy_items = self.state.game_profile.is_legacy();
        let mut step_event_total = 0i32;
        let mut step_event_count = 0i32;
        for rec in self.events.drain_player_event_records() {
            let (event, parm) = (rec.event, rec.parm);
            if let Some(view_event) = event.view_height_event() {
                match view_event {
                    ViewHeightEvent::Step(step) => {
                        step_event_total += step;
                        step_event_count += 1;
                    }
                    ViewHeightEvent::Land(change) => {
                        self.view.on_land(change as f32, time, input.sub_ms);
                    }
                }
            }
            // `cg_event.c:2433`: nonzero `eventParm` on `EV_FIRE_WEAPON(B)` only stops artillery
            // sfx and must not trigger local recoil or update `last_fired_weapon` (#387).
            if matches!(event, EntityEvent::FireWeapon | EntityEvent::FireWeaponB) && parm != 0 {
                continue;
            }
            // `CG_FireWeapon` for the playerstate client: kick the first-person weapon.
            match event {
                EntityEvent::FireWeapon
                | EntityEvent::FireWeaponB
                | EntityEvent::FireWeaponLastShot
                | EntityEvent::Mg42Fire
                | EntityEvent::MountedMg42Fire
                | EntityEvent::FireWeaponAaGun => self.viewmodel.on_fire(),
                _ => {}
            }
            if !following {
                let mounted = EntityFlags::from_bits_truncate(rec.e_flags as u32).intersects(
                    EntityFlags::MG42_ACTIVE | EntityFlags::AAGUN_ACTIVE | EntityFlags::MOUNTEDTANK,
                ) || matches!(
                    event,
                    EntityEvent::Mg42Fire
                        | EntityEvent::MountedMg42Fire
                        | EntityEvent::FireWeaponAaGun
                );
                if !mounted {
                    self.weapon_selection.on_player_event(
                        &ctx,
                        event,
                        rec.weapon,
                        &mut out.console_commands,
                    );
                }
                handle_pickup_autoswitch(
                    self.auto_switch,
                    self.prev_weapons,
                    &mut self.weapon_selection,
                    &ctx,
                    event,
                    // #235: `bg_itemlist` order differs between `etmain` and ET:Legacy.
                    item_by_index_for(parm, legacy_items),
                );
            }
        }
        self.prev_weapons = predicted_ps.weapons;

        // View reactions: `EV_SHAKE` and damage kicks.
        for (origin, radius) in self.events.drain_shakes() {
            self.view
                .on_shake_event(snap_ps.origin, origin, radius, time);
        }
        self.view
            .check_damage(predicted_ps, predicted_ps.viewangles, time);
        let this_frame_teleport = self.interpolator.this_frame_teleport();
        if self.interpolator.snap().is_some() {
            self.view
                .check_viewheight_sub(predicted_ps, time, input.sub_ms, this_frame_teleport);
        }

        // Smooth upward stair / slope steps (`EV_STEP_*`) using the exact predicted vertical rise
        // rather than the coarse 4/8/12/16 event buckets, and pass the absorbed delta to
        // `LocalTickInterp` so sub-tick blending never fights `CG_StepOffset`.
        let step_absorbed = if step_event_total > 0 && !interpolating && !this_frame_teleport {
            let step_amount = if let Some((prev_origin, prev_cmd_time)) = self
                .local_tick_interp
                .pre_step_origin(predicted_ps, frame_correction, frame_mover_step)
            {
                if predicted_ps.command_time > prev_cmd_time {
                    let actual_dz = predicted_ps.origin.z - prev_origin.z;
                    let max_step = step_event_total as f32 + 3.0 * step_event_count as f32;
                    actual_dz.clamp(0.0, max_step)
                } else {
                    // Retroactive server event without a new local tick: any Z discrepancy is
                    // already being smoothed by `cg_errordecay`.
                    0.0
                }
            } else {
                step_event_total as f32
            };
            self.view
                .on_step(step_amount, time, input.sub_ms, interpolating)
        } else {
            0.0
        };

        // `CG_CalcViewValues`: camera pose, FOV, zoom and mouse sensitivity.
        let viewlock_target = (predicted_ps.viewlocked != 0)
            .then(|| {
                interpolated
                    .iter()
                    .find(|e| e.number == predicted_ps.viewlocked_ent_num)
                    .map(|e| e.origin)
            })
            .flatten();
        let view_origin = if !interpolating && input.tick_interval_ms > 1 {
            self.local_tick_interp.sample(
                predicted_ps,
                time,
                input.sub_ms,
                input.tick_interval_ms,
                frame_correction,
                frame_mover_step,
                step_absorbed,
            ) + self.prediction.decayed_error_offset(time)
        } else {
            if !interpolating {
                self.local_tick_interp.record_unsampled(predicted_ps);
            } else {
                self.local_tick_interp.reset();
            }
            self.prediction.smoothed_origin(time)
        };
        self.latest_view_base_origin = view_origin;
        // Prediction diagnostics: per-frame view trace
        // (`RUST_LOG=etgold_cgame::predtrace=trace`; `cg_showmiss` is printed by the client).
        if tracing::enabled!(target: "etgold_cgame::predtrace", tracing::Level::TRACE) {
            let err = self.prediction.decayed_error_offset(time);
            tracing::trace!(
                target: "etgold_cgame::predtrace",
                "t={time} sub={:.3} cmd={} snap={} raw={:.3},{:.3},{:.3} view={:.3},{:.3},{:.3} \
                 vel={:.1},{:.1} err={:.3} corr={:.3} pred={} back={} mismatch={} interp={}",
                input.sub_ms,
                predicted_ps.command_time,
                self.interpolator.snap().map_or(0, |s| s.server_time),
                predicted_ps.origin.x,
                predicted_ps.origin.y,
                predicted_ps.origin.z,
                view_origin.x,
                view_origin.y,
                view_origin.z,
                predicted_ps.velocity.x,
                predicted_ps.velocity.y,
                err.length(),
                frame_correction.length(),
                self.prediction.stats.num_predicted,
                self.prediction.stats.num_played_back,
                self.prediction.stats.last_mismatch,
                interpolating,
            );
        }
        let free_look = allow_free_look(interpolating, predicted_ps);
        let mut live_ps_storage;
        let view_ps = if free_look && let Some(live_angles) = input.live_view_angles_deg {
            live_ps_storage = predicted_ps.clone();
            live_ps_storage.viewangles =
                live_render_view_angles(live_angles, predicted_ps.delta_angles);
            &live_ps_storage
        } else {
            predicted_ps
        };
        let view_input = ViewInput {
            ps: view_ps,
            snap_ps,
            time,
            sub_ms: input.sub_ms,
            frametime_ms,
            origin: view_origin,
            weapon_select: self.weapon_selection.weapon_select,
            demo_playback: self.demo_playback,
            viewlock_target,
        };
        let view = self.view.calc_view(&view_input, Some(&view_world));
        // `CG_UnderwaterSounds`: `underwater.wav` loops at the listener while the view is
        // submerged (#295).
        if view.underwater {
            out.audio.push(CGameAudioEvent::Looping {
                entity_num: UNDERWATER_LOOP_ENTITY,
                sound_path: "sound/player/underwater.wav".to_owned(),
                origin: view.origin,
                volume: 1.0,
                range: crate::engine_api::SOUND_RANGE_DEFAULT,
            });
        } else if self.underwater_loop {
            out.audio.push(CGameAudioEvent::StopEntity {
                entity_num: UNDERWATER_LOOP_ENTITY,
            });
        }
        self.underwater_loop = view.underwater;

        // Medic adrenaline FOV boost on top of the un-zoomed view (#416).
        let (mut fov_x, mut fov_y) = (view.fov_x, view.fov_y);
        let adrenaline_boost = adrenaline_fov_boost_deg(
            predicted_ps.powerups[PW_ADRENALINE],
            self.state.server_time_ms,
        );
        if !view.scoped && !view.binoculars && adrenaline_boost != 0.0 {
            fov_x += adrenaline_boost;
            let aspect = self.view.settings.viewport_width / self.view.settings.viewport_height;
            fov_y = 2.0
                * ((fov_x * 0.5).to_radians().tan() / aspect)
                    .atan()
                    .to_degrees();
        }

        out.render.reserve(interpolated.len() + 3);
        out.render.push(CGameRenderEvent::CameraUpdate {
            origin: view.origin,
            angles_deg: view.angles,
            fov_x_deg: fov_x,
            fov_y_deg: fov_y,
            leanf: predicted_ps.leanf,
            scoped: view.scoped,
            binoculars: view.binoculars,
            zoom_sensitivity: view.zoom_sensitivity,
            third_person: view.third_person,
        });

        if !view.third_person {
            let emitted_weapon = WeaponId::from_i32(predicted_ps.weapon).unwrap_or(WeaponId::None);
            let model_path = if emitted_weapon == WeaponId::None {
                String::new()
            } else {
                emitted_weapon.def().viewmodel_path.to_owned()
            };
            out.render.push(CGameRenderEvent::ViewModelUpdate {
                weapon: emitted_weapon,
                model_path,
                offset: self.viewmodel.total_offset(),
                angles_deg: self.viewmodel.total_angles_deg(),
                crosshair_spread: self.viewmodel.crosshair_spread_radius,
            });
        } else if predicted_entity_visible(predicted_ps, self.state.game_profile) {
            // The playerstate client has no snapshot entity (`BG_PlayerStateToEntityState`):
            // derive it so third-person, death and follow cameras show the body.
            out.render.push(CGameRenderEvent::EntitySync {
                entity_num: predicted_ps.client_num,
                origin: predicted_ps.origin,
                angles_deg: Vec3::new(0.0, predicted_ps.viewangles.y, 0.0),
                inline_model: None,
                model_path: None,
                weapon: WeaponId::from_i32(predicted_ps.weapon),
                e_type: ET_PLAYER,
            });
        }
        for ent in &interpolated {
            let model_path = if ent.model_index > 0 {
                self.state
                    .model_path(ent.model_index as usize)
                    .map(str::to_owned)
            } else {
                None
            };
            out.render.push(CGameRenderEvent::EntitySync {
                entity_num: ent.number,
                origin: ent.origin,
                angles_deg: ent.angles,
                inline_model: ent.inline_model_index,
                model_path,
                weapon: WeaponId::from_i32(ent.weapon),
                e_type: ent.e_type,
            });
        }

        // `CG_EntityEffects` light styles (`CS_DLIGHTS`) and `CG_DrawFlashFade` (`CS_SCREENFADE`).
        if self.light_styles_revision != Some(self.state.dlight_revision) {
            self.light_styles.setup(&self.state.dlight_styles, time);
            self.light_styles_revision = Some(self.state.dlight_revision);
        }
        for ent in &interpolated {
            let constant_light = ent.state.constant_light;
            if constant_light == 0 {
                continue;
            }
            let Some(light) = self.light_styles.light(ent.number, constant_light, time) else {
                continue;
            };
            out.render.push(CGameRenderEvent::ScriptedLight {
                entity_num: ent.number,
                origin: ent.origin,
                color: light.color,
                intensity: light.intensity,
                radius: DLIGHT_STYLE_RADIUS,
            });
            if let Some(sound_path) = light.sound.and_then(|i| self.state.game_sound(i)) {
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: sound_path.to_owned(),
                    origin: ent.origin,
                    entity_num: Some(ent.number),
                    volume: 1.0,
                    max_distance: 1250.0,
                });
            }
        }
        let elapsed_ms = (input.dt_sec * 1000.0).round() as i32;
        let alpha = self
            .screen_fade
            .update(&self.state.screen_fade, time, elapsed_ms);
        out.render.push(CGameRenderEvent::ScreenFade { alpha });

        if !out.kill_feed.is_empty() {
            self.state.record_kill_feed(&out.kill_feed);
        }

        self.latest_entities = interpolated;
        Ok(out)
    }
}

/// Returns `true` when intermediate render frames may bypass `predicted_ps.viewangles` with
/// live mouse look (`#407`: disabled when prone, deployed on a mortar or bipod MG, in limbo,
/// viewlocked, player-locked, mounted, or outside normal/noclip/spectator movement).
#[must_use]
fn allow_free_look(interpolating: bool, predicted_ps: &PlayerState) -> bool {
    let pm_type = net_pm_type_to_physics(predicted_ps.pm_type);
    let pm_flags = PmFlags::from_bits_truncate(predicted_ps.pm_flags as u32);
    let eflags = EntityFlags::from_bits_truncate(predicted_ps.e_flags as u32);
    !interpolating
        && predicted_ps.viewlocked == 0
        && !pm_flags.intersects(PmFlags::TIME_LOCKPLAYER | PmFlags::LIMBO)
        && !eflags.intersects(
            EntityFlags::MG42_ACTIVE
                | EntityFlags::AAGUN_ACTIVE
                | EntityFlags::MOUNTEDTANK
                | EntityFlags::PRONE,
        )
        && !weapon_has_type(predicted_ps.weapon, WEAPON_TYPE_SET)
        && matches!(pm_type, PmType::Normal | PmType::Noclip | PmType::Spectator)
}

/// `weaponstate_t::WEAPON_FIRING` / `WEAPON_RELOADING`.
const WEAPON_FIRING: i32 = 7;
const WEAPON_RELOADING: i32 = 9;

/// Evaluates `CG_ItemPickup` (`cg_event.c`): handles unconditional `selectedWeaponDropped`
/// replacement even when `cg_autoswitch == 0`, then `cg_autoswitch` (`1` = Always, `2` = If new,
/// `3` = If better by weapon-bank order, `4` = New or better) for `IT_WEAPON` pickups only (#408).
fn handle_pickup_autoswitch(
    auto_switch: i32,
    prev_weapons: [i32; 2],
    weapon_selection: &mut WeaponSelection,
    ctx: &WeaponSelectContext<'_>,
    event: EntityEvent,
    item: Option<&ItemDef>,
) {
    if !matches!(
        event,
        EntityEvent::ItemPickup | EntityEvent::ItemPickupQuiet | EntityEvent::GlobalItemPickup
    ) {
        return;
    }
    // Do not auto-switch while dead (`PM_DEAD = 3`) or frozen (`PM_FREEZE = 4`).
    if matches!(ctx.snap_ps.pm_type, 3 | 4) {
        return;
    }
    let Some(item) = item else {
        return;
    };
    if item.item_type != ItemType::Weapon {
        return;
    }
    let picked = item.weapon;
    let picked_id = picked.as_i32();
    let owns_in = |mask: [i32; 2], id: i32| {
        (0..64).contains(&id) && (mask[(id >> 5) as usize] & (1 << (id & 31))) != 0
    };

    let mut selected_weapon_dropped = false;
    // We just dropped the currently selected weapon
    // (`!COM_BitCheck(cg.snap->ps.weapons, cg.weaponSelect)`).
    if weapon_selection.weapon_select != 0
        && !owns_in(ctx.snap_ps.weapons, weapon_selection.weapon_select)
    {
        let firing = ctx.snap_ps.weaponstate == WEAPON_FIRING;
        weapon_selection.weapon_select = 0;
        weapon_selection.weapon_select_during_firing = if firing { ctx.time } else { 0 };
        selected_weapon_dropped = true;
    }

    let select_picked = |sel: &mut WeaponSelection| {
        sel.weapon_select_time = ctx.time;
        sel.weapon_select = picked_id;
        sel.weapon_select_during_firing = if ctx.ps.weaponstate == WEAPON_FIRING {
            ctx.time
        } else {
            0
        };
    };

    // Keep a valid active weapon when a pickup replaces the currently selected one (for example
    // MP40 -> Thompson swap via `+activate`). This does not depend on `cg_autoswitch`.
    if selected_weapon_dropped && picked != WeaponId::AmmoPack && picked != WeaponId::None {
        select_picked(weapon_selection);
    }

    if auto_switch <= 0 || ctx.ps.weaponstate == WEAPON_RELOADING {
        return;
    }

    // Never autoswitch to scoped secondary modes, to a rifle while holding a rifle grenade, or to
    // ammo packs (`WP_AMMO`).
    if weapon_has_type(picked_id, WEAPON_TYPE_SCOPED)
        || (weapon_has_type(weapon_selection.weapon_select, WEAPON_TYPE_RIFLENADE)
            && weapon_has_type(picked_id, WEAPON_TYPE_RIFLE))
        || !is_autoswitch_combat_weapon(picked)
    {
        return;
    }

    let current_id = weapon_selection.weapon_select;
    if current_id == 0 || auto_switch == 1 {
        select_picked(weapon_selection);
        return;
    }

    let is_new = !picked.is_owned_in_mask(prev_weapons);
    let is_better = weapon_bank_index(current_id)
        .zip(weapon_bank_index(picked_id))
        .is_some_and(|((cur_bank, _), (pickup_bank, _))| pickup_bank > cur_bank);

    let should_switch = match auto_switch {
        2 => is_new,
        3 => is_better,
        4 => is_new || is_better,
        _ => false,
    };
    if should_switch {
        select_picked(weapon_selection);
    }
}

/// Returns `true` if `weapon` is a real combat weapon eligible for `cg_autoswitch`.
#[must_use]
const fn is_autoswitch_combat_weapon(weapon: WeaponId) -> bool {
    !matches!(
        weapon,
        WeaponId::None
            | WeaponId::Medpack
            | WeaponId::AmmoPack
            | WeaponId::DummyMg42
            | WeaponId::SmokeTrail
            | WeaponId::MapMortar
            | WeaponId::VeryBigExplosion
            | WeaponId::Airstrike
            | WeaponId::Artillery
    )
}

/// `entityType_t::ET_PLAYER`.
const ET_PLAYER: i32 = 1;

impl CGameModule for CGameRuntime {
    fn init(&mut self, engine: &mut dyn ClientEngineApi) -> Result<(), CGameError> {
        self.shutdown();
        self.last_uinfo = None;
        self.last_cvar_generation = None;
        self.sync_cvars(engine);
        self.initialized = true;
        debug!("etgold-cgame initialized");
        Ok(())
    }

    fn shutdown(&mut self) {
        self.state.reset();
        self.interpolator.reset();
        self.prediction.reset();
        self.viewmodel = ViewModelState::default();
        self.events.reset();
        self.weapon_selection.reset();
        self.view.reset();
        self.latest_entities.clear();
        self.active_looping_entities.clear();
        self.frame_looping.clear();
        self.triggered_mines.clear();
        self.frame_triggered_mines.clear();
        self.local_tick_interp.reset();
        self.latest_view_base_origin = Vec3::ZERO;
        self.crouch_eye_in_water = false;
        self.grenade_last_time = 0;
        self.dynamic_colliders_scratch.clear();
        self.speaker_next_ms.clear();
        self.tank_engine.clear();
        self.prev_weapons = [0; 2];
        self.reset_scripted_visuals();
        self.last_frame_time = None;
        self.last_server_count = None;
        self.last_cvar_generation = None;
        self.identify_client_request = 0;
        self.set_demo_playback(false);
        self.initialized = false;
    }

    fn on_gamestate(&mut self, gamestate: &Gamestate) -> Result<(), CGameError> {
        self.state.apply_gamestate(gamestate);
        self.interpolator.reset();
        self.prediction.reset();
        self.events.reset();
        // A map change can switch mod: re-detect the game module on every gamestate.
        self.sync_game_profile();
        self.weapon_selection.reset();
        self.view.reset();
        self.active_looping_entities.clear();
        self.frame_looping.clear();
        self.triggered_mines.clear();
        self.frame_triggered_mines.clear();
        self.local_tick_interp.reset();
        self.latest_view_base_origin = Vec3::ZERO;
        self.crouch_eye_in_water = false;
        self.grenade_last_time = 0;
        self.dynamic_colliders_scratch.clear();
        self.speaker_next_ms.clear();
        self.tank_engine.clear();
        self.prev_weapons = [0; 2];
        self.reset_scripted_visuals();
        self.last_server_count = None;
        // `CG_ParseModInfo`: fixed physics / pmove settings feed prediction. A server without
        // `CS_MODINFO` (vanilla `etmain`) parses as empty, so the previous server's
        // `g_fixedphysics` / `g_pronedelay` never leak onto it.
        let modinfo = gamestate
            .configstrings
            .get(&crate::objectives::CS_MODINFO)
            .map_or("", String::as_str);
        self.prediction.apply_modinfo(modinfo);
        let serverinfo = gamestate
            .configstrings
            .get(&crate::objectives::CS_SERVERINFO)
            .map_or("", String::as_str);
        self.prediction.apply_serverinfo(
            serverinfo,
            self.state.server_gamename.as_deref(),
            self.state.server_fs_game.as_deref(),
        );
        Ok(())
    }

    fn on_configstring(&mut self, index: u16, value: &str) -> Result<(), CGameError> {
        self.state.apply_configstring(index, value);
        self.sync_game_profile();
        if index == crate::objectives::CS_MODINFO {
            self.prediction.apply_modinfo(value);
        } else if index == crate::objectives::CS_SERVERINFO {
            self.prediction.apply_serverinfo(
                value,
                self.state.server_gamename.as_deref(),
                self.state.server_fs_game.as_deref(),
            );
        }
        Ok(())
    }

    fn on_server_command(&mut self, command: &str) -> Result<CGameOutput, CGameError> {
        let mut out = CGameOutput::new();
        let args = CmdArgs::tokenize(command);
        if args.argv(0) == "map_restart" {
            self.map_restart();
        } else {
            self.state.apply_server_args(&args, &mut out);
            self.sync_game_profile();
            if args.argv(0) == "cs" {
                match args.argv(1).parse::<u16>().ok() {
                    Some(crate::objectives::CS_MODINFO) => {
                        self.prediction.apply_modinfo(&args.args_from(2));
                    }
                    Some(crate::objectives::CS_SERVERINFO) => {
                        self.prediction.apply_serverinfo(
                            &args.args_from(2),
                            self.state.server_gamename.as_deref(),
                            self.state.server_fs_game.as_deref(),
                        );
                    }
                    _ => {}
                }
            }
        }
        Ok(out)
    }

    fn on_snapshot(&mut self, mut snapshot: Snapshot) -> Result<(), CGameError> {
        if !snapshot.valid {
            return Err(CGameError::InvalidSnapshot(
                "attempted to ingest invalid snapshot".to_owned(),
            ));
        }
        // Everything downstream works in ET:Legacy numbering and stats layout.
        normalize_snapshot(&mut snapshot, self.state.game_profile);
        self.interpolator.push_snapshot(snapshot);
        self.prediction.invalidate_mover_cache();
        Ok(())
    }

    fn push_usercmd(&mut self, cmd: UserCmd) -> i32 {
        self.prediction.record_usercmd(cmd)
    }

    fn frame(
        &mut self,
        engine: &mut dyn ClientEngineApi,
        input: CGameFrameInput,
    ) -> Result<CGameOutput, CGameError> {
        if !self.initialized {
            return Err(CGameError::NotInitialized);
        }
        self.sync_cvars(engine);
        let out = self.tick_frame(engine.clipmap(), input)?;
        for cmd in &out.client_commands {
            engine.send_client_command(cmd);
        }
        if engine.wants_submit_output() {
            engine.submit_output(out.clone());
        }
        Ok(out)
    }

    fn interpolated_entities(&self) -> &[InterpolatedEntity] {
        &self.latest_entities
    }
}

#[cfg(test)]
mod tests {
    use etgold_net::{EntityState, Trajectory, TrajectoryType};

    use super::*;
    use crate::engine_api::RecordingEngineApi;
    use crate::events::EntityEvent;
    use crate::objectives::{
        CS_FIRETEAMS, CS_LEVEL_START_TIME, CS_MODELS, CS_OID_TRIGGERS, CS_PLAYERS, CS_SERVERINFO,
        CS_SOUNDS, CS_VOTE_NO, CS_VOTE_STRING, CS_VOTE_TIME, CS_VOTE_YES, CS_WOLFINFO,
    };

    #[test]
    fn cgame_runtime_lifecycle_decodes_gamestate_votes_fireteams_and_runs_frame() {
        let mut engine = RecordingEngineApi::default();
        engine.set_cvar("cg_errordecay", "100");
        engine.set_cvar("pmove_fixed", "1");

        let mut rt = CGameRuntime::default();
        rt.init(&mut engine).expect("init succeeds");

        let mut gs = Gamestate {
            client_num: 1,
            ..Gamestate::default()
        };
        gs.configstrings.insert(
            CS_SERVERINFO,
            r"\mapname\oasis\sv_hostname\ETGold Test\timelimit\20".to_owned(),
        );
        gs.configstrings
            .insert(CS_LEVEL_START_TIME, "1000".to_owned());
        gs.configstrings
            .insert(CS_WOLFINFO, r"\gamestate\0".to_owned());
        gs.configstrings
            .insert(CS_MODELS + 3, "models/weapons2/mp40/mp40.md3".to_owned());
        gs.configstrings
            .insert(CS_SOUNDS + 2, "sound/vo/general/axis_win.wav".to_owned());
        gs.configstrings.insert(
            CS_PLAYERS + 1,
            r"\n\^2PlayerOne\t\2\c\2\w\8\r\4\s\1321100".to_owned(),
        );
        gs.configstrings.insert(
            CS_PLAYERS + 2,
            r"\n\^1EnemyTwo\t\1\c\0\w\3\r\2\s\1000010".to_owned(),
        );
        gs.configstrings
            .insert(CS_FIRETEAMS, r"\id\0\t\2\l\1\m\1\p\0".to_owned());
        gs.configstrings
            .insert(CS_OID_TRIGGERS, "Old City Water Pump".to_owned());
        gs.configstrings.insert(CS_VOTE_TIME, "2000".to_owned());
        gs.configstrings
            .insert(CS_VOTE_STRING, "map goldrush".to_owned());
        gs.configstrings.insert(CS_VOTE_YES, "4".to_owned());
        gs.configstrings.insert(CS_VOTE_NO, "1".to_owned());

        rt.on_gamestate(&gs).expect("gamestate applied");
        assert_eq!(rt.state.match_info.map_name, "oasis");
        assert_eq!(rt.state.players.len(), 2);
        assert_eq!(rt.state.fireteams.len(), 1);
        assert_eq!(rt.state.objectives.len(), 1);
        assert_eq!(rt.state.active_vote.as_ref().map(|v| v.yes_votes), Some(4));

        let cmd_out = rt
            .on_server_command(r#"cp "Defend the Old City!""#)
            .expect("server cmd");
        assert_eq!(cmd_out.alerts.len(), 1);
        assert_eq!(
            rt.state.last_center_print.as_deref(),
            Some("Defend the Old City!")
        );

        // Ingest a snapshot containing a firing enemy entity.
        let enemy = EntityState {
            number: 2,
            client_num: 2,
            modelindex: 3,
            weapon: WeaponId::Mp40.as_i32(),
            event: EntityEvent::FireWeapon.as_raw(),
            pos: Trajectory {
                tr_type: TrajectoryType::Stationary,
                tr_base: Vec3::new(120.0, 0.0, 24.0),
                ..Trajectory::default()
            },
            ..EntityState::default()
        };
        let mut snap = Snapshot {
            server_time: 2500,
            message_num: 1,
            valid: true,
            player_state: PlayerState {
                client_num: 1,
                command_time: 2500,
                origin: Vec3::new(0.0, 0.0, 24.0),
                weapon: WeaponId::Thompson.as_i32(),
                ..PlayerState::default()
            },
            entities: vec![enemy],
            ..Snapshot::default()
        };
        snap.player_state.stats[0] = 100; // alive: first-person view with a viewmodel
        rt.on_snapshot(snap).expect("snapshot accepted");

        let frame_out = rt
            .frame(
                &mut engine,
                CGameFrameInput {
                    cg_time_ms: 2500,
                    dt_sec: 1.0 / 60.0,
                    ..CGameFrameInput::default()
                },
            )
            .expect("frame ok");

        assert!(
            frame_out
                .render
                .iter()
                .any(|r| matches!(r, CGameRenderEvent::CameraUpdate { .. }))
        );
        assert!(
            frame_out
                .render
                .iter()
                .any(|r| matches!(r, CGameRenderEvent::ViewModelUpdate { .. }))
        );
        assert!(
            frame_out
                .render
                .iter()
                .any(|r| matches!(r, CGameRenderEvent::EntitySync { entity_num: 2, .. }))
        );
        assert!(!frame_out.audio.is_empty());
        assert_eq!(engine.submitted_outputs.len(), 1);

        // Verify Limbo commit command validation.
        let limbo = LimboState {
            open: true,
            selected_team: Team::Axis,
            selected_class: PlayerClass::Engineer,
            selected_weapon: WeaponId::Kar98,
            selected_spawn_point: 2,
        };
        let cmds = limbo.build_commit_commands();
        assert_eq!(cmds[0], format!("team r 2 {}", WeaponId::Kar98.as_i32()));
        assert_eq!(cmds[1], "setspawnpt 2");
    }

    #[test]
    fn cpm_parses_the_popup_icon_type() {
        let mut state = CGameState::new();
        let mut out = CGameOutput::new();
        state.apply_server_command(r#"cpm "Axis captured the flag" 5"#, &mut out);
        state.apply_server_command(r#"cpm "plain""#, &mut out);
        state.apply_server_command(r#"cpm "bad" 99"#, &mut out);
        state.apply_server_command(r#"cpm "Bob disconnected" 0"#, &mut out);
        let icons: Vec<_> = out.alerts.iter().map(|a| a.icon).collect();
        assert_eq!(
            icons,
            vec![
                Some(PopupIcon::Objective),
                Some(PopupIcon::Message),
                Some(PopupIcon::Message),
                Some(PopupIcon::Disconnect),
            ]
        );
        assert!(
            out.alerts
                .iter()
                .all(|a| a.channel == HudAlertChannel::Popup)
        );
    }

    #[test]
    fn tchat_carries_origin_and_location() {
        let mut state = CGameState::new();
        state.map_locations.load_map_entities(vec![
            vec![
                ("classname", "worldspawn"),
                ("mapcoordsmins", "-4200 4200"),
                ("mapcoordsmaxs", "4200 -4200"),
            ],
            vec![
                ("classname", "target_location"),
                ("message", "Water Pump"),
                ("origin", "100 200 30"),
            ],
        ]);
        let mut out = CGameOutput::new();
        state.apply_server_command(r#"tchat "^5go" 7 110 190 30"#, &mut out);
        state.apply_server_command(r#"tchat "^3[nol]wait" 7 110 190 30"#, &mut out);
        state.apply_server_command(r#"chat "^7foo: hi" 3"#, &mut out);
        assert_eq!(out.chat[0].origin, Some(Vec3::new(110.0, 190.0, 30.0)));
        assert_eq!(out.chat[0].location.as_deref(), Some("^3Water Pump"));
        assert!(out.chat[0].team_only);
        assert_eq!(out.chat[1].location, None);
        assert!(out.chat[1].origin.is_some());
        assert_eq!(
            (out.chat[2].origin, out.chat[2].location.as_deref()),
            (None, None)
        );

        // Map locations survive a new gamestate (they come from the map load).
        state.apply_gamestate(&Gamestate::default());
        assert!(state.map_locations.coords.is_some());
        assert_eq!(state.map_locations.locations.len(), 1);
    }

    #[test]
    fn legacy_fireteam_configstrings_resolve_team_and_members() {
        use crate::objectives::{CS_FIRETEAMS, CS_PLAYERS};
        let mut state = CGameState::new();
        state.apply_configstring(CS_PLAYERS + 2, r"\n\Leader\t\1\c\0");
        state.apply_configstring(CS_PLAYERS + 5, r"\n\Member\t\1\c\1");
        state.apply_configstring(CS_FIRETEAMS + 4, r"\id\1\l\2\p\0\c\0000000000000024");
        let ft = &state.fireteams[&4];
        assert_eq!((ft.id, ft.name.as_str(), ft.team), (1, "Bruno", Team::Axis));
        assert_eq!(ft.members, vec![2, 5]);
        assert_eq!(state.players[&5].fireteam_id, Some(1));

        // Leader switches team: the fireteam follows (`CG_ParseFireteams` uses clientinfo).
        state.apply_configstring(CS_PLAYERS + 2, r"\n\Leader\t\2\c\0");
        assert_eq!(state.fireteams[&4].team, Team::Allies);
        assert_eq!(state.fireteams[&4].name, "Baker");

        // Member leaves, then the fireteam disbands (`id -1`).
        state.apply_configstring(CS_FIRETEAMS + 4, r"\id\1\l\2\p\0\c\0000000000000004");
        assert_eq!(state.players[&5].fireteam_id, None);
        assert_eq!(state.players[&2].fireteam_id, Some(1));
        state.apply_configstring(CS_FIRETEAMS + 4, r"\id\-1");
        assert!(state.fireteams.is_empty());
        assert_eq!(state.players[&2].fireteam_id, None);
    }

    /// #262: `CG_TouchTriggerPrediction` runs every frame: next to an objective trigger the
    /// predicted player reads "You are near <objective>".
    #[test]
    fn touching_an_objective_trigger_prints_you_are_near() {
        use crate::interp::EF_FAKEBMODEL;
        use crate::objectives::CS_OID_TRIGGERS;
        use crate::predict::ET_OID_TRIGGER;

        let mut rt = CGameRuntime::default();
        let mut gs = Gamestate {
            client_num: 0,
            ..Gamestate::default()
        };
        gs.configstrings
            .insert(CS_OID_TRIGGERS + 3, "the Old City Wall".to_owned());
        rt.on_gamestate(&gs).expect("gamestate");

        let snapshot = |trigger_x: f32| {
            let mut ps = PlayerState {
                command_time: 1000,
                ..PlayerState::default()
            };
            ps.stats[0] = 100;
            ps.mins = Vec3::new(-15.0, -15.0, -24.0);
            ps.maxs = Vec3::new(15.0, 15.0, 32.0);
            Snapshot {
                server_time: 1000,
                message_num: 1,
                valid: true,
                player_state: ps,
                entities: vec![EntityState {
                    number: 80,
                    e_type: ET_OID_TRIGGER,
                    // An etpro fake brush model: a 32-unit box packed into `solid`
                    // (`x | zd << 8 | (zu + 32) << 16`).
                    e_flags: EF_FAKEBMODEL,
                    solid: 16 | 16 << 8 | 48 << 16,
                    team_num: 3,
                    pos: Trajectory {
                        tr_type: TrajectoryType::Stationary,
                        tr_base: Vec3::new(trigger_x, 0.0, 0.0),
                        ..Trajectory::default()
                    },
                    ..EntityState::default()
                }],
                ..Snapshot::default()
            }
        };
        let clipmap = ClipMap::empty();
        for (message_num, x, near) in [(1, 60.0, true), (2, 400.0, false)] {
            let mut snap = snapshot(x);
            snap.message_num = message_num;
            snap.server_time = 1000 + message_num * 50;
            rt.on_snapshot(snap).expect("snapshot");
            let out = rt
                .tick_frame(
                    &clipmap,
                    CGameFrameInput {
                        cg_time_ms: 1000 + message_num * 50,
                        ..CGameFrameInput::default()
                    },
                )
                .expect("frame");
            let prints: Vec<_> = out
                .alerts
                .iter()
                .filter(|a| a.channel == HudAlertChannel::ObjectivePrint)
                .map(|a| a.message.as_str())
                .collect();
            if near {
                assert_eq!(prints, ["You are near the Old City Wall"], "x {x}");
            } else {
                assert!(prints.is_empty(), "x {x}: {prints:?}");
            }
        }
    }

    #[test]
    fn game_profile_follows_the_server_and_converts_snapshots_and_usercmds() {
        use etgold_net::ProtocolProfile;

        use crate::objectives::CS_SYSTEMINFO;

        let gamestate = |cs: &[(u16, &str)]| Gamestate {
            configstrings: cs.iter().map(|&(i, v)| (i, v.to_owned())).collect(),
            ..Gamestate::default()
        };
        let mut rt = CGameRuntime::default();
        assert_eq!(rt.game_profile(), GameProfile::Legacy);

        rt.on_gamestate(&gamestate(&[(
            CS_SERVERINFO,
            "\\mapname\\oasis\\gamename\\etmain",
        )]))
        .unwrap();
        assert_eq!(rt.game_profile(), GameProfile::Etmain);
        assert_eq!(rt.prediction.pmove_config.game, GameProfile::Etmain);
        // #306: snapshots are normalized, so the dispatcher stays on the internal numbering.
        assert_eq!(rt.events.profile(), ProtocolProfile::EtLegacy);

        // #227 / #228: a vanilla snapshot is stored in the internal numbering.
        let mut ps = PlayerState {
            weapon: 31, // vanilla WP_MOBILE_MG42
            ..PlayerState::default()
        };
        ps.stats[0] = 100;
        ps.stats[5] = 0; // vanilla STAT_PLAYER_CLASS = PC_SOLDIER
        ps.stats[8] = 0; // vanilla STAT_XP
        rt.on_snapshot(Snapshot {
            server_time: 1000,
            message_num: 1,
            valid: true,
            player_state: ps,
            ..Snapshot::default()
        })
        .unwrap();
        let snap_ps = &rt.interpolator.snap().unwrap().player_state;
        assert_eq!(snap_ps.weapon, 30);
        assert_eq!(snap_ps.stats[8], 20_000, "stamina slot, not the XP");
        // `usercmd_t.weapon` goes out in the vanilla numbering.
        rt.weapon_selection.weapon_select = 30;
        assert_eq!(rt.user_cmd_value().weapon, 31);
        rt.weapon_selection.weapon_select = 41; // WP_K43_SCOPE
        assert_eq!(rt.user_cmd_value().weapon, 43);

        // A map change to an ET:Legacy server switches back.
        rt.on_gamestate(&gamestate(&[(CS_SERVERINFO, "\\gamename\\legacy")]))
            .unwrap();
        assert_eq!(rt.game_profile(), GameProfile::Legacy);
        assert_eq!(rt.events.profile(), ProtocolProfile::EtLegacy);
        rt.weapon_selection.weapon_select = 41;
        assert_eq!(rt.user_cmd_value().weapon, 41);

        // No `gamename`: `fs_game` decides; the base game is etmain.
        rt.on_gamestate(&gamestate(&[(CS_SYSTEMINFO, "\\fs_game\\legacy")]))
            .unwrap();
        assert_eq!(rt.game_profile(), GameProfile::Legacy);
        rt.on_gamestate(&gamestate(&[
            (CS_SERVERINFO, "\\mapname\\oasis"),
            (CS_SYSTEMINFO, ""),
        ]))
        .unwrap();
        assert_eq!(rt.game_profile(), GameProfile::Etmain);
    }

    #[test]
    fn forced_set_mg_drop_moves_weapon_select_along() {
        // #241: standing up from a deployed MG42 (47) switches to the MG42 (30) and the next
        // usercmd must ask for it instead of the set MG.
        let clipmap = ClipMap::empty();
        let mut rt = CGameRuntime::default();
        let mut ps = PlayerState {
            command_time: 1000,
            weapon: 47,
            ..PlayerState::default()
        };
        ps.stats[0] = 100;
        ps.weapons[0] = 1 << 30;
        ps.weapons[1] = 1 << (47 - 32);
        ps.ammoclip[30] = 150;
        rt.on_snapshot(Snapshot {
            server_time: 1000,
            message_num: 1,
            valid: true,
            player_state: ps,
            ..Snapshot::default()
        })
        .unwrap();
        rt.weapon_selection.weapon_select = 47;
        rt.push_usercmd(UserCmd {
            server_time: 1008,
            weapon: 47,
            ..UserCmd::default()
        });
        rt.tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 1008,
                ..CGameFrameInput::default()
            },
        )
        .unwrap();
        assert_eq!(rt.prediction.predicted_player_state().next_weapon, 30);
        assert_eq!(rt.weapon_selection.weapon_select, 30);
        assert_eq!(rt.weapon_selection.weapon_select_during_firing, 0);
        assert_eq!(rt.user_cmd_value().weapon, 30);
    }

    #[test]
    fn ident_client_and_demo_playback_reach_usercmd_and_prediction() {
        let mut rt = CGameRuntime::default();
        assert_eq!(rt.user_cmd_value().ident_client, 0);
        rt.set_identify_client_request(17);
        assert_eq!(rt.user_cmd_value().ident_client, 17);

        assert!(!rt.demo_playback());
        rt.set_demo_playback(true);
        assert!(rt.demo_playback());
        assert!(rt.prediction.config.demo_playback);
        rt.set_demo_playback(false);
        assert!(!rt.prediction.config.demo_playback);
    }

    #[test]
    fn entity_loop_sound_emits_looping_tracks_motion_and_stops_when_cleared_or_gone() {
        use crate::engine_api::ScriptSpeakerAction;
        use crate::events::ET_EVENTS_LEGACY;

        let mut rt = CGameRuntime::default();
        let mut gs = Gamestate {
            client_num: 1,
            ..Gamestate::default()
        };
        gs.configstrings.insert(
            CS_SOUNDS + 4,
            "sound/vehicles/tank/tank_move.wav".to_owned(),
        );
        gs.configstrings.insert(
            CS_SOUNDS + 5,
            "sound/weapons/dynamite/dynamite_timer.wav".to_owned(),
        );
        rt.on_gamestate(&gs).expect("gamestate applied");

        let clipmap = ClipMap::empty();
        let make_ent = |number: i32, e_type: i32, loop_sound: i32, pos: Vec3| EntityState {
            number,
            e_type,
            loop_sound,
            pos: Trajectory {
                tr_type: TrajectoryType::Stationary,
                tr_base: pos,
                ..Trajectory::default()
            },
            ..EntityState::default()
        };

        // Frame 1: moving tank (ent 20) + ticking dynamite (ent 21) + obituary temp entity
        // with `loop_sound = 1` (headshot flag must NOT emit a looping sound) + AlertSpeaker.
        let mut obit = make_ent(
            200,
            ET_EVENTS_LEGACY + EntityEvent::Obituary.as_raw(),
            1,
            Vec3::ZERO,
        );
        obit.other_entity_num = 2;
        obit.other_entity_num2 = 1;
        let mut speaker = make_ent(
            201,
            ET_EVENTS_LEGACY + EntityEvent::AlertSpeaker.as_raw(),
            0,
            Vec3::ZERO,
        );
        speaker.other_entity_num = 3;
        speaker.other_entity_num2 = 2; // On
        let snap1 = Snapshot {
            server_time: 1000,
            message_num: 1,
            valid: true,
            player_state: PlayerState {
                client_num: 1,
                command_time: 1000,
                ..PlayerState::default()
            },
            entities: vec![
                // ET:Legacy `G_SoundIndex` = `CS_SOUNDS` slot + `GAMESOUND_MAX` (14).
                make_ent(20, 4, 18, Vec3::new(100.0, 0.0, 0.0)),
                make_ent(21, 3, 19, Vec3::new(200.0, 50.0, 10.0)),
                obit,
                speaker,
            ],
            ..Snapshot::default()
        };
        rt.on_snapshot(snap1).expect("snap1");
        let out1 = rt
            .tick_frame(
                &clipmap,
                CGameFrameInput {
                    cg_time_ms: 1000,
                    ..CGameFrameInput::default()
                },
            )
            .expect("frame 1");

        assert!(out1.audio.contains(&CGameAudioEvent::Looping {
            entity_num: 20,
            sound_path: "sound/vehicles/tank/tank_move.wav".to_owned(),
            origin: Vec3::new(100.0, 0.0, 0.0),
            volume: 1.0,
            range: 1250.0,
        }));
        assert!(out1.audio.contains(&CGameAudioEvent::Looping {
            entity_num: 21,
            sound_path: "sound/weapons/dynamite/dynamite_timer.wav".to_owned(),
            origin: Vec3::new(200.0, 50.0, 10.0),
            volume: 1.0,
            range: 1250.0,
        }));
        assert!(
            !out1.audio.iter().any(|a| matches!(
                a,
                CGameAudioEvent::Looping {
                    entity_num: 200,
                    ..
                }
            )),
            "temp event headshot loop_sound must not emit Looping"
        );
        assert!(out1.audio.contains(&CGameAudioEvent::AlertSpeaker {
            speaker_index: 3,
            action: ScriptSpeakerAction::On,
        }));

        // Frame 2: tank moved and still loops; dynamite cleared `loop_sound` -> StopEntity(21).
        let snap2 = Snapshot {
            server_time: 1050,
            message_num: 2,
            valid: true,
            player_state: PlayerState {
                client_num: 1,
                command_time: 1050,
                ..PlayerState::default()
            },
            entities: vec![
                make_ent(20, 4, 18, Vec3::new(140.0, 0.0, 0.0)),
                make_ent(21, 3, 0, Vec3::new(200.0, 50.0, 10.0)),
            ],
            ..Snapshot::default()
        };
        rt.on_snapshot(snap2).expect("snap2");
        let out2 = rt
            .tick_frame(
                &clipmap,
                CGameFrameInput {
                    cg_time_ms: 1050,
                    ..CGameFrameInput::default()
                },
            )
            .expect("frame 2");
        assert!(out2.audio.contains(&CGameAudioEvent::Looping {
            entity_num: 20,
            sound_path: "sound/vehicles/tank/tank_move.wav".to_owned(),
            origin: Vec3::new(140.0, 0.0, 0.0),
            volume: 1.0,
            range: 1250.0,
        }));
        assert!(
            out2.audio
                .contains(&CGameAudioEvent::StopEntity { entity_num: 21 })
        );

        // Frame 3: tank leaves snapshot / PVS -> StopEntity(20).
        let snap3 = Snapshot {
            server_time: 1100,
            message_num: 3,
            valid: true,
            player_state: PlayerState {
                client_num: 1,
                command_time: 1100,
                ..PlayerState::default()
            },
            entities: Vec::new(),
            ..Snapshot::default()
        };
        rt.on_snapshot(snap3).expect("snap3");
        let out3 = rt
            .tick_frame(
                &clipmap,
                CGameFrameInput {
                    cg_time_ms: 1100,
                    ..CGameFrameInput::default()
                },
            )
            .expect("frame 3");
        assert!(
            out3.audio
                .contains(&CGameAudioEvent::StopEntity { entity_num: 20 })
        );
    }

    /// #273: frames of a playerstate with `event` as its newest predictable event (`seq`).
    fn frame_with_event(
        rt: &mut CGameRuntime,
        seq: i32,
        event: EntityEvent,
        tweak: impl Fn(&mut PlayerState),
    ) -> CGameOutput {
        let mut ps = PlayerState {
            client_num: 0,
            command_time: 1000 + seq * 50,
            weapon: WeaponId::Mp40.as_i32(),
            event_sequence: seq,
            ..PlayerState::default()
        };
        ps.stats[0] = 100;
        let id = WeaponId::Mp40.as_i32() as usize;
        ps.weapons[id / 32] |= 1 << (id % 32);
        ps.ammo[id] = 30;
        ps.ammoclip[id] = 30;
        if seq > 0 {
            ps.events[((seq - 1) & 3) as usize] = event.as_raw();
        }
        tweak(&mut ps);
        rt.on_snapshot(Snapshot {
            server_time: 1000 + seq * 50,
            message_num: seq + 1,
            valid: true,
            player_state: ps,
            ..Snapshot::default()
        })
        .unwrap();
        rt.tick_frame(
            &ClipMap::empty(),
            CGameFrameInput {
                cg_time_ms: 1000 + seq * 50,
                dt_sec: 0.016,
                ..CGameFrameInput::default()
            },
        )
        .unwrap()
    }

    fn viewmodel_update(out: &CGameOutput) -> (WeaponId, Vec3, Vec3) {
        out.render
            .iter()
            .find_map(|r| match r {
                CGameRenderEvent::ViewModelUpdate {
                    weapon,
                    offset,
                    angles_deg,
                    ..
                } => Some((*weapon, *offset, *angles_deg)),
                _ => None,
            })
            .expect("first-person viewmodel")
    }

    /// #273 / #391: weapon fire kicks the first-person weapon, and becoming unarmed emits
    /// `WeaponId::None` cleanly before switching to another weapon.
    #[test]
    fn local_fire_event_and_unarmed_transitions_drive_the_viewmodel() {
        let mut rt = CGameRuntime::default();
        for seq in 0..3 {
            frame_with_event(&mut rt, seq, EntityEvent::None, |_| {});
        }
        let (weapon, offset, angles) =
            viewmodel_update(&frame_with_event(&mut rt, 3, EntityEvent::None, |_| {}));
        assert_eq!(weapon, WeaponId::Mp40);
        let (_, fired_offset, fired_angles) = viewmodel_update(&frame_with_event(
            &mut rt,
            4,
            EntityEvent::FireWeapon,
            |_| {},
        ));
        assert!(
            fired_offset != offset || fired_angles != angles,
            "recoil: {fired_offset:?} {fired_angles:?}"
        );

        // Becoming unarmed clears the emitted weapon instead of retaining MP40.
        let (unarmed_weapon, unarmed_offset, unarmed_angles) =
            viewmodel_update(&frame_with_event(&mut rt, 5, EntityEvent::None, |ps| {
                ps.weapon = WeaponId::None.as_i32();
            }));
        assert_eq!(unarmed_weapon, WeaponId::None);
        assert_eq!(unarmed_offset, Vec3::ZERO);
        assert_eq!(unarmed_angles, Vec3::ZERO);

        // Switching to a different weapon emits the new weapon.
        let (next_weapon, _, _) =
            viewmodel_update(&frame_with_event(&mut rt, 6, EntityEvent::None, |ps| {
                ps.weapon = WeaponId::Luger.as_i32();
            }));
        assert_eq!(next_weapon, WeaponId::Luger);
    }

    /// #273: limbo without anyone to follow (`PM_SPECTATOR`) keeps the third-person death
    /// camera but draws no local body (`BG_PlayerStateToEntityState` makes it `ET_INVISIBLE`);
    /// a dead (not yet limbo) player still shows the body.
    #[test]
    fn limbo_spectator_draws_no_local_body() {
        use crate::predict::physics_pm_type_to_net;

        let local_body = |out: &CGameOutput| {
            out.render.iter().any(|r| {
                matches!(
                    r,
                    CGameRenderEvent::EntitySync {
                        entity_num: 0,
                        e_type: ET_PLAYER,
                        ..
                    }
                )
            })
        };
        let mut rt = CGameRuntime::default();
        let dead = |ps: &mut PlayerState| {
            ps.stats[0] = 0;
            ps.pm_type = physics_pm_type_to_net(PmType::Dead);
        };
        frame_with_event(&mut rt, 0, EntityEvent::None, dead);
        assert!(local_body(&frame_with_event(
            &mut rt,
            0,
            EntityEvent::None,
            dead
        )));

        let limbo = |ps: &mut PlayerState| {
            ps.stats[0] = 0;
            ps.pm_type = physics_pm_type_to_net(PmType::Spectator);
            ps.pm_flags = PmFlags::LIMBO.bits() as i32;
        };
        let out = frame_with_event(&mut rt, 0, EntityEvent::None, limbo);
        let snap_ps = rt.prediction.predicted_player_state().clone();
        assert!(rt.view.rendering_third_person(&snap_ps));
        assert!(!local_body(&out));
    }

    #[test]
    fn cg_autoswitch_respects_all_modes_on_weapon_and_ammo_pickups() {
        let clipmap = ClipMap::empty();
        let make_ps = |weapons: &[WeaponId], active: WeaponId, ev_seq: i32, item_idx: i32| {
            let mut ps = PlayerState {
                client_num: 0,
                command_time: 1000 + ev_seq * 50,
                weapon: active.as_i32(),
                event_sequence: ev_seq,
                ..PlayerState::default()
            };
            ps.stats[0] = 100;
            for &w in weapons {
                let id = w.as_i32() as usize;
                ps.weapons[id / 32] |= 1 << (id % 32);
                ps.ammo[id] = 30;
                ps.ammoclip[id] = 30;
            }
            if ev_seq > 0 {
                let slot = ((ev_seq - 1) & 3) as usize;
                ps.events[slot] = EntityEvent::ItemPickup.as_raw();
                ps.event_parms[slot] = item_idx;
            }
            ps
        };

        let run_pickup = |mode: i32,
                          initial_weaps: &[WeaponId],
                          current: WeaponId,
                          after_weaps: &[WeaponId],
                          item_idx: i32|
         -> u8 {
            let mut rt = CGameRuntime::default();
            rt.update_cvars(&|name| (name == "cg_autoswitch").then(|| mode.to_string()));
            assert_eq!(rt.auto_switch, mode);

            // Frame 1: initial loadout, no pickup event.
            rt.on_snapshot(Snapshot {
                server_time: 1000,
                message_num: 1,
                valid: true,
                player_state: make_ps(initial_weaps, current, 0, 0),
                ..Snapshot::default()
            })
            .unwrap();
            rt.tick_frame(
                &clipmap,
                CGameFrameInput {
                    cg_time_ms: 1000,
                    ..CGameFrameInput::default()
                },
            )
            .unwrap();

            // Frame 2: player picks up `item_idx`.
            rt.on_snapshot(Snapshot {
                server_time: 1050,
                message_num: 2,
                valid: true,
                player_state: make_ps(after_weaps, current, 1, item_idx),
                ..Snapshot::default()
            })
            .unwrap();
            rt.tick_frame(
                &clipmap,
                CGameFrameInput {
                    cg_time_ms: 1050,
                    ..CGameFrameInput::default()
                },
            )
            .unwrap();
            rt.user_cmd_value().weapon
        };

        let mp40_item = crate::items::item_by_classname("weapon_mp40").unwrap().0 as i32;
        let luger_item = crate::items::item_by_classname("weapon_luger").unwrap().0 as i32;
        let ammo_9mm_item = crate::items::item_by_classname("ammo_9mm").unwrap().0 as i32;

        // Mode 0 (Off): never switches even when picking up a new better weapon (MP40 over Luger).
        assert_eq!(
            run_pickup(
                0,
                &[WeaponId::Luger],
                WeaponId::Luger,
                &[WeaponId::Luger, WeaponId::Mp40],
                mp40_item
            ),
            WeaponId::Luger.as_i32() as u8
        );

        // Mode 1 (Always): switches even to an already-owned weaker weapon (Luger over MP40).
        assert_eq!(
            run_pickup(
                1,
                &[WeaponId::Luger, WeaponId::Mp40],
                WeaponId::Mp40,
                &[WeaponId::Luger, WeaponId::Mp40],
                luger_item
            ),
            WeaponId::Luger.as_i32() as u8
        );

        // Mode 1 (Always): ammo pickups (`IT_AMMO`) must never trigger weapon switches (#408).
        assert_eq!(
            run_pickup(
                1,
                &[WeaponId::Knife, WeaponId::Luger],
                WeaponId::Knife,
                &[WeaponId::Knife, WeaponId::Luger],
                ammo_9mm_item
            ),
            WeaponId::Knife.as_i32() as u8
        );

        // Mode 0 (Off): swapping the currently held weapon via `+activate` (`selectedWeaponDropped`)
        // still updates `weapon_select` to the newly picked weapon (#408).
        let thompson_item = crate::items::item_by_classname("weapon_thompson")
            .unwrap()
            .0 as i32;
        assert_eq!(
            run_pickup(
                0,
                &[WeaponId::Luger, WeaponId::Mp40],
                WeaponId::Mp40,
                &[WeaponId::Luger, WeaponId::Thompson],
                thompson_item
            ),
            WeaponId::Thompson.as_i32() as u8
        );

        // Mode 2 (If new): switches to newly acquired Luger over MP40, skips already-owned MP40.
        assert_eq!(
            run_pickup(
                2,
                &[WeaponId::Mp40],
                WeaponId::Mp40,
                &[WeaponId::Luger, WeaponId::Mp40],
                luger_item
            ),
            WeaponId::Luger.as_i32() as u8
        );
        assert_eq!(
            run_pickup(
                2,
                &[WeaponId::Luger, WeaponId::Mp40],
                WeaponId::Luger,
                &[WeaponId::Luger, WeaponId::Mp40],
                mp40_item
            ),
            WeaponId::Luger.as_i32() as u8
        );

        // Mode 3 (If better): switches to already-owned MP40 over Luger, skips weaker Luger.
        assert_eq!(
            run_pickup(
                3,
                &[WeaponId::Luger, WeaponId::Mp40],
                WeaponId::Luger,
                &[WeaponId::Luger, WeaponId::Mp40],
                mp40_item
            ),
            WeaponId::Mp40.as_i32() as u8
        );
        assert_eq!(
            run_pickup(
                3,
                &[WeaponId::Mp40],
                WeaponId::Mp40,
                &[WeaponId::Luger, WeaponId::Mp40],
                luger_item
            ),
            WeaponId::Mp40.as_i32() as u8
        );

        // Mode 4 (New or better): switches for either new (Luger) or better (MP40).
        assert_eq!(
            run_pickup(
                4,
                &[WeaponId::Mp40],
                WeaponId::Mp40,
                &[WeaponId::Luger, WeaponId::Mp40],
                luger_item
            ),
            WeaponId::Luger.as_i32() as u8
        );
        assert_eq!(
            run_pickup(
                4,
                &[WeaponId::Luger, WeaponId::Mp40],
                WeaponId::Luger,
                &[WeaponId::Luger, WeaponId::Mp40],
                mp40_item
            ),
            WeaponId::Mp40.as_i32() as u8
        );
    }

    #[test]
    fn prediction_inputs_follow_skills_charge_times_tag_connects_and_activate_lean() {
        use crate::objectives::{CS_CHARGETIMES, CS_TAGCONNECTS};

        let mut rt = CGameRuntime::default();
        rt.state
            .apply_configstring(CS_PLAYERS + 3, "n\\Medic\\t\\2\\c\\1\\s\\0123401");
        let mut ps = PlayerState {
            client_num: 3,
            ..PlayerState::default()
        };
        ps.persistant[PERS_TEAM] = 2;

        // Until `CS_CHARGETIMES` arrives the server-info / stock charge times apply.
        sync_prediction_inputs(&rt.state, &mut rt.prediction, &ps, &[]);
        let cfg = rt.prediction.pmove_config;
        assert_eq!(cfg.skills, [0, 1, 2, 3, 4, 0, 1]);
        assert_eq!(cfg.charge_times.soldier, 20_000);
        assert_eq!(rt.prediction.local_tag_parent, None);

        let times = concat!(
            "x0\\10000\\a0\\25000\\x1\\45000\\a1\\60000\\x2\\30000\\a2\\35000\\",
            "x3\\40000\\a3\\45000\\x4\\30000\\a4\\33000",
        );
        rt.state.apply_configstring(CS_CHARGETIMES, times);
        rt.state
            .apply_configstring(CS_TAGCONNECTS + 2, "3 120 tag_player");
        sync_prediction_inputs(&rt.state, &mut rt.prediction, &ps, &[]);
        let charge = rt.prediction.pmove_config.charge_times;
        assert_eq!(
            (charge.soldier, charge.medic, charge.engineer),
            (25_000, 60_000, 35_000)
        );
        assert_eq!((charge.fieldops, charge.covertops), (45_000, 33_000));
        assert_eq!(rt.prediction.local_tag_parent, Some(120));
        assert_eq!(
            rt.state.tag_names.get(&3).map(String::as_str),
            Some("tag_player")
        );

        // Axis uses the `x` keys; spectators keep the last playing team's times.
        ps.persistant[PERS_TEAM] = 1;
        sync_prediction_inputs(&rt.state, &mut rt.prediction, &ps, &[]);
        assert_eq!(rt.prediction.pmove_config.charge_times.soldier, 10_000);
        ps.persistant[PERS_TEAM] = 3;
        sync_prediction_inputs(&rt.state, &mut rt.prediction, &ps, &[]);
        assert_eq!(rt.prediction.pmove_config.charge_times.soldier, 10_000);

        // `cg_activateLean` reaches `pm->activateLean`.
        assert!(!rt.prediction.pmove_config.activate_lean);
        rt.update_cvars(&|name| (name == "cg_activateLean").then(|| "1".to_owned()));
        assert!(rt.prediction.pmove_config.activate_lean);
    }

    #[test]
    fn scripted_dlights_screen_fade_and_target_effect_run_and_reset() {
        use crate::objectives::{CS_DLIGHTS, CS_SCREENFADE, CS_TARGETEFFECT};

        let mut engine = RecordingEngineApi::default();
        let mut rt = CGameRuntime::default();
        rt.init(&mut engine).expect("init succeeds");
        let mut gs = Gamestate {
            client_num: 1,
            ..Gamestate::default()
        };
        gs.configstrings
            .insert(CS_SOUNDS + 2, "sound/world/alarm_01.wav".to_owned());
        gs.configstrings
            .insert(CS_DLIGHTS + 1, "70 az 0 2 0".to_owned());
        gs.configstrings
            .insert(CS_SCREENFADE, "1 2000 1000".to_owned());
        gs.configstrings
            .insert(CS_TARGETEFFECT, "stone/rubble".to_owned());
        rt.on_gamestate(&gs).expect("gamestate applied");
        assert_eq!(rt.state.target_effect, "stone/rubble");
        assert_eq!(rt.state.dlight_styles.len(), 1);

        let alarm = EntityState {
            number: 70,
            constant_light: 0x00ff_00ff,
            pos: Trajectory {
                tr_type: TrajectoryType::Stationary,
                tr_base: Vec3::new(64.0, 0.0, 96.0),
                ..Trajectory::default()
            },
            ..EntityState::default()
        };
        let mut snap = Snapshot {
            server_time: 2500,
            message_num: 1,
            valid: true,
            player_state: PlayerState {
                client_num: 1,
                command_time: 2500,
                ..PlayerState::default()
            },
            entities: vec![alarm],
            ..Snapshot::default()
        };
        snap.player_state.stats[0] = 100;
        rt.on_snapshot(snap).expect("snapshot accepted");
        let mut frame = |rt: &mut CGameRuntime, time| {
            rt.frame(
                &mut engine,
                CGameFrameInput {
                    cg_time_ms: time,
                    dt_sec: 0.1,
                    ..CGameFrameInput::default()
                },
            )
            .expect("frame ok")
        };
        let light = |out: &CGameOutput| {
            out.render.iter().find_map(|r| match r {
                CGameRenderEvent::ScriptedLight {
                    entity_num: 70,
                    origin,
                    color,
                    intensity,
                    ..
                } => Some((*origin, *color, *intensity)),
                _ => None,
            })
        };
        let fade = |out: &CGameOutput| {
            out.render.iter().find_map(|r| match r {
                CGameRenderEvent::ScreenFade { alpha } => Some(*alpha),
                _ => None,
            })
        };

        let out = frame(&mut rt, 2500);
        let (origin, color, intensity) = light(&out).expect("scripted dlight");
        assert_eq!(origin, Vec3::new(64.0, 0.0, 96.0));
        assert_eq!(color, [1.0, 0.0, 1.0]);
        assert!(intensity > 1.7, "starts on 'z': {intensity}");
        // The fade moves 100 ms / 1000 ms toward black each frame until it ends at 3000.
        assert!((fade(&out).expect("fade") - 0.1).abs() < 1e-4);
        let out = frame(&mut rt, 2550);
        assert!(
            light(&out).expect("light").2 < intensity,
            "the style animates"
        );
        assert!((fade(&out).expect("fade") - 0.2).abs() < 1e-4);
        assert_eq!(fade(&frame(&mut rt, 3001)), Some(1.0));

        // A map change (or disconnect) clears every scripted visual.
        rt.on_gamestate(&Gamestate::default()).expect("gamestate");
        assert_eq!(rt.screen_fade_alpha(), 0.0);
        assert!(rt.state.dlight_styles.is_empty());
        assert!(rt.state.target_effect.is_empty());
    }

    #[test]
    fn prediction_cvars_are_live_after_init() {
        let mut engine = RecordingEngineApi::default();
        let mut rt = CGameRuntime::default();
        rt.init(&mut engine).expect("init succeeds");
        assert!(!rt.prediction.pmove_config.pmove_fixed);

        let cvars = |name: &str| -> Option<String> {
            let v = match name {
                "pmove_fixed" => "1",
                "pmove_msec" => "50",
                "cg_errordecay" => "250",
                "cg_optimizePrediction" => "1",
                "cg_nopredict" => "1",
                "cg_showmiss" => "3",
                _ => return None,
            };
            Some(v.to_owned())
        };
        rt.update_cvars(&cvars);
        assert!(rt.prediction.pmove_config.pmove_fixed);
        assert_eq!(
            rt.prediction.pmove_config.pmove_msec, 33,
            "clamped to 8..=33"
        );
        assert_eq!(rt.prediction.error_decay_ms, 250);
        assert!(rt.prediction.config.optimize_prediction);
        assert!(rt.prediction.config.no_predict);
        assert_eq!(rt.prediction.config.show_miss, 3);

        // Unset cvars keep the current values.
        rt.update_cvars(&|_| None);
        assert!(rt.prediction.pmove_config.pmove_fixed);
        assert_eq!(rt.prediction.error_decay_ms, 250);
    }

    #[test]
    fn modinfo_physics_settings_do_not_leak_to_the_next_server() {
        use crate::objectives::CS_MODINFO;

        let mut rt = CGameRuntime::default();
        let mut legacy = Gamestate::default();
        legacy
            .configstrings
            .insert(CS_MODINFO, r"\fp\1\fpv\125\pd\1".to_owned());
        rt.on_gamestate(&legacy).expect("gamestate");
        let cfg = rt.prediction.pmove_config;
        assert!(cfg.fixed_physics);
        assert_eq!((cfg.fixed_physics_fps, cfg.pronedelay), (125, 1));

        // Vanilla 2.60b `etmain` has no `CS_MODINFO` at all.
        rt.on_gamestate(&Gamestate::default()).expect("gamestate");
        let cfg = rt.prediction.pmove_config;
        assert!(!cfg.fixed_physics);
        assert_eq!(cfg.pronedelay, 0);
    }

    #[test]
    fn map_splines_reach_interpolation_and_prediction() {
        let mut rt = CGameRuntime::default();
        let lump: [&[(&str, &str)]; 3] = [
            &[("classname", "worldspawn")],
            &[
                ("classname", "info_train_spline_main"),
                ("targetname", "a"),
                ("target", "b"),
                ("origin", "0 0 0"),
            ],
            &[
                ("classname", "info_train_spline_main"),
                ("targetname", "b"),
                ("origin", "0 256 0"),
            ],
        ];
        rt.load_map_splines(lump.iter().map(|e| e.iter().copied()));
        assert_eq!(rt.interpolator.splines().len(), 2);
        let shared = Arc::ptr_eq(rt.interpolator.splines(), &rt.prediction.splines);
        assert!(shared);
        // Prediction resets (map restart) keep the map's splines.
        rt.prediction.reset();
        assert_eq!(rt.prediction.splines.len(), 2);
    }

    #[test]
    fn objective_skin_and_character_configstrings_reach_cgame_state() {
        // #305 / #272: `CS_CUSTMOTD`, `CS_FILTERCAMS`, `CS_STRINGS`, `CS_SKINS`,
        // `CS_CHARACTERS` and the `ch` key are kept for the HUD and demo playback.
        let mut state = CGameState::new();
        state.apply_configstring(crate::objectives::CS_CUSTMOTD, "Welcome");
        state.apply_configstring(39, "1"); // CS_FILTERCAMS
        state.apply_configstring(CS_STRINGS + 2, "the Gold");
        state.apply_configstring(CS_SKINS + 3, "models/mapobjects/tanks/tank.skin");
        state.apply_configstring(CS_CHARACTERS + 1, "characters/temperate/axis/soldier.char");
        state.apply_configstring(crate::objectives::CS_PLAYERS + 4, r"\n\Hans\t\1\c\0\ch\1");
        assert_eq!(
            state.objective_cs.motd_lines().collect::<Vec<_>>(),
            ["Welcome"]
        );
        assert!(state.objective_cs.filter_cams);
        assert_eq!(
            state.cs_strings.get(&2).map(String::as_str),
            Some("the Gold")
        );
        assert_eq!(
            state.model_skins.get(&3).map(String::as_str),
            Some("models/mapobjects/tanks/tank.skin")
        );
        assert_eq!(state.players[&4].character, Some(1));
        assert!(state.characters.contains_key(&1));
        state.apply_configstring(CS_SKINS + 3, "");
        assert!(state.model_skins.is_empty());
    }

    #[test]
    fn auto_triggering_speakers_play_on_chan_item_with_a_random_wait() {
        // #293 `CG_Speaker`: `clientNum` != 0 auto-triggers `eventParm` every
        // `frame * 100 + clientNum * 100 * crandom()` ms.
        let mut rt = CGameRuntime::default();
        let mut gs = Gamestate {
            client_num: 1,
            ..Gamestate::default()
        };
        gs.configstrings
            .insert(CS_SOUNDS + 2, "sound/world/bird.wav".to_owned());
        rt.on_gamestate(&gs).expect("gamestate");
        let speaker = EntityState {
            number: 40,
            e_type: 7, // ET_SPEAKER
            client_num: 2,
            frame: 50,
            event_parm: 2 + crate::events::GAMESOUND_MAX,
            ..EntityState::default()
        };
        let clipmap = ClipMap::empty();
        let mut plays = Vec::new();
        for (i, t) in [1000, 1050, 7000].into_iter().enumerate() {
            rt.on_snapshot(Snapshot {
                server_time: t,
                message_num: i as i32 + 1,
                valid: true,
                entities: vec![speaker],
                ..Snapshot::default()
            })
            .expect("snap");
            let out = rt
                .tick_frame(
                    &clipmap,
                    CGameFrameInput {
                        cg_time_ms: t,
                        ..CGameFrameInput::default()
                    },
                )
                .expect("frame");
            plays.push(out.audio.iter().any(|a| {
                matches!(a, CGameAudioEvent::ChannelSound { channel: CHAN_ITEM, entity_num: 40, sound_path, .. }
                    if sound_path == "sound/world/bird.wav")
            }));
        }
        // Plays at once, waits 5000 +- 200 ms, then plays again.
        assert_eq!(plays, [true, false, true]);
    }

    #[test]
    fn free_look_disables_bypass_when_prone_deployed_or_in_limbo() {
        // #407: intermediate render frames must follow `predicted_ps.viewangles` whenever
        // `PM_UpdateViewAngles` clamps or skips look input.
        let base = PlayerState {
            weapon: WeaponId::Mp40.as_i32(),
            ..PlayerState::default()
        };
        assert!(allow_free_look(false, &base));
        assert!(!allow_free_look(true, &base));

        let mut limbo = base.clone();
        limbo.pm_flags = PmFlags::LIMBO.bits() as i32;
        assert!(!allow_free_look(false, &limbo));

        let mut prone = base.clone();
        prone.e_flags = EntityFlags::PRONE.bits() as i32;
        assert!(!allow_free_look(false, &prone));

        for set_weapon in [
            WeaponId::MortarSet,
            WeaponId::Mortar2Set,
            WeaponId::MobileMg42Set,
            WeaponId::MobileBrowningSet,
        ] {
            let mut deployed = base.clone();
            deployed.weapon = set_weapon.as_i32();
            assert!(
                !allow_free_look(false, &deployed),
                "{set_weapon:?} must disable free_look"
            );
        }
    }

    #[test]
    fn pickup_autoswitch_guards_reloads_scoped_riflenade_and_uses_bank_order() {
        // #408: `CG_ItemPickup` guards for reload, scoped, riflenade, and bank-ordered priority.
        fn make_ctx(ps: &PlayerState) -> WeaponSelectContext<'_> {
            WeaponSelectContext {
                ps,
                snap_ps: ps,
                time: 2_000,
                silenced_side_arm: 0,
                zoomed_binoc: false,
                water_level: 0,
                pronedelay: 0,
                crouch_eye_in_water: false,
            }
        }
        let mask_of = |weapons: &[WeaponId]| {
            let mut m = [0_i32; 2];
            for &w in weapons {
                let id = w.as_i32();
                m[(id >> 5) as usize] |= 1 << (id & 31);
            }
            m
        };

        let mp40_item = crate::items::item_by_classname("weapon_mp40").unwrap().1;
        let panzer_item = crate::items::item_by_classname("weapon_panzerfaust")
            .unwrap()
            .1;
        let kar98_item = crate::items::item_by_classname("weapon_kar98Rifle")
            .unwrap()
            .1;
        let garand_scope_item = crate::items::item_by_classname("weapon_garandRifleScope")
            .unwrap()
            .1;

        // 1. Reloading suppresses autoswitch even on mode 1.
        let mut reloading_ps = PlayerState {
            weapon: WeaponId::Luger.as_i32(),
            weaponstate: WEAPON_RELOADING,
            weapons: mask_of(&[WeaponId::Luger, WeaponId::Mp40]),
            ..PlayerState::default()
        };
        let mut sel = WeaponSelection {
            weapon_select: WeaponId::Luger.as_i32(),
            ..WeaponSelection::default()
        };
        handle_pickup_autoswitch(
            1,
            mask_of(&[WeaponId::Luger]),
            &mut sel,
            &make_ctx(&reloading_ps),
            EntityEvent::ItemPickup,
            Some(mp40_item),
        );
        assert_eq!(sel.weapon_select, WeaponId::Luger.as_i32());

        // 2. Scoped weapon pickup never autoswitches.
        reloading_ps.weaponstate = 0;
        reloading_ps.weapons = mask_of(&[WeaponId::Luger, WeaponId::GarandScope]);
        handle_pickup_autoswitch(
            1,
            mask_of(&[WeaponId::Luger]),
            &mut sel,
            &make_ctx(&reloading_ps),
            EntityEvent::ItemPickup,
            Some(garand_scope_item),
        );
        assert_eq!(sel.weapon_select, WeaponId::Luger.as_i32());

        // 3. Holding a rifle grenade (`WP_GPG40`) does not autoswitch to a picked rifle (`WP_KAR98`).
        let rn_ps = PlayerState {
            weapon: WeaponId::Gpg40.as_i32(),
            weapons: mask_of(&[WeaponId::Gpg40, WeaponId::Kar98]),
            ..PlayerState::default()
        };
        let mut rn_sel = WeaponSelection {
            weapon_select: WeaponId::Gpg40.as_i32(),
            ..WeaponSelection::default()
        };
        handle_pickup_autoswitch(
            1,
            mask_of(&[WeaponId::Gpg40]),
            &mut rn_sel,
            &make_ctx(&rn_ps),
            EntityEvent::ItemPickup,
            Some(kar98_item),
        );
        assert_eq!(rn_sel.weapon_select, WeaponId::Gpg40.as_i32());

        // 4. Mode 3 ("If better") compares weapon banks: MP40 and Panzerfaust share bank 2, so
        // picking up Panzerfaust while holding MP40 does NOT switch.
        let bank_ps = PlayerState {
            weapon: WeaponId::Mp40.as_i32(),
            weapons: mask_of(&[WeaponId::Mp40, WeaponId::Panzerfaust]),
            ..PlayerState::default()
        };
        let mut bank_sel = WeaponSelection {
            weapon_select: WeaponId::Mp40.as_i32(),
            ..WeaponSelection::default()
        };
        handle_pickup_autoswitch(
            3,
            mask_of(&[WeaponId::Mp40, WeaponId::Panzerfaust]),
            &mut bank_sel,
            &make_ctx(&bank_ps),
            EntityEvent::ItemPickup,
            Some(panzer_item),
        );
        assert_eq!(bank_sel.weapon_select, WeaponId::Mp40.as_i32());
    }

    #[test]
    fn weap_ready_firing_and_missile_loops_emit_and_transition() {
        // #386: held weapon `readySound` / `firingSound` (1P, followed, 3P), projectile
        // `missileSound` (flight & removal, rifle-grenade flytime gate), and coexisting entity
        // `loopSound` + `.weap` script loops.
        let mut rt = CGameRuntime::default();
        let mut gs = Gamestate {
            client_num: 1,
            ..Gamestate::default()
        };
        gs.configstrings
            .insert(CS_SOUNDS + 4, "sound/world/hum.wav".to_owned());
        rt.on_gamestate(&gs).expect("gamestate applied");
        rt.weapon_assets
            .load_weap_text(
                WeaponId::Flamethrower,
                r#"weaponDef { client {
                    readySound  "sound/weapons/flamethrower/flame_ready.wav"
                    firingSound "sound/weapons/flamethrower/flame_fire.wav"
                } }"#,
            )
            .expect("flamethrower script");
        rt.weapon_assets
            .load_weap_text(
                WeaponId::Panzerfaust,
                r#"weaponDef { client {
                    missileSound "sound/weapons/rocket/rocket_fly.wav"
                } }"#,
            )
            .expect("panzerfaust script");
        rt.weapon_assets
            .load_weap_text(
                WeaponId::Gpg40,
                r#"weaponDef { client {
                    missileSound "sound/weapons/grenade/riflenade_fly.wav"
                } }"#,
            )
            .expect("gpg40 script");

        let clipmap = ClipMap::empty();
        let rocket = EntityState {
            number: 50,
            e_type: ET_MISSILE,
            weapon: WeaponId::Panzerfaust.as_i32(),
            origin: Vec3::new(300.0, 0.0, 50.0),
            pos: Trajectory {
                tr_type: TrajectoryType::Linear,
                tr_base: Vec3::new(300.0, 0.0, 50.0),
                tr_time: 1000,
                ..Trajectory::default()
            },
            ..EntityState::default()
        };
        let early_rn = EntityState {
            number: 51,
            e_type: ET_MISSILE,
            weapon: WeaponId::Gpg40.as_i32(),
            origin: Vec3::new(400.0, 0.0, 50.0),
            pos: Trajectory {
                tr_type: TrajectoryType::Gravity,
                tr_base: Vec3::new(400.0, 0.0, 50.0),
                tr_time: 900, // flytime 100 ms <= 300 ms -> silent
                ..Trajectory::default()
            },
            ..EntityState::default()
        };
        let mut other_player = EntityState {
            number: 3,
            e_type: ET_PLAYER,
            weapon: WeaponId::Flamethrower.as_i32(),
            // `CS_SOUNDS + 4 + GAMESOUND_MAX (14)`; coexists with `.weap` `readySound`.
            loop_sound: 18,
            origin: Vec3::new(100.0, 20.0, 0.0),
            pos: Trajectory {
                tr_type: TrajectoryType::Stationary,
                tr_base: Vec3::new(100.0, 20.0, 0.0),
                ..Trajectory::default()
            },
            ..EntityState::default()
        };

        // Frame 1: local 1P idle (`readySound`), 3P player with coexisting `loopSound` +
        // `readySound`, airborne rocket (`missileSound`), early rifle grenade (silent).
        let snap1 = Snapshot {
            server_time: 1000,
            message_num: 1,
            valid: true,
            player_state: PlayerState {
                client_num: 1,
                command_time: 1000,
                weapon: WeaponId::Flamethrower.as_i32(),
                origin: Vec3::new(10.0, 0.0, 0.0),
                ..PlayerState::default()
            },
            entities: vec![rocket, early_rn, other_player],
            ..Snapshot::default()
        };
        rt.on_snapshot(snap1).expect("snap1");
        let out1 = rt
            .tick_frame(
                &clipmap,
                CGameFrameInput {
                    cg_time_ms: 1000,
                    ..CGameFrameInput::default()
                },
            )
            .expect("frame 1");
        fn loops(out: &CGameOutput, ent: i32) -> Vec<&str> {
            out.audio
                .iter()
                .filter_map(|a| match a {
                    CGameAudioEvent::Looping {
                        entity_num,
                        sound_path,
                        ..
                    } if *entity_num == ent => Some(sound_path.as_str()),
                    _ => None,
                })
                .collect()
        }
        assert_eq!(
            loops(&out1, 1),
            ["sound/weapons/flamethrower/flame_ready.wav"]
        );
        assert_eq!(
            loops(&out1, 3),
            [
                "sound/world/hum.wav",
                "sound/weapons/flamethrower/flame_ready.wav",
            ]
        );
        assert_eq!(loops(&out1, 50), ["sound/weapons/rocket/rocket_fly.wav"]);
        assert!(loops(&out1, 51).is_empty(), "rifle grenade waits 300 ms");

        // Frame 2: followed view (`PMF_FOLLOW`, client 2) transitions to `EF_FIRING`
        // (`firingSound`), rifle grenade passes 300 ms flytime, rocket removed -> `StopEntity(50)`.
        other_player.e_flags = EntityFlags::FIRING.bits() as i32;
        let snap2 = Snapshot {
            server_time: 1400,
            message_num: 2,
            valid: true,
            player_state: PlayerState {
                client_num: 2,
                command_time: 1400,
                pm_flags: PmFlags::FOLLOW.bits() as i32,
                weapon: WeaponId::Flamethrower.as_i32(),
                e_flags: EntityFlags::FIRING.bits() as i32,
                origin: Vec3::new(20.0, 0.0, 0.0),
                ..PlayerState::default()
            },
            entities: vec![early_rn, other_player],
            ..Snapshot::default()
        };
        rt.on_snapshot(snap2).expect("snap2");
        let out2 = rt
            .tick_frame(
                &clipmap,
                CGameFrameInput {
                    cg_time_ms: 1400,
                    ..CGameFrameInput::default()
                },
            )
            .expect("frame 2");
        assert_eq!(
            loops(&out2, 2),
            ["sound/weapons/flamethrower/flame_fire.wav"]
        );
        assert_eq!(
            loops(&out2, 3),
            [
                "sound/world/hum.wav",
                "sound/weapons/flamethrower/flame_fire.wav",
            ]
        );
        assert_eq!(
            loops(&out2, 51),
            ["sound/weapons/grenade/riflenade_fly.wav"]
        );
        assert!(
            out2.audio
                .contains(&CGameAudioEvent::StopEntity { entity_num: 50 }),
            "removed projectile must emit StopEntity"
        );
    }

    #[test]
    fn artillery_parm_skips_recoil_and_batched_switch_preserves_weapon() {
        // #387: nonzero `eventParm` on `EV_FIRE_WEAPON` (Field Ops artillery call) must not
        // kick the viewmodel or update `last_fired_weapon`; a batched `[FireWeapon, ChangeWeapon]`
        // must record the pre-switch weapon in `last_fired_weapon` and `out.shots`.
        let mut rt = CGameRuntime::default();
        let gs = Gamestate {
            client_num: 1,
            ..Gamestate::default()
        };
        rt.on_gamestate(&gs).expect("gamestate applied");
        let clipmap = ClipMap::empty();

        // Prime snapshot on MP40.
        let mut ps = PlayerState {
            client_num: 1,
            command_time: 1000,
            weapon: WeaponId::Mp40.as_i32(),
            event_sequence: 1,
            ..PlayerState::default()
        };
        rt.on_snapshot(Snapshot {
            server_time: 1000,
            message_num: 1,
            valid: true,
            player_state: ps.clone(),
            ..Snapshot::default()
        })
        .expect("prime");
        let _ = rt
            .tick_frame(
                &clipmap,
                CGameFrameInput {
                    cg_time_ms: 1000,
                    ..CGameFrameInput::default()
                },
            )
            .expect("prime tick");

        // Artillery request (`eventParm = 1`): zero recoil, no `last_fired_weapon`, no shots.
        ps.command_time = 1050;
        ps.events[1 & 3] = EntityEvent::FireWeapon.as_raw();
        ps.event_parms[1 & 3] = 1;
        ps.event_sequence = 2;
        rt.on_snapshot(Snapshot {
            server_time: 1050,
            message_num: 2,
            valid: true,
            player_state: ps.clone(),
            ..Snapshot::default()
        })
        .expect("arty snap");
        let arty_out = rt
            .tick_frame(
                &clipmap,
                CGameFrameInput {
                    cg_time_ms: 1050,
                    ..CGameFrameInput::default()
                },
            )
            .expect("arty tick");
        assert!(arty_out.shots.is_empty());
        assert_eq!(rt.weapon_selection.last_fired_weapon, 0);
        assert_eq!(rt.viewmodel.recoil_angles.x, 0.0);

        // Batched `[FireWeapon, ChangeWeapon]` while `ps.weapon` has moved to Luger.
        ps.command_time = 1100;
        ps.weapon = WeaponId::Luger.as_i32();
        ps.events[2 & 3] = EntityEvent::FireWeapon.as_raw();
        ps.event_parms[2 & 3] = 0;
        ps.events[3 & 3] = EntityEvent::ChangeWeapon.as_raw();
        ps.event_parms[3 & 3] = 0;
        ps.event_sequence = 4;
        rt.on_snapshot(Snapshot {
            server_time: 1100,
            message_num: 3,
            valid: true,
            player_state: ps,
            ..Snapshot::default()
        })
        .expect("batched snap");
        let batched_out = rt
            .tick_frame(
                &clipmap,
                CGameFrameInput {
                    cg_time_ms: 1100,
                    ..CGameFrameInput::default()
                },
            )
            .expect("batched tick");
        assert_eq!(batched_out.shots.len(), 1);
        assert_eq!(batched_out.shots[0].weapon, WeaponId::Mp40);
        assert_eq!(
            rt.weapon_selection.last_fired_weapon,
            WeaponId::Mp40.as_i32()
        );
        assert!(rt.viewmodel.recoil_angles.x < 0.0);
    }

    #[test]
    fn satchel_charge_origin_tracks_viewed_client_locally_and_while_spectating() {
        // #394: `ET_MISSILE` `WP_SATCHEL` ownership is in `s1.client_num`, matched against
        // `snap.ps.client_num` so both local Covert Ops and spectators see the planted satchel.
        let mut rt = CGameRuntime::default();
        let clipmap = ClipMap::empty();
        let mut ps = PlayerState {
            client_num: 4,
            weapon: WeaponId::SatchelDet.as_i32(),
            pm_flags: PmFlags::FOLLOW.bits() as i32,
            ..PlayerState::default()
        };
        ps.persistant[PERS_TEAM] = Team::Allies as i16;
        ps.stats[STAT_HEALTH] = 100;

        let mut foreign_satchel = etgold_net::EntityState {
            number: 80,
            e_type: ET_MISSILE,
            weapon: WeaponId::Satchel.as_i32(),
            client_num: 9,
            other_entity_num: 4, // decoy: old code checked other_entity_num!
            ..etgold_net::EntityState::default()
        };
        foreign_satchel.pos.tr_base = Vec3::new(100.0, 200.0, 30.0);

        let mut followed_satchel = etgold_net::EntityState {
            number: 81,
            e_type: ET_MISSILE,
            weapon: WeaponId::Satchel.as_i32(),
            client_num: 4,
            ..etgold_net::EntityState::default()
        };
        followed_satchel.pos.tr_base = Vec3::new(500.0, -100.0, 16.0);

        rt.on_snapshot(Snapshot {
            server_time: 2000,
            message_num: 1,
            valid: true,
            player_state: ps.clone(),
            entities: vec![foreign_satchel, followed_satchel],
            ..Snapshot::default()
        })
        .expect("snap");
        rt.tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 2000,
                ..CGameFrameInput::default()
            },
        )
        .expect("tick");
        assert_eq!(
            rt.state.satchel_charge_origin,
            Some(Vec3::new(500.0, -100.0, 16.0))
        );

        // Once the satchel leaves the snapshot (detonated/defused), origin clears.
        rt.on_snapshot(Snapshot {
            server_time: 2050,
            message_num: 2,
            valid: true,
            player_state: ps,
            entities: vec![],
            ..Snapshot::default()
        })
        .expect("snap 2");
        rt.tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 2050,
                ..CGameFrameInput::default()
            },
        )
        .expect("tick 2");
        assert_eq!(rt.state.satchel_charge_origin, None);
    }

    #[test]
    fn player_revive_event_updates_cgame_state_last_revive_time() {
        // #395: `EV_PLAYER_REVIVE` propagates `last_revive_time_ms` into `CGameState`.
        let mut rt = CGameRuntime::default();
        let clipmap = ClipMap::empty();
        let mut ps = PlayerState {
            client_num: 2,
            weapon: WeaponId::MedicSyringe.as_i32(),
            ..PlayerState::default()
        };
        ps.persistant[PERS_TEAM] = Team::Axis as i16;
        ps.stats[STAT_HEALTH] = 100;

        let revive_ent = etgold_net::EntityState {
            number: 90,
            e_type: et_events_base(rt.events.profile()) + EntityEvent::PlayerRevive.as_raw(),
            client_num: 2,
            event_parm: 5,
            ..etgold_net::EntityState::default()
        };
        rt.on_snapshot(Snapshot {
            server_time: 3100,
            message_num: 1,
            valid: true,
            player_state: ps,
            entities: vec![revive_ent],
            ..Snapshot::default()
        })
        .expect("revive snap");
        rt.tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 3100,
                ..CGameFrameInput::default()
            },
        )
        .expect("revive tick");
        assert_eq!(rt.state.last_revive_time_ms, Some(3100));
    }

    #[test]
    fn local_tick_interp_tracks_mover_without_tick_beat_jitter() {
        let mut interp = LocalTickInterp::default();
        let mut ps = PlayerState {
            client_num: 1,
            command_time: 1000,
            origin: Vec3::new(100.0, 0.0, 24.0),
            ..PlayerState::default()
        };
        let p0 = interp.sample(&ps, 1000, 0.0, 8, Vec3::ZERO, None, 0.0);
        assert!((p0.x - 100.0).abs() < 1e-4);

        // Standing still on a vehicle moving at 100 u/s (0.1 u/ms) while rendering at 250 FPS
        // (4 ms steps) with 8 ms usercmd ticks: view must track the vehicle 1:1 with zero lag.
        for &(render_ms, sub_ms, cmd_ms, prev_x, curr_x) in &[
            (1004, 0.0, 1000, 100.0, 100.4),
            (1008, 0.0, 1008, 100.4, 100.8),
            (1012, 0.5, 1008, 100.8, 101.25),
            (1016, 0.5, 1016, 101.25, 101.65),
        ] {
            ps.command_time = cmd_ms;
            ps.origin.x = curr_x;
            let step = Some((
                (Vec3::new(prev_x, 0.0, 0.0), Vec3::ZERO),
                (Vec3::new(curr_x, 0.0, 0.0), Vec3::ZERO),
            ));
            let view = interp.sample(&ps, render_ms, sub_ms, 8, Vec3::ZERO, step, 0.0);
            assert!(
                (view.x - curr_x).abs() < 1e-4,
                "render={render_ms}+{sub_ms} cmd={cmd_ms}: view={} expected={curr_x}",
                view.x
            );
        }

        // Mounted tank gunner (`EF_MOUNTEDTANK`) bypasses 1-tick pmove lag even without a step.
        ps.e_flags = EntityFlags::MOUNTEDTANK.bits() as i32;
        ps.command_time = 1024;
        ps.origin.x = 105.0;
        let mounted_view = interp.sample(&ps, 1024, 0.0, 8, Vec3::ZERO, None, 0.0);
        assert!((mounted_view.x - 105.0).abs() < 1e-4, "{mounted_view:?}");
    }

    #[test]
    fn local_tick_interp_stair_and_uphill_steps_never_plunge_or_overshoot() {
        // 1-tick 16u stair step at 250 Hz render / 125 Hz tick: eye Z must stay continuous at
        // `alpha = 0` and glide monotonically upward over `STEP_TIME` (200 ms) while XY still
        // interpolates smoothly across the 8 ms tick.
        let mut interp = LocalTickInterp::default();
        let mut view = ViewState::default();
        let mut ps = PlayerState {
            client_num: 1,
            command_time: 1000,
            origin: Vec3::new(0.0, 0.0, 0.0),
            ..PlayerState::default()
        };
        let base = interp.sample(&ps, 1000, 0.0, 8, Vec3::ZERO, None, 0.0);
        assert!((base.z - 0.0).abs() < 1e-4);

        ps.command_time = 1008;
        ps.origin = Vec3::new(2.5, 0.0, 16.0);
        let (prev_origin, prev_cmd) = interp
            .pre_step_origin(&ps, Vec3::ZERO, None)
            .expect("cached origin");
        assert_eq!(prev_cmd, 1000);
        let dz = ps.origin.z - prev_origin.z;
        let absorbed = view.on_step(dz, 1008, 0.25, false);
        assert!((absorbed - 16.0).abs() < 1e-4);

        let v0 = interp.sample(&ps, 1008, 0.25, 8, Vec3::ZERO, None, absorbed);
        let eye0 = v0.z + view.step_and_land_offset_sub(1008, 0.25);
        assert!(
            eye0.abs() < 1e-4,
            "step start must stay continuous at 0.0, got {eye0}"
        );
        // Horizontal motion still sub-tick blends (`alpha = 0.25 / 8`).
        assert!(v0.x > 0.0 && v0.x < 0.2, "v0.x={}", v0.x);

        let v1 = interp.sample(&ps, 1012, 0.25, 8, Vec3::ZERO, None, 0.0);
        let eye1 = v1.z + view.step_and_land_offset_sub(1012, 0.25);
        assert!((eye1 - 0.32).abs() < 1e-3, "4 ms later eye1={eye1}");

        // 2-tick catch-up frame (60 Hz render / 125 Hz tick): stepping up 16u over 16 ms must not
        // plunge or overshoot `curr_origin.z`.
        let mut interp = LocalTickInterp::default();
        let mut view = ViewState::default();
        let mut ps = PlayerState {
            client_num: 1,
            command_time: 1000,
            origin: Vec3::ZERO,
            ..PlayerState::default()
        };
        let _ = interp.sample(&ps, 1000, 0.0, 8, Vec3::ZERO, None, 0.0);
        ps.command_time = 1016;
        ps.origin = Vec3::new(5.0, 0.0, 16.0);
        let absorbed = view.on_step(16.0, 1016, 0.5, false);
        let v = interp.sample(&ps, 1016, 0.5, 8, Vec3::ZERO, None, absorbed);
        let eye = v.z + view.step_and_land_offset_sub(1016, 0.5);
        assert!(
            (v.z - 16.0).abs() < 1e-4 && eye.abs() < 1e-4,
            "2-tick step v.z={} eye={eye}",
            v.z
        );

        // Uphill `EV_STEP_4` seam with exact `dz = 2.2`: zero downward dip.
        let mut interp = LocalTickInterp::default();
        let mut view = ViewState::default();
        let mut ps = PlayerState {
            client_num: 1,
            command_time: 1000,
            origin: Vec3::new(0.0, 0.0, 10.0),
            ..PlayerState::default()
        };
        let _ = interp.sample(&ps, 1000, 0.0, 8, Vec3::ZERO, None, 0.0);
        ps.command_time = 1008;
        ps.origin = Vec3::new(2.5, 0.0, 12.2);
        let absorbed = view.on_step(2.2, 1008, 0.0, false);
        let v = interp.sample(&ps, 1008, 0.0, 8, Vec3::ZERO, None, absorbed);
        let eye = v.z + view.step_and_land_offset_sub(1008, 0.0);
        assert!(
            (eye - 10.0).abs() < 1e-4,
            "uphill 2.2u seam must stay at 10.0 without dipping, got {eye}"
        );
    }
}
