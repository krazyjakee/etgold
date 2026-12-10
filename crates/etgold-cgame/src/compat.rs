//! Compatibility telemetry: what a server sent that this client has no mapping or handler for.
//!
//! The original engine runs the cgame module the server's mod ships, so it never has to know a
//! mod's numbering. ETGold's native cgame translates each mod's wire numbering through the
//! [`GameProfile`] tables instead, and anything outside those tables is dropped silently
//! ([`crate::normalize_snapshot`] turns an unmapped weapon into `WP_NONE`, an unmapped event
//! stays a number nothing handles, an unknown server command falls through). That is where
//! "strange bugs on community servers" come from, and it leaves no trace.
//!
//! This module makes those drops visible, with one implementation shared by:
//!
//! - the live client: [`CompatLog`] on [`crate::CGameRuntime`] watches every snapshot *before*
//!   normalization and every server command, and renders a report (`/compat_report`);
//! - the strict `.dm_84` replay audit (`examples/dm84_audit`), which walks recorded demos with
//!   the same [`SnapshotWalker`] and the detected [`GameProfile`].
//!
//! Wire numbers are read through the server's [`GameDialect`]: the mod and the revision of its
//! numbering its `mod_version` selects. Every function here also accepts a bare
//! [`GameProfile`], meaning that mod's reference release.
//!
//! Everything here works on **wire** values (the server's own numbering). Counts are bounded:
//! untrusted servers cannot grow the maps past [`MAX_DISTINCT`] entries.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use etgold_net::{MAX_PS_EVENTS, ProtocolProfile, Snapshot};

use crate::bg_public::{ET_CORPSE, ET_MISSILE, ET_PLAYER};
use crate::events::{EV_EVENT_MASK, EntityEvent};
use crate::profile::{GameDialect, GameProfile, WireLayout};
use crate::weapons::WeaponId;

/// Internal (ET:Legacy `q_shared.h`) `entityType_t` values below `ET_EVENTS` that the client
/// knows by name.
pub const ENTITY_TYPES: &[(i32, &str)] = &[
    (0, "ET_GENERAL"),
    (1, "ET_PLAYER"),
    (2, "ET_ITEM"),
    (3, "ET_MISSILE"),
    (4, "ET_MOVER"),
    (5, "ET_BEAM"),
    (6, "ET_PORTAL"),
    (7, "ET_SPEAKER"),
    (9, "ET_TELEPORT_TRIGGER"),
    (10, "ET_INVISIBLE"),
    (12, "ET_OID_TRIGGER"),
    (13, "ET_EXPLOSIVE_INDICATOR"),
    (14, "ET_EXPLOSIVE"),
    (16, "ET_ALARMBOX"),
    (17, "ET_CORONA"),
    (18, "ET_TRAP"),
    (19, "ET_GAMEMODEL"),
    (21, "ET_FLAMEBARREL"),
    (25, "ET_RAMJET"),
    (26, "ET_FLAMETHROWER_CHUNK"),
    (28, "ET_PROP"),
    (30, "ET_CAMERA"),
    (32, "ET_CONSTRUCTIBLE_INDICATOR"),
    (33, "ET_CONSTRUCTIBLE"),
    (34, "ET_CONSTRUCTIBLE_MARKER"),
    (37, "ET_BEAM_2"),
    (38, "ET_TANK_INDICATOR"),
    (39, "ET_TANK_INDICATOR_DEAD"),
    (41, "ET_CORPSE"),
    (42, "ET_SMOKER"),
    (43, "ET_TEMPHEAD"),
    (44, "ET_MG42_BARREL"),
    (45, "ET_TEMPLEGS"),
    (46, "ET_TRIGGER_MULTIPLE"),
    (47, "ET_TRIGGER_FLAGONLY"),
    (48, "ET_TRIGGER_FLAGONLY_MULTIPLE"),
    (49, "ET_GAMEMANAGER"),
    (50, "ET_AAGUN"),
    (51, "ET_CABINET_H"),
    (52, "ET_CABINET_A"),
    (53, "ET_HEALER"),
    (54, "ET_SUPPLIER"),
    (57, "ET_EBS_FIRETEAM"),
    (58, "ET_EBS_SHOUTCAST"),
    (59, "ET_COMMANDMAP_MARKER"),
    (60, "ET_WOLF_OBJECTIVE"),
    // ET:Legacy only; for `etmain` 61 is `ET_EVENTS`.
    (61, "ET_AIRSTRIKE_PLANE"),
];

