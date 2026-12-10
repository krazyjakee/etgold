//! Weapon banks (`weapBanksMultiPlayer`), bank cycling and selectability checks
//! (`CG_WeaponSelectable`, `CG_NextWeaponInBank` ... in `cg_weapons.c`).

use super::*;

pub const MAX_WEAP_BANKS_MP: usize = 10;
pub const MAX_WEAPS_IN_BANK_MP: usize = 18;
/// `weapBankSwitchOrder`: rifle, pistol, grenade, knife.
pub const WEAP_BANK_SWITCH_ORDER: [usize; 4] = [3, 2, 4, 1];

const fn bank_row(list: &[WeaponId]) -> [WeaponId; MAX_WEAPS_IN_BANK_MP] {
    let mut out = [WeaponId::None; MAX_WEAPS_IN_BANK_MP];
    let mut i = 0;
    while i < list.len() {
        out[i] = list[i];
        i += 1;
    }
    out
}

/// `weapBanksMultiPlayer` (`cg_weapons.c`); `WeaponId::None` marks an empty slot.
pub const WEAPON_BANKS_MP: [[WeaponId; MAX_WEAPS_IN_BANK_MP]; MAX_WEAP_BANKS_MP] = {
    use WeaponId as W;
    [
        bank_row(&[]),
        bank_row(&[W::Knife, W::KnifeKabar]),
        bank_row(&[
            W::Luger,
            W::Colt,
            W::AkimboColt,
            W::AkimboLuger,
            W::SilencedLuger,
            W::SilencedColt,
            W::AkimboSilencedColt,
            W::AkimboSilencedLuger,
        ]),
        bank_row(&[
            W::Mp40,
            W::Thompson,
            W::Sten,
            W::Garand,
            W::Panzerfaust,
            W::Flamethrower,
            W::Kar98,
            W::Carbine,
            W::Fg42,
            W::K43,
            W::MobileMg42,
            W::MobileBrowning,
            W::Mortar,
            W::Mortar2,
            W::Bazooka,
            W::Gpg40,
            W::M7,
            W::Mp34,
        ]),
        bank_row(&[W::GrenadeLauncher, W::GrenadePineapple]),
        bank_row(&[W::MedicSyringe, W::Pliers, W::SmokeMarker, W::SmokeGrenade]),
        bank_row(&[
            W::Dynamite,
            W::Medpack,
            W::AmmoPack,
            W::Satchel,
            W::SatchelDet,
        ]),
        bank_row(&[W::Landmine, W::Adrenaline]),
        bank_row(&[W::Binoculars]),
        bank_row(&[]),
    ]
};

/// `weaponTable[w].weapEquiv`: the opposite team's equivalent weapon (`bg_misc.c`).
#[must_use]
pub const fn weapon_equiv(weapon: WeaponId) -> WeaponId {
    use WeaponId as W;
    match weapon {
        W::Knife => W::KnifeKabar,
        W::KnifeKabar => W::Knife,
        W::Luger => W::Colt,
        W::Colt => W::Luger,
        W::Mp40 => W::Thompson,
        W::Thompson => W::Mp40,
        W::GrenadeLauncher => W::GrenadePineapple,
        W::GrenadePineapple => W::GrenadeLauncher,
        W::Panzerfaust => W::Bazooka,
        W::Bazooka => W::Panzerfaust,
        W::Sten => W::Mp34,
        W::Mp34 => W::Sten,
        W::SilencedLuger => W::SilencedColt,
        W::SilencedColt => W::SilencedLuger,
        W::Kar98 => W::Carbine,
        W::Carbine => W::Kar98,
        W::Garand => W::K43,
        W::K43 => W::Garand,
        W::MobileMg42 => W::MobileBrowning,
        W::MobileBrowning => W::MobileMg42,
        W::MobileMg42Set => W::MobileBrowningSet,
        W::MobileBrowningSet => W::MobileMg42Set,
        W::Mortar => W::Mortar2,
        W::Mortar2 => W::Mortar,
        W::MortarSet => W::Mortar2Set,
        W::Mortar2Set => W::MortarSet,
        W::AkimboColt => W::AkimboLuger,
        W::AkimboLuger => W::AkimboColt,
        W::AkimboSilencedColt => W::AkimboSilencedLuger,
        W::AkimboSilencedLuger => W::AkimboSilencedColt,
        W::GarandScope => W::K43Scope,
        W::K43Scope => W::GarandScope,
        _ => W::None,
    }
}

