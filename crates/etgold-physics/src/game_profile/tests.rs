use super::wire_maps::ETMAIN_EV_MAX_EVENTS;
use super::*;

#[test]
fn detect_prefers_gamename_and_recognizes_all_supported_mods() {
    assert_eq!(
        GameProfile::detect(Some("legacy"), None),
        GameProfile::Legacy
    );
    assert_eq!(
        GameProfile::detect(Some("LEGACY"), Some("etpro")),
        GameProfile::Legacy
    );
    assert_eq!(
        GameProfile::detect(Some("etmain"), Some("legacy")),
        GameProfile::Etmain
    );
    assert_eq!(GameProfile::detect(Some("etpro"), None), GameProfile::Etpro);
    assert_eq!(GameProfile::detect(None, Some("ETPro")), GameProfile::Etpro);
    assert_eq!(
        GameProfile::detect(Some("jaymod"), None),
        GameProfile::Jaymod
    );
    assert_eq!(
        GameProfile::detect(None, Some("jaymod-2.2.0")),
        GameProfile::Jaymod
    );
    assert_eq!(
        GameProfile::detect(Some("silent"), None),
        GameProfile::Silent
    );
    assert_eq!(
        GameProfile::detect(None, Some("silEnT")),
        GameProfile::Silent
    );
    assert_eq!(
        GameProfile::detect(Some("nitmod"), None),
        GameProfile::Nitmod
    );
    assert_eq!(
        GameProfile::detect(None, Some("n!tmod")),
        GameProfile::Nitmod
    );
    assert_eq!(
        GameProfile::detect(Some("etjump"), None),
        GameProfile::Etjump
    );
    assert_eq!(
        GameProfile::detect(None, Some("ETJump-3.2.0")),
        GameProfile::Etjump
    );
    assert_eq!(
        GameProfile::detect(Some("nq"), None),
        GameProfile::NoQuarter
    );
    assert_eq!(
        GameProfile::detect(None, Some("NoQuarter")),
        GameProfile::NoQuarter
    );
    assert_eq!(
        GameProfile::detect(None, Some("nq_129")),
        GameProfile::NoQuarter
    );
    assert_eq!(
        GameProfile::detect(Some(" "), Some("legacy")),
        GameProfile::Legacy
    );
    assert_eq!(GameProfile::detect(None, Some("")), GameProfile::Etmain);
    assert_eq!(GameProfile::detect(None, None), GameProfile::Etmain);
    assert_eq!(GameProfile::default(), GameProfile::Legacy);
}

#[test]
fn mod_capabilities_reflect_each_profile() {
    assert!(!GameProfile::Legacy.is_etmain_derived());
    assert!(GameProfile::Etpro.is_etmain_derived());
    assert!(GameProfile::Etpro.default_fixed_physics());
    assert!(GameProfile::Etpro.capabilities().may_require_native_bridge);
    assert_eq!(
        GameProfile::Etpro.capabilities().custom_guid_cvar,
        Some("etpro_guid")
    );

    assert!(GameProfile::Jaymod.capabilities().supports_double_jump);
    assert!(!GameProfile::Jaymod.capabilities().supports_map_voting);

    assert!(GameProfile::Silent.capabilities().supports_double_jump);
    assert!(GameProfile::Silent.capabilities().supports_map_voting);
    assert_eq!(
        GameProfile::Silent.capabilities().custom_guid_cvar,
        Some("sil_guid")
    );

    assert!(GameProfile::Nitmod.capabilities().supports_double_jump);
    assert!(GameProfile::Nitmod.capabilities().supports_map_voting);
    assert_eq!(
        GameProfile::Nitmod.capabilities().custom_guid_cvar,
        Some("n_guid")
    );

    assert!(GameProfile::Etjump.is_community_mod());
    assert_eq!(GameProfile::Etjump.et_events_base(), 70);
    assert!(!GameProfile::Etjump.networks_stamina_and_air());

    assert!(GameProfile::NoQuarter.is_community_mod());
    assert_eq!(GameProfile::NoQuarter.et_events_base(), 58);
    assert_eq!(GameProfile::NoQuarter.entity_type_from_wire(38), 41); // ET_CORPSE
    assert_eq!(GameProfile::NoQuarter.entity_type_from_wire(46), 49); // ET_GAMEMANAGER
    assert_eq!(GameProfile::NoQuarter.entity_type_from_wire(55), 59); // ET_COMMANDMAP_MARKER
    assert_eq!(GameProfile::NoQuarter.entity_type_from_wire(56), 60); // ET_WOLF_OBJECTIVE
    // A mod's own entity types never take the internal type sharing their wire number.
    assert_eq!(
        GameProfile::NoQuarter.entity_type_from_wire(57),
        ET_UNMAPPED
    );
    assert_eq!(GameProfile::Etjump.entity_type_from_wire(41), 41); // ET_CORPSE
    assert_eq!(GameProfile::Etjump.entity_type_from_wire(64), 59); // ET_COMMANDMAP_MARKER
    assert_eq!(GameProfile::Etjump.entity_type_from_wire(65), 60); // ET_WOLF_OBJECTIVE
    for wire in (55..=63).chain(66..=69) {
        assert_eq!(GameProfile::Etjump.entity_type_from_wire(wire), ET_UNMAPPED);
    }
    assert_eq!(GameProfile::Etmain.entity_type_from_wire(57), ET_UNMAPPED);
    assert_eq!(GameProfile::Legacy.entity_type_from_wire(57), 57); // ET_EBS_FIRETEAM
    assert!(GameProfile::NoQuarter.networks_stamina_and_air());
    assert!(GameProfile::NoQuarter.capabilities().supports_double_jump);
    assert!(GameProfile::NoQuarter.capabilities().supports_map_voting);
}

