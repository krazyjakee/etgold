//! Exact Rust port of id Tech 3 / ET:Legacy `bg_pmove.c` player movement simulation.
//!
//! All math operates in native right-handed **Z-up `f32`** Quake units.

use bitflags::bitflags;
use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::clipmap::{ClipMap, TraceResult, conservative_model_world_bounds};
use crate::contents::ENTITYNUM_NONE;
use crate::game_profile::GameProfile;
use crate::wet_move::{
    MAX_SPRINT_TIME, PW_ADRENALINE, STAND_MAXS, STAND_MINS, STAND_VIEWHEIGHT, STAT_SPRINTTIME,
};

/// Number of integer entries in `PmovePlayerState::stats` (`MAX_STATS` in W:ET).
pub const MAX_STATS: usize = 16;

/// Number of powerup timer entries in `PmovePlayerState::powerups` (`MAX_POWERUPS` in W:ET).
pub const MAX_POWERUPS: usize = 16;

/// Number of persistant entries in `PmovePlayerState::persistant` (`MAX_PERSISTANT`).
pub const MAX_PERSISTANT: usize = 16;

/// Number of `ammo` / `ammoclip` slots (`MAX_WEAPONS`).
pub const MAX_WEAPONS: usize = 64;

/// Size of the predictable event ring in `playerState_t` (`MAX_EVENTS` / `MAX_PS_EVENTS`).
pub const MAX_PS_EVENTS: usize = 4;

/// `stats[STAT_HEALTH]`.
pub const STAT_HEALTH: usize = 0;
/// `stats[STAT_KEYS]` (inventory bits, `INV_BINOCS = 1`).
pub const STAT_KEYS: usize = 1;
/// Inventory bit index of binoculars inside `stats[STAT_KEYS]` (`INV_BINOCS`).
pub const INV_BINOCS: i32 = 6;
/// `stats[STAT_PLAYER_CLASS]`.
pub const STAT_PLAYER_CLASS: usize = 4;
/// `stats[STAT_AIRLEFT]` (milliseconds of breath left).
pub const STAT_AIRLEFT: usize = 7;
/// `persistant[PERS_TEAM]`.
pub const PERS_TEAM: usize = 3;
/// `persistant[PERS_HWEAPON_USE]` (non-zero while on a stationary heavy weapon).
pub const PERS_HWEAPON_USE: usize = 12;
/// `TEAM_SPECTATOR`.
pub const TEAM_SPECTATOR: i32 = 3;
/// `HOLDBREATHTIME` (ms of air when surfacing).
pub const HOLDBREATHTIME: i32 = 12_000;
/// `PM_JUMP_DELAY`: minimum milliseconds between two jumps.
pub const PM_JUMP_DELAY: i32 = 850;
/// `EXTENDEDPRONE_TIME`.
pub const EXTENDEDPRONE_TIME: i32 = 400;
/// `g_pronedelay` / `cgs.pronedelay` bit: prone toggle uses the long delay and resets spread.
pub const PRONEDELAY_TOGGLE: i32 = 1;
/// `g_pronedelay` / `cgs.pronedelay` bit: no prone shortly after a jump.
pub const PRONEDELAY_JUMP: i32 = 2;
/// `usercmd_t::doubleTap` forward (`DT_FORWARD`).
pub const DT_FORWARD: i32 = 3;
/// `usercmd_t::doubleTap` back (`DT_BACK`).
pub const DT_BACK: i32 = 4;

/// Serde helper for fixed `[T; 64]` arrays (serde only derives up to 32 elements).
pub(crate) mod serde_arr64 {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::MAX_WEAPONS;

    pub fn serialize<S: Serializer, T: Serialize>(
        v: &[T; MAX_WEAPONS],
        s: S,
    ) -> Result<S::Ok, S::Error> {
        v.as_slice().serialize(s)
    }

    pub fn deserialize<'de, D, T>(d: D) -> Result<[T; MAX_WEAPONS], D::Error>
    where
        D: Deserializer<'de>,
        T: Deserialize<'de> + Default + Copy,
    {
        let v = Vec::<T>::deserialize(d)?;
        let mut out = [T::default(); MAX_WEAPONS];
        for (o, x) in out.iter_mut().zip(v) {
            *o = x;
        }
        Ok(out)
    }
}

fn zero_arr64<T: Default + Copy>() -> [T; MAX_WEAPONS] {
    [T::default(); MAX_WEAPONS]
}

/// Non-networked movement extension state shared by game and cgame (`pmoveExt_t`).
///
/// The server keeps one per client; the client keeps the latest predicted copy plus one copy per
/// buffered command (`oldpmext[]`, ET:Legacy bug #166) so replays start from identical state.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PmoveExt {
    /// Time of the last jump (`jumpTime`), gates `PM_JUMP_DELAY`.
    pub jump_time: i32,
    /// Side-arm silencer / rifle-grenade attachment state bits (`silencedSideArm`).
    pub silenced_side_arm: i32,
    /// Go-prone (`> 0`) or stop-prone (`< 0`, negated) timestamp (`proneTime`).
    pub prone_time: i32,
    /// Extend prone transition through crouching (`extendProneTime`).
    pub extend_prone_time: i32,
    /// Prone legs bounding-box step offset (`proneLegsOffset`).
    pub prone_legs_offset: f32,
    /// Mortar / set-MG mounted angles (`mountedWeaponAngles`).
    pub mounted_weapon_angles: Vec3,
    /// Last recoil kickback time (`weapRecoilTime`).
    pub weap_recoil_time: i32,
    /// Recoil kickback duration (`weapRecoilDuration`).
    pub weap_recoil_duration: i32,
    /// Recoil yaw amplitude (`weapRecoilYaw`).
    pub weap_recoil_yaw: f32,
    /// Recoil pitch amplitude (`weapRecoilPitch`).
    pub weap_recoil_pitch: f32,
    /// Last applied recoil delta (`lastRecoilDeltaTime`).
    pub last_recoil_delta_time: i32,
    /// Attack has been released since the last semi-automatic shot (`releasedFire`).
    pub released_fire: bool,
    /// Per-weapon heat (`weapHeat[MAX_WEAPONS]`).
    #[serde(default = "zero_arr64", with = "serde_arr64")]
    pub weap_heat: [f32; MAX_WEAPONS],
    /// Fractional bob cycle (`bobCycle`) fixing framerate dependency.
    pub bob_cycle: f32,
    /// Legs or head started in solid when dying (`deadInSolid`).
    pub dead_in_solid: bool,
    /// Time the player left the ground with a scoped weapon (`airTime`).
    pub air_time: i32,
    /// Time of the last alt-switch to a scope (`switchToScopeTime`).
    pub switch_to_scope_time: i32,
    /// Deterministic PRNG state replacing libc `rand()` for recoil/spread jitter.
    pub rng_state: u32,
    /// Mounted weapon vertical arc (`varc`).
    #[serde(default)]
    pub varc: f32,
    /// Mounted weapon horizontal arc (`harc`).
    #[serde(default)]
    pub harc: f32,
    /// Mounted weapon centre angles (`centerangles`).
    #[serde(default)]
    pub centerangles: Vec3,
    /// Vanilla `etmain` stamina (`pmext->sprintTime`): the 2.60b game never networks it, so
    /// [`GameProfile::Etmain`] prediction carries it here (and in the per-command history)
    /// instead of re-seeding it from `stats[STAT_SPRINTTIME]` like ET:Legacy.
    #[serde(default = "default_ext_sprint_time")]
    pub sprint_time: f32,
    /// Vanilla `etmain` breath left in milliseconds: ET:Legacy's `stats[STAT_AIRLEFT]` does
    /// not exist there, so [`GameProfile::Etmain`] prediction keeps it here.
    #[serde(default = "default_ext_air_left")]
    pub air_left: i32,
}

