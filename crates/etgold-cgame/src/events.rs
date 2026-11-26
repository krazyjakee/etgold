//! Wolfenstein: Enemy Territory entity event decoding (`entity_event_t`), means-of-death
//! (`MeansOfDeath`), and stateful deduplicated dispatch (`EventDispatcher`) into typed
//! [`CGameOutput`] commands for Issue #26.
//!
//! The [`EntityEvent`] and [`MeansOfDeath`] tables are generated from ET:Legacy
//! `src/game/bg_public.h` (`etlegacy/etlegacy@9a1318e`) and pinned by the golden test
//! `tests/reference_tables.rs` against a vendored dump of that header.
//!
//! ETGold's internal event numbering is ET:Legacy's, plus the vanilla W:ET 2.60b events
//! ET:Legacy no longer defines: at the slots ET:Legacy kept for them (`EV_DEATH1 = 65`, ...)
//! and, for `EV_JUMP` / `EV_VENOM` (dropped without a slot), past ET:Legacy's
//! `EV_MAX_EVENTS` ([`etgold_physics::GameProfile::event_from_wire`]).
//! [`crate::normalize_snapshot`] converts a vanilla server's events to it on ingest, so the
//! [`EventDispatcher`] the cgame runs only ever sees internal numbers.

use std::collections::{BTreeMap, HashMap};

use etgold_net::{EntityState, MAX_GENTITIES, MAX_PS_EVENTS, PlayerState, ProtocolProfile};
use etgold_physics::{GameProfile, SURF_METAL, SURF_NOIMPACT, SURF_NOMARKS};
use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::engine_api::{
    CGameAudioEvent, CGameDecalEvent, CGameHudAlert, CGameKillFeedEntry, CGameLightEvent,
    CGameOutput, CGameVfxEvent, DecalKind, HudAlertChannel, PopupIcon, ScriptSpeakerAction,
    VfxKind,
};
use crate::objectives::PlayerInfo;
use crate::view::ViewHeightEvent;
use crate::weapons::WeaponId;

/// Bitmask separating the toggle sequence bits (`0x300`) from the raw `entity_event_t` ID.
pub const EV_EVENT_BITS: i32 = 0x0000_0300;

/// Mask returning the raw `entity_event_t` value without toggle bits.
pub const EV_EVENT_MASK: i32 = !EV_EVENT_BITS;

/// `EV_MAX_EVENTS` for vanilla `etmain` 2.60b (the table ends at `EV_MEDIC_CALL = 129`).
pub const EV_MAX_EVENTS_ETMAIN: i32 = 130;

/// `EV_MAX_EVENTS` for ET:Legacy (`EV_SHOVE_SOUND` .. `EV_PLAYER_REVIVE` appended).
pub const EV_MAX_EVENTS_LEGACY: i32 = 134;

/// `ET_EVENTS` for vanilla `etmain` 2.60b (temp-entity `eType = ET_EVENTS + event`).
pub const ET_EVENTS_ETMAIN: i32 = 61;

/// `ET_EVENTS` for ET:Legacy (`ET_AIRSTRIKE_PLANE` is inserted before it).
pub const ET_EVENTS_LEGACY: i32 = 62;

/// `FOOTSTEP_TOTAL`: `EV_FOOTSTEP` / `EV_FALL_*` parm meaning "play no surface sound".
const FOOTSTEP_TOTAL: i32 = 9;

/// `ET_EVENTS` base for `profile`: temp entities carry `eType = ET_EVENTS + entity_event_t`.
#[must_use]
pub const fn et_events_base(profile: ProtocolProfile) -> i32 {
    match profile {
        ProtocolProfile::Et260b => ET_EVENTS_ETMAIN,
        ProtocolProfile::EtLegacy => ET_EVENTS_LEGACY,
    }
}

macro_rules! entity_events {
    ($($variant:ident = $raw:literal => $cname:literal,)*) => {
        /// Entity event type in ETGold's internal numbering: ET:Legacy `entity_event_t`
        /// (`bg_public.h`) plus the vanilla 2.60b events ET:Legacy dropped (see the module
        /// docs and [`EntityEvent::is_etmain_only`]).
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum EntityEvent {
            $(
                #[doc = concat!("`", $cname, " = ", stringify!($raw), "`.")]
                $variant,
            )*
            /// Unmapped or mod-specific event ID.
            Unknown(i32),
        }

        impl EntityEvent {
            /// Every reference event in `entity_event_t` order (excluding [`Self::Unknown`]).
            pub const ALL: &'static [Self] = &[$(Self::$variant,)*];

            /// Decode an internal `event` number (stripping [`EV_EVENT_BITS`]): ET:Legacy's
            /// table plus the vanilla-only events. Wire numbers of a specific server dialect
            /// go through [`Self::from_raw_for_profile`].
            #[must_use]
            pub const fn from_raw(raw: i32) -> Self {
                match raw & EV_EVENT_MASK {
                    $($raw => Self::$variant,)*
                    other => Self::Unknown(other),
                }
            }

            /// Return the internal `entity_event_t` number.
            #[must_use]
            pub const fn as_raw(self) -> i32 {
                match self {
                    $(Self::$variant => $raw,)*
                    Self::Unknown(v) => v,
                }
            }

            /// Reference C identifier (`EV_*`), or `None` for [`Self::Unknown`].
            #[must_use]
            pub const fn reference_name(self) -> Option<&'static str> {
                match self {
                    $(Self::$variant => Some($cname),)*
                    Self::Unknown(_) => None,
                }
            }
        }
    };
}

entity_events! {
    None = 0 => "EV_NONE",
    Footstep = 1 => "EV_FOOTSTEP",
    FootstepMetal = 2 => "EV_FOOTSTEP_METAL",
    FootstepWood = 3 => "EV_FOOTSTEP_WOOD",
    FootstepGrass = 4 => "EV_FOOTSTEP_GRASS",
    FootstepGravel = 5 => "EV_FOOTSTEP_GRAVEL",
    FootstepRoof = 6 => "EV_FOOTSTEP_ROOF",
    FootstepSnow = 7 => "EV_FOOTSTEP_SNOW",
    FootstepCarpet = 8 => "EV_FOOTSTEP_CARPET",
    Footsplash = 9 => "EV_FOOTSPLASH",
    Footwade = 10 => "EV_FOOTWADE",
    Swim = 11 => "EV_SWIM",
    Step4 = 12 => "EV_STEP_4",
    Step8 = 13 => "EV_STEP_8",
    Step12 = 14 => "EV_STEP_12",
    Step16 = 15 => "EV_STEP_16",
    FallShort = 16 => "EV_FALL_SHORT",
    FallMedium = 17 => "EV_FALL_MEDIUM",
    FallFar = 18 => "EV_FALL_FAR",
    FallNdie = 19 => "EV_FALL_NDIE",
    FallDmg10 = 20 => "EV_FALL_DMG_10",
    FallDmg15 = 21 => "EV_FALL_DMG_15",
    FallDmg25 = 22 => "EV_FALL_DMG_25",
    FallDmg50 = 23 => "EV_FALL_DMG_50",
    WaterTouch = 24 => "EV_WATER_TOUCH",
    WaterLeave = 25 => "EV_WATER_LEAVE",
    WaterUnder = 26 => "EV_WATER_UNDER",
    WaterClear = 27 => "EV_WATER_CLEAR",
    ItemPickup = 28 => "EV_ITEM_PICKUP",
    ItemPickupQuiet = 29 => "EV_ITEM_PICKUP_QUIET",
    GlobalItemPickup = 30 => "EV_GLOBAL_ITEM_PICKUP",
    NoAmmo = 31 => "EV_NOAMMO",
    WeaponSwitched = 32 => "EV_WEAPONSWITCHED",
    EmptyClip = 33 => "EV_EMPTYCLIP",
    FillClip = 34 => "EV_FILL_CLIP",
    Mg42Fixed = 35 => "EV_MG42_FIXED",
    WeapOverheat = 36 => "EV_WEAP_OVERHEAT",
    ChangeWeapon = 37 => "EV_CHANGE_WEAPON",
    ChangeWeapon2 = 38 => "EV_CHANGE_WEAPON_2",
    FireWeapon = 39 => "EV_FIRE_WEAPON",
    FireWeaponB = 40 => "EV_FIRE_WEAPONB",
    FireWeaponLastShot = 41 => "EV_FIRE_WEAPON_LASTSHOT",
    NoFireUnderwater = 42 => "EV_NOFIRE_UNDERWATER",
    Mg42Fire = 43 => "EV_FIRE_WEAPON_MG42",
    MountedMg42Fire = 44 => "EV_FIRE_WEAPON_MOUNTEDMG42",
    ItemRespawn = 45 => "EV_ITEM_RESPAWN",
    ItemPop = 46 => "EV_ITEM_POP",
    PlayerTeleportIn = 47 => "EV_PLAYER_TELEPORT_IN",
    PlayerTeleportOut = 48 => "EV_PLAYER_TELEPORT_OUT",
    GrenadeBounce = 49 => "EV_GRENADE_BOUNCE",
    GeneralSound = 50 => "EV_GENERAL_SOUND",
    GeneralSoundVolume = 51 => "EV_GENERAL_SOUND_VOLUME",
    GlobalSound = 52 => "EV_GLOBAL_SOUND",
    GlobalClientSound = 53 => "EV_GLOBAL_CLIENT_SOUND",
    GlobalTeamSound = 54 => "EV_GLOBAL_TEAM_SOUND",
    FxSound = 55 => "EV_FX_SOUND",
    BulletHitFlesh = 56 => "EV_BULLET_HIT_FLESH",
    BulletHitWall = 57 => "EV_BULLET_HIT_WALL",
    MissileHit = 58 => "EV_MISSILE_HIT",
    MissileMiss = 59 => "EV_MISSILE_MISS",
    Railtrail = 60 => "EV_RAILTRAIL",
    Bullet = 61 => "EV_BULLET",
    LoseHat = 62 => "EV_LOSE_HAT",
    Pain = 63 => "EV_PAIN",
    CrouchPain = 64 => "EV_CROUCH_PAIN",
    Death1 = 65 => "EV_DEATH1",
    Death2 = 66 => "EV_DEATH2",
    Death3 = 67 => "EV_DEATH3",
    Obituary = 68 => "EV_OBITUARY",
    StopStreamingSound = 69 => "EV_STOPSTREAMINGSOUND",
    PowerupQuad = 70 => "EV_POWERUP_QUAD",
    PowerupBattlesuit = 71 => "EV_POWERUP_BATTLESUIT",
    PowerupRegen = 72 => "EV_POWERUP_REGEN",
    GibPlayer = 73 => "EV_GIB_PLAYER",
    DebugLine = 74 => "EV_DEBUG_LINE",
    StopLoopingSound = 75 => "EV_STOPLOOPINGSOUND",
    Taunt = 76 => "EV_TAUNT",
    Smoke = 77 => "EV_SMOKE",
    Spark = 78 => "EV_SPARKS",
    SparksElectric = 79 => "EV_SPARKS_ELECTRIC",
    Explode = 80 => "EV_EXPLODE",
    Rubble = 81 => "EV_RUBBLE",
    Effect = 82 => "EV_EFFECT",
    MortarEfx = 83 => "EV_MORTAREFX",
    Spinup = 84 => "EV_SPINUP",
    SnowOn = 85 => "EV_SNOW_ON",
    SnowOff = 86 => "EV_SNOW_OFF",
    MissileMissSmall = 87 => "EV_MISSILE_MISS_SMALL",
    MissileMissLarge = 88 => "EV_MISSILE_MISS_LARGE",
    MortarImpact = 89 => "EV_MORTAR_IMPACT",
    MortarMiss = 90 => "EV_MORTAR_MISS",
    SpitHit = 91 => "EV_SPIT_HIT",
    SpitMiss = 92 => "EV_SPIT_MISS",
    Shard = 93 => "EV_SHARD",
    Junk = 94 => "EV_JUNK",
    Emitter = 95 => "EV_EMITTER",
    OilParticles = 96 => "EV_OILPARTICLES",
    OilSlick = 97 => "EV_OILSLICK",
    OilSlickRemove = 98 => "EV_OILSLICKREMOVE",
    Mg42Efx = 99 => "EV_MG42EFX",
    Flakgun1 = 100 => "EV_FLAKGUN1",
    Flakgun2 = 101 => "EV_FLAKGUN2",
    Flakgun3 = 102 => "EV_FLAKGUN3",
    Flakgun4 = 103 => "EV_FLAKGUN4",
    Exert1 = 104 => "EV_EXERT1",
    Exert2 = 105 => "EV_EXERT2",
    Exert3 = 106 => "EV_EXERT3",
    SnowFlurry = 107 => "EV_SNOWFLURRY",
    Concussive = 108 => "EV_CONCUSSIVE",
    Dust = 109 => "EV_DUST",
    RumbleEfx = 110 => "EV_RUMBLE_EFX",
    GunSparks = 111 => "EV_GUNSPARKS",
    FlamethrowerEffect = 112 => "EV_FLAMETHROWER_EFFECT",
    Popup = 113 => "EV_POPUP",
    PopupBook = 114 => "EV_POPUPBOOK",
    GivePage = 115 => "EV_GIVEPAGE",
    Mg42BulletHitFlesh = 116 => "EV_MG42BULLET_HIT_FLESH",
    Mg42BulletHitWall = 117 => "EV_MG42BULLET_HIT_WALL",
    Shake = 118 => "EV_SHAKE",
    DisguiseSound = 119 => "EV_DISGUISE_SOUND",
    BuildDecayedSound = 120 => "EV_BUILDDECAYED_SOUND",
    FireWeaponAaGun = 121 => "EV_FIRE_WEAPON_AAGUN",
    Debris = 122 => "EV_DEBRIS",
    AlertSpeaker = 123 => "EV_ALERT_SPEAKER",
    PopupMessage = 124 => "EV_POPUPMESSAGE",
    ArtyMessage = 125 => "EV_ARTYMESSAGE",
    AirstrikeMessage = 126 => "EV_AIRSTRIKEMESSAGE",
    MedicCall = 127 => "EV_MEDIC_CALL",
    ShoveSound = 128 => "EV_SHOVE_SOUND",
    BodyDp = 129 => "EV_BODY_DP",
    FlagIndicator = 130 => "EV_FLAG_INDICATOR",
    MissileFalling = 131 => "EV_MISSILE_FALLING",
    PlayerHit = 132 => "EV_PLAYER_HIT",
    PlayerRevive = 133 => "EV_PLAYER_REVIVE",
    Jump = 134 => "EV_JUMP",
    Venom = 135 => "EV_VENOM",
}

