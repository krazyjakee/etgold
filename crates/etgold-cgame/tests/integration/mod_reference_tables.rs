//! Mod protocol-table tests against the mods' own headers.
//!
//! [`GameProfile`]'s per-mod tables translate a mod's wire numbering into ETGold's internal
//! (ET:Legacy) numbering. Here they are checked against dumps compiled from the mods' real
//! headers, never against ETGold's own constants:
//!
//! - `fixtures/etjump_3.7.1.txt`: ETJump 3.7.1 (`etjump/etjump@f113a3a`). ETJump 3.5.0 .. 3.7.1
//!   share this numbering; older releases have a lower `ET_EVENTS` and fewer events.
//! - `fixtures/noquarter_1.2.9_r4387.txt`: No Quarter 1.2.9 (NQ team SVN `tags/1.2.9`), also the
//!   event / entity-type numbering of 1.2.7 and 1.2.8.
//!
//! Releases that number things differently are read through the [`WireLayout`] their
//! `mod_version` selects ([`GameDialect::for_version`]) and checked against their own headers:
//! `fixtures/etjump_2.0.5.txt`, `etjump_2.2.0.txt`, `etjump_2.3.0.txt`, `etjump_3.2.2.txt`,
//! `etjump_3.4.2.txt` (one per ETJump layout), `noquarter_1.2.7.txt`,
//! `noquarter_1.3.0b_trunk.txt` and `noquarter_eots_1.0.7b.txt`.
//!
//! The internal side is `fixtures/bg_public_9a1318e.txt` / `weapon_t_9a1318e.txt` (ET:Legacy).
//! A symbol a mod shares by name with ET:Legacy must land on ET:Legacy's number. A symbol only
//! the mod has must be mapped on purpose or dropped: it may never pass through as its wire
//! number, because that number means something else internally.

use std::collections::BTreeMap;

use etgold_cgame::compat::{ENTITY_TYPES, wire_entity_type_name};
use etgold_cgame::events::{EV_UNMAPPED, EntityEvent};
use etgold_physics::{GameDialect, GameProfile, WireLayout};

const LEGACY: &str = include_str!("../fixtures/bg_public_9a1318e.txt");
const LEGACY_WEAPONS: &str = include_str!("../fixtures/weapon_t_9a1318e.txt");
const ETJUMP: &str = include_str!("../fixtures/etjump_3.7.1.txt");
const JAYMOD: &str = include_str!("../fixtures/jaymod_2.2.0.txt");
const NOQUARTER: &str = include_str!("../fixtures/noquarter_1.2.9_r4387.txt");
const NOQUARTER_127: &str = include_str!("../fixtures/noquarter_1.2.7.txt");
const NOQUARTER_130: &str = include_str!("../fixtures/noquarter_1.3.0b_trunk.txt");
const NOQUARTER_EOTS: &str = include_str!("../fixtures/noquarter_eots_1.0.7b.txt");

/// One release per older ETJump layout: the `mod_version` it advertises, its headers, and the
/// layout that version must select.
const ETJUMP_OLDER: &[(&str, &str, WireLayout)] = &[
    (
        "2.0.5",
        include_str!("../fixtures/etjump_2.0.5.txt"),
        WireLayout::Etjump203,
    ),
    (
        "2.2.0",
        include_str!("../fixtures/etjump_2.2.0.txt"),
        WireLayout::Etjump206,
    ),
    (
        "2.3.0",
        include_str!("../fixtures/etjump_2.3.0.txt"),
        WireLayout::Etjump230,
    ),
    (
        "3.2.2",
        include_str!("../fixtures/etjump_3.2.2.txt"),
        WireLayout::Etjump240,
    ),
    (
        "3.4.2",
        include_str!("../fixtures/etjump_3.4.2.txt"),
        WireLayout::Etjump330,
    ),
];

/// Intentional internal event mappings for ETJump's custom events (each maps onto a sensible
/// internal sound/effect or `EV_NONE`, never colliding with whatever ET:Legacy happens to put at
/// the same wire number).
const ETJUMP_MAPPED_EVENTS: &[(&str, i32)] = &[
    ("EV_PORTAL2_FIRE", 39),    // EV_FIRE_WEAPON
    ("EV_PORTAL_TELEPORT", 47), // EV_PLAYER_TELEPORT_IN
    ("EV_LOAD_TELEPORT", 47),   // EV_PLAYER_TELEPORT_IN
    ("EV_UPHILLSTEP", 1),       // EV_FOOTSTEP
    ("EV_PORTAL_TRAIL", 0),     // EV_NONE
    ("EV_CUSHIONFALLSTEP", 1),  // EV_FOOTSTEP
];

