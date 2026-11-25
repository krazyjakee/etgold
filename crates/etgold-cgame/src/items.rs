//! `bg_itemlist` (ET:Legacy `bg_misc.c`): the item table indexed by `entityState_t::modelindex`
//! on `ET_ITEM` entities, with the render-relevant columns (`world_model`, `giType`,
//! `giWeapon`, `giPowerUp`).

use crate::weapons::WeaponId;

/// `itemType_t`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemType {
    /// `IT_BAD`.
    Bad,
    /// `IT_WEAPON` (dropped weapons, ammo / health packs thrown by Field Ops / Medics).
    Weapon,
    /// `IT_AMMO`.
    Ammo,
    /// `IT_HEALTH`.
    Health,
    /// `IT_TEAM` (objectives / flags).
    Team,
}

/// `PW_REDFLAG`.
pub const PW_REDFLAG: i32 = 5;
/// `PW_BLUEFLAG`.
pub const PW_BLUEFLAG: i32 = 6;

/// One `gitem_t`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ItemDef {
    /// Spawn class name (`item_health`, `weapon_magicammo`, ...).
    pub classname: &'static str,
    /// `world_model[MAX_ITEM_MODELS]` (empty = none).
    pub world_model: [&'static str; 3],
    /// `giType`.
    pub item_type: ItemType,
    /// `giWeapon`.
    pub weapon: WeaponId,
    /// `giPowerUp`.
    pub powerup: i32,
}

impl ItemDef {
    /// First non-empty world model (`itemInfo.models[0]`).
    #[must_use]
    pub fn model(&self) -> Option<&'static str> {
        let m = self.world_model[0];
        (!m.is_empty()).then_some(m)
    }
}

