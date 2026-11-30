//! [`CGameRuntime`] lifecycle, cvar synchronization, command execution, and [`CGameModule`]
//! trait implementation.

use std::sync::Arc;

use etgold_cvar::CmdArgs;
use etgold_net::{Gamestate, PlayerState, Snapshot, UserCmd};
use etgold_physics::{DynamicEntityCollider, EntityFlags, PmFlags, PmoveConfig};
use glam::Vec3;
use tracing::debug;

use super::CGameState;
use crate::engine_api::{
    CGameAudioEvent, CGameError, CGameFrameInput, CGameModule, CGameOutput, CHAN_WEAPON,
    ClientEngineApi, SOUND_RANGE_DEFAULT,
};
use crate::events::EventDispatcher;
use crate::interp::{
    EF_TELEPORT_BIT, InterpolatedEntity, SnapshotInterpolator, carry_point_with_mover,
};
use crate::lightstyles::{LightStyles, ScreenFadeState};
use crate::predict::{MoverPose, PredictionState};
use crate::profile::{GameProfile, normalize_snapshot};
use crate::splines::SplinePaths;
use crate::view::ViewState;
use crate::weapons::{
    DEFAULT_NO_AMMO_SOUND, ViewModelState, WeaponAssetTable, WeaponId, WeaponSelectContext,
    WeaponSelection, weap_file_path,
};

/// Fixed-size 1024-bit set over entity numbers `0..1024` (`MAX_GENTITIES`), replacing `Vec::contains`
/// scans with O(1) membership and zero heap allocations.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct EntityBitset(pub(super) [u64; 16]);

impl EntityBitset {
    pub(super) const ZERO: Self = Self([0; 16]);

    #[inline]
    pub(super) fn clear(&mut self) {
        self.0 = [0; 16];
    }

    #[inline]
    pub(super) fn insert(&mut self, entity_num: i32) {
        if let Ok(idx) = usize::try_from(entity_num)
            && idx < 1024
        {
            self.0[idx >> 6] |= 1u64 << (idx & 63);
        }
    }