/// `weaponTable[w].zoomOut` / `zoomIn` (`bg_misc.c`): widest and narrowest zoom FOV in degrees,
/// `(0, 0)` for weapons without optics.
#[must_use]
pub const fn zoom_limits(weapon: WeaponId) -> (f32, f32) {
    match weapon {
        WeaponId::Binoculars | WeaponId::GarandScope | WeaponId::K43Scope | WeaponId::Fg42Scope => {
            (32.0, 4.0)
        }
        WeaponId::MobileMg42Set | WeaponId::MobileBrowningSet => (55.0, 55.0),
        _ => (0.0, 0.0),
    }
}

const WEAPON_BANK_INDEX_LUT: [Option<(usize, usize)>; 64] = {
    let mut lut = [None; 64];
    let mut bank = 0;
    while bank < MAX_WEAP_BANKS_MP {
        let mut cycle = 0;
        while cycle < MAX_WEAPS_IN_BANK_MP {
            let id = WEAPON_BANKS_MP[bank][cycle] as usize;
            if id == 0 {
                break;
            }
            if id < lut.len() && lut[id].is_none() {
                lut[id] = Some((bank, cycle));
            }
            cycle += 1;
        }
        bank += 1;
    }
    lut
};

/// Extended community mod weapons (`56..=62`) appended to stock banks for `game` so players can
/// cycle and select mod weapons (Shotgun, BAR, StG 44, Venom, PPSh-41, Portal Gun, Poison Syringe,
/// Tripmine, etc.) with bank keys and scroll wheel without leaking alt-only states like
/// `WP_NQ_BAR_SET` (`59`) into weapon banks.
const fn bank_extra_weapons_for(game: etgold_physics::GameProfile, bank: usize) -> &'static [i32] {
    if matches!(game, etgold_physics::GameProfile::NoQuarter) {
        match bank {
            // Shotgun (56), BAR (58), StG 44 (60), Venom (61), Sten MkII / Johnson (62).
            // `WP_NQ_BAR_SET` (59) is a prone-only alt-mode reached via `weapalt`, never a bank slot.
            3 => &[56, 58, 60, 61, 62],
            5 => &[57],
            _ => &[],
        }
    } else {
        match bank {
            1 => &[58],
            3 => &[56, 59, 62],
            5 => &[57, 61],
            7 => &[60],
            _ => &[],
        }
    }
}

/// `CG_WeaponIndex` for `game`: `(bank, cycle)` of a weapon in [`WEAPON_BANKS_MP`] (or its
/// profile-specific community mod extension slots `56..=62`; `None` for alt-only states).
#[must_use]
pub const fn weapon_bank_index_for(
    game: etgold_physics::GameProfile,
    weapon: i32,
) -> Option<(usize, usize)> {
    if weapon <= 0 || weapon >= 64 {
        return None;
    }
    if (weapon as usize) < WeaponId::ALL.len() {
        return WEAPON_BANK_INDEX_LUT[weapon as usize];
    }
    if matches!(game, etgold_physics::GameProfile::NoQuarter) {
        return match weapon {
            56 => Some((3, 18)), // WP_MOD_SHOTGUN
            57 => Some((5, 4)),  // WP_MOD_POISON_SYRINGE
            58 => Some((3, 19)), // WP_NQ_BAR
            60 => Some((3, 20)), // WP_NQ_STG44
            61 => Some((3, 21)), // WP_NQ_VENOM
            62 => Some((3, 22)), // WP_NQ_JOHNSON / WP_STEN_MKII
            _ => None,           // 59 = WP_NQ_BAR_SET, 63 = WP_NQ_JOHNSON_SCOPE (alt-only)
        };
    }
    match weapon {
        56 => Some((3, 18)), // WP_MOD_SHOTGUN
        57 => Some((5, 4)),  // WP_MOD_POISON_SYRINGE
        58 => Some((1, 2)),  // WP_MOD_THROWING_KNIFE
        59 => Some((3, 19)), // WP_MOD_PPSH
        60 => Some((7, 2)),  // WP_MOD_TRIPMINE
        61 => Some((5, 5)),  // WP_MOD_ARTILLERY
        62 => Some((3, 20)), // WP_MOD_PORTAL_GUN
        _ => None,
    }
}

