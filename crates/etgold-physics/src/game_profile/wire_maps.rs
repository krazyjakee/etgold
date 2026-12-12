//! Wire-to-internal enum translation methods for [`GameProfile`].

use super::event_tables::{JAYMOD_EVENT_TO_INTERNAL, NQ_EVENT_TO_INTERNAL};
use super::{
    ET_UNMAPPED, GameProfile, MOD_MOD_BAR, MOD_MOD_CENSORED, MOD_MOD_FEAR, MOD_MOD_GOOMBA,
    MOD_MOD_JOHNSON, MOD_MOD_JOHNSON_SCOPE, MOD_MOD_POISON, MOD_MOD_PORTAL_GUN, MOD_MOD_PPSH,
    MOD_MOD_SHOTGUN, MOD_MOD_STG44, MOD_MOD_THROWING_KNIFE, MOD_MOD_TRIPMINE, MOD_MOD_VENOM,
    WP_JAY_ADRENALINE_SHARE, WP_JAY_LANDMINE_BBETTY, WP_JAY_LANDMINE_PGAS, WP_JAY_MOLOTOV,
    WP_JAY_POISON_GAS, WP_MOD_ARTILLERY, WP_MOD_POISON_SYRINGE, WP_MOD_PORTAL_GUN, WP_MOD_PPSH,
    WP_MOD_SHOTGUN, WP_MOD_THROWING_KNIFE, WP_MOD_TRIPMINE, WP_NQ_BAR, WP_NQ_BAR_SET,
    WP_NQ_JOHNSON, WP_NQ_JOHNSON_SCOPE, WP_NQ_STG44, WP_NQ_VENOM,
};

/// Vanilla `WP_TRIPMINE`, removed by ET:Legacy (re-enabled by silEnT / N!tmod).
const ETMAIN_WP_TRIPMINE: i32 = 29;
/// Vanilla `WP_LOCKPICK`, removed by ET:Legacy.
const ETMAIN_WP_LOCKPICK: i32 = 36;
/// Vanilla `WP_NUM_WEAPONS`.
const ETMAIN_WP_NUM_WEAPONS: i32 = 50;
/// First ET:Legacy-only weapon (`WP_KNIFE_KABAR`).
const LEGACY_FIRST_NEW_WEAPON: i32 = 48;
/// ET:Legacy `WP_NUM_WEAPONS`.
const LEGACY_WP_NUM_WEAPONS: i32 = 56;
/// Vanilla `EV_JUMP`: the first event ET:Legacy renumbered (it dropped `EV_JUMP`).
const ETMAIN_EV_JUMP: i32 = 24;
/// Vanilla `EV_VENOM`, also dropped by ET:Legacy.
const ETMAIN_EV_VENOM: i32 = 62;
/// Vanilla `EV_MAX_EVENTS` (`EV_MEDIC_CALL = 129` is the last vanilla event).
pub(super) const ETMAIN_EV_MAX_EVENTS: i32 = 130;
/// ET:Legacy `EV_MEDIC_CALL`, its last event shared with vanilla.
const LEGACY_EV_MEDIC_CALL: i32 = 127;
/// ETJump `EV_GENERAL_CLIENT_SOUND_VOLUME`, inserted right after `EV_GENERAL_SOUND_VOLUME` (52).
const ETJUMP_EV_GENERAL_CLIENT_SOUND_VOLUME: i32 = 53;
/// ETJump `EV_VENOM` (shifted +1 from vanilla 62).
const ETJUMP_EV_VENOM: i32 = 63;
/// ETJump `EV_MEDIC_CALL` (shifted +1 from vanilla 129).
const ETJUMP_EV_MEDIC_CALL: i32 = 130;

