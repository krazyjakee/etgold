//! `CG_TouchTriggerPrediction` trigger volumes.

use super::*;

/// An objective / constructible trigger volume (`CG_TouchTriggerPrediction`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TriggerVolume {
    /// Entity number.
    pub entity_num: i32,
    /// `entityType_t`.
    pub e_type: i32,
    /// World-space bounds minimum (model bounds + lerp origin).
    pub mins: Vec3,
    /// World-space bounds maximum.
    pub maxs: Vec3,
    /// `ET_CONSTRUCTIBLE` already built (`aiState`); skipped.
    pub constructed: bool,
}

/// Whether `ps` is eligible to touch objective / constructible triggers
/// (`CG_TouchTriggerPrediction`).
#[inline]
pub(crate) fn can_touch_triggers(ps: &PlayerState) -> bool {
    if ps.stats[STAT_HEALTH] <= 0 {
        return false;
    }
    let spectator =
        ps.pm_type == 2 || PmFlags::from_bits_retain(ps.pm_flags as u32).contains(PmFlags::LIMBO);
    ps.pm_type == 0 || spectator
}

/// Whether a player box `(pmins, pmaxs)` touches `trigger` expanded by 48 units
/// (`BG_BBoxCollision`).
#[inline]
pub(crate) fn trigger_volume_touched(pmins: Vec3, pmaxs: Vec3, trigger: &TriggerVolume) -> bool {
    if trigger.e_type != ET_OID_TRIGGER
        && !(trigger.e_type == ET_CONSTRUCTIBLE && !trigger.constructed)
    {
        return false;
    }
    let mins = trigger.mins - Vec3::splat(48.0);
    let maxs = trigger.maxs + Vec3::splat(48.0);
    // `BG_BBoxCollision`.
    pmins.cmple(maxs).all() && pmaxs.cmpge(mins).all()
}
