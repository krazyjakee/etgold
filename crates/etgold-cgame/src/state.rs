//! Unified `CGameState` (scoreboard, fireteams, command map objectives, votes, class HUD state)
//! and [`CGameRuntime`] implementing [`CGameModule`] across interpolation, prediction, weapons,
//! events, and objectives.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::Arc;

use etgold_cvar::{CmdArgs, atof, atoi};
use etgold_net::{
    Gamestate, PlayerState, SNAPFLAG_SERVERCOUNT, Snapshot, TrajectoryType, UserCmd,
    VehicleDefWireEntry, decode_vehicle_def_configstrings, is_vehicle_def_configstring,
};
use etgold_physics::weapon::{
    WEAPON_TYPE_RIFLE, WEAPON_TYPE_RIFLENADE, WEAPON_TYPE_SCOPED, WEAPON_TYPE_SET,
};
use etgold_physics::{
    ChargeTimes, ClipMap, CompositeWorld, DynamicEntityCollider, EntityFlags, PERS_TEAM,
    PW_ADRENALINE, PmFlags, PmType, PmoveConfig, STAT_HEALTH, VehicleDefError, VehicleDefId,
    VehicleDefRegistry, VehicleDefinition, canonical_vehicle_def_hash, weapon_has_type,
};
use glam::Vec3;
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use crate::bg_public::{
    EF_FAKEBMODEL, EF_TELEPORT_BIT, ET_CONSTRUCTIBLE, ET_FLAMEBARREL, ET_MISSILE, ET_MOVER,
    ET_OID_TRIGGER, ET_PLAYER, ET_RAMJET, ET_SPEAKER,
};
use crate::classes::{ClassChargeConfig, Team, adrenaline_fov_boost_deg};
use crate::engine_api::{
    CGameAudioEvent, CGameChatMessage, CGameError, CGameFrameInput, CGameHudAlert,
    CGameKillFeedEntry, CGameModule, CGameOutput, CGamePrompt, CGameRenderEvent, CGameShaderRemap,
    CGameVoiceChat, CGameXpGain, CHAN_ITEM, CHAN_WEAPON, ClientEngineApi, HudAlertChannel,
    PopupIcon, SOUND_RANGE_DEFAULT, VoiceChatMode,
};
use crate::events::{
    EntityEvent, EventContext, EventDispatcher, et_events_base, game_sound, game_sound_arc,
};
use crate::interp::{
    InterpolatedEntity, SOLID_BMODEL, SnapshotInterpolator, carry_point_with_mover,
};
use crate::items::{ItemDef, ItemType, item_by_index_for};
use crate::lightstyles::{DLIGHT_STYLE_RADIUS, LightStyles, ScreenFadeState};
use crate::locations::{LOC_TCHAT, MapLocations};
use crate::objectives::{
    ActiveVote, CS_CHARACTERS, CS_SHADERSTATE, CS_SKINS, CS_STRINGS, ConfigstringDecoder,
    DecodedConfigstring, DlightStyle, FireteamInfo, GT_WOLF_LMS, GameStateKind, MAX_CHARACTERS,
    MAX_CLIENTS_NATIVE, MAX_CS_SKINS, MAX_CSSTRINGS, MapEntityInfo, MatchInfo,
    ObjectiveConfigState, ObjectiveMarker, ObjectiveState, PlayerInfo, ScoreEntry, ScreenFade,
    SkillLevelTable, SpawnPointInfo, TeamInfoEntry, TeamRestrictions, VOTE_DURATION_MS,
    chat_localized, parse_map_entities, parse_shader_state, parse_team_chat, parse_team_info,
    parse_voice_chat, strip_localization_markers,
};
use crate::predict::{
    MoverPose, PredictionFrame, PredictionState, TriggerVolume, can_touch_triggers,
    net_pm_type_to_physics, trigger_volume_touched,
};
use crate::profile::{GameProfile, normalize_snapshot};
use crate::splines::SplinePaths;
use crate::territory::{
    ActiveCaptureZoneHud, TerritoryAnnouncementKind, TerritoryHudState, is_territory_configstring,
};
use crate::view::{ViewHeightEvent, ViewInput, ViewState};
use crate::weapons::{
    DEFAULT_NO_AMMO_SOUND, ViewModelState, WeaponAssetTable, WeaponId, WeaponSelectContext,
    WeaponSelection, mortar_crouch_eye_in_water, weap_file_path, weapon_bank_index,
};

