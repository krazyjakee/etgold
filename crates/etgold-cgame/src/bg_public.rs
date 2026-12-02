//! Raw wire-integer W:ET enum / bit constants from `q_shared.h` and `bg_public.h`, shared by
//! the cgame modules so each value is defined exactly once.

use etgold_physics::{EntityFlags, PmType, WeaponState};

use crate::predict::physics_pm_type_to_net;

// W:ET `entityType_t` constants verified against `q_shared.h` / `bg_public.h`.
/// Generic world / prop entity (`ET_GENERAL = 0`).
pub const ET_GENERAL: i32 = 0;
/// Living or downed player entity (`ET_PLAYER = 1`).
pub const ET_PLAYER: i32 = 1;
/// `ET_ITEM`.
pub const ET_ITEM: i32 = 2;
/// Missile / projectile / planted explosive (`ET_MISSILE = 3`).
pub const ET_MISSILE: i32 = 3;
/// Brush mover / door / scripted vehicle (`ET_MOVER = 4`).
pub const ET_MOVER: i32 = 4;
/// `ET_BEAM`.
pub const ET_BEAM: i32 = 5;
/// `ET_SPEAKER`.
pub const ET_SPEAKER: i32 = 7;
/// `ET_TELEPORT_TRIGGER`.
pub const ET_TELEPORT_TRIGGER: i32 = 9;
/// `ET_OID_TRIGGER`.
pub const ET_OID_TRIGGER: i32 = 12;
/// External static/animated game model (`ET_GAMEMODEL = 19`).
pub const ET_GAMEMODEL: i32 = 19;
/// `ET_FLAMEBARREL`.
pub const ET_FLAMEBARREL: i32 = 21;
/// `ET_RAMJET`.
pub const ET_RAMJET: i32 = 25;
/// `ET_CONSTRUCTIBLE`.
pub const ET_CONSTRUCTIBLE: i32 = 33;
/// Constructible objective marker (`ET_CONSTRUCTIBLE_MARKER = 34`).
pub const ET_CONSTRUCTIBLE_MARKER: i32 = 34;
/// `ET_BEAM_2` (`misc_beam`: start trajectory in `pos` / `effect1Time`, end trajectory in
/// `apos` / `effect2Time`).
pub const ET_BEAM_2: i32 = 37;
/// `ET_CORPSE`.
pub const ET_CORPSE: i32 = 41;
/// Smoke / airstrike canister marker (`ET_SMOKER = 42`; `18` is `ET_TRAP`).
pub const ET_SMOKER: i32 = 42;
/// `ET_MG42_BARREL`.
pub const ET_MG42_BARREL: i32 = 44;
/// Map script / team landmine game manager entity (`ET_GAMEMANAGER = 49`).
pub const ET_GAMEMANAGER: i32 = 49;
/// `ET_AAGUN`.
pub const ET_AAGUN: i32 = 50;
/// `ET_EBS_FIRETEAM`.
pub const ET_EBS_FIRETEAM: i32 = 57;
/// `ET_EBS_SHOUTCAST`.
pub const ET_EBS_SHOUTCAST: i32 = 58;
/// Native-only drivable multi-crew vehicle (`ET_VEHICLE = 60`, issue #58).
pub const ET_VEHICLE: i32 = etgold_net::ET_VEHICLE;