fn default_ext_sprint_time() -> f32 {
    MAX_SPRINT_TIME as f32
}

fn default_ext_air_left() -> i32 {
    HOLDBREATHTIME
}

impl Default for PmoveExt {
    fn default() -> Self {
        Self {
            jump_time: 0,
            silenced_side_arm: 0,
            prone_time: 0,
            extend_prone_time: 0,
            prone_legs_offset: 0.0,
            mounted_weapon_angles: Vec3::ZERO,
            weap_recoil_time: 0,
            weap_recoil_duration: 0,
            weap_recoil_yaw: 0.0,
            weap_recoil_pitch: 0.0,
            last_recoil_delta_time: 0,
            released_fire: false,
            weap_heat: [0.0; MAX_WEAPONS],
            bob_cycle: 0.0,
            dead_in_solid: false,
            air_time: 0,
            switch_to_scope_time: 0,
            rng_state: 0x1234_5678,
            varc: 0.0,
            harc: 0.0,
            centerangles: Vec3::ZERO,
            sprint_time: default_ext_sprint_time(),
            air_left: default_ext_air_left(),
        }
    }
}

impl PmoveExt {
    /// Next value of the deterministic `rand()` replacement in `0..=0x7fff`.
    pub fn rand(&mut self) -> i32 {
        // Numerical Recipes LCG; only the high bits are used.
        self.rng_state = self
            .rng_state
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        ((self.rng_state >> 16) & 0x7fff) as i32
    }

    /// `random()`: uniform in `0.0..=1.0`.
    pub fn random(&mut self) -> f32 {
        self.rand() as f32 / 32767.0
    }

    /// `crandom()`: uniform in `-1.0..=1.0`.
    pub fn crandom(&mut self) -> f32 {
        2.0 * (self.random() - 0.5)
    }
}

/// Per-`PmoveSingle` scratch state (`pml_t`).
#[derive(Debug, Clone, Copy, Default)]
pub struct PmoveLocals {
    /// Duration of this slice in milliseconds.
    pub msec: i32,
    /// Duration of this slice in seconds.
    pub frametime: f32,
    /// Origin at the start of the slice.
    pub previous_origin: Vec3,
    /// Velocity at the start of the slice.
    pub previous_velocity: Vec3,
    /// Water level at the start of the slice (after the first `PM_SetWaterLevel`).
    pub previous_waterlevel: i32,
    /// `pml.forward`: view forward, flattened (air) or projected onto the ground plane (walk)
    /// by the movement code before `PM_Weapon` runs.
    pub forward: Vec3,
    /// `pml.right`: view right, flattened / ground-projected like [`Self::forward`].
    pub right: Vec3,
}

/// Player movement mode (`pmtype_t` in W:ET `q_shared.h`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum PmType {
    /// Standard living player physics (walking, jumping, crouching, prone, ladders, water).
    #[default]
    Normal,
    /// Free-flying noclip ignoring world collision.
    Noclip,
    /// Free-flying spectator colliding with world brushes.
    Spectator,
    /// Dead player body with no movement control.
    Dead,
    /// Movement frozen (e.g. countdown / stunned / mounted turret lock).
    Freeze,
    /// End-of-round intermission (no movement or angle input).
    Intermission,
}

