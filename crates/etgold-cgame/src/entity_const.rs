//! Canonical Wolfenstein: Enemy Territory entity type, flag, stat, persistant, powerup, and team
//! constants (`bg_public.h` / `q_shared.h`).
//!
//! Shared across `etgold-cgame` and `etgold-client` so raw protocol IDs are defined in one place.

/// General / miscellaneous entity (`ET_GENERAL = 0`).
pub const ET_GENERAL: i32 = 0;
/// Living or downed player entity (`ET_PLAYER = 1`).
pub const ET_PLAYER: i32 = 1;
/// Pickup or dropped item entity (`ET_ITEM = 2`).
pub const ET_ITEM: i32 = 2;
/// Projectile, grenade, dynamite, satchel, or landmine (`ET_MISSILE = 3`).
pub const ET_MISSILE: i32 = 3;
/// Brush mover, door, or scripted vehicle (`ET_MOVER = 4`).
pub const ET_MOVER: i32 = 4;
/// Rope or rail beam (`ET_BEAM = 5`).
pub const ET_BEAM: i32 = 5;
/// Portal surface (`ET_PORTAL = 6`).
pub const ET_PORTAL: i32 = 6;
/// Scripted or ambient speaker (`ET_SPEAKER = 7`).
pub const ET_SPEAKER: i32 = 7;
/// Push trigger (`ET_PUSH_TRIGGER = 8`).
pub const ET_PUSH_TRIGGER: i32 = 8;
/// Teleport trigger (`ET_TELEPORT_TRIGGER = 9`).
pub const ET_TELEPORT_TRIGGER: i32 = 9;
/// Invisible non-drawn entity (`ET_INVISIBLE = 10`).
pub const ET_INVISIBLE: i32 = 10;
/// Concussive trigger (`ET_CONCUSSIVE_TRIGGER = 11`).
pub const ET_CONCUSSIVE_TRIGGER: i32 = 11;
/// Objective info trigger (`ET_OID_TRIGGER = 12`).
pub const ET_OID_TRIGGER: i32 = 12;
/// Explosive objective command-map indicator (`ET_EXPLOSIVE_INDICATOR = 13`).
pub const ET_EXPLOSIVE_INDICATOR: i32 = 13;
/// Breakable brush or model (`ET_EXPLOSIVE = 14`).
pub const ET_EXPLOSIVE: i32 = 14;
/// Spotlight effect entity (`ET_EF_SPOTLIGHT = 15`).
pub const ET_EF_SPOTLIGHT: i32 = 15;
/// Alarm box entity (`ET_ALARMBOX = 16`).
pub const ET_ALARMBOX: i32 = 16;
/// Dynamic or scripted corona (`ET_CORONA = 17`).
pub const ET_CORONA: i32 = 17;
/// Trap entity (`ET_TRAP = 18`).
pub const ET_TRAP: i32 = 18;
/// External static or animated map model (`ET_GAMEMODEL = 19`).
pub const ET_GAMEMODEL: i32 = 19;
/// Footlocker entity (`ET_FOOTLOCKER = 20`).
pub const ET_FOOTLOCKER: i32 = 20;
/// Burning barrel (`ET_FLAMEBARREL = 21`).
pub const ET_FLAMEBARREL: i32 = 21;
/// First-person parts entity (`ET_FP_PARTS = 22`).
pub const ET_FP_PARTS: i32 = 22;
/// Fire column (`ET_FIRE_COLUMN = 23`).
pub const ET_FIRE_COLUMN: i32 = 23;
/// Fire column smoke (`ET_FIRE_COLUMN_SMOKE = 24`).
pub const ET_FIRE_COLUMN_SMOKE: i32 = 24;
/// Ramjet flame jet (`ET_RAMJET = 25`).
pub const ET_RAMJET: i32 = 25;
/// Flamethrower flame chunk (`ET_FLAMETHROWER_CHUNK = 26`).
pub const ET_FLAMETHROWER_CHUNK: i32 = 26;
/// Explosion debris part (`ET_EXPLO_PART = 27`).
pub const ET_EXPLO_PART: i32 = 27;
/// Destructible prop (`ET_PROP = 28`).
pub const ET_PROP: i32 = 28;
/// AI effect entity (`ET_AI_EFFECT = 29`).
pub const ET_AI_EFFECT: i32 = 29;
/// Scripted camera (`ET_CAMERA = 30`).
pub const ET_CAMERA: i32 = 30;
/// Scaled brush mover (`ET_MOVERSCALED = 31`).
pub const ET_MOVERSCALED: i32 = 31;
/// Constructible objective command-map indicator (`ET_CONSTRUCTIBLE_INDICATOR = 32`).
pub const ET_CONSTRUCTIBLE_INDICATOR: i32 = 32;
/// Constructible brush entity (`ET_CONSTRUCTIBLE = 33`).
pub const ET_CONSTRUCTIBLE: i32 = 33;
/// Constructible objective marker (`ET_CONSTRUCTIBLE_MARKER = 34`).
pub const ET_CONSTRUCTIBLE_MARKER: i32 = 34;
/// Bomb entity (`ET_BOMB = 35`).
pub const ET_BOMB: i32 = 35;
/// Waypoint entity (`ET_WAYPOINT = 36`).
pub const ET_WAYPOINT: i32 = 36;
/// `misc_beam` with animated start/end trajectories (`ET_BEAM_2 = 37`).
pub const ET_BEAM_2: i32 = 37;
/// Active tank command-map indicator (`ET_TANK_INDICATOR = 38`).
pub const ET_TANK_INDICATOR: i32 = 38;
/// Disabled tank command-map indicator (`ET_TANK_INDICATOR_DEAD = 39`).
pub const ET_TANK_INDICATOR_DEAD: i32 = 39;
/// Bot goal indicator (`ET_BOTGOAL_INDICATOR = 40`).
pub const ET_BOTGOAL_INDICATOR: i32 = 40;
/// Dead or revivable player body (`ET_CORPSE = 41`).
pub const ET_CORPSE: i32 = 41;
/// Smoke plume / airstrike canister emitter (`ET_SMOKER = 42`).
pub const ET_SMOKER: i32 = 42;
/// Temporary head attachment (`ET_TEMPHEAD = 43`).
pub const ET_TEMPHEAD: i32 = 43;
/// Mounted MG42 barrel (`ET_MG42_BARREL = 44`).
pub const ET_MG42_BARREL: i32 = 44;
/// Temporary legs attachment (`ET_TEMPLEGS = 45`).
pub const ET_TEMPLEGS: i32 = 45;
/// Trigger multiple (`ET_TRIGGER_MULTIPLE = 46`).
pub const ET_TRIGGER_MULTIPLE: i32 = 46;
/// Flag-only trigger (`ET_TRIGGER_FLAGONLY = 47`).
pub const ET_TRIGGER_FLAGONLY: i32 = 47;
/// Flag-only multiple trigger (`ET_TRIGGER_FLAGONLY_MULTIPLE = 48`).
pub const ET_TRIGGER_FLAGONLY_MULTIPLE: i32 = 48;
/// Map script / team landmine game manager (`ET_GAMEMANAGER = 49`).
pub const ET_GAMEMANAGER: i32 = 49;
/// Anti-aircraft gun (`ET_AAGUN = 50`).
pub const ET_AAGUN: i32 = 50;
/// Health cabinet stand (`ET_CABINET_H = 51`).
pub const ET_CABINET_H: i32 = 51;
/// Ammo cabinet stand (`ET_CABINET_A = 52`).
pub const ET_CABINET_A: i32 = 52;
/// Health supply trigger (`ET_HEALER = 53`).
pub const ET_HEALER: i32 = 53;
/// Ammo supply trigger (`ET_SUPPLIER = 54`).
pub const ET_SUPPLIER: i32 = 54;
/// Bot landmine hint (`ET_LANDMINE_HINT = 55`).
pub const ET_LANDMINE_HINT: i32 = 55;
/// Bot attractor hint (`ET_ATTRACTOR_HINT = 56`).
pub const ET_ATTRACTOR_HINT: i32 = 56;
/// Vanilla bot sniper hint (`ET_SNIPER_HINT = 57`).
pub const ET_SNIPER_HINT: i32 = 57;
/// ET:Legacy fireteam EBS entity (reuses slot `57`).
pub const ET_EBS_FIRETEAM: i32 = 57;
/// Vanilla bot landmine-spot hint (`ET_LANDMINESPOT_HINT = 58`).
pub const ET_LANDMINESPOT_HINT: i32 = 58;
/// ET:Legacy shoutcast EBS entity (reuses slot `58`).
pub const ET_EBS_SHOUTCAST: i32 = 58;
/// Command-map marker (`ET_COMMANDMAP_MARKER = 59`).
pub const ET_COMMANDMAP_MARKER: i32 = 59;
/// Wolf objective entity (`ET_WOLF_OBJECTIVE = 60`).
pub const ET_WOLF_OBJECTIVE: i32 = 60;
/// ET:Legacy airstrike plane (`61`; on vanilla 2.60b `61` is [`ET_EVENTS_ETMAIN`]).
pub const ET_AIRSTRIKE_PLANE: i32 = 61;
/// Base `ET_EVENTS` for vanilla `etmain` 2.60b (`eType = ET_EVENTS + event`).
pub const ET_EVENTS_ETMAIN: i32 = 61;
/// Base `ET_EVENTS` for ET:Legacy (`ET_AIRSTRIKE_PLANE` occupies `61`).
pub const ET_EVENTS_LEGACY: i32 = 62;
/// Canonical internal `ET_EVENTS` base (normalized snapshots use ET:Legacy numbering).
pub const ET_EVENTS: i32 = ET_EVENTS_LEGACY;