const fn item(
    classname: &'static str,
    world_model: [&'static str; 3],
    item_type: ItemType,
    weapon: WeaponId,
    powerup: i32,
) -> ItemDef {
    ItemDef {
        classname,
        world_model,
        item_type,
        weapon,
        powerup,
    }
}

/// `ITEM_MAX_ITEMS`.
pub const ITEM_MAX_ITEMS: usize = 81;

/// `bg_itemlist`, indexed by `itemType_t` / `ET_ITEM` `modelindex`.
#[rustfmt::skip]
pub static BG_ITEMLIST: [ItemDef; ITEM_MAX_ITEMS] = [
    item("", ["", "", ""], ItemType::Bad, WeaponId::None, 0), // 0 ITEM_NONE
    item("item_health_small", ["", "", ""], ItemType::Health, WeaponId::None, 0), // 1 ITEM_HEALTH_SMALL
    item("item_health", ["models/multiplayer/medpack/medpack_pickup.md3", "", ""], ItemType::Health, WeaponId::None, 0), // 2 ITEM_HEALTH
    item("item_health_large", ["models/multiplayer/medpack/medpack_pickup.md3", "", ""], ItemType::Health, WeaponId::None, 0), // 3 ITEM_HEALTH_LARGE
    item("item_health_cabinet", ["", "", ""], ItemType::Health, WeaponId::None, 0), // 4 ITEM_HEALTH_CABINET
    item("item_health_turkey", ["models/powerups/health/health_t3.md3", "models/powerups/health/health_t2.md3", "models/powerups/health/health_t1.md3"], ItemType::Health, WeaponId::None, 0), // 5 ITEM_HEALTH_TURKEY
    item("item_health_breadandmeat", ["", "", ""], ItemType::Health, WeaponId::None, 0), // 6 ITEM_HEALTH_BREADANDMEAT
    item("item_health_wall", ["", "", ""], ItemType::Health, WeaponId::None, 0), // 7 ITEM_HEALTH_WALL
    item("weapon_knife", ["models/multiplayer/knife/knife.md3", "models/multiplayer/knife/v_knife.md3", ""], ItemType::Weapon, WeaponId::Knife, 0), // 8 ITEM_WEAPON_KNIFE
    item("weapon_knife_kabar", ["models/multiplayer/knife_kbar/knife.md3", "models/multiplayer/knife_kbar/v_knife.md3", ""], ItemType::Weapon, WeaponId::KnifeKabar, 0), // 9 ITEM_WEAPON_KNIFE_KABAR
    item("weapon_luger", ["models/weapons2/luger/luger.md3", "models/weapons2/luger/v_luger.md3", ""], ItemType::Weapon, WeaponId::Luger, 0), // 10 ITEM_WEAPON_LUGER
    item("weapon_akimboluger", ["models/weapons2/luger/luger.md3", "models/weapons2/akimbo_luger/v_akimbo_luger.md3", ""], ItemType::Weapon, WeaponId::AkimboLuger, 0), // 11 ITEM_WEAPON_AKIMBO_LUGER
    item("weapon_akimbosilencedluger", ["models/weapons2/luger/luger.md3", "models/weapons2/akimbo_luger/v_akimbo_luger.md3", ""], ItemType::Weapon, WeaponId::AkimboSilencedLuger, 0), // 12 ITEM_WEAPON_AKIMBO_SILENCED_LUGER
    item("weapon_thompson", ["models/weapons2/thompson/thompson.md3", "models/weapons2/thompson/v_thompson.md3", ""], ItemType::Weapon, WeaponId::Thompson, 0), // 13 ITEM_WEAPON_THOMPSON
    item("weapon_dummy", ["", "", ""], ItemType::Weapon, WeaponId::DummyMg42, 0), // 14 ITEM_WEAPON_DUMMY_MG42
    item("weapon_sten", ["models/weapons2/sten/sten.md3", "models/weapons2/sten/v_sten.md3", ""], ItemType::Weapon, WeaponId::Sten, 0), // 15 ITEM_WEAPON_STEN
    item("weapon_mp34", ["models/weapons2/mp34/mp34_3rd.md3", "models/weapons2/mp34/v_mp34.md3", ""], ItemType::Weapon, WeaponId::Mp34, 0), // 16 ITEM_WEAPON_MP34
    item("weapon_colt", ["models/weapons2/colt/colt.md3", "models/weapons2/colt/v_colt.md3", ""], ItemType::Weapon, WeaponId::Colt, 0), // 17 ITEM_WEAPON_COLT
    item("weapon_akimbocolt", ["models/weapons2/colt/colt.md3", "models/weapons2/akimbo_colt/v_akimbo_colt.md3", ""], ItemType::Weapon, WeaponId::AkimboColt, 0), // 18 ITEM_WEAPON_AKIMBO_COLT
    item("weapon_akimbosilencedcolt", ["models/weapons2/colt/colt.md3", "models/weapons2/akimbo_colt/v_akimbo_colt.md3", ""], ItemType::Weapon, WeaponId::AkimboSilencedColt, 0), // 19 ITEM_WEAPON_AKIMBO_SILENCED_COLT
    item("weapon_mp40", ["models/weapons2/mp40/mp40.md3", "models/weapons2/mp40/v_mp40.md3", ""], ItemType::Weapon, WeaponId::Mp40, 0), // 20 ITEM_WEAPON_MP40
    item("weapon_panzerfaust", ["models/weapons2/panzerfaust/pf.md3", "models/weapons2/panzerfaust/v_pf.md3", ""], ItemType::Weapon, WeaponId::Panzerfaust, 0), // 21 ITEM_WEAPON_PANZERFAUST
    item("weapon_bazooka", ["models/weapons2/bazooka/bazooka_pickup.md3", "models/weapons2/bazooka/v_bazooka.md3", ""], ItemType::Weapon, WeaponId::Bazooka, 0), // 22 ITEM_WEAPON_BAZOOKA
    item("weapon_grenadelauncher", ["models/weapons2/grenade/grenade.md3", "models/weapons2/grenade/v_grenade.md3", ""], ItemType::Weapon, WeaponId::GrenadeLauncher, 0), // 23 ITEM_WEAPON_GRENADE_LAUNCHER
    item("weapon_grenadepineapple", ["models/weapons2/grenade/pineapple.md3", "models/weapons2/grenade/v_pineapple.md3", ""], ItemType::Weapon, WeaponId::GrenadePineapple, 0), // 24 ITEM_WEAPON_GRENADE_PINEAPPLE
    item("weapon_grenadesmoke", ["models/multiplayer/smokegrenade/smokegrenade.md3", "models/multiplayer/smokegrenade/v_smokegrenade.md3", ""], ItemType::Weapon, WeaponId::SmokeMarker, 0), // 25 ITEM_WEAPON_SMOKE_MARKER
    item("weapon_smoketrail", ["models/multiplayer/smokegrenade/smokegrenade.md3", "models/multiplayer/smokegrenade/v_smokegrenade.md3", ""], ItemType::Weapon, WeaponId::SmokeTrail, 0), // 26 ITEM_WEAPON_SMOKETRAIL
    item("weapon_medic_heal", ["models/multiplayer/medpack/medpack.md3", "models/multiplayer/medpack/v_medpack.md3", ""], ItemType::Weapon, WeaponId::Medpack, 0), // 27 ITEM_WEAPON_MEDIC_HEAL
    item("weapon_dynamite", ["models/multiplayer/dynamite/dynamite_3rd.md3", "models/weapons2/dynamite/v_dynamite.md3", ""], ItemType::Weapon, WeaponId::Dynamite, 0), // 28 ITEM_WEAPON_DYNAMITE
    item("weapon_flamethrower", ["models/weapons2/flamethrower/flamethrower.md3", "models/weapons2/flamethrower/v_flamethrower.md3", "models/weapons2/flamethrower/pu_flamethrower.md3"], ItemType::Weapon, WeaponId::Flamethrower, 0), // 29 ITEM_WEAPON_FLAMETHROWER
    item("weapon_mapmortar", ["models/weapons2/grenade/grenade.md3", "models/weapons2/grenade/v_grenade.md3", ""], ItemType::Weapon, WeaponId::MapMortar, 0), // 30 ITEM_WEAPON_MAPMORTAR
    item("weapon_class_special", ["models/multiplayer/pliers/pliers.md3", "models/multiplayer/pliers/v_pliers.md3", ""], ItemType::Weapon, WeaponId::Pliers, 0), // 31 ITEM_WEAPON_PLIERS
    item("weapon_arty", ["", "", ""], ItemType::Weapon, WeaponId::Artillery, 0), // 32 ITEM_WEAPON_ARTY
    item("weapon_airstrike", ["", "", ""], ItemType::Weapon, WeaponId::Airstrike, 0), // 33 ITEM_WEAPON_AIRSTRIKE
    item("weapon_medic_syringe", ["models/multiplayer/syringe/syringe.md3", "models/multiplayer/syringe/v_syringe.md3", ""], ItemType::Weapon, WeaponId::MedicSyringe, 0), // 34 ITEM_WEAPON_MEDIC_SYRINGE
    item("weapon_medic_adrenaline", ["models/multiplayer/syringe/syringe.md3", "models/multiplayer/syringe/v_syringe.md3", ""], ItemType::Weapon, WeaponId::Adrenaline, 0), // 35 ITEM_WEAPON_MEDIC_ADRENALINE
    item("weapon_magicammo", ["models/multiplayer/ammopack/ammopack.md3", "models/multiplayer/ammopack/v_ammopack.md3", "models/multiplayer/ammopack/ammopack_pickup.md3"], ItemType::Weapon, WeaponId::AmmoPack, 0), // 36 ITEM_WEAPON_MAGICAMMO
    item("weapon_magicammo2", ["models/multiplayer/binocs/v_binocs.md3", "models/multiplayer/binocs/v_binocs.md3", "models/multiplayer/binocs/v_binocs.md3"], ItemType::Weapon, WeaponId::AmmoPack, 0), // 37 ITEM_WEAPON_MAGICAMMO2
    item("weapon_binoculars", ["", "models/multiplayer/binocs/v_binocs.md3", ""], ItemType::Weapon, WeaponId::Binoculars, 0), // 38 ITEM_WEAPON_BINOCULARS
    item("weapon_kar43", ["models/multiplayer/kar98/kar98_3rd.md3", "models/multiplayer/kar98/v_kar98.md3", "models/multiplayer/mauser/mauser_pickup.md3"], ItemType::Weapon, WeaponId::K43, 0), // 39 ITEM_WEAPON_K43
    item("weapon_kar43_scope", ["models/multiplayer/kar98/kar98_3rd.md3", "models/multiplayer/kar98/v_kar98.md3", "models/multiplayer/mauser/mauser_pickup.md3"], ItemType::Weapon, WeaponId::K43Scope, 0), // 40 ITEM_WEAPON_K43_SCOPE
    item("weapon_kar98Rifle", ["models/multiplayer/kar98/kar98_3rd.md3", "models/multiplayer/kar98/v_kar98.md3", "models/multiplayer/mauser/mauser_pickup.md3"], ItemType::Weapon, WeaponId::Kar98, 0), // 41 ITEM_WEAPON_KAR98
    item("weapon_gpg40", ["models/multiplayer/kar98/kar98_3rd.md3", "models/multiplayer/kar98/v_kar98.md3", "models/multiplayer/mauser/mauser_pickup.md3"], ItemType::Weapon, WeaponId::Gpg40, 0), // 42 ITEM_WEAPON_GPG40
    item("weapon_gpg40_allied", ["models/multiplayer/m1_garand/m1_garand_3rd.md3", "models/multiplayer/m1_garand/v_m1_garand.md3", "models/multiplayer/mauser/mauser_pickup.md3"], ItemType::Weapon, WeaponId::M7, 0), // 43 ITEM_WEAPON_M7
    item("weapon_M1CarbineRifle", ["models/multiplayer/m1_garand/m1_garand_3rd.md3", "models/multiplayer/m1_garand/v_m1_garand.md3", "models/multiplayer/mauser/mauser_pickup.md3"], ItemType::Weapon, WeaponId::Carbine, 0), // 44 ITEM_WEAPON_CARBINE
    item("weapon_garandRifle", ["models/multiplayer/m1_garand/m1_garand_3rd.md3", "models/multiplayer/m1_garand/v_m1_garand.md3", "models/multiplayer/mauser/mauser_pickup.md3"], ItemType::Weapon, WeaponId::Garand, 0), // 45 ITEM_WEAPON_GARAND
    item("weapon_garandRifleScope", ["models/multiplayer/m1_garand/m1_garand_3rd.md3", "models/multiplayer/m1_garand/v_m1_garand.md3", "models/multiplayer/mauser/mauser_pickup.md3"], ItemType::Weapon, WeaponId::GarandScope, 0), // 46 ITEM_WEAPON_GARAND_SCOPE
    item("weapon_fg42", ["models/weapons2/fg42/fg42.md3", "models/weapons2/fg42/v_fg42.md3", "models/weapons2/fg42/pu_fg42.md3"], ItemType::Weapon, WeaponId::Fg42, 0), // 47 ITEM_WEAPON_FG42
    item("weapon_fg42scope", ["models/weapons2/fg42/fg42.md3", "models/weapons2/fg42/v_fg42.md3", "models/weapons2/fg42/pu_fg42.md3"], ItemType::Weapon, WeaponId::Fg42Scope, 0), // 48 ITEM_WEAPON_FG42_SCOPE
    item("weapon_mortar", ["models/multiplayer/mortar/mortar_3rd.md3", "models/multiplayer/mortar/v_mortar.md3", ""], ItemType::Weapon, WeaponId::Mortar, 0), // 49 ITEM_WEAPON_MORTAR
    item("weapon_mortar_set", ["models/multiplayer/mortar/mortar_3rd.md3", "models/multiplayer/mortar/v_mortar.md3", ""], ItemType::Weapon, WeaponId::MortarSet, 0), // 50 ITEM_WEAPON_MORTAR_SET
    item("weapon_mortar2", ["models/multiplayer/mortar/mortar_3rd.md3", "models/multiplayer/mortar/v_mortar.md3", ""], ItemType::Weapon, WeaponId::Mortar2, 0), // 51 ITEM_WEAPON_MORTAR2
    item("weapon_mortar2_set", ["models/multiplayer/mortar/mortar_3rd.md3", "models/multiplayer/mortar/v_mortar.md3", ""], ItemType::Weapon, WeaponId::Mortar2Set, 0), // 52 ITEM_WEAPON_MORTAR2_SET
    item("weapon_landmine", ["models/multiplayer/landmine/landmine.md3", "models/multiplayer/landmine/v_landmine.md3", ""], ItemType::Weapon, WeaponId::Landmine, 0), // 53 ITEM_WEAPON_LANDMINE
    item("weapon_satchel", ["models/multiplayer/satchel/satchel.md3", "models/multiplayer/satchel/v_satchel.md3", ""], ItemType::Weapon, WeaponId::Satchel, 0), // 54 ITEM_WEAPON_SATCHEL
    item("weapon_satchelDetonator", ["models/multiplayer/satchel/radio.md3", "models/multiplayer/satchel/v_satchel.md3", ""], ItemType::Weapon, WeaponId::SatchelDet, 0), // 55 ITEM_WEAPON_SATCHELDET
    item("weapon_smokebomb", ["models/multiplayer/smokebomb/smokebomb.md3", "models/multiplayer/smokebomb/v_smokebomb.md3", ""], ItemType::Weapon, WeaponId::SmokeGrenade, 0), // 56 ITEM_WEAPON_SMOKE_BOMB
    item("weapon_mobile_mg42", ["models/multiplayer/mg42/mg42_3rd.md3", "models/multiplayer/mg42/v_mg42.md3", ""], ItemType::Weapon, WeaponId::MobileMg42, 0), // 57 ITEM_WEAPON_MOBILE_MG42
    item("weapon_mobile_mg42_set", ["models/multiplayer/mg42/mg42_3rd.md3", "models/multiplayer/mg42/v_mg42.md3", ""], ItemType::Weapon, WeaponId::MobileMg42Set, 0), // 58 ITEM_WEAPON_MOBILE_MG42_SET
    item("weapon_mobile_browning_set", ["models/weapons2/browning/brown30cal_3rd.md3", "models/weapons2/browning/v_brown30cal.md3", ""], ItemType::Weapon, WeaponId::MobileBrowningSet, 0), // 59 ITEM_WEAPON_MOBILE_BROWNING_SET
    item("weapon_mobile_browning", ["models/weapons2/browning/brown30cal_3rd.md3", "models/weapons2/browning/v_brown30cal.md3", ""], ItemType::Weapon, WeaponId::MobileBrowning, 0), // 60 ITEM_WEAPON_MOBILE_BROWNING
    item("weapon_silencer", ["models/weapons2/silencer/silencer.md3", "models/weapons2/silencer/v_silencer.md3", "models/weapons2/silencer/pu_silencer.md3"], ItemType::Weapon, WeaponId::SilencedLuger, 0), // 61 ITEM_WEAPON_SILENCER
    item("weapon_silencedcolt", ["models/weapons2/colt/colt.md3", "models/multiplayer/silencedcolt/v_silencedcolt.md3", ""], ItemType::Weapon, WeaponId::SilencedColt, 0), // 62 ITEM_WEAPON_SILENCED_COLT
    item("ammo_syringe", ["", "", ""], ItemType::Ammo, WeaponId::MedicSyringe, 0), // 63 ITEM_AMMO_SYRINGE
    item("ammo_smoke_grenade", ["", "", ""], ItemType::Ammo, WeaponId::SmokeGrenade, 0), // 64 ITEM_AMMO_SMOKE_GRENADE
    item("ammo_dynamite", ["", "", ""], ItemType::Ammo, WeaponId::Dynamite, 0), // 65 ITEM_AMMO_DYNAMITE
    item("ammo_disguise", ["", "", ""], ItemType::Ammo, WeaponId::None, 0), // 66 ITEM_AMMO_DISGUISE
    item("ammo_airstrike", ["", "", ""], ItemType::Ammo, WeaponId::SmokeMarker, 0), // 67 ITEM_AMMO_AIRSTRIKE
    item("ammo_landmine", ["", "", ""], ItemType::Ammo, WeaponId::Landmine, 0), // 68 ITEM_AMMO_LANDMINE
    item("ammo_satchel_charge", ["", "", ""], ItemType::Ammo, WeaponId::Satchel, 0), // 69 ITEM_AMMO_SATCHEL_CHARGE
    item("ammo_9mm_small", ["", "", ""], ItemType::Ammo, WeaponId::Luger, 0), // 70 ITEM_AMMO_9MM_SMALL
    item("ammo_9mm", ["", "", ""], ItemType::Ammo, WeaponId::Luger, 0), // 71 ITEM_AMMO_9MM
    item("ammo_9mm_large", ["", "", ""], ItemType::Ammo, WeaponId::Luger, 0), // 72 ITEM_AMMO_9MM_LARGE
    item("ammo_45cal_small", ["", "", ""], ItemType::Ammo, WeaponId::Colt, 0), // 73 ITEM_AMMO_45CAL_SMALL
    item("ammo_45cal", ["", "", ""], ItemType::Ammo, WeaponId::Colt, 0), // 74 ITEM_AMMO_45CAL
    item("ammo_45cal_large", ["", "", ""], ItemType::Ammo, WeaponId::Colt, 0), // 75 ITEM_AMMO_45CAL_LARGE
    item("ammo_30cal_small", ["", "", ""], ItemType::Ammo, WeaponId::Garand, 0), // 76 ITEM_AMMO_30CAL_SMALL
    item("ammo_30cal", ["", "", ""], ItemType::Ammo, WeaponId::Garand, 0), // 77 ITEM_AMMO_30CAL
    item("ammo_30cal_large", ["", "", ""], ItemType::Ammo, WeaponId::Garand, 0), // 78 ITEM_AMMO_30CAL_LARGE
    item("team_CTF_redflag", ["", "", ""], ItemType::Team, WeaponId::None, PW_REDFLAG), // 79 ITEM_RED_FLAG
    item("team_CTF_blueflag", ["", "", ""], ItemType::Team, WeaponId::None, PW_BLUEFLAG), // 80 ITEM_BLUE_FLAG
];

/// `BG_GetItem`: the item for an `ET_ITEM` `modelindex` (`None` for `0` / out of range).
#[must_use]
pub fn item_by_index(index: i32) -> Option<&'static ItemDef> {
    if index <= 0 {
        return None;
    }
    BG_ITEMLIST.get(index as usize)
}