#[test]
fn etjump_and_noquarter_tables_round_trip() {
    // ETJump: WP_PORTAL_GUN at 39 shifts WP_GPG40 (40)..WP_MOBILE_MG42_SET (50) by +1 vs vanilla.
    assert_eq!(
        GameProfile::Etjump.internal_weapon(39),
        Some(WP_MOD_PORTAL_GUN)
    );
    assert_eq!(GameProfile::Etjump.wire_weapon(WP_MOD_PORTAL_GUN), Some(39));
    assert_eq!(GameProfile::Etjump.internal_weapon(40), Some(37)); // WP_GPG40
    assert_eq!(GameProfile::Etjump.wire_weapon(37), Some(40));
    assert_eq!(GameProfile::Etjump.internal_weapon(50), Some(47)); // WP_MOBILE_MG42_SET
    assert_eq!(GameProfile::Etjump.wire_weapon(47), Some(50));
    // ETJump events: EV_GENERAL_CLIENT_SOUND_VOLUME (53) shifts EV_OBITUARY to 71 and EV_MEDIC_CALL to 130.
    assert_eq!(GameProfile::Etjump.event_from_wire(53), Some(51));
    assert_eq!(GameProfile::Etjump.event_from_wire(64), Some(61)); // EV_BULLET
    assert_eq!(GameProfile::Etjump.event_from_wire(71), Some(68)); // EV_OBITUARY
    assert_eq!(GameProfile::Etjump.event_to_wire(68), Some(71));
    assert_eq!(GameProfile::Etjump.event_from_wire(130), Some(127)); // EV_MEDIC_CALL
    assert_eq!(GameProfile::Etjump.event_to_wire(127), Some(130));
    // ETJump MODs: MOD_PORTAL_GUN (63) shifts MOD_SWITCHTEAM to 65.
    assert_eq!(
        GameProfile::Etjump.means_of_death_from_wire(63),
        Some(MOD_MOD_PORTAL_GUN)
    );
    assert_eq!(GameProfile::Etjump.means_of_death_from_wire(65), Some(59));

    // No Quarter: dropped WP_MAPMORTAR, WP_TRIPMINE, WP_LOCKPICK and added 47..62.
    for (wire, internal) in [
        (18, 19),             // WP_MEDKIT
        (29, 30),             // WP_MOBILE_MG42
        (46, 47),             // WP_MOBILE_MG42_SET
        (47, WP_MOD_SHOTGUN), // WP_SHOTGUN
        (49, 49),             // WP_MOBILE_BROWNING
        (51, WP_NQ_BAR),      // WP_BAR
        (52, WP_NQ_BAR_SET),  // WP_BAR_SET
        (53, WP_NQ_STG44),    // WP_STG44
        (54, WP_NQ_JOHNSON),  // WP_JOHNSON
        (55, 53),             // WP_BAZOOKA
        (56, 54),             // WP_MP34
        (57, 51),             // WP_MORTAR2
        (59, WP_NQ_VENOM),    // WP_VENOM
        (60, WP_MOD_POISON_SYRINGE),
        (62, WP_NQ_JOHNSON_SCOPE),
    ] {
        assert_eq!(
            GameProfile::NoQuarter.internal_weapon(wire),
            Some(internal),
            "nq wire {wire}"
        );
        assert_eq!(
            GameProfile::NoQuarter.wire_weapon(internal),
            Some(wire),
            "nq internal {internal}"
        );
    }
    // NQ 1.2.7 / 1.2.9 events: EV_STEP_4 (12 -> 12), EV_FALL_DMG_10 (20 -> 20),
    // EV_FIRE_WEAPON (37 -> 39), EV_BULLET (57 -> 61), EV_OBITUARY (65 -> 68),
    // EV_MEDIC_CALL (109 -> 127), EV_BODY_DP (112 -> 129), EV_SHOVE_SOUND (119 -> 128).
    for (wire, internal) in [
        (12, 12),
        (20, 20),
        (37, 39),
        (57, 61),
        (65, 68),
        (109, 127),
        (112, 129),
        (119, 128),
    ] {
        assert_eq!(GameProfile::NoQuarter.event_from_wire(wire), Some(internal));
        assert_eq!(GameProfile::NoQuarter.event_to_wire(internal), Some(wire));
    }
    // NQ stats: STAT_XP (6 -> 5), STAT_PS_FLAGS (10 -> 6), STAT_SPRINTTIME (11 -> 8), STAT_AIRLEFT (12 -> 7).
    assert_eq!(GameProfile::NoQuarter.stat_index_from_wire(6), Some(5));
    assert_eq!(GameProfile::NoQuarter.stat_index_from_wire(10), Some(6));
    assert_eq!(GameProfile::NoQuarter.stat_index_from_wire(11), Some(8));
    assert_eq!(GameProfile::NoQuarter.stat_index_from_wire(12), Some(7));
    // NQ hints: HINT_BUILD (29 -> 38), HINT_REVIVE (31 -> 40), HINT_BAD_USER (41 -> 49).
    assert_eq!(GameProfile::NoQuarter.cursor_hint_from_wire(29), 38);
    assert_eq!(GameProfile::NoQuarter.cursor_hint_from_wire(31), 40);
    assert_eq!(GameProfile::NoQuarter.cursor_hint_from_wire(41), 49);
    // NQ MODs.
    assert_eq!(
        GameProfile::NoQuarter.means_of_death_from_wire(67),
        Some(MOD_MOD_BAR)
    );
    assert_eq!(
        GameProfile::NoQuarter.means_of_death_from_wire(68),
        Some(MOD_MOD_STG44)
    );
    assert_eq!(
        GameProfile::NoQuarter.means_of_death_from_wire(72),
        Some(MOD_MOD_VENOM)
    );
    assert_eq!(
        GameProfile::NoQuarter.means_of_death_from_wire(73),
        Some(60) // MOD_SHOVE
    );
}