impl EntityEvent {
    /// The eye-height reaction of the predicted client's own event (`CG_EntityEvent`):
    /// `EV_STEP_*` smooth the stair step (`cg.stepChange`), `EV_FALL_SHORT` dips the view by 8
    /// units and `EV_FALL_DMG_10/15` / `EV_FALL_DMG_25/50` by 16 / 24 (`cg.landChange`).
    #[must_use]
    pub const fn view_height_event(self) -> Option<ViewHeightEvent> {
        match self {
            EntityEvent::Step4 => Some(ViewHeightEvent::Step(4)),
            EntityEvent::Step8 => Some(ViewHeightEvent::Step(8)),
            EntityEvent::Step12 => Some(ViewHeightEvent::Step(12)),
            EntityEvent::Step16 => Some(ViewHeightEvent::Step(16)),
            EntityEvent::FallShort => Some(ViewHeightEvent::Land(-8)),
            EntityEvent::FallDmg10 | EntityEvent::FallDmg15 => Some(ViewHeightEvent::Land(-16)),
            EntityEvent::FallDmg25 | EntityEvent::FallDmg50 => Some(ViewHeightEvent::Land(-24)),
            _ => None,
        }
    }

    /// `EV_MAX_EVENTS` for the given server dialect.
    #[must_use]
    pub const fn max_events(profile: ProtocolProfile) -> i32 {
        match profile {
            ProtocolProfile::Et260b => EV_MAX_EVENTS_ETMAIN,
            ProtocolProfile::EtLegacy => EV_MAX_EVENTS_LEGACY,
        }
    }

    /// `true` for the vanilla 2.60b events ET:Legacy no longer defines (an ET:Legacy server
    /// never sends them).
    #[must_use]
    pub const fn is_etmain_only(self) -> bool {
        matches!(
            self,
            Self::FootstepMetal
                | Self::FootstepWood
                | Self::FootstepGrass
                | Self::FootstepGravel
                | Self::FootstepRoof
                | Self::FootstepSnow
                | Self::FootstepCarpet
                | Self::Footwade
                | Self::Jump
                | Self::EmptyClip
                | Self::ItemRespawn
                | Self::ItemPop
                | Self::PlayerTeleportIn
                | Self::PlayerTeleportOut
                | Self::BulletHitFlesh
                | Self::BulletHitWall
                | Self::Venom
                | Self::CrouchPain
                | Self::Death1
                | Self::Death2
                | Self::Death3
                | Self::PowerupQuad
                | Self::PowerupBattlesuit
                | Self::PowerupRegen
                | Self::DebugLine
                | Self::StopLoopingSound
                | Self::Taunt
                | Self::SnowOn
                | Self::SnowOff
                | Self::SpitHit
                | Self::SpitMiss
                | Self::Mg42Efx
                | Self::Flakgun1
                | Self::Flakgun2
                | Self::Flakgun3
                | Self::Flakgun4
                | Self::Exert1
                | Self::Exert2
                | Self::Exert3
                | Self::Concussive
                | Self::Popup
                | Self::PopupBook
                | Self::GivePage
                | Self::Mg42BulletHitFlesh
                | Self::Mg42BulletHitWall
        )
    }

    /// The internal number of a wire `event` sent by a `game` server, keeping the
    /// [`EV_EVENT_BITS`] toggle bits. Numbers outside the server's table are left unchanged.
    #[must_use]
    pub const fn internal_raw_from_wire(raw: i32, game: GameProfile) -> i32 {
        match game.event_from_wire(raw & EV_EVENT_MASK) {
            Some(internal) => (raw & EV_EVENT_BITS) | internal,
            None => raw,
        }
    }

    /// Decode a wire `event` integer sent by a server of the given dialect (vanilla 2.60b
    /// renumbers from `EV_JUMP = 24` on); IDs beyond that dialect's `EV_MAX_EVENTS`, and
    /// vanilla-only events from an ET:Legacy server, decode as [`Self::Unknown`].
    #[must_use]
    pub const fn from_raw_for_profile(raw: i32, profile: ProtocolProfile) -> Self {
        let ev = raw & EV_EVENT_MASK;
        match profile {
            ProtocolProfile::EtLegacy => {
                let decoded = Self::from_raw(ev);
                if ev >= EV_MAX_EVENTS_LEGACY || decoded.is_etmain_only() {
                    Self::Unknown(ev)
                } else {
                    decoded
                }
            }
            ProtocolProfile::Et260b => match GameProfile::Etmain.event_from_wire(ev) {
                Some(internal) => Self::from_raw(internal),
                None => Self::Unknown(ev),
            },
        }
    }
}

macro_rules! means_of_death {
    ($($variant:ident = $raw:literal => $cname:literal, $label:literal;)*) => {
        /// Means of death matching ET:Legacy `meansOfDeath_t` (`bg_public.h`), carried in
        /// `EV_OBITUARY`'s `eventParm`.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum MeansOfDeath {
            $(
                #[doc = concat!("`", $cname, " = ", stringify!($raw), "`.")]
                $variant,
            )*
            /// Unmapped / mod-specific MOD code.
            Unknown(i32),
        }

        impl MeansOfDeath {
            /// Every reference means of death in `meansOfDeath_t` order (excluding
            /// [`Self::Unknown`]); its length equals `MOD_NUM_MODS`.
            pub const ALL: &'static [Self] = &[$(Self::$variant,)*];

            /// Decode a wire `event_parm` into [`MeansOfDeath`].
            #[must_use]
            pub const fn from_i32(v: i32) -> Self {
                match v {
                    $($raw => Self::$variant,)*
                    other => Self::Unknown(other),
                }
            }

            /// Return the raw `meansOfDeath_t` value.
            #[must_use]
            pub const fn as_i32(self) -> i32 {
                match self {
                    $(Self::$variant => $raw,)*
                    Self::Unknown(v) => v,
                }
            }

            /// Reference C identifier (`MOD_*`), or `None` for [`Self::Unknown`].
            #[must_use]
            pub const fn reference_name(self) -> Option<&'static str> {
                match self {
                    $(Self::$variant => Some($cname),)*
                    Self::Unknown(_) => None,
                }
            }

            /// Short human-readable label for killfeed display.
            #[must_use]
            pub const fn display_name(self) -> &'static str {
                match self {
                    $(Self::$variant => $label,)*
                    Self::Unknown(_) => "Unknown",
                }
            }
        }
    };
}

means_of_death! {
    ModUnknown = 0 => "MOD_UNKNOWN", "Unknown";
    Machinegun = 1 => "MOD_MACHINEGUN", "Machinegun";
    Browning = 2 => "MOD_BROWNING", "Browning";
    Mg42 = 3 => "MOD_MG42", "MG42";
    Grenade = 4 => "MOD_GRENADE", "Grenade";
    Knife = 5 => "MOD_KNIFE", "Knife";
    Luger = 6 => "MOD_LUGER", "Luger";
    Colt = 7 => "MOD_COLT", "Colt";
    Mp40 = 8 => "MOD_MP40", "MP40";
    Thompson = 9 => "MOD_THOMPSON", "Thompson";
    Sten = 10 => "MOD_STEN", "Sten";
    Garand = 11 => "MOD_GARAND", "Garand";
    Silencer = 12 => "MOD_SILENCER", "Silenced Luger";
    Fg42 = 13 => "MOD_FG42", "FG42";
    Fg42Scope = 14 => "MOD_FG42SCOPE", "FG42 Scope";
    Panzerfaust = 15 => "MOD_PANZERFAUST", "Panzerfaust";
    GrenadeLauncher = 16 => "MOD_GRENADE_LAUNCHER", "Grenade";
    Flamethrower = 17 => "MOD_FLAMETHROWER", "Flamethrower";
    GrenadePineapple = 18 => "MOD_GRENADE_PINEAPPLE", "Grenade";
    MapMortar = 19 => "MOD_MAPMORTAR", "Mortar";
    MapMortarSplash = 20 => "MOD_MAPMORTAR_SPLASH", "Mortar";
    Kicked = 21 => "MOD_KICKED", "Kicked";
    Dynamite = 22 => "MOD_DYNAMITE", "Dynamite";
    Airstrike = 23 => "MOD_AIRSTRIKE", "Airstrike";
    Syringe = 24 => "MOD_SYRINGE", "Syringe";
    Ammo = 25 => "MOD_AMMO", "Ammo";
    Artillery = 26 => "MOD_ARTY", "Artillery";
    Water = 27 => "MOD_WATER", "Drowned";
    Slime = 28 => "MOD_SLIME", "Slime";
    Lava = 29 => "MOD_LAVA", "Lava";
    Crush = 30 => "MOD_CRUSH", "Crushed";
    Telefrag = 31 => "MOD_TELEFRAG", "Telefrag";
    Falling = 32 => "MOD_FALLING", "Falling";
    Suicide = 33 => "MOD_SUICIDE", "Suicide";
    TargetLaser = 34 => "MOD_TARGET_LASER", "Laser";
    TriggerHurt = 35 => "MOD_TRIGGER_HURT", "World";
    Explosive = 36 => "MOD_EXPLOSIVE", "Explosion";
    Carbine = 37 => "MOD_CARBINE", "Carbine";
    Kar98 = 38 => "MOD_KAR98", "Kar98";
    Gpg40 = 39 => "MOD_GPG40", "Rifle Grenade";
    M7 = 40 => "MOD_M7", "Rifle Grenade";
    Landmine = 41 => "MOD_LANDMINE", "Landmine";
    Satchel = 42 => "MOD_SATCHEL", "Satchel";
    SmokeBomb = 43 => "MOD_SMOKEBOMB", "Smoke Bomb";
    MobileMg42 = 44 => "MOD_MOBILE_MG42", "MG42";
    SilencedColt = 45 => "MOD_SILENCED_COLT", "Silenced Colt";
    GarandScope = 46 => "MOD_GARAND_SCOPE", "Garand Scope";
    CrushConstruction = 47 => "MOD_CRUSH_CONSTRUCTION", "Construction";
    CrushConstructionDeath = 48 => "MOD_CRUSH_CONSTRUCTIONDEATH", "Construction";
    CrushConstructionDeathNoAttacker = 49 => "MOD_CRUSH_CONSTRUCTIONDEATH_NOATTACKER", "Construction";
    K43 = 50 => "MOD_K43", "K43";
    K43Scope = 51 => "MOD_K43_SCOPE", "K43 Scope";
    Mortar = 52 => "MOD_MORTAR", "Mortar";
    AkimboColt = 53 => "MOD_AKIMBO_COLT", "Akimbo Colts";
    AkimboLuger = 54 => "MOD_AKIMBO_LUGER", "Akimbo Lugers";
    AkimboSilencedColt = 55 => "MOD_AKIMBO_SILENCEDCOLT", "Akimbo Silenced Colts";
    AkimboSilencedLuger = 56 => "MOD_AKIMBO_SILENCEDLUGER", "Akimbo Silenced Lugers";
    SmokeGrenade = 57 => "MOD_SMOKEGRENADE", "Smoke Grenade";
    SwapPlaces = 58 => "MOD_SWAP_PLACES", "Swap Places";
    SwitchTeam = 59 => "MOD_SWITCHTEAM", "Switch Team";
    Shove = 60 => "MOD_SHOVE", "Shove";
    KnifeKabar = 61 => "MOD_KNIFE_KABAR", "Knife";
    MobileBrowning = 62 => "MOD_MOBILE_BROWNING", "Browning";
    Mortar2 = 63 => "MOD_MORTAR2", "Mortar";
    Bazooka = 64 => "MOD_BAZOOKA", "Bazooka";
    Backstab = 65 => "MOD_BACKSTAB", "Backstab";
    Mp34 = 66 => "MOD_MP34", "MP34";
}

/// Lookup context passed to [`EventDispatcher`] when decoding events.
pub struct EventContext<'a> {
    /// Sound configstring table (`CS_SOUNDS` offset 0..255 -> sound path).
    pub sound_table: &'a BTreeMap<usize, String>,
    /// Connected players table (`client_num -> PlayerInfo`).
    pub players: &'a BTreeMap<i32, PlayerInfo>,
    /// Current server timestamp in milliseconds.
    pub server_time_ms: i32,
    /// `CS_TARGETEFFECT`: debris shader name of the latest `target_effect` (empty for none).
    pub target_effect: &'a str,
}

type TempEventKey = (i32, i32, i32, i32);

/// The impact half of `CG_Bullet`: blood on flesh, otherwise a bullet hole (unless
/// `SURF_NOMARKS`) and sparks (unless `SURF_NOIMPACT`).
fn emit_bullet_impact(
    out: &mut CGameOutput,
    target: Vec3,
    normal: Vec3,
    hit_flesh: bool,
    surface_flags: u32,
) {
    if hit_flesh {
        out.vfx.push(CGameVfxEvent {
            kind: VfxKind::BloodImpact,
            origin: target,
            direction_or_end: normal,
            scale: 1.0,
            color: [0.7, 0.05, 0.05, 0.95],
            duration_ms: 250,
        });
        out.decals.push(CGameDecalEvent {
            kind: DecalKind::BloodSplatter,
            origin: target,
            normal,
            radius: 8.0,
        });
        return;
    }
    if (surface_flags & SURF_NOMARKS) == 0 {
        let kind = if (surface_flags & SURF_METAL) != 0 {
            DecalKind::BulletHoleMetal
        } else {
            DecalKind::BulletHole
        };
        out.decals.push(CGameDecalEvent {
            kind,
            origin: target,
            normal,
            radius: 3.0,
        });
    }
    if (surface_flags & SURF_NOIMPACT) == 0 {
        out.vfx.push(CGameVfxEvent {
            kind: VfxKind::ImpactSparks,
            origin: target,
            direction_or_end: normal,
            scale: 0.8,
            color: [1.0, 0.85, 0.4, 1.0],
            duration_ms: 200,
        });
    }
}

fn boxed_none_array<T: Copy, const N: usize>() -> Box<[Option<T>; N]> {
    vec![None; N]
        .into_boxed_slice()
        .try_into()
        .ok()
        .expect("boxed array length matches MAX_GENTITIES")
}