bitflags! {
    /// Player movement flags (`PMF_*` in ET:Legacy `src/game/bg_public.h`).
    ///
    /// This is the networked `playerState_t::pm_flags` bitfield, so every bit must match the
    /// reference layout exactly; ETGold-only prediction state (e.g. sprinting) lives in
    /// dedicated [`PmovePlayerState`] fields instead.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
    pub struct PmFlags: u32 {
        /// Player is crouched (`PMF_DUCKED`).
        const DUCKED = 0x0000_0001;
        /// Jump button is currently held down (`PMF_JUMP_HELD`).
        const JUMP_HELD = 0x0000_0002;
        /// Player is actively clinging to a ladder (`PMF_LADDER`).
        const LADDER = 0x0000_0004;
        /// Backwards jump animation flag (`PMF_BACKWARDS_JUMP`).
        const BACKWARDS_JUMP = 0x0000_0008;
        /// Backwards run animation flag (`PMF_BACKWARDS_RUN`).
        const BACKWARDS_RUN = 0x0000_0010;
        /// `pm_time` is landing delay (`PMF_TIME_LAND`).
        const TIME_LAND = 0x0000_0020;
        /// `pm_time` is knockback air-control lock (`PMF_TIME_KNOCKBACK`).
        const TIME_KNOCKBACK = 0x0000_0040;
        /// `pm_time` is water-jump boost arc (`PMF_TIME_WATERJUMP`).
        const TIME_WATERJUMP = 0x0000_0100;
        /// Player has not released attack/jump since respawn (`PMF_RESPAWNED = 512`).
        const RESPAWNED = 0x0000_0200;
        /// Player is flailing (`PMF_FLAILING = 2048`).
        const FLAILING = 0x0000_0800;
        /// Spectator following another player (`PMF_FOLLOW = 4096`).
        const FOLLOW = 0x0000_1000;
        /// Limbo state; `pm_time` is time until reinforcement (`PMF_LIMBO = 16384`).
        const LIMBO = 0x0000_4000;
        /// Lock all movement and view changes (`PMF_TIME_LOCKPLAYER = 32768`).
        const TIME_LOCKPLAYER = 0x0000_8000;
        /// All `pm_time` timer flags (`PMF_ALL_TIMES`).
        const ALL_TIMES = Self::TIME_WATERJUMP.bits()
            | Self::TIME_LAND.bits()
            | Self::TIME_KNOCKBACK.bits()
            | Self::TIME_LOCKPLAYER.bits();
    }

    /// Entity state flags (`EF_*` in ET:Legacy `src/game/bg_public.h`).
    ///
    /// This is the networked `playerState_t::eFlags` bitfield; every bit matches the reference.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
    pub struct EntityFlags: u32 {
        /// Player is dead (`EF_DEAD = 0x1`).
        const DEAD = 0x0000_0001;
        /// Teleport bit flipped to disable interpolation (`EF_TELEPORT_BIT = 0x4`).
        const TELEPORT_BIT = 0x0000_0004;
        /// Player is crouching (`EF_CROUCHING = 0x10`).
        const CROUCHING = 0x0000_0010;
        /// Player is mounted on a fixed MG42 emplacement (`EF_MG42_ACTIVE = 0x20`).
        const MG42_ACTIVE = 0x0000_0020;
        /// Player is firing (`EF_FIRING = 0x80`).
        const FIRING = 0x0000_0080;
        /// Player is typing (`EF_TALK = 0x200`).
        const TALK = 0x0000_0200;
        /// Player is mounted on a tank MG (`EF_MOUNTEDTANK = EF_TAGCONNECT = 0x8000`).
        const MOUNTEDTANK = 0x0000_8000;
        /// Player is zoomed with binoculars (`EF_ZOOMING = 0x40000`).
        const ZOOMING = 0x0004_0000;
        /// Player is lying prone (`EF_PRONE = 0x80000`).
        const PRONE = 0x0008_0000;
        /// Player is crawling while prone (`EF_PRONE_MOVING = 0x100000`).
        const PRONE_MOVING = 0x0010_0000;
        /// Player is using an AA gun (`EF_AAGUN_ACTIVE = 0x400000`).
        const AAGUN_ACTIVE = 0x0040_0000;
    }

    /// Primary `usercmd_t::buttons` bitflags (`BUTTON_*` in W:ET `q_shared.h`).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
    pub struct Buttons: u32 {
        const ATTACK = 0x0001;
        const TALK = 0x0002;
        const USE_HOLDABLE = 0x0004;
        const GESTURE = 0x0008;
        const WALKING = 0x0010;
        const SPRINT = 0x0020;
        const ACTIVATE = 0x0040;
        const ANY = 0x0080;
    }

    /// Secondary `usercmd_t::wbuttons` bitflags (`WBUTTON_*` in W:ET `q_shared.h`).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
    pub struct WButtons: u32 {
        const ATTACK2 = 0x0001;
        const ZOOM = 0x0002;
        const QUICKGREN = 0x0004;
        const RELOAD = 0x0008;
        /// Lean left (`Q`) (`WBUTTON_LEANLEFT`).
        const LEANLEFT = 0x0010;
        /// Lean right (`E`) (`WBUTTON_LEANRIGHT`).
        const LEANRIGHT = 0x0020;
        const DROP = 0x0040;
        /// Prone stance toggle (`WBUTTON_PRONE`).
        const PRONE = 0x0080;
    }
}