/// Entity is dead (`EF_DEAD`).
pub const EF_DEAD: i32 = 0x0000_0001;
/// Brush model is visible but non-solid (`EF_NONSOLID_BMODEL`).
pub const EF_NONSOLID_BMODEL: i32 = 0x0000_0002;
/// Toggled on teleport to skip trajectory interpolation (`EF_TELEPORT_BIT`).
pub const EF_TELEPORT_BIT: i32 = 0x0000_0004;
/// Player is ready in warmup/intermission (`EF_READY`).
pub const EF_READY: i32 = 0x0000_0008;
/// Player is crouching (`EF_CROUCHING`).
pub const EF_CROUCHING: i32 = 0x0000_0010;
/// Player is operating a fixed MG42 (`EF_MG42_ACTIVE`).
pub const EF_MG42_ACTIVE: i32 = 0x0000_0020;
/// Entity should not be drawn (`EF_NODRAW`).
pub const EF_NODRAW: i32 = 0x0000_0040;
/// Entity is firing (`EF_FIRING`).
pub const EF_FIRING: i32 = 0x0000_0080;
/// Dropped item spins in place (`EF_SPINNING`; shares bit with `EF_BREATH`/`EF_INHERITSHADER`).
pub const EF_SPINNING: i32 = 0x0000_0100;
/// Cold breath puff flag (`EF_BREATH`).
pub const EF_BREATH: i32 = 0x0000_0100;
/// Player has chat prompt open (`EF_TALK`).
pub const EF_TALK: i32 = 0x0000_0200;
/// Player has a connection problem (`EF_CONNECTION`).
pub const EF_CONNECTION: i32 = 0x0000_0400;
/// Heavy black smoke trail (`EF_SMOKINGBLACK`).
pub const EF_SMOKINGBLACK: i32 = 0x0000_0800;
/// Helmet was shot off (`EF_HEADSHOT`).
pub const EF_HEADSHOT: i32 = 0x0000_1000;
/// Light smoke trail (`EF_SMOKING`).
pub const EF_SMOKING: i32 = 0x0000_2000;
/// Player already cast a vote (`EF_VOTED`).
pub const EF_VOTED: i32 = 0x0000_4000;
/// Attached to another entity's tag via `CS_TAGCONNECTS` (`EF_TAGCONNECT`).
pub const EF_TAGCONNECT: i32 = 0x0000_8000;
/// Mounted on a tank MG (`EF_MOUNTEDTANK`, aliases [`EF_TAGCONNECT`]).
pub const EF_MOUNTEDTANK: i32 = 0x0000_8000;
/// Etpro `func_fakebrush` collider (`EF_FAKEBMODEL`).
pub const EF_FAKEBMODEL: i32 = 0x0001_0000;
/// Train linked along spline path (`EF_PATH_LINK`).
pub const EF_PATH_LINK: i32 = 0x0002_0000;
/// Zoomed with binoculars (`EF_ZOOMING`).
pub const EF_ZOOMING: i32 = 0x0004_0000;
/// Lying prone (`EF_PRONE`).
pub const EF_PRONE: i32 = 0x0008_0000;
/// Crawling while prone (`EF_PRONE_MOVING`).
pub const EF_PRONE_MOVING: i32 = 0x0010_0000;
/// Viewing through a scripted camera (`EF_VIEWING_CAMERA`).
pub const EF_VIEWING_CAMERA: i32 = 0x0020_0000;
/// Operating an AA gun (`EF_AAGUN_ACTIVE`).
pub const EF_AAGUN_ACTIVE: i32 = 0x0040_0000;
/// Entity is in motion (`EF_MOTION`).
pub const EF_MOTION: i32 = 0x0080_0000;

