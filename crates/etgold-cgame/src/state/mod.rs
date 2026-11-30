//! Unified [`CGameState`] (scoreboard, fireteams, command map objectives, votes, class HUD state)
//! and [`CGameRuntime`] implementing [`CGameModule`](crate::engine_api::CGameModule) across
//! interpolation, prediction, weapons, events, and objectives.

use std::collections::{BTreeMap, VecDeque};

use serde::{Deserialize, Serialize};

use etgold_cvar::c_atoi;
use glam::Vec3;

use crate::classes::{ClassChargeConfig, PlayerClass, Team, primary_weapons_for};
use crate::engine_api::{CGameKillFeedEntry, CGameShaderRemap};
use crate::locations::MapLocations;
use crate::objectives::{
    ActiveVote, DlightStyle, FireteamInfo, MapEntityInfo, MatchInfo, ObjectiveConfigState,
    ObjectiveMarker, PlayerInfo, ScoreEntry, ScreenFade, SkillLevelTable, SpawnPointInfo,
    TeamInfoEntry, TeamRestrictions,
};
use crate::profile::GameProfile;
use crate::weapons::WeaponId;

mod reducers;
mod runtime;
#[cfg(test)]
mod tests;
mod tick;

pub use runtime::{CGameRuntime, UserCmdValue};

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
    pub config_name: String,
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
    /// `EV_PLAYER_REVIVE` with `ent.client_num == ctx.local_client_num`).
    #[serde(default)]
    pub last_revive_time_ms: Option<i32>,
}
