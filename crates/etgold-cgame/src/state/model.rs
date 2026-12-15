use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use etgold_net::{VehicleDefWireEntry, decode_vehicle_def_configstrings};
use etgold_physics::{
    VehicleDefError, VehicleDefId, VehicleDefRegistry, VehicleDefinition,
    canonical_vehicle_def_hash,
};
use glam::Vec3;
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::classes::{ClassChargeConfig, Team};
use crate::engine_api::{CGameKillFeedEntry, CGameShaderRemap};
use crate::events::MeansOfDeath;
use crate::events::game_sound;
use crate::events::game_sound_arc;
use crate::game_assets::{BuiltinAssets, GameAssetIndex};
use crate::locations::MapLocations;
use crate::objectives::{
    ActiveVote, DlightStyle, FireteamInfo, MapEntityInfo, MatchInfo, ObjectiveConfigState,
    ObjectiveMarker, PlayerInfo, ScoreEntry, ScreenFade, SkillLevelTable, SpawnPointInfo,
    TeamInfoEntry, TeamRestrictions,
};
use crate::profile::{GameDialect, GameProfile, WireLayout};
use crate::territory::{ActiveCaptureZoneHud, TerritoryHudState, is_territory_configstring};

/// Maximum retained entries in the rolling HUD kill feed.
pub const MAX_KILL_FEED_ENTRIES: usize = 8;

/// Most undrained entries [`CGameState::ignored_server_commands`] holds.
pub const MAX_IGNORED_SERVER_COMMANDS: usize = 64;

/// Pending `complaint` prompt / status (`cgs.complaintClient`, `cgs.complaintEndTime`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingComplaint {
    /// Offending client (`>= 0`) or negative status code.
    pub client_num: i32,
    /// Server time when the prompt / status expires.
    pub expires_at_ms: i32,
}

/// Limbo / spectator objective portal camera state from `portalcampos`
/// (`CG_ParsePortalPos`: `<objective> <px> <py> <pz> <ax> <ay> <az> <portalEnt>`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct PortalCameraState {
    /// Objective index associated with the camera (`-1` when none).
    pub objective: i32,
    /// Camera world origin (id Tech 3 Z-up).
    pub origin: Vec3,
    /// Camera view angles (pitch, yaw, roll in degrees).
    pub angles: Vec3,
    /// Linked portal entity number (`-1` when none).
    pub portal_ent: i32,
}

/// Limbo menu state mirrored from the server (`getspawnpt` / `setspawnpt`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimboState {
    /// Selected spawnpoint index (`0` = default auto-spawn, `1..=16` = specific spawn).
    pub selected_spawn_point: u8,
}

/// Result summary returned by [`CGameState::load_vehicle_defs_from_reader`] and
/// [`crate::CGameRuntime::load_vehicle_defs`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VehicleDefLoadReport {
    /// Number of definitions loaded or verified from the wire directory.
    pub loaded: usize,
    /// Number of entries skipped due to missing files, parse/validation errors, or hash mismatch.
    pub skipped: usize,
}

/// Mod-specific server flags decoded from `CS_SERVERINFO` / `CS_SYSTEMINFO` (`etpro`, `jaymod`,
/// `silent`, `nitmod`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModServerFlags {
    /// Mod version string (`mod_version` / `etpro_version`), if advertised.
    pub mod_version: Option<String>,
    /// ETPro `b_anticheat` (`> 0` indicates servers enforcing closed-source client checks).
    pub b_anticheat: bool,
    /// N!tmod `n_NxAC` (`> 0` indicates servers enforcing N!tmod's closed-source NxAC checks).
    #[serde(default)]
    pub n_nxac: i32,
    /// ETPro `b_fixedphysics` override (when explicitly set by the server).
    pub b_fixedphysics: Option<bool>,
    /// ETPro `b_fixedphysicsfps` (default `125`).
    pub b_fixedphysics_fps: Option<i32>,
    /// ETPro `b_sv_hitsounds` enabled on the server.
    pub b_sv_hitsounds: bool,
    /// `g_misc` double-jump flag (`0x0001` on Jaymod, `0x20` on silEnT / N!tmod) or No Quarter `CS_NOQUARTERINFO` `D`.
    pub double_jump: bool,
    /// Jaymod / silEnT / N!tmod `g_doubleJumpHeight` multiplier (default `1.4`).
    pub double_jump_height: f32,
    /// No Quarter `jp_insanity` bitmask (`CS_SERVERINFO`; bit `0x0100` enables Venom for Soldiers).
    #[serde(default)]
    pub nq_insanity: i32,
}

