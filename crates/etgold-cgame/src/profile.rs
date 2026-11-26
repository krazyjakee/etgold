//! Per-server game-module dialect ([`GameProfile`]) and the conversion of a vanilla `etmain`
//! server's snapshots into the ET:Legacy numbering every other cgame module uses.
//!
//! The profile is detected from `CS_SERVERINFO` `gamename` (falling back to `CS_SYSTEMINFO`
//! `fs_game`) on every gamestate ([`crate::CGameState::game_profile`]). On an `etmain`-derived
//! server, [`normalize_snapshot`] runs on every incoming snapshot (`CGameModule::on_snapshot`):
//! weapon numbers (`ps.weapon`, `ps.nextWeapon`, `ps.weapons`, the `ammo` / `ammoclip` slots,
//! entity `weapon`), `stats[]` and `powerups[]` (playerstate and entity bits) are moved to their
//! ET:Legacy slots, so prediction, HUD, events and rendering see one layout.
//! `usercmd_t.weapon` goes back out through [`GameProfile::weapon_to_wire`].

use etgold_net::{EntityState, PlayerState, ProtocolProfile, Snapshot};
pub use etgold_physics::GameProfile;
use etgold_physics::{HOLDBREATHTIME, MAX_SPRINT_TIME, STAT_AIRLEFT, STAT_SPRINTTIME};

use crate::events::ET_EVENTS_ETMAIN;

/// `ET_PLAYER`.
const ET_PLAYER: i32 = 1;
/// `ET_MISSILE`.
const ET_MISSILE: i32 = 3;
/// `ET_CORPSE`.
const ET_CORPSE: i32 = 41;

/// The entity-event dialect ([`crate::EventDispatcher::with_profile`]) of `game`'s module.
#[must_use]
pub const fn event_profile(game: GameProfile) -> ProtocolProfile {
    match game {
        GameProfile::Etmain => ProtocolProfile::Et260b,
        GameProfile::Legacy => ProtocolProfile::EtLegacy,
    }
}

/// Converts `snapshot` from `game`'s numbering to the internal (ET:Legacy) one.
pub fn normalize_snapshot(snapshot: &mut Snapshot, game: GameProfile) {
    if game.is_legacy() {
        return;
    }
    normalize_player_state(&mut snapshot.player_state, game);
    for entity in &mut snapshot.entities {
        normalize_entity_state(entity, game);
    }
}

/// Moves weapon-indexed slots (`ammo[]`, `ammoclip[]`) to their internal weapon numbers.
fn remap_weapon_slots<T: Copy + Default>(slots: &mut [T], game: GameProfile) {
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
fn remap_weapon_bits(weapons: [i32; 2], game: GameProfile) -> [i32; 2] {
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
fn remap_powerup_bits(powerups: i32, game: GameProfile) -> i32 {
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
/// Vanilla `etmain` does not network stamina, breath or the lean flags; their ET:Legacy slots
/// get the full / empty values and prediction supplies the real ones
/// ([`etgold_physics::PmoveExt::sprint_time`], [`etgold_physics::PmoveExt::air_left`]).
pub fn normalize_player_state(ps: &mut PlayerState, game: GameProfile) {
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
    ps.stats[STAT_AIRLEFT] = HOLDBREATHTIME as i16;
    ps.stats[STAT_SPRINTTIME] = MAX_SPRINT_TIME as i16;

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
}

/// Converts an entity state from `game`'s numbering to the internal (ET:Legacy) one: the
/// `weapon` of players, corpses, missiles and temp-entity events (other entity types reuse the
/// field for frame times and flags) and the powerup bits of players and corpses.
pub fn normalize_entity_state(es: &mut EntityState, game: GameProfile) {
    if game.is_legacy() {
        return;
    }
    let player = matches!(es.e_type, ET_PLAYER | ET_CORPSE);
    if player || es.e_type == ET_MISSILE || es.e_type >= ET_EVENTS_ETMAIN {
        es.weapon = game.weapon_from_wire(es.weapon);
    }
    if player {
        es.next_weapon = game.weapon_from_wire(es.next_weapon);
        es.powerups = remap_powerup_bits(es.powerups, game);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