/// Complete mutable player physics state matching W:ET `playerState_t` movement fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PmovePlayerState {
    /// Player origin in native Z-up Quake units.
    pub origin: Vec3,
    /// Player velocity in native Z-up Quake units/second.
    pub velocity: Vec3,
    /// Player view angles `[pitch, yaw, roll]` in degrees.
    pub view_angles: Vec3,
    /// Current bounding box minimum relative to `origin`.
    pub mins: Vec3,
    /// Current bounding box maximum relative to `origin`.
    pub maxs: Vec3,
    /// Eye Z offset above `origin`.
    pub view_height: i32,
    /// Current movement mode (`PM_NORMAL`, `PM_NOCLIP`, `PM_SPECTATOR`, `PM_DEAD`, ...).
    pub pm_type: PmType,
    /// Movement state bitflags (`PMF_*`).
    pub pm_flags: PmFlags,
    /// Countdown timer (ms) for land/knockback/waterjump states.
    pub pm_time: i32,
    /// Timestamp (ms) of the last simulated command.
    pub command_time: i32,
    /// Entity index stood upon, or [`ENTITYNUM_NONE`] when airborne.
    pub ground_entity_num: i32,
    /// Submersion depth (`0` = dry, `1` = feet, `2` = waist, `3` = eyes submerged).
    pub water_level: i32,
    /// Combined `CONTENTS_*` flags of the liquid volume the player occupies.
    pub water_type: u32,
    /// Remaining sprint stamina in milliseconds (`0..=20_000`).
    pub sprint_time: i32,
    /// ETGold-only: player is actively sprinting this tick (not part of networked `pm_flags`).
    #[serde(default)]
    pub sprinting: bool,
    /// Entity state flags (`EF_PRONE`, `EF_MG42_ACTIVE`, ...).
    pub eflags: EntityFlags,
    /// Smooth lean factor in `-1.0..=1.0` (`-1.0` = full left, `+1.0` = full right).
    pub leanf: f32,
    /// Player stats array (mirrors `sprint_time` at [`STAT_SPRINTTIME`]).
    pub stats: [i32; MAX_STATS],
    /// Base horizontal movement speed (default `320` ups).
    pub speed: i32,
    /// Gravity acceleration (default `800` ups²).
    pub gravity: i32,
    /// Powerup expiration timestamps (ms); `powerups[PW_ADRENALINE] > command_time` enables adrenaline.
    pub powerups: [i32; MAX_POWERUPS],
    /// Server-controlled angle delta added to `input.angles`.
    pub delta_angles: Vec3,
    /// Previous tick's `buttons` for edge-triggered actions.
    pub old_buttons: Buttons,
    /// Previous tick's `wbuttons` for edge-triggered actions (such as prone toggle).
    pub old_wbuttons: WButtons,
    /// View bob cycle sent to clients (`bobCycle`, `0..=255`).
    #[serde(default)]
    pub bob_cycle: i32,
    /// Leg yaw offset relative to the view (`movementDir`, `-75..=75`).
    #[serde(default)]
    pub movement_dir: i32,
    /// Predictable event ring sequence (`eventSequence`).
    #[serde(default)]
    pub event_sequence: i32,
    /// Predictable event ring (`events[MAX_EVENTS]`).
    #[serde(default)]
    pub events: [i32; MAX_PS_EVENTS],
    /// Predictable event parameters (`eventParms[MAX_EVENTS]`).
    #[serde(default)]
    pub event_parms: [i32; MAX_PS_EVENTS],
    /// Held weapon (`weapon_t`).
    #[serde(default)]
    pub weapon: i32,
    /// Weapon state machine (`weaponstate_t`, see [`crate::weapon::WeaponState`]).
    #[serde(default)]
    pub weaponstate: i32,
    /// Weapon queued by a switch (`nextWeapon`).
    #[serde(default)]
    pub next_weapon: i32,
    /// Weapon cooldown (`weaponTime`, ms).
    #[serde(default)]
    pub weapon_time: i32,
    /// Weapon spin-up delay (`weaponDelay`, ms).
    #[serde(default)]
    pub weapon_delay: i32,
    /// Cooked grenade fuse remaining (`grenadeTimeLeft`, ms).
    #[serde(default)]
    pub grenade_time_left: i32,
    /// First-person weapon animation (`weapAnim`, toggles `ANIM_TOGGLEBIT`).
    #[serde(default)]
    pub weap_anim: i32,
    /// Owned-weapon bitmask (`weapons[2]`).
    #[serde(default)]
    pub weapons: [i32; 2],
    /// Reserve ammo per ammo index (`ammo[MAX_WEAPONS]`).
    #[serde(default = "zero_arr64", with = "serde_arr64")]
    pub ammo: [i32; MAX_WEAPONS],
    /// Loaded clip per clip index (`ammoclip[MAX_WEAPONS]`).
    #[serde(default = "zero_arr64", with = "serde_arr64")]
    pub ammoclip: [i32; MAX_WEAPONS],
    /// Networked aim spread (`aimSpreadScale`, `0..=255`).
    #[serde(default)]
    pub aim_spread_scale: i32,
    /// Fractional aim spread (`aimSpreadScaleFloat`).
    #[serde(default)]
    pub aim_spread_scale_float: f32,
    /// Networked current weapon heat (`curWeapHeat`, `0..=255`).
    #[serde(default)]
    pub cur_weap_heat: i32,
    /// View lock state (`viewlocked`, `VIEWLOCK_*`).
    #[serde(default)]
    pub viewlocked: i32,
    /// Class charge-bar timestamp (`classWeaponTime`).
    #[serde(default)]
    pub class_weapon_time: i32,
    /// Last time a shot was fired (`lastFireTime`).
    #[serde(default)]
    pub last_fire_time: i32,
    /// Persistant counters (`persistant[MAX_PERSISTANT]`, e.g. [`PERS_TEAM`]).
    #[serde(default)]
    pub persistant: [i32; MAX_PERSISTANT],
    /// Previous command `(serverTime, angles)` (`pm->oldcmd`) used by aim-spread recovery.
    #[serde(default)]
    pub old_cmd: Option<(i32, Vec3)>,
    /// Non-networked movement extension (`pmoveExt_t`).
    #[serde(default)]
    pub ext: PmoveExt,
    /// `ps->runSpeedScale` (networked; `0.8` on spawn).
    #[serde(default = "default_run_speed_scale")]
    pub run_speed_scale: f32,
    /// `ps->sprintSpeedScale` (networked; `1.1` on spawn).
    #[serde(default = "default_sprint_speed_scale")]
    pub sprint_speed_scale: f32,
    /// `ps->crouchSpeedScale` (networked; `0.25` on spawn).
    #[serde(default = "default_crouch_speed_scale")]
    pub crouch_speed_scale: f32,
    /// `ps->friction` (networked; `1.0` on spawn), divides ground acceleration.
    #[serde(default = "default_friction")]
    pub friction: f32,
    /// `ps->crouchMaxZ` (networked; `24`).
    #[serde(default = "default_crouch_max_z")]
    pub crouch_max_z: f32,
    /// `ps->standViewHeight` (networked; `40`).
    #[serde(default = "default_stand_view_height")]
    pub stand_view_height: f32,
    /// `ps->crouchViewHeight` (networked; `16`).
    #[serde(default = "default_crouch_view_height")]
    pub crouch_view_height: f32,
    /// `ps->deadViewHeight` (networked; `-16`).
    #[serde(default = "default_dead_view_height")]
    pub dead_view_height: f32,
    /// The server's `ps->maxs[2]` (`48` alive, the death box when dead). `maxs` above is the
    /// active `pm->maxs`; `PM_CheckDuck` stands up to this height.
    #[serde(default = "default_stand_maxs_z")]
    pub stand_maxs_z: f32,
    /// `ps->jumpTime` (not networked).
    #[serde(default)]
    pub jump_time: i32,
    /// `ps->sprintExertTime` (not networked).
    #[serde(default)]
    pub sprint_exert_time: i32,
    /// Output: the `#ifdef CGAMEDLL` `cg.weaponSelect` update of the last forced weapon switch
    /// `PmoveSingle` started (deployed MG without prone, scoped rifle unscope, empty satchel
    /// detonator). Never cleared by pmove; the cgame clears it before predicting a command.
    #[serde(skip)]
    pub forced_weapon_select: Option<ForcedWeaponSelect>,
}

/// A forced weapon switch's `cg.weaponSelect` / `cg.weaponSelectDuringFiring` update
/// (`PmoveSingle`'s `#ifdef CGAMEDLL` blocks), see [`PmovePlayerState::forced_weapon_select`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForcedWeaponSelect {
    /// New `cg.weaponSelect`.
    pub weapon: i32,
    /// New `cg.weaponSelectDuringFiring` state: `Some(true)` = `cg.time` (the weapon was
    /// firing), `Some(false)` = `0`, `None` = left alone (scoped rifle unscope).
    pub during_firing: Option<bool>,
}