impl GameProfile {
    /// Wire `ET_EVENTS` base for temp entities (`eType = ET_EVENTS + entity_event_t`).
    ///
    /// - No Quarter 1.2.7 / 1.2.9 (dropped `ET_EF_SPOTLIGHT`, `ET_WAYPOINT`, `ET_BOTGOAL_INDICATOR`,
    ///   `ET_AAGUN` and added `ET_MISSILECAM`): `58`
    /// - Vanilla `etmain` / `etpro` / `silent` / `nitmod`: `61`
    /// - ET:Legacy (`ET_AIRSTRIKE_PLANE` at `61`): `62`
    /// - Jaymod (`ET_BULLET_VOLUME` 61, `ET_ALIGNED_HIT_VOLUME` 62, `ET_ORIENTED_HIT_VOLUME` 63): `64`
    /// - ETJump (portals, tokens, velocity push/teleport/fakebrush/static_client): `70`
    ///
    /// These are each mod's reference release; [`crate::GameDialect::et_events_base`] has the
    /// other releases (ETJump before 3.5.0, No Quarter 1.3).
    #[inline]
    #[must_use]
    pub const fn et_events_base(self) -> i32 {
        match self {
            Self::Legacy => 62,
            Self::NoQuarter => 58,
            Self::Jaymod => 64,
            Self::Etjump => 70,
            Self::Etmain | Self::Etpro | Self::Silent | Self::Nitmod => 61,
        }
    }

    /// Converts a non-temp-entity wire `entityType_t` (`< et_events_base()`) into ETGold's
    /// internal (ET:Legacy) `entityType_t` numbering. Types with no internal equivalent become
    /// [`ET_UNMAPPED`], never the internal type that happens to share their wire number.
    ///
    /// Checked against the mods' own headers (`tests/fixtures/noquarter_1.2.9_r4387.txt`,
    /// `tests/fixtures/etjump_3.7.1.txt` in `etgold-cgame`).
    #[inline]
    #[must_use]
    pub const fn entity_type_from_wire(self, wire: i32) -> i32 {
        match self {
            Self::Legacy => wire,
            // No Quarter 1.2.7 / 1.2.9 dropped `ET_EF_SPOTLIGHT` (15), `ET_WAYPOINT` (36),
            // `ET_BOTGOAL_INDICATOR` (40), and `ET_AAGUN` (50).
            Self::NoQuarter => match wire {
                0..=14 => wire,
                15..=34 => wire + 1,
                35..=37 => wire + 2,
                38..=46 => wire + 3,
                // `ET_SNIPER_HINT` (53) / `ET_LANDMINESPOT_HINT` (54) would land on ET:Legacy's
                // `ET_EBS_FIRETEAM` / `ET_EBS_SHOUTCAST`; `ET_MISSILECAM` (57) is NQ's own.
                53 | 54 | 57 => ET_UNMAPPED,
                47..=56 => wire + 4,
                _ => wire,
            },
            // ETJump 3.5.0 .. 3.7.1 put its own types between the vanilla block and
            // `ET_EVENTS = 70`: `ET_PORTAL_BLUE` / `_RED` (55, 56), `ET_TOKEN_*` (57..59), the
            // four bot hints (60..63), then `ET_COMMANDMAP_MARKER` (64), `ET_WOLF_OBJECTIVE`
            // (65) and `ET_VELOCITY_PUSH_TRIGGER` .. `ET_STATIC_CLIENT` (66..69). Left as they
            // are, 57..61 read as other internal types and 62..69 as temp-entity events.
            Self::Etjump => match wire {
                64 => 59,
                65 => 60,
                55..=69 => ET_UNMAPPED,
                _ => wire,
            },
            // Jaymod adds `ET_BULLET_VOLUME` (61), `ET_ALIGNED_HIT_VOLUME` (62), and
            // `ET_ORIENTED_HIT_VOLUME` (63) before `ET_EVENTS` (64).
            Self::Jaymod => match wire {
                57 | 58 | 61..=63 => ET_UNMAPPED,
                _ => wire,
            },
            // Vanilla `ET_SNIPER_HINT` (57) / `ET_LANDMINESPOT_HINT` (58): ET:Legacy reused
            // both numbers for `ET_EBS_FIRETEAM` / `ET_EBS_SHOUTCAST`.
            Self::Etmain | Self::Etpro | Self::Silent | Self::Nitmod => match wire {
                57 | 58 => ET_UNMAPPED,
                _ => wire,
            },
        }
    }