impl Default for ModServerFlags {
    fn default() -> Self {
        Self {
            mod_version: None,
            b_anticheat: false,
            n_nxac: 0,
            b_fixedphysics: None,
            b_fixedphysics_fps: None,
            b_sv_hitsounds: false,
            double_jump: false,
            double_jump_height: 1.4,
            nq_insanity: 0,
        }
    }
}

impl ModServerFlags {
    /// Name of the mod-bundled closed-source anti-cheat active on this server, if any
    /// (`ETPro b_anticheat` or `N!tmod NxAC`).
    #[must_use]
    pub const fn enforced_anticheat_label(&self) -> Option<&'static str> {
        if self.n_nxac > 0 {
            Some("N!tmod NxAC")
        } else if self.b_anticheat {
            Some("ETPro b_anticheat")
        } else {
            None
        }
    }
}

/// One candidate map in silEnT / N!tmod intermission map voting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MapVoteCandidate {
    /// 0-based map index used in `mapvote <index>` commands.
    pub index: usize,
    /// BSP map name (e.g. `"oasis"`).
    pub map_name: String,
    /// Human-readable display label (falls back to `map_name`).
    pub display_name: String,
    /// Current vote count for this candidate.
    pub votes: u32,
}

/// Active intermission map-voting state (`silent`, `nitmod`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MapVoteState {
    /// Whether an intermission map vote is currently open.
    pub active: bool,
    /// Available map candidates.
    pub candidates: Vec<MapVoteCandidate>,
    /// Local player's currently cast vote index, if any.
    pub local_vote: Option<usize>,
}