/// Decodes W:ET entity and playerState events into structured [`CGameOutput`] commands while
/// tracking sequence numbers to guarantee each event fires at most once across snapshots.
#[derive(Debug, Clone)]
pub struct EventDispatcher {
    profile: ProtocolProfile,
    last_entity_single_event: Box<[Option<i32>; MAX_GENTITIES]>,
    extra_single_event: HashMap<i32, i32>,
    last_entity_sequence: Box<[Option<i32>; MAX_GENTITIES]>,
    extra_sequence: HashMap<i32, i32>,
    last_temp_event: Box<[Option<TempEventKey>; MAX_GENTITIES]>,
    extra_temp_event: HashMap<i32, TempEventKey>,
    /// Previous local playerstate event window (`ops` in `CG_CheckPlayerstateEvents`).
    last_ps: Option<PlayerEventWindow>,
    /// Events issued per predicted sequence (`cg.predictableEvents[MAX_PREDICTED_EVENTS]`).
    predictable_events: [i32; MAX_PREDICTED_EVENTS],
    /// Number of local playerstate events issued (`cg.eventSequence`).
    issued_event_sequence: i32,
    /// Local playerstate events issued since the last [`EventDispatcher::take_player_events`].
    player_event_log: Vec<(EntityEvent, i32)>,
    /// `EV_SHAKE` `(origin, radius)` seen since the last [`EventDispatcher::take_shakes`].
    shake_log: Vec<(Vec3, i32)>,
}

impl Default for EventDispatcher {
    fn default() -> Self {
        Self {
            profile: ProtocolProfile::default(),
            last_entity_single_event: boxed_none_array(),
            extra_single_event: HashMap::new(),
            last_entity_sequence: boxed_none_array(),
            extra_sequence: HashMap::new(),
            last_temp_event: boxed_none_array(),
            extra_temp_event: HashMap::new(),
            last_ps: None,
            predictable_events: [0; MAX_PREDICTED_EVENTS],
            issued_event_sequence: 0,
            player_event_log: Vec::new(),
            shake_log: Vec::new(),
        }
    }
}

/// Remembered predicted events (`MAX_PREDICTED_EVENTS`).
pub const MAX_PREDICTED_EVENTS: usize = 16;

/// The parts of a playerstate the predictable-event reconciliation compares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerEventWindow {
    /// `clientNum` (a change means a follow / limbo switch: no transition events).
    pub client_num: i32,
    /// `eventSequence`.
    pub event_sequence: i32,
    /// `events[MAX_EVENTS]`.
    pub events: [i32; MAX_PS_EVENTS],
    /// `eventParms[MAX_EVENTS]`.
    pub event_parms: [i32; MAX_PS_EVENTS],
}

impl PlayerEventWindow {
    /// Capture the event window of `ps`.
    #[must_use]
    pub fn of(ps: &PlayerState) -> Self {
        let mut events = [0; MAX_PS_EVENTS];
        let mut event_parms = [0; MAX_PS_EVENTS];
        events.copy_from_slice(&ps.events[..MAX_PS_EVENTS]);
        event_parms.copy_from_slice(&ps.event_parms[..MAX_PS_EVENTS]);
        Self {
            client_num: ps.client_num,
            event_sequence: ps.event_sequence,
            events,
            event_parms,
        }
    }
}

/// Predictable events of `ps` that must be (re)issued given the previous state `ops`
/// (`CG_CheckPlayerstateEvents`): new sequence numbers, plus events the server (or a corrected
/// prediction) changed inside the still-visible window. Returns `(events, len)` where
/// `events[..len]` holds `(sequence, event, parm)` without heap allocation.
#[must_use]
pub fn check_playerstate_events(
    ps: &PlayerEventWindow,
    ops: &PlayerEventWindow,
) -> ([(i32, i32, i32); MAX_PS_EVENTS], usize) {
    let max = MAX_PS_EVENTS as i32;
    let mut out = [(0, 0, 0); MAX_PS_EVENTS];
    let mut len = 0usize;
    for i in ps.event_sequence - max..ps.event_sequence {
        let slot = (i & (max - 1)) as usize;
        if i >= ops.event_sequence
            || (i > ops.event_sequence - max && ps.events[slot] != ops.events[slot])
        {
            out[len] = (i, ps.events[slot], ps.event_parms[slot]);
            len += 1;
        }
    }
    (out, len)
}

impl EventDispatcher {
    /// Create a fresh [`EventDispatcher`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a fresh [`EventDispatcher`] decoding events for a specific server dialect.
    ///
    /// The default, [`ProtocolProfile::EtLegacy`], decodes ETGold's internal numbering
    /// (ET:Legacy's, plus the vanilla-only events), which is what snapshots hold after
    /// [`crate::normalize_snapshot`]; [`ProtocolProfile::Et260b`] decodes un-normalized vanilla
    /// wire numbers and temp-entity types.
    #[must_use]
    pub fn with_profile(profile: ProtocolProfile) -> Self {
        Self {
            profile,
            ..Self::default()
        }
    }

    /// Server dialect used for `entity_event_t` / `ET_EVENTS` decoding.
    #[must_use]
    pub const fn profile(&self) -> ProtocolProfile {
        self.profile
    }

    fn decode(&self, raw: i32) -> EntityEvent {
        match self.profile {
            // ETGold's internal numbering (ET:Legacy's plus the vanilla-only events).
            ProtocolProfile::EtLegacy => EntityEvent::from_raw(raw),
            ProtocolProfile::Et260b => EntityEvent::from_raw_for_profile(raw, self.profile),
        }
    }

    /// Reset all tracked event sequence cursors (e.g. on level change).
    pub fn reset(&mut self) {
        self.last_entity_single_event.fill(None);
        self.extra_single_event.clear();
        self.last_entity_sequence.fill(None);
        self.extra_sequence.clear();
        self.last_temp_event.fill(None);
        self.extra_temp_event.clear();
        self.last_ps = None;
        self.predictable_events = [0; MAX_PREDICTED_EVENTS];
        self.issued_event_sequence = 0;
        self.player_event_log.clear();
        self.shake_log.clear();
    }

    #[inline]
    fn entity_slot(number: i32) -> Option<usize> {
        usize::try_from(number).ok().filter(|&i| i < MAX_GENTITIES)
    }

    /// Drain the local playerstate events issued by [`Self::dispatch_player_events`]
    /// (`(event, eventParm)`), for weapon auto-switching and view reactions.
    pub fn take_player_events(&mut self) -> Vec<(EntityEvent, i32)> {
        std::mem::take(&mut self.player_event_log)
    }

    /// Drain the `EV_SHAKE` events (`(origin, onFireStart radius)`) seen by
    /// [`Self::dispatch_entity_events`].
    pub fn take_shakes(&mut self) -> Vec<(Vec3, i32)> {
        std::mem::take(&mut self.shake_log)
    }

    fn note_entity_event(&mut self, ev: EntityEvent, ent: &EntityState, origin: Vec3) {
        match ev {
            EntityEvent::Shake => {
                self.shake_log.push((origin, ent.on_fire_start));
            }
            EntityEvent::RumbleEfx => {
                // `CG_RumbleEfx(es->angles[0], es->angles[1])`: derive an effective shake
                // radius from rumble intensity (or `on_fire_start` when provided).
                let intensity = ent.angles.x.abs().max(ent.angles.y.abs());
                let radius = if ent.on_fire_start > 0 {
                    ent.on_fire_start
                } else if intensity > 0.0 {
                    (intensity * 256.0).clamp(128.0, 2048.0) as i32
                } else {
                    512
                };
                self.shake_log.push((origin, radius));
            }
            _ => {}
        }
    }

    /// Decode and dispatch any new single-shot or ring-buffered events on `ent`.
    pub fn dispatch_entity_events(
        &mut self,
        ent: &EntityState,
        origin: Vec3,
        ctx: &EventContext<'_>,
        out: &mut CGameOutput,
    ) {
        let slot = Self::entity_slot(ent.number);

        // 0. Event-only temp entities (`G_TempEntity`): `eType = ET_EVENTS + event`, fired once
        //    (`CG_CheckEvents`). Obituaries, gibs, bullets etc. arrive this way.
        let et_events = et_events_base(self.profile);
        if ent.e_type >= et_events {
            let key = (
                ent.e_type,
                ent.event_parm,
                ent.other_entity_num,
                ent.other_entity_num2,
            );
            let changed = match slot {
                Some(idx) => {
                    if self.last_temp_event[idx] != Some(key) {
                        self.last_temp_event[idx] = Some(key);
                        true
                    } else {
                        false
                    }
                }
                None => {
                    if self.extra_temp_event.get(&ent.number) != Some(&key) {
                        self.extra_temp_event.insert(ent.number, key);
                        true
                    } else {
                        false
                    }
                }
            };
            if changed {
                let ev = self.decode(ent.e_type - et_events);
                self.note_entity_event(ev, ent, origin);
                self.emit_event(ev, ent.event_parm, ent, origin, ctx, out);
            }
            return;
        }
        match slot {
            Some(idx) => self.last_temp_event[idx] = None,
            None => {
                self.extra_temp_event.remove(&ent.number);
            }
        }

        // 1. Single-shot `ent.event` (uses EV_EVENT_BITS toggle bits to detect repeated events).
        if ent.event != 0 {
            let changed = match slot {
                Some(idx) => {
                    if self.last_entity_single_event[idx] != Some(ent.event) {
                        self.last_entity_single_event[idx] = Some(ent.event);
                        true
                    } else {
                        false
                    }
                }
                None => {
                    if self.extra_single_event.get(&ent.number).copied() != Some(ent.event) {
                        self.extra_single_event.insert(ent.number, ent.event);
                        true
                    } else {
                        false
                    }
                }
            };
            if changed {
                let ev = self.decode(ent.event);
                self.note_entity_event(ev, ent, origin);
                self.emit_event(ev, ent.event_parm, ent, origin, ctx, out);
            }
        } else {
            match slot {
                Some(idx) => self.last_entity_single_event[idx] = None,
                None => {
                    self.extra_single_event.remove(&ent.number);
                }
            }
        }

        // 2. Ring-buffered `ent.events[0..4]` tracked by `ent.event_sequence`.
        let prev_seq = match slot {
            Some(idx) => self.last_entity_sequence[idx],
            None => self.extra_sequence.get(&ent.number).copied(),
        }
        .unwrap_or_else(|| (ent.event_sequence - MAX_PS_EVENTS as i32).max(0));

        let start_seq = if ent.event_sequence - prev_seq > MAX_PS_EVENTS as i32 {
            ent.event_sequence - MAX_PS_EVENTS as i32
        } else {
            prev_seq
        };

        if ent.event_sequence > start_seq {
            for seq in start_seq..ent.event_sequence {
                let ring_slot = (seq as usize) & (MAX_PS_EVENTS - 1);
                let raw = ent.events[ring_slot];
                if raw != 0 {
                    let ev = self.decode(raw);
                    self.note_entity_event(ev, ent, origin);
                    self.emit_event(ev, ent.event_parms[ring_slot], ent, origin, ctx, out);
                }
            }
            match slot {
                Some(idx) => self.last_entity_sequence[idx] = Some(ent.event_sequence),
                None => {
                    self.extra_sequence.insert(ent.number, ent.event_sequence);
                }
            }
        }
    }

    /// Decode and dispatch the local player's predictable events (`CG_CheckPlayerstateEvents`).
    ///
    /// Feed the *predicted* playerstate every frame: events raised by local prediction
    /// (footsteps, landings, weapon fire) play immediately, replays of already-issued sequence
    /// numbers are suppressed when the snapshot catches up, and an event the server changed
    /// inside the visible window is issued again. The first state seen (or a `clientNum`
    /// change) only primes the window, like `CG_TransitionPlayerState`.
    pub fn dispatch_player_events(
        &mut self,
        ps: &PlayerState,
        ctx: &EventContext<'_>,
        out: &mut CGameOutput,
    ) {
        let window = PlayerEventWindow::of(ps);
        let Some(ops) = self.last_ps.replace(window) else {
            return;
        };
        if ops.client_num != window.client_num {
            return;
        }

        let synthetic_ent = EntityState {
            number: ps.client_num,
            client_num: ps.client_num,
            weapon: ps.weapon,
            origin: ps.origin,
            ..EntityState::default()
        };

        let (ps_events, len) = check_playerstate_events(&window, &ops);
        for &(seq, raw, parm) in &ps_events[..len] {
            let slot = (seq as usize) & (MAX_PREDICTED_EVENTS - 1);
            self.predictable_events[slot] = raw;
            self.issued_event_sequence = self.issued_event_sequence.wrapping_add(1);
            if raw != 0 {
                let ev = self.decode(raw);
                self.player_event_log.push((ev, parm));
                self.note_entity_event(ev, &synthetic_ent, ps.origin);
                self.emit_event(ev, parm, &synthetic_ent, ps.origin, ctx, out);
            }
        }
    }

    /// Number of local playerstate events issued so far (`cg.eventSequence`).
    #[must_use]
    pub const fn issued_player_event_count(&self) -> i32 {
        self.issued_event_sequence
    }

    /// Event last issued for predicted sequence number `seq` (`cg.predictableEvents[]`).
    #[must_use]
    pub const fn predictable_event(&self, seq: i32) -> i32 {
        self.predictable_events[(seq as usize) & (MAX_PREDICTED_EVENTS - 1)]
    }