#[test]
fn mod_extended_weapons_and_mods_round_trip() {
    // Jaymod 2.2.0: poison syringe (50), adrenaline share (51), M97 shotgun (52),
    // poison gas (53), bouncing betty (54), poison gas landmine (55), molotov (56).
    for (wire, internal) in [
        (50, WP_MOD_POISON_SYRINGE),
        (51, WP_JAY_ADRENALINE_SHARE),
        (52, WP_MOD_SHOTGUN),
        (53, WP_JAY_POISON_GAS),
        (54, WP_JAY_LANDMINE_BBETTY),
        (55, WP_JAY_LANDMINE_PGAS),
        (56, WP_JAY_MOLOTOV),
    ] {
        assert_eq!(GameProfile::Jaymod.internal_weapon(wire), Some(internal));
        assert_eq!(GameProfile::Jaymod.wire_weapon(internal), Some(wire));
    }
    assert_eq!(GameProfile::Jaymod.wire_weapon(63), None);
    assert_eq!(GameProfile::Jaymod.et_events_base(), 64);
    assert_eq!(GameProfile::Jaymod.entity_type_from_wire(61), ET_UNMAPPED);
    assert_eq!(GameProfile::Jaymod.entity_type_from_wire(63), ET_UNMAPPED);
    assert_eq!(GameProfile::Jaymod.event_from_wire(121), Some(1)); // EV_FOOTSTEP
    assert_eq!(GameProfile::Jaymod.event_from_wire(110), Some(39)); // EV_FIRE_WEAPON
    assert_eq!(GameProfile::Jaymod.event_to_wire(39), Some(110));
    assert_eq!(GameProfile::Jaymod.event_from_wire(91), Some(68)); // EV_OBITUARY
    assert_eq!(GameProfile::Jaymod.event_to_wire(68), Some(91));
    assert_eq!(
        GameProfile::Jaymod.means_of_death_from_wire(65),
        Some(MOD_MOD_GOOMBA)
    );
    assert_eq!(
        GameProfile::Jaymod.means_of_death_from_wire(70),
        Some(MOD_MOD_SHOTGUN)
    );
    assert_eq!(GameProfile::Jaymod.means_of_death_from_wire(73), Some(60));

    // silEnT: tripmine (29), PPSh-41 (50), poison (51), throwing knife (52).
    for (wire, internal) in [
        (29, WP_MOD_TRIPMINE),
        (50, WP_MOD_PPSH),
        (51, WP_MOD_POISON_SYRINGE),
        (52, WP_MOD_THROWING_KNIFE),
    ] {
        assert_eq!(GameProfile::Silent.internal_weapon(wire), Some(internal));
        assert_eq!(GameProfile::Silent.wire_weapon(internal), Some(wire));
    }
    assert_eq!(GameProfile::Silent.wire_weapon(WP_MOD_SHOTGUN), None);
    assert_eq!(
        GameProfile::Silent.means_of_death_from_wire(47),
        Some(MOD_MOD_TRIPMINE)
    );
    assert_eq!(
        GameProfile::Silent.means_of_death_from_wire(65),
        Some(MOD_MOD_PPSH)
    );

    // N!tmod: tripmine (29), poison (50), throwing knife (51), artillery (52).
    for (wire, internal) in [
        (29, WP_MOD_TRIPMINE),
        (50, WP_MOD_POISON_SYRINGE),
        (51, WP_MOD_THROWING_KNIFE),
        (52, WP_MOD_ARTILLERY),
    ] {
        assert_eq!(GameProfile::Nitmod.internal_weapon(wire), Some(internal));
        assert_eq!(GameProfile::Nitmod.wire_weapon(internal), Some(wire));
    }
    assert_eq!(
        GameProfile::Nitmod.means_of_death_from_wire(47),
        Some(MOD_MOD_TRIPMINE)
    );
    assert_eq!(
        GameProfile::Nitmod.means_of_death_from_wire(65),
        Some(MOD_MOD_POISON)
    );

    // ET:Legacy does not accept mod-only weapons >= 56.
    assert_eq!(GameProfile::Legacy.wire_weapon(WP_MOD_SHOTGUN), None);
}

