//! `entityStateFields[]` / `playerStateFields[]` netfield tables (`qcommon/msg.c`).

use super::{ANIM_BITS, GENTITYNUM_BITS};

/// Descriptor for a single delta-compressed network field (`netField_t`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetFieldSpec {
    /// Field name matching `qcommon/msg.c`.
    pub name: &'static str,
    /// Bit width (`0` = float, negative = signed integer, positive = unsigned integer).
    pub bits: i32,
}

/// Exact 71-entry `entityStateFields[]` table from Wolfenstein: ET 2.60b / ET:Legacy `qcommon/msg.c`.
pub const ENTITY_STATE_FIELDS: [NetFieldSpec; 71] = [
    NetFieldSpec {
        name: "eType",
        bits: 8,
    },
    NetFieldSpec {
        name: "eFlags",
        bits: 24,
    },
    NetFieldSpec {
        name: "pos.trType",
        bits: 8,
    },
    NetFieldSpec {
        name: "pos.trTime",
        bits: 32,
    },
    NetFieldSpec {
        name: "pos.trDuration",
        bits: 32,
    },
    NetFieldSpec {
        name: "pos.trBase[0]",
        bits: 0,
    },
    NetFieldSpec {
        name: "pos.trBase[1]",
        bits: 0,
    },
    NetFieldSpec {
        name: "pos.trBase[2]",
        bits: 0,
    },
    NetFieldSpec {
        name: "pos.trDelta[0]",
        bits: 0,
    },
    NetFieldSpec {
        name: "pos.trDelta[1]",
        bits: 0,
    },
    NetFieldSpec {
        name: "pos.trDelta[2]",
        bits: 0,
    },
    NetFieldSpec {
        name: "apos.trType",
        bits: 8,
    },
    NetFieldSpec {
        name: "apos.trTime",
        bits: 32,
    },
    NetFieldSpec {
        name: "apos.trDuration",
        bits: 32,
    },
    NetFieldSpec {
        name: "apos.trBase[0]",
        bits: 0,
    },
    NetFieldSpec {
        name: "apos.trBase[1]",
        bits: 0,
    },
    NetFieldSpec {
        name: "apos.trBase[2]",
        bits: 0,
    },
    NetFieldSpec {
        name: "apos.trDelta[0]",
        bits: 0,
    },
    NetFieldSpec {
        name: "apos.trDelta[1]",
        bits: 0,
    },
    NetFieldSpec {
        name: "apos.trDelta[2]",
        bits: 0,
    },
    NetFieldSpec {
        name: "time",
        bits: 32,
    },
    NetFieldSpec {
        name: "time2",
        bits: 32,
    },
    NetFieldSpec {
        name: "origin[0]",
        bits: 0,
    },
    NetFieldSpec {
        name: "origin[1]",
        bits: 0,
    },
    NetFieldSpec {
        name: "origin[2]",
        bits: 0,
    },
    NetFieldSpec {
        name: "origin2[0]",
        bits: 0,
    },
    NetFieldSpec {
        name: "origin2[1]",
        bits: 0,
    },
    NetFieldSpec {
        name: "origin2[2]",
        bits: 0,
    },
    NetFieldSpec {
        name: "angles[0]",
        bits: 0,
    },
    NetFieldSpec {
        name: "angles[1]",
        bits: 0,
    },
    NetFieldSpec {
        name: "angles[2]",
        bits: 0,
    },
    NetFieldSpec {
        name: "angles2[0]",
        bits: 0,
    },
    NetFieldSpec {
        name: "angles2[1]",
        bits: 0,
    },
    NetFieldSpec {
        name: "angles2[2]",
        bits: 0,
    },
    NetFieldSpec {
        name: "otherEntityNum",
        bits: GENTITYNUM_BITS,
    },
    NetFieldSpec {
        name: "otherEntityNum2",
        bits: GENTITYNUM_BITS,
    },
    NetFieldSpec {
        name: "groundEntityNum",
        bits: GENTITYNUM_BITS,
    },
    NetFieldSpec {
        name: "loopSound",
        bits: 8,
    },
    NetFieldSpec {
        name: "constantLight",
        bits: 32,
    },
    NetFieldSpec {
        name: "dl_intensity",
        bits: 32,
    },
    NetFieldSpec {
        name: "modelindex",
        bits: 9,
    },
    NetFieldSpec {
        name: "modelindex2",
        bits: 9,
    },
    NetFieldSpec {
        name: "frame",
        bits: 16,
    },
    NetFieldSpec {
        name: "clientNum",
        bits: 8,
    },
    NetFieldSpec {
        name: "solid",
        bits: 24,
    },
    NetFieldSpec {
        name: "event",
        bits: 10,
    },
    NetFieldSpec {
        name: "eventParm",
        bits: 8,
    },
    NetFieldSpec {
        name: "eventSequence",
        bits: 8,
    },
    NetFieldSpec {
        name: "events[0]",
        bits: 8,
    },
    NetFieldSpec {
        name: "events[1]",
        bits: 8,
    },
    NetFieldSpec {
        name: "events[2]",
        bits: 8,
    },
    NetFieldSpec {
        name: "events[3]",
        bits: 8,
    },
    NetFieldSpec {
        name: "eventParms[0]",
        bits: 8,
    },
    NetFieldSpec {
        name: "eventParms[1]",
        bits: 8,
    },
    NetFieldSpec {
        name: "eventParms[2]",
        bits: 8,
    },
    NetFieldSpec {
        name: "eventParms[3]",
        bits: 8,
    },
    NetFieldSpec {
        name: "powerups",
        bits: 16,
    },
    NetFieldSpec {
        name: "weapon",
        bits: 8,
    },
    NetFieldSpec {
        name: "legsAnim",
        bits: ANIM_BITS,
    },
    NetFieldSpec {
        name: "torsoAnim",
        bits: ANIM_BITS,
    },
    NetFieldSpec {
        name: "density",
        bits: 10,
    },
    NetFieldSpec {
        name: "dmgFlags",
        bits: 32,
    },
    NetFieldSpec {
        name: "onFireStart",
        bits: 32,
    },
    NetFieldSpec {
        name: "onFireEnd",
        bits: 32,
    },
    NetFieldSpec {
        name: "nextWeapon",
        bits: 8,
    },
    NetFieldSpec {
        name: "teamNum",
        bits: 8,
    },
    NetFieldSpec {
        name: "effect1Time",
        bits: 32,
    },
    NetFieldSpec {
        name: "effect2Time",
        bits: 32,
    },
    NetFieldSpec {
        name: "effect3Time",
        bits: 32,
    },
    NetFieldSpec {
        name: "animMovetype",
        bits: 4,
    },
    NetFieldSpec {
        name: "aiState",
        bits: 2,
    },
];