/// `BG_FindItem`-style lookup by spawn class name (case-insensitive).
#[must_use]
pub fn item_by_classname(classname: &str) -> Option<(usize, &'static ItemDef)> {
    BG_ITEMLIST
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, it)| it.classname.eq_ignore_ascii_case(classname))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_indices_match_reference_enum() {
        assert!(item_by_index(0).is_none());
        assert!(item_by_index(-3).is_none());
        assert!(item_by_index(ITEM_MAX_ITEMS as i32).is_none());
        let health = item_by_index(2).unwrap();
        assert_eq!(health.classname, "item_health");
        assert_eq!(health.item_type, ItemType::Health);
        assert_eq!(
            health.model(),
            Some("models/multiplayer/medpack/medpack_pickup.md3")
        );
        let (idx, ammo) = item_by_classname("weapon_magicammo").unwrap();
        assert_eq!(idx, 36);
        assert_eq!(ammo.weapon, WeaponId::AmmoPack);
        assert_eq!(ammo.item_type, ItemType::Weapon);
        let (idx, mp40) = item_by_classname("WEAPON_MP40").unwrap();
        assert_eq!(idx, 20);
        assert_eq!(mp40.weapon, WeaponId::Mp40);
        let red = item_by_index(79).unwrap();
        assert_eq!(red.item_type, ItemType::Team);
        assert_eq!(red.powerup, PW_REDFLAG);
        assert_eq!(red.model(), None);
        assert_eq!(item_by_index(80).unwrap().powerup, PW_BLUEFLAG);
    }
}
