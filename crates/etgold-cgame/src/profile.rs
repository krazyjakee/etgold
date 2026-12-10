//! Per-server game-module dialect ([`GameProfile`]) and the conversion of a vanilla `etmain`
//! server's snapshots into the ET:Legacy numbering every other cgame module uses.
//!
//! The profile is detected from `CS_SERVERINFO` `gamename` (falling back to `CS_SYSTEMINFO`
//! `fs_game`) on every gamestate ([`crate::CGameState::game_profile`]), and the revision of
//! that mod's numbering from `mod_version` ([`crate::CGameState::wire_layout`]); the two make
//! the server's [`GameDialect`] ([`crate::CGameState::dialect`]). On an `etmain`-derived
//! server, [`normalize_snapshot`] runs on every incoming snapshot (`CGameModule::on_snapshot`):
//! weapon numbers (`ps.weapon`, `ps.nextWeapon`, `ps.weapons`, the `ammo` / `ammoclip` slots,
//! entity `weapon`), `stats[]` and `powerups[]` (playerstate and entity bits) are moved to their
//! ET:Legacy slots, and `entity_event_t` numbers (playerstate / entity events and temp-entity
//! `eType = ET_EVENTS + event`, plus the obituary's `meansOfDeath_t`) to the internal numbering
//! ([`EntityEvent`]), so prediction, HUD, events and rendering see one layout.
//! `usercmd_t.weapon` goes back out through [`GameProfile::weapon_to_wire`].

use etgold_net::{EntityState, PlayerState, ProtocolProfile, Snapshot};
pub use etgold_physics::{GameDialect, GameProfile, WireLayout};
use etgold_physics::{HOLDBREATHTIME, MAX_SPRINT_TIME, STAT_AIRLEFT, STAT_SPRINTTIME};

use crate::bg_public::{ET_CORPSE, ET_MISSILE, ET_PLAYER};
use crate::events::{ET_EVENTS_LEGACY, EntityEvent};

/// `WP_LANDMINE` (same ID in vanilla `etmain` and ET:Legacy).
const WP_LANDMINE: i32 = 26;

/// The wire entity-event dialect of `game`'s module, for decoding un-normalized snapshots
/// ([`EntityEvent::from_raw_for_profile`], [`crate::EventDispatcher::with_profile`]).
/// [`normalize_snapshot`] output is always in the internal ([`ProtocolProfile::EtLegacy`])
/// numbering.
#[must_use]
pub const fn event_profile(game: GameProfile) -> ProtocolProfile {
    match game {
        GameProfile::Legacy => ProtocolProfile::EtLegacy,
        GameProfile::Etmain
        | GameProfile::Etpro
        | GameProfile::Jaymod
        | GameProfile::Silent
        | GameProfile::Nitmod
        | GameProfile::Etjump
        | GameProfile::NoQuarter => ProtocolProfile::Et260b,
    }
}

/// Converts `snapshot` from `game`'s numbering to the internal (ET:Legacy) one. `game` is the
/// server's [`GameDialect`]; a bare [`GameProfile`] stands for that mod's reference release.
pub fn normalize_snapshot(snapshot: &mut Snapshot, game: impl Into<GameDialect>) {
    let game: GameDialect = game.into();
    if game.is_legacy() {
        return;
    }
    normalize_player_state(&mut snapshot.player_state, game);
    for entity in &mut snapshot.entities {
        normalize_entity_state(entity, game);
    }
}

/// Moves weapon-indexed slots (`ammo[]`, `ammoclip[]`) to their internal weapon numbers.
fn remap_weapon_slots<T: Copy + Default>(slots: &mut [T], game: GameDialect) {
    let wire = slots.to_vec();
    slots.fill(T::default());
    for (index, value) in wire.into_iter().enumerate() {
        let internal = i32::try_from(index)
            .ok()
            .and_then(|w| game.internal_weapon(w))
            .and_then(|w| usize::try_from(w).ok());
        if let Some(slot) = internal.and_then(|w| slots.get_mut(w)) {
            *slot = value;
        }
    }
}