/// Exact 77-entry `playerStateFields[]` table from Wolfenstein: ET 2.60b / ET:Legacy `qcommon/msg.c`.
pub const PLAYER_STATE_FIELDS: [NetFieldSpec; 77] = [
    NetFieldSpec {
        name: "commandTime",
        bits: 32,
    },
    NetFieldSpec {
        name: "pm_type",
        bits: 8,
    },
    NetFieldSpec {
        name: "bobCycle",
        bits: 8,
    },
    NetFieldSpec {
        name: "pm_flags",
        bits: 16,
    },
    NetFieldSpec {
        name: "pm_time",
        bits: -16,
    },
    NetFieldSpec {
        name: "origin[0]",
        bits: 0,
    },
    NetFieldSpec {
        name: "origin[1]",
        bits: 0,
    },
    NetFieldSpec {
        name: "origin[2]",
        bits: 0,
    },
    NetFieldSpec {
        name: "velocity[0]",
        bits: 0,
    },
    NetFieldSpec {
        name: "velocity[1]",
        bits: 0,
    },
    NetFieldSpec {
        name: "velocity[2]",
        bits: 0,
    },
    NetFieldSpec {
        name: "weaponTime",
        bits: -16,
    },
    NetFieldSpec {
        name: "weaponDelay",
        bits: -16,
    },
    NetFieldSpec {
        name: "grenadeTimeLeft",
        bits: -16,
    },
    NetFieldSpec {
        name: "gravity",
        bits: 16,
    },
    NetFieldSpec {
        name: "leanf",
        bits: 0,
    },
    NetFieldSpec {
        name: "speed",
        bits: 16,
    },
    NetFieldSpec {
        name: "delta_angles[0]",
        bits: 16,
    },
    NetFieldSpec {
        name: "delta_angles[1]",
        bits: 16,
    },
    NetFieldSpec {
        name: "delta_angles[2]",
        bits: 16,
    },
    NetFieldSpec {
        name: "groundEntityNum",
        bits: GENTITYNUM_BITS,
    },
    NetFieldSpec {
        name: "legsTimer",
        bits: 16,
    },
    NetFieldSpec {
        name: "torsoTimer",
        bits: 16,
    },
    NetFieldSpec {
        name: "legsAnim",
        bits: ANIM_BITS,
    },
    NetFieldSpec {
        name: "torsoAnim",
        bits: ANIM_BITS,
    },
    NetFieldSpec {
        name: "movementDir",
        bits: 8,
    },
    NetFieldSpec {
        name: "eFlags",
        bits: 24,
    },
    NetFieldSpec {
        name: "eventSequence",
        bits: 8,
    },
    NetFieldSpec {
        name: "events[0]",
        bits: 8,
    },
    NetFieldSpec {
        name: "events[1]",
        bits: 8,
    },
    NetFieldSpec {
        name: "events[2]",
        bits: 8,
    },
    NetFieldSpec {
        name: "events[3]",
        bits: 8,
    },
    NetFieldSpec {
        name: "eventParms[0]",
        bits: 8,
    },
    NetFieldSpec {
        name: "eventParms[1]",
        bits: 8,
    },
    NetFieldSpec {
        name: "eventParms[2]",
        bits: 8,
    },
    NetFieldSpec {
        name: "eventParms[3]",
        bits: 8,
    },
    NetFieldSpec {
        name: "clientNum",
        bits: 8,
    },
    NetFieldSpec {
        name: "weapons[0]",
        bits: 32,
    },
    NetFieldSpec {
        name: "weapons[1]",
        bits: 32,
    },
    NetFieldSpec {
        name: "weapon",
        bits: 7,
    },
    NetFieldSpec {
        name: "weaponstate",
        bits: 4,
    },
    NetFieldSpec {
        name: "weapAnim",
        bits: 10,
    },
    NetFieldSpec {
        name: "viewangles[0]",
        bits: 0,
    },
    NetFieldSpec {
        name: "viewangles[1]",
        bits: 0,
    },
    NetFieldSpec {
        name: "viewangles[2]",
        bits: 0,
    },
    NetFieldSpec {
        name: "viewheight",
        bits: -8,
    },
    NetFieldSpec {
        name: "damageEvent",
        bits: 8,
    },
    NetFieldSpec {
        name: "damageYaw",
        bits: 8,
    },
    NetFieldSpec {
        name: "damagePitch",
        bits: 8,
    },
    NetFieldSpec {
        name: "damageCount",
        bits: 8,
    },
    NetFieldSpec {
        name: "mins[0]",
        bits: 0,
    },
    NetFieldSpec {
        name: "mins[1]",
        bits: 0,
    },
    NetFieldSpec {
        name: "mins[2]",
        bits: 0,
    },
    NetFieldSpec {
        name: "maxs[0]",
        bits: 0,
    },
    NetFieldSpec {
        name: "maxs[1]",
        bits: 0,
    },
    NetFieldSpec {
        name: "maxs[2]",
        bits: 0,
    },
    NetFieldSpec {
        name: "crouchMaxZ",
        bits: 0,
    },
    NetFieldSpec {
        name: "crouchViewHeight",
        bits: 0,
    },
    NetFieldSpec {
        name: "standViewHeight",
        bits: 0,
    },
    NetFieldSpec {
        name: "deadViewHeight",
        bits: 0,
    },
    NetFieldSpec {
        name: "runSpeedScale",
        bits: 0,
    },
    NetFieldSpec {
        name: "sprintSpeedScale",
        bits: 0,
    },
    NetFieldSpec {
        name: "crouchSpeedScale",
        bits: 0,
    },
    NetFieldSpec {
        name: "friction",
        bits: 0,
    },
    NetFieldSpec {
        name: "viewlocked",
        bits: 8,
    },
    NetFieldSpec {
        name: "viewlocked_entNum",
        bits: 16,
    },
    NetFieldSpec {
        name: "nextWeapon",
        bits: 8,
    },
    NetFieldSpec {
        name: "teamNum",
        bits: 8,
    },
    NetFieldSpec {
        name: "onFireStart",
        bits: 32,
    },
    NetFieldSpec {
        name: "curWeapHeat",
        bits: 8,
    },
    NetFieldSpec {
        name: "aimSpreadScale",
        bits: 8,
    },
    NetFieldSpec {
        name: "serverCursorHint",
        bits: 8,
    },
    NetFieldSpec {
        name: "serverCursorHintVal",
        bits: 8,
    },
    NetFieldSpec {
        name: "classWeaponTime",
        bits: 32,
    },
    NetFieldSpec {
        name: "identifyClient",
        bits: 8,
    },
    NetFieldSpec {
        name: "identifyClientHealth",
        bits: 8,
    },
    NetFieldSpec {
        name: "aiState",
        bits: 2,
    },
];