/// `EF_DEAD`.
pub const EF_DEAD: i32 = EntityFlags::DEAD.bits() as i32;
/// `EF_NONSOLID_BMODEL`: the `SOLID_BMODEL` is visible but not solid (e.g. unbuilt
/// constructibles).
pub const EF_NONSOLID_BMODEL: i32 = 0x0000_0002;
/// Entity flag bit flipped when an entity teleports so interpolation snaps instead of lerping.
pub const EF_TELEPORT_BIT: i32 = EntityFlags::TELEPORT_BIT.bits() as i32;
/// `EF_CROUCHING`.
pub const EF_CROUCHING: i32 = EntityFlags::CROUCHING.bits() as i32;
/// `EF_MG42_ACTIVE`.
pub const EF_MG42_ACTIVE: i32 = EntityFlags::MG42_ACTIVE.bits() as i32;
/// `EF_FIRING`.
pub const EF_FIRING: i32 = EntityFlags::FIRING.bits() as i32;
/// `EF_TAGCONNECT`: entity is attached to a tag on another entity (`CG_AttachBitsToTank`).
/// Players reuse the bit as `EF_MOUNTEDTANK`.
pub const EF_TAGCONNECT: i32 = EntityFlags::MOUNTEDTANK.bits() as i32;
/// `EF_MOUNTEDTANK` (same bit as [`EF_TAGCONNECT`]).
pub const EF_MOUNTEDTANK: i32 = EF_TAGCONNECT;
/// Entity flag for etpro `func_fakebrush` entities (`EF_FAKEBMODEL`): `origin2`/`angles2`
/// carry the brush mins/maxs used by capsule (player) traces in `CG_ClipMoveToEntities`.
pub const EF_FAKEBMODEL: i32 = 0x0001_0000;
/// Entity flag linking trains together (`EF_PATH_LINK`).
pub const EF_PATH_LINK: i32 = 0x0002_0000;
/// `EF_ZOOMING`: binoculars up, no fire sounds (`CG_FireWeapon`) or bullets (`CG_Bullet`).
pub const EF_ZOOMING: i32 = EntityFlags::ZOOMING.bits() as i32;
/// `EF_PRONE`.
pub const EF_PRONE: i32 = EntityFlags::PRONE.bits() as i32;
/// `EF_AAGUN_ACTIVE`.
pub const EF_AAGUN_ACTIVE: i32 = EntityFlags::AAGUN_ACTIVE.bits() as i32;

/// Wire `pm_type` of [`PmType::Dead`].
pub const PM_DEAD: i32 = physics_pm_type_to_net(PmType::Dead);
/// Wire `pm_type` of [`PmType::Freeze`].
pub const PM_FREEZE: i32 = physics_pm_type_to_net(PmType::Freeze);
/// Wire `pm_type` of [`PmType::Intermission`].
pub const PM_INTERMISSION: i32 = physics_pm_type_to_net(PmType::Intermission);

/// `weaponstate_t::WEAPON_RAISING`.
pub const WEAPON_RAISING: i32 = WeaponState::Raising as i32;
/// `weaponstate_t::WEAPON_DROPPING`.
pub const WEAPON_DROPPING: i32 = WeaponState::Dropping as i32;
/// `weaponstate_t::WEAPON_DROPPING_TORELOAD`.
pub const WEAPON_DROPPING_TORELOAD: i32 = WeaponState::DroppingToReload as i32;
/// `weaponstate_t::WEAPON_FIRING`.
pub const WEAPON_FIRING: i32 = WeaponState::Firing as i32;
/// `weaponstate_t::WEAPON_FIRINGALT`.
pub const WEAPON_FIRINGALT: i32 = WeaponState::FiringAlt as i32;
/// `weaponstate_t::WEAPON_RELOADING`.
pub const WEAPON_RELOADING: i32 = WeaponState::Reloading as i32;

/// `statIndex_t::STAT_DEAD_YAW`.
pub const STAT_DEAD_YAW: usize = 2;
/// `statIndex_t::STAT_ANTIWARP_DELAY`.
pub const STAT_ANTIWARP_DELAY: usize = 9;
/// `persEnum_t::PERS_SPAWN_COUNT`.
pub const PERS_SPAWN_COUNT: usize = 4;

// ET:Legacy `powerup_t` slots (snapshots are normalised to this numbering, see
// `GameProfile::powerup_index_from_wire`); also the bit index in `entityState_t.powerups`.
/// `PW_INVULNERABLE`.
pub const PW_INVULNERABLE: usize = 1;
/// `PW_OPS_DISGUISED`.
pub const PW_OPS_DISGUISED: usize = 7;
/// `PW_OPS_CLASS_1`: first of the three disguise-class bits (`PW_OPS_CLASS_1..3`).
pub const PW_OPS_CLASS_1: usize = 8;