#[test]
fn etmain_weapon_numbers_skip_tripmine_and_lockpick() {
    let e = GameProfile::Etmain;
    // Vanilla -> ET:Legacy weapon numbers.
    for (vanilla, legacy) in [
        (28, 28), // WP_SATCHEL_DET
        (30, 29), // WP_SMOKE_BOMB
        (31, 30), // WP_MOBILE_MG42
        (32, 31), // WP_K43
        (34, 33), // WP_DUMMY_MG42
        (35, 34), // WP_MORTAR
        (37, 35), // WP_AKIMBO_COLT
        (43, 41), // WP_K43_SCOPE
        (45, 43), // WP_MORTAR_SET
        (49, 47), // WP_MOBILE_MG42_SET
    ] {
        assert_eq!(
            e.internal_weapon(vanilla),
            Some(legacy),
            "vanilla {vanilla}"
        );
        assert_eq!(e.wire_weapon(legacy), Some(vanilla), "legacy {legacy}");
    }
    assert_eq!(e.internal_weapon(29), None);
    assert_eq!(e.internal_weapon(36), None);
    assert_eq!(e.weapon_from_wire(29), 0);
    // WP_MOBILE_BROWNING does not exist on etmain.
    assert_eq!(e.wire_weapon(49), None);
    assert_eq!(e.weapon_to_wire(49), 0);
    for w in 0..50 {
        if let Some(internal) = e.internal_weapon(w) {
            assert_eq!(e.wire_weapon(internal), Some(w));
        }
    }
    let l = GameProfile::Legacy;
    for w in 0..56 {
        assert_eq!(l.weapon_from_wire(w), w);
        assert_eq!(l.weapon_to_wire(w), w);
    }
}