/// Vanilla 2.60b `ET_EVENTS`: the first number past the entity types every `etmain`-derived mod
/// shares with the base game. A mod with a higher `ET_EVENTS` defines its own types from here.
const VANILLA_ET_EVENTS: i32 = 61;

/// Internal weapon slots reserved for mod weapons (`WP_MOD_*` / `WP_NQ_*`), past ET:Legacy's
/// `WP_NUM_WEAPONS`.
const MOD_WEAPON_SLOTS: std::ops::Range<i32> = 56..64;

/// Upper bound on distinct keys per [`CompatLog`] table (an untrusted server picks the keys).
pub const MAX_DISTINCT: usize = 256;

/// Longest server command head kept verbatim in [`CompatLog::unhandled_server_commands`].
const MAX_COMMAND_HEAD_CHARS: usize = 32;

/// Name of an internal (ET:Legacy) `entityType_t` below `ET_EVENTS`.
#[must_use]
pub fn entity_type_name(e_type: i32) -> Option<&'static str> {
    ENTITY_TYPES
        .iter()
        .find(|(value, _)| *value == e_type)
        .map(|(_, name)| *name)
}

/// The internal entity type name a `game` server's wire `entityType_t` (below its `ET_EVENTS`)
/// resolves to, or `None` when the client has no such type.
///
/// A mod's own entity types (wire numbers from vanilla `ET_EVENTS` up that
/// [`GameProfile::entity_type_from_wire`] passes through unchanged) are never accepted under an
/// ET:Legacy name: without this, e.g. a mod type numbered 61 would read as ET:Legacy's
/// `ET_AIRSTRIKE_PLANE`.
#[must_use]
pub fn wire_entity_type_name(wire: i32, game: impl Into<GameDialect>) -> Option<&'static str> {
    let game: GameDialect = game.into();
    let internal = game.entity_type_from_wire(wire);
    if !game.is_legacy() && wire >= VANILLA_ET_EVENTS && internal == wire {
        return None;
    }
    entity_type_name(internal)
}

/// Decode a wire `entity_event_t` number sent by a `game` server (toggle bits are stripped).
/// [`EntityEvent::Unknown`] carries the **wire** number when the server's table has no internal
/// equivalent for it.
#[must_use]
pub fn decode_wire_event(raw: i32, game: impl Into<GameDialect>) -> EntityEvent {
    let game: GameDialect = game.into();
    let wire = raw & EV_EVENT_MASK;
    if game.is_legacy() {
        // ET:Legacy 2.80.x and earlier still emitted the four vanilla bullet-hit events
        // (`EV_BULLET_HIT_FLESH = 56`, `EV_BULLET_HIT_WALL = 57`, `EV_MG42BULLET_HIT_FLESH = 116`,
        // `EV_MG42BULLET_HIT_WALL = 117`) removed in 2.81.0.
        if game.layout == WireLayout::LegacyPre281 && matches!(wire, 56 | 57 | 116 | 117) {
            return EntityEvent::from_raw(wire);
        }
        return EntityEvent::from_raw_for_profile(wire, ProtocolProfile::EtLegacy);
    }
    match game.event_from_wire(wire).map(EntityEvent::from_raw) {
        Some(EntityEvent::Unknown(_)) | None => EntityEvent::Unknown(wire),
        Some(event) => event,
    }
}

/// What a wire `weapon_t` number sent by a server resolves to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireWeapon {
    /// An ET:Legacy weapon.
    Known(WeaponId),
    /// A mod weapon in an internal mod slot (`WP_MOD_*` / `WP_NQ_*`), by internal number.
    ModSlot(i32),
    /// No internal equivalent: the client treats it as `WP_NONE`.
    Unmapped,
}