fn default_run_speed_scale() -> f32 {
    0.8
}
fn default_sprint_speed_scale() -> f32 {
    1.1
}
fn default_crouch_speed_scale() -> f32 {
    0.25
}
fn default_friction() -> f32 {
    1.0
}
fn default_crouch_max_z() -> f32 {
    24.0
}
fn default_stand_view_height() -> f32 {
    40.0
}
fn default_crouch_view_height() -> f32 {
    16.0
}
fn default_dead_view_height() -> f32 {
    -16.0
}
fn default_stand_maxs_z() -> f32 {
    48.0
}

impl Default for PmovePlayerState {
    fn default() -> Self {
        let mut stats = [0_i32; MAX_STATS];
        stats[STAT_SPRINTTIME] = MAX_SPRINT_TIME;
        // A freshly spawned, living player (`PM_UpdateViewAngles` / `PM_CheckLadderMove` treat
        // `health <= 0` as dead).
        stats[STAT_HEALTH] = 100;
        // A fresh player has a full breath (`stats[STAT_AIRLEFT] = HOLDBREATHTIME`).
        stats[STAT_AIRLEFT] = HOLDBREATHTIME;
        Self {
            origin: Vec3::ZERO,
            velocity: Vec3::ZERO,
            view_angles: Vec3::ZERO,
            mins: STAND_MINS,
            maxs: STAND_MAXS,
            view_height: STAND_VIEWHEIGHT,
            pm_type: PmType::Normal,
            pm_flags: PmFlags::empty(),
            pm_time: 0,
            command_time: 0,
            ground_entity_num: ENTITYNUM_NONE,
            water_level: 0,
            water_type: 0,
            sprint_time: MAX_SPRINT_TIME,
            sprinting: false,
            eflags: EntityFlags::empty(),
            leanf: 0.0,
            stats,
            speed: 320,
            gravity: 800,
            powerups: [0; MAX_POWERUPS],
            delta_angles: Vec3::ZERO,
            old_buttons: Buttons::empty(),
            old_wbuttons: WButtons::empty(),
            bob_cycle: 0,
            movement_dir: 0,
            event_sequence: 0,
            events: [0; MAX_PS_EVENTS],
            event_parms: [0; MAX_PS_EVENTS],
            weapon: 0,
            weaponstate: 0,
            next_weapon: 0,
            weapon_time: 0,
            weapon_delay: 0,
            grenade_time_left: 0,
            weap_anim: 0,
            weapons: [0; 2],
            ammo: [0; MAX_WEAPONS],
            ammoclip: [0; MAX_WEAPONS],
            aim_spread_scale: 0,
            aim_spread_scale_float: 0.0,
            cur_weap_heat: 0,
            viewlocked: 0,
            class_weapon_time: 0,
            last_fire_time: 0,
            persistant: [0; MAX_PERSISTANT],
            old_cmd: None,
            ext: PmoveExt::default(),
            run_speed_scale: default_run_speed_scale(),
            sprint_speed_scale: default_sprint_speed_scale(),
            crouch_speed_scale: default_crouch_speed_scale(),
            friction: default_friction(),
            crouch_max_z: default_crouch_max_z(),
            stand_view_height: default_stand_view_height(),
            crouch_view_height: default_crouch_view_height(),
            dead_view_height: default_dead_view_height(),
            stand_maxs_z: default_stand_maxs_z(),
            jump_time: 0,
            sprint_exert_time: 0,
            forced_weapon_select: None,
        }
    }
}

impl PmovePlayerState {
    /// Returns `true` if the player currently has an active adrenaline powerup.
    #[inline]
    #[must_use]
    pub fn has_adrenaline(&self) -> bool {
        self.powerups[PW_ADRENALINE] > self.command_time
    }

    /// Set sprint stamina in milliseconds, keeping `sprint_time` and `stats[STAT_SPRINTTIME]` synchronized.
    pub fn set_sprint_time(&mut self, ms: i32) {
        let clamped = ms.clamp(0, MAX_SPRINT_TIME);
        self.sprint_time = clamped;
        self.stats[STAT_SPRINTTIME] = clamped;
    }

    /// Returns `true` if the player is currently crouched.
    #[inline]
    #[must_use]
    pub fn is_crouched(&self) -> bool {
        self.pm_flags.contains(PmFlags::DUCKED)
    }

    /// Returns `true` if the player is currently lying prone.
    #[inline]
    #[must_use]
    pub fn is_prone(&self) -> bool {
        self.eflags.contains(EntityFlags::PRONE)
    }

    /// `stats[STAT_HEALTH]`.
    #[inline]
    #[must_use]
    pub fn health(&self) -> i32 {
        self.stats[STAT_HEALTH]
    }

    /// `BG_PlayerMounted`: on a fixed MG42, tank MG or AA gun.
    #[inline]
    #[must_use]
    pub fn is_mounted(&self) -> bool {
        self.eflags.intersects(
            EntityFlags::MG42_ACTIVE | EntityFlags::MOUNTEDTANK | EntityFlags::AAGUN_ACTIVE,
        )
    }
}

/// Per-frame player command input matching W:ET `usercmd_t`.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct PmoveInput {
    /// Command timestamp in milliseconds.
    pub server_time: i32,
    /// Primary button bitmask (`Buttons`).
    pub buttons: Buttons,
    /// Secondary button bitmask (`WButtons`).
    pub wbuttons: WButtons,
    /// Forward/backward movement impulse (`-127..=127`).
    pub forward_move: i8,
    /// Right/left strafe impulse (`-127..=127`).
    pub right_move: i8,
    /// Up/down impulse (`> 0` jump/swim up, `< 0` crouch/dive).
    pub up_move: i8,
    /// Desired view angles `[pitch, yaw, roll]` in degrees.
    pub angles: Vec3,
    /// Requested weapon (`usercmd_t::weapon`).
    #[serde(default)]
    pub weapon: i32,
    /// Double-tap direction (`usercmd_t::doubleTap`, `DT_*`).
    #[serde(default)]
    pub double_tap: i32,
}