    /// Converts a wire `ps.server_cursor_hint` (`hintType_t`) into ETGold's internal
    /// (ET:Legacy) numbering.
    #[must_use]
    pub const fn cursor_hint_from_wire(self, wire: i32) -> i32 {
        match self {
            Self::Legacy => wire,
            Self::Etmain
            | Self::Etpro
            | Self::Jaymod
            | Self::Silent
            | Self::Nitmod
            | Self::Etjump => {
                // Vanilla W:ET 2.60b / `etmain` places `HINT_BAD_USER` at `48`, whereas ET:Legacy
                // inserted `HINT_RESTRICTED` at `48` and shifted `HINT_BAD_USER` to `49`.
                if wire == 48 { 49 } else { wire }
            }
            Self::NoQuarter => match wire {
                0..=13 => wire,
                // NQ dropped `HINT_TREASURE` (14) and shifted `HINT_KNIFE`..`HINT_WATER` down 1.
                14..=17 => wire + 1,
                18 => 25, // HINT_WEAPON
                19 => 26, // HINT_AMMO
                20 => 28, // HINT_POWERUP
                21 => 29, // HINT_INVENTORY -> HINT_HOLDABLE
                // NQ compacted `HINT_BUILD` (29)..`HINT_SATCHELCHARGE` (37) -> internal 38..46.
                29..=37 => wire + 9,
                38 | 39 => 25, // HINT_PISTOL / HINT_LUGER -> HINT_WEAPON
                40 => 40,      // HINT_REVIVE_ACTIVATE -> HINT_REVIVE
                41 => 49,      // HINT_BAD_USER
                _ => wire,
            },
        }
    }

    /// The internal (ET:Legacy + extended mod slots `56..64`) weapon for a weapon number sent by
    /// this server, or `None` when it has no internal equivalent (e.g. vanilla `WP_LOCKPICK`).
    /// Numbers outside the server's `weapon_t` are returned unchanged.
    #[must_use]
    pub const fn internal_weapon(self, wire: i32) -> Option<i32> {
        match self {
            Self::Legacy => Some(wire),
            Self::Etmain | Self::Etpro => match wire {
                ETMAIN_WP_TRIPMINE | ETMAIN_WP_LOCKPICK => None,
                // WP_SMOKE_BOMB (30) .. WP_MORTAR (35): one slot down.
                30..=35 => Some(wire - 1),
                // WP_AKIMBO_COLT (37) .. WP_MOBILE_MG42_SET (49): two slots down.
                37..ETMAIN_WP_NUM_WEAPONS => Some(wire - 2),
                ETMAIN_WP_NUM_WEAPONS..64 => None,
                _ => Some(wire),
            },
            Self::Jaymod => match wire {
                ETMAIN_WP_TRIPMINE | ETMAIN_WP_LOCKPICK => None,
                30..=35 => Some(wire - 1),
                37..ETMAIN_WP_NUM_WEAPONS => Some(wire - 2),
                // Jaymod 2.2.0 extensions beyond vanilla WP_NUM_WEAPONS (50) (`bg_public.h`):
                50 => Some(WP_MOD_POISON_SYRINGE),
                51 => Some(WP_JAY_ADRENALINE_SHARE),
                52 => Some(WP_MOD_SHOTGUN),
                53 => Some(WP_JAY_POISON_GAS),
                54 => Some(WP_JAY_LANDMINE_BBETTY),
                55 => Some(WP_JAY_LANDMINE_PGAS),
                56 => Some(WP_JAY_MOLOTOV),
                57..64 => None,
                _ => Some(wire),
            },
            Self::Silent => match wire {
                ETMAIN_WP_TRIPMINE => Some(WP_MOD_TRIPMINE),
                ETMAIN_WP_LOCKPICK => None,
                30..=35 => Some(wire - 1),
                37..ETMAIN_WP_NUM_WEAPONS => Some(wire - 2),
                // silEnT extensions beyond vanilla WP_NUM_WEAPONS (50):
                50 => Some(WP_MOD_PPSH),
                51 => Some(WP_MOD_POISON_SYRINGE),
                52 => Some(WP_MOD_THROWING_KNIFE),
                53..64 => None,
                _ => Some(wire),
            },
            Self::Nitmod => match wire {
                ETMAIN_WP_TRIPMINE => Some(WP_MOD_TRIPMINE),
                ETMAIN_WP_LOCKPICK => None,
                30..=35 => Some(wire - 1),
                37..ETMAIN_WP_NUM_WEAPONS => Some(wire - 2),
                // N!tmod extensions beyond vanilla WP_NUM_WEAPONS (50):
                50 => Some(WP_MOD_POISON_SYRINGE),
                51 => Some(WP_MOD_THROWING_KNIFE),
                52 => Some(WP_MOD_ARTILLERY),
                53..64 => None,
                _ => Some(wire),
            },
            Self::Etjump => match wire {
                ETMAIN_WP_TRIPMINE | ETMAIN_WP_LOCKPICK => None,
                30..=35 => Some(wire - 1),
                // WP_AKIMBO_COLT (37), WP_AKIMBO_LUGER (38).
                37 | 38 => Some(wire - 2),
                // ETJump inserted WP_PORTAL_GUN at 39, shifting WP_GPG40 (40)..WP_MOBILE_MG42_SET (50).
                39 => Some(WP_MOD_PORTAL_GUN),
                40..=50 => Some(wire - 3),
                51..64 => None,
                _ => Some(wire),
            },
            Self::NoQuarter => match wire {
                // 0..=16 match ET:Legacy; NQ dropped WP_MAPMORTAR (17), WP_TRIPMINE, WP_LOCKPICK.
                0..=16 => Some(wire),
                // VERYBIGEXPLOSION (17)..WP_MOBILE_MG42_SET (46) -> internal 18..=47.
                17..=46 => Some(wire + 1),
                47 => Some(WP_MOD_SHOTGUN),
                48 => Some(48), // WP_KNIFE_KABAR
                49 => Some(49), // WP_MOBILE_BROWNING
                50 => Some(50), // WP_MOBILE_BROWNING_SET
                51 => Some(WP_NQ_BAR),
                52 => Some(WP_NQ_BAR_SET),
                53 => Some(WP_NQ_STG44),
                54 => Some(WP_NQ_JOHNSON),
                55 => Some(53), // WP_BAZOOKA
                56 => Some(54), // WP_MP34
                57 => Some(51), // WP_MORTAR2
                58 => Some(52), // WP_MORTAR2_SET
                59 => Some(WP_NQ_VENOM),
                60 => Some(WP_MOD_POISON_SYRINGE),
                61 => None, // WP_FOOTKICK (non-equippable melee kick ID)
                62 => Some(WP_NQ_JOHNSON_SCOPE),
                63 => None,
                _ => Some(wire),
            },
        }
    }