    #[inline]
    pub(super) fn contains(&self, entity_num: i32) -> bool {
        usize::try_from(entity_num)
            .ok()
            .filter(|&idx| idx < 1024)
            .is_some_and(|idx| (self.0[idx >> 6] & (1u64 << (idx & 63))) != 0)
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
    pub(super) latest_entities: Vec<InterpolatedEntity>,
    /// Whether [`CGameModule::init`] has been called.
    pub(super) initialized: bool,
    /// `cg.time` of the previous frame (for `cg.frametime`).
    pub(super) last_frame_time: Option<i32>,
    /// `SNAPFLAG_SERVERCOUNT` bit of the previous frame's snapshot.
    pub(super) last_server_count: Option<u8>,
    /// Last `cg_uinfo` `(client_flags, cl_timenudge, cl_maxpackets)` tuple pushed to the engine.
    pub(super) last_uinfo: Option<(i32, i32, i32)>,
    /// Last host cvar generation applied via [`Self::update_cvars_if_changed`] / [`Self::sync_cvars`].
    pub(super) last_cvar_generation: Option<u64>,
    /// `cg.demoPlayback`: the frames come from a demo, not a live server.
    pub(super) demo_playback: bool,
    /// `cg.identifyClientRequest`: last entity under the crosshair (`usercmd_t.identClient`).
    pub(super) identify_client_request: i32,
    /// Bitset of entity indices (`0..1024`) that emitted `CGameAudioEvent::Looping` last frame so
    /// entities whose `loop_sound` clears or that leave the snapshot emit `StopEntity`.
    pub(super) active_looping_entities: EntityBitset,
    /// Per-frame bitset populated during [`Self::tick_frame_into`] and swapped into
    /// [`Self::active_looping_entities`].
    pub(super) frame_looping: EntityBitset,
    /// Reusable per-frame scratch buffer for [`SnapshotInterpolator::build_dynamic_colliders_into`].
    pub(super) dynamic_colliders_scratch: Vec<DynamicEntityCollider>,
    /// `cg_autoswitch` mode: `0` = Off, `1` = Always, `2` = If new, `3` = If better,
    /// `4` = New or better.
    pub auto_switch: i32,
    /// Previous frame's `ps.weapons` bitmask used to detect newly acquired weapons for
    /// `cg_autoswitch` modes 2 and 4.
    pub(super) prev_weapons: [i32; 2],
    /// `CS_DLIGHTS` light-style animation (`cent->dl_*`).
    pub(super) light_styles: LightStyles,
    /// [`CGameState::dlight_revision`] the light styles were set up from.
    pub(super) light_styles_revision: Option<u32>,
    /// `cgs.fadeAlphaCurrent` (`CS_SCREENFADE`).
    pub(super) screen_fade: ScreenFadeState,
    /// `cg_weapons[]` sound overrides from the mounted `weapons/*.weap` scripts (the host
    /// loads them with [`Self::load_weapon_scripts`]).
    pub weapon_assets: WeaponAssetTable,
    /// `CG_Speaker`: `cent->miscTime` of each auto-triggering `ET_SPEAKER` (dense by entity slot).
    pub(super) speaker_next_ms: Vec<Option<i32>>,
    /// `crandom()` state for `CG_Speaker`.
    pub(super) speaker_rng: u32,
    /// `CG_UnderwaterSounds` loop playing (the view was underwater last frame).
    pub(super) underwater_loop: bool,
    /// `cg.grenadeLastTime` (`CG_AddSoundWeapon`): tracks the countdown of `ps.grenadeTimeLeft`
    /// so `gren_timer4..1.wav` pulse once per second while cooking a hand grenade.
    pub(super) grenade_last_time: i32,
    /// Bitset of `ET_MISSILE` `WP_LANDMINE` entities already triggered (`effect1Time == 2`), so
    /// `sound/weapons/landmine/mine_on.wav` plays once per step-on activation.
    pub(super) triggered_mines: EntityBitset,
    /// Per-frame bitset swapped with [`Self::triggered_mines`].
    pub(super) frame_triggered_mines: EntityBitset,
    /// Sub-tick translational interpolation state for the local predicted player when rendering
    /// faster than `com_maxfps`.
    pub(super) local_tick_interp: LocalTickInterp,
    /// Pre-viewheight player origin fed into [`ViewState::calc_view`] on the latest frame
    /// (`view_origin`), so the client renderer can anchor `EF_MOUNTEDTANK` cameras to the
    /// rendered tank's `tag_player` while preserving viewheight and camera shake.
    pub(super) latest_view_base_origin: Vec3,
    /// Cached `CG_PointContents(snap_ps.origin + crouchViewHeight, clientNum) & MASK_WATER != 0`
    /// evaluated against the latest frame's collision world for `weapalt` mortar deployment.
    pub(super) crouch_eye_in_water: bool,
}

/// Previous/current tick origins of the local predicted player for smooth sub-tick interpolation
/// between fixed `com_maxfps` physics steps (mouse look is applied instantaneously, never lerped).
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct LocalTickInterp {
    prev_origin: Option<Vec3>,
    curr_origin: Option<Vec3>,
    prev_time_ms: i32,
    curr_time_ms: i32,
    last_eflags: i32,
    last_client_num: i32,
}

impl LocalTickInterp {
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    /// Cached latest-tick origin shifted into the current prediction chain and mover pose, paired
    /// with its `command_time`, for computing the exact vertical step delta before [`Self::sample`].
    pub(super) fn pre_step_origin(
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
    pub(super) fn record_unsampled(&mut self, ps: &PlayerState) {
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
    pub(super) fn sample(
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
            active_looping_entities: EntityBitset::ZERO,
            frame_looping: EntityBitset::ZERO,
            dynamic_colliders_scratch: Vec::new(),
            auto_switch: 1,
            prev_weapons: [0; 2],
            light_styles: LightStyles::default(),
            light_styles_revision: None,
            screen_fade: ScreenFadeState::default(),
            weapon_assets: WeaponAssetTable::new(),
            speaker_next_ms: Vec::new(),
            speaker_rng: 0x9e37_79b9,
            underwater_loop: false,
            grenade_last_time: 0,
            triggered_mines: EntityBitset::ZERO,
            frame_triggered_mines: EntityBitset::ZERO,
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

    /// Dynamic entity colliders built from the latest frame's interpolated entities (omitting the
    /// active `playerState.client_num`, matching `CG_BuildSolidList`).
    #[must_use]
    pub fn dynamic_colliders(&self) -> &[DynamicEntityCollider] {
        &self.dynamic_colliders_scratch
    }

    /// Run a single `cgame` frame reusing the caller's [`CGameOutput`] buffers (clearing `out`
    /// first to avoid per-frame `Vec` allocations).
    pub fn frame_into(
        &mut self,
        engine: &mut dyn ClientEngineApi,
        input: CGameFrameInput,
        out: &mut CGameOutput,
    ) -> Result<(), CGameError> {
        if !self.initialized {
            return Err(CGameError::NotInitialized);
        }
        self.sync_cvars(engine);
        self.tick_frame_into(engine.clipmap(), input, out)?;
        for cmd in &out.client_commands {
            engine.send_client_command(cmd);
        }
        if engine.wants_submit_output() {
            engine.submit_output(out.clone());
        }
        Ok(())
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
        self.prev_weapons = [0; 2];
        self.state.kill_feed.clear();
        self.state.last_center_print = None;
        self.last_server_count = None;
        // `cg.lightstylesInited = qfalse`: restart the light styles.
        self.light_styles_revision = None;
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
        self.speaker_next_ms.clear();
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
        let mut out = CGameOutput::new();
        self.frame_into(engine, input, &mut out)?;
        Ok(out)
    }

    fn interpolated_entities(&self) -> &[InterpolatedEntity] {
        &self.latest_entities
    }
}
