//! Golden `weapon_t` / weapon bank tests (Issue #73).
//!
//! `WeaponId` and `WEAPON_BANKS_MP` are checked against `tests/fixtures/weapon_t_9a1318e.txt`,
//! a compiled dump of ET:Legacy `bg_public.h` `weapon_t` and `cg_weapons.c`
//! `weapBanksMultiPlayer` at `etlegacy/etlegacy@9a1318e`, never against ETGold itself.

use std::collections::BTreeMap;

use etgold_cgame::weapons::{
    MAX_WEAP_BANKS_MP, MAX_WEAPS_IN_BANK_MP, WEAPON_BANKS_MP, WeaponId, weapon_bank_index,
    weapon_equiv,
};
use etgold_physics::{WP_NUM_WEAPONS, weapon_entry};

const REFERENCE_DUMP: &str = include_str!("fixtures/weapon_t_9a1318e.txt");

fn reference() -> BTreeMap<&'static str, i64> {
    let mut map = BTreeMap::new();
    for line in REFERENCE_DUMP.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let name = parts.next().expect("symbol");
        let value: i64 = parts
            .next()
            .and_then(|v| v.parse().ok())
            .unwrap_or_else(|| panic!("bad fixture line: {line}"));
        assert!(map.insert(name, value).is_none(), "duplicate symbol {name}");
    }
    map
}

#[test]
fn weapon_id_matches_bg_public_weapon_t() {
    let reference = reference();
    let mut checked = 0;
    for (name, value) in &reference {
        if name.starts_with("weapBanksMultiPlayer_") {
            continue;
        }
        if *name == "WP_NUM_WEAPONS" {
            assert_eq!(WeaponId::ALL.len() as i64, *value);
            assert_eq!(WP_NUM_WEAPONS as i64, *value, "physics weapon table size");
            continue;
        }
        let id = WeaponId::ALL
            .iter()
            .copied()
            .find(|w| w.reference_name() == *name)
            .unwrap_or_else(|| panic!("{name} has no WeaponId variant"));
        assert_eq!(i64::from(id.as_i32()), *value, "{name} as_i32");
        assert_eq!(
            WeaponId::from_i32(*value as i32),
            Some(id),
            "{name} from_i32"
        );
        checked += 1;
    }
    assert_eq!(checked, WeaponId::ALL.len());
    // `ALL` is indexed by wire number.
    for (i, id) in WeaponId::ALL.iter().enumerate() {
        assert_eq!(id.as_i32(), i as i32);
        assert_eq!(id.def().id, *id);
    }
    assert_eq!(WeaponId::from_i32(-1), None);
    assert_eq!(WeaponId::from_i32(WP_NUM_WEAPONS as i32), None);
}

#[test]
fn weapon_banks_match_weap_banks_multiplayer() {
    let reference = reference();
    for (bank, row) in WEAPON_BANKS_MP.iter().enumerate().take(MAX_WEAP_BANKS_MP) {
        for (cycle, weapon) in row.iter().enumerate().take(MAX_WEAPS_IN_BANK_MP) {
            let key = format!("weapBanksMultiPlayer_{bank}_{cycle}");
            let expected = reference.get(key.as_str()).copied().unwrap_or(0);
            assert_eq!(i64::from(weapon.as_i32()), expected, "{key}");
            if expected != 0 {
                assert_eq!(weapon_bank_index(expected as i32), Some((bank, cycle)));
            }
        }
    }
    // Alternate modes are not in any bank.
    assert_eq!(weapon_bank_index(WeaponId::K43Scope.as_i32()), None);
}

#[test]
fn alternates_and_equivalents_agree_with_the_bg_weapon_table() {
    // weapAlts pairs are symmetric where the reference makes them so.
    for (a, b) in [
        (WeaponId::Luger, WeaponId::SilencedLuger),
        (WeaponId::Colt, WeaponId::SilencedColt),
        (WeaponId::Kar98, WeaponId::Gpg40),
        (WeaponId::Carbine, WeaponId::M7),
        (WeaponId::Garand, WeaponId::GarandScope),
        (WeaponId::K43, WeaponId::K43Scope),
        (WeaponId::Fg42, WeaponId::Fg42Scope),
        (WeaponId::MobileMg42, WeaponId::MobileMg42Set),
        (WeaponId::Mortar, WeaponId::MortarSet),
    ] {
        assert_eq!(weapon_entry(a.as_i32()).weap_alts, b.as_i32(), "{a:?}");
        assert_eq!(weapon_entry(b.as_i32()).weap_alts, a.as_i32(), "{b:?}");
    }
    assert_eq!(weapon_equiv(WeaponId::Mp40), WeaponId::Thompson);
    assert_eq!(weapon_equiv(WeaponId::Sten), WeaponId::Mp34);
    assert_eq!(weapon_equiv(WeaponId::Gpg40), WeaponId::None);
}
