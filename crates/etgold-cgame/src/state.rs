//! Unified `CGameState` (scoreboard, fireteams, command map objectives, votes, class HUD state)
//! and [`CGameRuntime`] implementing [`CGameModule`] across interpolation, prediction, weapons,
//! events, and objectives.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use etgold_cvar::CmdArgs;
use etgold_net::{Gamestate, Snapshot, UserCmd};
use etgold_physics::{
    CompositeColliderIndex, DynamicEntityCollider, PmFlags, PmoveConfig, VehicleDefId,
};
use glam::Vec3;
use tracing::debug;

use crate::classes::Team;
use crate::compat::{CompatLog, PredictionMissStats};
use crate::engine_api::{
    CGameAudioEvent, CGameError, CGameFrameInput, CGameHudAlert, CGameModule, CGameOutput,
    CHAN_WEAPON, ClientEngineApi, HudAlertChannel, SOUND_RANGE_DEFAULT,
};
use crate::events::EventDispatcher;
use crate::interp::{InterpolatedEntity, SnapshotInterpolator};
use crate::lightstyles::{LightStyles, ScreenFadeState};
use crate::objectives::GameStateKind;
use crate::predict::PredictionState;
use crate::profile::{GameDialect, GameProfile, normalize_snapshot};
use crate::splines::SplinePaths;
use crate::territory::{
    TerritoryAnnouncementKind, TerritoryCueClock, TerritoryVoice, is_territory_configstring,
};
use crate::view::ViewState;
use crate::weapons::{
    DEFAULT_NO_AMMO_SOUND, ViewModelState, WeaponAssetTable, WeaponId, WeaponSelectContext,
    WeaponSelection, weap_file_path, weap_file_paths_for,
};

mod autoswitch;
mod configstrings;
mod cvars;
mod frame;
mod local_tick;
mod loop_sounds;
mod model;
mod server_commands;