/// Complete client-side game state backing the HUD, Scoreboard, Command Map, and Limbo menu.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CGameState {
    /// Decoded once per update, shared by HUD, audio and render consumers.
    #[serde(skip)]
    pub scene: Option<etgold_net::scenario::Scene>,
    /// Inline model used as a public objective anchor.
    #[serde(skip)]
    pub scenario_anchor: Option<usize>,
    /// Map-owned rules. Reloaded from the mounted pack, never from a network path.
    #[serde(skip)]
    pub scenario: Option<std::sync::Arc<etgold_bsp::scenario::Definition>>,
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
    /// Revision of [`Self::game_profile`]'s wire numbering, from `CS_SERVERINFO`
    /// `mod_version` ([`WireLayout::for_version`]); the mod's reference release until the
    /// server says which version it runs.
    #[serde(default)]
    pub wire_layout: WireLayout,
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
    /// Raw `CS_VEHICLE_DEFS_BASE..CS_VEHICLE_DEFS_END` configstring payloads by slot.
    #[serde(skip)]
    pub vehicle_def_configstrings: BTreeMap<u16, String>,
    /// Decoded server vehicle definition directory entries sorted by ascending `id`.
    #[serde(skip)]
    pub vehicle_def_wire_entries: Vec<VehicleDefWireEntry>,
    /// Active runtime vehicle definition registry (`0 = tank`, `1 = transport_truck`,
    /// `2+ = custom`).
    #[serde(skip)]
    pub vehicle_defs: Arc<VehicleDefRegistry>,
    /// Monotonic revision bumped whenever [`Self::vehicle_def_wire_entries`] or
    /// [`Self::vehicle_defs`] changes so the host/client can reload VFS TOMLs lazily.
    #[serde(skip)]
    pub vehicle_defs_revision: u64,
    /// Mod-specific server flags decoded from `CS_SERVERINFO` (`etpro`, `jaymod`, `silent`,
    /// `nitmod`).
    #[serde(default)]
    pub mod_flags: ModServerFlags,
    /// Active intermission map-voting state for `silent` / `nitmod` servers.
    #[serde(default)]
    pub map_vote: MapVoteState,
    /// Latest objective portal camera from `portalcampos` (ET:Legacy / Jaymod).
    #[serde(default)]
    pub portal_camera: Option<PortalCameraState>,
    /// Live weapon accuracy counters from `rws <shots> <hits>` (ET:Legacy / Jaymod).
    #[serde(default)]
    pub weapon_stats_shots: i32,
    /// Live weapon hit counter from `rws <shots> <hits>`.
    #[serde(default)]
    pub weapon_stats_hits: i32,
    /// Prestige values parallel to [`Self::scores`] from ET:Legacy `pr`.
    #[serde(default)]
    pub prestige: Vec<i32>,
    /// Intermission prestige values by client slot from ET:Legacy `impr`.
    #[serde(default)]
    pub intermission_prestige: BTreeMap<i32, i32>,
    /// ETPro forced client cvar rules (`CS_ETPRO_FORCECVAR = 49`).
    #[serde(default)]
    pub etpro_force_cvars: String,
    /// ETPro per-class team limits (`CS_ETPRO_CLASSLIMITS = 54`).
    #[serde(default)]
    pub etpro_class_limits: String,
    /// Chunked base64 accumulators for Jaymod's `xmR`/`xpR`/`xcR`/`pmR`/`psR` text streams.
    #[serde(skip)]
    pub(crate) jaymod_text_buffers: [String; 5],
    /// Heads of server commands [`Self::apply_server_args`] had no handler for, until the owner
    /// drains them ([`crate::CGameRuntime`] moves them into its [`crate::CompatLog`]). Holds at
    /// most [`MAX_IGNORED_SERVER_COMMANDS`].
    #[serde(skip)]
    pub ignored_server_commands: Vec<String>,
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

    /// Wire index this server uses for internal (ET:Legacy) configstring `index`
    /// ([`GameDialect::configstring_to_wire`]), for reading the raw gamestate; `None` when the
    /// server's mod has no such string.
    #[must_use]
    pub const fn wire_configstring_index(&self, index: u16) -> Option<u16> {
        self.dialect().configstring_to_wire(index)
    }

    /// The sounds and models this server's game module numbers ahead of `CS_SOUNDS` /
    /// `CS_MODELS` ([`BuiltinAssets::for_dialect`]).
    #[must_use]
    pub fn builtin_assets(&self) -> &'static BuiltinAssets {
        BuiltinAssets::for_dialect(self.dialect())
    }

    /// `CG_GetGameModel(index)`: the model path of a networked game model index (`modelindex` /
    /// `modelindex2` of a non-brush entity) in O(1). No Quarter numbers its built-in models
    /// first (`G_ModelIndex` adds `GAMEMODEL_MAX`); other mods index `CS_MODELS` directly.
    #[must_use]
    pub fn model_path(&self, index: usize) -> Option<&str> {
        let assets = self.builtin_assets();
        match assets.model_index(i32::try_from(index).ok()?)? {
            GameAssetIndex::Builtin(slot) => assets.model(slot),
            GameAssetIndex::Configstring(slot) => self.models.get(slot).and_then(Option::as_deref),
        }
    }

    /// [`Self::model_path`] as a cached `Arc<str>`, in O(1) without allocating.
    #[must_use]
    pub fn model_path_arc(&self, index: usize) -> Option<Arc<str>> {
        let assets = self.builtin_assets();
        let index = match assets.model_index(i32::try_from(index).ok()?)? {
            GameAssetIndex::Builtin(slot) => return assets.model_arc(slot),
            GameAssetIndex::Configstring(slot) => slot,
        };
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

    /// The server's wire numbering: [`Self::game_profile`] at [`Self::wire_layout`].
    #[must_use]
    pub const fn dialect(&self) -> GameDialect {
        GameDialect::new(self.game_profile, self.wire_layout)
    }

    /// `CG_GetGameSound(index)` for this server's dialect ([`game_sound`]): ET:Legacy and No
    /// Quarter sound indices count their built-in sounds first.
    #[must_use]
    pub fn game_sound(&self, index: i32) -> Option<&str> {
        game_sound(&self.sounds, self.builtin_assets(), index)
    }

    /// Zero-allocation [`Self::game_sound`] variant returning a cached `Arc<str>`.
    #[must_use]
    pub fn game_sound_arc(&self, index: i32) -> Option<Arc<str>> {
        game_sound_arc(&self.sounds, &self.sound_arcs, self.builtin_assets(), index)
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

    /// Push new killfeed entries into the bounded rolling HUD history and update live per-player
    /// match kill/death totals (`EV_OBITUARY`).
    pub fn record_kill_feed(&mut self, entries: &[CGameKillFeedEntry]) {
        for entry in entries {
            if self.kill_feed.len() >= MAX_KILL_FEED_ENTRIES {
                self.kill_feed.pop_front();
            }
            self.kill_feed.push_back(entry.clone());

            if entry.means_of_death == MeansOfDeath::SwitchTeam {
                continue;
            }
            let victim_team = self.players.get(&entry.victim_client_num).map(|p| p.team);
            if let Some(victim) = self.players.get_mut(&entry.victim_client_num) {
                victim.deaths = victim.deaths.saturating_add(1);
            }
            if !entry.is_suicide
                && let Some(attacker_id) = entry.attacker_client_num
                && attacker_id != entry.victim_client_num
            {
                let attacker_team = self.players.get(&attacker_id).map(|p| p.team);
                let is_teamkill = matches!(
                    (attacker_team, victim_team),
                    (Some(Team::Axis), Some(Team::Axis)) | (Some(Team::Allies), Some(Team::Allies))
                );
                if !is_teamkill && let Some(attacker) = self.players.get_mut(&attacker_id) {
                    attacker.kills = attacker.kills.saturating_add(1);
                }
            }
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

    /// Re-decode [`Self::vehicle_def_wire_entries`] from [`Self::vehicle_def_configstrings`].
    ///
    /// Malformed or conflicting configstring payloads log a warning and leave the current registry
    /// intact (never panicking).
    pub fn rebuild_vehicle_def_wire_entries(&mut self) {
        let slots = self
            .vehicle_def_configstrings
            .iter()
            .map(|(&idx, val)| (idx, val.as_str()));
        match decode_vehicle_def_configstrings(slots) {
            Ok(entries) => {
                if entries != self.vehicle_def_wire_entries {
                    self.vehicle_def_wire_entries = entries;
                    self.vehicle_defs = Arc::clone(crate::vehicles::builtin_vehicle_registry());
                    self.vehicle_defs_revision = self.vehicle_defs_revision.wrapping_add(1);
                }
            }
            Err(err) => {
                warn!(%err, "ignoring malformed CS_VEHICLE_DEFS configstring payload");
            }
        }
    }

    /// Populate [`Self::vehicle_defs`] by reading every `.vehicle.toml` advertised in
    /// [`Self::vehicle_def_wire_entries`] through `read` (typically backed by the `sv_pure`-gated
    /// VFS).
    ///
    /// When `verify_hash` is `true` (or [`MatchInfo::sv_pure`] is set) and a wire entry carries a
    /// non-empty `content_hash`, the loaded TOML's [`canonical_vehicle_def_hash`] must match
    /// exactly; missing files, invalid TOMLs, name mismatches, and hash mismatches warn and are
    /// skipped cleanly without panicking. Built-in `tank` (`0`) and `transport_truck` (`1`) remain
    /// registered at all times.
    pub fn load_vehicle_defs_from_reader(
        &mut self,
        verify_hash: bool,
        read: impl Fn(&str) -> Option<String>,
    ) -> VehicleDefLoadReport {
        let mut registry = VehicleDefRegistry::with_builtins();
        let mut report = VehicleDefLoadReport::default();
        let check_hash = verify_hash || self.match_info.sv_pure;

        for entry in &self.vehicle_def_wire_entries {
            let def_id = VehicleDefId(entry.id);
            if def_id == VehicleDefId::TANK || def_id == VehicleDefId::TRANSPORT_TRUCK {
                if check_hash && !entry.content_hash.is_empty() {
                    let builtin_matches = registry
                        .content_hash(def_id)
                        .is_some_and(|h| format!("{h:016x}") == entry.content_hash);
                    if !builtin_matches && let Some(vfs_text) = read(&entry.vfs_path) {
                        let actual = format!("{:016x}", canonical_vehicle_def_hash(&vfs_text));
                        if actual != entry.content_hash {
                            warn!(
                                id = entry.id,
                                name = %entry.name,
                                path = %entry.vfs_path,
                                expected = %entry.content_hash,
                                actual = %actual,
                                "built-in vehicle def hash differs from server; keeping built-in"
                            );
                        }
                    }
                }
                report.loaded += 1;
                continue;
            }

            // Stock team vehicles (#172) are embedded rather than shipped in a pack.
            let Some(toml_str) = read(&entry.vfs_path).or_else(|| {
                etgold_physics::vehicle::definition::stock_team_vehicle_def_toml(&entry.vfs_path)
                    .map(str::to_owned)
            }) else {
                warn!(
                    id = entry.id,
                    name = %entry.name,
                    path = %entry.vfs_path,
                    "vehicle definition file missing from VFS; skipping"
                );
                report.skipped += 1;
                continue;
            };
            let actual_hash = canonical_vehicle_def_hash(&toml_str);
            let actual_hex = format!("{actual_hash:016x}");
            if check_hash && !entry.content_hash.is_empty() && actual_hex != entry.content_hash {
                warn!(
                    id = entry.id,
                    name = %entry.name,
                    path = %entry.vfs_path,
                    expected = %entry.content_hash,
                    actual = %actual_hex,
                    "vehicle definition content hash mismatch (sv_pure parity); skipping"
                );
                report.skipped += 1;
                continue;
            }
            let def = match VehicleDefinition::parse_toml(&toml_str) {
                Ok(def) => def,
                Err(err) => {
                    warn!(
                        id = entry.id,
                        name = %entry.name,
                        path = %entry.vfs_path,
                        %err,
                        "invalid vehicle definition TOML; skipping"
                    );
                    report.skipped += 1;
                    continue;
                }
            };
            if def.name != entry.name {
                warn!(
                    id = entry.id,
                    wire_name = %entry.name,
                    toml_name = %def.name,
                    path = %entry.vfs_path,
                    "vehicle definition name does not match wire directory entry; skipping"
                );
                report.skipped += 1;
                continue;
            }
            if let Err(err) = registry.register_with_id(def_id, def, actual_hash) {
                warn!(
                    id = entry.id,
                    name = %entry.name,
                    path = %entry.vfs_path,
                    %err,
                    "failed to register vehicle definition; skipping"
                );
                report.skipped += 1;
                continue;
            }
            report.loaded += 1;
        }

        self.vehicle_defs = Arc::new(registry);
        self.vehicle_defs_revision = self.vehicle_defs_revision.wrapping_add(1);
        report
    }

    /// Parse, optionally hash-verify, and register a single `.vehicle.toml` definition at `id`.
    ///
    /// # Errors
    /// Returns [`VehicleDefError`] if `expected_hash` mismatches, TOML parsing/validation fails,
    /// or `id`/name collides with an existing entry.
    pub fn register_vehicle_def_toml(
        &mut self,
        id: VehicleDefId,
        toml_str: &str,
        expected_hash: Option<&str>,
    ) -> Result<(), VehicleDefError> {
        let actual_hash = canonical_vehicle_def_hash(toml_str);
        if let Some(expected) = expected_hash
            && !expected.is_empty()
        {
            let actual_hex = format!("{actual_hash:016x}");
            if actual_hex != expected {
                return Err(VehicleDefError::Validation(format!(
                    "content hash mismatch for vehicle def {}: expected {expected}, \
                     got {actual_hex}",
                    id.0
                )));
            }
        }
        let def = VehicleDefinition::parse_toml(toml_str)?;
        let mut next = (*self.vehicle_defs).clone();
        next.register_with_id(id, def, actual_hash)?;
        self.vehicle_defs = Arc::new(next);
        self.vehicle_defs_revision = self.vehicle_defs_revision.wrapping_add(1);
        Ok(())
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
