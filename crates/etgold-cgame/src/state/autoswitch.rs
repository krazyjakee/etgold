//! `cg_autoswitch` weapon pickup switching (`CG_ItemPickup` / `CG_WeaponPickupAutoSwitch`).

use etgold_physics::weapon::{WEAPON_TYPE_RIFLE, WEAPON_TYPE_RIFLENADE, WEAPON_TYPE_SCOPED};
use etgold_physics::weapon_has_type;

use crate::bg_public::{WEAPON_FIRING, WEAPON_RELOADING};
use crate::events::EntityEvent;
use crate::items::{ItemDef, ItemType};
use crate::weapons::{WeaponId, WeaponSelectContext, WeaponSelection, weapon_bank_index};

/// Evaluates `CG_ItemPickup` (`cg_event.c`): handles unconditional `selectedWeaponDropped`
/// replacement even when `cg_autoswitch == 0`, then `cg_autoswitch` (`1` = Always, `2` = If new,
/// `3` = If better by weapon-bank order, `4` = New or better) for `IT_WEAPON` pickups only.
pub(super) fn handle_pickup_autoswitch(
    auto_switch: i32,
    prev_weapons: [i32; 2],
    weapon_selection: &mut WeaponSelection,
    ctx: &WeaponSelectContext<'_>,
    event: EntityEvent,
    item: Option<&ItemDef>,
    console: &mut Vec<String>,
) {
    if !matches!(
        event,
        EntityEvent::ItemPickup | EntityEvent::ItemPickupQuiet | EntityEvent::GlobalItemPickup
    ) {
        return;
    }
    // Do not auto-switch while dead (`PM_DEAD = 3`) or frozen (`PM_FREEZE = 4`).
    if matches!(ctx.snap_ps.pm_type, 3 | 4) {
        return;
    }
    let Some(item) = item else {
        return;
    };
    if item.item_type != ItemType::Weapon {
        return;
    }
    let picked = item.weapon;
    let picked_id = picked.as_i32();
    let owns_in = |mask: [i32; 2], id: i32| {
        (0..64).contains(&id) && (mask[(id >> 5) as usize] & (1 << (id & 31))) != 0
    };

    let mut selected_weapon_dropped = false;
    // We just dropped the currently selected weapon
    // (`!COM_BitCheck(cg.snap->ps.weapons, cg.weaponSelect)`).
    if weapon_selection.weapon_select != 0
        && !owns_in(ctx.snap_ps.weapons, weapon_selection.weapon_select)
    {
        let firing = ctx.snap_ps.weaponstate == WEAPON_FIRING;
        weapon_selection.weapon_select = 0;
        weapon_selection.release_binoc_zoom(console);
        weapon_selection.weapon_select_during_firing = if firing { ctx.time } else { 0 };
        selected_weapon_dropped = true;
    }

    let mut select_picked = |sel: &mut WeaponSelection| {
        if picked_id != WeaponId::Binoculars.as_i32() {
            sel.release_binoc_zoom(console);
        }
        sel.weapon_select_time = ctx.time;
        sel.weapon_select = picked_id;
        sel.weapon_select_during_firing = if ctx.ps.weaponstate == WEAPON_FIRING {
            ctx.time
        } else {
            0
        };
    };

    // Keep a valid active weapon when a pickup replaces the currently selected one (for example
    // MP40 -> Thompson swap via `+activate`). This does not depend on `cg_autoswitch`.
    if selected_weapon_dropped && picked != WeaponId::AmmoPack && picked != WeaponId::None {
        select_picked(weapon_selection);
    }

    if auto_switch <= 0 || ctx.ps.weaponstate == WEAPON_RELOADING {
        return;
    }

    // Never autoswitch to scoped secondary modes, to a rifle while holding a rifle grenade, or to
    // ammo packs (`WP_AMMO`).
    if weapon_has_type(picked_id, WEAPON_TYPE_SCOPED)
        || (weapon_has_type(weapon_selection.weapon_select, WEAPON_TYPE_RIFLENADE)
            && weapon_has_type(picked_id, WEAPON_TYPE_RIFLE))
        || !is_autoswitch_combat_weapon(picked)
    {
        return;
    }

    let current_id = weapon_selection.weapon_select;
    if current_id == 0 || auto_switch == 1 {
        select_picked(weapon_selection);
        return;
    }

    let is_new = !picked.is_owned_in_mask(prev_weapons);
    let is_better = weapon_bank_index(current_id)
        .zip(weapon_bank_index(picked_id))
        .is_some_and(|((cur_bank, _), (pickup_bank, _))| pickup_bank > cur_bank);

    let should_switch = match auto_switch {
        2 => is_new,
        3 => is_better,
        4 => is_new || is_better,
        _ => false,
    };
    if should_switch {
        select_picked(weapon_selection);
    }
}

/// Returns `true` if `weapon` is a real combat weapon eligible for `cg_autoswitch`.
#[must_use]
const fn is_autoswitch_combat_weapon(weapon: WeaponId) -> bool {
    !matches!(
        weapon,
        WeaponId::None
            | WeaponId::Medpack
            | WeaponId::AmmoPack
            | WeaponId::DummyMg42
            | WeaponId::SmokeTrail
            | WeaponId::MapMortar
            | WeaponId::VeryBigExplosion
            | WeaponId::Airstrike
            | WeaponId::Artillery
    )
}