    /// The weapon number this server uses for an internal weapon, or `None` for weapons this
    /// server does not define (e.g. ET:Legacy-only `WP_KNIFE_KABAR` .. `WP_AIRSTRIKE` on `etmain`
    /// or another mod's custom weapons).
    #[must_use]
    pub const fn wire_weapon(self, weapon: i32) -> Option<i32> {
        match self {
            Self::Legacy => {
                if weapon >= LEGACY_WP_NUM_WEAPONS {
                    None
                } else {
                    Some(weapon)
                }
            }
            Self::Etmain | Self::Etpro => match weapon {
                29..=34 => Some(weapon + 1),
                35..LEGACY_FIRST_NEW_WEAPON => Some(weapon + 2),
                LEGACY_FIRST_NEW_WEAPON..64 => None,
                _ => Some(weapon),
            },
            Self::Jaymod => match weapon {
                29..=34 => Some(weapon + 1),
                35..LEGACY_FIRST_NEW_WEAPON => Some(weapon + 2),
                WP_MOD_SHOTGUN => Some(52),
                WP_MOD_POISON_SYRINGE => Some(50),
                WP_JAY_ADRENALINE_SHARE => Some(51),
                WP_JAY_POISON_GAS => Some(53),
                WP_JAY_LANDMINE_BBETTY => Some(54),
                WP_JAY_LANDMINE_PGAS => Some(55),
                WP_JAY_MOLOTOV => Some(56),
                LEGACY_FIRST_NEW_WEAPON..64 => None,
                _ => Some(weapon),
            },
            Self::Silent => match weapon {
                29..=34 => Some(weapon + 1),
                35..LEGACY_FIRST_NEW_WEAPON => Some(weapon + 2),
                WP_MOD_TRIPMINE => Some(ETMAIN_WP_TRIPMINE),
                WP_MOD_PPSH => Some(50),
                WP_MOD_POISON_SYRINGE => Some(51),
                WP_MOD_THROWING_KNIFE => Some(52),
                LEGACY_FIRST_NEW_WEAPON..64 => None,
                _ => Some(weapon),
            },
            Self::Nitmod => match weapon {
                29..=34 => Some(weapon + 1),
                35..LEGACY_FIRST_NEW_WEAPON => Some(weapon + 2),
                WP_MOD_TRIPMINE => Some(ETMAIN_WP_TRIPMINE),
                WP_MOD_POISON_SYRINGE => Some(50),
                WP_MOD_THROWING_KNIFE => Some(51),
                WP_MOD_ARTILLERY => Some(52),
                LEGACY_FIRST_NEW_WEAPON..64 => None,
                _ => Some(weapon),
            },
            Self::Etjump => match weapon {
                29..=34 => Some(weapon + 1),
                35 | 36 => Some(weapon + 2),
                37..LEGACY_FIRST_NEW_WEAPON => Some(weapon + 3),
                WP_MOD_PORTAL_GUN => Some(39),
                LEGACY_FIRST_NEW_WEAPON..64 => None,
                _ => Some(weapon),
            },
            Self::NoQuarter => match weapon {
                0..=16 => Some(weapon),
                17 => None, // WP_MAPMORTAR dropped by No Quarter
                18..=47 => Some(weapon - 1),
                48 => Some(48), // WP_KNIFE_KABAR
                49 => Some(49), // WP_MOBILE_BROWNING
                50 => Some(50), // WP_MOBILE_BROWNING_SET
                51 => Some(57), // WP_MORTAR2
                52 => Some(58), // WP_MORTAR2_SET
                53 => Some(55), // WP_BAZOOKA
                54 => Some(56), // WP_MP34
                55 => None,     // WP_AIRSTRIKE (ET:Legacy-only)
                WP_MOD_SHOTGUN => Some(47),
                WP_MOD_POISON_SYRINGE => Some(60),
                WP_NQ_BAR => Some(51),
                WP_NQ_BAR_SET => Some(52),
                WP_NQ_STG44 => Some(53),
                WP_NQ_VENOM => Some(59),
                WP_NQ_JOHNSON => Some(54),
                WP_NQ_JOHNSON_SCOPE => Some(62),
                _ => Some(weapon),
            },
        }
    }