/// Physics tuning parameters matching W:ET `bg_pmove.c` constants and cvars.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PmoveConfig {
    /// Enable fixed-timestep command slicing for framerate-independent physics (`pmove_fixed`).
    pub pmove_fixed: bool,
    /// Fixed slice duration in milliseconds when `pmove_fixed` is enabled (clamped to `8..=33`, default `8`).
    pub pmove_msec: i32,
    /// Ground friction stopspeed floor (`100.0`).
    pub stopspeed: f32,
    /// Ground acceleration factor (`10.0`).
    pub accelerate: f32,
    /// Air acceleration factor (`1.0`, governs strafe-jumping gain).
    pub air_accelerate: f32,
    /// Ground friction coefficient (`6.0`).
    pub friction: f32,
    /// Upward jump impulse velocity (`270.0`).
    pub jump_velocity: f32,
    /// Maximum automatic stair step height (`18.0`).
    pub step_size: f32,
    /// Minimum Z normal component for walkable ground (`0.7`).
    pub min_walk_normal: f32,
    /// Prone delay flags (`g_pronedelay` / `cgs.pronedelay`, [`PRONEDELAY_TOGGLE`] ...).
    #[serde(default)]
    pub pronedelay: i32,
    /// Server disabled footsteps (`pm->noFootsteps`).
    #[serde(default)]
    pub no_footsteps: bool,
    /// Server disabled weapon clips (`pm->noWeapClips`).
    #[serde(default)]
    pub no_weap_clips: bool,
    /// Predict automatic reloads (`pmext->bAutoReload`, `cg_autoReload`).
    #[serde(default = "default_true")]
    pub auto_reload: bool,
    /// Class charge times (`pm->soldierChargeTime` ...); `-1` disables charge gating.
    #[serde(default)]
    pub charge_times: ChargeTimes,
    /// Running as client-side prediction (`CGAMEDLL` code paths, e.g. grenade fuse reset).
    #[serde(default)]
    pub client_prediction: bool,
    /// `g_fixedphysics` / `cgs.fixedphysics` (`CS_MODINFO` `fp`): no `SnapVector`, gravity
    /// fraction compensation instead (ET:Legacy default `1`).
    #[serde(default)]
    pub fixed_physics: bool,
    /// `g_fixedphysicsfps` / `cgs.fixedphysicsfps` (`CS_MODINFO` `fpv`, default `125`).
    #[serde(default = "default_fixed_physics_fps")]
    pub fixed_physics_fps: i32,
    /// `pm->skill[SK_NUM_SKILLS]` (battle sense stamina recharge, heavy weapons dexterity).
    #[serde(default)]
    pub skills: [i32; 7],
    /// `pm->activateLean` (`cg_activateLean` / `CGF_ACTIVATELEAN`).
    #[serde(default)]
    pub activate_lean: bool,
    /// Game module the server runs: picks the weapon tables and the `PmoveSingle` rules
    /// (vanilla 2.60b `etmain` vs ET:Legacy `legacy`).
    #[serde(default)]
    pub game: GameProfile,
    /// Minimum milliseconds between consecutive jumps (`PM_JUMP_DELAY`, default `850`).
    /// Mods such as ETJump set this to `0` to allow continuous bunny hopping.
    #[serde(default = "default_jump_delay_ms")]
    pub jump_delay_ms: i32,
}

fn default_fixed_physics_fps() -> i32 {
    125
}

fn default_jump_delay_ms() -> i32 {
    PM_JUMP_DELAY
}

fn default_true() -> bool {
    true
}

/// Per-team class charge-bar durations in milliseconds (`pm->*ChargeTime`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChargeTimes {
    /// `soldierChargeTime` (`SK_HEAVY_WEAPONS`).
    pub soldier: i32,
    /// `medicChargeTime` (`SK_FIRST_AID`).
    pub medic: i32,
    /// `engineerChargeTime` (`SK_EXPLOSIVES_AND_CONSTRUCTION`).
    pub engineer: i32,
    /// `ltChargeTime` (`SK_SIGNALS`).
    pub fieldops: i32,
    /// `covertopsChargeTime` (`SK_MILITARY_INTELLIGENCE_AND_SCOPED_WEAPONS`).
    pub covertops: i32,
}

impl Default for ChargeTimes {
    fn default() -> Self {
        Self {
            soldier: -1,
            medic: -1,
            engineer: -1,
            fieldops: -1,
            covertops: -1,
        }
    }
}

impl Default for PmoveConfig {
    fn default() -> Self {
        Self {
            pmove_fixed: false,
            pmove_msec: 8,
            stopspeed: 100.0,
            accelerate: 10.0,
            air_accelerate: 1.0,
            friction: 6.0,
            jump_velocity: 270.0,
            step_size: 18.0,
            min_walk_normal: 0.7,
            pronedelay: 0,
            no_footsteps: false,
            no_weap_clips: false,
            auto_reload: true,
            charge_times: ChargeTimes::default(),
            client_prediction: false,
            fixed_physics: false,
            fixed_physics_fps: default_fixed_physics_fps(),
            skills: [0; 7],
            activate_lean: false,
            game: GameProfile::Legacy,
            jump_delay_ms: PM_JUMP_DELAY,
        }
    }
}

/// Ground contact state computed by `PM_GroundTrace` for a single `pmove_single` tick.
#[derive(Debug, Clone, Copy)]
pub struct GroundState {
    /// `true` if a ground/slope plane exists directly beneath the player (even if too steep to walk).
    pub ground_plane: bool,
    /// `true` if the ground plane is walkable (`normal.z >= config.min_walk_normal`).
    pub walking: bool,
    /// Raw downward ground trace result.
    pub trace: TraceResult,
}

impl Default for GroundState {
    fn default() -> Self {
        Self {
            ground_plane: false,
            walking: false,
            trace: TraceResult::clear(Vec3::ZERO),
        }
    }
}

impl GroundState {
    /// Return the contacted ground/slope normal if `ground_plane` is set.
    #[inline]
    #[must_use]
    pub fn ground_normal(&self) -> Option<Vec3> {
        self.ground_plane.then_some(self.trace.plane_normal)
    }
}

/// Collision query interface required by `bg_pmove` (implemented by [`ClipMap`] and dynamic worlds).
pub trait PmoveWorld {
    /// `pm->trace`: sweep the player volume `[mins, maxs]` from `start` to `end` against world &
    /// dynamic colliders.
    ///
    /// ET always installs capsule traces here (`g_active.c`: `pm.trace = trap_TraceCapsule`,
    /// `cg_predict.c`: `cg_pmove.trace = CG_TraceCapsule`), and every `bg_pmove` trace —
    /// including the prone `PM_TraceLegs` / `PM_TraceHead` body traces, which are handed
    /// `pm->trace` — goes through it, so the provided implementations sweep the capsule fitted
    /// to `[mins, maxs]` ([`ClipMap::capsule_trace`]).
    fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
    ) -> TraceResult;

    /// Query combined `CONTENTS_*` flags at a single Z-up world point.
    fn point_contents(&self, point: Vec3) -> u32;
}