/// No Quarter 1.2.9 events with no internal equivalent.
const NOQUARTER_DROPPED_EVENTS: &[&str] = &[
    "EV_DEATH4",
    "EV_SHOTGUN_PUMP",
    "EV_SPAWN",
    "EV_BOUNCE_SOUND",
    "EV_KICK",
    "EV_WOLFKICK_MISS",
    "EV_WOLFKICK_HIT_FLESH",
    "EV_WOLFKICK_HIT_WALL",
    "EV_THROWKNIFE",
    "EV_WEAPALT",
    "EV_PRIVATE_MESSAGE",
    "EV_SHOTGUN_FIRED",
    "EV_ARTY_DETECTED",
    "EV_MISSIONMESSAGE",
];

type Dump = BTreeMap<&'static str, i32>;

fn parse(dump: &'static str) -> Dump {
    dump.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let mut parts = line.split_whitespace();
            let name = parts.next().expect("symbol");
            let value = parts
                .next()
                .and_then(|v| v.parse().ok())
                .unwrap_or_else(|| panic!("bad fixture line: {line}"));
            (name, value)
        })
        .collect()
}

/// Enum terminators and sizes (`WP_NUM_WEAPONS`, `EV_MAX_EVENTS`, `ET_EVENTS`), not wire values.
fn is_count(name: &str) -> bool {
    name.contains("NUM_") || name.contains("MAX_") || name == "ET_EVENTS"
}

/// Every weapon, event and means of death `game` shares by name with ET:Legacy maps to
/// ET:Legacy's number. Returns how many of each were checked.
fn check_shared_symbols(game: impl Into<GameDialect>, dump: &'static str) -> (usize, usize, usize) {
    let game: GameDialect = game.into();
    let legacy = parse(LEGACY);
    let legacy_weapons = parse(LEGACY_WEAPONS);
    let (mut weapons, mut events, mut mods) = (0, 0, 0);
    for (name, wire) in parse(dump) {
        if is_count(name) {
            continue;
        }
        if name.starts_with("WP_") {
            if let Some(&internal) = legacy_weapons.get(name) {
                assert_eq!(
                    game.internal_weapon(wire),
                    Some(internal),
                    "{game:?} {name} = {wire}"
                );
                weapons += 1;
            }
        } else if name.starts_with("EV_") {
            if let Some(&internal) = legacy.get(name) {
                assert_eq!(
                    game.event_from_wire(wire),
                    Some(internal),
                    "{game:?} {name} = {wire}"
                );
                events += 1;
            }
        } else if name.starts_with("MOD_")
            && let Some(&internal) = legacy.get(name)
        {
            assert_eq!(
                game.means_of_death_from_wire(wire),
                Some(internal),
                "{game:?} {name} = {wire}"
            );
            mods += 1;
        }
    }
    (weapons, events, mods)
}

/// `game`'s `ET_EVENTS` matches its header, every entity type the client knows by name maps to
/// that type, and every other one resolves to no internal type at all. Returns how many named
/// types were checked.
fn check_entity_types(game: impl Into<GameDialect>, dump: &'static str) -> usize {
    let game: GameDialect = game.into();
    let wire_types = parse(dump);
    assert_eq!(game.et_events_base(), wire_types["ET_EVENTS"], "{game:?}");
    let mut named = 0;
    for (name, wire) in wire_types {
        if !name.starts_with("ET_") || is_count(name) {
            continue;
        }
        match ENTITY_TYPES.iter().find(|(_, known)| *known == name) {
            Some(&(internal, _)) => {
                assert_eq!(
                    game.entity_type_from_wire(wire),
                    internal,
                    "{game:?} {name} = {wire}"
                );
                assert_eq!(
                    wire_entity_type_name(wire, game),
                    Some(name),
                    "{game:?} {name} = {wire}"
                );
                named += 1;
            }
            None => assert_eq!(
                wire_entity_type_name(wire, game),
                None,
                "{game:?} {name} = {wire} must not read as an internal entity type"
            ),
        }
    }
    named
}