/// Classify a wire `weapon_t` number sent by a `game` server.
#[must_use]
pub fn classify_wire_weapon(wire: i32, game: impl Into<GameDialect>) -> WireWeapon {
    let game: GameDialect = game.into();
    match game.internal_weapon(wire) {
        Some(internal) => match WeaponId::from_i32(internal) {
            Some(id) => WireWeapon::Known(id),
            None if !game.is_legacy() && MOD_WEAPON_SLOTS.contains(&internal) => {
                WireWeapon::ModSlot(internal)
            }
            None => WireWeapon::Unmapped,
        },
        None => WireWeapon::Unmapped,
    }
}

/// One wire value seen in a snapshot, with what the client makes of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireItem {
    /// A newly raised playerstate / entity / temp-entity event.
    Event {
        /// Wire `entity_event_t` number (toggle bits stripped).
        wire: i32,
        /// [`decode_wire_event`] of it.
        decoded: EntityEvent,
    },
    /// The `weapon` of the playerstate or of a player, corpse or missile entity.
    Weapon {
        /// Wire `weapon_t` number.
        wire: i32,
        /// [`classify_wire_weapon`] of it.
        class: WireWeapon,
    },
    /// The type of a non-event entity.
    EntityType {
        /// Wire `entityType_t` number.
        wire: i32,
        /// [`wire_entity_type_name`] of it.
        name: Option<&'static str>,
    },
    /// The `meansOfDeath_t` carried by a newly raised obituary.
    MeansOfDeath {
        /// Wire `meansOfDeath_t` number.
        wire: i32,
        /// [`GameProfile::means_of_death_from_wire`] of it.
        internal: Option<i32>,
    },
}

/// Walks un-normalized snapshots and reports each wire value once per occurrence: events when
/// they are raised (not on every snapshot that still carries them), entity types and weapons on
/// every snapshot an entity is in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SnapshotWalker {
    /// Playerstate `eventSequence` of the previous snapshot.
    prev_ps_event_sequence: Option<i32>,
    /// `(eType, event)` each entity number last carried.
    prev_entity_events: HashMap<i32, (i32, i32)>,
}

impl SnapshotWalker {
    /// Forget the previous snapshot (new gamestate / map).
    pub fn reset(&mut self) {
        self.prev_ps_event_sequence = None;
        self.prev_entity_events.clear();
    }

    /// Visit the wire values of `snapshot`, which must still be in `game`'s own numbering
    /// (before [`crate::normalize_snapshot`]).
    pub fn walk(
        &mut self,
        snapshot: &Snapshot,
        game: impl Into<GameDialect>,
        mut visit: impl FnMut(WireItem),
    ) {
        let game: GameDialect = game.into();
        let event = |raw: i32, visit: &mut dyn FnMut(WireItem)| -> EntityEvent {
            let decoded = decode_wire_event(raw, game);
            visit(WireItem::Event {
                wire: raw & EV_EVENT_MASK,
                decoded,
            });
            decoded
        };

        let ps = &snapshot.player_state;
        if let Some(prev) = self.prev_ps_event_sequence {
            // At most `MAX_PS_EVENTS` new events fit the ring, whatever the server claims.
            let first = prev.max(ps.event_sequence.saturating_sub(MAX_PS_EVENTS as i32));
            for seq in first..ps.event_sequence {
                event(ps.events[(seq as usize) & (MAX_PS_EVENTS - 1)], &mut visit);
            }
        }
        self.prev_ps_event_sequence = Some(ps.event_sequence);
        if ps.weapon != 0 {
            visit(WireItem::Weapon {
                wire: ps.weapon,
                class: classify_wire_weapon(ps.weapon, game),
            });
        }

        let base = game.et_events_base();
        for entity in &snapshot.entities {
            let prev = self
                .prev_entity_events
                .insert(entity.number, (entity.e_type, entity.event));
            if entity.e_type >= base {
                // Temp entity: `eType = ET_EVENTS + event`, alive for a few snapshots.
                if prev != Some((entity.e_type, entity.event)) {
                    let decoded = event(entity.e_type - base, &mut visit);
                    if decoded == EntityEvent::Obituary {
                        visit(WireItem::MeansOfDeath {
                            wire: entity.event_parm,
                            internal: game.means_of_death_from_wire(entity.event_parm),
                        });
                    }
                }
                continue;
            }
            visit(WireItem::EntityType {
                wire: entity.e_type,
                name: wire_entity_type_name(entity.e_type, game),
            });
            if entity.event != 0 && prev.is_none_or(|(_, ev)| ev != entity.event) {
                event(entity.event, &mut visit);
            }
            // `weapon` is only a `weapon_t` on players, corpses and missiles.
            let internal_type = game.entity_type_from_wire(entity.e_type);
            if matches!(internal_type, ET_PLAYER | ET_MISSILE | ET_CORPSE) && entity.weapon != 0 {
                visit(WireItem::Weapon {
                    wire: entity.weapon,
                    class: classify_wire_weapon(entity.weapon, game),
                });
            }
        }
    }
}