    /// [`Self::internal_weapon`], with weapons that have no internal equivalent as `WP_NONE`.
    /// Use for playerstate / entity state `weapon` fields.
    #[must_use]
    pub const fn weapon_from_wire(self, wire: i32) -> i32 {
        match self.internal_weapon(wire) {
            Some(weapon) => weapon,
            None => 0,
        }
    }

    /// [`Self::wire_weapon`], with weapons the server does not have as `WP_NONE`. Use for
    /// `usercmd_t.weapon` and weapon numbers in client commands.
    #[must_use]
    pub const fn weapon_to_wire(self, weapon: i32) -> i32 {
        match self.wire_weapon(weapon) {
            Some(wire) => wire,
            None => 0,
        }
    }

    /// The internal `entity_event_t` number for an event number sent by this server (toggle
    /// bits already stripped), or `None` past the server's `EV_MAX_EVENTS`.
    ///
    /// Vanilla numbers `EV_JUMP` at 24 and `EV_VENOM` at 62, both dropped by ET:Legacy, which
    /// kept every other vanilla slot (commenting out the unused ones). So vanilla 25 .. 61 are
    /// ET:Legacy 24 .. 60, vanilla 63 .. `EV_MEDIC_CALL` (129) are ET:Legacy 61 .. 127, and the
    /// two dropped events get the internal-only [`crate::EV_JUMP`] / [`crate::EV_VENOM`].
    #[must_use]
    pub const fn event_from_wire(self, wire: i32) -> Option<i32> {
        match self {
            Self::Legacy => Some(wire),
            Self::Etmain | Self::Etpro | Self::Silent | Self::Nitmod => match wire {
                0..ETMAIN_EV_JUMP => Some(wire),
                ETMAIN_EV_JUMP => Some(crate::EV_JUMP),
                25..ETMAIN_EV_VENOM => Some(wire - 1),
                ETMAIN_EV_VENOM => Some(crate::EV_VENOM),
                63..ETMAIN_EV_MAX_EVENTS => Some(wire - 2),
                _ => None,
            },
            Self::Jaymod => {
                if wire < 0 || wire as usize >= JAYMOD_EVENT_TO_INTERNAL.len() {
                    return None;
                }
                Some(JAYMOD_EVENT_TO_INTERNAL[wire as usize] as i32)
            }
            Self::Etjump => match wire {
                0..ETMAIN_EV_JUMP => Some(wire),
                ETMAIN_EV_JUMP => Some(crate::EV_JUMP),
                25..ETJUMP_EV_GENERAL_CLIENT_SOUND_VOLUME => Some(wire - 1),
                // ETJump `EV_GENERAL_CLIENT_SOUND_VOLUME` (53) -> `EV_GENERAL_SOUND_VOLUME` (51).
                ETJUMP_EV_GENERAL_CLIENT_SOUND_VOLUME => Some(51),
                54..ETJUMP_EV_VENOM => Some(wire - 2),
                ETJUMP_EV_VENOM => Some(crate::EV_VENOM),
                64..=ETJUMP_EV_MEDIC_CALL => Some(wire - 3),
                // ETJump 2.4.0+ custom events past `EV_MEDIC_CALL` (130):
                // 131: EV_PORTAL_TELEPORT, 132: EV_LOAD_TELEPORT -> EV_PLAYER_TELEPORT_IN (47)
                131 | 132 => Some(47),
                // 133: EV_UPHILLSTEP, 135: EV_CUSHIONFALLSTEP -> EV_FOOTSTEP (1)
                133 | 135 => Some(1),
                // 134: EV_PORTAL_TRAIL -> EV_NONE (0)
                134 => Some(0),
                _ => None,
            },
            Self::NoQuarter => {
                if wire < 0 || wire as usize >= NQ_EVENT_TO_INTERNAL.len() {
                    return None;
                }
                let mapped = NQ_EVENT_TO_INTERNAL[wire as usize];
                if mapped < 0 {
                    None
                } else {
                    Some(mapped as i32)
                }
            }
        }
    }