impl PmoveWorld for ClipMap {
    fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
    ) -> TraceResult {
        self.capsule_trace(start, end, mins, maxs, 0, content_mask)
    }

    fn point_contents(&self, point: Vec3) -> u32 {
        self.point_contents(point, 0)
    }
}

impl PmoveWorld for &ClipMap {
    fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
    ) -> TraceResult {
        (*self).capsule_trace(start, end, mins, maxs, 0, content_mask)
    }

    fn point_contents(&self, point: Vec3) -> u32 {
        (*self).point_contents(point, 0)
    }
}

/// Dynamic entity collider (inline rotated brush model OR axis-aligned temp box) for [`CompositeWorld`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DynamicEntityCollider {
    /// Axis-aligned dynamic entity bounding box (other players, crates, ammo packs).
    TempBox {
        entity_num: i32,
        origin: Vec3,
        mins: Vec3,
        maxs: Vec3,
        contents: u32,
    },
    /// Translated & rotated inline BSP brush submodel (`*1`, `*2`, doors, tanks, bridges).
    InlineModel {
        entity_num: i32,
        model_idx: usize,
        origin: Vec3,
        angles_deg: Vec3,
    },
}

/// World adapter combining a static [`ClipMap`] with a slice of dynamic entity colliders.
///
/// Its [`PmoveWorld::trace`] is ET's `CG_TraceCapsule` / `trap_TraceCapsule`: a world capsule
/// trace followed by `CG_ClipMoveToEntities(capsule = qtrue)` — capsule vs. temp box
/// ([`ClipMap::trace_temp_box_capsule`]) and capsule vs. inline model
/// ([`ClipMap::transformed_capsule_trace`]). An empty `entities` slice gives
/// `CG_TraceCapsule_World` (spectators).
pub struct CompositeWorld<'a> {
    pub clipmap: &'a ClipMap,
    pub entities: &'a [DynamicEntityCollider],
}

impl CompositeWorld<'_> {
    /// `CG_Trace`: an axial box sweep against the world and the dynamic colliders
    /// (`CG_ClipMoveToEntities(capsule = qfalse)`), as the camera traces use (third-person
    /// camera, view shake).
    #[must_use]
    pub fn box_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
    ) -> TraceResult {
        self.sweep(start, end, mins, maxs, content_mask, false)
    }

    #[allow(clippy::too_many_lines)]
    fn sweep(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
        capsule: bool,
    ) -> TraceResult {
        let mut best = if capsule {
            self.clipmap
                .capsule_trace(start, end, mins, maxs, 0, content_mask)
        } else {
            self.clipmap
                .box_trace(start, end, mins, maxs, 0, content_mask)
        };
        if best.all_solid || self.entities.is_empty() || content_mask == 0 {
            return best;
        }

        // Conservative world-space sweep AABB enclosing the traced box/capsule plus padding.
        let offset = (mins + maxs) * 0.5;
        let sym_maxs = maxs - offset;
        let sym_mins = mins - offset;
        let radius = sym_maxs.x.min(sym_maxs.z);
        let half_ext = sym_mins
            .abs()
            .max(sym_maxs.abs())
            .max(Vec3::new(radius, radius, sym_maxs.z));
        let start_c = start + offset;
        let end_c = end + offset;
        let trace_mins = start_c.min(end_c) - half_ext - Vec3::splat(2.0);
        let trace_maxs = start_c.max(end_c) + half_ext + Vec3::splat(2.0);

        for entity in self.entities {
            let mut candidate = match *entity {
                DynamicEntityCollider::TempBox {
                    entity_num,
                    origin,
                    mins: box_mins,
                    maxs: box_maxs,
                    contents,
                } => {
                    if (contents & content_mask) == 0 {
                        continue;
                    }
                    let wmin = origin + box_mins;
                    let wmax = origin + box_maxs;
                    if trace_maxs.x < wmin.x
                        || trace_mins.x > wmax.x
                        || trace_maxs.y < wmin.y
                        || trace_mins.y > wmax.y
                        || trace_maxs.z < wmin.z
                        || trace_mins.z > wmax.z
                    {
                        continue;
                    }
                    let sweep_box = if capsule {
                        ClipMap::trace_temp_box_capsule
                    } else {
                        ClipMap::trace_temp_box
                    };
                    let mut tr =
                        sweep_box(start, end, mins, maxs, origin, box_mins, box_maxs, contents);
                    if tr.fraction < 1.0 || tr.start_solid || tr.all_solid {
                        tr.entity_num = entity_num;
                    }
                    tr
                }
                DynamicEntityCollider::InlineModel {
                    entity_num,
                    model_idx,
                    origin,
                    angles_deg,
                } => {
                    match self.clipmap.model_bounds(model_idx) {
                        Some((model_mins, model_maxs)) if model_mins.cmple(model_maxs).all() => {
                            let (wmin, wmax) = conservative_model_world_bounds(
                                model_mins, model_maxs, origin, angles_deg,
                            );
                            if trace_maxs.x < wmin.x - 2.0
                                || trace_mins.x > wmax.x + 2.0
                                || trace_maxs.y < wmin.y - 2.0
                                || trace_mins.y > wmax.y + 2.0
                                || trace_maxs.z < wmin.z - 2.0
                                || trace_mins.z > wmax.z + 2.0
                            {
                                continue;
                            }
                        }
                        None if model_idx > 0 => continue,
                        _ => {}
                    }
                    let mut tr = if capsule {
                        self.clipmap.transformed_capsule_trace(
                            start,
                            end,
                            mins,
                            maxs,
                            model_idx,
                            content_mask,
                            origin,
                            angles_deg,
                        )
                    } else {
                        self.clipmap.transformed_box_trace(
                            start,
                            end,
                            mins,
                            maxs,
                            model_idx,
                            content_mask,
                            origin,
                            angles_deg,
                        )
                    };
                    if tr.fraction < 1.0 || tr.start_solid || tr.all_solid {
                        tr.entity_num = entity_num;
                    }
                    tr
                }
            };

            if candidate.all_solid {
                candidate.start_solid = true;
                return candidate;
            }
            if candidate.start_solid {
                best.start_solid = true;
            }
            if candidate.fraction < best.fraction {
                let old_start_solid = best.start_solid;
                best = candidate;
                best.start_solid |= old_start_solid;
            }
        }

        best
    }
}