/// Sentinel `entityState_t::solid` value for inline BSP brush submodels (`SOLID_BMODEL`).
pub const SOLID_BMODEL: i32 = 0x00ff_ffff;
/// `entState_t::STATE_UNDERCONSTRUCTION` (networked in `entityState_t::powerups`).
pub const STATE_UNDERCONSTRUCTION: i32 = 2;

/// Current health (`STAT_HEALTH`).
pub const STAT_HEALTH: usize = 0;
/// Keys / items bitmask (`STAT_KEYS`).
pub const STAT_KEYS: usize = 1;
/// Yaw to face killer when dead (`STAT_DEAD_YAW`).
pub const STAT_DEAD_YAW: usize = 2;
/// Maximum health (`STAT_MAX_HEALTH`).
pub const STAT_MAX_HEALTH: usize = 3;
/// Player class (`PC_*`, `STAT_PLAYER_CLASS`).
pub const STAT_PLAYER_CLASS: usize = 4;
/// Total XP (`STAT_XP`).
pub const STAT_XP: usize = 5;
/// Player-state flags bitmask (`STAT_PS_FLAGS`).
pub const STAT_PS_FLAGS: usize = 6;
/// Remaining breath underwater in ms (`STAT_AIRLEFT`).
pub const STAT_AIRLEFT: usize = 7;
/// Remaining sprint stamina in ms (`STAT_SPRINTTIME`).
pub const STAT_SPRINTTIME: usize = 8;
/// Antiwarp delay in ms (`STAT_ANTIWARP_DELAY`).
pub const STAT_ANTIWARP_DELAY: usize = 9;