#[test]
fn etmain_events_skip_jump_and_venom_and_round_trip() {
    let e = GameProfile::Etmain;
    for (vanilla, internal) in [
        (0, 0),   // EV_NONE
        (23, 23), // EV_FALL_DMG_50
        (24, crate::EV_JUMP),
        (25, 24), // EV_WATER_TOUCH
        (34, 33), // EV_EMPTYCLIP (commented out in ET:Legacy, slot kept)
        (40, 39), // EV_FIRE_WEAPON
        (61, 60), // EV_RAILTRAIL
        (62, crate::EV_VENOM),
        (63, 61),   // EV_BULLET
        (70, 68),   // EV_OBITUARY
        (71, 69),   // EV_STOPSTREAMINGSOUND
        (126, 124), // EV_POPUPMESSAGE
        (129, 127), // EV_MEDIC_CALL
    ] {
        assert_eq!(
            e.event_from_wire(vanilla),
            Some(internal),
            "vanilla {vanilla}"
        );
        assert_eq!(
            e.event_to_wire(internal),
            Some(vanilla),
            "internal {internal}"
        );
    }
    assert_eq!(e.event_from_wire(130), None);
    assert_eq!(e.event_from_wire(-1), None);
    // ET:Legacy-only EV_SHOVE_SOUND .. EV_PLAYER_REVIVE.
    for legacy_only in 128..134 {
        assert_eq!(e.event_to_wire(legacy_only), None);
    }
    for wire in 0..ETMAIN_EV_MAX_EVENTS {
        let internal = e.event_from_wire(wire).expect("vanilla event");
        assert_eq!(e.event_to_wire(internal), Some(wire));
    }
    let l = GameProfile::Legacy;
    for raw in 0..134 {
        assert_eq!(l.event_from_wire(raw), Some(raw));
        assert_eq!(l.event_to_wire(raw), Some(raw));
    }
}

#[test]
fn etmain_means_of_death_skip_the_dropped_vanilla_mods() {
    let e = GameProfile::Etmain;
    for (vanilla, legacy) in [
        (1, 1),   // MOD_MACHINEGUN
        (6, 5),   // MOD_KNIFE
        (12, 11), // MOD_GARAND
        (14, 12), // MOD_SILENCER
        (24, 21), // MOD_KICKED
        (37, 33), // MOD_SUICIDE
        (41, 37), // MOD_CARBINE
        (46, 42), // MOD_SATCHEL
        (48, 43), // MOD_SMOKEBOMB
        (55, 50), // MOD_K43
        (64, 59), // MOD_SWITCHTEAM
    ] {
        assert_eq!(
            e.means_of_death_from_wire(vanilla),
            Some(legacy),
            "{vanilla}"
        );
    }
    for dropped in [5, 13, 21, 25, 47, 65] {
        assert_eq!(e.means_of_death_from_wire(dropped), None, "{dropped}");
    }
    assert_eq!(GameProfile::Legacy.means_of_death_from_wire(37), Some(37));
}

#[test]
fn etmain_stats_and_powerups_map_to_legacy_slots() {
    let e = GameProfile::Etmain;
    // STAT_PLAYER_CLASS 5 -> 4, STAT_XP 8 -> 5, STAT_MAX_HEALTH 4 -> 3.
    assert_eq!(e.stat_index_from_wire(5), Some(4));
    assert_eq!(e.stat_index_from_wire(8), Some(5));
    assert_eq!(e.stat_index_from_wire(4), Some(3));
    assert_eq!(e.stat_index_from_wire(3), None);
    assert_eq!(e.stat_index_from_wire(0), Some(0));
    // PW_NOFATIGUE 5 -> 4, PW_ADRENALINE 12 -> 11, PW_OPS_CLASS_3 11 -> 10, PW_BREATHER gone.
    assert_eq!(e.powerup_index_from_wire(5), Some(4));
    assert_eq!(e.powerup_index_from_wire(12), Some(11));
    assert_eq!(e.powerup_index_from_wire(11), Some(10));
    assert_eq!(e.powerup_index_from_wire(4), None);
    assert_eq!(e.powerup_index_from_wire(1), Some(1));
    assert_eq!(e.powerup_index_from_wire(15), Some(15));
    assert_eq!(GameProfile::Legacy.stat_index_from_wire(8), Some(8));
    assert_eq!(GameProfile::Legacy.powerup_index_from_wire(12), Some(12));
}
