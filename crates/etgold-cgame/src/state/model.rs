use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::classes::{ClassChargeConfig, Team};
use crate::engine_api::{CGameKillFeedEntry, CGameShaderRemap};
use crate::events::game_sound;
use crate::events::game_sound_arc;
use crate::locations::MapLocations;
use crate::objectives::{
    ActiveVote, DlightStyle, FireteamInfo, MapEntityInfo, MatchInfo, ObjectiveConfigState,
    ObjectiveMarker, PlayerInfo, ScoreEntry, ScreenFade, SkillLevelTable, SpawnPointInfo,
    TeamInfoEntry, TeamRestrictions,
};
use crate::profile::GameProfile;
use crate::territory::{ActiveCaptureZoneHud, TerritoryHudState, is_territory_configstring};

/// Maximum retained entries in the rolling HUD kill feed.
pub const MAX_KILL_FEED_ENTRIES: usize = 8;

/// Pending `complaint` prompt / status (`cgs.complaintClient`, `cgs.complaintEndTime`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingComplaint {
    /// Offending client (`>= 0`) or negative status code.
    pub client_num: i32,
    /// Server time when the prompt / status expires.
    pub expires_at_ms: i32,
}

/// Limbo menu state mirrored from the server (`getspawnpt` / `setspawnpt`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimboState {
    /// Selected spawnpoint index (`0` = default auto-spawn, `1..=16` = specific spawn).
    pub selected_spawn_point: u8,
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
    /// Cached `Arc<str>` mirror of [`Self::models`] for zero-allocation per-frame `EntitySync`.
    #[serde(skip)]
    model_arcs: Vec<Option<Arc<str>>>,
    /// Networked sound table (`CS_SOUNDS`, index `0..255` -> VFS path).
    pub sounds: Vec<Option<String>>,
    /// Cached `Arc<str>` mirror of [`Self::sounds`] for zero-allocation per-frame audio events.
    #[serde(skip)]
    sound_arcs: Vec<Option<Arc<str>>>,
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
    /// ET:Legacy skill rating state (`CS_MODINFO` `R`/`M`, `sra`/`sr`, `imsr`).
    #[serde(default)]
    pub skill_rating: crate::skill_rating::SkillRatingState,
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
    /// `CS_SYSTEMINFO` `etgold_profile native`: an ETGold Native server, whose own game module
    /// speaks the internal (ET:Legacy) numbering whatever its `gamename` / `fs_game`.
    #[serde(default)]
    pub server_etgold_native: bool,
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
    /// (`cg.satchelCharge`, matched via `s1->weapon == WP_SATCHEL &&
    /// s1->clientNum == ps.clientNum`).
    #[serde(default)]
    pub satchel_charge_origin: Option<Vec3>,
    /// Server time (ms) when the viewed medic last revived a teammate (`cg.lastReviveTime`,
    /// `EV_PLAYER_REVIVE` with `ent.client_num == ctx.local_client_num`).
    #[serde(default)]
    pub last_revive_time_ms: Option<i32>,
    /// Decoded Territory / Frontline / Conquest HUD state (`943..960`).
    #[serde(skip)]
    pub territory: TerritoryHudState,
    /// Local player's active capture zone HUD bar, updated from player origin/time.
    #[serde(default)]
    pub active_capture_zone: Option<ActiveCaptureZoneHud>,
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

    /// Look up a cached `Arc<str>` `CS_MODELS` path by model index in O(1) without allocating.
    #[must_use]
    pub fn model_path_arc(&self, index: usize) -> Option<Arc<str>> {
        let expected = self.models.get(index).and_then(Option::as_deref)?;
        if let Some(cached) = self.model_arcs.get(index).and_then(Option::as_ref)
            && cached.as_ref() == expected
        {
            return Some(Arc::clone(cached));
        }
        Some(Arc::from(expected))
    }

    /// Store or clear a `CS_MODELS` entry.
    pub fn set_model_path(&mut self, index: usize, path: Option<String>) {
        let arc = path.as_deref().map(Arc::from);
        set_dense_slot(&mut self.models, index, path);
        set_dense_slot(&mut self.model_arcs, index, arc);
    }

    /// Store or clear a `CS_SOUNDS` entry.
    pub fn set_sound_path(&mut self, index: usize, path: Option<String>) {
        let arc = path.as_deref().map(Arc::from);
        set_dense_slot(&mut self.sounds, index, path);
        set_dense_slot(&mut self.sound_arcs, index, arc);
    }

    /// `CG_GetGameSound(index)` for this server's dialect ([`game_sound`]): ET:Legacy sound
    /// indices count the `GAMESOUND_MAX` cached sounds first.
    #[must_use]
    pub fn game_sound(&self, index: i32) -> Option<&str> {
        game_sound(&self.sounds, self.game_profile.is_legacy(), index)
    }

    /// Zero-allocation [`Self::game_sound`] variant returning a cached `Arc<str>`.
    #[must_use]
    pub fn game_sound_arc(&self, index: i32) -> Option<Arc<str>> {
        game_sound_arc(
            &self.sounds,
            &self.sound_arcs,
            self.game_profile.is_legacy(),
            index,
        )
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

    /// Push new killfeed entries into the bounded rolling HUD history.
    pub fn record_kill_feed(&mut self, entries: &[CGameKillFeedEntry]) {
        for entry in entries {
            if self.kill_feed.len() >= MAX_KILL_FEED_ENTRIES {
                self.kill_feed.pop_front();
            }
            self.kill_feed.push_back(entry.clone());
        }
    }

    /// Apply a reserved territory configstring (`943..960`) to [`Self::territory`] using
    /// [`Self::server_time_ms`]. Returns `true` if `index` was handled as a territory slot.
    pub fn apply_territory_configstring(&mut self, index: u16, value: &str) -> bool {
        if !is_territory_configstring(index) {
            return false;
        }
        self.sync_territory_local_team();
        self.territory
            .apply_configstring(index, value, self.server_time_ms)
    }

    /// Synchronize [`TerritoryHudState`]'s local team from [`Self::local_player`] so capture vs
    /// loss announcements reflect the local player's side.
    pub fn sync_territory_local_team(&mut self) {
        if let Some(local) = self.players.get(&self.local_client_num) {
            self.territory.set_local_team(local.team);
        }
    }

    /// Refresh [`Self::active_capture_zone`] and local team affiliation from the local player's
    /// current world-space Z-up `player_origin`, `team`, and `client_time_ms`.
    pub fn update_territory_hud(
        &mut self,
        player_origin: Vec3,
        team: Team,
        client_time_ms: i32,
    ) -> Option<&ActiveCaptureZoneHud> {
        self.territory.set_local_team(team);
        self.active_capture_zone = self
            .territory
            .active_capture_zone(player_origin, client_time_ms);
        self.active_capture_zone.as_ref()
    }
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

/// Store or clear `table[index]`, growing the dense table only on insertion.
pub(super) fn set_dense_slot<T>(table: &mut Vec<Option<T>>, index: usize, value: Option<T>) {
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
