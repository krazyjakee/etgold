//! `bg_itemlist` (`bg_misc.c`): the item table indexed by `entityState_t::modelindex` on
//! `ET_ITEM` entities, with the render-relevant columns (`world_model`, `giType`, `giWeapon`,
//! `giPowerUp`). The order differs between vanilla `etmain` 2.60b ([`BG_ITEMLIST_ETMAIN`]) and
//! ET:Legacy ([`BG_ITEMLIST`]); [`item_by_index_for`] picks the table for the game dialect.

use crate::weapons::WeaponId;

/// C `itemType_t` item category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemType {
    Bad,
    /// `IT_WEAPON` (dropped weapons, ammo / health packs thrown by Field Ops / Medics).
    Weapon,
    Ammo,
    Health,
    /// `IT_TEAM` (objectives / flags).
    Team,
    /// `IT_TREASURE` (vanilla `item_treasure` only).
    Treasure,
}

pub const PW_REDFLAG: i32 = 5;
pub const PW_BLUEFLAG: i32 = 6;

/// One `gitem_t`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ItemDef {
    /// Spawn class name (`item_health`, `weapon_magicammo`, ...).
    pub classname: &'static str,
    /// `pickup_sound` (`""` = silent).
    pub pickup_sound: &'static str,
    /// `world_model[MAX_ITEM_MODELS]` (empty = none).
    pub world_model: [&'static str; 3],
    pub item_type: ItemType,
    pub weapon: WeaponId,
    /// Internal weapon slot (`0..64`), preserving extended community mod slots (`56..64`) such as
    /// `WP_MOD_SHOTGUN`, `WP_NQ_BAR`, `WP_NQ_STG44`, `WP_NQ_VENOM`, and `WP_NQ_JOHNSON`.
    pub raw_weapon: i32,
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
    pickup_sound: &'static str,
    world_model: [&'static str; 3],
    item_type: ItemType,
    weapon: WeaponId,
    powerup: i32,
) -> ItemDef {
    ItemDef {
        classname,
        pickup_sound,
        world_model,
        item_type,
        weapon,
        raw_weapon: weapon.as_i32(),
        powerup,
    }
}

const fn mod_item(
    classname: &'static str,
    pickup_sound: &'static str,
    world_model: [&'static str; 3],
    item_type: ItemType,
    weapon: WeaponId,
    raw_weapon: i32,
    powerup: i32,
) -> ItemDef {
    ItemDef {
        classname,
        pickup_sound,
        world_model,
        item_type,
        weapon,
        raw_weapon,
        powerup,
    }
}

pub const ITEM_MAX_ITEMS: usize = 81;

/// `bg_itemlist`, indexed by `itemType_t` / `ET_ITEM` `modelindex`.
#[rustfmt::skip]
pub static BG_ITEMLIST: [ItemDef; ITEM_MAX_ITEMS] = [
    item("", "", ["", "", ""], ItemType::Bad, WeaponId::None, 0), // 0 ITEM_NONE
    item("item_health_small", "sound/misc/health_pickup.wav", ["", "", ""], ItemType::Health, WeaponId::None, 0), // 1 ITEM_HEALTH_SMALL
    item("item_health", "sound/misc/health_pickup.wav", ["models/multiplayer/medpack/medpack_pickup.md3", "", ""], ItemType::Health, WeaponId::None, 0), // 2 ITEM_HEALTH
    item("item_health_large", "sound/misc/health_pickup.wav", ["models/multiplayer/medpack/medpack_pickup.md3", "", ""], ItemType::Health, WeaponId::None, 0), // 3 ITEM_HEALTH_LARGE
    item("item_health_cabinet", "sound/misc/health_pickup.wav", ["", "", ""], ItemType::Health, WeaponId::None, 0), // 4 ITEM_HEALTH_CABINET
    item("item_health_turkey", "sound/items/hot_pickup.wav", ["models/powerups/health/health_t3.md3", "models/powerups/health/health_t2.md3", "models/powerups/health/health_t1.md3"], ItemType::Health, WeaponId::None, 0), // 5 ITEM_HEALTH_TURKEY
    item("item_health_breadandmeat", "sound/items/cold_pickup.wav", ["", "", ""], ItemType::Health, WeaponId::None, 0), // 6 ITEM_HEALTH_BREADANDMEAT
    item("item_health_wall", "sound/misc/health_pickup.wav", ["", "", ""], ItemType::Health, WeaponId::None, 0), // 7 ITEM_HEALTH_WALL
    item("weapon_knife", "sound/misc/w_pkup.wav", ["models/multiplayer/knife/knife.md3", "models/multiplayer/knife/v_knife.md3", ""], ItemType::Weapon, WeaponId::Knife, 0), // 8 ITEM_WEAPON_KNIFE
    item("weapon_knife_kabar", "sound/misc/w_pkup.wav", ["models/multiplayer/knife_kbar/knife.md3", "models/multiplayer/knife_kbar/v_knife.md3", ""], ItemType::Weapon, WeaponId::KnifeKabar, 0), // 9 ITEM_WEAPON_KNIFE_KABAR
    item("weapon_luger", "sound/misc/w_pkup.wav", ["models/weapons2/luger/luger.md3", "models/weapons2/luger/v_luger.md3", ""], ItemType::Weapon, WeaponId::Luger, 0), // 10 ITEM_WEAPON_LUGER
    item("weapon_akimboluger", "sound/misc/w_pkup.wav", ["models/weapons2/luger/luger.md3", "models/weapons2/akimbo_luger/v_akimbo_luger.md3", ""], ItemType::Weapon, WeaponId::AkimboLuger, 0), // 11 ITEM_WEAPON_AKIMBO_LUGER
    item("weapon_akimbosilencedluger", "sound/misc/w_pkup.wav", ["models/weapons2/luger/luger.md3", "models/weapons2/akimbo_luger/v_akimbo_luger.md3", ""], ItemType::Weapon, WeaponId::AkimboSilencedLuger, 0), // 12 ITEM_WEAPON_AKIMBO_SILENCED_LUGER
    item("weapon_thompson", "sound/misc/w_pkup.wav", ["models/weapons2/thompson/thompson.md3", "models/weapons2/thompson/v_thompson.md3", ""], ItemType::Weapon, WeaponId::Thompson, 0), // 13 ITEM_WEAPON_THOMPSON
    item("weapon_dummy", "", ["", "", ""], ItemType::Weapon, WeaponId::DummyMg42, 0), // 14 ITEM_WEAPON_DUMMY_MG42
    item("weapon_sten", "sound/misc/w_pkup.wav", ["models/weapons2/sten/sten.md3", "models/weapons2/sten/v_sten.md3", ""], ItemType::Weapon, WeaponId::Sten, 0), // 15 ITEM_WEAPON_STEN
    item("weapon_mp34", "sound/misc/w_pkup.wav", ["models/weapons2/mp34/mp34_3rd.md3", "models/weapons2/mp34/v_mp34.md3", ""], ItemType::Weapon, WeaponId::Mp34, 0), // 16 ITEM_WEAPON_MP34
    item("weapon_colt", "sound/misc/w_pkup.wav", ["models/weapons2/colt/colt.md3", "models/weapons2/colt/v_colt.md3", ""], ItemType::Weapon, WeaponId::Colt, 0), // 17 ITEM_WEAPON_COLT
    item("weapon_akimbocolt", "sound/misc/w_pkup.wav", ["models/weapons2/colt/colt.md3", "models/weapons2/akimbo_colt/v_akimbo_colt.md3", ""], ItemType::Weapon, WeaponId::AkimboColt, 0), // 18 ITEM_WEAPON_AKIMBO_COLT
    item("weapon_akimbosilencedcolt", "sound/misc/w_pkup.wav", ["models/weapons2/colt/colt.md3", "models/weapons2/akimbo_colt/v_akimbo_colt.md3", ""], ItemType::Weapon, WeaponId::AkimboSilencedColt, 0), // 19 ITEM_WEAPON_AKIMBO_SILENCED_COLT
    item("weapon_mp40", "sound/misc/w_pkup.wav", ["models/weapons2/mp40/mp40.md3", "models/weapons2/mp40/v_mp40.md3", ""], ItemType::Weapon, WeaponId::Mp40, 0), // 20 ITEM_WEAPON_MP40
    item("weapon_panzerfaust", "sound/misc/w_pkup.wav", ["models/weapons2/panzerfaust/pf.md3", "models/weapons2/panzerfaust/v_pf.md3", ""], ItemType::Weapon, WeaponId::Panzerfaust, 0), // 21 ITEM_WEAPON_PANZERFAUST
    item("weapon_bazooka", "sound/misc/w_pkup.wav", ["models/weapons2/bazooka/bazooka_pickup.md3", "models/weapons2/bazooka/v_bazooka.md3", ""], ItemType::Weapon, WeaponId::Bazooka, 0), // 22 ITEM_WEAPON_BAZOOKA
    item("weapon_grenadelauncher", "sound/misc/w_pkup.wav", ["models/weapons2/grenade/grenade.md3", "models/weapons2/grenade/v_grenade.md3", ""], ItemType::Weapon, WeaponId::GrenadeLauncher, 0), // 23 ITEM_WEAPON_GRENADE_LAUNCHER
    item("weapon_grenadepineapple", "sound/misc/w_pkup.wav", ["models/weapons2/grenade/pineapple.md3", "models/weapons2/grenade/v_pineapple.md3", ""], ItemType::Weapon, WeaponId::GrenadePineapple, 0), // 24 ITEM_WEAPON_GRENADE_PINEAPPLE
    item("weapon_grenadesmoke", "sound/misc/w_pkup.wav", ["models/multiplayer/smokegrenade/smokegrenade.md3", "models/multiplayer/smokegrenade/v_smokegrenade.md3", ""], ItemType::Weapon, WeaponId::SmokeMarker, 0), // 25 ITEM_WEAPON_SMOKE_MARKER
    item("weapon_smoketrail", "", ["models/multiplayer/smokegrenade/smokegrenade.md3", "models/multiplayer/smokegrenade/v_smokegrenade.md3", ""], ItemType::Weapon, WeaponId::SmokeTrail, 0), // 26 ITEM_WEAPON_SMOKETRAIL
    item("weapon_medic_heal", "sound/misc/w_pkup.wav", ["models/multiplayer/medpack/medpack.md3", "models/multiplayer/medpack/v_medpack.md3", ""], ItemType::Weapon, WeaponId::Medpack, 0), // 27 ITEM_WEAPON_MEDIC_HEAL
    item("weapon_dynamite", "", ["models/multiplayer/dynamite/dynamite_3rd.md3", "models/weapons2/dynamite/v_dynamite.md3", ""], ItemType::Weapon, WeaponId::Dynamite, 0), // 28 ITEM_WEAPON_DYNAMITE
    item("weapon_flamethrower", "sound/misc/w_pkup.wav", ["models/weapons2/flamethrower/flamethrower.md3", "models/weapons2/flamethrower/v_flamethrower.md3", "models/weapons2/flamethrower/pu_flamethrower.md3"], ItemType::Weapon, WeaponId::Flamethrower, 0), // 29 ITEM_WEAPON_FLAMETHROWER
    item("weapon_mapmortar", "", ["models/weapons2/grenade/grenade.md3", "models/weapons2/grenade/v_grenade.md3", ""], ItemType::Weapon, WeaponId::MapMortar, 0), // 30 ITEM_WEAPON_MAPMORTAR
    item("weapon_class_special", "sound/misc/w_pkup.wav", ["models/multiplayer/pliers/pliers.md3", "models/multiplayer/pliers/v_pliers.md3", ""], ItemType::Weapon, WeaponId::Pliers, 0), // 31 ITEM_WEAPON_PLIERS
    item("weapon_arty", "", ["", "", ""], ItemType::Weapon, WeaponId::Artillery, 0), // 32 ITEM_WEAPON_ARTY
    item("weapon_airstrike", "", ["", "", ""], ItemType::Weapon, WeaponId::Airstrike, 0), // 33 ITEM_WEAPON_AIRSTRIKE
    item("weapon_medic_syringe", "", ["models/multiplayer/syringe/syringe.md3", "models/multiplayer/syringe/v_syringe.md3", ""], ItemType::Weapon, WeaponId::MedicSyringe, 0), // 34 ITEM_WEAPON_MEDIC_SYRINGE
    item("weapon_medic_adrenaline", "", ["models/multiplayer/syringe/syringe.md3", "models/multiplayer/syringe/v_syringe.md3", ""], ItemType::Weapon, WeaponId::Adrenaline, 0), // 35 ITEM_WEAPON_MEDIC_ADRENALINE
    item("weapon_magicammo", "sound/misc/w_pkup.wav", ["models/multiplayer/ammopack/ammopack.md3", "models/multiplayer/ammopack/v_ammopack.md3", "models/multiplayer/ammopack/ammopack_pickup.md3"], ItemType::Weapon, WeaponId::AmmoPack, 0), // 36 ITEM_WEAPON_MAGICAMMO
    item("weapon_magicammo2", "sound/misc/w_pkup.wav", ["models/multiplayer/binocs/v_binocs.md3", "models/multiplayer/binocs/v_binocs.md3", "models/multiplayer/binocs/v_binocs.md3"], ItemType::Weapon, WeaponId::AmmoPack, 0), // 37 ITEM_WEAPON_MAGICAMMO2
    item("weapon_binoculars", "sound/misc/w_pkup.wav", ["", "models/multiplayer/binocs/v_binocs.md3", ""], ItemType::Weapon, WeaponId::Binoculars, 0), // 38 ITEM_WEAPON_BINOCULARS
    item("weapon_kar43", "sound/misc/w_pkup.wav", ["models/multiplayer/kar98/kar98_3rd.md3", "models/multiplayer/kar98/v_kar98.md3", "models/multiplayer/mauser/mauser_pickup.md3"], ItemType::Weapon, WeaponId::K43, 0), // 39 ITEM_WEAPON_K43
    item("weapon_kar43_scope", "", ["models/multiplayer/kar98/kar98_3rd.md3", "models/multiplayer/kar98/v_kar98.md3", "models/multiplayer/mauser/mauser_pickup.md3"], ItemType::Weapon, WeaponId::K43Scope, 0), // 40 ITEM_WEAPON_K43_SCOPE
    item("weapon_kar98Rifle", "sound/misc/w_pkup.wav", ["models/multiplayer/kar98/kar98_3rd.md3", "models/multiplayer/kar98/v_kar98.md3", "models/multiplayer/mauser/mauser_pickup.md3"], ItemType::Weapon, WeaponId::Kar98, 0), // 41 ITEM_WEAPON_KAR98
    item("weapon_gpg40", "sound/misc/w_pkup.wav", ["models/multiplayer/kar98/kar98_3rd.md3", "models/multiplayer/kar98/v_kar98.md3", "models/multiplayer/mauser/mauser_pickup.md3"], ItemType::Weapon, WeaponId::Gpg40, 0), // 42 ITEM_WEAPON_GPG40
    item("weapon_gpg40_allied", "sound/misc/w_pkup.wav", ["models/multiplayer/m1_garand/m1_garand_3rd.md3", "models/multiplayer/m1_garand/v_m1_garand.md3", "models/multiplayer/mauser/mauser_pickup.md3"], ItemType::Weapon, WeaponId::M7, 0), // 43 ITEM_WEAPON_M7
    item("weapon_M1CarbineRifle", "sound/misc/w_pkup.wav", ["models/multiplayer/m1_garand/m1_garand_3rd.md3", "models/multiplayer/m1_garand/v_m1_garand.md3", "models/multiplayer/mauser/mauser_pickup.md3"], ItemType::Weapon, WeaponId::Carbine, 0), // 44 ITEM_WEAPON_CARBINE
    item("weapon_garandRifle", "sound/misc/w_pkup.wav", ["models/multiplayer/m1_garand/m1_garand_3rd.md3", "models/multiplayer/m1_garand/v_m1_garand.md3", "models/multiplayer/mauser/mauser_pickup.md3"], ItemType::Weapon, WeaponId::Garand, 0), // 45 ITEM_WEAPON_GARAND
    item("weapon_garandRifleScope", "", ["models/multiplayer/m1_garand/m1_garand_3rd.md3", "models/multiplayer/m1_garand/v_m1_garand.md3", "models/multiplayer/mauser/mauser_pickup.md3"], ItemType::Weapon, WeaponId::GarandScope, 0), // 46 ITEM_WEAPON_GARAND_SCOPE
    item("weapon_fg42", "sound/misc/w_pkup.wav", ["models/weapons2/fg42/fg42.md3", "models/weapons2/fg42/v_fg42.md3", "models/weapons2/fg42/pu_fg42.md3"], ItemType::Weapon, WeaponId::Fg42, 0), // 47 ITEM_WEAPON_FG42
    item("weapon_fg42scope", "", ["models/weapons2/fg42/fg42.md3", "models/weapons2/fg42/v_fg42.md3", "models/weapons2/fg42/pu_fg42.md3"], ItemType::Weapon, WeaponId::Fg42Scope, 0), // 48 ITEM_WEAPON_FG42_SCOPE
    item("weapon_mortar", "sound/misc/w_pkup.wav", ["models/multiplayer/mortar/mortar_3rd.md3", "models/multiplayer/mortar/v_mortar.md3", ""], ItemType::Weapon, WeaponId::Mortar, 0), // 49 ITEM_WEAPON_MORTAR
    item("weapon_mortar_set", "", ["models/multiplayer/mortar/mortar_3rd.md3", "models/multiplayer/mortar/v_mortar.md3", ""], ItemType::Weapon, WeaponId::MortarSet, 0), // 50 ITEM_WEAPON_MORTAR_SET
    item("weapon_mortar2", "sound/misc/w_pkup.wav", ["models/multiplayer/mortar/mortar_3rd.md3", "models/multiplayer/mortar/v_mortar.md3", ""], ItemType::Weapon, WeaponId::Mortar2, 0), // 51 ITEM_WEAPON_MORTAR2
    item("weapon_mortar2_set", "", ["models/multiplayer/mortar/mortar_3rd.md3", "models/multiplayer/mortar/v_mortar.md3", ""], ItemType::Weapon, WeaponId::Mortar2Set, 0), // 52 ITEM_WEAPON_MORTAR2_SET
    item("weapon_landmine", "", ["models/multiplayer/landmine/landmine.md3", "models/multiplayer/landmine/v_landmine.md3", ""], ItemType::Weapon, WeaponId::Landmine, 0), // 53 ITEM_WEAPON_LANDMINE
    item("weapon_satchel", "", ["models/multiplayer/satchel/satchel.md3", "models/multiplayer/satchel/v_satchel.md3", ""], ItemType::Weapon, WeaponId::Satchel, 0), // 54 ITEM_WEAPON_SATCHEL
    item("weapon_satchelDetonator", "", ["models/multiplayer/satchel/radio.md3", "models/multiplayer/satchel/v_satchel.md3", ""], ItemType::Weapon, WeaponId::SatchelDet, 0), // 55 ITEM_WEAPON_SATCHELDET
    item("weapon_smokebomb", "", ["models/multiplayer/smokebomb/smokebomb.md3", "models/multiplayer/smokebomb/v_smokebomb.md3", ""], ItemType::Weapon, WeaponId::SmokeGrenade, 0), // 56 ITEM_WEAPON_SMOKE_BOMB
    item("weapon_mobile_mg42", "sound/misc/w_pkup.wav", ["models/multiplayer/mg42/mg42_3rd.md3", "models/multiplayer/mg42/v_mg42.md3", ""], ItemType::Weapon, WeaponId::MobileMg42, 0), // 57 ITEM_WEAPON_MOBILE_MG42
    item("weapon_mobile_mg42_set", "", ["models/multiplayer/mg42/mg42_3rd.md3", "models/multiplayer/mg42/v_mg42.md3", ""], ItemType::Weapon, WeaponId::MobileMg42Set, 0), // 58 ITEM_WEAPON_MOBILE_MG42_SET
    item("weapon_mobile_browning_set", "", ["models/weapons2/browning/brown30cal_3rd.md3", "models/weapons2/browning/v_brown30cal.md3", ""], ItemType::Weapon, WeaponId::MobileBrowningSet, 0), // 59 ITEM_WEAPON_MOBILE_BROWNING_SET
    item("weapon_mobile_browning", "sound/misc/w_pkup.wav", ["models/weapons2/browning/brown30cal_3rd.md3", "models/weapons2/browning/v_brown30cal.md3", ""], ItemType::Weapon, WeaponId::MobileBrowning, 0), // 60 ITEM_WEAPON_MOBILE_BROWNING
    item("weapon_silencer", "sound/misc/w_pkup.wav", ["models/weapons2/silencer/silencer.md3", "models/weapons2/silencer/v_silencer.md3", "models/weapons2/silencer/pu_silencer.md3"], ItemType::Weapon, WeaponId::SilencedLuger, 0), // 61 ITEM_WEAPON_SILENCER
    item("weapon_silencedcolt", "sound/misc/w_pkup.wav", ["models/weapons2/colt/colt.md3", "models/multiplayer/silencedcolt/v_silencedcolt.md3", ""], ItemType::Weapon, WeaponId::SilencedColt, 0), // 62 ITEM_WEAPON_SILENCED_COLT
    item("ammo_syringe", "sound/misc/am_pkup.wav", ["", "", ""], ItemType::Ammo, WeaponId::MedicSyringe, 0), // 63 ITEM_AMMO_SYRINGE
    item("ammo_smoke_grenade", "sound/misc/am_pkup.wav", ["", "", ""], ItemType::Ammo, WeaponId::SmokeGrenade, 0), // 64 ITEM_AMMO_SMOKE_GRENADE
    item("ammo_dynamite", "sound/misc/am_pkup.wav", ["", "", ""], ItemType::Ammo, WeaponId::Dynamite, 0), // 65 ITEM_AMMO_DYNAMITE
    item("ammo_disguise", "sound/misc/am_pkup.wav", ["", "", ""], ItemType::Ammo, WeaponId::None, 0), // 66 ITEM_AMMO_DISGUISE
    item("ammo_airstrike", "sound/misc/am_pkup.wav", ["", "", ""], ItemType::Ammo, WeaponId::SmokeMarker, 0), // 67 ITEM_AMMO_AIRSTRIKE
    item("ammo_landmine", "sound/misc/am_pkup.wav", ["", "", ""], ItemType::Ammo, WeaponId::Landmine, 0), // 68 ITEM_AMMO_LANDMINE
    item("ammo_satchel_charge", "sound/misc/am_pkup.wav", ["", "", ""], ItemType::Ammo, WeaponId::Satchel, 0), // 69 ITEM_AMMO_SATCHEL_CHARGE
    item("ammo_9mm_small", "sound/misc/am_pkup.wav", ["", "", ""], ItemType::Ammo, WeaponId::Luger, 0), // 70 ITEM_AMMO_9MM_SMALL
    item("ammo_9mm", "sound/misc/am_pkup.wav", ["", "", ""], ItemType::Ammo, WeaponId::Luger, 0), // 71 ITEM_AMMO_9MM
    item("ammo_9mm_large", "sound/misc/am_pkup.wav", ["", "", ""], ItemType::Ammo, WeaponId::Luger, 0), // 72 ITEM_AMMO_9MM_LARGE
    item("ammo_45cal_small", "sound/misc/am_pkup.wav", ["", "", ""], ItemType::Ammo, WeaponId::Colt, 0), // 73 ITEM_AMMO_45CAL_SMALL
    item("ammo_45cal", "sound/misc/am_pkup.wav", ["", "", ""], ItemType::Ammo, WeaponId::Colt, 0), // 74 ITEM_AMMO_45CAL
    item("ammo_45cal_large", "sound/misc/am_pkup.wav", ["", "", ""], ItemType::Ammo, WeaponId::Colt, 0), // 75 ITEM_AMMO_45CAL_LARGE
    item("ammo_30cal_small", "sound/misc/am_pkup.wav", ["", "", ""], ItemType::Ammo, WeaponId::Garand, 0), // 76 ITEM_AMMO_30CAL_SMALL
    item("ammo_30cal", "sound/misc/am_pkup.wav", ["", "", ""], ItemType::Ammo, WeaponId::Garand, 0), // 77 ITEM_AMMO_30CAL
    item("ammo_30cal_large", "sound/misc/am_pkup.wav", ["", "", ""], ItemType::Ammo, WeaponId::Garand, 0), // 78 ITEM_AMMO_30CAL_LARGE
    item("team_CTF_redflag", "sound/misc/w_pkup.wav", ["", "", ""], ItemType::Team, WeaponId::None, PW_REDFLAG), // 79 ITEM_RED_FLAG
    item("team_CTF_blueflag", "sound/misc/w_pkup.wav", ["", "", ""], ItemType::Team, WeaponId::None, PW_BLUEFLAG), // 80 ITEM_BLUE_FLAG
];

/// Number of vanilla `etmain` 2.60b `bg_itemlist` entries (`bg_numItems + 1`).
pub const ITEM_MAX_ITEMS_ETMAIN: usize = 76;

/// Vanilla `etmain` 2.60b `bg_itemlist` (W:ET GPL `src/game/bg_misc.c`): has `item_treasure`,
/// `weapon_tripmine` and a second `weapon_medic_heal`, lacks the ET:Legacy additions (Ka-Bar,
/// MP34, Bazooka, airstrike, mortar2, Browning). `giTag` weapons without a [`WeaponId`]
/// (`WP_TRIPMINE`) map to [`WeaponId::None`].
#[rustfmt::skip]
pub static BG_ITEMLIST_ETMAIN: [ItemDef; ITEM_MAX_ITEMS_ETMAIN] = [
    item("", "", ["", "", ""], ItemType::Bad, WeaponId::None, 0), // 0
    item("item_treasure", "sound/pickup/treasure/gold.wav", ["models/powerups/treasure/goldbar.md3", "", ""], ItemType::Treasure, WeaponId::None, 0), // 1
    item("item_health_small", "sound/items/n_health.wav", ["models/powerups/health/health_s.md3", "", ""], ItemType::Health, WeaponId::None, 0), // 2
    item("item_health", "sound/misc/health_pickup.wav", ["models/multiplayer/medpack/medpack_pickup.md3", "", ""], ItemType::Health, WeaponId::None, 0), // 3
    item("item_health_large", "sound/misc/health_pickup.wav", ["models/multiplayer/medpack/medpack_pickup.md3", "", ""], ItemType::Health, WeaponId::None, 0), // 4
    item("item_health_cabinet", "sound/misc/health_pickup.wav", ["", "", ""], ItemType::Weapon, WeaponId::None, 0), // 5
    item("item_health_turkey", "sound/items/hot_pickup.wav", ["models/powerups/health/health_t3.md3", "models/powerups/health/health_t2.md3", "models/powerups/health/health_t1.md3"], ItemType::Health, WeaponId::None, 0), // 6
    item("item_health_breadandmeat", "sound/items/cold_pickup.wav", ["models/powerups/health/health_b3.md3", "models/powerups/health/health_b2.md3", "models/powerups/health/health_b1.md3"], ItemType::Health, WeaponId::None, 0), // 7
    item("item_health_wall", "sound/items/n_health.wav", ["models/powerups/health/health_w.md3", "", ""], ItemType::Health, WeaponId::None, 0), // 8
    item("weapon_knife", "sound/misc/w_pkup.wav", ["models/multiplayer/knife/knife.md3", "models/multiplayer/knife/v_knife.md3", ""], ItemType::Weapon, WeaponId::Knife, 0), // 9
    item("weapon_luger", "sound/misc/w_pkup.wav", ["models/weapons2/luger/luger.md3", "models/weapons2/luger/v_luger.md3", ""], ItemType::Weapon, WeaponId::Luger, 0), // 10
    item("weapon_akimboluger", "sound/misc/w_pkup.wav", ["models/weapons2/luger/luger.md3", "models/weapons2/akimbo_luger/v_akimbo_luger.md3", ""], ItemType::Weapon, WeaponId::AkimboLuger, 0), // 11
    item("weapon_akimbosilencedluger", "sound/misc/w_pkup.wav", ["models/weapons2/luger/luger.md3", "models/weapons2/akimbo_luger/v_akimbo_luger.md3", ""], ItemType::Weapon, WeaponId::AkimboSilencedLuger, 0), // 12
    item("weapon_thompson", "sound/misc/w_pkup.wav", ["models/weapons2/thompson/thompson.md3", "models/weapons2/thompson/v_thompson.md3", ""], ItemType::Weapon, WeaponId::Thompson, 0), // 13
    item("weapon_dummy", "", ["", "", ""], ItemType::Weapon, WeaponId::DummyMg42, 0), // 14
    item("weapon_sten", "sound/misc/w_pkup.wav", ["models/weapons2/sten/sten.md3", "models/weapons2/sten/v_sten.md3", ""], ItemType::Weapon, WeaponId::Sten, 0), // 15
    item("weapon_colt", "sound/misc/w_pkup.wav", ["models/weapons2/colt/colt.md3", "models/weapons2/colt/v_colt.md3", ""], ItemType::Weapon, WeaponId::Colt, 0), // 16
    item("weapon_akimbocolt", "sound/misc/w_pkup.wav", ["models/weapons2/colt/colt.md3", "models/weapons2/akimbo_colt/v_akimbo_colt.md3", ""], ItemType::Weapon, WeaponId::AkimboColt, 0), // 17
    item("weapon_akimbosilencedcolt", "sound/misc/w_pkup.wav", ["models/weapons2/colt/colt.md3", "models/weapons2/akimbo_colt/v_akimbo_colt.md3", ""], ItemType::Weapon, WeaponId::AkimboSilencedColt, 0), // 18
    item("weapon_mp40", "sound/misc/w_pkup.wav", ["models/weapons2/mp40/mp40.md3", "models/weapons2/mp40/v_mp40.md3", ""], ItemType::Weapon, WeaponId::Mp40, 0), // 19
    item("weapon_panzerfaust", "sound/misc/w_pkup.wav", ["models/weapons2/panzerfaust/pf.md3", "models/weapons2/panzerfaust/v_pf.md3", ""], ItemType::Weapon, WeaponId::Panzerfaust, 0), // 20
    item("weapon_grenadelauncher", "sound/misc/w_pkup.wav", ["models/weapons2/grenade/grenade.md3", "models/weapons2/grenade/v_grenade.md3", ""], ItemType::Weapon, WeaponId::GrenadeLauncher, 0), // 21
    item("weapon_grenadepineapple", "sound/misc/w_pkup.wav", ["models/weapons2/grenade/pineapple.md3", "models/weapons2/grenade/v_pineapple.md3", ""], ItemType::Weapon, WeaponId::GrenadePineapple, 0), // 22
    item("weapon_grenadesmoke", "sound/misc/w_pkup.wav", ["models/multiplayer/smokegrenade/smokegrenade.md3", "models/multiplayer/smokegrenade/v_smokegrenade.md3", ""], ItemType::Weapon, WeaponId::SmokeMarker, 0), // 23
    item("weapon_smoketrail", "sound/misc/w_pkup.wav", ["models/multiplayer/smokegrenade/smokegrenade.md3", "models/multiplayer/smokegrenade/v_smokegrenade.md3", ""], ItemType::Weapon, WeaponId::SmokeTrail, 0), // 24
    item("weapon_medic_heal", "sound/misc/w_pkup.wav", ["models/multiplayer/medpack/medpack.md3", "models/multiplayer/medpack/v_medpack.md3", ""], ItemType::Weapon, WeaponId::Medpack, 0), // 25
    item("weapon_dynamite", "sound/misc/w_pkup.wav", ["models/multiplayer/dynamite/dynamite_3rd.md3", "models/weapons2/dynamite/v_dynamite.md3", ""], ItemType::Weapon, WeaponId::Dynamite, 0), // 26
    item("weapon_flamethrower", "sound/misc/w_pkup.wav", ["models/weapons2/flamethrower/flamethrower.md3", "models/weapons2/flamethrower/v_flamethrower.md3", "models/weapons2/flamethrower/pu_flamethrower.md3"], ItemType::Weapon, WeaponId::Flamethrower, 0), // 27
    item("weapon_mapmortar", "sound/misc/w_pkup.wav", ["models/weapons2/grenade/grenade.md3", "models/weapons2/grenade/v_grenade.md3", ""], ItemType::Weapon, WeaponId::MapMortar, 0), // 28
    item("weapon_class_special", "sound/misc/w_pkup.wav", ["models/multiplayer/pliers/pliers.md3", "models/multiplayer/pliers/v_pliers.md3", ""], ItemType::Weapon, WeaponId::Pliers, 0), // 29
    item("weapon_arty", "sound/misc/w_pkup.wav", ["models/multiplayer/syringe/syringe.md3", "models/multiplayer/syringe/v_syringe.md3", ""], ItemType::Weapon, WeaponId::Artillery, 0), // 30
    item("weapon_medic_syringe", "sound/misc/w_pkup.wav", ["models/multiplayer/syringe/syringe.md3", "models/multiplayer/syringe/v_syringe.md3", ""], ItemType::Weapon, WeaponId::MedicSyringe, 0), // 31
    item("weapon_medic_adrenaline", "sound/misc/w_pkup.wav", ["models/multiplayer/syringe/syringe.md3", "models/multiplayer/syringe/v_syringe.md3", ""], ItemType::Weapon, WeaponId::Adrenaline, 0), // 32
    item("weapon_magicammo", "sound/misc/w_pkup.wav", ["models/multiplayer/ammopack/ammopack.md3", "models/multiplayer/ammopack/v_ammopack.md3", "models/multiplayer/ammopack/ammopack_pickup.md3"], ItemType::Weapon, WeaponId::AmmoPack, 0), // 33
    item("weapon_magicammo2", "sound/misc/w_pkup.wav", ["models/multiplayer/binocs/v_binocs.md3", "models/multiplayer/binocs/v_binocs.md3", "models/multiplayer/binocs/v_binocs.md3"], ItemType::Weapon, WeaponId::AmmoPack, 0), // 34
    item("weapon_binoculars", "sound/misc/w_pkup.wav", ["", "models/multiplayer/binocs/v_binocs.md3", ""], ItemType::Weapon, WeaponId::Binoculars, 0), // 35
    item("weapon_kar43", "sound/misc/w_pkup.wav", ["models/multiplayer/kar98/kar98_3rd.md3", "models/multiplayer/kar98/v_kar98.md3", "models/multiplayer/mauser/mauser_pickup.md3"], ItemType::Weapon, WeaponId::K43, 0), // 36
    item("weapon_kar43_scope", "sound/misc/w_pkup.wav", ["models/multiplayer/kar98/kar98_3rd.md3", "models/multiplayer/kar98/v_kar98.md3", "models/multiplayer/mauser/mauser_pickup.md3"], ItemType::Weapon, WeaponId::K43Scope, 0), // 37
    item("weapon_kar98Rifle", "sound/misc/w_pkup.wav", ["models/multiplayer/kar98/kar98_3rd.md3", "models/multiplayer/kar98/v_kar98.md3", "models/multiplayer/mauser/mauser_pickup.md3"], ItemType::Weapon, WeaponId::Kar98, 0), // 38
    item("weapon_gpg40", "sound/misc/w_pkup.wav", ["models/multiplayer/kar98/kar98_3rd.md3", "models/multiplayer/kar98/v_kar98.md3", "models/multiplayer/mauser/mauser_pickup.md3"], ItemType::Weapon, WeaponId::Gpg40, 0), // 39
    item("weapon_gpg40_allied", "sound/misc/w_pkup.wav", ["models/multiplayer/m1_garand/m1_garand_3rd.md3", "models/multiplayer/m1_garand/v_m1_garand.md3", "models/multiplayer/mauser/mauser_pickup.md3"], ItemType::Weapon, WeaponId::M7, 0), // 40
    item("weapon_M1CarbineRifle", "sound/misc/w_pkup.wav", ["models/multiplayer/m1_garand/m1_garand_3rd.md3", "models/multiplayer/m1_garand/v_m1_garand.md3", "models/multiplayer/mauser/mauser_pickup.md3"], ItemType::Weapon, WeaponId::Carbine, 0), // 41
    item("weapon_garandRifle", "sound/misc/w_pkup.wav", ["models/multiplayer/m1_garand/m1_garand_3rd.md3", "models/multiplayer/m1_garand/v_m1_garand.md3", "models/multiplayer/mauser/mauser_pickup.md3"], ItemType::Weapon, WeaponId::Garand, 0), // 42
    item("weapon_garandRifleScope", "sound/misc/w_pkup.wav", ["models/multiplayer/m1_garand/m1_garand_3rd.md3", "models/multiplayer/m1_garand/v_m1_garand.md3", "models/multiplayer/mauser/mauser_pickup.md3"], ItemType::Weapon, WeaponId::GarandScope, 0), // 43
    item("weapon_fg42", "sound/misc/w_pkup.wav", ["models/weapons2/fg42/fg42.md3", "models/weapons2/fg42/v_fg42.md3", "models/weapons2/fg42/pu_fg42.md3"], ItemType::Weapon, WeaponId::Fg42, 0), // 44
    item("weapon_fg42scope", "sound/misc/w_pkup.wav", ["models/weapons2/fg42/fg42.md3", "models/weapons2/fg42/v_fg42.md3", "models/weapons2/fg42/pu_fg42.md3"], ItemType::Weapon, WeaponId::Fg42Scope, 0), // 45
    item("weapon_mortar", "sound/misc/w_pkup.wav", ["models/multiplayer/mortar/mortar_3rd.md3", "models/multiplayer/mortar/v_mortar.md3", ""], ItemType::Weapon, WeaponId::Mortar, 0), // 46
    item("weapon_mortar_set", "sound/misc/w_pkup.wav", ["models/multiplayer/mortar/mortar_3rd.md3", "models/multiplayer/mortar/v_mortar.md3", ""], ItemType::Weapon, WeaponId::MortarSet, 0), // 47
    item("weapon_landmine", "", ["models/multiplayer/landmine/landmine.md3", "models/multiplayer/landmine/v_landmine.md3", ""], ItemType::Weapon, WeaponId::Landmine, 0), // 48
    item("weapon_satchel", "sound/misc/w_pkup.wav", ["models/multiplayer/satchel/satchel.md3", "models/multiplayer/satchel/v_satchel.md3", ""], ItemType::Weapon, WeaponId::Satchel, 0), // 49
    item("weapon_satchelDetonator", "", ["models/multiplayer/satchel/radio.md3", "models/multiplayer/satchel/v_satchel.md3", ""], ItemType::Weapon, WeaponId::SatchelDet, 0), // 50
    item("weapon_smokebomb", "", ["models/multiplayer/smokebomb/smokebomb.md3", "models/multiplayer/smokebomb/v_smokebomb.md3", ""], ItemType::Weapon, WeaponId::SmokeGrenade, 0), // 51
    item("weapon_tripmine", "sound/misc/w_pkup.wav", ["models/multiplayer/dynamite/dynamite_3rd.md3", "models/weapons2/dynamite/v_dynamite.md3", ""], ItemType::Weapon, WeaponId::None, 0), // 52 (WP_TRIPMINE)
    item("weapon_mobile_mg42", "sound/misc/w_pkup.wav", ["models/multiplayer/mg42/mg42_3rd.md3", "models/multiplayer/mg42/v_mg42.md3", ""], ItemType::Weapon, WeaponId::MobileMg42, 0), // 53
    item("weapon_mobile_mg42_set", "sound/misc/w_pkup.wav", ["models/multiplayer/mg42/mg42_3rd.md3", "models/multiplayer/mg42/v_mg42.md3", ""], ItemType::Weapon, WeaponId::MobileMg42Set, 0), // 54
    item("weapon_silencer", "sound/misc/w_pkup.wav", ["models/weapons2/silencer/silencer.md3", "models/weapons2/silencer/v_silencer.md3", "models/weapons2/silencer/pu_silencer.md3"], ItemType::Weapon, WeaponId::SilencedLuger, 0), // 55
    item("weapon_silencedcolt", "sound/misc/w_pkup.wav", ["models/weapons2/colt/colt.md3", "models/multiplayer/silencedcolt/v_silencedcolt.md3", ""], ItemType::Weapon, WeaponId::SilencedColt, 0), // 56
    item("weapon_medic_heal", "sound/misc/w_pkup.wav", ["models/multiplayer/medpack/medpack.md3", "models/multiplayer/medpack/v_medpack.md3", ""], ItemType::Weapon, WeaponId::Medpack, 0), // 57
    item("ammo_syringe", "sound/misc/am_pkup.wav", ["models/ammo/syringe/syringe.md3", "", ""], ItemType::Ammo, WeaponId::MedicSyringe, 0), // 58
    item("ammo_smoke_grenade", "sound/misc/am_pkup.wav", ["models/ammo/smoke_grenade/smoke_grenade.md3", "", ""], ItemType::Ammo, WeaponId::SmokeGrenade, 0), // 59
    item("ammo_dynamite", "sound/misc/am_pkup.wav", ["models/ammo/dynamite/dynamite.md3", "", ""], ItemType::Ammo, WeaponId::Dynamite, 0), // 60
    item("ammo_disguise", "sound/misc/am_pkup.wav", ["models/ammo/disguise/disguise.md3", "", ""], ItemType::Ammo, WeaponId::None, 0), // 61
    item("ammo_airstrike", "sound/misc/am_pkup.wav", ["models/ammo/disguise/disguise.md3", "", ""], ItemType::Ammo, WeaponId::SmokeMarker, 0), // 62
    item("ammo_landmine", "sound/misc/am_pkup.wav", ["models/ammo/landmine/landmine.md3", "", ""], ItemType::Ammo, WeaponId::Landmine, 0), // 63
    item("ammo_satchel_charge", "sound/misc/am_pkup.wav", ["models/ammo/satchel/satchel.md3", "", ""], ItemType::Ammo, WeaponId::Satchel, 0), // 64
    item("ammo_9mm_small", "sound/misc/am_pkup.wav", ["models/powerups/ammo/am9mm_s.md3", "", ""], ItemType::Ammo, WeaponId::Luger, 0), // 65
    item("ammo_9mm", "sound/misc/am_pkup.wav", ["models/powerups/ammo/am9mm_m.md3", "", ""], ItemType::Ammo, WeaponId::Luger, 0), // 66
    item("ammo_9mm_large", "sound/misc/am_pkup.wav", ["models/powerups/ammo/am9mm_l.md3", "", ""], ItemType::Ammo, WeaponId::Luger, 0), // 67
    item("ammo_45cal_small", "sound/misc/am_pkup.wav", ["models/powerups/ammo/am45cal_s.md3", "", ""], ItemType::Ammo, WeaponId::Colt, 0), // 68
    item("ammo_45cal", "sound/misc/am_pkup.wav", ["models/powerups/ammo/am45cal_m.md3", "", ""], ItemType::Ammo, WeaponId::Colt, 0), // 69
    item("ammo_45cal_large", "sound/misc/am_pkup.wav", ["models/powerups/ammo/am45cal_l.md3", "", ""], ItemType::Ammo, WeaponId::Colt, 0), // 70
    item("ammo_30cal_small", "sound/misc/am_pkup.wav", ["models/powerups/ammo/am30cal_s.md3", "", ""], ItemType::Ammo, WeaponId::Garand, 0), // 71
    item("ammo_30cal", "sound/misc/am_pkup.wav", ["models/powerups/ammo/am30cal_m.md3", "", ""], ItemType::Ammo, WeaponId::Garand, 0), // 72
    item("ammo_30cal_large", "sound/misc/am_pkup.wav", ["models/powerups/ammo/am30cal_l.md3", "", ""], ItemType::Ammo, WeaponId::Garand, 0), // 73
    item("team_CTF_redflag", "", ["", "", ""], ItemType::Team, WeaponId::None, PW_REDFLAG), // 74
    item("team_CTF_blueflag", "", ["", "", ""], ItemType::Team, WeaponId::None, PW_BLUEFLAG), // 75
];

/// Number of No Quarter 1.2.9 `bg_itemlist` entries (`bg_numItems + 1`).
pub const ITEM_MAX_ITEMS_NOQUARTER: usize = 114;

/// No Quarter 1.2.9 `bg_itemlist` (`src/game/bg_misc.c`): prepends 14 powerup/uniform/helmet items
/// and adds No Quarter weapons (`weapon_shotgun`, `weapon_BAR`, `weapon_StG44`, `weapon_StenMkII`,
/// `weapon_venom`, `weapon_poison_syringe`, `weapon_mp34`, `weapon_bazooka`, etc.) plus per-weapon
/// ammo boxes (`models/ammo/*.md3`).
#[rustfmt::skip]
pub static BG_ITEMLIST_NOQUARTER: [ItemDef; ITEM_MAX_ITEMS_NOQUARTER] = [
    item("", "", ["", "", ""], ItemType::Bad, WeaponId::None, 0), // 0
    item("item_adrenaline", "sound/player/default/blank.wav", ["models/powerups/adrenaline.md3", "", ""], ItemType::Treasure, WeaponId::None, 0), // 1
    item("item_flakJacket", "sound/pickup/powerups/flakjacket.wav", ["models/powerups/flakjacket.md3", "", ""], ItemType::Treasure, WeaponId::None, 0), // 2
    item("item_helmetshield", "sound/pickup/powerups/helmet.wav", ["models/players/temperate/axis/helmetArmor.md3", "", ""], ItemType::Treasure, WeaponId::None, 0), // 3
    item("item_helmet", "sound/pickup/powerups/helmet.wav", ["models/powerups/helmet.md3", "", ""], ItemType::Treasure, WeaponId::None, 0), // 4
    item("item_axisSoldierUniform", "sound/pickup/powerups/uniform.wav", ["models/powerups/uniforms/axisSoldier.md3", "", ""], ItemType::Treasure, WeaponId::None, 0), // 5
    item("item_axisMedicUniform", "sound/pickup/powerups/uniform.wav", ["models/powerups/uniforms/axisMedic.md3", "", ""], ItemType::Treasure, WeaponId::None, 0), // 6
    item("item_axisEngineerOpsUniform", "sound/pickup/powerups/uniform.wav", ["models/powerups/uniforms/axisEngineer.md3", "", ""], ItemType::Treasure, WeaponId::None, 0), // 7
    item("item_axisFieldOpsUniform", "sound/pickup/powerups/uniform.wav", ["models/powerups/uniforms/axisFieldOps.md3", "", ""], ItemType::Treasure, WeaponId::None, 0), // 8
    item("item_axisCovertOpsUniform", "sound/pickup/powerups/uniform.wav", ["models/powerups/uniforms/axisCovertOps.md3", "", ""], ItemType::Treasure, WeaponId::None, 0), // 9
    item("item_alliedSoldierUniform", "sound/pickup/powerups/uniform.wav", ["models/powerups/uniforms/alliedSoldier.md3", "", ""], ItemType::Treasure, WeaponId::None, 0), // 10
    item("item_alliedMedicUniform", "sound/pickup/powerups/uniform.wav", ["models/powerups/uniforms/alliedMedic.md3", "", ""], ItemType::Treasure, WeaponId::None, 0), // 11
    item("item_alliedEngineerOpsUniform", "sound/pickup/powerups/uniform.wav", ["models/powerups/uniforms/alliedEngineer.md3", "", ""], ItemType::Treasure, WeaponId::None, 0), // 12
    item("item_alliedFieldOpsUniform", "sound/pickup/powerups/uniform.wav", ["models/powerups/uniforms/alliedFieldOps.md3", "", ""], ItemType::Treasure, WeaponId::None, 0), // 13
    item("item_alliedCovertOpsUniform", "sound/pickup/powerups/uniform.wav", ["models/powerups/uniforms/alliedCovertOps.md3", "", ""], ItemType::Treasure, WeaponId::None, 0), // 14
    item("item_health_cabinet", "sound/misc/health_pickup.wav", ["", "", ""], ItemType::Health, WeaponId::None, 0), // 15
    item("item_health", "sound/misc/health_pickup.wav", ["models/multiplayer/medpack/medpack_pickup.md3", "", ""], ItemType::Health, WeaponId::Medpack, 0), // 16
    item("item_health_large", "sound/misc/health_pickup.wav", ["models/multiplayer/medpack/medpack_pickup.md3", "", ""], ItemType::Health, WeaponId::None, 0), // 17
    item("item_health_small", "sound/items/n_health.wav", ["", "", ""], ItemType::Health, WeaponId::None, 0), // 18
    item("item_health_turkey", "sound/items/hot_pickup.wav", ["models/powerups/health/health_t3.md3", "models/powerups/health/health_t2.md3", "models/powerups/health/health_t1.md3"], ItemType::Health, WeaponId::None, 0), // 19
    item("item_health_breadandmeat", "sound/items/cold_pickup.wav", ["models/powerups/health/health_b3.md3", "models/powerups/health/health_b2.md3", "models/powerups/health/health_b1.md3"], ItemType::Health, WeaponId::None, 0), // 20
    item("item_health_wall", "sound/items/n_health.wav", ["", "", ""], ItemType::Health, WeaponId::None, 0), // 21
    item("weapon_mp40", "sound/misc/w_pkup.wav", ["models/weapons2/mp40/mp40.md3", "models/weapons2/mp40/v_mp40.md3", ""], ItemType::Weapon, WeaponId::Mp40, 0), // 22
    item("weapon_thompson", "sound/misc/w_pkup.wav", ["models/weapons2/thompson/thompson.md3", "models/weapons2/thompson/v_thompson.md3", ""], ItemType::Weapon, WeaponId::Thompson, 0), // 23
    item("weapon_akimboluger", "sound/misc/w_pkup.wav", ["", "models/weapons2/akimbo_luger/v_akimbo_luger.md3", ""], ItemType::Weapon, WeaponId::AkimboLuger, 0), // 24
    item("weapon_akimbosilencedluger", "sound/misc/w_pkup.wav", ["", "models/weapons2/akimbo_luger/v_akimbo_luger.md3", ""], ItemType::Weapon, WeaponId::AkimboSilencedLuger, 0), // 25
    item("weapon_luger", "sound/misc/w_pkup.wav", ["", "models/weapons2/luger/v_luger.md3", ""], ItemType::Weapon, WeaponId::Luger, 0), // 26
    item("weapon_silencedcolt", "sound/misc/w_pkup.wav", ["", "models/multiplayer/silencedcolt/v_silencedcolt.md3", ""], ItemType::Weapon, WeaponId::SilencedColt, 0), // 27
    item("weapon_sten", "sound/misc/w_pkup.wav", ["models/weapons2/sten/sten.md3", "models/weapons2/sten/v_sten.md3", ""], ItemType::Weapon, WeaponId::Sten, 0), // 28
    item("weapon_colt", "sound/misc/w_pkup.wav", ["", "models/weapons2/colt/v_colt.md3", ""], ItemType::Weapon, WeaponId::Colt, 0), // 29
    item("weapon_akimbocolt", "sound/misc/w_pkup.wav", ["", "models/weapons2/akimbo_colt/v_akimbo_colt.md3", ""], ItemType::Weapon, WeaponId::AkimboColt, 0), // 30
    item("weapon_akimbosilencedcolt", "sound/misc/w_pkup.wav", ["", "models/weapons2/akimbo_colt/v_akimbo_colt.md3", ""], ItemType::Weapon, WeaponId::AkimboSilencedColt, 0), // 31
    item("weapon_knife", "sound/misc/w_pkup.wav", ["models/multiplayer/knife/knife.md3", "models/multiplayer/knife/v_knife.md3", ""], ItemType::Weapon, WeaponId::Knife, 0), // 32
    item("weapon_panzerfaust", "sound/misc/w_pkup.wav", ["models/weapons2/panzerfaust/pf.md3", "models/weapons2/panzerfaust/v_pf.md3", ""], ItemType::Weapon, WeaponId::Panzerfaust, 0), // 33
    item("weapon_grenadelauncher", "sound/misc/w_pkup.wav", ["", "models/weapons2/grenade/v_grenade.md3", ""], ItemType::Weapon, WeaponId::GrenadeLauncher, 0), // 34
    item("weapon_grenadepineapple", "sound/misc/w_pkup.wav", ["models/weapons2/grenade/pineapple.md3", "models/weapons2/grenade/v_pineapple.md3", ""], ItemType::Weapon, WeaponId::GrenadePineapple, 0), // 35
    item("weapon_grenadesmoke", "sound/misc/w_pkup.wav", ["models/multiplayer/smokegrenade/smokegrenade.md3", "models/multiplayer/smokegrenade/v_smokegrenade.md3", ""], ItemType::Weapon, WeaponId::SmokeMarker, 0), // 36
    item("weapon_smoketrail", "sound/misc/w_pkup.wav", ["models/multiplayer/smokegrenade/smokegrenade.md3", "models/multiplayer/smokegrenade/v_smokegrenade.md3", ""], ItemType::Weapon, WeaponId::SmokeTrail, 0), // 37
    item("weapon_medic_heal", "sound/misc/w_pkup.wav", ["models/multiplayer/medpack/medpack.md3", "models/multiplayer/medpack/v_medpack.md3", ""], ItemType::Weapon, WeaponId::Medpack, 0), // 38
    item("weapon_dynamite", "sound/misc/w_pkup.wav", ["models/multiplayer/dynamite/dynamite_3rd.md3", "models/weapons2/dynamite/v_dynamite.md3", ""], ItemType::Weapon, WeaponId::Dynamite, 0), // 39
    item("weapon_flamethrower", "sound/misc/w_pkup.wav", ["", "models/weapons2/flamethrower/v_flamethrower.md3", "models/weapons2/flamethrower/pu_flamethrower.md3"], ItemType::Weapon, WeaponId::Flamethrower, 0), // 40
    item("weapon_class_special", "sound/misc/w_pkup.wav", ["models/multiplayer/pliers/pliers.md3", "models/multiplayer/pliers/v_pliers.md3", ""], ItemType::Weapon, WeaponId::Pliers, 0), // 41
    item("weapon_arty", "sound/misc/w_pkup.wav", ["models/multiplayer/syringe/syringe.md3", "models/multiplayer/syringe/v_syringe.md3", ""], ItemType::Weapon, WeaponId::Artillery, 0), // 42
    item("weapon_medic_syringe", "sound/misc/w_pkup.wav", ["models/multiplayer/syringe/syringe.md3", "models/multiplayer/syringe/v_syringe.md3", ""], ItemType::Weapon, WeaponId::MedicSyringe, 0), // 43
    mod_item("weapon_poison_syringe", "sound/misc/w_pkup.wav", ["models/multiplayer/syringe/syringe.md3", "models/multiplayer/syringe/v_syringe.md3", ""], ItemType::Weapon, WeaponId::MedicSyringe, etgold_physics::WP_MOD_POISON_SYRINGE, 0), // 44
    item("weapon_medic_adrenaline", "sound/misc/w_pkup.wav", ["models/multiplayer/syringe/syringe.md3", "models/multiplayer/syringe/v_syringe.md3", ""], ItemType::Weapon, WeaponId::Adrenaline, 0), // 45
    item("weapon_magicammo", "sound/misc/w_pkup.wav", ["models/multiplayer/ammopack/ammopack.md3", "models/multiplayer/ammopack/v_ammopack.md3", "models/multiplayer/ammopack/ammopack_pickup.md3"], ItemType::Weapon, WeaponId::AmmoPack, 0), // 46
    item("weapon_magicammo2", "sound/misc/w_pkup.wav", ["models/multiplayer/binocs/v_binocs.md3", "models/multiplayer/binocs/v_binocs.md3", "models/multiplayer/binocs/v_binocs.md3"], ItemType::Weapon, WeaponId::AmmoPack, 0), // 47
    item("weapon_magicammo3", "sound/misc/w_pkup.wav", ["models/multiplayer/binocs/v_binocs.md3", "models/multiplayer/binocs/v_binocs.md3", "models/multiplayer/binocs/v_binocs.md3"], ItemType::Weapon, WeaponId::AmmoPack, 0), // 48
    item("weapon_binoculars", "sound/misc/w_pkup.wav", ["", "models/multiplayer/binocs/v_binocs.md3", ""], ItemType::Weapon, WeaponId::Binoculars, 0), // 49
    item("weapon_kar43", "sound/misc/w_pkup.wav", ["models/multiplayer/kar98/kar98_3rd.md3", "models/multiplayer/kar98/v_kar98.mdc", ""], ItemType::Weapon, WeaponId::K43, 0), // 50
    item("weapon_kar43_scope", "sound/misc/w_pkup.wav", ["models/multiplayer/kar98/kar98_3rd.md3", "models/multiplayer/kar98/v_kar98.mdc", ""], ItemType::Weapon, WeaponId::K43Scope, 0), // 51
    item("weapon_kar98Rifle", "sound/misc/w_pkup.wav", ["models/multiplayer/kar98/kar98_3rd.md3", "models/multiplayer/kar98/v_kar98.mdc", ""], ItemType::Weapon, WeaponId::Kar98, 0), // 52
    item("weapon_gpg40", "sound/misc/w_pkup.wav", ["models/multiplayer/kar98/kar98_3rd.md3", "models/multiplayer/kar98/v_kar98.mdc", ""], ItemType::Weapon, WeaponId::Gpg40, 0), // 53
    item("weapon_gpg40_allied", "sound/misc/w_pkup.wav", ["models/multiplayer/m1_garand/m1_garand_3rd.md3", "models/multiplayer/m1_garand/v_m1_garand.md3", ""], ItemType::Weapon, WeaponId::M7, 0), // 54
    item("weapon_M1CarbineRifle", "sound/misc/w_pkup.wav", ["models/multiplayer/m1_garand/m1_garand_3rd.md3", "models/multiplayer/m1_garand/v_m1_garand.md3", ""], ItemType::Weapon, WeaponId::Carbine, 0), // 55
    item("weapon_garandRifle", "sound/misc/w_pkup.wav", ["models/multiplayer/m1_garand/m1_garand_3rd.md3", "models/multiplayer/m1_garand/v_m1_garand.md3", ""], ItemType::Weapon, WeaponId::Garand, 0), // 56
    item("weapon_garandRifleScope", "sound/misc/w_pkup.wav", ["models/multiplayer/m1_garand/m1_garand_3rd.md3", "models/multiplayer/m1_garand/v_m1_garand.md3", ""], ItemType::Weapon, WeaponId::GarandScope, 0), // 57
    item("weapon_fg42", "sound/misc/w_pkup.wav", ["models/weapons2/fg42/fg42.md3", "models/weapons2/fg42/v_fg42.md3", ""], ItemType::Weapon, WeaponId::Fg42, 0), // 58
    item("weapon_fg42scope", "sound/misc/w_pkup.wav", ["models/weapons2/fg42/fg42.md3", "models/weapons2/fg42/v_fg42.md3", ""], ItemType::Weapon, WeaponId::Fg42Scope, 0), // 59
    item("weapon_mortar", "sound/misc/w_pkup.wav", ["models/multiplayer/mortar/mortar_3rd.md3", "models/multiplayer/mortar/v_mortar.md3", ""], ItemType::Weapon, WeaponId::Mortar, 0), // 60
    item("weapon_mortar_set", "sound/misc/w_pkup.wav", ["models/multiplayer/mortar/mortar_3rd.md3", "models/multiplayer/mortar/v_mortar.md3", ""], ItemType::Weapon, WeaponId::MortarSet, 0), // 61
    item("weapon_mortar2", "sound/misc/w_pkup.wav", ["models/multiplayer/mortar/mortar_3rd.md3", "models/multiplayer/mortar/v_mortar.md3", ""], ItemType::Weapon, WeaponId::Mortar2, 0), // 62
    item("weapon_mortar2_set", "sound/misc/w_pkup.wav", ["models/multiplayer/mortar/mortar_3rd.md3", "models/multiplayer/mortar/v_mortar.md3", ""], ItemType::Weapon, WeaponId::Mortar2Set, 0), // 63
    item("weapon_landmine", "", ["models/multiplayer/landmine/landmine.md3", "models/multiplayer/landmine/v_landmine.md3", ""], ItemType::Weapon, WeaponId::Landmine, 0), // 64
    item("weapon_satchel", "sound/misc/w_pkup.wav", ["models/multiplayer/satchel/satchel.md3", "models/multiplayer/satchel/v_satchel.md3", ""], ItemType::Weapon, WeaponId::Satchel, 0), // 65
    item("weapon_satchelDetonator", "", ["models/multiplayer/satchel/radio.md3", "models/multiplayer/satchel/v_satchel.md3", ""], ItemType::Weapon, WeaponId::SatchelDet, 0), // 66
    item("weapon_smokebomb", "", ["models/multiplayer/smokebomb/smokebomb.md3", "models/multiplayer/smokebomb/v_smokebomb.md3", ""], ItemType::Weapon, WeaponId::SmokeGrenade, 0), // 67
    item("weapon_mobile_mg42", "sound/misc/w_pkup.wav", ["models/multiplayer/mg42/mg42_3rd.md3", "models/multiplayer/mg42/v_mg42.md3", ""], ItemType::Weapon, WeaponId::MobileMg42, 0), // 68
    item("weapon_mobile_mg42_set", "sound/misc/w_pkup.wav", ["models/multiplayer/mg42/mg42_3rd.md3", "models/multiplayer/mg42/v_mg42.md3", ""], ItemType::Weapon, WeaponId::MobileMg42Set, 0), // 69
    item("weapon_silencer", "sound/misc/w_pkup.wav", ["models/weapons2/silencer/silencer.md3", "models/weapons2/silencer/v_silencer.md3", ""], ItemType::Weapon, WeaponId::SilencedLuger, 0), // 70
    item("weapon_dummy", "", ["", "", ""], ItemType::Weapon, WeaponId::DummyMg42, 0), // 71
    mod_item("weapon_shotgun", "sound/misc/w_pkup.wav", ["models/weapons2/winchester/winchester_3rd.md3", "models/weapons2/winchester/v_winchester.md3", ""], ItemType::Weapon, WeaponId::Kar98, etgold_physics::WP_MOD_SHOTGUN, 0), // 72
    item("weapon_knife_kabar", "sound/misc/w_pkup.wav", ["", "", ""], ItemType::Weapon, WeaponId::KnifeKabar, 0), // 73
    item("weapon_mobile_browning_set", "sound/misc/w_pkup.wav", ["models/weapons2/browning/brown30cal_3rd.md3", "models/weapons2/browning/v_brown30cal.md3", ""], ItemType::Weapon, WeaponId::MobileBrowningSet, 0), // 74
    item("weapon_mobile_browning", "sound/misc/w_pkup.wav", ["models/weapons2/browning/brown30cal_3rd.md3", "models/weapons2/browning/v_brown30cal.md3", ""], ItemType::Weapon, WeaponId::MobileBrowning, 0), // 75
    mod_item("weapon_StG44", "sound/misc/w_pkup.wav", ["", "models/weapons2/StG44/v_mp44.md3", ""], ItemType::Weapon, WeaponId::Mp40, etgold_physics::WP_NQ_STG44, 0), // 76
    mod_item("weapon_BAR_set", "sound/misc/w_pkup.wav", ["models/weapons2/bar/bar3rd_bipod.md3", "models/weapons2/bar/v_bar.md3", ""], ItemType::Weapon, WeaponId::Fg42, etgold_physics::WP_NQ_BAR_SET, 0), // 77
    mod_item("weapon_BAR", "sound/misc/w_pkup.wav", ["models/weapons2/bar/bar3rd.md3", "models/weapons2/bar/v_bar.md3", ""], ItemType::Weapon, WeaponId::Fg42, etgold_physics::WP_NQ_BAR, 0), // 78
    mod_item("weapon_StenMkII", "sound/misc/w_pkup.wav", ["models/weapons2/StenMkII/Sss_sten.md3", "models/weapons2/StenMkII/Sv_sten.md3", ""], ItemType::Weapon, WeaponId::Sten, etgold_physics::WP_NQ_JOHNSON, 0), // 79
    item("weapon_bazooka", "sound/misc/w_pkup.wav", ["", "", ""], ItemType::Weapon, WeaponId::Bazooka, 0), // 80
    item("weapon_mp34", "sound/misc/w_pkup.wav", ["models/weapons2/mp34/mp34_3rd.md3", "models/weapons2/mp34/v_mp34.md3", ""], ItemType::Weapon, WeaponId::Mp34, 0), // 81
    mod_item("weapon_venom", "sound/misc/w_pkup.wav", ["models/weapons2/venom/pu_venom.md3", "models/weapons2/venom/v_venom.md3", ""], ItemType::Weapon, WeaponId::MobileMg42, etgold_physics::WP_NQ_VENOM, 0), // 82
    item("weapon_dogtags", "sound/misc/w_pkup.wav", ["", "", ""], ItemType::Weapon, WeaponId::None, 0), // 83
    item("ammo_thompson", "sound/misc/am_pkup.wav", ["models/ammo/thompson.md3", "", ""], ItemType::Ammo, WeaponId::Thompson, 0), // 84
    item("ammo_mp40", "sound/misc/am_pkup.wav", ["models/ammo/mp40.md3", "", ""], ItemType::Ammo, WeaponId::Mp40, 0), // 85
    item("ammo_dynamite", "sound/misc/am_pkup.wav", ["", "", ""], ItemType::Ammo, WeaponId::Dynamite, 0), // 86
    item("ammo_disguise", "sound/misc/am_pkup.wav", ["", "", ""], ItemType::Ammo, WeaponId::None, 0), // 87
    item("ammo_airstrike", "sound/misc/am_pkup.wav", ["", "", ""], ItemType::Ammo, WeaponId::SmokeMarker, 0), // 88
    item("ammo_landmine", "sound/misc/am_pkup.wav", ["", "", ""], ItemType::Ammo, WeaponId::Landmine, 0), // 89
    item("ammo_satchel_charge", "sound/misc/am_pkup.wav", ["", "", ""], ItemType::Ammo, WeaponId::Satchel, 0), // 90
    item("ammo_luger", "sound/misc/am_pkup.wav", ["models/ammo/luger.md3", "", ""], ItemType::Ammo, WeaponId::Luger, 0), // 91
    item("ammo_smoke_grenade", "sound/misc/am_pkup.wav", ["", "", ""], ItemType::Ammo, WeaponId::SmokeGrenade, 0), // 92
    item("ammo_colt", "sound/misc/am_pkup.wav", ["models/ammo/colt.md3", "", ""], ItemType::Ammo, WeaponId::Colt, 0), // 93
    item("ammo_syringe", "sound/misc/am_pkup.wav", ["", "", ""], ItemType::Ammo, WeaponId::MedicSyringe, 0), // 94
    item("ammo_garand", "sound/misc/am_pkup.wav", ["models/ammo/garand.md3", "", ""], ItemType::Ammo, WeaponId::Garand, 0), // 95
    item("ammo_carbine", "sound/misc/am_pkup.wav", ["models/ammo/garand.md3", "", ""], ItemType::Ammo, WeaponId::Carbine, 0), // 96
    item("ammo_mg42", "sound/misc/am_pkup.wav", ["models/ammo/ammoBelt.md3", "", ""], ItemType::Ammo, WeaponId::MobileMg42, 0), // 97
    item("ammo_browning", "sound/misc/am_pkup.wav", ["models/ammo/ammoBelt.md3", "", ""], ItemType::Ammo, WeaponId::MobileBrowning, 0), // 98
    mod_item("ammo_shotgun", "sound/misc/am_pkup.wav", ["models/ammo/winchester.md3", "", ""], ItemType::Ammo, WeaponId::Kar98, etgold_physics::WP_MOD_SHOTGUN, 0), // 99
    mod_item("ammo_stg44", "sound/misc/am_pkup.wav", ["models/ammo/stg44.md3", "", ""], ItemType::Ammo, WeaponId::Mp40, etgold_physics::WP_NQ_STG44, 0), // 100
    mod_item("ammo_bar", "sound/misc/am_pkup.wav", ["models/ammo/bar.md3", "", ""], ItemType::Ammo, WeaponId::Fg42, etgold_physics::WP_NQ_BAR, 0), // 101
    item("ammo_fg42", "sound/misc/am_pkup.wav", ["models/ammo/fg42.md3", "", ""], ItemType::Ammo, WeaponId::Fg42, 0), // 102
    item("ammo_mp34", "sound/misc/am_pkup.wav", ["models/ammo/mp34.md3", "", ""], ItemType::Ammo, WeaponId::Mp34, 0), // 103
    item("ammo_sten", "sound/misc/am_pkup.wav", ["models/ammo/sten.md3", "", ""], ItemType::Ammo, WeaponId::Sten, 0), // 104
    item("ammo_k43", "sound/misc/am_pkup.wav", ["models/ammo/k43.md3", "", ""], ItemType::Ammo, WeaponId::K43, 0), // 105
    item("ammo_kar98", "sound/misc/am_pkup.wav", ["models/ammo/k43.md3", "", ""], ItemType::Ammo, WeaponId::Kar98, 0), // 106
    mod_item("ammo_venom", "sound/misc/am_pkup.wav", ["models/ammo/ammoBelt.md3", "", ""], ItemType::Ammo, WeaponId::MobileMg42, etgold_physics::WP_NQ_VENOM, 0), // 107
    item("ammo_mortar", "sound/misc/am_pkup.wav", ["models/ammo/mortar.md3", "", ""], ItemType::Ammo, WeaponId::Mortar, 0), // 108
    item("ammo_bazooka", "sound/misc/am_pkup.wav", ["models/ammo/bazooka.md3", "", ""], ItemType::Ammo, WeaponId::Bazooka, 0), // 109
    item("ammo_panzerfaust", "sound/misc/am_pkup.wav", ["models/ammo/panzerfaust.md3", "", ""], ItemType::Ammo, WeaponId::Panzerfaust, 0), // 110
    item("team_CTF_redflag", "", ["", "", ""], ItemType::Team, WeaponId::None, PW_REDFLAG), // 111
    item("team_CTF_blueflag", "", ["", "", ""], ItemType::Team, WeaponId::None, PW_BLUEFLAG), // 112
    item("", "", ["", "", ""], ItemType::Bad, WeaponId::None, 0), // 113
];

/// `BG_GetItem`: the item for an `ET_ITEM` `modelindex` (`None` for `0` / out of range) in the
/// ET:Legacy table; see [`item_by_index_for_profile`].
#[must_use]
pub fn item_by_index(index: i32) -> Option<&'static ItemDef> {
    item_by_index_for(index, true)
}

/// `BG_GetItem` in the item table of `game`: ET:Legacy ([`BG_ITEMLIST`]), No Quarter 1.2.9
/// ([`BG_ITEMLIST_NOQUARTER`]), or vanilla `etmain` ([`BG_ITEMLIST_ETMAIN`]).
#[must_use]
pub fn item_by_index_for_profile(
    index: i32,
    game: etgold_physics::GameProfile,
) -> Option<&'static ItemDef> {
    if index <= 0 {
        return None;
    }
    let table: &'static [ItemDef] = if matches!(game, etgold_physics::GameProfile::NoQuarter) {
        &BG_ITEMLIST_NOQUARTER
    } else if game.is_legacy() {
        &BG_ITEMLIST
    } else {
        &BG_ITEMLIST_ETMAIN
    };
    table.get(index as usize)
}