/// The events in `dropped` have no internal equivalent and decode as unknown; every other
/// event of `game` maps to something.
fn check_dropped_events(game: impl Into<GameDialect>, dump: &'static str, dropped: &[&str]) {
    let game: GameDialect = game.into();
    let wire_events = parse(dump);
    for name in dropped {
        assert!(wire_events.contains_key(*name), "{game:?} has no {name}");
    }
    for (name, wire) in wire_events {
        if !name.starts_with("EV_") || is_count(name) {
            continue;
        }
        if dropped.contains(&name) {
            assert_eq!(game.event_from_wire(wire), None, "{game:?} {name} = {wire}");
            let internal = EntityEvent::internal_raw_from_dialect(wire, game);
            assert_eq!(internal, EV_UNMAPPED, "{game:?} {name} = {wire}");
            assert!(
                matches!(EntityEvent::from_raw(internal), EntityEvent::Unknown(_)),
                "{game:?} {name} = {wire} decodes as a known internal event"
            );
        } else {
            assert!(
                game.event_from_wire(wire).is_some(),
                "{game:?} {name} = {wire} has no internal mapping"
            );
        }
    }
}

#[test]
fn etjump_shared_symbols_land_on_the_legacy_numbers() {
    let (weapons, events, mods) = check_shared_symbols(GameProfile::Etjump, ETJUMP);
    assert!(
        weapons >= 40 && events >= 80 && mods >= 55,
        "too few shared symbols checked: {weapons} weapons, {events} events, {mods} MODs"
    );
}

#[test]
fn noquarter_shared_symbols_land_on_the_legacy_numbers() {
    let (weapons, events, mods) = check_shared_symbols(GameProfile::NoQuarter, NOQUARTER);
    assert!(
        weapons >= 40 && events >= 80 && mods >= 55,
        "too few shared symbols checked: {weapons} weapons, {events} events, {mods} MODs"
    );
}

#[test]
fn etjump_entity_types_match_its_header() {
    assert!(check_entity_types(GameProfile::Etjump, ETJUMP) >= 40);
}

#[test]
fn noquarter_entity_types_match_its_header() {
    assert!(check_entity_types(GameProfile::NoQuarter, NOQUARTER) >= 40);
}

#[test]
fn jaymod_shared_symbols_and_entity_types_match_its_header() {
    let (weapons, events, mods) = check_shared_symbols(GameProfile::Jaymod, JAYMOD);
    assert!(
        weapons >= 40 && events >= 80 && mods >= 55,
        "too few shared symbols checked: {weapons} weapons, {events} events, {mods} MODs"
    );
    assert!(check_entity_types(GameProfile::Jaymod, JAYMOD) >= 40);
    // Every Jaymod wire event (0..EV_MAX_EVENTS) maps to an internal event (none dropped).
    check_dropped_events(GameProfile::Jaymod, JAYMOD, &[]);
    // Every canonical shared event round-trips through `event_to_wire`.
    let legacy = parse(LEGACY);
    for (name, wire) in parse(JAYMOD) {
        if name.starts_with("EV_")
            && !is_count(name)
            && let Some(&internal) = legacy.get(name)
        {
            assert_eq!(
                GameProfile::Jaymod.event_to_wire(internal),
                Some(wire),
                "Jaymod event_to_wire({internal}) for {name}"
            );
        }
    }
}

#[test]
fn mod_only_events_are_mapped_or_dropped_not_passed_through() {
    // Every ETJump 3.7.1 event maps cleanly (none dropped); verify each custom event target.
    check_dropped_events(GameProfile::Etjump, ETJUMP, &[]);
    let etjump_wire = parse(ETJUMP);
    for &(name, expected) in ETJUMP_MAPPED_EVENTS {
        if let Some(&wire) = etjump_wire.get(name) {
            assert_eq!(
                GameProfile::Etjump.event_from_wire(wire),
                Some(expected),
                "ETJump 3.7.1 {name} = {wire}"
            );
        }
    }
    check_dropped_events(GameProfile::NoQuarter, NOQUARTER, NOQUARTER_DROPPED_EVENTS);
}

#[test]
fn older_etjump_releases_match_their_headers() {
    for &(version, dump, layout) in ETJUMP_OLDER {
        let dialect = GameDialect::for_version(GameProfile::Etjump, Some(version));
        assert_eq!(dialect.layout, layout, "ETJump {version}");

        let (_, events, _) = check_shared_symbols(dialect, dump);
        assert!(events >= 80, "ETJump {version}: {events} shared events");
        assert!(check_entity_types(dialect, dump) >= 40, "ETJump {version}");

        let wire_events = parse(dump);
        check_dropped_events(dialect, dump, &[]);
        let mut checked_custom = 0;
        for &(name, expected) in ETJUMP_MAPPED_EVENTS {
            if let Some(&wire) = wire_events.get(name) {
                assert_eq!(
                    dialect.event_from_wire(wire),
                    Some(expected),
                    "ETJump {version} {name} = {wire}"
                );
                checked_custom += 1;
            }
        }
        assert!(
            checked_custom >= 2,
            "ETJump {version}: expected >= 2 custom events"
        );
    }
}