/// Client-side prediction accuracy: how often the server's playerstate disagreed with what the
/// local `bg_pmove` port predicted.
///
/// The reference client predicts with the same code the server runs, so on a steady connection
/// it almost never misses outside of knockback, teleports and respawns. A high miss rate on one
/// mod means its movement rules differ from what [`GameProfile`] assumes.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PredictionMissStats {
    /// Prediction error checks performed.
    pub checks: u64,
    /// Checks whose error exceeded the smoothing threshold (a visible correction).
    pub misses: u64,
    /// Checks whose error was large enough to snap instead of smoothing (warp / respawn).
    pub snaps: u64,
    /// Largest smoothed error, in Quake units.
    pub max_miss_units: f32,
}

impl PredictionMissStats {
    /// Record one error check. `missed` / `snapped` are the predictor's own threshold results.
    pub fn record(&mut self, error_units: f32, missed: bool, snapped: bool) {
        self.checks = self.checks.saturating_add(1);
        if snapped {
            self.snaps = self.snaps.saturating_add(1);
        } else if missed {
            self.misses = self.misses.saturating_add(1);
            if error_units.is_finite() {
                self.max_miss_units = self.max_miss_units.max(error_units);
            }
        }
    }

    /// Add `other`'s counts to these.
    pub fn absorb(&mut self, other: Self) {
        self.checks = self.checks.saturating_add(other.checks);
        self.misses = self.misses.saturating_add(other.misses);
        self.snaps = self.snaps.saturating_add(other.snaps);
        self.max_miss_units = self.max_miss_units.max(other.max_miss_units);
    }

    /// Misses per hundred checks (`0.0` before the first check).
    #[must_use]
    pub fn miss_percent(&self) -> f64 {
        if self.checks == 0 {
            0.0
        } else {
            self.misses as f64 * 100.0 / self.checks as f64
        }
    }
}

/// Everything one connection's server sent that the client dropped. See the module docs.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CompatLog {
    /// Game module the counts were collected under.
    pub game: GameProfile,
    /// Revision of that module's wire numbering the counts were collected under.
    pub layout: WireLayout,
    /// `CS_SERVERINFO` `gamename` at the last gamestate.
    pub gamename: String,
    /// `CS_SYSTEMINFO` `fs_game` at the last gamestate.
    pub fs_game: String,
    /// Advertised mod version at the last gamestate, if any.
    pub mod_version: Option<String>,
    /// Map of the last gamestate.
    pub map: String,
    /// Snapshots observed.
    pub snapshots: u64,
    /// Wire `entity_event_t` numbers with no internal event, by times raised.
    pub unmapped_events: BTreeMap<i32, u32>,
    /// Wire `weapon_t` numbers with no internal weapon, by snapshot observations.
    pub unmapped_weapons: BTreeMap<i32, u32>,
    /// Wire `entityType_t` numbers with no internal type, by snapshot observations.
    pub unmapped_entity_types: BTreeMap<i32, u32>,
    /// Wire `meansOfDeath_t` numbers with no internal value, by obituaries.
    pub unmapped_means_of_death: BTreeMap<i32, u32>,
    /// Server command heads the cgame has no handler for, by times received.
    pub unhandled_server_commands: BTreeMap<String, u32>,
    /// Prediction accuracy of finished levels (the running level's is in
    /// [`crate::PredictionState::miss_stats`]).
    pub prediction: PredictionMissStats,
    walker: SnapshotWalker,
    /// [`Self::snapshots`] when the log was last marked reported.
    reported_snapshots: u64,
}