impl PmoveWorld for CompositeWorld<'_> {
    fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
    ) -> TraceResult {
        self.sweep(start, end, mins, maxs, content_mask, true)
    }

    fn point_contents(&self, point: Vec3) -> u32 {
        let mut contents = self.clipmap.point_contents(point, 0);
        for entity in self.entities {
            match *entity {
                DynamicEntityCollider::TempBox {
                    origin,
                    mins,
                    maxs,
                    contents: box_contents,
                    ..
                } => {
                    if box_contents == 0 {
                        continue;
                    }
                    let wmin = origin + mins;
                    let wmax = origin + maxs;
                    if point.x >= wmin.x
                        && point.x <= wmax.x
                        && point.y >= wmin.y
                        && point.y <= wmax.y
                        && point.z >= wmin.z
                        && point.z <= wmax.z
                    {
                        contents |= box_contents;
                    }
                }
                DynamicEntityCollider::InlineModel {
                    model_idx,
                    origin,
                    angles_deg,
                    ..
                } => {
                    match self.clipmap.model_bounds(model_idx) {
                        Some((model_mins, model_maxs)) if model_mins.cmple(model_maxs).all() => {
                            let (wmin, wmax) = conservative_model_world_bounds(
                                model_mins, model_maxs, origin, angles_deg,
                            );
                            if point.x < wmin.x - 2.0
                                || point.x > wmax.x + 2.0
                                || point.y < wmin.y - 2.0
                                || point.y > wmax.y + 2.0
                                || point.z < wmin.z - 2.0
                                || point.z > wmax.z + 2.0
                            {
                                continue;
                            }
                        }
                        None if model_idx > 0 => continue,
                        _ => {}
                    }
                    contents |= self
                        .clipmap
                        .transformed_point_contents(point, model_idx, origin, angles_deg);
                }
            }
        }
        contents
    }
}

/// Round each component of `v` to the nearest integer, matching id Tech 3 / ET:Legacy `SnapVector`.
#[inline]
pub fn snap_vector(v: &mut Vec3) {
    // `Sys_SnapVector` uses `rint` (round half to even).
    v.x = normalize_zero(v.x.round_ties_even());
    v.y = normalize_zero(v.y.round_ties_even());
    v.z = normalize_zero(v.z.round_ties_even());
}

#[inline]
fn normalize_zero(x: f32) -> f32 {
    if x == 0.0 { 0.0 } else { x }
}

/// Advance player movement by a single command slice (`PmoveSingle` in `bg_pmove.c`).
#[allow(clippy::too_many_lines)]
pub fn pmove_single<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    input: &PmoveInput,
    world: &W,
    config: &PmoveConfig,
) {
    crate::bg_move::pmove_single_exact(ps, input, world, config);
}

/// Count down `pm_time`, clearing the `PMF_ALL_TIMES` flags on expiry (`PM_DropTimers`).
pub fn pm_drop_timers(ps: &mut PmovePlayerState, msec: i32) {
    if ps.pm_time != 0 {
        if msec >= ps.pm_time {
            ps.pm_flags.remove(PmFlags::ALL_TIMES);
            ps.pm_time = 0;
        } else {
            ps.pm_time -= msec;
        }
    }
}

/// The command time `Pmove` advances to for a usercmd at `server_time`.
///
/// With `pmove_fixed` this is the rounding `CG_PredictPlayerState` / `ClientThink_real` apply
/// to `cmd.serverTime` before calling `Pmove`
/// (`((serverTime + pmove_msec - 1) / pmove_msec) * pmove_msec`, `pmove_msec` clamped to
/// `8..=33`); otherwise `server_time` itself. Saved prediction states are keyed by this time.
#[must_use]
pub fn pmove_final_time(config: &PmoveConfig, server_time: i32) -> i32 {
    if config.pmove_fixed {
        let msec = config.pmove_msec.clamp(8, 33);
        server_time.saturating_add(msec - 1) / msec * msec
    } else {
        server_time
    }
}

/// Top-level `Pmove` entry point implementing `pmove_fixed` fixed-timestep command slicing
/// (`Pmove` in ET:Legacy `bg_pmove.c`).
///
/// When `config.pmove_fixed` is `true`, `input.server_time` is rounded up to a multiple of
/// `config.pmove_msec.clamp(8, 33)` ([`pmove_final_time`]) and stepped in identical fixed
/// increments, producing deterministic physics regardless of client frame rate. Without it,
/// slices are capped at 50ms like ET:Legacy (`msec > 50`).
///
/// `PM_AdjustAimSpreadScale` runs against [`PmovePlayerState::old_cmd`], the previous usercmd
/// (`cg_pmove.oldcmd = trap_GetUserCmd(cmdNum - 1)`, unrounded): before every slice on
/// ET:Legacy, once before the slice loop (with the whole command) on vanilla `etmain`; `old_cmd`
/// then becomes this command, even when no slice ran.
pub fn pmove<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    input: &PmoveInput,
    world: &W,
    config: &PmoveConfig,
) {
    let fixed_msec = config.pmove_msec.clamp(8, 33);
    let final_time = pmove_final_time(config, input.server_time);

    if final_time < ps.command_time {
        // Should not happen; the next command still sees this one as `oldcmd`.
        ps.old_cmd = Some((input.server_time, input.angles));
        return;
    }

    if final_time > ps.command_time + 1000 {
        ps.command_time = final_time - 1000;
    }

    let per_slice_aim_spread = config.game.is_legacy();
    if !per_slice_aim_spread {
        // Vanilla `Pmove`: `PM_AdjustAimSpreadScale()` once, before the slice loop, with the
        // (`pmove_fixed`-rounded) command time.
        let mut whole = *input;
        whole.server_time = final_time;
        crate::weapon::pm_adjust_aim_spread_scale(ps, &whole, config);
    }

    let mut step_input = *input;
    while ps.command_time != final_time {
        let mut msec = final_time - ps.command_time;
        if config.pmove_fixed {
            if msec > fixed_msec {
                msec = fixed_msec;
            }
        } else if msec > 50 {
            msec = 50;
        }

        step_input.server_time = ps.command_time + msec;
        if per_slice_aim_spread {
            crate::weapon::pm_adjust_aim_spread_scale(ps, &step_input, config);
        }
        crate::bg_move::pmove_single_cmd(ps, &mut step_input, world, config);

        if ps.pm_flags.contains(PmFlags::JUMP_HELD) {
            step_input.up_move = 20;
        }
    }

    ps.old_cmd = Some((input.server_time, input.angles));
}
