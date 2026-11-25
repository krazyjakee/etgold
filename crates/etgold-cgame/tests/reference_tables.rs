//! Golden protocol-table tests (Issue #47).
//!
//! Every `entity_event_t`, `meansOfDeath_t`, `CS_*` and `PMF_*` value ETGold puts on (or reads
//! from) the wire is checked against `tests/fixtures/bg_public_9a1318e.txt`, a vendored dump of
//! ET:Legacy `src/game/bg_public.h` / `src/qcommon/q_shared.h` at `etlegacy/etlegacy@9a1318e`.
//! These tests compare ETGold against the reference, never against itself, so any future drift
//! fails CI.

use std::collections::BTreeMap;

use etgold_cgame::classes::entity_types;
use etgold_cgame::events::{
    ET_EVENTS_ETMAIN, ET_EVENTS_LEGACY, EV_MAX_EVENTS_ETMAIN, EntityEvent, MeansOfDeath,
    et_events_base,
};
use etgold_cgame::objectives as cs;
use etgold_net::ProtocolProfile;
use etgold_physics::PmFlags;

const REFERENCE_DUMP: &str = include_str!("fixtures/bg_public_9a1318e.txt");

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

fn with_prefix<'a>(
    table: &'a BTreeMap<&'static str, i64>,
    prefix: &'a str,
) -> impl Iterator<Item = (&'static str, i64)> + 'a {
    table
        .iter()
        .filter(move |(k, _)| k.starts_with(prefix))
        .map(|(k, v)| (*k, *v))
}

#[test]
fn entity_event_matches_bg_public_entity_event_t() {
    let reference = reference();
    let mut checked = 0;
    for (name, value) in with_prefix(&reference, "EV_") {
        if name == "EV_MAX_EVENTS" {
            assert_eq!(
                i64::from(EntityEvent::max_events(ProtocolProfile::EtLegacy)),
                value
            );
            continue;
        }
        let ev = EntityEvent::ALL
            .iter()
            .copied()
            .find(|e| e.reference_name() == Some(name))
            .unwrap_or_else(|| panic!("{name} has no EntityEvent variant"));
        assert_eq!(i64::from(ev.as_raw()), value, "{name} as_raw");
        assert_eq!(EntityEvent::from_raw(value as i32), ev, "{name} from_raw");
        checked += 1;
    }
    // Every ETGold variant must be backed by the reference (no invented IDs such as EV_JUMP).
    assert_eq!(checked, EntityEvent::ALL.len());
    for ev in EntityEvent::ALL {
        let name = ev.reference_name().expect("named");
        assert_eq!(reference.get(name).copied(), Some(i64::from(ev.as_raw())));
    }
    // Vanilla etmain ends at EV_MEDIC_CALL.
    assert_eq!(
        i64::from(EV_MAX_EVENTS_ETMAIN),
        reference["EV_MEDIC_CALL"] + 1
    );
}

#[test]
fn means_of_death_matches_bg_public_means_of_death_t() {
    let reference = reference();
    let mut checked = 0;
    for (name, value) in with_prefix(&reference, "MOD_") {
        if name == "MOD_NUM_MODS" {
            assert_eq!(MeansOfDeath::ALL.len() as i64, value);
            continue;
        }
        let m = MeansOfDeath::ALL
            .iter()
            .copied()
            .find(|m| m.reference_name() == Some(name))
            .unwrap_or_else(|| panic!("{name} has no MeansOfDeath variant"));
        assert_eq!(i64::from(m.as_i32()), value, "{name} as_i32");
        assert_eq!(MeansOfDeath::from_i32(value as i32), m, "{name} from_i32");
        checked += 1;
    }
    assert_eq!(checked, MeansOfDeath::ALL.len());
}

#[test]
fn configstring_indices_match_bg_public_cs_defines() {
    let reference = reference();
    let ours: &[(&str, u16)] = &[
        ("CS_SERVERINFO", cs::CS_SERVERINFO),
        ("CS_SYSTEMINFO", cs::CS_SYSTEMINFO),
        ("CS_MUSIC", cs::CS_MUSIC),
        ("CS_MESSAGE", cs::CS_MESSAGE),
        ("CS_MOTD", cs::CS_MOTD),
        ("CS_WARMUP", cs::CS_WARMUP),
        ("CS_VOTE_TIME", cs::CS_VOTE_TIME),
        ("CS_VOTE_STRING", cs::CS_VOTE_STRING),
        ("CS_VOTE_YES", cs::CS_VOTE_YES),
        ("CS_VOTE_NO", cs::CS_VOTE_NO),
        ("CS_GAME_VERSION", cs::CS_GAME_VERSION),
        ("CS_LEVEL_START_TIME", cs::CS_LEVEL_START_TIME),
        ("CS_INTERMISSION", cs::CS_INTERMISSION),
        ("CS_MULTI_INFO", cs::CS_MULTI_INFO),
        ("CS_MULTI_MAPWINNER", cs::CS_MULTI_MAPWINNER),
        ("CS_MULTI_OBJECTIVE", cs::CS_MULTI_OBJECTIVE),
        ("CS_SCREENFADE", cs::CS_SCREENFADE),
        ("CS_FOGVARS", cs::CS_FOGVARS),
        ("CS_SKYBOXORG", cs::CS_SKYBOXORG),
        ("CS_TARGETEFFECT", cs::CS_TARGETEFFECT),
        ("CS_WOLFINFO", cs::CS_WOLFINFO),
        ("CS_FIRSTBLOOD", cs::CS_FIRSTBLOOD),
        ("CS_ROUNDSCORES1", cs::CS_ROUNDSCORES1),
        ("CS_ROUNDSCORES2", cs::CS_ROUNDSCORES2),
        ("CS_MAIN_AXIS_OBJECTIVE", cs::CS_MAIN_AXIS_OBJECTIVE),
        ("CS_MAIN_ALLIES_OBJECTIVE", cs::CS_MAIN_ALLIES_OBJECTIVE),
        ("CS_MUSIC_QUEUE", cs::CS_MUSIC_QUEUE),
        ("CS_SCRIPT_MOVER_NAMES", cs::CS_SCRIPT_MOVER_NAMES),
        ("CS_CONSTRUCTION_NAMES", cs::CS_CONSTRUCTION_NAMES),
        ("CS_VERSIONINFO", cs::CS_VERSIONINFO),
        ("CS_REINFSEEDS", cs::CS_REINFSEEDS),
        ("CS_SERVERTOGGLES", cs::CS_SERVERTOGGLES),
        ("CS_GLOBALFOGVARS", cs::CS_GLOBALFOGVARS),
        ("CS_AXIS_MAPS_XP", cs::CS_AXIS_MAPS_XP),
        ("CS_ALLIED_MAPS_XP", cs::CS_ALLIED_MAPS_XP),
        ("CS_INTERMISSION_START_TIME", cs::CS_INTERMISSION_START_TIME),
        ("CS_ENDGAME_STATS", cs::CS_ENDGAME_STATS),
        ("CS_CHARGETIMES", cs::CS_CHARGETIMES),
        ("CS_FILTERCAMS", cs::CS_FILTERCAMS),
        ("CS_MODINFO", cs::CS_MODINFO),
        ("CS_SVCVAR", cs::CS_SVCVAR),
        ("CS_CONFIGNAME", cs::CS_CONFIGNAME),
        ("CS_TEAMRESTRICTIONS", cs::CS_TEAMRESTRICTIONS),
        ("CS_UPGRADERANGE", cs::CS_UPGRADERANGE),
        ("CS_MODELS", cs::CS_MODELS),
        ("CS_SOUNDS", cs::CS_SOUNDS),
        ("CS_SHADERS", cs::CS_SHADERS),
        ("CS_SHADERSTATE", cs::CS_SHADERSTATE),
        ("CS_SKINS", cs::CS_SKINS),
        ("CS_CHARACTERS", cs::CS_CHARACTERS),
        ("CS_PLAYERS", cs::CS_PLAYERS),
        ("CS_MULTI_SPAWNTARGETS", cs::CS_MULTI_SPAWNTARGETS),
        ("CS_OID_TRIGGERS", cs::CS_OID_TRIGGERS),
        ("CS_OID_DATA", cs::CS_OID_DATA),
        ("CS_DLIGHTS", cs::CS_DLIGHTS),
        ("CS_SPLINES", cs::CS_SPLINES),
        ("CS_TAGCONNECTS", cs::CS_TAGCONNECTS),
        ("CS_FIRETEAMS", cs::CS_FIRETEAMS),
        ("CS_CUSTMOTD", cs::CS_CUSTMOTD),
        ("CS_STRINGS", cs::CS_STRINGS),
        ("CS_MAX", cs::CS_MAX),
        ("MAX_MODELS", cs::MAX_MODELS),
        ("MAX_SOUNDS", cs::MAX_SOUNDS),
        ("MAX_CS_SHADERS", cs::MAX_CS_SHADERS),
        ("MAX_CS_SKINS", cs::MAX_CS_SKINS),
        ("MAX_CHARACTERS", cs::MAX_CHARACTERS),
        ("MAX_CLIENTS", cs::MAX_CLIENTS),
        ("MAX_MULTI_SPAWNTARGETS", cs::MAX_MULTI_SPAWNTARGETS),
        ("MAX_OID_TRIGGERS", cs::MAX_OID_TRIGGERS),
        ("MAX_DLIGHT_CONFIGSTRINGS", cs::MAX_DLIGHT_CONFIGSTRINGS),
        ("MAX_SPLINE_CONFIGSTRINGS", cs::MAX_SPLINE_CONFIGSTRINGS),
        ("MAX_TAGCONNECTS", cs::MAX_TAGCONNECTS),
        ("MAX_FIRETEAMS", cs::MAX_FIRETEAMS),
        ("MAX_MOTDLINES", cs::MAX_MOTDLINES),
        ("MAX_CSSTRINGS", cs::MAX_CSSTRINGS),
        ("MAX_CONFIGSTRINGS", cs::MAX_CONFIGSTRINGS),
    ];
    for (name, value) in ours {
        assert_eq!(
            reference.get(*name).copied(),
            Some(i64::from(*value)),
            "{name}"
        );
    }
    // Every reference CS_* define must be modelled.
    for (name, _) in with_prefix(&reference, "CS_") {
        assert!(ours.iter().any(|(n, _)| *n == name), "{name} not modelled");
    }
    assert_eq!(cs::CS_FIRETEAMS, 893);
}

#[test]
fn pm_flags_match_bg_public_pmf_defines() {
    let reference = reference();
    let ours: &[(&str, PmFlags)] = &[
        ("PMF_DUCKED", PmFlags::DUCKED),
        ("PMF_JUMP_HELD", PmFlags::JUMP_HELD),
        ("PMF_LADDER", PmFlags::LADDER),
        ("PMF_BACKWARDS_JUMP", PmFlags::BACKWARDS_JUMP),
        ("PMF_BACKWARDS_RUN", PmFlags::BACKWARDS_RUN),
        ("PMF_TIME_LAND", PmFlags::TIME_LAND),
        ("PMF_TIME_KNOCKBACK", PmFlags::TIME_KNOCKBACK),
        ("PMF_TIME_WATERJUMP", PmFlags::TIME_WATERJUMP),
        ("PMF_RESPAWNED", PmFlags::RESPAWNED),
        ("PMF_FLAILING", PmFlags::FLAILING),
        ("PMF_FOLLOW", PmFlags::FOLLOW),
        ("PMF_LIMBO", PmFlags::LIMBO),
        ("PMF_TIME_LOCKPLAYER", PmFlags::TIME_LOCKPLAYER),
        ("PMF_ALL_TIMES", PmFlags::ALL_TIMES),
    ];
    for (name, flag) in ours {
        assert_eq!(
            reference.get(*name).copied(),
            Some(i64::from(flag.bits())),
            "{name}"
        );
    }
    for (name, _) in with_prefix(&reference, "PMF_") {
        assert!(ours.iter().any(|(n, _)| *n == name), "{name} not modelled");
    }
    // No ETGold-only bits may live in the networked bitfield.
    let reference_bits = with_prefix(&reference, "PMF_").fold(0_i64, |acc, (_, v)| acc | v);
    assert_eq!(i64::from(PmFlags::all().bits()), reference_bits);
}

#[test]
fn entity_types_match_q_shared_entity_type_t() {
    let reference = reference();
    assert_eq!(reference["ET_PLAYER"], i64::from(entity_types::ET_PLAYER));
    assert_eq!(reference["ET_MISSILE"], i64::from(entity_types::ET_MISSILE));
    assert_eq!(reference["ET_SMOKER"], i64::from(entity_types::ET_SMOKER));
    assert_eq!(reference["ET_EVENTS"], i64::from(ET_EVENTS_LEGACY));
    assert_eq!(et_events_base(ProtocolProfile::EtLegacy), ET_EVENTS_LEGACY);
    // Vanilla etmain lacks ET_AIRSTRIKE_PLANE, so its ET_EVENTS is one lower.
    assert_eq!(et_events_base(ProtocolProfile::Et260b), ET_EVENTS_ETMAIN);
    assert_eq!(ET_EVENTS_ETMAIN, ET_EVENTS_LEGACY - 1);
}