fn bump<K: Ord>(map: &mut BTreeMap<K, u32>, key: K) {
    if let Some(count) = map.get_mut(&key) {
        *count = count.saturating_add(1);
    } else if map.len() < MAX_DISTINCT {
        map.insert(key, 1);
    }
}

fn render_counts<K: std::fmt::Display>(out: &mut String, label: &str, map: &BTreeMap<K, u32>) {
    let _ = write!(out, "{label}: ");
    if map.is_empty() {
        out.push_str("none\n");
        return;
    }
    for (i, (key, count)) in map.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        let _ = write!(out, "{key} x{count}");
    }
    out.push('\n');
}

impl CompatLog {
    /// The wire numbering the counts were collected under.
    #[must_use]
    pub const fn dialect(&self) -> GameDialect {
        GameDialect::new(self.game, self.layout)
    }

    /// Start a level: record the server's identity and forget the previous snapshot. A
    /// different game module, or another version of it with different numbering, starts a
    /// fresh log, since wire numbers only mean something relative to one numbering.
    pub fn begin_level(
        &mut self,
        game: impl Into<GameDialect>,
        gamename: &str,
        fs_game: &str,
        mod_version: Option<&str>,
        map: &str,
    ) {
        let dialect: GameDialect = game.into();
        if dialect != self.dialect() {
            *self = Self::default();
        }
        self.game = dialect.game;
        self.layout = dialect.layout;
        self.gamename = gamename.to_owned();
        self.fs_game = fs_game.to_owned();
        self.mod_version = mod_version.map(str::to_owned);
        self.map = map.to_owned();
        self.walker.reset();
    }

    /// Record the unmapped wire values of `snapshot`, which must still be in `game`'s own
    /// numbering (before [`crate::normalize_snapshot`]).
    pub fn observe_snapshot(&mut self, snapshot: &Snapshot, game: impl Into<GameDialect>) {
        self.snapshots = self.snapshots.saturating_add(1);
        let mut walker = std::mem::take(&mut self.walker);
        walker.walk(snapshot, game, |item| self.note(item));
        self.walker = walker;
    }

    fn note(&mut self, item: WireItem) {
        match item {
            WireItem::Event {
                wire,
                decoded: EntityEvent::Unknown(_),
            } => bump(&mut self.unmapped_events, wire),
            WireItem::Weapon {
                wire,
                class: WireWeapon::Unmapped,
            } => bump(&mut self.unmapped_weapons, wire),
            WireItem::EntityType { wire, name: None } => {
                bump(&mut self.unmapped_entity_types, wire)
            }
            WireItem::MeansOfDeath {
                wire,
                internal: None,
            } => bump(&mut self.unmapped_means_of_death, wire),
            WireItem::Event { .. }
            | WireItem::Weapon { .. }
            | WireItem::EntityType { .. }
            | WireItem::MeansOfDeath { .. } => {}
        }
    }

    /// `true` when snapshots arrived since [`Self::mark_reported`], i.e. there is something a
    /// periodic reporter has not written out yet.
    #[must_use]
    pub const fn has_unreported(&self) -> bool {
        self.snapshots > self.reported_snapshots
    }

    /// Remember that the log as it stands has been written out.
    pub const fn mark_reported(&mut self) {
        self.reported_snapshots = self.snapshots;
    }