mod autoswitch;
mod configstrings;
mod cvars;
mod frame;
mod local_tick;
mod loop_sounds;
mod server_commands;

use local_tick::LocalTickInterp;
pub use server_commands::{HQ_MESSAGES, unescape_unicode};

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

/// Result summary returned by [`CGameState::load_vehicle_defs_from_reader`] and
/// [`CGameRuntime::load_vehicle_defs`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VehicleDefLoadReport {
    /// Number of definitions loaded or verified from the wire directory.
    pub loaded: usize,
    /// Number of entries skipped due to missing files, parse/validation errors, or hash mismatch.
    pub skipped: usize,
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
    /// Decoded Territory / Frontline / Conquest HUD state (`943..960`, #53).
    #[serde(skip)]
    pub territory: TerritoryHudState,
    /// Local player's active capture zone HUD bar, updated from player origin/time (#53).
    #[serde(default)]
    pub active_capture_zone: Option<ActiveCaptureZoneHud>,
    /// Raw `CS_VEHICLE_DEFS_BASE..CS_VEHICLE_DEFS_END` configstring payloads by slot (#168).
    #[serde(skip)]
    pub vehicle_def_configstrings: BTreeMap<u16, String>,
    /// Decoded server vehicle definition directory entries sorted by ascending `id` (#168).
    #[serde(skip)]
    pub vehicle_def_wire_entries: Vec<VehicleDefWireEntry>,
    /// Active runtime vehicle definition registry (`0 = tank`, `1 = transport_truck`,
    /// `2+ = custom`).
    #[serde(skip)]
    pub vehicle_defs: Arc<VehicleDefRegistry>,
    /// Monotonic revision bumped whenever [`Self::vehicle_def_wire_entries`] or
    /// [`Self::vehicle_defs`] changes so the host/client can reload VFS TOMLs lazily (#168).
    #[serde(skip)]
    pub vehicle_defs_revision: u64,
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
    /// [`Self::server_time_ms`]. Returns `true` if `index` was handled as a territory slot (#53).
    pub fn apply_territory_configstring(&mut self, index: u16, value: &str) -> bool {
        if !is_territory_configstring(index) {
            return false;
        }
        self.sync_territory_local_team();
        self.territory
            .apply_configstring(index, value, self.server_time_ms)
    }

    /// Synchronize [`TerritoryHudState`]'s local team from [`Self::local_player`] so capture vs
    /// loss announcements reflect the local player's side (#53).
    pub fn sync_territory_local_team(&mut self) {
        if let Some(local) = self.players.get(&self.local_client_num) {
            self.territory.set_local_team(local.team);
        }
    }

    /// Refresh [`Self::active_capture_zone`] and local team affiliation from the local player's
    /// current world-space Z-up `player_origin`, `team`, and `client_time_ms` (#53).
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

            let Some(toml_str) = read(&entry.vfs_path) else {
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
    /// Reusable per-frame scratch buffer for tank hull entity numbers (`density & 4`).
    tank_hulls_scratch: Vec<i32>,
    /// Reusable per-frame cache of decoded `ET_VEHICLE` poses keyed by entity number so multi-crew
    /// vehicles decode `VehicleNetState` at most once per frame.
    frame_vehicle_moves_scratch: Vec<(
        i32,
        Option<(VehicleDefId, etgold_physics::VehicleMoveState)>,
    )>,
    /// Interned `Arc<str>` paths for viewmodels and looping/static sounds emitted every frame.
    frame_path_interner: HashSet<Arc<str>>,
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
    /// evaluated against the latest frame's collision world for `weapalt` mortar deployment.
    crouch_eye_in_water: bool,
    /// When `true`, a seated vehicle driver uses first-person gunner optic / cab view instead of
    /// third-person chase camera (toggled with `weapalt` / RMB; resets on disembark).
    pub vehicle_driver_first_person: bool,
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

    /// Load and validate all server-advertised `vehicles/<name>.vehicle.toml` definitions from the
    /// active VFS into [`CGameState::vehicle_defs`] (#168).
    pub fn load_vehicle_defs(
        &mut self,
        verify_hash: bool,
        read: impl Fn(&str) -> Option<String>,
    ) -> VehicleDefLoadReport {
        let report = self.state.load_vehicle_defs_from_reader(verify_hash, read);
        self.sync_vehicle_defs();
        report
    }

    /// Propagate [`CGameState::vehicle_defs`] into prediction and snapshot interpolation (#168).
    fn sync_vehicle_defs(&mut self) {
        self.prediction
            .set_vehicle_defs(Arc::clone(&self.state.vehicle_defs));
        self.interpolator
            .set_vehicle_defs(Arc::clone(&self.state.vehicle_defs));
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
            tank_hulls_scratch: Vec::new(),
            frame_vehicle_moves_scratch: Vec::new(),
            frame_path_interner: HashSet::new(),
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
            vehicle_driver_first_person: false,
        }
    }

    /// Pre-viewheight player origin fed into `ViewState::calc_view` on the latest frame.
    #[must_use]
    pub const fn latest_view_base_origin(&self) -> Vec3 {
        self.latest_view_base_origin
    }

    /// Replace the cached visible entities with a synthetic offline scene snapshot (#43).
    ///
    /// Used by `--scene` captures so live entity VFX and world bridge consumers can read the
    /// same `latest_entities()` slice as live server play.
    pub fn set_synthetic_entities(&mut self, entities: Vec<InterpolatedEntity>) {
        self.latest_entities = entities;
    }

    /// Clear any synthetic offline scene entities from `latest_entities()` (#43).
    pub fn clear_synthetic_entities(&mut self) {
        self.latest_entities.clear();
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
        // Native drivable vehicles (#58): when seated in a vehicle without personal weapons,
        // `weaponbank <N>` (keys `1`..`7`) switches directly to seat `N`, and `weapalt` (RMB)
        // toggles the driver's first-person gunner optic vs third-person chase view.
        if let Some(seated) = self.prediction.seated_vehicle() {
            let spec = &seated.spec;
            let seat_spec = spec.seats.get(usize::from(seated.seat_index));
            if name == "weapalt" && seated.role.is_driver() {
                self.vehicle_driver_first_person = !self.vehicle_driver_first_person;
                return Some(out);
            }
            if name == "weaponbank"
                && seat_spec.is_some_and(|s| !s.can_fire_personal_weapon)
                && let Ok(slot) = args.argv(1).parse::<usize>()
                && (1..=spec.seats.len()).contains(&slot)
            {
                out.console_commands.push(format!("seat {slot}"));
                return Some(out);
            }
        }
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
                sound_path: Arc::from(sound_path),
                origin: None,
                volume: 1.0,
                max_distance: SOUND_RANGE_DEFAULT,
            });
        }
        Some(out)
    }

    /// Forget the scripted light styles and screen fade (map change / disconnect).
    fn reset_scripted_visuals(&mut self) {
        self.light_styles.reset();
        self.light_styles_revision = None;
        self.screen_fade = ScreenFadeState::default();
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
        self.tank_hulls_scratch.clear();
        self.frame_vehicle_moves_scratch.clear();
        self.frame_path_interner.clear();
        self.speaker_next_ms.clear();
        self.tank_engine.clear();
        self.prev_weapons = [0; 2];
        self.state.kill_feed.clear();
        self.state.last_center_print = None;
        self.state.active_capture_zone = None;
        self.last_server_count = None;
        // `cg.lightstylesInited = qfalse`: restart the light styles.
        self.light_styles_revision = None;
    }

    /// Refresh [`CGameState::active_capture_zone`] from the predicted player origin/team and
    /// emit pending territory announcements into `out.alerts` (#53).
    pub fn update_territory_after_frame(&mut self, out: &mut CGameOutput) {
        if !self.state.territory.is_active() {
            self.state.active_capture_zone = None;
            return;
        }
        let ps = self.prediction.predicted_player_state();
        let team = self
            .state
            .players
            .get(&ps.client_num)
            .or_else(|| self.state.local_player())
            .map_or(Team::Spectator, |p| p.team);
        let time_ms = self.state.server_time_ms;
        self.state.update_territory_hud(ps.origin, team, time_ms);
        for ann in self.state.territory.drain_announcements() {
            let ann_team = match &ann.kind {
                TerritoryAnnouncementKind::RegionCaptured { by_team, .. } => Some(*by_team),
                TerritoryAnnouncementKind::RegionLost { to_team, .. } => Some(*to_team),
                TerritoryAnnouncementKind::RegionCutOff { team, .. }
                | TerritoryAnnouncementKind::RegionReconnected { team, .. } => Some(*team),
                TerritoryAnnouncementKind::MatchWon { winner } => Some(*winner),
            };
            out.alerts.push(CGameHudAlert {
                channel: HudAlertChannel::CenterPrint,
                message: ann.text,
                team: ann_team,
                duration_ms: 4000,
                icon: None,
            });
        }
    }
}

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
        self.tank_hulls_scratch.clear();
        self.frame_vehicle_moves_scratch.clear();
        self.frame_path_interner.clear();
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
        self.state.sync_territory_local_team();
        for (&idx, val) in &gamestate.configstrings {
            if is_territory_configstring(idx) {
                self.state.apply_territory_configstring(idx, val);
            }
        }
        self.interpolator.reset();
        self.prediction.reset();
        self.events.reset();
        // A map change can switch mod: re-detect the game module on every gamestate.
        self.sync_game_profile();
        self.sync_vehicle_defs();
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
        self.tank_hulls_scratch.clear();
        self.frame_vehicle_moves_scratch.clear();
        self.frame_path_interner.clear();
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
        if is_territory_configstring(index) {
            self.state.apply_territory_configstring(index, value);
        } else if index >= crate::objectives::CS_PLAYERS {
            self.state.sync_territory_local_team();
        }
        self.sync_game_profile();
        if etgold_net::is_vehicle_def_configstring(index) {
            self.sync_vehicle_defs();
        }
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
                    Some(idx) if is_territory_configstring(idx) => {
                        self.state
                            .apply_territory_configstring(idx, &args.args_from(2));
                    }
                    Some(idx) if idx >= crate::objectives::CS_PLAYERS => {
                        self.state.sync_territory_local_team();
                    }
                    _ => {}
                }
            }
        }
        Ok(out)
    }

    fn on_snapshot(&mut self, mut snapshot: Arc<Snapshot>) -> Result<(), CGameError> {
        if !snapshot.valid {
            return Err(CGameError::InvalidSnapshot(
                "attempted to ingest invalid snapshot".to_owned(),
            ));
        }
        // Everything downstream works in ET:Legacy numbering and stats layout.
        // Only copy-on-write via `Arc::make_mut` when normalizing vanilla `etmain` snapshots;
        // ET:Legacy / Native profiles share the decoded `Arc<Snapshot>` directly (#129).
        if !self.state.game_profile.is_legacy() {
            normalize_snapshot(Arc::make_mut(&mut snapshot), self.state.game_profile);
        }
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
        let mut out = self.tick_frame(engine.clipmap(), input)?;
        self.update_territory_after_frame(&mut out);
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

#[cfg(test)]
mod tests;

#[cfg(test)]
mod territory_tests {
    use super::*;
    use crate::objectives::CS_PLAYERS;
    use crate::territory::{
        CS_TERRITORY_CAPPOINTS_BASE, CS_TERRITORY_LINKS_BASE, CS_TERRITORY_META,
        CS_TERRITORY_REGIONS_BASE, REGION_FLAG_CONTESTED, REGION_FLAG_CUT_OFF,
        REGION_FLAG_HQ_ALLIES, REGION_FLAG_HQ_AXIS, TerritoryPreset,
    };

    #[test]
    fn gamestate_and_configstrings_populate_territory_overlay_capture_zone_and_announcements() {
        let mut runtime = CGameRuntime::default();
        let mut gs = Gamestate {
            client_num: 1,
            ..Gamestate::default()
        };
        gs.configstrings
            .insert(CS_PLAYERS + 1, r"\n\AlliedLead\t\2\c\0".to_owned());
        gs.configstrings.insert(
            CS_TERRITORY_META,
            "v=1;m=0;rc=3;lc=2;at=0;lt=0;as=10;ls=20;af=-1;w=0;wh=0:0".to_owned(),
        );
        let initial_regions = format!(
            "0,axis_hq,Axis Base,1,1,100,{REGION_FLAG_HQ_AXIS},-2000,0,64,512,512,1,0,1|\
             1,mid,Central Bridge,2,2,100,{REGION_FLAG_CONTESTED},0,0,64,512,512,0,1,1|\
             2,allies_hq,Allies Base,2,2,100,{REGION_FLAG_HQ_ALLIES},2000,0,64,512,512,0,1,1"
        );
        gs.configstrings
            .insert(CS_TERRITORY_REGIONS_BASE, initial_regions);
        gs.configstrings
            .insert(CS_TERRITORY_LINKS_BASE, "0-1,1-2".to_owned());
        gs.configstrings.insert(
            CS_TERRITORY_CAPPOINTS_BASE,
            "1,0,A,2,1,30,100,1000,0,0,64,256".to_owned(),
        );

        runtime.on_gamestate(&gs).expect("apply gamestate");
        assert!(runtime.state.territory.is_active());
        let overlay = runtime.state.territory.map_overlay();
        assert_eq!(overlay.mode, TerritoryPreset::Territory);
        assert_eq!(overlay.regions.len(), 3);
        assert_eq!(overlay.links.len(), 2);
        assert_eq!(overlay.capture_points.len(), 1);
        assert_eq!(overlay.axis_score, 10);
        assert_eq!(overlay.allies_score, 20);

        // Local player inside capture point A at t=3000ms (2s after stamp 1000ms @ +10%/s).
        let zone = runtime
            .state
            .update_territory_hud(Vec3::new(32.0, 0.0, 64.0), Team::Allies, 3000)
            .expect("local player inside capture zone")
            .clone();
        assert_eq!(zone.region_name, "Central Bridge");
        assert_eq!(zone.point_name, "A");
        assert_eq!(zone.progress_pct, 50);
        assert!(zone.contested);
        assert_eq!(runtime.state.active_capture_zone.as_ref(), Some(&zone));

        // Incremental `cs` server command flips Central Bridge to Axis and marks Allies HQ cut-off.
        runtime.state.server_time_ms = 5000;
        let flipped_regions = format!(
            "0,axis_hq,Axis Base,1,1,100,{REGION_FLAG_HQ_AXIS},-2000,0,64,512,512,1,0,1|\
             1,mid,Central Bridge,1,1,100,0,0,0,64,512,512,1,0,1|\
             2,allies_hq,Allies Base,2,2,100,{},2000,0,64,512,512,0,1,1",
            REGION_FLAG_HQ_ALLIES | REGION_FLAG_CUT_OFF
        );
        let cmd = format!("cs {CS_TERRITORY_REGIONS_BASE} \"{flipped_regions}\"");
        let _ = runtime
            .on_server_command(&cmd)
            .expect("apply cs territory update");

        let mut out = CGameOutput::new();
        runtime.update_territory_after_frame(&mut out);
        assert!(
            out.alerts
                .iter()
                .any(|a| a.message.contains("Central Bridge") && a.message.contains("lost")),
            "expected RegionLost alert for local Allied player, got {:?}",
            out.alerts
        );
        assert!(
            out.alerts
                .iter()
                .any(|a| a.message.contains("Allies Base") && a.message.contains("cut off")),
            "expected RegionCutOff alert, got {:?}",
            out.alerts
        );

        // Reset clears territory state and active capture zone cleanly.
        runtime.state.reset();
        assert!(!runtime.state.territory.is_active());
        assert!(runtime.state.active_capture_zone.is_none());
    }
}