    fn emit_event(
        &self,
        event: EntityEvent,
        parm: i32,
        ent: &EntityState,
        origin: Vec3,
        ctx: &EventContext<'_>,
        out: &mut CGameOutput,
    ) {
        match event {
            EntityEvent::None => {}
            EntityEvent::Footstep
            | EntityEvent::FootstepMetal
            | EntityEvent::FootstepWood
            | EntityEvent::FootstepGrass
            | EntityEvent::FootstepGravel
            | EntityEvent::FootstepRoof
            | EntityEvent::FootstepSnow
            | EntityEvent::FootstepCarpet
            | EntityEvent::Footsplash
            | EntityEvent::Footwade
            | EntityEvent::Swim => {
                // `EV_FOOTSTEP` carries the `footstep_t` surface in `eventParm`;
                // `FOOTSTEP_TOTAL` means silent. Vanilla's per-surface `EV_FOOTSTEP_*` name it.
                if event == EntityEvent::Footstep && parm == FOOTSTEP_TOTAL {
                    return;
                }
                let surface = match event {
                    EntityEvent::Footstep => parm,
                    EntityEvent::FootstepMetal => 1,
                    EntityEvent::FootstepWood => 2,
                    EntityEvent::FootstepGrass => 3,
                    EntityEvent::FootstepGravel => 4,
                    EntityEvent::FootstepRoof => 6,
                    EntityEvent::FootstepSnow => 7,
                    EntityEvent::FootstepCarpet => 8,
                    _ => 5, // FOOTSTEP_SPLASH
                };
                let sound_path = match surface {
                    1 => "sound/player/footsteps/metal1.wav",
                    2 => "sound/player/footsteps/wood1.wav",
                    3 => "sound/player/footsteps/grass1.wav",
                    4 => "sound/player/footsteps/gravel1.wav",
                    5 => "sound/player/footsteps/splash1.wav",
                    6 => "sound/player/footsteps/roof1.wav",
                    7 => "sound/player/footsteps/snow1.wav",
                    8 => "sound/player/footsteps/carpet1.wav",
                    _ => "sound/player/footsteps/step1.wav",
                };
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: sound_path.to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.65,
                    max_distance: 640.0,
                });
                if surface == 7 {
                    out.decals.push(CGameDecalEvent {
                        kind: DecalKind::Footprint,
                        origin,
                        normal: Vec3::Z,
                        radius: 6.0,
                    });
                }
            }
            EntityEvent::FallShort
            | EntityEvent::FallMedium
            | EntityEvent::FallFar
            | EntityEvent::FallNdie
            | EntityEvent::FallDmg10
            | EntityEvent::FallDmg15
            | EntityEvent::FallDmg25
            | EntityEvent::FallDmg50 => {
                let sound = match event {
                    EntityEvent::FallShort => "sound/player/land1.wav",
                    EntityEvent::FallMedium | EntityEvent::FallDmg10 => {
                        "sound/player/land_medium.wav"
                    }
                    _ => "sound/player/land_hard.wav",
                };
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: sound.to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.85,
                    max_distance: 768.0,
                });
            }
            EntityEvent::WaterTouch
            | EntityEvent::WaterLeave
            | EntityEvent::WaterUnder
            | EntityEvent::WaterClear => {
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/player/watr_in.wav".to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.75,
                    max_distance: 640.0,
                });
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::WaterSplash,
                    origin,
                    direction_or_end: Vec3::Z,
                    scale: 1.0,
                    color: [0.85, 0.92, 1.0, 0.8],
                    duration_ms: 400,
                });
            }
            EntityEvent::ItemPickup | EntityEvent::ItemPickupQuiet => {
                if event == EntityEvent::ItemPickup {
                    out.audio.push(CGameAudioEvent::Spatial {
                        sound_path: "sound/misc/am_pkup.wav".to_owned(),
                        origin,
                        entity_num: Some(ent.number),
                        volume: 0.8,
                        max_distance: 512.0,
                    });
                }
            }
            EntityEvent::GlobalItemPickup => {
                out.audio.push(CGameAudioEvent::Global {
                    sound_path: "sound/misc/am_pkup.wav".to_owned(),
                    volume: 0.85,
                });
            }
            // Vanilla `EV_EMPTYCLIP` (out of ammo with a reload pending) clicks like `EV_NOAMMO`.
            EntityEvent::NoAmmo | EntityEvent::WeaponSwitched | EntityEvent::EmptyClip => {
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/weapons/misc/fire_dry.wav".to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.7,
                    max_distance: 320.0,
                });
            }
            EntityEvent::FillClip => {
                let weapon = WeaponId::from_i32(ent.weapon).unwrap_or(WeaponId::None);
                let reload_snd = weapon.def().reload_sound_path;
                if !reload_snd.is_empty() {
                    out.audio.push(CGameAudioEvent::Spatial {
                        sound_path: reload_snd.to_owned(),
                        origin,
                        entity_num: Some(ent.number),
                        volume: 0.8,
                        max_distance: 512.0,
                    });
                }
            }
            EntityEvent::FireWeapon
            | EntityEvent::FireWeaponB
            | EntityEvent::FireWeaponLastShot
            | EntityEvent::Mg42Fire
            | EntityEvent::MountedMg42Fire => {
                let weapon =
                    if matches!(event, EntityEvent::Mg42Fire | EntityEvent::MountedMg42Fire) {
                        WeaponId::MobileMg42
                    } else {
                        WeaponId::from_i32(ent.weapon).unwrap_or(WeaponId::Mp40)
                    };
                let def = weapon.def();
                if !def.fire_sound_path.is_empty() {
                    out.audio.push(CGameAudioEvent::Spatial {
                        sound_path: def.fire_sound_path.to_owned(),
                        origin,
                        entity_num: Some(ent.number),
                        volume: 1.0,
                        max_distance: 2048.0,
                    });
                }
                let is_flame = weapon == WeaponId::Flamethrower;
                out.vfx.push(CGameVfxEvent {
                    kind: if is_flame {
                        VfxKind::FlameStream
                    } else {
                        VfxKind::MuzzleFlash
                    },
                    origin,
                    direction_or_end: Vec3::X,
                    scale: if weapon == WeaponId::Panzerfaust {
                        1.8
                    } else {
                        1.0
                    },
                    color: [1.0, 0.82, 0.45, 1.0],
                    duration_ms: 60,
                });
                if !is_flame && def.clip_size > 1 {
                    out.vfx.push(CGameVfxEvent {
                        kind: VfxKind::BrassEject,
                        origin,
                        direction_or_end: Vec3::new(0.0, 1.0, 0.4),
                        scale: 1.0,
                        color: [0.95, 0.78, 0.35, 1.0],
                        duration_ms: 450,
                    });
                }
                out.lights.push(CGameLightEvent {
                    origin,
                    color: [1.0, 0.75, 0.35],
                    radius: if weapon == WeaponId::Panzerfaust {
                        260.0
                    } else {
                        160.0
                    },
                    duration_ms: 75,
                });
            }
            EntityEvent::NoFireUnderwater => {
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/weapons/misc/fire_water.wav".to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.7,
                    max_distance: 320.0,
                });
            }
            EntityEvent::Bullet => {
                let target = ent.origin2;
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::BulletTracer,
                    origin,
                    direction_or_end: target,
                    scale: 1.0,
                    color: [1.0, 0.9, 0.6, 0.9],
                    duration_ms: 90,
                });
                let normal = decode_byte_dir(parm);
                let hit_flesh = ent.effect1_time != 0;
                emit_bullet_impact(out, target, normal, hit_flesh, ent.dmg_flags as u32);
            }
            // Vanilla's bullet impacts (`Bullet_Fire_Extended`): the temp entity sits at the
            // impact point, `eventParm` is the reflected direction (wall) or the victim (flesh).
            EntityEvent::BulletHitWall => {
                emit_bullet_impact(out, origin, decode_byte_dir(parm), false, 0);
            }
            EntityEvent::BulletHitFlesh => {
                emit_bullet_impact(out, origin, Vec3::Z, true, 0);
            }
            EntityEvent::Railtrail => {
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::RailTrail,
                    origin: ent.origin2,
                    direction_or_end: origin,
                    scale: 1.0,
                    color: [0.9, 0.95, 1.0, 0.85],
                    duration_ms: 350,
                });
            }
            EntityEvent::MissileHit
            | EntityEvent::MissileMiss
            | EntityEvent::MissileMissSmall
            | EntityEvent::MissileMissLarge => {
                let normal = decode_byte_dir(parm);
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::Explosion,
                    origin,
                    direction_or_end: normal,
                    scale: 1.5,
                    color: [1.0, 0.65, 0.2, 1.0],
                    duration_ms: 650,
                });
                out.decals.push(CGameDecalEvent {
                    kind: DecalKind::BlastScorch,
                    origin,
                    normal,
                    radius: 36.0,
                });
                out.lights.push(CGameLightEvent {
                    origin,
                    color: [1.0, 0.55, 0.18],
                    radius: 380.0,
                    duration_ms: 300,
                });
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/weapons/grenade/gren_expl1.wav".to_owned(),
                    origin,
                    entity_num: None,
                    volume: 1.0,
                    max_distance: 3200.0,
                });
            }
            EntityEvent::MortarImpact | EntityEvent::MortarMiss => {
                let normal = decode_byte_dir(parm);
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::MortarBlast,
                    origin,
                    direction_or_end: normal,
                    scale: 2.2,
                    color: [1.0, 0.6, 0.2, 1.0],
                    duration_ms: 900,
                });
                out.decals.push(CGameDecalEvent {
                    kind: DecalKind::BlastScorch,
                    origin,
                    normal,
                    radius: 64.0,
                });
                out.lights.push(CGameLightEvent {
                    origin,
                    color: [1.0, 0.5, 0.15],
                    radius: 480.0,
                    duration_ms: 380,
                });
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/weapons/mortar/mortar_expl1.wav".to_owned(),
                    origin,
                    entity_num: None,
                    volume: 1.0,
                    max_distance: 4096.0,
                });
            }
            EntityEvent::GrenadeBounce => {
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/weapons/grenade/gren_bounce1.wav".to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.75,
                    max_distance: 768.0,
                });
            }
            EntityEvent::GeneralSound | EntityEvent::GeneralSoundVolume => {
                if let Some(path) = ctx.sound_table.get(&(parm as usize)) {
                    let volume = if event == EntityEvent::GeneralSoundVolume {
                        (ent.on_fire_start.clamp(1, 255) as f32) / 255.0
                    } else {
                        1.0
                    };
                    out.audio.push(CGameAudioEvent::Spatial {
                        sound_path: path.clone(),
                        origin,
                        entity_num: Some(ent.number),
                        volume,
                        max_distance: 1536.0,
                    });
                }
            }
            EntityEvent::GlobalSound
            | EntityEvent::GlobalClientSound
            | EntityEvent::GlobalTeamSound => {
                if let Some(path) = ctx.sound_table.get(&(parm as usize)) {
                    out.audio.push(CGameAudioEvent::Global {
                        sound_path: path.clone(),
                        volume: 1.0,
                    });
                }
            }
            EntityEvent::StopStreamingSound => {
                out.audio.push(CGameAudioEvent::StopEntity {
                    entity_num: ent.number,
                });
            }
            EntityEvent::Pain => {
                let sound = match parm {
                    0..=25 => "sound/player/pain25_1.wav",
                    26..=50 => "sound/player/pain50_1.wav",
                    51..=75 => "sound/player/pain75_1.wav",
                    _ => "sound/player/pain100_1.wav",
                };
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: sound.to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.85,
                    max_distance: 768.0,
                });
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::BloodImpact,
                    origin,
                    direction_or_end: Vec3::Z,
                    scale: if parm <= 25 { 1.15 } else { 0.85 },
                    color: [0.68, 0.04, 0.04, 0.92],
                    duration_ms: 240,
                });
                out.decals.push(CGameDecalEvent {
                    kind: DecalKind::BloodSplatter,
                    origin,
                    normal: Vec3::Z,
                    radius: if parm <= 25 { 12.0 } else { 9.0 },
                });
            }
            EntityEvent::GibPlayer => {
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::Gibs,
                    origin,
                    direction_or_end: Vec3::Z,
                    scale: 1.2,
                    color: [0.6, 0.04, 0.04, 1.0],
                    duration_ms: 800,
                });
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::BloodImpact,
                    origin,
                    direction_or_end: Vec3::Z,
                    scale: 1.6,
                    color: [0.62, 0.03, 0.03, 0.98],
                    duration_ms: 450,
                });
                out.decals.push(CGameDecalEvent {
                    kind: DecalKind::BloodSplatter,
                    origin,
                    normal: Vec3::Z,
                    radius: 24.0,
                });
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/player/gib.wav".to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.95,
                    max_distance: 1024.0,
                });
            }
            EntityEvent::Smoke => {
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::SmokePlume,
                    origin,
                    direction_or_end: Vec3::Z,
                    scale: 2.0,
                    color: [0.75, 0.75, 0.75, 0.85],
                    duration_ms: 3000,
                });
            }
            EntityEvent::Spark | EntityEvent::SparksElectric => {
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::ImpactSparks,
                    origin,
                    direction_or_end: decode_byte_dir(parm),
                    scale: 1.0,
                    color: [1.0, 0.88, 0.45, 1.0],
                    duration_ms: 250,
                });
            }
            EntityEvent::Obituary => {
                let victim = ent.other_entity_num;
                let attacker = ent.other_entity_num2;
                let means = MeansOfDeath::from_i32(parm);
                let victim_name = ctx
                    .players
                    .get(&victim)
                    .map(|p| p.clean_name.clone())
                    .unwrap_or_else(|| format!("Player {victim}"));
                let is_world = !(0..64).contains(&attacker);
                let is_suicide = !is_world && attacker == victim;
                let attacker_client_num = if is_world { None } else { Some(attacker) };
                let attacker_name = attacker_client_num.map(|a| {
                    ctx.players
                        .get(&a)
                        .map(|p| p.clean_name.clone())
                        .unwrap_or_else(|| format!("Player {a}"))
                });

                // The HUD renders obituary popups from the kill feed (no separate alert).
                out.kill_feed.push(CGameKillFeedEntry {
                    timestamp_ms: ctx.server_time_ms,
                    attacker_client_num,
                    attacker_name,
                    victim_client_num: victim,
                    victim_name,
                    means_of_death: means,
                    is_suicide,
                    // `deathType = ent->loopSound ? PM_DEATH_HEADSHOT : PM_DEATH`.
                    headshot: ent.loop_sound != 0,
                    weapon: WeaponId::from_i32(ent.weapon).unwrap_or_default(),
                });
            }
            // Combat & weapon feedback.
            EntityEvent::WeapOverheat => {
                let weapon = WeaponId::from_i32(ent.weapon).unwrap_or(WeaponId::MobileMg42);
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: overheat_sound_path(weapon).to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.9,
                    max_distance: 768.0,
                });
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::SmokePlume,
                    origin,
                    direction_or_end: Vec3::Z,
                    scale: 0.4,
                    color: [0.85, 0.85, 0.85, 0.65],
                    duration_ms: 900,
                });
            }
            EntityEvent::ChangeWeapon | EntityEvent::ChangeWeapon2 => {
                let weapon = WeaponId::from_i32(ent.weapon).unwrap_or(WeaponId::None);
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: weapon_switch_sound_path(weapon).to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.65,
                    max_distance: 384.0,
                });
            }
            EntityEvent::GunSparks => {
                let dir = if ent.angles2.length_squared() > 0.0 {
                    ent.angles2.normalize_or_zero()
                } else {
                    decode_byte_dir(parm)
                };
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::ImpactSparks,
                    origin,
                    direction_or_end: dir,
                    scale: 0.9,
                    color: [1.0, 0.85, 0.35, 1.0],
                    duration_ms: 220,
                });
            }
            EntityEvent::FlamethrowerEffect => {
                let dir = if ent.angles2.length_squared() > 0.0 {
                    ent.angles2.normalize_or_zero()
                } else {
                    Vec3::X
                };
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::FlameStream,
                    origin,
                    direction_or_end: dir,
                    scale: 1.2,
                    color: [1.0, 0.55, 0.15, 0.95],
                    duration_ms: 350,
                });
                out.lights.push(CGameLightEvent {
                    origin,
                    color: [1.0, 0.55, 0.15],
                    radius: 220.0,
                    duration_ms: 140,
                });
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/weapons/flamethrower/flame_burn.wav".to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.75,
                    max_distance: 896.0,
                });
            }
            EntityEvent::Spinup => {
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/weapons/rocket/rocket_charge.wav".to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.85,
                    max_distance: 768.0,
                });
            }
            EntityEvent::FireWeaponAaGun => {
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/maps/gun_fire.wav".to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 1.0,
                    max_distance: 3200.0,
                });
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::MuzzleFlash,
                    origin,
                    direction_or_end: Vec3::X,
                    scale: 1.6,
                    color: [1.0, 0.82, 0.4, 1.0],
                    duration_ms: 85,
                });
                out.lights.push(CGameLightEvent {
                    origin,
                    color: [1.0, 0.72, 0.3],
                    radius: 280.0,
                    duration_ms: 90,
                });
            }
            EntityEvent::Mg42Fixed => {
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/world/build.wav".to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.85,
                    max_distance: 768.0,
                });
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::ImpactSparks,
                    origin,
                    direction_or_end: Vec3::Z,
                    scale: 0.7,
                    color: [1.0, 0.85, 0.4, 1.0],
                    duration_ms: 200,
                });
            }
            EntityEvent::MortarEfx => {
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/weapons/mortar/mortar_fire.wav".to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 1.0,
                    max_distance: 2560.0,
                });
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::MuzzleFlash,
                    origin,
                    direction_or_end: Vec3::Z,
                    scale: 1.6,
                    color: [1.0, 0.75, 0.35, 1.0],
                    duration_ms: 120,
                });
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::SmokePlume,
                    origin,
                    direction_or_end: Vec3::Z,
                    scale: 1.2,
                    color: [0.8, 0.8, 0.8, 0.75],
                    duration_ms: 1400,
                });
                out.lights.push(CGameLightEvent {
                    origin,
                    color: [1.0, 0.7, 0.3],
                    radius: 260.0,
                    duration_ms: 120,
                });
            }
            EntityEvent::PlayerHit => {
                let headshot = parm == 2;
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::BloodImpact,
                    origin,
                    direction_or_end: Vec3::Z,
                    scale: if headshot { 1.3 } else { 1.0 },
                    color: [0.7, 0.05, 0.05, 0.95],
                    duration_ms: 250,
                });
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/weapons/impact/flesh1.wav".to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: if headshot { 0.85 } else { 0.7 },
                    max_distance: 512.0,
                });
                out.decals.push(CGameDecalEvent {
                    kind: DecalKind::BloodSplatter,
                    origin,
                    normal: Vec3::Z,
                    radius: if headshot { 14.0 } else { 9.0 },
                });
            }
            EntityEvent::PlayerRevive => {
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/misc/vo_revive.wav".to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.9,
                    max_distance: 768.0,
                });
            }
            EntityEvent::LoseHat => {
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/weapons/impact/metal1.wav".to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.85,
                    max_distance: 640.0,
                });
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::ImpactSparks,
                    origin,
                    direction_or_end: decode_byte_dir(parm),
                    scale: 0.7,
                    color: [1.0, 0.9, 0.5, 1.0],
                    duration_ms: 220,
                });
            }
            EntityEvent::Shake | EntityEvent::RumbleEfx => {
                // Camera shake / rumble is queued by `note_entity_event` into `shake_log` and
                // consumed by `ViewState::on_shake_event` in `CGameRuntime::tick_frame`.
            }
            // Class / team / objective cues.
            EntityEvent::MedicCall => {
                let axis = ent.team_num == 1 || parm == 1;
                let sound_path = if axis {
                    "sound/chat/axis/medic.wav"
                } else {
                    "sound/chat/allies/medic.wav"
                };
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: sound_path.to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.9,
                    max_distance: 1024.0,
                });
            }
            EntityEvent::DisguiseSound => {
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/misc/body_pickup.wav".to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.85,
                    max_distance: 640.0,
                });
            }
            EntityEvent::BuildDecayedSound => {
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/world/boardbreak.wav".to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.85,
                    max_distance: 1024.0,
                });
            }
            EntityEvent::ShoveSound => {
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/misc/bag_toss.wav".to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.85,
                    max_distance: 512.0,
                });
            }
            EntityEvent::AlertSpeaker => {
                if let Ok(speaker_index) = usize::try_from(ent.other_entity_num) {
                    let action = match ent.other_entity_num2 {
                        1 => ScriptSpeakerAction::Off,
                        2 => ScriptSpeakerAction::On,
                        _ => ScriptSpeakerAction::Toggle,
                    };
                    out.audio.push(CGameAudioEvent::AlertSpeaker {
                        speaker_index,
                        action,
                    });
                }
            }
            EntityEvent::PopupMessage => {
                let icon = PopupIcon::from_i32(parm).unwrap_or(PopupIcon::Message);
                let (message, sound) = popup_message_details(icon);
                out.alerts.push(CGameHudAlert {
                    channel: HudAlertChannel::Popup,
                    message: message.to_owned(),
                    team: None,
                    duration_ms: 4000,
                    icon: Some(icon),
                });
                if let Some(sound_path) = sound {
                    out.audio.push(CGameAudioEvent::Spatial {
                        sound_path: sound_path.to_owned(),
                        origin,
                        entity_num: Some(ent.number),
                        volume: 0.8,
                        max_distance: 512.0,
                    });
                }
            }
            EntityEvent::ArtyMessage => {
                let message = match parm {
                    0 => "Firing for effect!",
                    1 => "Insufficient fire support.",
                    2 => "Aborting fire mission.",
                    _ => "Artillery strike requested.",
                };
                out.alerts.push(CGameHudAlert {
                    channel: HudAlertChannel::Popup,
                    message: message.to_owned(),
                    team: None,
                    duration_ms: 4000,
                    icon: Some(PopupIcon::Announce),
                });
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/world/radio_static_01.wav".to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.7,
                    max_distance: 512.0,
                });
            }
            EntityEvent::AirstrikeMessage => {
                let message = match parm {
                    0 => "Aborting air strike.",
                    1 => "Insufficient fire support.",
                    2 => "Air strike on the way!",
                    _ => "Air strike requested.",
                };
                out.alerts.push(CGameHudAlert {
                    channel: HudAlertChannel::Popup,
                    message: message.to_owned(),
                    team: None,
                    duration_ms: 4000,
                    icon: Some(PopupIcon::Announce),
                });
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/world/radio_static_02.wav".to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.7,
                    max_distance: 512.0,
                });
            }
            EntityEvent::FlagIndicator => {
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/world/flag.wav".to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.85,
                    max_distance: 1024.0,
                });
                out.alerts.push(CGameHudAlert {
                    channel: HudAlertChannel::Objective,
                    message: "Objective flag status updated".to_owned(),
                    team: None,
                    duration_ms: 3000,
                    icon: Some(PopupIcon::Objective),
                });
            }
            EntityEvent::MissileFalling => {
                let sound_path = match WeaponId::from_i32(ent.weapon) {
                    Some(
                        WeaponId::Mortar
                        | WeaponId::MortarSet
                        | WeaponId::Mortar2
                        | WeaponId::Mortar2Set
                        | WeaponId::MapMortar,
                    ) => "sound/weapons/mortar/mortar_fly.wav",
                    _ => "sound/weapons/artillery/artillery_fly_1.wav",
                };
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: sound_path.to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.95,
                    max_distance: 2560.0,
                });
            }
            // World effects & footsteps.
            EntityEvent::FxSound => {
                let sound_path = fx_sound_path(parm, ctx.sound_table);
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path,
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.9,
                    max_distance: 1536.0,
                });
            }
            EntityEvent::Explode => {
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::Explosion,
                    origin,
                    direction_or_end: Vec3::Z,
                    scale: 1.8,
                    color: [1.0, 0.65, 0.2, 1.0],
                    duration_ms: 750,
                });
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::SmokePlume,
                    origin,
                    direction_or_end: Vec3::Z,
                    scale: 2.0,
                    color: [0.55, 0.55, 0.55, 0.85],
                    duration_ms: 2500,
                });
                out.decals.push(CGameDecalEvent {
                    kind: DecalKind::BlastScorch,
                    origin,
                    normal: Vec3::Z,
                    radius: 48.0,
                });
                out.lights.push(CGameLightEvent {
                    origin,
                    color: [1.0, 0.55, 0.18],
                    radius: 420.0,
                    duration_ms: 320,
                });
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/maps/expl_med.wav".to_owned(),
                    origin,
                    entity_num: None,
                    volume: 1.0,
                    max_distance: 3200.0,
                });
            }
            EntityEvent::Rubble => {
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::MortarBlast,
                    origin,
                    direction_or_end: decode_byte_dir(parm),
                    scale: 1.3,
                    color: [0.65, 0.6, 0.52, 0.9],
                    duration_ms: 700,
                });
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/world/debris1.wav".to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.9,
                    max_distance: 1536.0,
                });
            }
            EntityEvent::Debris => {
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::ImpactSparks,
                    origin,
                    direction_or_end: decode_byte_dir(parm),
                    scale: 1.4,
                    color: [0.72, 0.66, 0.56, 0.95],
                    duration_ms: 550,
                });
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/world/debris2.wav".to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.85,
                    max_distance: 1280.0,
                });
            }
            EntityEvent::Shard => {
                let sound_path = match ent.other_entity_num2 {
                    0 => "sound/world/boardbreak.wav",
                    2 => "sound/world/metalbreak.wav",
                    _ => "sound/world/glassbreak1.wav",
                };
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::ImpactSparks,
                    origin,
                    direction_or_end: decode_byte_dir(parm),
                    scale: 1.1,
                    color: [0.85, 0.92, 1.0, 0.9],
                    duration_ms: 400,
                });
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: sound_path.to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.85,
                    max_distance: 1024.0,
                });
            }
            EntityEvent::Junk => {
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::ImpactSparks,
                    origin,
                    direction_or_end: decode_byte_dir(parm),
                    scale: 1.0,
                    color: [0.65, 0.62, 0.58, 0.95],
                    duration_ms: 450,
                });
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/world/debris3.wav".to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.8,
                    max_distance: 1024.0,
                });
            }
            EntityEvent::Effect => {
                // `CG_Effect`: `eventParm` carries the `target_effect` spawnflags, not a dir.
                push_target_effect(parm, ent, origin, ctx.target_effect, out);
            }
            EntityEvent::Emitter => {
                let dir = if ent.angles2.length_squared() > 0.0 {
                    ent.angles2.normalize_or_zero()
                } else {
                    Vec3::Z
                };
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::SmokePlume,
                    origin,
                    direction_or_end: dir,
                    scale: 1.1,
                    color: [0.85, 0.85, 0.85, 0.7],
                    duration_ms: 1200,
                });
            }
            EntityEvent::OilParticles => {
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::WaterSplash,
                    origin,
                    direction_or_end: decode_byte_dir(parm),
                    scale: 0.8,
                    color: [0.12, 0.1, 0.08, 0.9],
                    duration_ms: 500,
                });
            }
            EntityEvent::OilSlick => {
                out.decals.push(CGameDecalEvent {
                    kind: DecalKind::BlastScorch,
                    origin,
                    normal: Vec3::Z,
                    radius: 32.0,
                });
            }
            EntityEvent::OilSlickRemove => {
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::SmokePlume,
                    origin,
                    direction_or_end: Vec3::Z,
                    scale: 0.5,
                    color: [0.25, 0.22, 0.2, 0.45],
                    duration_ms: 600,
                });
            }
            EntityEvent::SnowFlurry => {
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::SmokePlume,
                    origin,
                    direction_or_end: Vec3::Z,
                    scale: 1.4,
                    color: [0.95, 0.97, 1.0, 0.75],
                    duration_ms: 1200,
                });
            }
            EntityEvent::Dust => {
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::SmokePlume,
                    origin,
                    direction_or_end: decode_byte_dir(parm),
                    scale: 1.3,
                    color: [0.78, 0.72, 0.62, 0.7],
                    duration_ms: 1100,
                });
            }
            EntityEvent::BodyDp => {
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/player/land_hurt.wav".to_owned(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.65,
                    max_distance: 512.0,
                });
                out.decals.push(CGameDecalEvent {
                    kind: DecalKind::BloodSplatter,
                    origin,
                    normal: Vec3::Z,
                    radius: 18.0,
                });
            }
            EntityEvent::Step4 | EntityEvent::Step8 | EntityEvent::Step12 | EntityEvent::Step16 => {
                // Silent: footsteps come from `EV_FOOTSTEP` with the surface; the step only
                // smooths the predicted client's view ([`EntityEvent::view_height_event`]).
            }
            EntityEvent::Unknown(_) => {}
            // Vanilla-only events without a ported effect: decoded (so they never show up as
            // unknown or as a look-alike event) and traced.
            EntityEvent::Jump
            | EntityEvent::ItemRespawn
            | EntityEvent::ItemPop
            | EntityEvent::PlayerTeleportIn
            | EntityEvent::PlayerTeleportOut
            | EntityEvent::Venom
            | EntityEvent::CrouchPain
            | EntityEvent::Death1
            | EntityEvent::Death2
            | EntityEvent::Death3
            | EntityEvent::PowerupQuad
            | EntityEvent::PowerupBattlesuit
            | EntityEvent::PowerupRegen
            | EntityEvent::DebugLine
            | EntityEvent::StopLoopingSound
            | EntityEvent::Taunt
            | EntityEvent::SnowOn
            | EntityEvent::SnowOff
            | EntityEvent::SpitHit
            | EntityEvent::SpitMiss
            | EntityEvent::Mg42Efx
            | EntityEvent::Flakgun1
            | EntityEvent::Flakgun2
            | EntityEvent::Flakgun3
            | EntityEvent::Flakgun4
            | EntityEvent::Exert1
            | EntityEvent::Exert2
            | EntityEvent::Exert3
            | EntityEvent::Concussive
            | EntityEvent::Popup
            | EntityEvent::PopupBook
            | EntityEvent::GivePage
            | EntityEvent::Mg42BulletHitFlesh
            | EntityEvent::Mg42BulletHitWall => {
                tracing::trace!(
                    target: "cg_events",
                    ?event,
                    parm,
                    entity = ent.number,
                    "vanilla-only event"
                );
            }
        }
    }
}