    /// The event number this server uses for an internal `entity_event_t` number, or `None`
    /// for events it does not have (ET:Legacy's `EV_SHOVE_SOUND` .. on `etmain`-derived mods).
    #[must_use]
    pub const fn event_to_wire(self, event: i32) -> Option<i32> {
        match self {
            Self::Legacy => Some(event),
            Self::Etmain | Self::Etpro | Self::Silent | Self::Nitmod => match event {
                0..ETMAIN_EV_JUMP => Some(event),
                crate::EV_JUMP => Some(ETMAIN_EV_JUMP),
                crate::EV_VENOM => Some(ETMAIN_EV_VENOM),
                24..=60 => Some(event + 1),
                61..=LEGACY_EV_MEDIC_CALL => Some(event + 2),
                _ => None,
            },
            Self::Jaymod => {
                // `EV_FIRE_WEAPON` (39) has Jaymod-only fallback aliases (`EV_THROW_KNIFE = 15`,
                // `EV_THROW_MOLOTOV = 16`) earlier in `JAYMOD_EVENT_TO_INTERNAL`, so return its
                // canonical Jaymod wire slot directly.
                if event == 39 {
                    return Some(110);
                }
                let mut i = 0;
                while i < JAYMOD_EVENT_TO_INTERNAL.len() {
                    if JAYMOD_EVENT_TO_INTERNAL[i] as i32 == event {
                        return Some(i as i32);
                    }
                    i += 1;
                }
                None
            }
            Self::Etjump => match event {
                0..ETMAIN_EV_JUMP => Some(event),
                crate::EV_JUMP => Some(ETMAIN_EV_JUMP),
                crate::EV_VENOM => Some(ETJUMP_EV_VENOM),
                24..=51 => Some(event + 1),
                52..=60 => Some(event + 2),
                61..=LEGACY_EV_MEDIC_CALL => Some(event + 3),
                _ => None,
            },
            Self::NoQuarter => {
                let mut i = 0;
                while i < NQ_EVENT_TO_INTERNAL.len() {
                    if NQ_EVENT_TO_INTERNAL[i] as i32 == event {
                        return Some(i as i32);
                    }
                    i += 1;
                }
                None
            }
        }
    }