/// `CG_WeaponIndex`: `(bank, cycle)` of a weapon in [`WEAPON_BANKS_MP`] (or its default community
/// mod extension slots `56..=62`; `None` for alternates).
#[must_use]
pub const fn weapon_bank_index(weapon: i32) -> Option<(usize, usize)> {
    weapon_bank_index_for(etgold_physics::GameProfile::Legacy, weapon)
}

fn stock_bank_len(bank: usize) -> usize {
    WEAPON_BANKS_MP[bank % MAX_WEAP_BANKS_MP]
        .iter()
        .take_while(|w| **w != WeaponId::None)
        .count()
}

pub(super) fn bank_slot_for(game: etgold_physics::GameProfile, bank: usize, cycle: usize) -> i32 {
    let b = bank % MAX_WEAP_BANKS_MP;
    let stock_len = stock_bank_len(b);
    if cycle < stock_len {
        WEAPON_BANKS_MP[b][cycle].as_i32()
    } else {
        bank_extra_weapons_for(game, b)
            .get(cycle - stock_len)
            .copied()
            .unwrap_or(0)
    }
}

pub(super) fn bank_len_for(game: etgold_physics::GameProfile, bank: usize) -> usize {
    let b = bank % MAX_WEAP_BANKS_MP;
    stock_bank_len(b) + bank_extra_weapons_for(game, b).len()
}

/// `getNextWeapInBank` over the populated slots of `bank`, wrapping cleanly without collapsing
/// trailing empty slots onto slot 0.
pub(super) fn next_weap_in_bank_for(
    game: etgold_physics::GameProfile,
    bank: usize,
    cycle: i32,
) -> i32 {
    let len = bank_len_for(game, bank);
    if len == 0 {
        return 0;
    }
    let next = (cycle + 1).rem_euclid(len as i32) as usize;
    bank_slot_for(game, bank, next)
}

pub(super) fn next_weap_in_bank_bynum_for(game: etgold_physics::GameProfile, weapon: i32) -> i32 {
    weapon_bank_index_for(game, weapon)
        .map_or(weapon, |(b, c)| next_weap_in_bank_for(game, b, c as i32))
}

/// `getPrevWeapInBank` (empty banks yield `WP_NONE` instead of spinning forever).
pub(super) fn prev_weap_in_bank_for(
    game: etgold_physics::GameProfile,
    bank: usize,
    cycle: i32,
) -> i32 {
    let len = bank_len_for(game, bank);
    if len == 0 {
        return 0;
    }
    let prev = (cycle - 1).rem_euclid(len as i32) as usize;
    bank_slot_for(game, bank, prev)
}

pub(super) fn prev_weap_in_bank_bynum_for(game: etgold_physics::GameProfile, weapon: i32) -> i32 {
    weapon_bank_index_for(game, weapon)
        .map_or(weapon, |(b, c)| prev_weap_in_bank_for(game, b, c as i32))
}

pub(super) fn next_bank_weap_for(
    game: etgold_physics::GameProfile,
    bank: i32,
    cycle: usize,
    same_bank_position: bool,
) -> i32 {
    let bank = (bank + 1).rem_euclid(MAX_WEAP_BANKS_MP as i32) as usize;
    if same_bank_position && bank_slot_for(game, bank, cycle) != 0 {
        return bank_slot_for(game, bank, cycle);
    }
    bank_slot_for(game, bank, 0)
}

pub(super) fn prev_bank_weap_for(
    game: etgold_physics::GameProfile,
    bank: i32,
    cycle: usize,
    same_bank_position: bool,
) -> i32 {
    let mut bank = bank;
    for _ in 0..MAX_WEAP_BANKS_MP {
        bank = (bank - 1).rem_euclid(MAX_WEAP_BANKS_MP as i32);
        let b = bank as usize;
        if same_bank_position && bank_slot_for(game, b, cycle) != 0 {
            return bank_slot_for(game, b, cycle);
        }
        let len = bank_len_for(game, b);
        if len > 0 {
            return bank_slot_for(game, b, len - 1);
        }
    }
    0
}

#[must_use]
pub fn player_mounted(e_flags: i32) -> bool {
    EntityFlags::from_bits_truncate(e_flags as u32)
        .intersects(EntityFlags::MG42_ACTIVE | EntityFlags::MOUNTEDTANK | EntityFlags::AAGUN_ACTIVE)
}