use local_tick::LocalTickInterp;
use loop_sounds::LoopingEntityTracker;
pub use model::{
    CGameState, LimboState, MAX_IGNORED_SERVER_COMMANDS, MAX_KILL_FEED_ENTRIES, MapVoteCandidate,
    MapVoteState, ModServerFlags, PendingComplaint, PortalCameraState, UserCmdValue,
    VehicleDefLoadReport,
};
pub use server_commands::{HQ_MESSAGES, unescape_unicode};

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
    /// `CG_UpdateFlamethrowerSounds`: previous frame's `(forward, blow_volume)` per firing entity
    /// so sweeping the flamethrower swells `flame_pilot.wav` (`cg_flamethrower.c:895-906`).
    flamethrower_blow: HashMap<i32, (Vec3, f32)>,
    /// Entities firing a flamethrower this frame (for pruning [`Self::flamethrower_blow`]).
    frame_flamethrower_firing: Vec<i32>,
    /// Reusable scratch buffer for per-entity flamethrower / burning loop sound emissions.
    frame_flame_loops: Vec<(&'static str, Vec3, f32)>,
    /// Entity indices that emitted `CGameAudioEvent::Looping` on the previous/current frame so
    /// entities whose `loop_sound` clears or that leave the snapshot emit `StopEntity` in `O(1)`.
    looping_entities: LoopingEntityTracker,
    /// Reusable per-frame scratch buffer for [`SnapshotInterpolator::build_dynamic_colliders_into`].
    dynamic_colliders_scratch: Vec<DynamicEntityCollider>,
    /// Pre-indexed spatial structure synced once per frame from [`Self::dynamic_colliders_scratch`].
    dynamic_collider_index: CompositeColliderIndex,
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
    /// Last authoritative `(client_num, persistant[PERS_HITS], persistant[PERS_HEADSHOTS])`
    /// observed for non-ET:Legacy hit-confirmation sounds & markers (`CG_CheckLocalSounds`).
    last_hit_state: Option<(i32, i16, i16)>,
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
    /// What the current connection's server sent that this client has no mapping or handler
    /// for ([`crate::compat`]). Survives gamestates and [`CGameModule::shutdown`] so it can be
    /// read after a disconnect; [`Self::reset_compat_log`] starts a new one.
    pub compat: CompatLog,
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
        let game = self.state.game_profile;
        for weapon in 56..64_i32 {
            for path in weap_file_paths_for(game, weapon) {
                let Some(text) = read(&path) else {
                    continue;
                };
                match self.weapon_assets.load_weap_text_raw(weapon, &text) {
                    Ok(()) => break,
                    Err(err) => {
                        debug!(%path, weapon, %err, "skipping unparsable mod weapon script");
                    }
                }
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
            flamethrower_blow: HashMap::new(),
            frame_flamethrower_firing: Vec::new(),
            frame_flame_loops: Vec::new(),
            looping_entities: LoopingEntityTracker::default(),
            dynamic_colliders_scratch: Vec::new(),
            dynamic_collider_index: CompositeColliderIndex::new(),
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
            last_hit_state: None,
            triggered_mines: Vec::new(),
            frame_triggered_mines: Vec::new(),
            local_tick_interp: LocalTickInterp::default(),
            latest_view_base_origin: Vec3::ZERO,
            crouch_eye_in_water: false,
            vehicle_driver_first_person: false,
            compat: CompatLog::default(),
        }
    }

    /// Plain-text report of everything this connection's server sent that the client dropped,
    /// plus prediction accuracy ([`CompatLog::render`]). `handled_elsewhere` lists server
    /// commands a layer above the cgame consumes.
    #[must_use]
    pub fn compat_report(&self, handled_elsewhere: &[&str]) -> String {
        self.compat
            .render(self.prediction.miss_stats, handled_elsewhere)
    }

    /// Start a fresh [`CompatLog`] (call when connecting to a server).
    pub fn reset_compat_log(&mut self) {
        self.compat = CompatLog::default();
        self.prediction.miss_stats = PredictionMissStats::default();
    }

    /// Move the finished level's prediction accuracy into [`Self::compat`] before
    /// [`PredictionState::reset`] clears it.
    fn collect_prediction_misses(&mut self) {
        let finished = std::mem::take(&mut self.prediction.miss_stats);
        self.compat.prediction.absorb(finished);
    }

    /// Pre-viewheight player origin fed into `ViewState::calc_view` on the latest frame.
    #[must_use]
    pub const fn latest_view_base_origin(&self) -> Vec3 {
        self.latest_view_base_origin
    }

    /// Replace the cached visible entities with a synthetic offline scene snapshot.
    ///
    /// Used by `--scene` captures so live entity VFX and world bridge consumers can read the
    /// same `latest_entities()` slice as live server play.
    pub fn set_synthetic_entities(&mut self, entities: Vec<InterpolatedEntity>) {
        self.latest_entities = entities;
    }

    /// Clear any synthetic offline scene entities from `latest_entities()`.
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

    /// Wire numbering of the connected server ([`CGameState::dialect`]): the game module and
    /// the revision its `mod_version` selects.
    #[must_use]
    pub const fn dialect(&self) -> GameDialect {
        self.state.dialect()
    }

    /// Hand [`CGameState::game_profile`] to prediction and weapon selection. The event dispatcher
    /// keeps decoding the internal numbering: [`normalize_snapshot`] converts a vanilla server's
    /// events.
    fn sync_game_profile(&mut self) {
        self.prediction.pmove_config.game = self.state.game_profile;
        self.prediction.pmove_config.layout = self.state.wire_layout;
        self.weapon_selection.game_profile = self.state.game_profile;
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
        // Native drivable vehicles: when seated in a vehicle without personal weapons,
        // `weaponbank <N>` (keys `1`..`7`) switches directly to seat `N`, and `weapalt` (RMB)
        // toggles the driver's optic only on vehicles with a switchable camera.
        if let Some(seated) = self.prediction.seated_vehicle() {
            let spec = &seated.spec;
            let seat_spec = spec.seats.get(usize::from(seated.seat_index));
            if name == "weapalt" && seated.role.is_driver() {
                if spec.can_toggle_driver_camera() {
                    self.vehicle_driver_first_person = !self.vehicle_driver_first_person;
                }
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
        self.flamethrower_blow.clear();
        self.frame_flamethrower_firing.clear();
        self.frame_flame_loops.clear();
        self.looping_entities.clear();
        self.triggered_mines.clear();
        self.frame_triggered_mines.clear();
        self.local_tick_interp.reset();
        self.latest_view_base_origin = Vec3::ZERO;
        self.crouch_eye_in_water = false;
        self.grenade_last_time = 0;
        self.last_hit_state = None;
        self.dynamic_colliders_scratch.clear();
        self.dynamic_collider_index.clear();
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
    /// emit pending territory announcements into `out.alerts`.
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
        // HQ voice lines this frame, deduplicated so a sector loss that also starts the enemy's
        // dominance countdown says "objective lost" once.
        let mut voices: Vec<TerritoryVoice> = Vec::new();
        for ann in self.state.territory.drain_announcements() {
            let ann_team = match &ann.kind {
                TerritoryAnnouncementKind::RegionCaptured { by_team, .. } => {
                    if *by_team == team {
                        voices.push(TerritoryVoice::ObjectiveCaptured);
                    }
                    Some(*by_team)
                }
                TerritoryAnnouncementKind::RegionLost { to_team, .. } => {
                    voices.push(TerritoryVoice::ObjectiveLost);
                    Some(*to_team)
                }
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

        // Match-deciding cues (dominance countdown, time limit, HQ under attack), pushed after
        // the capture banners so their centre-print wins this frame.
        let mi = &self.state.match_info;
        let time_left_ms = (mi.time_limit_min > 0.0).then(|| {
            let limit_ms = (f64::from(mi.time_limit_min) * 60_000.0).round() as i64;
            let elapsed_ms = i64::from(time_ms) - i64::from(mi.level_start_time_ms);
            (limit_ms - elapsed_ms).clamp(0, i64::from(i32::MAX)) as i32
        });
        let clock = TerritoryCueClock {
            now_ms: time_ms,
            playing: mi.game_state == GameStateKind::Playing,
            time_left_ms,
        };
        for cue in self.state.territory.step_cues(clock) {
            if let Some(voice) = cue.voice {
                voices.push(voice);
            }
            if let Some(message) = cue.text {
                out.alerts.push(CGameHudAlert {
                    channel: HudAlertChannel::CenterPrint,
                    message,
                    team: cue.team,
                    duration_ms: cue.duration_ms,
                    icon: None,
                });
            }
        }

        let mut played: Vec<TerritoryVoice> = Vec::with_capacity(voices.len());
        for voice in voices {
            if played.contains(&voice) {
                continue;
            }
            played.push(voice);
            // `.sounds` script names are queued as buffered HQ announcements by the client.
            if let Some(script) = voice.script(team) {
                out.audio.push(CGameAudioEvent::Global {
                    sound_path: script.into(),
                    volume: 1.0,
                });
            }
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
        self.collect_prediction_misses();
        self.prediction.reset();
        self.viewmodel = ViewModelState::default();
        self.events.reset();
        self.weapon_selection.reset();
        self.view.reset();
        self.latest_entities.clear();
        self.flamethrower_blow.clear();
        self.frame_flamethrower_firing.clear();
        self.frame_flame_loops.clear();
        self.looping_entities.clear();
        self.triggered_mines.clear();
        self.frame_triggered_mines.clear();
        self.local_tick_interp.reset();
        self.latest_view_base_origin = Vec3::ZERO;
        self.crouch_eye_in_water = false;
        self.grenade_last_time = 0;
        self.last_hit_state = None;
        self.dynamic_colliders_scratch.clear();
        self.dynamic_collider_index.clear();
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
        self.collect_prediction_misses();
        self.prediction.reset();
        self.events.reset();
        // A map change can switch mod: re-detect the game module on every gamestate.
        self.sync_game_profile();
        self.compat.begin_level(
            self.state.dialect(),
            self.state.server_gamename.as_deref().unwrap_or_default(),
            self.state.server_fs_game.as_deref().unwrap_or_default(),
            self.state.mod_flags.mod_version.as_deref(),
            &self.state.match_info.map_name,
        );
        self.sync_vehicle_defs();
        self.weapon_selection.reset();
        self.view.reset();
        self.flamethrower_blow.clear();
        self.frame_flamethrower_firing.clear();
        self.frame_flame_loops.clear();
        self.looping_entities.clear();
        self.triggered_mines.clear();
        self.frame_triggered_mines.clear();
        self.local_tick_interp.reset();
        self.latest_view_base_origin = Vec3::ZERO;
        self.crouch_eye_in_water = false;
        self.grenade_last_time = 0;
        self.last_hit_state = None;
        self.dynamic_colliders_scratch.clear();
        self.dynamic_collider_index.clear();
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
        // `g_fixedphysics` / `g_pronedelay` never leak onto it; No Quarter and ETJump keep
        // other strings at its number.
        let modinfo = self
            .state
            .wire_configstring_index(crate::objectives::CS_MODINFO)
            .and_then(|index| gamestate.configstrings.get(&index))
            .map_or("", String::as_str);
        self.prediction.apply_modinfo(modinfo);
        let serverinfo = gamestate
            .configstrings
            .get(&crate::objectives::CS_SERVERINFO)
            .map_or("", String::as_str);
        self.prediction.reset_etjump_worldspawn();
        self.prediction.apply_serverinfo(
            serverinfo,
            self.state.server_gamename.as_deref(),
            self.state.server_fs_game.as_deref(),
        );
        if self.state.game_profile == GameProfile::Etjump {
            if let Some(ws) = gamestate
                .configstrings
                .get(&crate::objectives::CS_ETJUMP_WS_KEYS)
            {
                self.prediction.apply_etjump_ws_keys(ws);
            }
            if let Some(sys) = gamestate
                .configstrings
                .get(&crate::objectives::CS_SYSTEMINFO)
            {
                self.prediction.apply_etjump_systeminfo(sys);
            }
        }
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
        let internal = self.state.dialect().configstring_from_wire(index);
        if internal == Some(crate::objectives::CS_MODINFO) {
            self.prediction.apply_modinfo(value);
        } else if index == crate::objectives::CS_SERVERINFO {
            self.prediction.apply_serverinfo(
                value,
                self.state.server_gamename.as_deref(),
                self.state.server_fs_game.as_deref(),
            );
        } else if self.state.game_profile == GameProfile::Etjump
            && index == crate::objectives::CS_ETJUMP_WS_KEYS
        {
            self.prediction.apply_etjump_ws_keys(value);
        } else if self.state.game_profile == GameProfile::Etjump
            && index == crate::objectives::CS_SYSTEMINFO
        {
            self.prediction.apply_etjump_systeminfo(value);
        }
        Ok(())
    }

    fn on_server_command(&mut self, command: &str) -> Result<CGameOutput, CGameError> {
        let mut out = CGameOutput::new();
        let args = CmdArgs::tokenize(command);
        if args.argv(0) == "map_restart" {
            self.weapon_selection
                .release_binoc_zoom(&mut out.console_commands);
            self.map_restart();
        } else {
            self.state.apply_server_args(&args, &mut out);
            for head in self.state.ignored_server_commands.drain(..) {
                self.compat.note_unhandled_server_command(&head);
            }
            self.sync_game_profile();
            if args.argv(0) == "cs" {
                // Scalar strings are numbered per mod; territory and player strings are not.
                let dialect = self.state.dialect();
                let wire = args.argv(1).parse::<u16>().ok();
                if self.state.game_profile == GameProfile::Etjump
                    && wire == Some(crate::objectives::CS_ETJUMP_WS_KEYS)
                {
                    self.prediction.apply_etjump_ws_keys(&args.args_from(2));
                } else if self.state.game_profile == GameProfile::Etjump
                    && wire == Some(crate::objectives::CS_SYSTEMINFO)
                {
                    self.prediction.apply_etjump_systeminfo(&args.args_from(2));
                }
                match wire.and_then(|index| dialect.configstring_from_wire(index)) {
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
        // Record what the tables below have no slot for, while it is still in wire numbering.
        self.compat
            .observe_snapshot(&snapshot, self.state.dialect());
        // Everything downstream works in ET:Legacy numbering and stats layout.
        // Only copy-on-write via `Arc::make_mut` when normalizing vanilla `etmain` snapshots;
        // ET:Legacy / Native profiles share the decoded `Arc<Snapshot>` directly.
        if !self.state.game_profile.is_legacy() {
            normalize_snapshot(Arc::make_mut(&mut snapshot), self.state.dialect());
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

#[cfg(test)]
mod tests;