    /// The internal (ET:Legacy + extended mod `meansOfDeath_t`) value of a means of death sent
    /// by this server (`EV_OBITUARY`'s `eventParm`), or `None` for dropped/unknown MODs.
    #[must_use]
    pub const fn means_of_death_from_wire(self, wire: i32) -> Option<i32> {
        match self {
            Self::Legacy => Some(wire),
            Self::Etmain | Self::Etpro => match wire {
                0..=4 => Some(wire),
                // MOD_KNIFE (6) .. MOD_GARAND (12), after MOD_ROCKET.
                6..=12 => Some(wire - 1),
                // MOD_SILENCER (14) .. MOD_GRENADE_PINEAPPLE (20), after MOD_SNOOPERSCOPE.
                14..=20 => Some(wire - 2),
                // MOD_MAPMORTAR (22) .. MOD_KICKED (24), after MOD_CROSS.
                22..=24 => Some(wire - 3),
                // MOD_DYNAMITE (26) .. MOD_SATCHEL (46), after MOD_GRABBER.
                26..=46 => Some(wire - 4),
                // MOD_SMOKEBOMB (48) .. MOD_SWITCHTEAM (64), after MOD_TRIPMINE.
                48..=64 => Some(wire - 5),
                _ => None,
            },
            Self::Jaymod => match wire {
                0..=4 => Some(wire),
                6..=12 => Some(wire - 1),
                14..=20 => Some(wire - 2),
                22..=24 => Some(wire - 3),
                26..=46 => Some(wire - 4),
                48..=64 => Some(wire - 5),
                // Jaymod 2.2.0 extensions beyond vanilla MOD_SWITCHTEAM (64) (`bg_public.h`):
                65 => Some(MOD_MOD_GOOMBA),
                66 => Some(MOD_MOD_POISON),         // MOD_POISON_SYRINGE
                67 => Some(MOD_MOD_THROWING_KNIFE), // MOD_THROWING_KNIFE
                68 => Some(MOD_MOD_FEAR),           // MOD_FEAR
                69 => Some(33),                     // MOD_REFLECTED_FF -> MOD_SUICIDE
                70 => Some(MOD_MOD_SHOTGUN),        // MOD_M97
                71 => Some(MOD_MOD_POISON),         // MOD_POISON_GAS
                72 => Some(17),                     // MOD_MOLOTOV -> MOD_FLAMETHROWER
                73 => Some(60),                     // MOD_SHOVED -> MOD_SHOVE
                _ => None,
            },
            Self::Silent => match wire {
                0..=4 => Some(wire),
                6..=12 => Some(wire - 1),
                14..=20 => Some(wire - 2),
                22..=24 => Some(wire - 3),
                26..=46 => Some(wire - 4),
                47 => Some(MOD_MOD_TRIPMINE),
                48..=64 => Some(wire - 5),
                // silEnT extensions beyond vanilla MOD_SWITCHTEAM (64):
                65 => Some(MOD_MOD_PPSH),
                66 => Some(MOD_MOD_POISON),
                67 => Some(MOD_MOD_THROWING_KNIFE),
                68 => Some(MOD_MOD_GOOMBA),
                _ => None,
            },
            Self::Nitmod => match wire {
                0..=4 => Some(wire),
                6..=12 => Some(wire - 1),
                14..=20 => Some(wire - 2),
                22..=24 => Some(wire - 3),
                26..=46 => Some(wire - 4),
                47 => Some(MOD_MOD_TRIPMINE),
                48..=64 => Some(wire - 5),
                // N!tmod extensions beyond vanilla MOD_SWITCHTEAM (64):
                65 => Some(MOD_MOD_POISON),
                66 => Some(MOD_MOD_THROWING_KNIFE),
                67 => Some(MOD_MOD_GOOMBA),
                _ => None,
            },
            Self::Etjump => match wire {
                0..=4 => Some(wire),
                6..=12 => Some(wire - 1),
                14..=20 => Some(wire - 2),
                22..=24 => Some(wire - 3),
                26..=46 => Some(wire - 4),
                // MOD_SMOKEBOMB (48) .. MOD_SMOKEGRENADE (62).
                48..=62 => Some(wire - 5),
                // ETJump inserted MOD_PORTAL_GUN at 63, shifting MOD_SWAP_PLACES (64) & MOD_SWITCHTEAM (65).
                63 => Some(MOD_MOD_PORTAL_GUN),
                64 => Some(58), // MOD_SWAP_PLACES
                65 => Some(59), // MOD_SWITCHTEAM
                _ => None,
            },
            Self::NoQuarter => match wire {
                // NQ 0..=59 match ET:Legacy `meansOfDeath_t` 1-to-1.
                0..=59 => Some(wire),
                60 => Some(MOD_MOD_GOOMBA),
                61 => Some(MOD_MOD_POISON),
                62 => Some(MOD_MOD_FEAR),
                63 => Some(MOD_MOD_CENSORED),
                64 => Some(MOD_MOD_SHOTGUN),
                65 => Some(65), // MOD_BACKSTAB
                66 => Some(62), // MOD_MOBILE_BROWNING
                67 => Some(MOD_MOD_BAR),
                68 => Some(MOD_MOD_STG44),
                69 => Some(64), // MOD_BAZOOKA
                70 => Some(MOD_MOD_JOHNSON),
                71 => Some(66), // MOD_MP34
                72 => Some(MOD_MOD_VENOM),
                73 => Some(60), // MOD_SHOVE
                74 => Some(MOD_MOD_THROWING_KNIFE),
                75 => Some(MOD_MOD_JOHNSON_SCOPE),
                _ => None,
            },
        }
    }