fn overheat_sound_path(weapon: WeaponId) -> &'static str {
    match weapon {
        WeaponId::Sten => "sound/weapons/sten/sten_heat.wav",
        WeaponId::MobileBrowning | WeaponId::MobileBrowningSet => {
            "sound/weapons/browning/browning_heat.wav"
        }
        _ => "sound/weapons/mg42/mg42_heat.wav",
    }
}

fn weapon_switch_sound_path(weapon: WeaponId) -> &'static str {
    match weapon {
        WeaponId::SilencedLuger
        | WeaponId::SilencedColt
        | WeaponId::AkimboSilencedLuger
        | WeaponId::AkimboSilencedColt => "sound/weapons/misc/silence_on.wav",
        WeaponId::MortarSet | WeaponId::Mortar2Set => "sound/weapons/mortar/mortar_on.wav",
        WeaponId::Gpg40 => "sound/weapons/k43/k43_grenade_on.wav",
        WeaponId::M7 => "sound/weapons/garand/m1_grenade_on.wav",
        _ => "sound/weapons/misc/change.wav",
    }
}

fn fx_sound_path(parm: i32, sound_table: &BTreeMap<usize, String>) -> String {
    match parm {
        0 | 6 => "sound/world/boardbreak.wav".to_owned(),
        1 => "sound/world/glassbreak1.wav".to_owned(),
        2 => "sound/world/metalbreak.wav".to_owned(),
        3 => "sound/player/gib.wav".to_owned(),
        4 => "sound/world/debris1.wav".to_owned(),
        5 => "sound/world/debris2.wav".to_owned(),
        other => usize::try_from(other)
            .ok()
            .and_then(|idx| sound_table.get(&idx))
            .cloned()
            .unwrap_or_else(|| "sound/world/debris.wav".to_owned()),
    }
}