/// `BG_GetItem` in the item table of the game dialect: ET:Legacy (`legacy`) or vanilla
/// `etmain` ([`BG_ITEMLIST_ETMAIN`]).
#[must_use]
pub fn item_by_index_for(index: i32, legacy: bool) -> Option<&'static ItemDef> {
    if index <= 0 {
        return None;
    }
    let table: &'static [ItemDef] = if legacy {
        &BG_ITEMLIST
    } else {
        &BG_ITEMLIST_ETMAIN
    };
    table.get(index as usize)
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

    #[test]
    fn vanilla_etmain_item_indices_follow_260b_order() {
        // `ET_ITEM` modelindex values sent by a 2.60b server.
        let vanilla = |i| item_by_index_for(i, false).unwrap();
        assert!(item_by_index_for(0, false).is_none());
        assert!(item_by_index_for(ITEM_MAX_ITEMS_ETMAIN as i32, false).is_none());
        assert_eq!(vanilla(1).item_type, ItemType::Treasure);
        assert_eq!(vanilla(2).classname, "item_health_small");
        assert_eq!(vanilla(9).weapon, WeaponId::Knife);
        // Thompson (13) and MP40 (19) instead of akimbo silenced Lugers / Colts.
        assert_eq!(vanilla(13).weapon, WeaponId::Thompson);
        assert_eq!(vanilla(19).weapon, WeaponId::Mp40);
        // Field Ops ammo pack (33) has a model instead of resolving to `weapon_airstrike`.
        let ammo = vanilla(33);
        assert_eq!(ammo.classname, "weapon_magicammo");
        assert_eq!(ammo.weapon, WeaponId::AmmoPack);
        assert_eq!(
            ammo.model(),
            Some("models/multiplayer/ammopack/ammopack.md3")
        );
        assert_eq!(vanilla(52).classname, "weapon_tripmine");
        assert_eq!(vanilla(57).classname, "weapon_medic_heal");
        // Objective documents / CTF flags.
        assert_eq!(vanilla(74).item_type, ItemType::Team);
        assert_eq!(vanilla(74).powerup, PW_REDFLAG);
        assert_eq!(vanilla(75).powerup, PW_BLUEFLAG);
        // The ET:Legacy table is unchanged.
        assert_eq!(
            item_by_index_for(36, true).unwrap().weapon,
            WeaponId::AmmoPack
        );
        assert_eq!(item_by_index_for(79, true).unwrap().powerup, PW_REDFLAG);
    }

    #[test]
    fn pickup_sounds_match_bg_misc_for_legacy_and_etmain() {
        // ET:Legacy (`bg_misc.c`)
        assert_eq!(
            item_by_index_for(2, true).unwrap().pickup_sound,
            "sound/misc/health_pickup.wav"
        );
        assert_eq!(
            item_by_index_for(5, true).unwrap().pickup_sound,
            "sound/items/hot_pickup.wav"
        );
        assert_eq!(
            item_by_index_for(6, true).unwrap().pickup_sound,
            "sound/items/cold_pickup.wav"
        );
        assert_eq!(
            item_by_index_for(20, true).unwrap().pickup_sound,
            "sound/misc/w_pkup.wav"
        );
        assert_eq!(
            item_by_index_for(71, true).unwrap().pickup_sound,
            "sound/misc/am_pkup.wav"
        );
        assert_eq!(item_by_index_for(53, true).unwrap().pickup_sound, "");
        assert_eq!(
            item_by_index_for(79, true).unwrap().pickup_sound,
            "sound/misc/w_pkup.wav"
        );

        // Vanilla 2.60b `etmain` (`bg_misc.c`)
        assert_eq!(
            item_by_index_for(1, false).unwrap().pickup_sound,
            "sound/pickup/treasure/gold.wav"
        );
        assert_eq!(
            item_by_index_for(2, false).unwrap().pickup_sound,
            "sound/items/n_health.wav"
        );
        assert_eq!(
            item_by_index_for(3, false).unwrap().pickup_sound,
            "sound/misc/health_pickup.wav"
        );
        assert_eq!(
            item_by_index_for(19, false).unwrap().pickup_sound,
            "sound/misc/w_pkup.wav"
        );
        assert_eq!(
            item_by_index_for(66, false).unwrap().pickup_sound,
            "sound/misc/am_pkup.wav"
        );
        assert_eq!(item_by_index_for(74, false).unwrap().pickup_sound, "");
    }
}