    /// The internal (ET:Legacy `statIndex_t`) slot for this server's `stats[wire]`, or `None`
    /// for vanilla stats ET:Legacy dropped (`STAT_CLIENTS_READY`, `STAT_CAPTUREHOLD_*`).
    ///
    /// Vanilla: `HEALTH, KEYS, DEAD_YAW, CLIENTS_READY, MAX_HEALTH, PLAYER_CLASS,
    /// CAPTUREHOLD_RED, CAPTUREHOLD_BLUE, XP`. ET:Legacy: `HEALTH, KEYS, DEAD_YAW, MAX_HEALTH,
    /// PLAYER_CLASS, XP, PS_FLAGS, AIRLEFT, SPRINTTIME, ANTIWARP_DELAY`. No Quarter puts
    /// `STAT_XP` at `6`, `STAT_PS_FLAGS` at `10`, `STAT_SPRINTTIME` at `11`, and `STAT_AIRLEFT`
    /// at `12`.
    #[must_use]
    pub const fn stat_index_from_wire(self, wire: usize) -> Option<usize> {
        match self {
            Self::Legacy => Some(wire),
            Self::Etmain
            | Self::Etpro
            | Self::Jaymod
            | Self::Silent
            | Self::Nitmod
            | Self::Etjump => match wire {
                0..=2 => Some(wire),
                3 | 6 | 7 => None,
                4 | 5 => Some(wire - 1),
                8 => Some(5),
                // Unused by vanilla; the ET:Legacy-only slots are filled by the cgame.
                _ => None,
            },
            Self::NoQuarter => match wire {
                0..=2 => Some(wire),
                4..=6 => Some(wire - 1), // MAX_HEALTH(3), PLAYER_CLASS(4), XP(5)
                10 => Some(6),           // STAT_PS_FLAGS
                11 => Some(8),           // STAT_SPRINTTIME
                12 => Some(7),           // STAT_AIRLEFT
                _ => None,
            },
        }
    }

    /// The internal (ET:Legacy `powerup_t`) slot for this server's `powerups[wire]` (or bit
    /// `wire` of `entityState_t.powerups`), or `None` for the vanilla powerups ET:Legacy
    /// dropped (`PW_FIRE`, `PW_ELECTRIC`, `PW_BREATHER`).
    ///
    /// Vanilla `PW_NOFATIGUE = 5` .. `PW_ADRENALINE = 12` are ET:Legacy `4` .. `11`;
    /// `PW_INVULNERABLE`, `PW_BLACKOUT = 14` and `PW_MVCLIENTLIST = 15` match.
    /// No Quarter already places `PW_NOFATIGUE = 4` .. `PW_ADRENALINE = 11` in the same slots as
    /// ET:Legacy (`2`/`3` are `PW_FLAKJACKET`/`PW_HELMET`, `12`/`13` are NQ-only).
    #[must_use]
    pub const fn powerup_index_from_wire(self, wire: usize) -> Option<usize> {
        match self {
            Self::Legacy => Some(wire),
            Self::Etmain
            | Self::Etpro
            | Self::Jaymod
            | Self::Silent
            | Self::Nitmod
            | Self::Etjump => match wire {
                2..=4 => None,
                5..=12 => Some(wire - 1),
                _ => Some(wire),
            },
            Self::NoQuarter => match wire {
                0..=1 | 4..=11 | 14..=15 => Some(wire),
                _ => None,
            },
        }
    }
}