fn popup_message_details(icon: PopupIcon) -> (&'static str, Option<&'static str>) {
    match icon {
        PopupIcon::Dynamite => ("Dynamite event", None),
        PopupIcon::Construction => ("Construction update", None),
        PopupIcon::Mines => ("Landmine warning", None),
        PopupIcon::Death | PopupIcon::DeathHeadshot => ("Player eliminated", None),
        PopupIcon::Objective => ("Objective updated", None),
        PopupIcon::Destruction => ("Objective destroyed", None),
        PopupIcon::Team => ("Team notification", None),
        PopupIcon::AmmoPickup => ("Picked up ammo", Some("sound/misc/am_pkup.wav")),
        PopupIcon::HealthPickup => ("Picked up health", Some("sound/misc/health_pickup.wav")),
        PopupIcon::WeaponPickup => ("Picked up weapon", Some("sound/misc/w_pkup.wav")),
        PopupIcon::Connect => ("Player connected", None),
        PopupIcon::Disconnect => ("Player disconnected", None),
        PopupIcon::Announce => ("Announcement", None),
        PopupIcon::Message => ("Message", None),
    }
}

/// `target_effect` spawnflag: fire (`CG_MissileHitWall(WP_DYNAMITE)`, nothing else).
const TARGET_EFFECT_FIRE: i32 = 1;
/// `target_effect` spawnflag: explosion sprite, sound and burn mark.
const TARGET_EFFECT_EXPLODE: i32 = 2;
/// `target_effect` spawnflags forcing the black smoke puffs (`eventParm & 7`).
const TARGET_EFFECT_SMOKE_MASK: i32 = 7;
/// `target_effect` spawnflag: rubble (`CG_Explode` with the `CS_TARGETEFFECT` shader).
const TARGET_EFFECT_RUBBLE: i32 = 8;
/// `target_effect` spawnflag: gore.
const TARGET_EFFECT_GORE: i32 = 16;
/// `target_effect` spawnflag: debris trails (`CG_AddDebris`).
const TARGET_EFFECT_DEBRIS: i32 = 64;

/// Debris material of `CG_Explodef` (`FXTYPE_*` in `bg_public.h`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DebrisMaterial {
    /// `FXTYPE_WOOD`.
    Wood,
    /// `FXTYPE_GLASS`.
    Glass,
    /// `FXTYPE_METAL`.
    Metal,
    /// `FXTYPE_GIBS`.
    Gibs,
    /// `FXTYPE_BRICK`.
    Brick,
    /// `FXTYPE_STONE`.
    Stone,
    /// `FXTYPE_FABRIC`.
    Fabric,
}

impl DebrisMaterial {
    /// Material of an `FXTYPE_*` value (`target_effect` / `func_explosive` `type`, networked in
    /// `frame`); out-of-range values are wood, the `FXTYPE_WOOD = 0` default.
    #[must_use]
    pub const fn from_fx_type(fx_type: i32) -> Self {
        match fx_type {
            1 => Self::Glass,
            2 => Self::Metal,
            3 => Self::Gibs,
            4 => Self::Brick,
            5 => Self::Stone,
            6 => Self::Fabric,
            _ => Self::Wood,
        }
    }

    /// Material a debris shader name (`CS_TARGETEFFECT`, `textures/<name>`) depicts, from the
    /// stock texture-folder / name keywords; `None` when the name says nothing about it.
    #[must_use]
    pub fn from_shader_name(name: &str) -> Option<Self> {
        let name = name.trim().to_ascii_lowercase();
        if name.is_empty() {
            return None;
        }
        const KEYWORDS: [(&str, DebrisMaterial); 18] = [
            ("glass", DebrisMaterial::Glass),
            ("window", DebrisMaterial::Glass),
            ("wood", DebrisMaterial::Wood),
            ("plank", DebrisMaterial::Wood),
            ("crate", DebrisMaterial::Wood),
            ("metal", DebrisMaterial::Metal),
            ("steel", DebrisMaterial::Metal),
            ("iron", DebrisMaterial::Metal),
            ("rust", DebrisMaterial::Metal),
            ("brick", DebrisMaterial::Brick),
            ("stone", DebrisMaterial::Stone),
            ("rock", DebrisMaterial::Stone),
            ("rubble", DebrisMaterial::Stone),
            ("concrete", DebrisMaterial::Stone),
            ("plaster", DebrisMaterial::Stone),
            ("fabric", DebrisMaterial::Fabric),
            ("cloth", DebrisMaterial::Fabric),
            ("canvas", DebrisMaterial::Fabric),
        ];
        KEYWORDS
            .iter()
            .find(|(keyword, _)| name.contains(keyword))
            .map(|&(_, material)| material)
    }

    /// Debris material of an `EV_EFFECT` rubble burst: the `CS_TARGETEFFECT` shader (which
    /// retextures the debris in `CG_Explode`) when it names a material, else `fx_type`.
    #[must_use]
    pub fn for_target_effect(shader: &str, fx_type: i32) -> Self {
        Self::from_shader_name(shader).unwrap_or_else(|| Self::from_fx_type(fx_type))
    }

    /// RGBA tint of this material's debris particles.
    #[must_use]
    pub const fn tint(self) -> [f32; 4] {
        match self {
            Self::Wood => [0.55, 0.4, 0.24, 1.0],
            Self::Glass => [0.85, 0.92, 1.0, 0.7],
            Self::Metal => [0.6, 0.62, 0.66, 1.0],
            Self::Gibs => [0.5, 0.05, 0.04, 1.0],
            Self::Brick => [0.62, 0.3, 0.22, 1.0],
            Self::Stone => [0.62, 0.6, 0.56, 1.0],
            Self::Fabric => [0.55, 0.5, 0.42, 1.0],
        }
    }

    /// Break / bounce sound of this material's debris (`LEBS_*` stand-in).
    #[must_use]
    pub const fn sound(self) -> &'static str {
        match self {
            Self::Wood | Self::Fabric => "sound/world/boardbreak.wav",
            Self::Glass => "sound/world/glassbreak1.wav",
            Self::Metal => "sound/world/metalbreak.wav",
            Self::Gibs => "sound/player/gib.wav",
            Self::Brick | Self::Stone => "sound/world/debris1.wav",
        }
    }
}

/// `CG_Effect` (`EV_EFFECT` from `target_effect` / `G_Script` effects): `flags` are the
/// entity's spawnflags; `shader` is `CS_TARGETEFFECT`, the debris shader of rubble bursts.
fn push_target_effect(
    flags: i32,
    ent: &EntityState,
    origin: Vec3,
    shader: &str,
    out: &mut CGameOutput,
) {
    // `VectorSet(dir, 0, 0, 1)`: every effect goes straight up.
    let up = Vec3::Z;
    if flags & TARGET_EFFECT_FIRE != 0 {
        // `CG_MissileHitWall(WP_DYNAMITE, ...)` and nothing else.
        out.vfx.push(CGameVfxEvent {
            kind: VfxKind::Explosion,
            origin,
            direction_or_end: up,
            scale: 2.0,
            color: [1.0, 0.65, 0.2, 1.0],
            duration_ms: 800,
        });
        out.decals.push(CGameDecalEvent {
            kind: DecalKind::BlastScorch,
            origin,
            normal: up,
            radius: 64.0,
        });
        out.lights.push(CGameLightEvent {
            origin,
            color: [1.0, 0.55, 0.18],
            radius: 450.0,
            duration_ms: 350,
        });
        out.audio.push(CGameAudioEvent::Spatial {
            sound_path: "sound/weapons/dynamite/dynamite_expl.wav".to_owned(),
            origin,
            entity_num: None,
            volume: 1.0,
            max_distance: 3200.0,
        });
        return;
    }
    if flags & TARGET_EFFECT_SMOKE_MASK != 0 {
        // Five `blacksmokeanim` puffs rising for ~3.5 s.
        out.vfx.push(CGameVfxEvent {
            kind: VfxKind::SmokePlume,
            origin: origin + up * 64.0,
            direction_or_end: up,
            scale: 1.6,
            color: [0.12, 0.12, 0.12, 0.85],
            duration_ms: 3500,
        });
    }
    if flags & TARGET_EFFECT_EXPLODE != 0 {
        out.vfx.push(CGameVfxEvent {
            kind: VfxKind::Explosion,
            origin: origin + up * 16.0,
            direction_or_end: up,
            scale: 1.6,
            color: [1.0, 0.65, 0.2, 1.0],
            duration_ms: 500,
        });
        out.decals.push(CGameDecalEvent {
            kind: DecalKind::BlastScorch,
            origin,
            normal: up,
            radius: 64.0,
        });
        out.lights.push(CGameLightEvent {
            origin,
            color: [1.0, 0.55, 0.18],
            radius: 380.0,
            duration_ms: 300,
        });
        out.audio.push(CGameAudioEvent::Spatial {
            sound_path: "sound/weapons/rocket/rocket_expl.wav".to_owned(),
            origin,
            entity_num: None,
            volume: 1.0,
            max_distance: 3200.0,
        });
    }
    if flags & TARGET_EFFECT_RUBBLE != 0 {
        // `CG_Explode(cent, origin, angles2 or 0, CS_TARGETEFFECT shader)`: the shader
        // retextures the debris, so it picks the material of the burst here.
        let material = DebrisMaterial::for_target_effect(shader, ent.frame);
        let dir = ent.angles2.normalize_or_zero();
        let dir = if dir == Vec3::ZERO { up } else { dir };
        // `CG_Explodef` piece counts grow with `density` (the entity's health / mass).
        let mass = ent.density.max(0) as f32;
        out.vfx.push(CGameVfxEvent {
            kind: VfxKind::MortarBlast,
            origin,
            direction_or_end: dir,
            scale: (1.0 + mass / 250.0).clamp(1.0, 3.0),
            color: material.tint(),
            duration_ms: 700,
        });
        out.vfx.push(CGameVfxEvent {
            kind: VfxKind::ImpactSparks,
            origin,
            direction_or_end: dir,
            scale: (1.0 + mass / 100.0).clamp(1.0, 2.5),
            color: material.tint(),
            duration_ms: 550,
        });
        // `dl_intensity = 0`: no explosion sound, only the pieces' material bounce sounds.
        out.audio.push(CGameAudioEvent::Spatial {
            sound_path: material.sound().to_owned(),
            origin,
            entity_num: None,
            volume: 0.6,
            max_distance: 1280.0,
        });
    }
    if flags & TARGET_EFFECT_GORE != 0 {
        out.vfx.push(CGameVfxEvent {
            kind: VfxKind::Gibs,
            origin,
            direction_or_end: up,
            scale: 0.6,
            color: [0.5, 0.05, 0.04, 1.0],
            duration_ms: 5000,
        });
    }
    if flags & TARGET_EFFECT_DEBRIS != 0 {
        out.vfx.push(CGameVfxEvent {
            kind: VfxKind::ImpactSparks,
            origin,
            direction_or_end: up,
            scale: 1.2,
            color: [0.1, 0.1, 0.1, 0.9],
            duration_ms: 1400,
        });
    }
}

