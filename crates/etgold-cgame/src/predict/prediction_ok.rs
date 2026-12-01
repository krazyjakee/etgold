//! `CG_PredictionOk`: which playerstate fields differ between two states.

use super::*;

/// Compare a snapshot playerstate with a saved prediction (`CG_PredictionOk`).
///
/// Returns `0` when the saved state can be reused, otherwise the reference's mismatch code
/// (see [`PREDICTION_STRINGS`]).
#[cfg(test)]
#[must_use]
pub fn prediction_ok(ps1: &PlayerState, ps2: &PlayerState) -> i32 {
    prediction_ok_inner(ps1, ps2, false, false)
}

#[allow(clippy::too_many_lines)]
fn prediction_ok_inner(
    ps1: &PlayerState,
    ps2: &PlayerState,
    ignore_anims: bool,
    ignore_stamina: bool,
) -> i32 {
    if ps2.pm_type != ps1.pm_type || ps2.pm_flags != ps1.pm_flags || ps2.pm_time != ps1.pm_time {
        return 1;
    }
    if (ps2.origin - ps1.origin).length_squared() > 0.01 {
        return 2;
    }
    if (ps2.velocity - ps1.velocity).length_squared() > 0.01 {
        return 3;
    }
    if ps2.e_flags != ps1.e_flags {
        return 4;
    }
    if ps2.weapon_time != ps1.weapon_time {
        return 5;
    }
    if ps2.ground_entity_num != ps1.ground_entity_num {
        return 6;
    }
    if ps2.speed != ps1.speed || ps2.delta_angles != ps1.delta_angles {
        return 8;
    }
    if !ignore_anims
        && (ps2.legs_timer != ps1.legs_timer
            || ps2.legs_anim != ps1.legs_anim
            || ps2.torso_timer != ps1.torso_timer
            || ps2.torso_anim != ps1.torso_anim)
    {
        return 9;
    }
    if (ps2.event_sequence ^ ps1.event_sequence) & 0xff != 0 {
        return 11;
    }
    if ps2.events != ps1.events || ps2.event_parms != ps1.event_parms {
        return 12;
    }
    if ps2.client_num != ps1.client_num {
        return 14;
    }
    if ps2.weapon != ps1.weapon || ps2.weaponstate != ps1.weaponstate {
        return 15;
    }
    if (ps2.viewangles - ps1.viewangles).abs().max_element() > 1.0 {
        return 16;
    }
    if ps2.viewheight != ps1.viewheight {
        return 17;
    }
    if ps2.damage_event != ps1.damage_event
        || ps2.damage_yaw != ps1.damage_yaw
        || ps2.damage_pitch != ps1.damage_pitch
        || ps2.damage_count != ps1.damage_count
    {
        return 18;
    }
    if ps2
        .stats
        .iter()
        .zip(ps1.stats.iter())
        .enumerate()
        .any(|(i, (a, b))| {
            a != b
                && i != STAT_ANTIWARP_DELAY
                && !(ignore_stamina && (i == STAT_SPRINTTIME || i == STAT_AIRLEFT))
        })
    {
        return 19;
    }
    if ps2.persistant != ps1.persistant {
        return 20;
    }
    if ps2.powerups != ps1.powerups {
        return 21;
    }
    let ammo_differs = ps2
        .ammo
        .iter()
        .zip(ps1.ammo.iter())
        .zip(ps2.ammoclip.iter().zip(ps1.ammoclip.iter()))
        .enumerate()
        .any(|(i, ((a2, a1), (c2, c1)))| {
            (a2 != a1 || c2 != c1)
                && i < WP_NUM_WEAPONS
                && !weapon_has_type(i as i32, WEAPON_TYPE_MELEE)
        });
    if ammo_differs {
        return 22;
    }
    if ps1.viewlocked != ps2.viewlocked || ps1.viewlocked_ent_num != ps2.viewlocked_ent_num {
        return 23;
    }
    if ps1.on_fire_start != ps2.on_fire_start {
        return 24;
    }
    if ps1.grenade_time_left != ps2.grenade_time_left {
        return 27;
    }
    0
}

/// `prediction_ok` for a state saved by `cg_optimizePrediction`.
///
/// `etgold_physics::pmove` does not run the animation scripts (`BG_AnimScriptAnimation`), so a
/// saved prediction keeps the legs / torso anims and timers of the snapshot it started from;
/// the reference's code `9` would then fail on every animation transition. Those fields are
/// ignored when comparing.
///
/// On vanilla `etmain` the stamina and breath slots are prediction-only (the server never sends
/// them), so they are ignored too.
pub(super) fn saved_prediction_ok(
    snap: &PlayerState,
    saved: &PlayerState,
    game: GameProfile,
) -> i32 {
    prediction_ok_inner(snap, saved, true, !game.is_legacy())
}