/// Moves the bits of a `weapons[2]` ownership mask to their internal weapon numbers.
fn remap_weapon_bits(weapons: [i32; 2], game: GameDialect) -> [i32; 2] {
    let mut out = [0_i32; 2];
    for wire in 0..64_i32 {
        if weapons[(wire >> 5) as usize] & (1 << (wire & 31)) == 0 {
            continue;
        }
        if let Some(w) = game.internal_weapon(wire).filter(|w| (0..64).contains(w)) {
            out[(w >> 5) as usize] |= 1 << (w & 31);
        }
    }
    out
}

/// Moves the bits of an `entityState_t.powerups` mask to their internal powerup slots.
fn remap_powerup_bits(powerups: i32, game: GameDialect) -> i32 {
    let mut out = 0_i32;
    for wire in 0..32_usize {
        if powerups & (1 << wire) == 0 {
            continue;
        }
        if let Some(p) = game.powerup_index_from_wire(wire).filter(|&p| p < 32) {
            out |= 1 << p;
        }
    }
    out
}

/// Converts a playerstate from `game`'s numbering to the internal (ET:Legacy) one.
///
/// Vanilla `etmain` does not network stamina, breath or the lean flags (No Quarter before
/// 1.2.9 networks stamina but not breath); their ET:Legacy slots get the full / empty values
/// and prediction supplies the real ones ([`etgold_physics::PmoveExt::sprint_time`],
/// [`etgold_physics::PmoveExt::air_left`]).
pub fn normalize_player_state(ps: &mut PlayerState, game: impl Into<GameDialect>) {
    let game: GameDialect = game.into();
    if game.is_legacy() {
        return;
    }
    ps.weapon = game.weapon_from_wire(ps.weapon);
    ps.next_weapon = game.weapon_from_wire(ps.next_weapon);
    ps.weapons = remap_weapon_bits(ps.weapons, game);
    remap_weapon_slots(&mut ps.ammo, game);
    remap_weapon_slots(&mut ps.ammoclip, game);

    let wire_stats = ps.stats;
    ps.stats.fill(0);
    for (index, &value) in wire_stats.iter().enumerate() {
        if let Some(slot) = game
            .stat_index_from_wire(index)
            .and_then(|i| ps.stats.get_mut(i))
        {
            *slot = value;
        }
    }
    if !game.networks_air() {
        ps.stats[STAT_AIRLEFT] = HOLDBREATHTIME as i16;
    }
    if !game.networks_stamina() {
        ps.stats[STAT_SPRINTTIME] = MAX_SPRINT_TIME as i16;
    }

    for event in &mut ps.events {
        *event = EntityEvent::internal_raw_from_dialect(*event, game);
    }

    let wire_powerups = ps.powerups;
    ps.powerups.fill(0);
    for (index, &value) in wire_powerups.iter().enumerate() {
        if let Some(slot) = game
            .powerup_index_from_wire(index)
            .and_then(|i| ps.powerups.get_mut(i))
        {
            *slot = value;
        }
    }

    ps.server_cursor_hint = game.cursor_hint_from_wire(ps.server_cursor_hint);
}