/// Decode an id Tech 3 8-bit `ByteToDir` normal index into a unit vector (simplified Fibonacci
/// hemisphere fallback when not using the 162-entry Quake normal table).
#[must_use]
pub fn decode_byte_dir(dir_byte: i32) -> Vec3 {
    let idx = (dir_byte & 0xff) as u8;
    match idx {
        0 => Vec3::Z,
        1 => -Vec3::Z,
        2 => Vec3::X,
        3 => -Vec3::X,
        4 => Vec3::Y,
        5 => -Vec3::Y,
        _ => {
            let t = f32::from(idx) * 2.399_963_2;
            let z = 1.0 - (f32::from(idx) / 255.0) * 2.0;
            let r = (1.0 - z * z).max(0.0).sqrt();
            Vec3::new(r * t.cos(), r * t.sin(), z).normalize_or_zero()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classes::{PlayerClass, SK_NUM_SKILLS, Team};

    fn test_player(client_num: i32, name: &str) -> PlayerInfo {
        PlayerInfo {
            client_num,
            name: name.to_owned(),
            clean_name: name.to_owned(),
            team: Team::Allies,
            class: PlayerClass::Soldier,
            latched_class: PlayerClass::Soldier,
            weapon: WeaponId::None,
            latched_weapon: WeaponId::None,
            rank: 0,
            medals: 0,
            skill_levels: [0; SK_NUM_SKILLS],
            score: 0,
            ping: 0,
            disguised_name: None,
            disguised_rank: 0,
            fireteam_id: None,
        }
    }

    #[test]
    fn event_dispatcher_decodes_combat_sound_and_obituary_without_duplicates() {
        let mut dispatcher = EventDispatcher::new();
        let mut sound_table = BTreeMap::new();
        sound_table.insert(5, "sound/vo/axis/hq_dynamite_planted.wav".to_owned());
        let mut players = BTreeMap::new();
        players.insert(1, test_player(1, "Hans"));
        players.insert(2, test_player(2, "Ryan"));
        let ctx = EventContext {
            sound_table: &sound_table,
            players: &players,
            server_time_ms: 12_000,
            target_effect: "",
        };

        // 1. Fire weapon + global sound + obituary in entity event ring.
        let mut ent = EntityState {
            number: 1,
            weapon: WeaponId::Mp40.as_i32(),
            other_entity_num: 2,
            other_entity_num2: 1,
            event: EntityEvent::FireWeapon.as_raw() | 0x100,
            event_sequence: 3,
            ..EntityState::default()
        };
        ent.events[0] = EntityEvent::GlobalSound.as_raw();
        ent.event_parms[0] = 5;
        ent.events[1] = EntityEvent::Obituary.as_raw();
        ent.event_parms[1] = MeansOfDeath::Mp40.as_i32(); // MOD_MP40 = 8
        ent.events[2] = EntityEvent::MortarImpact.as_raw();
        ent.event_parms[2] = 0;

        let mut out = CGameOutput::new();
        dispatcher.dispatch_entity_events(&ent, Vec3::new(10.0, 20.0, 30.0), &ctx, &mut out);

        assert!(out.audio.len() >= 3);
        assert!(out.vfx.iter().any(|v| v.kind == VfxKind::MuzzleFlash));
        assert!(out.vfx.iter().any(|v| v.kind == VfxKind::MortarBlast));
        assert!(out.decals.iter().any(|d| d.kind == DecalKind::BlastScorch));
        assert!(out.lights.len() >= 2);
        assert_eq!(out.kill_feed.len(), 1);
        assert_eq!(out.kill_feed[0].attacker_name.as_deref(), Some("Hans"));
        assert_eq!(out.kill_feed[0].victim_name, "Ryan");
        assert_eq!(out.kill_feed[0].means_of_death, MeansOfDeath::Mp40);
        assert!(!out.kill_feed[0].headshot);
        assert_eq!(out.kill_feed[0].weapon, WeaponId::Mp40);

        // 2. Re-dispatching identical snapshot state emits zero duplicate events!
        let mut out_dup = CGameOutput::new();
        dispatcher.dispatch_entity_events(&ent, Vec3::new(10.0, 20.0, 30.0), &ctx, &mut out_dup);
        assert!(out_dup.is_empty());
    }

    fn names_ctx<'a>(
        sound_table: &'a BTreeMap<usize, String>,
        players: &'a BTreeMap<i32, PlayerInfo>,
    ) -> EventContext<'a> {
        EventContext {
            sound_table,
            players,
            server_time_ms: 34_000,
            target_effect: "",
        }
    }

    #[test]
    fn ev_fire_weapon_39_routes_to_weapon_fire_sound() {
        assert_eq!(EntityEvent::from_raw(39), EntityEvent::FireWeapon);
        // Toggle bits must not affect decoding.
        assert_eq!(EntityEvent::from_raw(39 | 0x200), EntityEvent::FireWeapon);

        let sounds = BTreeMap::new();
        let players = BTreeMap::new();
        let ctx = names_ctx(&sounds, &players);
        let mut dispatcher = EventDispatcher::new();
        let ent = EntityState {
            number: 7,
            weapon: WeaponId::Thompson.as_i32(),
            event: 39 | 0x100,
            ..EntityState::default()
        };
        let mut out = CGameOutput::new();
        dispatcher.dispatch_entity_events(&ent, Vec3::ZERO, &ctx, &mut out);

        let expected = WeaponId::Thompson.def().fire_sound_path;
        assert!(!expected.is_empty());
        assert!(out.audio.iter().any(|a| matches!(
            a,
            CGameAudioEvent::Spatial { sound_path, entity_num: Some(7), .. } if sound_path == expected
        )));
        assert!(out.vfx.iter().any(|v| v.kind == VfxKind::MuzzleFlash));
    }

    #[test]
    fn ev_obituary_temp_entity_decodes_victim_attacker_and_mod() {
        // Synthetic `G_TempEntity(EV_OBITUARY)` as etlded sends it (g_combat.c `player_die`):
        // eType = ET_EVENTS + EV_OBITUARY, otherEntityNum = victim, otherEntityNum2 = attacker,
        // eventParm = meansOfDeath_t.
        let sounds = BTreeMap::new();
        let mut players = BTreeMap::new();
        players.insert(3, test_player(3, "Victim"));
        players.insert(9, test_player(9, "Attacker"));
        let ctx = names_ctx(&sounds, &players);

        // EV_OBITUARY is 68 on ET:Legacy and 70 on vanilla (after EV_JUMP and EV_VENOM).
        for (profile, et_events, obituary) in [
            (ProtocolProfile::EtLegacy, ET_EVENTS_LEGACY, 68),
            (ProtocolProfile::Et260b, ET_EVENTS_ETMAIN, 70),
        ] {
            let mut dispatcher = EventDispatcher::with_profile(profile);
            let ent = EntityState {
                number: 200,
                e_type: et_events + obituary,
                other_entity_num: 3,
                other_entity_num2: 9,
                event_parm: 50, // MOD_K43
                loop_sound: 1,  // headshot
                weapon: WeaponId::K43.as_i32(),
                ..EntityState::default()
            };
            let mut out = CGameOutput::new();
            dispatcher.dispatch_entity_events(&ent, Vec3::ZERO, &ctx, &mut out);

            assert_eq!(out.kill_feed.len(), 1, "{profile:?}");
            let kill = &out.kill_feed[0];
            assert_eq!(kill.victim_client_num, 3);
            assert_eq!(kill.victim_name, "Victim");
            assert_eq!(kill.attacker_client_num, Some(9));
            assert_eq!(kill.attacker_name.as_deref(), Some("Attacker"));
            assert_eq!(kill.means_of_death, MeansOfDeath::K43);
            assert_eq!(kill.means_of_death.reference_name(), Some("MOD_K43"));
            assert_eq!(kill.means_of_death.display_name(), "K43");
            assert!(!kill.is_suicide);
            assert_eq!(kill.timestamp_ms, 34_000);
            assert!(kill.headshot);
            assert_eq!(kill.weapon, WeaponId::K43);
            // The obituary is only reported through the kill feed, not as a popup alert.
            assert!(out.alerts.is_empty());

            // Temp events fire exactly once while the entity persists across snapshots.
            let mut dup = CGameOutput::new();
            dispatcher.dispatch_entity_events(&ent, Vec3::ZERO, &ctx, &mut dup);
            assert!(dup.is_empty());
        }
    }

    #[test]
    fn obituary_mod_values_follow_bg_public() {
        assert_eq!(MeansOfDeath::from_i32(1), MeansOfDeath::Machinegun);
        assert_eq!(MeansOfDeath::from_i32(5), MeansOfDeath::Knife);
        assert_eq!(MeansOfDeath::from_i32(8), MeansOfDeath::Mp40);
        assert_eq!(MeansOfDeath::from_i32(67), MeansOfDeath::Unknown(67));
        assert_eq!(MeansOfDeath::ALL.len(), 67); // MOD_NUM_MODS
    }

    #[test]
    fn protocol_profile_hook_limits_legacy_only_events() {
        assert_eq!(
            EntityEvent::from_raw_for_profile(129, ProtocolProfile::Et260b),
            EntityEvent::MedicCall
        );
        assert_eq!(
            EntityEvent::from_raw_for_profile(130, ProtocolProfile::Et260b),
            EntityEvent::Unknown(130)
        );
        // #306: vanilla shifts from EV_JUMP (24) on, and again after EV_VENOM (62).
        for (wire, ev) in [
            (23, EntityEvent::FallDmg50),
            (24, EntityEvent::Jump),
            (25, EntityEvent::WaterTouch),
            (40, EntityEvent::FireWeapon),
            (58, EntityEvent::BulletHitWall),
            (62, EntityEvent::Venom),
            (63, EntityEvent::Bullet),
            (69, EntityEvent::Death3),
            (70, EntityEvent::Obituary),
            (71, EntityEvent::StopStreamingSound),
            (126, EntityEvent::PopupMessage),
            (24 | EV_EVENT_BITS, EntityEvent::Jump),
        ] {
            assert_eq!(
                EntityEvent::from_raw_for_profile(wire, ProtocolProfile::Et260b),
                ev,
                "vanilla {wire}"
            );
        }
        // Vanilla-only events are unknown on ET:Legacy servers; the internal table keeps them.
        assert_eq!(
            EntityEvent::from_raw_for_profile(65, ProtocolProfile::EtLegacy),
            EntityEvent::Unknown(65)
        );
        assert_eq!(EntityEvent::from_raw(65), EntityEvent::Death1);
        assert_eq!(
            EntityEvent::internal_raw_from_wire(0x100 | 70, GameProfile::Etmain),
            0x100 | 68
        );
        assert_eq!(
            EntityEvent::internal_raw_from_wire(24, GameProfile::Etmain),
            EntityEvent::Jump.as_raw()
        );
        assert_eq!(
            EntityEvent::internal_raw_from_wire(70, GameProfile::Legacy),
            70
        );
        assert_eq!(
            EntityEvent::from_raw_for_profile(128, ProtocolProfile::EtLegacy),
            EntityEvent::ShoveSound
        );
        assert_eq!(
            EntityEvent::from_raw_for_profile(133, ProtocolProfile::EtLegacy),
            EntityEvent::PlayerRevive
        );
        assert_eq!(
            EntityEvent::from_raw_for_profile(134, ProtocolProfile::EtLegacy),
            EntityEvent::Unknown(134)
        );
    }

    fn window(seq: i32, events: [i32; MAX_PS_EVENTS]) -> PlayerEventWindow {
        PlayerEventWindow {
            client_num: 0,
            event_sequence: seq,
            events,
            event_parms: [0; MAX_PS_EVENTS],
        }
    }

    #[test]
    fn predictable_events_fire_once_and_reissue_server_corrections() {
        // Predicted footstep (seq 0) and landing (seq 1).
        let ops = window(0, [0; 4]);
        let ps = window(2, [1, 16, 0, 0]);
        let (ev, len) = check_playerstate_events(&ps, &ops);
        assert_eq!(&ev[..len], &[(0, 1, 0), (1, 16, 0)]);

        // Re-predicting the same commands from an older snapshot yields the same window:
        // nothing fires again.
        assert_eq!(check_playerstate_events(&ps, &ps).1, 0);

        // The server says seq 1 was a fall-damage landing instead: reissued once.
        let corrected = window(2, [1, 20, 0, 0]);
        let (ev, len) = check_playerstate_events(&corrected, &ps);
        assert_eq!(&ev[..len], &[(1, 20, 0)]);
        assert_eq!(check_playerstate_events(&corrected, &corrected).1, 0);
    }

    #[test]
    fn dispatcher_primes_on_first_state_and_counts_issued_events() {
        let sounds = BTreeMap::new();
        let players = BTreeMap::new();
        let ctx = EventContext {
            sound_table: &sounds,
            players: &players,
            server_time_ms: 0,
            target_effect: "",
        };
        let mut dispatcher = EventDispatcher::new();
        let mut ps = PlayerState {
            event_sequence: 3,
            events: [1, 1, 1, 0],
            ..PlayerState::default()
        };
        let mut out = CGameOutput::new();
        dispatcher.dispatch_player_events(&ps, &ctx, &mut out);
        assert_eq!(
            dispatcher.issued_player_event_count(),
            0,
            "first state only primes"
        );

        ps.event_sequence = 4;
        ps.events[3] = 16;
        dispatcher.dispatch_player_events(&ps, &ctx, &mut out);
        dispatcher.dispatch_player_events(&ps, &ctx, &mut out);
        assert_eq!(dispatcher.issued_player_event_count(), 1);
        assert_eq!(dispatcher.predictable_event(3), 16);
    }

    #[test]
    fn ev_effect_routes_target_effect_spawnflags_and_cs_targeteffect_debris() {
        let sounds = BTreeMap::new();
        let names = BTreeMap::new();
        let effect = |num: i32, flags: i32, frame: i32, shader: &str| {
            let ent = EntityState {
                number: num,
                e_type: ET_EVENTS_LEGACY + EntityEvent::Effect.as_raw(),
                event_parm: flags,
                frame,
                density: 100,
                ..EntityState::default()
            };
            let ctx = EventContext {
                target_effect: shader,
                ..names_ctx(&sounds, &names)
            };
            let mut out = CGameOutput::new();
            EventDispatcher::new().dispatch_entity_events(&ent, Vec3::ONE, &ctx, &mut out);
            out
        };
        let kinds = |out: &CGameOutput| out.vfx.iter().map(|v| v.kind).collect::<Vec<_>>();
        let sound = |out: &CGameOutput, path: &str| {
            out.audio.iter().any(
                |a| matches!(a, CGameAudioEvent::Spatial { sound_path, .. } if sound_path == path),
            )
        };

        // Fire: the dynamite explosion and nothing else, even with other flags set.
        let fire = effect(400, 1 | 8 | 16, 0, "");
        assert_eq!(kinds(&fire), vec![VfxKind::Explosion]);
        assert!(sound(&fire, "sound/weapons/dynamite/dynamite_expl.wav"));

        // Explode: forced black smoke, explosion, burn mark and the rocket explosion sound.
        let explode = effect(401, 2, 0, "");
        assert_eq!(
            kinds(&explode),
            vec![VfxKind::SmokePlume, VfxKind::Explosion]
        );
        assert!(explode.vfx.iter().all(|v| v.direction_or_end == Vec3::Z));
        assert!(
            explode
                .decals
                .iter()
                .any(|d| d.kind == DecalKind::BlastScorch)
        );
        assert!(sound(&explode, "sound/weapons/rocket/rocket_expl.wav"));

        // Rubble: `CS_TARGETEFFECT` picks the debris material over the `type` key...
        let glass = effect(402, 8, 5, "glass/window_c");
        assert_eq!(
            kinds(&glass),
            vec![VfxKind::MortarBlast, VfxKind::ImpactSparks]
        );
        assert!(
            glass
                .vfx
                .iter()
                .all(|v| v.color == DebrisMaterial::Glass.tint())
        );
        assert!(sound(&glass, "sound/world/glassbreak1.wav"));
        // ... and the `type` key (`frame`) applies without one.
        let stone = effect(403, 8, 5, "");
        assert!(
            stone
                .vfx
                .iter()
                .all(|v| v.color == DebrisMaterial::Stone.tint())
        );
        let unnamed = effect(404, 8, 2, "props/misc_a");
        assert!(
            unnamed
                .vfx
                .iter()
                .all(|v| v.color == DebrisMaterial::Metal.tint())
        );

        // Gore and debris trails; no flags, no effect.
        assert_eq!(kinds(&effect(405, 16, 0, "")), vec![VfxKind::Gibs]);
        assert_eq!(kinds(&effect(406, 64, 0, "")), vec![VfxKind::ImpactSparks]);
        assert!(effect(407, 0, 0, "wood").is_empty());

        assert_eq!(
            DebrisMaterial::from_shader_name(" Wood/Crate_A "),
            Some(DebrisMaterial::Wood)
        );
        assert_eq!(DebrisMaterial::from_shader_name(""), None);
        assert_eq!(DebrisMaterial::from_fx_type(6), DebrisMaterial::Fabric);
        assert_eq!(DebrisMaterial::from_fx_type(42), DebrisMaterial::Wood);
    }

    #[test]
    fn ev_alert_speaker_emits_toggle_off_and_on_commands() {
        let sounds = BTreeMap::new();
        let names = BTreeMap::new();
        let ctx = names_ctx(&sounds, &names);
        let mut dispatcher = EventDispatcher::new();

        for (num, action_code, expected) in [
            (300, 0, ScriptSpeakerAction::Toggle),
            (301, 1, ScriptSpeakerAction::Off),
            (302, 2, ScriptSpeakerAction::On),
            (303, 99, ScriptSpeakerAction::Toggle),
        ] {
            let ent = EntityState {
                number: num,
                e_type: ET_EVENTS_LEGACY + EntityEvent::AlertSpeaker.as_raw(),
                other_entity_num: 4,
                other_entity_num2: action_code,
                ..EntityState::default()
            };
            let mut out = CGameOutput::new();
            dispatcher.dispatch_entity_events(&ent, Vec3::ZERO, &ctx, &mut out);
            assert_eq!(
                out.audio,
                vec![CGameAudioEvent::AlertSpeaker {
                    speaker_index: 4,
                    action: expected,
                }]
            );
        }

        // Negative speaker indices are ignored cleanly.
        let bad = EntityState {
            number: 304,
            e_type: ET_EVENTS_LEGACY + EntityEvent::AlertSpeaker.as_raw(),
            other_entity_num: -1,
            other_entity_num2: 2,
            ..EntityState::default()
        };
        let mut out = CGameOutput::new();
        dispatcher.dispatch_entity_events(&bad, Vec3::ZERO, &ctx, &mut out);
        assert!(out.audio.is_empty());
    }

    #[test]
    fn all_42_previously_dropped_entity_events_produce_effects() {
        let mut sounds = BTreeMap::new();
        sounds.insert(12, "sound/world/alarm_01.wav".to_owned());
        let names = BTreeMap::new();
        let ctx = names_ctx(&sounds, &names);

        let all_42 = [
            EntityEvent::WeapOverheat,
            EntityEvent::ChangeWeapon,
            EntityEvent::ChangeWeapon2,
            EntityEvent::GunSparks,
            EntityEvent::FlamethrowerEffect,
            EntityEvent::Spinup,
            EntityEvent::FireWeaponAaGun,
            EntityEvent::Mg42Fixed,
            EntityEvent::MortarEfx,
            EntityEvent::PlayerHit,
            EntityEvent::PlayerRevive,
            EntityEvent::LoseHat,
            EntityEvent::Shake,
            EntityEvent::RumbleEfx,
            EntityEvent::MedicCall,
            EntityEvent::DisguiseSound,
            EntityEvent::BuildDecayedSound,
            EntityEvent::ShoveSound,
            EntityEvent::AlertSpeaker,
            EntityEvent::PopupMessage,
            EntityEvent::ArtyMessage,
            EntityEvent::AirstrikeMessage,
            EntityEvent::FlagIndicator,
            EntityEvent::MissileFalling,
            EntityEvent::FxSound,
            EntityEvent::Explode,
            EntityEvent::Rubble,
            EntityEvent::Debris,
            EntityEvent::Shard,
            EntityEvent::Junk,
            EntityEvent::Effect,
            EntityEvent::Emitter,
            EntityEvent::OilParticles,
            EntityEvent::OilSlick,
            EntityEvent::OilSlickRemove,
            EntityEvent::SnowFlurry,
            EntityEvent::Dust,
            EntityEvent::BodyDp,
            EntityEvent::Step4,
            EntityEvent::Step8,
            EntityEvent::Step12,
            EntityEvent::Step16,
        ];
        assert_eq!(all_42.len(), 42);

        let mut dispatcher = EventDispatcher::new();
        for (i, &ev) in all_42.iter().enumerate() {
            let ent = EntityState {
                number: 400 + i as i32,
                event: ev.as_raw(),
                event_parm: 2,
                weapon: WeaponId::Sten.as_i32(),
                other_entity_num: 1,
                other_entity_num2: 2,
                on_fire_start: 300,
                angles: Vec3::new(1.5, 0.5, 0.0),
                angles2: Vec3::new(0.0, 1.0, 0.0),
                team_num: 1,
                ..EntityState::default()
            };
            let mut out = CGameOutput::new();
            dispatcher.dispatch_entity_events(&ent, Vec3::new(10.0, 20.0, 30.0), &ctx, &mut out);
            let shakes = dispatcher.take_shakes();
            if let Some(ViewHeightEvent::Step(_)) = ev.view_height_event() {
                // `EV_STEP_*` is silent; it only smooths the predicted client's view.
                assert!(
                    out.is_empty(),
                    "EntityEvent::{ev:?} must be silent: {out:?}"
                );
                continue;
            }
            assert!(
                !out.is_empty() || !shakes.is_empty(),
                "EntityEvent::{ev:?} produced no output or camera shake"
            );
        }
    }

    #[test]
    fn step_events_are_silent_and_drive_view_smoothing() {
        let sounds = BTreeMap::new();
        let names = BTreeMap::new();
        let ctx = names_ctx(&sounds, &names);
        let mut dispatcher = EventDispatcher::new();
        let mut ps = PlayerState::default();
        let mut out = CGameOutput::new();
        dispatcher.dispatch_player_events(&ps, &ctx, &mut out);
        ps.events[0] = EntityEvent::Step12.as_raw();
        ps.event_sequence = 1;
        dispatcher.dispatch_player_events(&ps, &ctx, &mut out);
        assert!(
            out.audio.is_empty(),
            "no phantom stone footsteps: {:?}",
            out.audio
        );
        let events = dispatcher.take_player_events();
        assert_eq!(events, vec![(EntityEvent::Step12, 0)]);
        assert_eq!(
            events[0].0.view_height_event(),
            Some(ViewHeightEvent::Step(12))
        );
        assert_eq!(
            EntityEvent::FallShort.view_height_event(),
            Some(ViewHeightEvent::Land(-8))
        );
        assert_eq!(
            EntityEvent::FallDmg15.view_height_event(),
            Some(ViewHeightEvent::Land(-16))
        );
        assert_eq!(
            EntityEvent::FallDmg50.view_height_event(),
            Some(ViewHeightEvent::Land(-24))
        );
        assert_eq!(EntityEvent::FallNdie.view_height_event(), None);
    }

    #[test]
    fn overheat_medic_call_fx_sound_and_rumble_choose_expected_assets_and_shakes() {
        let mut sounds = BTreeMap::new();
        sounds.insert(15, "sound/world/transformer.wav".to_owned());
        let names = BTreeMap::new();
        let ctx = names_ctx(&sounds, &names);
        let mut dispatcher = EventDispatcher::new();

        // Sten overheat -> sten_heat.wav + smoke puff.
        let sten = EntityState {
            number: 500,
            weapon: WeaponId::Sten.as_i32(),
            event: EntityEvent::WeapOverheat.as_raw(),
            ..EntityState::default()
        };
        let mut out = CGameOutput::new();
        dispatcher.dispatch_entity_events(&sten, Vec3::ZERO, &ctx, &mut out);
        assert!(out.audio.iter().any(|a| matches!(
            a,
            CGameAudioEvent::Spatial { sound_path, .. }
                if sound_path == "sound/weapons/sten/sten_heat.wav"
        )));
        assert!(out.vfx.iter().any(|v| v.kind == VfxKind::SmokePlume));

        // Medic call chooses team-specific voice line.
        let axis_medic = EntityState {
            number: 501,
            team_num: 1,
            event: EntityEvent::MedicCall.as_raw(),
            ..EntityState::default()
        };
        let allies_medic = EntityState {
            number: 502,
            team_num: 2,
            event: EntityEvent::MedicCall.as_raw(),
            ..EntityState::default()
        };
        let mut out_axis = CGameOutput::new();
        let mut out_allies = CGameOutput::new();
        dispatcher.dispatch_entity_events(&axis_medic, Vec3::ZERO, &ctx, &mut out_axis);
        dispatcher.dispatch_entity_events(&allies_medic, Vec3::ZERO, &ctx, &mut out_allies);
        assert!(out_axis.audio.iter().any(|a| matches!(
            a,
            CGameAudioEvent::Spatial { sound_path, .. } if sound_path == "sound/chat/axis/medic.wav"
        )));
        assert!(out_allies.audio.iter().any(|a| matches!(
            a,
            CGameAudioEvent::Spatial { sound_path, .. }
                if sound_path == "sound/chat/allies/medic.wav"
        )));

        // FxSound uses fxType_t table and falls back to CS_SOUNDS for higher indices.
        let fx_glass = EntityState {
            number: 503,
            event: EntityEvent::FxSound.as_raw(),
            event_parm: 1,
            ..EntityState::default()
        };
        let fx_custom = EntityState {
            number: 504,
            event: EntityEvent::FxSound.as_raw(),
            event_parm: 15,
            ..EntityState::default()
        };
        let mut out_fx = CGameOutput::new();
        dispatcher.dispatch_entity_events(&fx_glass, Vec3::ZERO, &ctx, &mut out_fx);
        dispatcher.dispatch_entity_events(&fx_custom, Vec3::ZERO, &ctx, &mut out_fx);
        assert!(out_fx.audio.iter().any(|a| matches!(
            a,
            CGameAudioEvent::Spatial { sound_path, .. }
                if sound_path == "sound/world/glassbreak1.wav"
        )));
        assert!(out_fx.audio.iter().any(|a| matches!(
            a,
            CGameAudioEvent::Spatial { sound_path, .. }
                if sound_path == "sound/world/transformer.wav"
        )));

        // RumbleEfx feeds shake_log with a derived radius.
        let rumble = EntityState {
            number: 505,
            event: EntityEvent::RumbleEfx.as_raw(),
            angles: Vec3::new(2.0, 0.5, 0.0),
            ..EntityState::default()
        };
        let mut out_rumble = CGameOutput::new();
        dispatcher.dispatch_entity_events(&rumble, Vec3::new(1.0, 2.0, 3.0), &ctx, &mut out_rumble);
        assert_eq!(
            dispatcher.take_shakes(),
            vec![(Vec3::new(1.0, 2.0, 3.0), 512)]
        );
    }

    #[test]
    fn bullet_pain_and_gib_emit_blood_impact_metal_bullet_hole_and_blood_splatter() {
        let sounds = BTreeMap::new();
        let names = BTreeMap::new();
        let ctx = names_ctx(&sounds, &names);
        let mut dispatcher = EventDispatcher::new();

        // 1. Bullet hitting metal wall -> BulletTracer + ImpactSparks + BulletHoleMetal.
        let metal_bullet = EntityState {
            number: 600,
            event: EntityEvent::Bullet.as_raw(),
            event_parm: 2,
            origin2: Vec3::new(100.0, 0.0, 32.0),
            dmg_flags: SURF_METAL as i32,
            ..EntityState::default()
        };
        let mut out_metal = CGameOutput::new();
        dispatcher.dispatch_entity_events(&metal_bullet, Vec3::ZERO, &ctx, &mut out_metal);
        assert!(
            out_metal
                .decals
                .iter()
                .any(|d| d.kind == DecalKind::BulletHoleMetal)
        );
        assert!(
            out_metal
                .vfx
                .iter()
                .any(|v| v.kind == VfxKind::ImpactSparks)
        );
        assert!(!out_metal.vfx.iter().any(|v| v.kind == VfxKind::BloodImpact));

        // 2. Bullet hitting flesh (`effect1_time != 0`) -> BloodImpact + BloodSplatter,
        //    never ImpactSparks.
        let flesh_bullet = EntityState {
            number: 601,
            event: EntityEvent::Bullet.as_raw(),
            event_parm: 2,
            origin2: Vec3::new(120.0, 10.0, 48.0),
            effect1_time: 1,
            ..EntityState::default()
        };
        let mut out_flesh = CGameOutput::new();
        dispatcher.dispatch_entity_events(&flesh_bullet, Vec3::ZERO, &ctx, &mut out_flesh);
        assert!(out_flesh.vfx.iter().any(|v| v.kind == VfxKind::BloodImpact));
        assert!(
            out_flesh
                .decals
                .iter()
                .any(|d| d.kind == DecalKind::BloodSplatter)
        );
        assert!(
            !out_flesh
                .vfx
                .iter()
                .any(|v| v.kind == VfxKind::ImpactSparks)
        );

        // 3. Pain -> BloodImpact + BloodSplatter.
        let pain = EntityState {
            number: 602,
            event: EntityEvent::Pain.as_raw(),
            event_parm: 20,
            ..EntityState::default()
        };
        let mut out_pain = CGameOutput::new();
        dispatcher.dispatch_entity_events(&pain, Vec3::new(4.0, 5.0, 6.0), &ctx, &mut out_pain);
        assert!(out_pain.vfx.iter().any(|v| v.kind == VfxKind::BloodImpact));
        assert!(
            out_pain
                .decals
                .iter()
                .any(|d| d.kind == DecalKind::BloodSplatter)
        );

        // 4. GibPlayer -> Gibs + BloodImpact + BloodSplatter.
        let gib = EntityState {
            number: 603,
            event: EntityEvent::GibPlayer.as_raw(),
            ..EntityState::default()
        };
        let mut out_gib = CGameOutput::new();
        dispatcher.dispatch_entity_events(&gib, Vec3::new(8.0, 9.0, 10.0), &ctx, &mut out_gib);
        assert!(out_gib.vfx.iter().any(|v| v.kind == VfxKind::Gibs));
        assert!(out_gib.vfx.iter().any(|v| v.kind == VfxKind::BloodImpact));
        assert!(
            out_gib
                .decals
                .iter()
                .any(|d| d.kind == DecalKind::BloodSplatter)
        );
    }
}