    /// Record a server command the cgame had no handler for.
    pub fn note_unhandled_server_command(&mut self, head: &str) {
        let head: String = head
            .chars()
            .take(MAX_COMMAND_HEAD_CHARS)
            .map(|c| if c.is_control() { '?' } else { c })
            .collect();
        if !head.is_empty() {
            bump(&mut self.unhandled_server_commands, head);
        }
    }

    /// `true` when nothing was dropped. Commands in `handled_elsewhere` (consumed by a layer
    /// above the cgame) do not count; prediction accuracy is not part of this.
    #[must_use]
    pub fn is_clean(&self, handled_elsewhere: &[&str]) -> bool {
        self.unmapped_events.is_empty()
            && self.unmapped_weapons.is_empty()
            && self.unmapped_entity_types.is_empty()
            && self.unmapped_means_of_death.is_empty()
            && self
                .unhandled_server_commands
                .keys()
                .all(|head| handled_elsewhere.contains(&head.as_str()))
    }

    /// Plain-text report. `running` is the current level's prediction accuracy, added to the
    /// finished levels'; commands in `handled_elsewhere` are left out.
    #[must_use]
    pub fn render(&self, running: PredictionMissStats, handled_elsewhere: &[&str]) -> String {
        let caps = self.game.capabilities();
        let mut out = String::new();
        let _ = writeln!(
            out,
            "ETGold compat report: {} (profile {}), gamename \"{}\", fs_game \"{}\", \
             mod_version \"{}\", map \"{}\"",
            caps.display_name,
            caps.canonical_name,
            self.gamename,
            self.fs_game,
            self.mod_version.as_deref().unwrap_or(""),
            self.map,
        );
        if let Some(releases) = self.dialect().layout_label() {
            let _ = writeln!(out, "wire numbering: {} {}", caps.display_name, releases);
        }
        let _ = writeln!(out, "snapshots observed: {}", self.snapshots);
        render_counts(
            &mut out,
            "unmapped events (wire entity_event_t)",
            &self.unmapped_events,
        );
        render_counts(
            &mut out,
            "unmapped weapons (wire weapon_t)",
            &self.unmapped_weapons,
        );
        render_counts(
            &mut out,
            "unmapped entity types (wire entityType_t)",
            &self.unmapped_entity_types,
        );
        render_counts(
            &mut out,
            "unmapped means of death (wire meansOfDeath_t)",
            &self.unmapped_means_of_death,
        );
        let commands: BTreeMap<&str, u32> = self
            .unhandled_server_commands
            .iter()
            .filter(|(head, _)| !handled_elsewhere.contains(&head.as_str()))
            .map(|(head, count)| (head.as_str(), *count))
            .collect();
        render_counts(&mut out, "server commands with no handler", &commands);
        let mut prediction = self.prediction;
        prediction.absorb(running);
        let _ = writeln!(
            out,
            "prediction: {} checks, {} misses ({:.2}%), {} snaps, largest miss {:.1} units",
            prediction.checks,
            prediction.misses,
            prediction.miss_percent(),
            prediction.snaps,
            prediction.max_miss_units,
        );
        out
    }
}

#[cfg(test)]
mod tests {
    use etgold_net::{EntityState, PlayerState};

    use super::*;

    fn snapshot(entities: Vec<EntityState>, weapon: i32) -> Snapshot {
        Snapshot {
            valid: true,
            player_state: PlayerState {
                weapon,
                ..PlayerState::default()
            },
            entities,
            ..Snapshot::default()
        }
    }

    fn entity(number: i32, e_type: i32) -> EntityState {
        EntityState {
            number,
            e_type,
            ..EntityState::default()
        }
    }