#[test]
fn an_older_etjump_release_read_as_current_would_be_misread() {
    // What the version check is for: 2.0.5 sends temp entities from type 63, which the
    // current numbering takes for bot hints and objective markers.
    let (version, dump, _) = ETJUMP_OLDER[0];
    let old = GameDialect::for_version(GameProfile::Etjump, Some(version));
    let base = parse(dump)["ET_EVENTS"];
    assert_eq!(old.et_events_base(), base);
    assert!(base < GameProfile::Etjump.et_events_base());
    assert_eq!(
        wire_entity_type_name(base + 2, GameProfile::Etjump),
        Some("ET_WOLF_OBJECTIVE")
    );
}

#[test]
fn noquarter_1_2_7_matches_its_header() {
    let dialect = GameDialect::for_version(GameProfile::NoQuarter, Some("1.2.7"));
    assert_eq!(dialect.layout, WireLayout::NoQuarter127);
    assert_eq!(
        GameDialect::for_version(GameProfile::NoQuarter, Some("1.2.8")),
        dialect
    );

    let (weapons, events, mods) = check_shared_symbols(dialect, NOQUARTER_127);
    assert!(
        weapons >= 40 && events >= 80 && mods >= 55,
        "too few shared symbols checked: {weapons} weapons, {events} events, {mods} MODs"
    );
    assert!(check_entity_types(dialect, NOQUARTER_127) >= 40);
    check_dropped_events(dialect, NOQUARTER_127, NOQUARTER_DROPPED_EVENTS);

    // Breath is not a stat before 1.2.9; stamina already is.
    let stats = parse(NOQUARTER_127);
    let air = parse(NOQUARTER)["STAT_AIRLEFT"];
    assert!(!stats.contains_key("STAT_AIRLEFT"));
    assert!(
        !stats
            .iter()
            .any(|(name, &wire)| name.starts_with("STAT_") && wire == air)
    );
    let air = usize::try_from(air).expect("stat index");
    assert_eq!(dialect.stat_index_from_wire(air), None);
    assert!(GameProfile::NoQuarter.stat_index_from_wire(air).is_some());
    assert!(!dialect.networks_air());
    assert!(dialect.networks_stamina());
    let sprint = usize::try_from(stats["STAT_SPRINTTIME"]).expect("stat index");
    assert_eq!(
        dialect.stat_index_from_wire(sprint),
        GameProfile::NoQuarter.stat_index_from_wire(sprint)
    );
}

#[test]
fn noquarter_1_3_and_eots_match_their_headers() {
    // 1.3.0 dropped `EV_SPAWN` along with 16 events ETGold maps.
    let dropped: Vec<&str> = NOQUARTER_DROPPED_EVENTS
        .iter()
        .copied()
        .filter(|name| *name != "EV_SPAWN")
        .collect();
    for (version, dump, layout) in [
        ("1.3.0b", NOQUARTER_130, WireLayout::NoQuarter130),
        ("NQ EoTS 1.0.7b", NOQUARTER_EOTS, WireLayout::NoQuarter131),
        ("1.3.1", NOQUARTER_EOTS, WireLayout::NoQuarter131),
    ] {
        let dialect = GameDialect::for_version(GameProfile::NoQuarter, Some(version));
        assert_eq!(dialect.layout, layout, "No Quarter {version}");

        let (weapons, events, mods) = check_shared_symbols(dialect, dump);
        assert!(
            weapons >= 40 && events >= 70 && mods >= 55,
            "No Quarter {version}: {weapons} weapons, {events} events, {mods} MODs"
        );
        assert!(
            check_entity_types(dialect, dump) >= 40,
            "No Quarter {version}"
        );
        check_dropped_events(dialect, dump, &dropped);
        assert!(dialect.networks_air(), "No Quarter {version}");
    }
    // Only the fork has the plane, one past trunk's last type.
    assert_eq!(
        wire_entity_type_name(
            parse(NOQUARTER_EOTS)["ET_AIRSTRIKE_PLANE"],
            GameDialect::for_version(GameProfile::NoQuarter, Some("NQ EoTS 1.0.7b"))
        ),
        Some("ET_AIRSTRIKE_PLANE")
    );
}