/// Lean-left bit inside `ps.stats[STAT_PS_FLAGS]` (`STAT_LEAN_LEFT`).
pub const STAT_LEAN_LEFT: i32 = 0x0000_0001;
/// Lean-right bit inside `ps.stats[STAT_PS_FLAGS]` (`STAT_LEAN_RIGHT`).
pub const STAT_LEAN_RIGHT: i32 = 0x0000_0002;

/// Player score (`PERS_SCORE`).
pub const PERS_SCORE: usize = 0;
/// Total hits (`PERS_HITS`).
pub const PERS_HITS: usize = 1;
/// Military rank (`PERS_RANK`).
pub const PERS_RANK: usize = 2;
/// Team ID (`TEAM_*`, `PERS_TEAM`).
pub const PERS_TEAM: usize = 3;
/// Incremented on every spawn (`PERS_SPAWN_COUNT`).
pub const PERS_SPAWN_COUNT: usize = 4;
/// Last attacker client number (`PERS_ATTACKER`).
pub const PERS_ATTACKER: usize = 5;
/// Number of times killed (`PERS_KILLED`).
pub const PERS_KILLED: usize = 6;
/// Remaining LMS/campaign respawns (`PERS_RESPAWNS_LEFT`).
pub const PERS_RESPAWNS_LEFT: usize = 7;
/// Spawn penalty (`PERS_RESPAWNS_PENALTY`).
pub const PERS_RESPAWNS_PENALTY: usize = 8;
/// Revive counter (`PERS_REVIVE_COUNT`).
pub const PERS_REVIVE_COUNT: usize = 9;
/// Heavy weapon use mode (`PERS_HWEAPON_USE`).
pub const PERS_HWEAPON_USE: usize = 12;
/// Wolf kick counter (`PERS_WOLFKICK`).
pub const PERS_WOLFKICK: usize = 13;