    #[test]
    fn legacy_events_keep_the_strict_legacy_table() {
        assert_eq!(
            decode_wire_event(1, GameProfile::Legacy),
            EntityEvent::Footstep
        );
        assert_eq!(
            decode_wire_event(150 | 0x100, GameProfile::Legacy),
            EntityEvent::Unknown(150)
        );
        // 2.81+ strict table rejects removed bullet-hit events; pre-2.81 accepts them.
        assert_eq!(
            decode_wire_event(56, GameProfile::Legacy),
            EntityEvent::Unknown(56)
        );
        let pre281 = GameDialect::for_version(GameProfile::Legacy, Some("v2.80.2"));
        assert_eq!(pre281.layout, WireLayout::LegacyPre281);
        assert_eq!(decode_wire_event(56, pre281), EntityEvent::BulletHitFlesh);
        assert_eq!(decode_wire_event(57, pre281), EntityEvent::BulletHitWall);
        assert_eq!(
            decode_wire_event(116, pre281),
            EntityEvent::Mg42BulletHitFlesh
        );
        assert_eq!(
            decode_wire_event(117, pre281),
            EntityEvent::Mg42BulletHitWall
        );
    }

    #[test]
    fn mod_events_decode_through_the_mod_table() {
        // Vanilla `EV_JUMP = 24` exists on every `etmain`-derived server.
        assert_eq!(
            decode_wire_event(24, GameProfile::Etmain),
            EntityEvent::Jump
        );
        // Past vanilla `EV_MAX_EVENTS` there is nothing: the wire number is reported.
        assert_eq!(
            decode_wire_event(200, GameProfile::Etpro),
            EntityEvent::Unknown(200)
        );
    }

    #[test]
    fn weapons_without_an_internal_slot_are_unmapped() {
        // Vanilla `WP_LOCKPICK = 36` was removed by ET:Legacy.
        assert_eq!(
            classify_wire_weapon(36, GameProfile::Etmain),
            WireWeapon::Unmapped
        );
        assert_eq!(
            classify_wire_weapon(3, GameProfile::Etmain),
            WireWeapon::Known(WeaponId::Mp40)
        );
        // Jaymod 2.2.0 extensions (50..=56) each land in a mod slot.
        for wire in [50, 52, 53, 54, 55, 56] {
            assert!(
                matches!(
                    classify_wire_weapon(wire, GameProfile::Jaymod),
                    WireWeapon::ModSlot(_)
                ),
                "jaymod weapon {wire}"
            );
        }
        assert_eq!(
            classify_wire_weapon(99, GameProfile::Legacy),
            WireWeapon::Unmapped
        );
    }

    #[test]
    fn a_mods_own_entity_types_never_take_a_legacy_name() {
        assert_eq!(
            wire_entity_type_name(61, GameProfile::Legacy),
            Some("ET_AIRSTRIKE_PLANE")
        );
        // ETJump's `ET_EVENTS` is above 61, so 61 is one of its own types.
        assert_eq!(wire_entity_type_name(61, GameProfile::Etjump), None);
        assert_eq!(
            wire_entity_type_name(1, GameProfile::Etjump),
            Some("ET_PLAYER")
        );
    }

    #[test]
    fn log_counts_each_drop_and_ignores_what_maps() {
        let game = GameProfile::Etmain;
        let base = game.et_events_base();
        let mut log = CompatLog::default();
        log.begin_level(game, "etmain", "", None, "oasis");

        let mut player = entity(8, ET_PLAYER);
        player.weapon = 36; // vanilla WP_LOCKPICK: no internal weapon
        let unknown_type = entity(9, 55);
        let temp_event = entity(10, base + 200);
        let first = snapshot(vec![player, unknown_type, temp_event], 3);
        log.observe_snapshot(&first, game);
        // The same temp entity on the next snapshot is the same event, not a new one.
        log.observe_snapshot(&first, game);

        assert_eq!(log.snapshots, 2);
        assert!(log.has_unreported());
        log.mark_reported();
        assert!(!log.has_unreported());
        assert_eq!(log.unmapped_events, BTreeMap::from([(200, 1)]));
        assert_eq!(log.unmapped_weapons, BTreeMap::from([(36, 2)]));
        assert_eq!(log.unmapped_entity_types, BTreeMap::from([(55, 2)]));
        assert!(log.unmapped_means_of_death.is_empty());
        assert!(!log.is_clean(&[]));

        log.note_unhandled_server_command("ws");
        log.note_unhandled_server_command("zz_mod_command");
        let report = log.render(PredictionMissStats::default(), &["ws"]);
        assert!(report.contains("zz_mod_command x1"), "{report}");
        assert!(!report.contains("ws x1"), "{report}");
        assert!(report.contains("profile etmain"), "{report}");
    }