/// Converts an entity state from `game`'s numbering to the internal (ET:Legacy) one: the
/// `weapon` of players, corpses, missiles and temp-entity events (other entity types reuse the
/// field for frame times and flags), the powerup bits of players and corpses, and the event
/// numbers (`event`, `events[]`, temp-entity `eType`).
pub fn normalize_entity_state(es: &mut EntityState, game: impl Into<GameDialect>) {
    let game: GameDialect = game.into();
    if game.is_legacy() {
        return;
    }
    let et_events = game.et_events_base();
    let is_temp_event = es.e_type >= et_events;
    if !is_temp_event {
        es.e_type = game.entity_type_from_wire(es.e_type);
    }
    let player = matches!(es.e_type, ET_PLAYER | ET_CORPSE);
    // `G_ExplodeMissile` sets `eType = ET_GENERAL (0)` while preserving `weapon` on the
    // exploding missile entity so the client selects the right explosion sound/VFX.
    let exploding_general =
        es.e_type == 0 && es.weapon != 0 && (es.event != 0 || es.event_sequence != 0);
    if player || es.e_type == ET_MISSILE || is_temp_event || exploding_general {
        es.weapon = game.weapon_from_wire(es.weapon);
    }
    // Vanilla W:ET 2.60b / `etmain` (and No Quarter / ETJump) encodes landmine state in
    // `s.teamNum` rather than ET:Legacy's `s.effect1Time`: `< 4` armed (`effect1Time = 1`),
    // `4..8` unarmed (`0`), `>= 8` triggered (`2`), with the owning team in `teamNum % 4`
    // (`G_LandmineArmed` / `G_LandmineTriggered` / `CG_Missile`).
    let is_landmine = es.weapon == WP_LANDMINE
        || (game.game == GameProfile::Jaymod
            && matches!(
                es.weapon,
                etgold_physics::WP_JAY_LANDMINE_BBETTY | etgold_physics::WP_JAY_LANDMINE_PGAS
            ));
    if es.e_type == ET_MISSILE && is_landmine {
        es.effect1_time = if (0..4).contains(&es.team_num) {
            1
        } else if es.team_num >= 8 {
            2
        } else {
            0
        };
        es.team_num = es.team_num.rem_euclid(4);
    }
    if player {
        es.next_weapon = game.weapon_from_wire(es.next_weapon);
        es.powerups = remap_powerup_bits(es.powerups, game);
    }

    // Move temp entities from the server's `ET_EVENTS` base (58 NQ 1.2.x, 61 vanilla, 63 .. 70
    // ETJump by version) to ETGold's internal `ET_EVENTS_LEGACY` base and internal event number.
    if is_temp_event {
        es.e_type =
            ET_EVENTS_LEGACY + EntityEvent::internal_raw_from_dialect(es.e_type - et_events, game);
        // Normalize `meansOfDeath_t` carried in `EV_OBITUARY`'s `eventParm`.
        if es.e_type == ET_EVENTS_LEGACY + EntityEvent::Obituary.as_raw() {
            es.event_parm = game.means_of_death_from_wire(es.event_parm).unwrap_or(0);
        }
    }
    if es.event != 0 {
        es.event = EntityEvent::internal_raw_from_dialect(es.event, game);
    }
    for event in &mut es.events {
        *event = EntityEvent::internal_raw_from_dialect(*event, game);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::ET_EVENTS_ETMAIN;

    #[test]
    fn etmain_playerstate_moves_weapons_stats_and_powerups_to_legacy_slots() {
        // Vanilla: MG42 = 31 held, mortar = 35 next, owns WP_FG42 (33) and WP_K43_SCOPE (43).
        let mut ps = PlayerState {
            weapon: 31,
            next_weapon: 35,
            ..PlayerState::default()
        };
        ps.weapons[1] = 1 << (33 - 32) | 1 << (43 - 32);
        ps.weapons[0] = 1 << 31 | 1 << 29;
        ps.ammo[33] = 60; // FG42 reserve
        ps.ammoclip[31] = 150; // MG42 clip
        ps.stats[0] = 100;
        ps.stats[4] = 125; // STAT_MAX_HEALTH
        ps.stats[5] = 4; // STAT_PLAYER_CLASS = PC_COVERTOPS
        ps.stats[8] = 1234; // STAT_XP
        ps.powerups[5] = 7; // PW_NOFATIGUE
        ps.powerups[12] = 9000; // PW_ADRENALINE
        ps.powerups[4] = 1; // PW_BREATHER

        normalize_player_state(&mut ps, GameProfile::Etmain);

        assert_eq!(ps.weapon, 30); // WP_MOBILE_MG42
        assert_eq!(ps.next_weapon, 34); // WP_MORTAR
        // WP_FG42 (32) and WP_K43_SCOPE (41).
        assert_eq!(ps.weapons[1], 1 | 1 << (41 - 32));
        // WP_MOBILE_MG42 (30); vanilla WP_TRIPMINE (29) has no internal slot.
        assert_eq!(ps.weapons[0], 1 << 30);
        assert_eq!(ps.ammo[32], 60);
        assert_eq!(ps.ammo[33], 0, "no FG42 ammo in the mounted-MG heat slot");
        assert_eq!(ps.ammoclip[30], 150);
        assert_eq!(ps.stats[0], 100);
        assert_eq!(ps.stats[3], 125);
        assert_eq!(ps.stats[4], 4);
        assert_eq!(ps.stats[5], 1234);
        assert_eq!(ps.stats[STAT_SPRINTTIME], MAX_SPRINT_TIME as i16);
        assert_eq!(ps.stats[STAT_AIRLEFT], HOLDBREATHTIME as i16);
        assert_eq!(ps.stats[6], 0);
        assert_eq!(ps.powerups[4], 7);
        assert_eq!(ps.powerups[11], 9000);
        assert_eq!(ps.powerups[3], 0);
    }

    #[test]
    fn etmain_events_move_to_the_internal_numbering() {
        use crate::events::EV_EVENT_BITS;

        // a vanilla jump, water touch and weapon fire in the playerstate ring.
        let mut ps = PlayerState {
            events: [24, 25, 40, 1],
            ..PlayerState::default()
        };
        normalize_player_state(&mut ps, GameProfile::Etmain);
        assert_eq!(
            ps.events,
            [
                EntityEvent::Jump.as_raw(),
                EntityEvent::WaterTouch.as_raw(),
                EntityEvent::FireWeapon.as_raw(),
                EntityEvent::Footstep.as_raw(),
            ]
        );

        // `/kill`: the obituary temp entity (vanilla ET_EVENTS 61 + EV_OBITUARY 70) and the
        // victim's EV_DEATH3 (69) with toggle bits.
        let mut obituary = EntityState {
            e_type: ET_EVENTS_ETMAIN + 70,
            event_parm: 37, // vanilla MOD_SUICIDE
            ..EntityState::default()
        };
        normalize_entity_state(&mut obituary, GameProfile::Etmain);
        assert_eq!(
            obituary.e_type,
            ET_EVENTS_LEGACY + EntityEvent::Obituary.as_raw()
        );
        assert_eq!(
            crate::events::MeansOfDeath::from_i32(obituary.event_parm),
            crate::events::MeansOfDeath::Suicide
        );
        let mut victim = EntityState {
            e_type: ET_PLAYER,
            event: 69 | 0x100,
            events: [63, 0, 0, 0],
            ..EntityState::default()
        };
        normalize_entity_state(&mut victim, GameProfile::Etmain);
        assert_eq!(victim.event & !EV_EVENT_BITS, EntityEvent::Death3.as_raw());
        assert_eq!(victim.event & EV_EVENT_BITS, 0x100);
        assert_eq!(victim.events[0], EntityEvent::Bullet.as_raw());

        // ET:Legacy events are already internal.
        let mut legacy = EntityState {
            e_type: ET_EVENTS_LEGACY + 68,
            event: 24,
            ..EntityState::default()
        };
        let before = legacy;
        normalize_entity_state(&mut legacy, GameProfile::Legacy);
        assert_eq!(legacy, before);
    }

    #[test]
    fn legacy_snapshots_are_untouched() {
        let mut ps = PlayerState {
            weapon: 31,
            ..PlayerState::default()
        };
        ps.stats[8] = 5000;
        ps.powerups[11] = 1;
        let before = ps.clone();
        normalize_player_state(&mut ps, GameProfile::Legacy);
        assert_eq!(ps, before);
    }

    #[test]
    fn etmain_entities_remap_weapons_only_where_they_are_weapons() {
        let mut player = EntityState {
            e_type: ET_PLAYER,
            weapon: 43,
            powerups: 1 << 6 | 1 << 8 | 1 << 9, // PW_REDFLAG, PW_OPS_DISGUISED, PW_OPS_CLASS_1
            ..EntityState::default()
        };
        normalize_entity_state(&mut player, GameProfile::Etmain);
        assert_eq!(player.weapon, 41);
        assert_eq!(player.powerups, 1 << 5 | 1 << 7 | 1 << 8);

        let mut missile = EntityState {
            e_type: ET_MISSILE,
            weapon: 35, // WP_MORTAR shell
            ..EntityState::default()
        };
        normalize_entity_state(&mut missile, GameProfile::Etmain);
        assert_eq!(missile.weapon, 34);

        // `ET_GAMEMODEL` keeps `1000 / fps` in `weapon`.
        let mut model = EntityState {
            e_type: 16,
            weapon: 33,
            ..EntityState::default()
        };
        normalize_entity_state(&mut model, GameProfile::Etmain);
        assert_eq!(model.weapon, 33);
    }

    #[test]
    fn etmain_remaps_hint_bad_user_without_touching_legacy_hint_restricted() {
        // vanilla `HINT_BAD_USER` (48) maps to internal `HINT_BAD_USER` (49).
        let mut etmain_ps = PlayerState {
            server_cursor_hint: 48,
            ..PlayerState::default()
        };
        normalize_player_state(&mut etmain_ps, GameProfile::Etmain);
        assert_eq!(etmain_ps.server_cursor_hint, 49);

        // Other vanilla cursor hints stay intact.
        let mut satchel_ps = PlayerState {
            server_cursor_hint: 46,
            ..PlayerState::default()
        };
        normalize_player_state(&mut satchel_ps, GameProfile::Etmain);
        assert_eq!(satchel_ps.server_cursor_hint, 46);

        // ET:Legacy `HINT_RESTRICTED` (48) stays 48.
        let mut legacy_ps = PlayerState {
            server_cursor_hint: 48,
            ..PlayerState::default()
        };
        normalize_player_state(&mut legacy_ps, GameProfile::Legacy);
        assert_eq!(legacy_ps.server_cursor_hint, 48);
    }

    #[test]
    fn etmain_landmines_normalize_team_num_state_to_legacy_effect1_time() {
        let mine = |team_num: i32| EntityState {
            e_type: ET_MISSILE,
            weapon: WP_LANDMINE,
            team_num,
            effect1_time: 0,
            ..EntityState::default()
        };

        // Armed Axis (`1`) / Allies (`2`) -> `effect1_time = 1`, team preserved.
        let mut armed_axis = mine(1);
        normalize_entity_state(&mut armed_axis, GameProfile::Etmain);
        assert_eq!((armed_axis.effect1_time, armed_axis.team_num), (1, 1));

        let mut armed_allies = mine(2);
        normalize_entity_state(&mut armed_allies, GameProfile::Etmain);
        assert_eq!((armed_allies.effect1_time, armed_allies.team_num), (1, 2));

        // Unarmed Axis (`1 + 4 = 5`) / Allies (`2 + 4 = 6`) -> `effect1_time = 0`, team `% 4`.
        let mut unarmed_axis = mine(5);
        normalize_entity_state(&mut unarmed_axis, GameProfile::Etmain);
        assert_eq!((unarmed_axis.effect1_time, unarmed_axis.team_num), (0, 1));

        let mut unarmed_allies = mine(6);
        normalize_entity_state(&mut unarmed_allies, GameProfile::Etmain);
        assert_eq!(
            (unarmed_allies.effect1_time, unarmed_allies.team_num),
            (0, 2)
        );

        // Triggered Axis (`1 + 8 = 9`) / Allies (`2 + 8 = 10`) -> `effect1_time = 2`, team `% 4`.
        let mut triggered_axis = mine(9);
        normalize_entity_state(&mut triggered_axis, GameProfile::Etmain);
        assert_eq!(
            (triggered_axis.effect1_time, triggered_axis.team_num),
            (2, 1)
        );

        let mut triggered_allies = mine(10);
        normalize_entity_state(&mut triggered_allies, GameProfile::Etmain);
        assert_eq!(
            (triggered_allies.effect1_time, triggered_allies.team_num),
            (2, 2)
        );

        // ET:Legacy landmines already use `effect1_time` directly and remain untouched.
        let mut legacy_unarmed = mine(1);
        normalize_entity_state(&mut legacy_unarmed, GameProfile::Legacy);
        assert_eq!(
            (legacy_unarmed.effect1_time, legacy_unarmed.team_num),
            (0, 1)
        );
    }

    #[test]
    fn community_mod_snapshots_normalize_extended_weapons_and_obituaries() {
        use etgold_physics::{
            MOD_MOD_PPSH, MOD_MOD_SHOTGUN, MOD_MOD_TRIPMINE, WP_MOD_POISON_SYRINGE, WP_MOD_PPSH,
            WP_MOD_SHOTGUN, WP_MOD_TRIPMINE,
        };

        // Jaymod 2.2.0: M97 shotgun (wire 52) + shotgun obituary (ET_EVENTS=64, EV_OBITUARY=91, MOD_M97=70).
        let mut jay_ps = PlayerState {
            weapon: 52,
            ..PlayerState::default()
        };
        jay_ps.weapons[1] = 1 << (52 - 32);
        jay_ps.ammoclip[52] = 6;
        jay_ps.ammo[52] = 18;
        normalize_player_state(&mut jay_ps, GameProfile::Jaymod);
        assert_eq!(jay_ps.weapon, WP_MOD_SHOTGUN);
        assert_eq!(jay_ps.ammoclip[WP_MOD_SHOTGUN as usize], 6);
        assert_eq!(jay_ps.ammo[WP_MOD_SHOTGUN as usize], 18);
        assert_ne!(jay_ps.weapons[1] & (1 << (WP_MOD_SHOTGUN - 32)), 0);

        let mut jay_obit = EntityState {
            e_type: GameProfile::Jaymod.et_events_base() + 91,
            event_parm: 70,
            ..EntityState::default()
        };
        normalize_entity_state(&mut jay_obit, GameProfile::Jaymod);
        assert_eq!(jay_obit.event_parm, MOD_MOD_SHOTGUN);
        assert_eq!(
            crate::events::MeansOfDeath::from_i32(jay_obit.event_parm).display_name(),
            "Shotgun"
        );

        // silEnT: PPSh-41 (wire 50) + tripmine (wire 29) + PPSh obituary (wire 65).
        let mut sil_ps = PlayerState {
            weapon: 50,
            next_weapon: 29,
            ..PlayerState::default()
        };
        normalize_player_state(&mut sil_ps, GameProfile::Silent);
        assert_eq!(sil_ps.weapon, WP_MOD_PPSH);
        assert_eq!(sil_ps.next_weapon, WP_MOD_TRIPMINE);

        let mut sil_obit = EntityState {
            e_type: ET_EVENTS_ETMAIN + 70,
            event_parm: 65,
            ..EntityState::default()
        };
        normalize_entity_state(&mut sil_obit, GameProfile::Silent);
        assert_eq!(sil_obit.event_parm, MOD_MOD_PPSH);
        assert_eq!(
            crate::events::MeansOfDeath::from_i32(sil_obit.event_parm).display_name(),
            "PPSh-41"
        );

        // N!tmod: poison syringe (wire 50) + tripmine obituary (wire 47).
        let mut nit_ps = PlayerState {
            weapon: 50,
            ..PlayerState::default()
        };
        normalize_player_state(&mut nit_ps, GameProfile::Nitmod);
        assert_eq!(nit_ps.weapon, WP_MOD_POISON_SYRINGE);

        let mut nit_obit = EntityState {
            e_type: ET_EVENTS_ETMAIN + 70,
            event_parm: 47,
            ..EntityState::default()
        };
        normalize_entity_state(&mut nit_obit, GameProfile::Nitmod);
        assert_eq!(nit_obit.event_parm, MOD_MOD_TRIPMINE);
        assert_eq!(
            crate::events::MeansOfDeath::from_i32(nit_obit.event_parm).display_name(),
            "Tripmine"
        );

        // ETJump: Portal Gun (wire 39), ET_EVENTS = 70, EV_OBITUARY = 71, MOD_PORTAL_GUN = 63.
        let mut etj_ps = PlayerState {
            weapon: 39,
            next_weapon: 40, // WP_GPG40
            ..PlayerState::default()
        };
        normalize_player_state(&mut etj_ps, GameProfile::Etjump);
        assert_eq!(etj_ps.weapon, etgold_physics::WP_MOD_PORTAL_GUN);
        assert_eq!(etj_ps.next_weapon, 37);

        let mut etj_obit = EntityState {
            e_type: 70 + 71,
            event_parm: 63,
            ..EntityState::default()
        };
        normalize_entity_state(&mut etj_obit, GameProfile::Etjump);
        assert_eq!(
            etj_obit.e_type,
            ET_EVENTS_LEGACY + EntityEvent::Obituary.as_raw()
        );
        assert_eq!(etj_obit.event_parm, etgold_physics::MOD_MOD_PORTAL_GUN);
        assert_eq!(
            crate::events::MeansOfDeath::from_i32(etj_obit.event_parm).display_name(),
            "Portal Gun"
        );

        // No Quarter: BAR (wire 51), StG 44 (wire 53), networked stamina/air, compacted hints,
        // ET_EVENTS = 62, EV_OBITUARY = 56, MOD_STG44 = 68.
        let mut nq_ps = PlayerState {
            weapon: 51,
            next_weapon: 53,
            server_cursor_hint: 29, // NQ HINT_BUILD
            ..PlayerState::default()
        };
        nq_ps.stats[6] = 420; // NQ STAT_XP
        nq_ps.stats[11] = 12_345; // NQ STAT_SPRINTTIME
        nq_ps.stats[12] = 9_876; // NQ STAT_AIRLEFT
        normalize_player_state(&mut nq_ps, GameProfile::NoQuarter);
        assert_eq!(nq_ps.weapon, etgold_physics::WP_NQ_BAR);
        assert_eq!(nq_ps.next_weapon, etgold_physics::WP_NQ_STG44);
        assert_eq!(nq_ps.stats[5], 420);
        assert_eq!(nq_ps.stats[STAT_SPRINTTIME], 12_345);
        assert_eq!(nq_ps.stats[STAT_AIRLEFT], 9_876);
        assert_eq!(nq_ps.server_cursor_hint, 38); // internal HINT_BUILD

        let mut nq_obit = EntityState {
            e_type: 58 + 65, // NQ 1.2.9 ET_EVENTS (58) + EV_OBITUARY (65)
            event_parm: 68,  // NQ MOD_STG44
            ..EntityState::default()
        };
        normalize_entity_state(&mut nq_obit, GameProfile::NoQuarter);
        assert_eq!(
            nq_obit.e_type,
            ET_EVENTS_LEGACY + EntityEvent::Obituary.as_raw()
        );
        assert_eq!(nq_obit.event_parm, etgold_physics::MOD_MOD_STG44);
        assert_eq!(
            crate::events::MeansOfDeath::from_i32(nq_obit.event_parm).display_name(),
            "StG 44"
        );

        // NQ 1.2.9 ET_CORPSE (38 -> internal 41) & EV_STEP_4 (12 -> 12, NOT EV_FALL_DMG_10).
        let mut nq_corpse = EntityState {
            e_type: 38,
            weapon: 51,
            event: 12,
            ..EntityState::default()
        };
        normalize_entity_state(&mut nq_corpse, GameProfile::NoQuarter);
        assert_eq!(nq_corpse.e_type, ET_CORPSE);
        assert_eq!(nq_corpse.weapon, etgold_physics::WP_NQ_BAR);
        assert_eq!(nq_corpse.event, EntityEvent::Step4.as_raw());
    }
}