pub(super) fn ammo_at(values: &[i16], index: i32) -> i32 {
    i32::from(values[index.clamp(0, values.len() as i32 - 1) as usize])
}

/// `CG_WeaponHasAmmo`: melee weapons, pliers, and infinite-ammo mod tools never run dry.
#[must_use]
pub fn weapon_has_ammo(ps: &PlayerState, weapon: i32) -> bool {
    if (56..64).contains(&weapon) {
        // Extended mod weapons store ammo in their own slot; deployed BAR (`59`) shares `58`,
        // scoped Johnson (`63`) shares `62`, and ETJump Portal Gun (`62`) has unlimited ammo.
        if weapon == 62 {
            return true;
        }
        let has_own = ammo_at(&ps.ammo, weapon) != 0 || ammo_at(&ps.ammoclip, weapon) != 0;
        let has_shared = match weapon {
            59 => ammo_at(&ps.ammo, 58) != 0 || ammo_at(&ps.ammoclip, 58) != 0,
            63 => ammo_at(&ps.ammo, 62) != 0 || ammo_at(&ps.ammoclip, 62) != 0,
            _ => false,
        };
        return has_own || has_shared;
    }
    let e = weapon_entry(weapon);
    if e.kind & WEAPON_TYPE_MELEE != 0 || weapon == WeaponId::Pliers.as_i32() {
        return true;
    }
    ammo_at(&ps.ammo, e.ammo_index) != 0 || ammo_at(&ps.ammoclip, e.clip_index) != 0
}

/// Default local dry-fire / unavailable-ammo sound (`cgs.media.noAmmoSound`).
pub const DEFAULT_NO_AMMO_SOUND: &str = "sound/weapons/misc/fire_dry.wav";

/// Classification of a `CG_WeaponSelectable` check, separating silent unavailability from
/// explicit unavailable-ammo failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeaponSelectCheck {
    /// Weapon can be selected.
    Selectable,
    /// Weapon cannot be selected and should not trigger a no-ammo cue (mounted, unowned
    /// non-grenade, or a weapon with `use_ammo == false`).
    UnavailableSilent,
    /// Weapon cannot be selected because it has no ammo (or is the player's team grenade whose
    /// ownership bit was cleared after the last throw).
    NoAmmo(i32),
}

/// `CG_WeaponSelectable` check classifying whether `weapon` is selectable, silently unavailable,
/// or unavailable due to exhausted ammo (matching ET:Legacy `CG_WeaponSelectable`).
#[must_use]
pub fn check_weapon_selectable(ps: &PlayerState, weapon: i32) -> WeaponSelectCheck {
    if player_mounted(ps.e_flags) {
        return WeaponSelectCheck::UnavailableSilent;
    }
    if !owns_weapon(ps.weapons, weapon) {
        // When a player throws their last grenade, the server clears its weapon bit; still report
        // an ammo failure when explicitly selecting the player's team grenade.
        let team = i32::from(ps.persistant[PERS_TEAM]);
        let spent_team_grenade = (team == Team::Axis as i32
            && weapon == WeaponId::GrenadeLauncher.as_i32())
            || (team == Team::Allies as i32 && weapon == WeaponId::GrenadePineapple.as_i32());
        return if spent_team_grenade {
            WeaponSelectCheck::NoAmmo(weapon)
        } else {
            WeaponSelectCheck::UnavailableSilent
        };
    }
    if !weapon_has_ammo(ps, weapon) {
        return if weapon_entry(weapon).use_ammo {
            WeaponSelectCheck::NoAmmo(weapon)
        } else {
            WeaponSelectCheck::UnavailableSilent
        };
    }
    WeaponSelectCheck::Selectable
}

/// `CG_WeaponSelectable(weapon, qfalse)`: silent eligibility probe without audio feedback.
#[must_use]
pub fn weapon_selectable(ps: &PlayerState, weapon: i32) -> bool {
    check_weapon_selectable(ps, weapon) == WeaponSelectCheck::Selectable
}

pub(super) fn is_rifle_for(game: etgold_physics::GameProfile, weapon: i32) -> bool {
    etgold_physics::weapon_entry_for(game, weapon).kind & WEAPON_TYPE_RIFLE != 0
}

pub(super) fn alt_of_for(game: etgold_physics::GameProfile, weapon: i32) -> i32 {
    etgold_physics::weapon_entry_for(game, weapon).weap_alts
}