    #[test]
    fn a_new_game_module_starts_a_fresh_log() {
        let mut log = CompatLog::default();
        log.begin_level(GameProfile::Etmain, "etmain", "", None, "oasis");
        log.note_unhandled_server_command("foo");
        log.begin_level(GameProfile::Etmain, "etmain", "", None, "goldrush");
        assert_eq!(log.unhandled_server_commands.len(), 1);
        log.begin_level(
            GameProfile::Jaymod,
            "jaymod",
            "jaymod",
            Some("2.2.0"),
            "oasis",
        );
        assert!(log.unhandled_server_commands.is_empty());
        assert!(log.is_clean(&[]));
    }

    #[test]
    fn an_older_mod_release_is_read_through_its_own_numbering() {
        // ETJump 2.0.5 has `ET_EVENTS = 63`, so type 64 is a footstep temp entity; 3.5.0 has
        // `ET_COMMANDMAP_MARKER` at 64 and `ET_EVENTS = 70`.
        let old = GameDialect::for_version(GameProfile::Etjump, Some("2.0.5"));
        assert_eq!(old.layout, WireLayout::Etjump203);
        assert_eq!(old.et_events_base(), 63);
        assert_eq!(wire_entity_type_name(62, old), Some("ET_WOLF_OBJECTIVE"));
        assert_eq!(
            wire_entity_type_name(65, GameProfile::Etjump),
            Some("ET_WOLF_OBJECTIVE")
        );

        let mut log = CompatLog::default();
        log.begin_level(old, "etjump", "etjump", Some("2.0.5"), "oasis");
        log.observe_snapshot(&snapshot(vec![entity(10, 64)], 1), old);
        assert!(log.unmapped_entity_types.is_empty());
        assert!(log.unmapped_events.is_empty());
        let report = log.render(PredictionMissStats::default(), &[]);
        assert!(
            report.contains("wire numbering: ETJump 2.0.3 .. 2.0.5"),
            "{report}"
        );

        // The same mod at a version with other numbering starts a fresh log.
        log.note_unhandled_server_command("foo");
        log.begin_level(
            GameDialect::for_version(GameProfile::Etjump, Some("3.7.1")),
            "etjump",
            "etjump",
            Some("3.7.1"),
            "oasis",
        );
        assert!(log.unhandled_server_commands.is_empty());
        assert_eq!(log.layout, WireLayout::Reference);
        let report = log.render(PredictionMissStats::default(), &[]);
        assert!(
            report.contains("wire numbering: ETJump 3.5.0 and later"),
            "{report}"
        );
    }

    #[test]
    fn untrusted_keys_are_bounded() {
        let mut log = CompatLog::default();
        for i in 0..(MAX_DISTINCT * 2) {
            log.note_unhandled_server_command(&format!("cmd{i}"));
        }
        assert_eq!(log.unhandled_server_commands.len(), MAX_DISTINCT);
        log.note_unhandled_server_command(&"x".repeat(500));
        assert!(
            log.unhandled_server_commands
                .keys()
                .all(|k| k.chars().count() <= MAX_COMMAND_HEAD_CHARS)
        );
    }

    #[test]
    fn prediction_stats_separate_misses_from_snaps() {
        let mut stats = PredictionMissStats::default();
        stats.record(0.0, false, false);
        stats.record(4.0, true, false);
        stats.record(900.0, true, true);
        assert_eq!((stats.checks, stats.misses, stats.snaps), (3, 1, 1));
        assert!((stats.max_miss_units - 4.0).abs() < f32::EPSILON);
        let mut total = PredictionMissStats::default();
        total.absorb(stats);
        total.absorb(stats);
        assert_eq!(total.checks, 6);
        assert!((total.miss_percent() - 100.0 / 3.0).abs() < 1e-9);
    }
}