/// No powerup (`PW_NONE`).
pub const PW_NONE: usize = 0;
/// Spawn-shield invulnerability (`PW_INVULNERABLE`).
pub const PW_INVULNERABLE: usize = 1;
/// On fire (`PW_FIRE`).
pub const PW_FIRE: usize = 2;
/// Electric damage (`PW_ELECTRIC`).
pub const PW_ELECTRIC: usize = 3;
/// Unlimited sprint stamina (`PW_NOFATIGUE`).
pub const PW_NOFATIGUE: usize = 4;
/// Carrying Axis objective/flag (`PW_REDFLAG`).
pub const PW_REDFLAG: usize = 5;
/// Carrying Allied objective/flag (`PW_BLUEFLAG`).
pub const PW_BLUEFLAG: usize = 6;
/// Covert Ops disguised in enemy uniform (`PW_OPS_DISGUISED`).
pub const PW_OPS_DISGUISED: usize = 7;
/// Disguised class bit 0 (`PW_OPS_CLASS_1`).
pub const PW_OPS_CLASS_1: usize = 8;
/// Disguised class bit 1 (`PW_OPS_CLASS_2`).
pub const PW_OPS_CLASS_2: usize = 9;
/// Disguised class bit 2 (`PW_OPS_CLASS_3`).
pub const PW_OPS_CLASS_3: usize = 10;
/// Medic adrenaline active (`PW_ADRENALINE`).
pub const PW_ADRENALINE: usize = 11;
/// Screen blackout (`PW_BLACKOUT`).
pub const PW_BLACKOUT: usize = 12;
/// Multiview merged client bitmask (`PW_MVCLIENTLIST`).
pub const PW_MVCLIENTLIST: usize = 15;

/// Unassigned / free team (`TEAM_FREE`).
pub const TEAM_FREE: i32 = 0;
/// Axis team (`TEAM_AXIS`).
pub const TEAM_AXIS: i32 = 1;
/// Allied team (`TEAM_ALLIES`).
pub const TEAM_ALLIES: i32 = 2;
/// Spectator team (`TEAM_SPECTATOR`).
pub const TEAM_SPECTATOR: i32 = 3;

#[cfg(test)]
mod tests {
    use super::*;
    use etgold_physics::EntityFlags;

    #[test]
    fn constants_match_etgold_physics() {
        assert_eq!(STAT_HEALTH, etgold_physics::STAT_HEALTH);
        assert_eq!(STAT_KEYS, etgold_physics::STAT_KEYS);
        assert_eq!(STAT_PLAYER_CLASS, etgold_physics::STAT_PLAYER_CLASS);
        assert_eq!(STAT_AIRLEFT, etgold_physics::STAT_AIRLEFT);
        assert_eq!(STAT_SPRINTTIME, etgold_physics::STAT_SPRINTTIME);
        assert_eq!(PERS_TEAM, etgold_physics::PERS_TEAM);
        assert_eq!(PERS_HWEAPON_USE, etgold_physics::PERS_HWEAPON_USE);
        assert_eq!(PW_ADRENALINE, etgold_physics::PW_ADRENALINE);
        assert_eq!(TEAM_SPECTATOR, etgold_physics::TEAM_SPECTATOR);

        assert_eq!(EF_DEAD, EntityFlags::DEAD.bits() as i32);
        assert_eq!(EF_TELEPORT_BIT, EntityFlags::TELEPORT_BIT.bits() as i32);
        assert_eq!(EF_CROUCHING, EntityFlags::CROUCHING.bits() as i32);
        assert_eq!(EF_MG42_ACTIVE, EntityFlags::MG42_ACTIVE.bits() as i32);
        assert_eq!(EF_FIRING, EntityFlags::FIRING.bits() as i32);
        assert_eq!(EF_TALK, EntityFlags::TALK.bits() as i32);
        assert_eq!(EF_MOUNTEDTANK, EntityFlags::MOUNTEDTANK.bits() as i32);
        assert_eq!(EF_ZOOMING, EntityFlags::ZOOMING.bits() as i32);
        assert_eq!(EF_PRONE, EntityFlags::PRONE.bits() as i32);
        assert_eq!(EF_PRONE_MOVING, EntityFlags::PRONE_MOVING.bits() as i32);
        assert_eq!(EF_AAGUN_ACTIVE, EntityFlags::AAGUN_ACTIVE.bits() as i32);
    }
}
